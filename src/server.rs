use crate::api::proto::{
    self, camera_configuration_command, camera_control_command, event_publication_command,
    event_search_command, logging_command, notification_rule_command, notification_rule_result,
    ok as control_ok, optional_string_update, request as control_request,
    response as control_response, runtime_configuration_command, server_command, talkback_command,
};
use crate::{
    access::{
        AccessAuditEvent, AccessKey, AccessManager, AccessRole, AuthenticatedCredential,
        AuthenticationFailure, ClientClassification, ClientClassificationReason,
        CredentialMetadata, IssuedCredential, NetworkAccessPolicy, NewAccessAuditEvent,
    },
    api::{
        ApiError, AudioProfileSummary, CameraInfo, CameraLifecycle, CameraStatus,
        CreateCameraPreview, CreateRequest, CreateResponse, DeleteRequest, MotionDetection,
        ProfileSummary, RecordingCapacityEstimate, SanitizedConfig, SanitizedStorage,
        SdpAnswer as ApiSdpAnswer, Status,
    },
    backup::BackupManager,
    battery_wake::BatteryWakeHandle,
    camera_database::{CameraDatabase, CameraMatch, CatalogCamera, StreamHints},
    cameras::{
        Camera, CameraBackend, CameraConfig, CameraPorts, CameraRecordingMode, CameraTransport,
        MediaProfile, probe_onvif_camera,
        reolink::{PtzOp, ReolinkClient},
    },
    config::{self, Config, StorageMigration, StorageMigrationPaths, StorageToml},
    event_forwarder::Handle as EventForwarderHandle,
    health::{
        CAMERA_HEALTH_CONTRACT_VERSION, CameraHealth, CameraHealthDimensions, CameraHealthEvidence,
        CameraHealthState, HealthIssue, HealthTotals, STREAM_REPORT_FRESHNESS_THRESHOLD_MS,
        ServerHealthResponse, StorageHealth, StreamHealth, StreamHealthDimensions, SystemMonitor,
        project_camera_health,
    },
    homekit::HomeKitHandle,
    keeppeek::{KeepPeekControl, StreamKind},
    logging::{LoggingService, LoggingSettings, TRACE_FILTER_MAX_BYTES},
    notifications::{
        AttemptRecord, ClearScope, Handle as NotificationHandle, HistoryEvent, HistoryGroup, Inbox,
        NotificationItem, RuleRecord, RuleStoreError, Stage, model::Rule as NotificationRule,
    },
    privacy::{PrivacyRegistry, PrivacySource},
    rtsp::{RtspTransport, probe_rtsp_video},
    runtime::{
        FacadeSendError, FacadeSender, RouterError, RouterMessage, RouterQuery, RouterResponse,
    },
    shutdown::{Restart, Shutdown},
    stats::{HealthRegistry, StreamHealthReport},
    storage::{
        CatalogMediaFragment, DEFAULT_PREVIEW_AFTER_MS, DEFAULT_PREVIEW_BEFORE_MS, EventEmbedding,
        EventImageFilter, EventMetadataQuery, EventSearch, EventSearchField, EventSearchTerm,
        EventSemanticSearchQuery, EventStore, EventTextSearchQuery, RecordingCatalogHandle,
        RecordingDemand, RecordingDemandGuard, RecordingHealthRegistry,
        RecordingStreamHealthSnapshot, StorageConfig,
        metadata::{EventAttachment, EventSource, TimelineEvent},
        safety::filesystem_capacity,
    },
    webrtc::{
        ControlDispatch, ControlHandlerError, ControlRequestHandler, DataChannelTarget,
        MediaSubscriptionPlan, OutboundDataMessage, PostSendAction, SessionId, StreamQuality,
        WebRtc,
    },
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as BASE64_STANDARD, URL_SAFE_NO_PAD},
};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use hmac::{Hmac, KeyInit, Mac};
use prost::Message as _;
use rouille::{Request, Response, ResponseBody, Server, router};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::{Cursor, Read, Seek, SeekFrom, Write},
    net::{IpAddr, Ipv4Addr, TcpListener, ToSocketAddrs},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use url::Url;
use uuid::Uuid;

mod analytics;
mod authentication;
#[cfg(test)]
mod authentication_benchmarks;
#[cfg(any(test, feature = "auth-e2e-fixture"))]
#[doc(hidden)]
pub mod authentication_browser_fixture;
#[cfg(test)]
mod bearer_benchmarks;
mod camera_access;
mod camera_control;
mod camera_discovery;
mod camera_login_probe;
mod camera_metadata;
mod camera_permissions;
mod camera_snapshot;
mod cloud_notifications;
mod configuration;
mod event_maintenance;
mod event_publication;
mod event_rate_limit;
mod event_search;
mod event_search_proto;
mod event_subscription;
mod event_workflow;
#[cfg(test)]
mod export_media_proof_tests;
#[cfg(test)]
mod export_owner_tests;
#[cfg(test)]
mod export_provenance_tests;
mod export_storage;
#[cfg(test)]
mod export_storage_tests;
mod guest_review;
mod health_snapshot;
mod homekit_integration;
mod logging;
mod mcp;
mod mcp_camera_debug;
mod mcp_catalog_probe;
mod mcp_device_settings;
mod mcp_diagnostics;
mod mcp_events;
mod mcp_homekit;
mod mcp_maintenance;
mod mcp_media;
mod mcp_schemas;
mod mcp_secret_handoff;
mod mcp_snapshot;
mod mqtt_integration;
mod native_events;
pub(super) mod peek_layouts;
mod recorded_audio;
mod recorded_audio_media;
mod recorded_audio_settings;
#[cfg(test)]
mod recorded_audio_settings_tests;
pub(crate) mod recording_coverage;
mod recording_maintenance;
mod remote_relay;
mod reporting;
mod retention_bookmarks;
mod stored_encoding;
mod stored_playback;
mod stored_read;
mod worker_metrics;
use stored_read::StoredReadRange;
mod mcp_access;
mod mcp_config_domains;
mod mcp_config_patch;
#[doc(hidden)]
pub mod mcp_config_policy;
mod runtime_configuration;
mod saved_searches;
mod session_lifecycle;
mod session_recovery;
mod sharing;
pub(crate) mod state_store;
#[cfg(test)]
mod state_store_crash;
#[allow(
    dead_code,
    reason = "server dispatch wiring lands in the next slice; covered by durable tests meanwhile"
)]
pub(crate) mod state_store_durable;
#[cfg(test)]
mod state_store_integration;
pub(crate) mod state_store_schema;
pub(crate) mod state_store_settings;
pub(crate) mod state_store_watch;
mod storage_archive;
mod storage_volumes;
mod stored_frame_step;
mod stored_media;
mod supervisor_updates;
mod talkback;
mod timelapse;
#[cfg(test)]
mod timelapse_tests;
mod ui_assets;
mod usage_reporting;

pub(crate) fn migrate_peek_layout_configuration(
    config_path: &Path,
    camera_ids: &[String],
) -> anyhow::Result<()> {
    peek_layouts::migrate_configuration(config_path, camera_ids)
}

pub(crate) fn validate_peek_layout_configuration(root: &toml::Table) -> anyhow::Result<()> {
    peek_layouts::validate_configuration(root)
}

pub(crate) fn validate_saved_event_search_configuration(root: &toml::Table) -> anyhow::Result<()> {
    saved_searches::validate_configuration(root)
}

pub(crate) fn migrate_template_store(config_path: &Path) -> anyhow::Result<()> {
    configuration::migrate_template_store(config_path)
}

pub(crate) fn validate_template_configuration(root: &toml::Table) -> anyhow::Result<()> {
    configuration::validate_configuration(root)
}

pub(crate) fn validate_backup_layout_document(bytes: &[u8]) -> anyhow::Result<()> {
    peek_layouts::validate_backup_document(bytes)
}

pub(crate) fn backup_layout_camera_ids(bytes: &[u8]) -> anyhow::Result<Vec<String>> {
    peek_layouts::backup_camera_ids(bytes)
}

pub(crate) fn validate_backup_template_document(bytes: &[u8]) -> anyhow::Result<()> {
    configuration::validate_backup_template_document(bytes)
}

use health_snapshot::{
    bounded_health_detail, connected_video_stream_ids, expected_video_stream_ids,
    frame_freshness_threshold_ms, keyframe_freshness_threshold_ms, normalized_video_stream_id,
    recording_freshness_threshold_ms, recording_progressing, stream_transport_connected,
};

const SERVER_POLL_INTERVAL: Duration = Duration::from_millis(100);
const SERVER_SHUTDOWN_GRACE_PERIOD: Duration = Duration::from_secs(3);
const ROUTER_REPLY_TIMEOUT: Duration = Duration::from_secs(2);
const TEST_RECORDING_DEMAND_GRACE: Duration = Duration::from_secs(30);
const MAX_WRITE_BUFFER_BYTES: usize = 64 * 1024 * 1024;
const DEFAULT_LOG_STREAM_TAIL: usize = 200;
const MAX_LOG_STREAM_TAIL: usize = 1_000;
const MEBIBYTE_BYTES: u64 = 1_048_576;
const GIBIBYTE_BYTES: u64 = 1_073_741_824;
const MAX_CREATE_BODY_BYTES: u64 = 4 * 1_024 * 1_024;
const MAX_DELETE_BODY_BYTES: u64 = 16 * 1_024;
const PUBLISHED_DETECTION_EVENT_TYPES: [&str; 2] = ["person", "vehicle"];
const STORED_QUERY_PAGE_ITEMS: usize = 128;
const DATA_MESSAGE_CHUNK_BYTES: usize = 32 * 1_024;
const DEFAULT_STORED_MEDIA_BUFFER: Duration = Duration::from_secs(120);
const MAX_STORED_MEDIA_BUFFER: Duration = Duration::from_secs(300);
const MAX_STORED_OBJECT_BYTES: u64 = 256 * 1_024 * 1_024;
const MAX_STORED_KEYFRAME_BYTES: u64 = 4 * 1_024 * 1_024;
const STORED_MEDIA_TARGET_BUFFER_MS: u64 = 10_000;
const MAX_EVENT_SEARCH_MEDIA_OBJECTS: usize = 64;
const MAX_EVENT_SEARCH_MEDIA_BYTES: u64 = 32 * 1_024 * 1_024;
const MAX_EVENT_SEARCH_TASKS_PER_SESSION: usize = 4;
const MAX_EVENT_SEARCH_TASKS: usize = 64;
const EVENT_PAGE_TOKEN_TTL: Duration = Duration::from_secs(15 * 60);
type EventSearchTaskKey = (SessionId, String);
type EventSearchTasks = Arc<Mutex<HashMap<EventSearchTaskKey, Arc<AtomicBool>>>>;
const PTZ_STOP_SPEED: u32 = 32;
const EXPORT_JOB_EXPIRY: Duration = Duration::from_secs(24 * 60 * 60);
const EXPORT_METADATA_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const EXPORT_NO_PROGRESS_TIMEOUT: Duration = Duration::from_secs(30);
const EXPORT_TOTAL_RUNTIME_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const EXPORT_PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_secs(1);
const MAX_EXPORT_HISTORY_JOBS: usize = 500;
const MAX_EXPORT_HISTORY_BYTES: u64 = 8 * MEBIBYTE_BYTES;
const EXPORT_HISTORY_VERSION: u32 = 1;
const EXPORT_HISTORY_FILE: &str = "history.json";
const MAX_EXPORT_DURATION: Duration = Duration::from_secs(2 * 60);
const MAX_EXPORT_DOWNLOAD_BYTES: u64 = 512 * 1_024 * 1_024;
const CAMERA_CATALOG_WEBSITE: &str = "https://www.cctv-database.com/";
const DEFAULT_CAMERA_CATALOG_SEARCH_LIMIT: usize = 20;
const CAMERA_STREAM_VERIFICATION_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_CAMERA_METADATA_WORKERS: usize = 4;
const CONFIGURATION_CAPABILITY_ID: &str = "keeppeek.configuration.v1";
// Limits user-provided search text before it becomes part of in-memory matching work.
const MAX_CAMERA_CATALOG_QUERY_CHARS: usize = 128;
const MAX_NOTIFICATION_RULE_JSON_BYTES: usize = 64 * 1_024;

include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));
static UI_ASSETS: ui_assets::EmbeddedUiAssets = ui_assets::EmbeddedUiAssets(UI_ASSETS_ENTRIES);

#[derive(Serialize, Deserialize)]
struct EventPageToken {
    cursor: String,
    expires_at_ms: u64,
}

#[derive(Default, Deserialize)]
struct CameraSettingsUpdate {
    #[serde(default)]
    expected_configuration_revision: String,
    name: Option<Option<String>>,
    display_name: Option<Option<String>>,
    manufacturer: Option<Option<String>>,
    username: Option<String>,
    password: Option<String>,
    onvif_port: Option<Option<u16>>,
    http_port: Option<Option<u16>>,
    #[serde(default, deserialize_with = "deserialize_optional_string_setting")]
    main_rtsp_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_optional_string_setting")]
    sub_rtsp_url: Option<Option<String>>,
    uid: Option<Option<String>>,
    backend: Option<CameraBackend>,
    transport: Option<CameraTransport>,
    events: Option<Option<crate::cameras::events::EventConfig>>,
    record_generic_motion_events: Option<bool>,
    recording_mode: Option<CameraRecordingMode>,
    event_recording_duration_secs: Option<u64>,
    event_pre_recording_duration_secs: Option<u64>,
    event_recording_stream: Option<crate::cameras::EventRecordingStream>,
    recorded_audio: Option<crate::cameras::RecordedAudioSettings>,
    live_audio: Option<crate::cameras::LiveAudioSettings>,
    tapo: Option<Option<crate::cameras::tapo::TapoCameraConfig>>,
}

#[derive(Deserialize)]
struct RuntimeSettingsUpdate {
    host: String,
    port: u16,
    expected_configuration_revision: String,
    storage: RuntimeStorageSettingsUpdate,
    #[serde(default)]
    move_existing_recordings: bool,
}

#[derive(Deserialize)]
struct RuntimeStorageSettingsUpdate {
    #[serde(default)]
    archive: Option<crate::storage::archive::settings::Settings>,
    #[serde(default)]
    retention: Option<Option<crate::storage::retention::settings::Settings>>,
    #[serde(default)]
    named_volumes: Option<crate::storage::volumes::VolumeConfiguration<String>>,
    medium_term_path: String,
    long_term_path: String,
    recording_catalog_path: String,
    event_thumbnail_path: String,
    event_thumbnail_max_mb: u64,
    short_term_secs: u64,
    medium_term_secs: u64,
    flush_interval_secs: u64,
    write_buffer_bytes: usize,
    long_term_max_gb: u64,
    minimum_free_gb: u64,
    maximum_used_percent: Option<u8>,
    warning_free_gb: u64,
    critical_free_gb: u64,
    cleanup_hysteresis_gb: u64,
    pre_recording_stream_max_bytes: u64,
    pre_recording_global_max_bytes: u64,
}

#[derive(Serialize)]
struct CameraSettings {
    id: String,
    ip: String,
    display_name: Option<String>,
    manufacturer_override: Option<String>,
    username_configured: bool,
    password_configured: bool,
    onvif_port: Option<u16>,
    http_port: Option<u16>,
    main_rtsp_url: Option<String>,
    sub_rtsp_url: Option<String>,
    uid_configured: bool,
    backend: String,
    transport: String,
    record_generic_motion_events: bool,
    recording_mode: String,
    event_recording_duration_secs: u64,
    event_pre_recording_duration_secs: u64,
    event_recording_stream: crate::cameras::EventRecordingStream,
    recorded_audio: crate::cameras::RecordedAudioSettings,
    live_audio: crate::cameras::LiveAudioSettings,
    health: Option<String>,
    model: Option<String>,
}

struct DiscoveredCameraSettings {
    ip: String,
    brand: String,
    name: Option<String>,
    model: Option<String>,
    onvif_port: Option<u16>,
    sources: Vec<String>,
    configured: bool,
    health: Option<String>,
    catalog: Option<DiscoveredCameraCatalog>,
}

struct DiscoveredCameraCatalog {
    camera: CatalogCamera,
    stream_hints: Option<StreamHints>,
}

#[derive(Serialize)]
struct CameraSettingsUpdateResponse {
    camera: CameraSettings,
    restart_required: bool,
    configuration_revision: String,
}

#[derive(Serialize)]
struct RuntimeSettingsUpdateResponse {
    config: SanitizedConfig,
    restart_required: bool,
}

#[derive(Clone)]
struct CameraEntry {
    info: CameraInfo,
    reported_manufacturer: Option<String>,
    configuration: CameraConfig,
    groups: Vec<String>,
    battery_uid: Option<String>,
    sleep_when_idle: bool,
    recording_label: String,
    control: Option<CameraControl>,
    control_revision: Arc<()>,
    talkback_probed: bool,
    reolink_talk_probed: bool,
    reolink_speaker_probed: bool,
    reolink_profile_verified: bool,
    reolink_talk_permitted: bool,
    reolink_talk_duplex: crate::cameras::TalkbackDuplexMode,
    reolink_talk_sample_rate_hz: Option<u32>,
    tapo_talkback: Option<camera_metadata::TapoTalkbackOutcome>,
    hikvision: Option<camera_control::Report>,
    pub(in crate::server) dahua: Option<camera_control::DahuaReport>,
    runtime_camera: Option<crate::cameras::Camera>,
}

#[derive(Clone)]
struct CameraControl {
    ip: IpAddr,
    username: String,
    password: String,
    http_port: Option<u16>,
}

#[derive(Clone)]
struct RestartControl {
    shutdown: Shutdown,
    restart: Restart,
    supervised: bool,
}

struct ServerControlHandler {
    state: ServerState,
    router_tx: FacadeSender<RouterMessage>,
}

#[derive(Debug)]
struct ControlCommandError {
    code: proto::ErrorCode,
    _http_status: u16,
    message: String,
    details: Vec<prost_types::Any>,
}

impl ControlCommandError {
    fn new(code: proto::ErrorCode, http_status: u16, message: impl Into<String>) -> Self {
        Self {
            code,
            _http_status: http_status,
            message: message.into(),
            details: Vec::new(),
        }
    }

    fn with_detail(mut self, detail: prost_types::Any) -> Self {
        self.details.push(detail);
        self
    }
}

fn talkback_error(error: talkback::Error) -> ControlCommandError {
    let (code, message) = match error {
        talkback::Error::AlreadyOwned => (
            proto::ErrorCode::Rejected,
            "another session already owns talkback",
        ),
        talkback::Error::NotOwner => (
            proto::ErrorCode::Rejected,
            "this session does not own talkback",
        ),
        talkback::Error::MissingTarget => (
            proto::ErrorCode::InvalidRequest,
            "talkback target is required",
        ),
        talkback::Error::TargetNotFound => {
            (proto::ErrorCode::NotFound, "talkback target was not found")
        }
        talkback::Error::NoEnabledTargets => (
            proto::ErrorCode::Unavailable,
            "no selected camera has talkback enabled",
        ),
        talkback::Error::TooManyTargets => (
            proto::ErrorCode::InvalidRequest,
            "talkback target set exceeds the server limit",
        ),
    };
    ControlCommandError::new(code, 400, message)
}

fn required_access_role(command: Option<&control_request::Command>) -> AccessRole {
    match command {
        Some(control_request::Command::CameraControlCommand(command)) => match command.action {
            Some(camera_control_command::Action::Ptz(_))
            | Some(camera_control_command::Action::GetMotionDetection(_))
            | Some(camera_control_command::Action::GetSnapshot(_))
            | Some(camera_control_command::Action::GetDoorbellSettings(_))
            | Some(camera_control_command::Action::GetChimeSettings(_)) => AccessRole::User,
            _ => AccessRole::Administrator,
        },
        Some(control_request::Command::EventSearchCommand(command)) => match command.action {
            Some(event_search_command::Action::Query(_))
            | Some(event_search_command::Action::CancelQuery(_))
            | Some(event_search_command::Action::FetchMedia(_))
            | Some(event_search_command::Action::CancelMedia(_))
            | Some(event_search_command::Action::ListSavedSearches(_))
            | Some(event_search_command::Action::SaveSearch(_))
            | Some(event_search_command::Action::DeleteSavedSearch(_)) => AccessRole::User,
            _ => AccessRole::Administrator,
        },
        Some(control_request::Command::ActivityAnalyticsCommand(command)) => match command.action {
            Some(proto::activity_analytics_command::Action::Query(_))
            | Some(proto::activity_analytics_command::Action::CancelQuery(_))
            | Some(proto::activity_analytics_command::Action::GetStatus(_)) => AccessRole::User,
            _ => AccessRole::Administrator,
        },
        Some(control_request::Command::NotificationRuleCommand(command)) => match command.action {
            Some(notification_rule_command::Action::GetInbox(_))
            | Some(notification_rule_command::Action::GetHistory(_))
            | Some(notification_rule_command::Action::MarkSeen(_))
            | Some(notification_rule_command::Action::Acknowledge(_))
            | Some(notification_rule_command::Action::Clear(_))
            | Some(notification_rule_command::Action::ClearScope(_)) => AccessRole::User,
            _ => AccessRole::Administrator,
        },
        Some(control_request::Command::CloudNotificationCommand(command)) => {
            cloud_notifications::required_role(command)
        }
        Some(control_request::Command::RemoteRelayCommand(command)) => {
            remote_relay::required_role(command)
        }
        Some(control_request::Command::ServerCommand(command)) => match command.action {
            Some(server_command::Action::GetAccessSession(_)) => AccessRole::User,
            _ => AccessRole::Administrator,
        },
        Some(control_request::Command::StateStoreCommand(command)) => {
            let namespace = match &command.action {
                Some(proto::state_store_command::Action::Get(request)) => &request.namespace,
                Some(proto::state_store_command::Action::Put(request)) => &request.namespace,
                Some(proto::state_store_command::Action::Delete(request)) => &request.namespace,
                Some(proto::state_store_command::Action::Watch(request)) => &request.namespace,
                Some(proto::state_store_command::Action::Unwatch(_))
                | Some(proto::state_store_command::Action::WatchAck(_))
                | None => "",
            };
            if namespace == "keeppeek.integrations.homekit" {
                AccessRole::Administrator
            } else {
                AccessRole::User
            }
        }
        Some(
            control_request::Command::SubscribeMedia(_)
            | control_request::Command::SubscribeEvents(_)
            | control_request::Command::Unsubscribe(_)
            | control_request::Command::StoredMediaCommand(_)
            | control_request::Command::EventWorkflowCommand(_)
            | control_request::Command::RecordingCoverageCommand(_)
            | control_request::Command::PeekLayoutCommand(_)
            | control_request::Command::RetentionBookmarkCommand(_),
        ) => AccessRole::User,
        Some(
            control_request::Command::CameraAccessCommand(_)
            | control_request::Command::MqttIntegrationCommand(_)
            | control_request::Command::ReportWorkerMetrics(_),
        ) => AccessRole::Administrator,
        Some(control_request::Command::TalkbackCommand(_)) => AccessRole::Administrator,
        _ => AccessRole::Administrator,
    }
}

const fn access_operation(command: Option<&control_request::Command>) -> &'static str {
    match command {
        Some(control_request::Command::SubscribeMedia(_)) => "subscribe_media",
        Some(control_request::Command::SubscribeEvents(_)) => "subscribe_events",
        Some(control_request::Command::Unsubscribe(_)) => "unsubscribe",
        Some(control_request::Command::PublishEvent(_)) => "publish_event",
        Some(control_request::Command::TalkbackCommand(_)) => "talkback",
        Some(control_request::Command::StoredMediaCommand(_)) => "stored_media",
        Some(control_request::Command::EventPublicationCommand(_)) => "event_publication",
        Some(control_request::Command::StateStoreCommand(_)) => "state_store",
        Some(control_request::Command::CameraControlCommand(_)) => "camera_control",
        Some(control_request::Command::CameraConfigurationCommand(_)) => "camera_configuration",
        Some(control_request::Command::RuntimeConfigurationCommand(_)) => "runtime_configuration",
        Some(control_request::Command::LoggingCommand(_)) => "logging",
        Some(control_request::Command::ServerCommand(_)) => "server",
        Some(control_request::Command::HealthCommand(_)) => "health",
        Some(control_request::Command::ExportCommand(_)) => "export",
        Some(control_request::Command::ShareCommand(_)) => "sharing",
        Some(control_request::Command::ActivityAnalyticsCommand(_)) => "activity_analytics",
        Some(control_request::Command::UsageReportingCommand(_)) => "usage_reporting",
        Some(control_request::Command::McpAccessCommand(_)) => "mcp_access",
        Some(control_request::Command::EventSearchCommand(_)) => "event_search",
        Some(control_request::Command::EventWorkflowCommand(_)) => "event_workflow",
        Some(control_request::Command::RecordingMaintenanceCommand(_)) => "recording_maintenance",
        Some(control_request::Command::StorageVolumeCommand(_)) => "storage_volumes",
        Some(control_request::Command::ArchiveCommand(_)) => "archive",
        Some(control_request::Command::NotificationRuleCommand(_)) => "notification_rule",
        Some(control_request::Command::CloudNotificationCommand(_)) => "cloud_notification",
        Some(control_request::Command::RemoteRelayCommand(_)) => "remote_relay",
        Some(control_request::Command::ConfigurationCommand(_)) => "configuration",
        Some(control_request::Command::RecordingCoverageCommand(_)) => "recording_coverage",
        Some(control_request::Command::ReportingCommand(_)) => "reporting",
        Some(control_request::Command::PeekLayoutCommand(_)) => "peek_layout",
        Some(control_request::Command::CameraAccessCommand(_)) => "camera_access",
        Some(control_request::Command::MqttIntegrationCommand(_)) => "mqtt_integration",
        Some(control_request::Command::RetentionBookmarkCommand(_)) => "retention_bookmarks",
        Some(control_request::Command::ReportWorkerMetrics(_)) => "report_worker_metrics",
        None => "missing_command",
    }
}

const fn sensitive_administrator_operation(
    command: Option<&control_request::Command>,
) -> Option<&'static str> {
    match command {
        Some(control_request::Command::CameraControlCommand(command)) => match command.action {
            Some(camera_control_command::Action::SetMotionDetection(_)) => {
                Some("camera_motion_update")
            }
            Some(camera_control_command::Action::SetManufacturer(_)) => {
                Some("camera_manufacturer_update")
            }
            Some(camera_control_command::Action::SetDoorbellSettings(_)) => {
                Some("camera_doorbell_settings_update")
            }
            Some(camera_control_command::Action::SetChimeSettings(_)) => {
                Some("camera_chime_settings_update")
            }
            _ => None,
        },
        Some(control_request::Command::TalkbackCommand(command))
            if matches!(
                command.action,
                Some(proto::talkback_command::Action::ForceStop(_))
            ) =>
        {
            Some("talkback_force_stop")
        }
        Some(control_request::Command::CameraConfigurationCommand(command)) => {
            match command.action {
                Some(camera_configuration_command::Action::Discover(_)) => {
                    Some("camera_discovery_start")
                }
                Some(camera_configuration_command::Action::CancelDiscovery(_)) => {
                    Some("camera_discovery_cancel")
                }
                Some(camera_configuration_command::Action::ProbeStreams(_)) => {
                    Some("camera_stream_probe")
                }
                Some(camera_configuration_command::Action::ProbeLogin(_)) => {
                    Some("camera_login_probe")
                }
                Some(camera_configuration_command::Action::Update(_)) => {
                    Some("camera_configuration_update")
                }
                Some(camera_configuration_command::Action::Remove(_)) => {
                    Some("camera_configuration_remove")
                }
                _ => None,
            }
        }
        Some(control_request::Command::RuntimeConfigurationCommand(command)) => {
            match command.action {
                Some(runtime_configuration_command::Action::Update(_)) => {
                    Some("runtime_configuration_update")
                }
                Some(runtime_configuration_command::Action::ProbeStorage(_)) => {
                    Some("storage_write_probe")
                }
                _ => None,
            }
        }
        Some(control_request::Command::StorageVolumeCommand(command)) => match command.action {
            Some(proto::storage_volume_command::Action::ConfirmMove(_)) => {
                Some("storage_volume_move")
            }
            Some(proto::storage_volume_command::Action::CancelMove(_)) => {
                Some("storage_volume_cancel")
            }
            Some(proto::storage_volume_command::Action::Probe(_)) => Some("storage_volume_probe"),
            _ => None,
        },
        Some(control_request::Command::ArchiveCommand(command)) => match command.action {
            Some(proto::archive_command::Action::Probe(_)) => Some("archive_probe"),
            Some(proto::archive_command::Action::Copy(_)) => Some("archive_copy"),
            Some(proto::archive_command::Action::Cancel(_)) => Some("archive_cancel"),
            Some(proto::archive_command::Action::Retry(_)) => Some("archive_retry"),
            Some(proto::archive_command::Action::Restore(_)) => Some("archive_restore"),
            Some(proto::archive_command::Action::Evict(_)) => Some("archive_primary_eviction"),
            Some(proto::archive_command::Action::PreviewDeletion(_)) => {
                Some("archive_deletion_preview")
            }
            Some(proto::archive_command::Action::ConfirmDeletion(_)) => {
                Some("archive_deletion_confirm")
            }
            _ => None,
        },
        Some(control_request::Command::PeekLayoutCommand(command)) => match command.action {
            Some(proto::peek_layout_command::Action::Save(_)) => {
                Some("peek_layout_registry_update")
            }
            _ => None,
        },
        Some(control_request::Command::CameraAccessCommand(command)) => match command.action {
            Some(proto::camera_access_command::Action::Update(_)) => Some("camera_access_update"),
            _ => None,
        },
        Some(control_request::Command::MqttIntegrationCommand(command)) => match command.action {
            Some(proto::mqtt_integration_command::Action::Update(_)) => {
                Some("mqtt_configuration_update")
            }
            _ => None,
        },
        Some(control_request::Command::LoggingCommand(command)) => match command.action {
            Some(logging_command::Action::SetFilter(_)) => Some("logging_filter_update"),
            _ => None,
        },
        Some(control_request::Command::ExportCommand(command)) => match command.action {
            Some(proto::export_command::Action::Create(_)) => Some("export_create"),
            Some(proto::export_command::Action::Cancel(_)) => Some("export_cancel"),
            Some(proto::export_command::Action::Retry(_)) => Some("export_retry"),
            Some(proto::export_command::Action::Download(_)) => Some("export_download"),
            _ => None,
        },
        Some(control_request::Command::EventSearchCommand(command)) => match command.action {
            Some(event_search_command::Action::ReplaceTerms(_)) => Some("event_terms_replace"),
            Some(event_search_command::Action::SetEmbedding(_)) => Some("event_embedding_set"),
            Some(event_search_command::Action::DeleteEmbedding(_)) => {
                Some("event_embedding_delete")
            }
            Some(event_search_command::Action::SaveSearch(_)) => Some("event_saved_search_save"),
            Some(event_search_command::Action::DeleteSavedSearch(_)) => {
                Some("event_saved_search_delete")
            }
            _ => None,
        },
        Some(control_request::Command::ActivityAnalyticsCommand(command)) => match command.action {
            Some(proto::activity_analytics_command::Action::Rebuild(_)) => {
                Some("activity_analytics_rebuild")
            }
            _ => None,
        },
        Some(control_request::Command::NotificationRuleCommand(command)) => match command.action {
            Some(notification_rule_command::Action::SaveDraft(_)) => Some("notification_rule_save"),
            Some(notification_rule_command::Action::Activate(_)) => {
                Some("notification_rule_activate")
            }
            Some(notification_rule_command::Action::Delete(_)) => Some("notification_rule_delete"),
            Some(notification_rule_command::Action::Test(_)) => Some("notification_rule_test"),
            _ => None,
        },
        Some(control_request::Command::ConfigurationCommand(command)) => match command.action {
            Some(proto::configuration_command::Action::SaveTemplate(_)) => {
                Some("configuration_template_save")
            }
            Some(proto::configuration_command::Action::DuplicateTemplate(_)) => {
                Some("configuration_template_duplicate")
            }
            Some(proto::configuration_command::Action::DeleteTemplate(_)) => {
                Some("configuration_template_delete")
            }
            Some(proto::configuration_command::Action::Apply(_)) => Some("configuration_apply"),
            Some(proto::configuration_command::Action::ApplyImport(_)) => {
                Some("configuration_template_import")
            }
            _ => None,
        },
        Some(control_request::Command::ShareCommand(command)) => sharing::audit_operation(command),
        Some(control_request::Command::UsageReportingCommand(command)) => {
            usage_reporting::audit_operation(command)
        }
        Some(control_request::Command::McpAccessCommand(command)) => {
            mcp_access::audit_operation(command)
        }
        Some(control_request::Command::CloudNotificationCommand(command)) => {
            cloud_notifications::audit_operation(command)
        }
        Some(control_request::Command::RemoteRelayCommand(command)) => {
            remote_relay::audit_operation(command)
        }
        Some(control_request::Command::PublishEvent(_)) => Some("event_publish"),
        Some(control_request::Command::EventPublicationCommand(command)) => {
            match command.action.as_ref() {
                Some(event_publication_command::Action::Commit(_)) => Some("event_publish"),
                _ => None,
            }
        }
        _ => None,
    }
}

impl ControlRequestHandler for ServerControlHandler {
    fn handle(&self, request: proto::Request) -> ControlDispatch {
        self.handle_for_session(SessionId::from_u64(0), request)
    }

    fn authorize_session_command(
        &self,
        session_id: SessionId,
        request: &proto::Request,
    ) -> Result<(), ControlHandlerError> {
        self.authorize_request(session_id, request)
            .map(|_| ())
            .map_err(|(error, close_session)| ControlHandlerError {
                code: error.code,
                message: error.message,
                close_session,
            })
    }

    fn handle_data_for_session(
        &self,
        session_id: SessionId,
        channel: proto::DataChannelKind,
        message: proto::Message,
    ) -> Result<(), ControlHandlerError> {
        let principal = self
            .authorize_api_session(
                session_id,
                AccessRole::Administrator,
                "event_attachment_publish",
            )
            .map_err(|(error, close_session)| ControlHandlerError {
                code: error.code,
                message: error.message,
                close_session,
            })?;
        event_publication::ingest(&self.state, session_id, channel, message).map_err(|error| {
            if is_privacy_denial(&error.message) {
                record_access_audit(
                    &self.state,
                    i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                    Some(&principal.id()),
                    Some(principal.role),
                    "privacy_denied",
                    None,
                    "policy_active",
                    self.session_classification(session_id),
                );
            }
            ControlHandlerError::new(error.code, error.message)
        })
    }

    fn unsubscribe_for_session(&self, session_id: SessionId, subscription_ids: &[String]) {
        self.state
            .event_subscriptions
            .unsubscribe(session_id, subscription_ids);
    }

    fn has_event_subscription(&self, session_id: SessionId, subscription_id: &str) -> bool {
        self.state
            .event_subscriptions
            .contains(session_id, subscription_id)
    }

    fn source_reset(&self, camera_ip: IpAddr) {
        let source_id =
            self.state.camera_entries().into_iter().find_map(|camera| {
                (camera.info.ip.parse() == Ok(camera_ip)).then_some(camera.info.id)
            });
        if let Some(source_id) = source_id {
            self.state.event_publications.invalidate_source(&source_id);
            for session_id in self.state.event_subscriptions.invalidate_source(&source_id) {
                self.state.webrtc.request_api_session_close(session_id);
            }
        }
    }

    fn talkback_source_failed(&self, source_id: &str, owner: SessionId) {
        self.state
            .talkback
            .retire_source_for_owner(source_id, owner, &self.state.webrtc);
    }

    fn handle_for_session(
        &self,
        session_id: SessionId,
        request: proto::Request,
    ) -> ControlDispatch {
        let request_id = request.request_id;
        let mut after_send: Option<PostSendAction> = None;
        let mut data_messages = Vec::new();
        let mut notifications = Vec::new();
        let sensitive_operation = sensitive_administrator_operation(request.command.as_ref());
        let privacy_target = privacy_denial_target(&self.state, request.command.as_ref());
        let result = match self.authorize_request(session_id, &request) {
            Err((error, close_session)) => {
                if close_session {
                    let webrtc = self.state.webrtc.clone();
                    after_send = Some(Box::new(move || {
                        webrtc.request_api_session_close(session_id);
                    }));
                }
                Err(error)
            }
            Ok(principal) => {
                let result = match request.command {
                    Some(control_request::Command::CameraControlCommand(command)) => {
                        match self.handle_camera_control(session_id, &principal, command) {
                            Ok((result, messages)) => {
                                data_messages = messages;
                                Ok(Some(result))
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some(control_request::Command::CameraConfigurationCommand(command)) => self
                        .handle_camera_configuration(session_id, command)
                        .map(Some),
                    Some(control_request::Command::LoggingCommand(command)) => {
                        logging::dispatch(&self.state, session_id, command).map(Some)
                    }
                    Some(control_request::Command::ServerCommand(command)) => {
                        match self.handle_server(session_id, &principal, command) {
                            Ok((result, action)) => {
                                after_send = Some(action);
                                Ok(Some(result))
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some(control_request::Command::RuntimeConfigurationCommand(command)) => {
                        runtime_configuration::dispatch(&self.state, command).map(Some)
                    }
                    Some(control_request::Command::StateStoreCommand(command)) => {
                        if state_store::is_watch_lifecycle(&command) {
                            state_store::dispatch(&self.state, session_id, &principal, command)
                                .map(Some)
                        } else if homekit_integration::handles(&command) {
                            homekit_integration::dispatch(&self.state, command).map(Some)
                        } else if self.state.state_store_generic_enabled
                            && state_store::handles(&command)
                        {
                            state_store::dispatch(&self.state, session_id, &principal, command)
                                .map(Some)
                        } else {
                            let namespace = state_store::command_namespace(&command).unwrap_or("");
                            Err(ControlCommandError::new(
                                proto::ErrorCode::InvalidRequest,
                                400,
                                format!("unsupported state store namespace '{namespace}'"),
                            ))
                        }
                    }
                    Some(control_request::Command::PeekLayoutCommand(command)) => {
                        peek_layouts::dispatch(&self.state, &principal, command).map(Some)
                    }
                    Some(control_request::Command::CameraAccessCommand(command)) => {
                        camera_permissions::dispatch(self, &principal, command).map(Some)
                    }
                    Some(control_request::Command::MqttIntegrationCommand(command)) => {
                        mqtt_integration::dispatch(&self.state, command).map(Some)
                    }
                    Some(control_request::Command::HealthCommand(command)) => {
                        health_snapshot::dispatch(&self.state, &self.router_tx, command).map(Some)
                    }
                    Some(control_request::Command::ExportCommand(command)) => {
                        match self.handle_export(&principal, command) {
                            Ok((result, messages)) => {
                                data_messages = messages;
                                Ok(Some(result))
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some(control_request::Command::EventSearchCommand(command)) => {
                        match event_search::dispatch(&self.state, session_id, &principal, command) {
                            Ok((result, messages)) => {
                                data_messages = messages;
                                Ok(result)
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some(control_request::Command::ActivityAnalyticsCommand(command)) => {
                        match analytics::dispatch(&self.state, session_id, &principal, command) {
                            Ok((result, messages)) => {
                                data_messages = messages;
                                Ok(result)
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some(control_request::Command::NotificationRuleCommand(command)) => self
                        .handle_notification_rules(session_id, command)
                        .map(Some),
                    Some(control_request::Command::CloudNotificationCommand(command)) => {
                        cloud_notifications::dispatch(&self.state, session_id, &principal, command)
                            .map(Some)
                    }
                    Some(control_request::Command::RemoteRelayCommand(command)) => {
                        remote_relay::dispatch(&self.state, &principal, command).map(Some)
                    }
                    Some(control_request::Command::ConfigurationCommand(command)) => {
                        self.handle_configuration(session_id, &principal, command)
                    }
                    Some(control_request::Command::ShareCommand(command)) => {
                        sharing::dispatch_for_session(&self.state, session_id, &principal, command)
                            .map(Some)
                    }
                    Some(control_request::Command::UsageReportingCommand(command)) => {
                        usage_reporting::dispatch(&self.state, &self.router_tx, &principal, command)
                            .map(Some)
                    }
                    Some(control_request::Command::McpAccessCommand(command)) => {
                        mcp_access::dispatch(&self.state, &principal, command).map(Some)
                    }
                    Some(control_request::Command::EventWorkflowCommand(command)) => {
                        event_workflow::dispatch(&self.state, &principal, command).map(Some)
                    }
                    Some(control_request::Command::RetentionBookmarkCommand(command)) => {
                        retention_bookmarks::dispatch(&self.state, &principal, command).map(Some)
                    }
                    Some(control_request::Command::RecordingMaintenanceCommand(command)) => {
                        recording_maintenance::dispatch(self, session_id, &principal, command)
                            .map(Some)
                    }
                    Some(control_request::Command::StorageVolumeCommand(command)) => {
                        storage_volumes::management::dispatch(&self.state, &principal, command)
                            .map(Some)
                    }
                    Some(control_request::Command::ArchiveCommand(command)) => {
                        storage_archive::dispatch(&self.state, &principal, command).map(Some)
                    }
                    Some(control_request::Command::RecordingCoverageCommand(command)) => {
                        recording_coverage::dispatch(
                            &self.router_tx,
                            &self.state,
                            &principal,
                            command,
                        )
                        .map(Some)
                    }
                    Some(control_request::Command::ReportingCommand(command)) => {
                        reporting::dispatch(
                            &self.state,
                            &principal,
                            self.session_classification(session_id),
                            command,
                        )
                        .map(Some)
                    }
                    Some(control_request::Command::StoredMediaCommand(command)) => {
                        match stored_media::dispatch(&self.state, session_id, command) {
                            Ok(dispatch) => {
                                after_send = dispatch
                                    .frame_transfer
                                    .map(stored_frame_step::Delivery::after_send);
                                data_messages = dispatch.messages;
                                notifications = dispatch.notifications;
                                Ok(dispatch.result)
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some(control_request::Command::PublishEvent(command)) => {
                        session_lifecycle::admit(&self.state, session_id, || {
                            self.handle_publish_event(session_id, command)
                        })
                        .map(|()| None)
                    }
                    Some(control_request::Command::ReportWorkerMetrics(command)) => {
                        session_lifecycle::admit(&self.state, session_id, || {
                            self.state
                                .worker_metrics
                                .record(session_id, command, unix_time_ms())
                        })
                        .map(|()| None)
                    }
                    Some(control_request::Command::EventPublicationCommand(command)) => {
                        match event_publication::dispatch(&self.state, session_id, command) {
                            Ok(dispatch) => {
                                if let Some(committed) = dispatch.committed {
                                    self.route_committed_event(
                                        committed.event,
                                        committed.timeline_event,
                                        Some(committed.attachment_bytes),
                                    );
                                }
                                if let Some(event) = dispatch.mqtt_retry
                                    && let Err(error) =
                                        self.forward_published_event(&event, event.start_time_ms)
                                {
                                    tracing::warn!(
                                        message = %error.message,
                                        "committed event MQTT retry failed"
                                    );
                                }
                                Ok(Some(dispatch.result))
                            }
                            Err(error) => Err(error),
                        }
                    }
                    Some(control_request::Command::TalkbackCommand(command)) => {
                        handle_talkback(&self.state, session_id, command).map(|notification| {
                            notifications.push(notification);
                            None
                        })
                    }
                    Some(control_request::Command::SubscribeEvents(request)) => self
                        .state
                        .event_subscriptions
                        .subscribe(&self.state, session_id, request)
                        .map(control_ok::Result::SubscriptionResult)
                        .map(Some),
                    Some(_) => Err(ControlCommandError::new(
                        proto::ErrorCode::UnsupportedRequest,
                        501,
                        "control command is not implemented by this server",
                    )),
                    None => Err(ControlCommandError::new(
                        proto::ErrorCode::InvalidRequest,
                        400,
                        "control request has no command",
                    )),
                };
                if result.is_ok()
                    && let Some(sensitive_operation) = sensitive_operation
                {
                    record_access_audit(
                        &self.state,
                        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                        Some(&principal.id()),
                        Some(principal.role),
                        sensitive_operation,
                        None,
                        "success",
                        self.session_classification(session_id),
                    );
                }
                if let Err(error) = &result
                    && is_privacy_denial(&error.message)
                {
                    record_access_audit(
                        &self.state,
                        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                        Some(&principal.id()),
                        Some(principal.role),
                        "privacy_denied",
                        privacy_target.as_deref(),
                        if error.message.contains("could not be evaluated")
                            || error.message.contains("is unavailable")
                        {
                            "policy_unavailable"
                        } else {
                            "policy_active"
                        },
                        self.session_classification(session_id),
                    );
                }
                result
            }
        };
        ControlDispatch {
            response: proto::Response {
                request_id,
                result: Some(match result {
                    Ok(result) => control_response::Result::Ok(proto::Ok { result }),
                    Err(error) => control_response::Result::Error(proto::Error {
                        code: error.code as i32,
                        message: error.message,
                        details: error.details,
                    }),
                }),
            },
            after_send,
            data_messages,
            notifications,
        }
    }

    fn session_privacy_retired(&self, session_id: SessionId) {
        self.state.session_recovery.retire(&self.state, session_id);
        close_api_session(&self.state, session_id);
    }

    fn session_closed(&self, session_id: SessionId) {
        close_api_session(&self.state, session_id);
    }

    fn camera_capability(
        &self,
        session_id: SessionId,
        source_id: &str,
    ) -> Option<proto::CameraInfo> {
        let entry = camera_access::updated_camera(&self.state, session_id, source_id)?;
        Some(camera_capability(
            &self.state,
            &entry,
            &self.state.camera_info(&entry),
        ))
    }

    fn initial_capabilities(&self, session_id: SessionId) -> Option<proto::ServerCapabilities> {
        let camera_entries = camera_access::visible_cameras(self, session_id)?;
        Some(self.state.event_subscriptions.capabilities(session_id, || {
            connection_capabilities(
                server_capabilities(&self.state, &camera_entries),
                session_id,
                self.access_session_capability(session_id),
            )
        }))
    }

    fn resolve_media_subscription(
        &self,
        request: &proto::SubscribeMedia,
    ) -> Result<MediaSubscriptionPlan, ControlHandlerError> {
        let media_kind = proto::MediaKind::try_from(request.kind).map_err(|_| {
            ControlHandlerError::new(proto::ErrorCode::InvalidRequest, "media kind is invalid")
        })?;
        if !matches!(
            media_kind,
            proto::MediaKind::Video | proto::MediaKind::Audio
        ) {
            return Err(ControlHandlerError::new(
                proto::ErrorCode::InvalidRequest,
                "only camera video and audio media subscriptions are supported",
            ));
        }
        let delivery_transport = proto::DeliveryTransport::try_from(
            request.requested_delivery_transport,
        )
        .map_err(|_| {
            ControlHandlerError::new(
                proto::ErrorCode::InvalidRequest,
                "video delivery transport is invalid",
            )
        })?;
        if !matches!(
            delivery_transport,
            proto::DeliveryTransport::Rtp | proto::DeliveryTransport::ReliableData
        ) {
            return Err(ControlHandlerError::new(
                proto::ErrorCode::InvalidRequest,
                "camera media requires RTP or reliable data delivery",
            ));
        }
        if media_kind == proto::MediaKind::Video
            && delivery_transport != proto::DeliveryTransport::Rtp
        {
            return Err(ControlHandlerError::new(
                proto::ErrorCode::InvalidRequest,
                "camera video requires RTP delivery",
            ));
        }
        if request.source_session_id.is_empty() {
            return Err(ControlHandlerError::new(
                proto::ErrorCode::InvalidRequest,
                "media source session is required",
            ));
        }
        let camera = self
            .state
            .camera_entries()
            .into_iter()
            .find(|camera| {
                proto_camera_source_session_with_wake(
                    &camera.info,
                    &self.state.webrtc,
                    camera.sleep_when_idle,
                )
                .is_some_and(|source| source.source_session_id == request.source_session_id)
            })
            .ok_or_else(|| {
                ControlHandlerError::new(
                    proto::ErrorCode::NotFound,
                    "media source session not found",
                )
            })?;
        let (privacy_active, _) = self
            .state
            .privacy
            .decision(&camera.info.id, chrono::Utc::now())
            .map_err(|_| {
                ControlHandlerError::new(
                    proto::ErrorCode::Unavailable,
                    "camera privacy policy is unavailable",
                )
            })?;
        if privacy_active {
            return Err(ControlHandlerError::new(
                proto::ErrorCode::Rejected,
                "camera privacy is active",
            ));
        }
        let camera_ip = camera.info.ip.parse().map_err(|_| {
            ControlHandlerError::new(
                proto::ErrorCode::Internal,
                "camera has an invalid IP address",
            )
        })?;
        if media_kind == proto::MediaKind::Audio {
            let source_session = proto_camera_source_session_with_wake(
                &camera.info,
                &self.state.webrtc,
                camera.sleep_when_idle,
            )
            .ok_or_else(|| {
                ControlHandlerError::new(
                    proto::ErrorCode::NotFound,
                    "camera audio source session not found",
                )
            })?;
            let audio = source_session.audio.ok_or_else(|| {
                ControlHandlerError::new(
                    proto::ErrorCode::NotFound,
                    "camera has no advertised audio variant",
                )
            })?;
            let selected_variant_id = if request.variant_id.is_empty() {
                audio
                    .variants
                    .iter()
                    .find(|variant| variant.variant_id == "main")
                    .or_else(|| audio.variants.first())
                    .map(|variant| variant.variant_id.clone())
                    .ok_or_else(|| {
                        ControlHandlerError::new(
                            proto::ErrorCode::NotFound,
                            "camera has no advertised audio variant",
                        )
                    })?
            } else {
                request.variant_id.clone()
            };
            let selected_variant = audio
                .variants
                .into_iter()
                .find(|variant| variant.variant_id == selected_variant_id)
                .ok_or_else(|| {
                    ControlHandlerError::new(proto::ErrorCode::NotFound, "audio variant not found")
                })?;
            let delivery_transport = proto::DeliveryTransport::try_from(
                request.requested_delivery_transport,
            )
            .map_err(|_| {
                ControlHandlerError::new(
                    proto::ErrorCode::InvalidRequest,
                    "audio delivery transport is invalid",
                )
            })?;
            if !selected_variant
                .delivery_transports
                .contains(&(delivery_transport as i32))
            {
                return Err(ControlHandlerError::new(
                    proto::ErrorCode::Unavailable,
                    "selected audio delivery transport is unavailable",
                ));
            }
            return Ok(MediaSubscriptionPlan {
                media_kind: proto::MediaKind::Audio,
                source_session_id: request.source_session_id.clone(),
                camera_ip,
                has_main_stream: true,
                has_sub_stream: false,
                recording_label: camera.recording_label,
                quality: StreamQuality::Auto,
                delivery_transport,
                codec: selected_variant.codec.ok_or_else(|| {
                    ControlHandlerError::new(
                        proto::ErrorCode::Internal,
                        "selected audio variant has no codec",
                    )
                })?,
                format: selected_variant.format.ok_or_else(|| {
                    ControlHandlerError::new(
                        proto::ErrorCode::Internal,
                        "selected audio variant has no format",
                    )
                })?,
                selected_variant_id,
            });
        }
        let live_sources = self.state.webrtc.live_video_sources(camera_ip);
        let (has_main_stream, has_sub_stream) = if live_sources.is_empty() && camera.sleep_when_idle
        {
            // Expose configured streams for sleeping cameras so acquiring a viewer wakes the camera.
            wake_stream_presence(&camera.info)
        } else {
            (
                live_sources
                    .iter()
                    .any(|source| source.stream == StreamKind::Main),
                live_sources
                    .iter()
                    .any(|source| source.stream == StreamKind::Sub),
            )
        };
        if !has_main_stream && !has_sub_stream {
            return Err(ControlHandlerError::new(
                proto::ErrorCode::NotFound,
                "camera has no advertised video variant",
            ));
        }
        let requested_quality =
            proto::VideoQuality::try_from(request.video_quality).map_err(|_| {
                ControlHandlerError::new(
                    proto::ErrorCode::InvalidRequest,
                    "video quality is invalid",
                )
            })?;
        let (quality, selected_variant_id) = if request.variant_id.is_empty() {
            match requested_quality {
                proto::VideoQuality::High => {
                    if has_main_stream {
                        (StreamQuality::High, "main".to_owned())
                    } else {
                        (StreamQuality::Low, "sub".to_owned())
                    }
                }
                proto::VideoQuality::Low => {
                    if has_sub_stream {
                        (StreamQuality::Low, "sub".to_owned())
                    } else {
                        (StreamQuality::High, "main".to_owned())
                    }
                }
                proto::VideoQuality::KeyframeOnly => {
                    if has_sub_stream {
                        (StreamQuality::KeyframeOnly, "sub".to_owned())
                    } else {
                        (StreamQuality::KeyframeOnly, "main".to_owned())
                    }
                }
                proto::VideoQuality::Auto => {
                    if has_sub_stream {
                        (StreamQuality::Auto, "sub".to_owned())
                    } else {
                        (StreamQuality::Auto, "main".to_owned())
                    }
                }
            }
        } else {
            if requested_quality != proto::VideoQuality::Auto {
                return Err(ControlHandlerError::new(
                    proto::ErrorCode::InvalidRequest,
                    "an exact video variant requires automatic quality",
                ));
            }
            match request.variant_id.as_str() {
                "main" if has_main_stream => (StreamQuality::High, "main".to_owned()),
                "sub" if has_sub_stream => (StreamQuality::Low, "sub".to_owned()),
                _ => {
                    return Err(ControlHandlerError::new(
                        proto::ErrorCode::NotFound,
                        "video variant not found",
                    ));
                }
            }
        };
        let selected_variant = proto_camera_source_session_with_wake(
            &camera.info,
            &self.state.webrtc,
            camera.sleep_when_idle,
        )
        .and_then(|source| source.video)
        .and_then(|video| {
            video
                .variants
                .into_iter()
                .find(|variant| variant.variant_id == selected_variant_id)
        })
        .ok_or_else(|| {
            ControlHandlerError::new(
                proto::ErrorCode::NotFound,
                "selected video variant is no longer available",
            )
        })?;
        if !selected_variant
            .delivery_transports
            .contains(&(delivery_transport as i32))
        {
            return Err(ControlHandlerError::new(
                proto::ErrorCode::Unavailable,
                "selected video delivery transport is unavailable",
            ));
        }
        let codec = selected_variant.codec.ok_or_else(|| {
            ControlHandlerError::new(
                proto::ErrorCode::Internal,
                "selected video variant has no codec",
            )
        })?;
        let format = selected_variant.format.ok_or_else(|| {
            ControlHandlerError::new(
                proto::ErrorCode::Internal,
                "selected video variant has no format",
            )
        })?;
        Ok(MediaSubscriptionPlan {
            media_kind: proto::MediaKind::Video,
            source_session_id: request.source_session_id.clone(),
            camera_ip,
            has_main_stream,
            has_sub_stream,
            recording_label: camera.recording_label,
            quality,
            delivery_transport,
            codec,
            format,
            selected_variant_id,
        })
    }
}

fn handle_talkback(
    server_state: &ServerState,
    session_id: SessionId,
    command: proto::TalkbackCommand,
) -> Result<proto::Notification, ControlCommandError> {
    session_lifecycle::admit(server_state, session_id, || {
        update_talkback(server_state, session_id, command)
    })
}

fn update_talkback(
    server_state: &ServerState,
    session_id: SessionId,
    command: proto::TalkbackCommand,
) -> Result<proto::Notification, ControlCommandError> {
    let state = match command.action {
        Some(talkback_command::Action::Start(start)) => {
            let target = start.target.ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "talkback start requires a target",
                )
            })?;
            // A replacement or withdrawal takes the same inventory lock exclusively.
            let entries = server_state
                .cameras
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let cameras = entries
                .iter()
                .map(|camera| talkback::CameraTarget {
                    source_id: camera.info.id.clone(),
                    groups: camera.groups.clone(),
                    enabled: camera.speaker_available(),
                })
                .collect::<Vec<_>>();
            let state = server_state
                .talkback
                .start(session_id, target, &cameras, &server_state.webrtc)
                .map_err(talkback_error)?;
            drop(entries);
            state
        }
        Some(talkback_command::Action::Stop(_)) => server_state
            .talkback
            .stop(session_id, &server_state.webrtc)
            .map_err(talkback_error)?,
        Some(talkback_command::Action::ForceStop(_)) => server_state
            .talkback
            .force_stop(session_id, &server_state.webrtc),
        None => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "talkback command requires start, stop, or force_stop",
            ));
        }
    };
    Ok(proto::Notification {
        event: Some(proto::notification::Event::TalkbackState(state)),
    })
}

fn camera_capability(
    state: &ServerState,
    entry: &CameraEntry,
    info: &CameraInfo,
) -> proto::CameraInfo {
    let mut camera = proto_camera_info(info, camera_control::ptz_capability(entry), &entry.groups);
    camera.sleep_when_idle = entry.sleep_when_idle;
    let (active, epoch, error) = match state.privacy.decision(&entry.info.id, chrono::Utc::now()) {
        Ok((active, epoch)) => (active, epoch, None),
        Err(error) => (true, u64::MAX, Some(error.to_string())),
    };
    let source = state
        .privacy_sources
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&entry.info.id)
        .copied();
    camera.privacy = Some(privacy_status(
        state.privacy.schedule(&entry.info.id).as_ref(),
        active,
        epoch,
        source,
        error,
    ));
    camera
}

fn server_capabilities(
    state: &ServerState,
    camera_entries: &[CameraEntry],
) -> proto::ServerCapabilities {
    let camera_info = camera_entries
        .iter()
        .map(|camera| state.camera_info(camera))
        .collect::<Vec<_>>();
    let cameras = camera_entries
        .iter()
        .zip(camera_info.iter())
        .map(|(entry, info)| camera_capability(state, entry, info))
        .collect();
    let source_sessions = camera_entries
        .iter()
        .zip(camera_info.iter())
        .filter_map(|(entry, camera)| {
            proto_camera_source_session_with_wake(camera, &state.webrtc, entry.sleep_when_idle).map(
                |mut source| {
                    source.event_types = native_events::with_publication_types(
                        native_events::reported_types(camera, &state.health.events),
                    );
                    source
                },
            )
        })
        .collect();
    let stored_media_sources = camera_info
        .iter()
        .filter_map(proto_camera_stored_media_source)
        .collect();
    proto::ServerCapabilities {
        revision: state.capabilities_revision.load(Ordering::Relaxed),
        cameras,
        source_sessions,
        stored_media_sources,
        self_source_session_id: String::new(),
        capability_ids: server_capability_ids(state),
        access_session: None,
    }
}

fn server_capability_ids(state: &ServerState) -> Vec<String> {
    let mut capability_ids = vec![
        "keeppeek.media-export.v1".to_owned(),
        "keeppeek.live-audio-timing.v1".to_owned(),
        "keeppeek.event-search".to_owned(),
        "keeppeek.event-publication.v1".to_owned(),
        "stored-media-keyframe-preview.v1".to_owned(),
        "keeppeek.stored-media-channels.v1".to_owned(),
        "keeppeek.stored-media-auto-stream.v1".to_owned(),
    ];
    if state.catalog.is_some() {
        capability_ids.push(stored_frame_step::CAPABILITY_ID.to_owned());
        capability_ids.push(timelapse::CAPABILITY_ID.to_owned());
        capability_ids.push(retention_bookmarks::CAPABILITY_ID.to_owned());
        if state.timelapse.encoder_available() {
            capability_ids.push(timelapse::EXPORT_CAPABILITY_ID.to_owned());
        }
    }
    if state.camera_config_path.is_some() {
        capability_ids.push(remote_relay::CAPABILITY_ID.to_owned());
    }
    if state.notifications.is_some() {
        capability_ids.push("keeppeek.rules.v1".to_owned());
        if state.cloud_notifications.is_some() && state.camera_config_path.is_some() {
            capability_ids.push(cloud_notifications::CAPABILITY_ID.to_owned());
        }
    }
    if let Ok(catalog) = event_search_catalog(state) {
        if state.camera_config_path.is_some() {
            capability_ids.push("keeppeek.local-archive.v1".to_owned());
            capability_ids.push("keeppeek.local-archive-retention.v1".to_owned());
        }
        capability_ids.push("keeppeek.event-workflow.v1".to_owned());
        capability_ids.push(event_search::ADVANCED_CAPABILITY_ID.to_owned());
        if catalog.semantic_search_available() {
            capability_ids.push(event_search::SEMANTIC_CAPABILITY_ID.to_owned());
        }
        if state.analytics.enabled() {
            capability_ids.push(analytics::CAPABILITY_ID.to_owned());
        }
        if cfg!(any(unix, windows)) {
            capability_ids.push("keeppeek.recording-maintenance.v1".to_owned());
        }
    }
    if state.event_forwarder.is_some() {
        capability_ids.push("keeppeek.mqtt-forwarder.v1".to_owned());
    }
    if state.homekit.is_some() {
        capability_ids.push(homekit_integration::CAPABILITY_ID.to_owned());
    }
    if state.camera_config_path.is_some() {
        capability_ids.push(sharing::CAPABILITY_ID.to_owned());
        capability_ids.push(sharing::RANGE_CAPABILITY_ID.to_owned());
        capability_ids.push(usage_reporting::CAPABILITY_ID.to_owned());
        capability_ids.push(mcp_access::CAPABILITY_ID.to_owned());
        capability_ids.push(peek_layouts::CAPABILITY_ID.to_owned());
        capability_ids.push(CONFIGURATION_CAPABILITY_ID.to_owned());
        capability_ids.push("keeppeek.recording.pre-roll.v1".to_owned());
        capability_ids.push("keeppeek.runtime-profiles.v1".to_owned());
        capability_ids.push("keeppeek.runtime-config.v1".to_owned());
    }
    if state.backup_manager.is_some() {
        capability_ids.push("keeppeek.backup.v1".to_owned());
    }
    if state.state_store_generic_enabled {
        capability_ids.push(state_store::CAPABILITY_ID.to_owned());
    }
    capability_ids.push("keeppeek.identity.v1".to_owned());
    capability_ids.push(camera_permissions::CAPABILITY_ID.to_owned());
    if state.catalog.is_some() {
        capability_ids.push(recorded_audio::CAPABILITY_ID.to_owned());
    }
    capability_ids
}

fn connection_capabilities(
    mut capabilities: proto::ServerCapabilities,
    session_id: SessionId,
    access_session: Option<proto::AccessSession>,
) -> proto::ServerCapabilities {
    capabilities.self_source_session_id = format!("webrtc-client-{session_id}");
    capabilities.source_sessions.insert(
        0,
        proto::SourceSession {
            source_session_id: capabilities.self_source_session_id.clone(),
            display_name: "WebRTC client".to_owned(),
            ..Default::default()
        },
    );
    capabilities.access_session = access_session;
    capabilities
}

fn camera_source_session_id(source_id: &str, generation: u64) -> String {
    format!("camera:{source_id}:{generation}")
}

#[cfg(test)]
fn proto_camera_source_session(
    camera: &CameraInfo,
    webrtc: &WebRtc,
) -> Option<proto::SourceSession> {
    proto_camera_source_session_with_wake(camera, webrtc, false)
}

fn wake_stream_presence(camera: &CameraInfo) -> (bool, bool) {
    let has_main = camera
        .profiles
        .iter()
        .any(|profile| profile.stream == "main");
    let has_sub = camera
        .profiles
        .iter()
        .any(|profile| profile.stream == "sub");
    if !has_main && !has_sub {
        (true, true)
    } else {
        (has_main, has_sub)
    }
}

fn wake_video_variants(camera: &CameraInfo) -> Vec<proto::MediaVariantCapability> {
    let (has_main, has_sub) = wake_stream_presence(camera);
    let mut variants = Vec::new();
    for (stream, enabled) in [("main", has_main), ("sub", has_sub)] {
        if !enabled {
            continue;
        }
        let profile = camera
            .profiles
            .iter()
            .find(|profile| profile.stream == stream);
        let codec = profile
            .and_then(|profile| profile.encoding.as_deref())
            .map(str::to_ascii_lowercase)
            .filter(|encoding| encoding.contains("265") || encoding.contains("hevc"))
            .map_or_else(|| "h264".to_owned(), |_| "h265".to_owned());
        let (width, height) = profile
            .and_then(|profile| profile.resolution.as_deref())
            .and_then(|resolution| resolution.split_once('x'))
            .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
            .unwrap_or((0, 0));
        variants.push(proto::MediaVariantCapability {
            variant_id: stream.to_owned(),
            codec: Some(proto::CodecDescriptor {
                name: codec,
                parameters: HashMap::new(),
            }),
            format: Some(proto::MediaDataFormat {
                format: Some(proto::media_data_format::Format::Video(
                    proto::VideoDataFormat {
                        width,
                        height,
                        decoder_config: Vec::new(),
                    },
                )),
            }),
            delivery_transports: vec![proto::DeliveryTransport::Rtp as i32],
            nominal_bitrate_bps: u64::from(
                profile
                    .and_then(|profile| profile.bitrate_kbps)
                    .unwrap_or(0),
            ) * 1_000,
            quality_rank: if stream == "main" { 2 } else { 1 },
            origin: proto::MediaVariantOrigin::Native as i32,
            lineage: Vec::new(),
        });
    }
    variants
}

pub(super) fn proto_camera_source_session_with_wake(
    camera: &CameraInfo,
    webrtc: &WebRtc,
    sleep_when_idle: bool,
) -> Option<proto::SourceSession> {
    let camera_ip = camera.ip.parse().ok()?;
    let live_sources = webrtc.live_video_sources(camera_ip);
    let live_audio_sources = webrtc.live_audio_sources(camera_ip);
    let mut variants = ["main", "sub"]
        .into_iter()
        .filter_map(|stream| {
            let live_source = live_sources
                .iter()
                .find(|source| source.stream.to_string() == stream)?;
            let profile = camera
                .profiles
                .iter()
                .find(|profile| profile.stream == stream);
            let codec = live_source.codec.to_owned();
            let profile_dimensions = profile
                .and_then(|profile| profile.resolution.as_deref())
                .and_then(|resolution| resolution.split_once('x'))
                .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)))
                .unwrap_or((0, 0));
            let (width, height) = if live_source.width > 0 && live_source.height > 0 {
                (live_source.width, live_source.height)
            } else {
                profile_dimensions
            };
            let delivery_transports = vec![proto::DeliveryTransport::Rtp as i32];
            Some(proto::MediaVariantCapability {
                variant_id: stream.to_owned(),
                codec: Some(proto::CodecDescriptor {
                    name: codec,
                    parameters: HashMap::new(),
                }),
                format: Some(proto::MediaDataFormat {
                    format: Some(proto::media_data_format::Format::Video(
                        proto::VideoDataFormat {
                            width,
                            height,
                            decoder_config: live_source.decoder_config.clone(),
                        },
                    )),
                }),
                delivery_transports,
                nominal_bitrate_bps: u64::from(
                    profile
                        .and_then(|profile| profile.bitrate_kbps)
                        .unwrap_or(0),
                ) * 1_000,
                quality_rank: if stream == "main" { 2 } else { 1 },
                origin: proto::MediaVariantOrigin::Native as i32,
                lineage: Vec::new(),
            })
        })
        .collect::<Vec<_>>();
    if variants.is_empty() && sleep_when_idle {
        // Advertise RTP variants while sleeping so viewers can subscribe and trigger wake.
        variants = wake_video_variants(camera);
    }
    let audio_variants = live_audio_sources
        .into_iter()
        .map(|source| {
            let delivery_transports = if source.codec == "aac" {
                vec![
                    proto::DeliveryTransport::Rtp as i32,
                    proto::DeliveryTransport::ReliableData as i32,
                ]
            } else {
                vec![proto::DeliveryTransport::Rtp as i32]
            };
            proto::MediaVariantCapability {
                variant_id: source.stream.to_string(),
                codec: Some(proto::CodecDescriptor {
                    name: source.codec.to_owned(),
                    parameters: HashMap::new(),
                }),
                format: Some(proto::MediaDataFormat {
                    format: Some(proto::media_data_format::Format::Audio(
                        proto::AudioDataFormat {
                            sample_rate_hz: source.sample_rate_hz,
                            channel_count: u32::from(source.channel_count),
                            decoder_config: source.decoder_config,
                        },
                    )),
                }),
                delivery_transports,
                nominal_bitrate_bps: 0,
                quality_rank: if source.stream == StreamKind::Main {
                    2
                } else {
                    1
                },
                origin: proto::MediaVariantOrigin::Native as i32,
                lineage: Vec::new(),
            }
        })
        .collect::<Vec<_>>();
    (!variants.is_empty() || !audio_variants.is_empty()).then(|| proto::SourceSession {
        source_session_id: camera_source_session_id(
            &camera.id,
            webrtc.camera_generation(camera_ip),
        ),
        source_id: camera.id.clone(),
        display_name: camera.name.clone().unwrap_or_else(|| camera.id.clone()),
        audio: (!audio_variants.is_empty()).then_some(proto::MediaStreamCapability {
            variants: audio_variants,
        }),
        video: Some(proto::MediaStreamCapability { variants }),
        data_payloads: Vec::new(),
        event_types: native_events::with_publication_types(native_events::event_types(camera)),
        publication_capabilities: Vec::new(),
    })
}

fn published_snapshot_capability() -> proto::EventAttachmentCapability {
    proto::EventAttachmentCapability {
        attachment_type: "snapshot".to_owned(),
        content_type: "image/jpeg".to_owned(),
        delivery_channels: vec![
            proto::DataChannelKind::ReliableData as i32,
            proto::DataChannelKind::UnreliableData as i32,
        ],
        maximum_count: 1,
        minimum_count: 1,
    }
}

fn proto_camera_stored_media_source(
    camera: &CameraInfo,
) -> Option<proto::StoredMediaSourceCapability> {
    let mut streams = camera
        .profiles
        .iter()
        .filter(|profile| matches!(profile.stream.as_str(), "main" | "sub"))
        .map(|profile| proto::StoredMediaStreamCapability {
            stream_id: profile.stream.clone(),
            content_type: "video/mp4".to_owned(),
            delivery_channels: vec![
                proto::DataChannelKind::ReliableData as i32,
                proto::DataChannelKind::UnreliableData as i32,
                proto::DataChannelKind::StoredMedia as i32,
                proto::DataChannelKind::StoredMediaScrub as i32,
            ],
        })
        .collect::<Vec<_>>();
    streams.sort_unstable_by(|left, right| left.stream_id.cmp(&right.stream_id));
    streams.dedup_by(|left, right| left.stream_id == right.stream_id);
    (!streams.is_empty()).then(|| proto::StoredMediaSourceCapability {
        source_id: camera.id.clone(),
        display_name: camera.name.clone().unwrap_or_else(|| camera.id.clone()),
        streams,
        data_payloads: Vec::new(),
    })
}

fn proto_camera_info(
    camera: &CameraInfo,
    ptz: proto::PtzCapability,
    group_ids: &[String],
) -> proto::CameraInfo {
    proto::CameraInfo {
        source_id: camera.id.clone(),
        display_name: camera.name.clone().unwrap_or_else(|| camera.id.clone()),
        manufacturer: camera.manufacturer.clone(),
        model: camera.model.clone(),
        firmware_version: camera.firmware_version.clone(),
        serial_number: camera.serial_number.clone(),
        hardware_id: camera.hardware_id.clone(),
        ip: Some(camera.ip.clone()),
        hostname: camera.hostname.clone(),
        mac_address: camera.mac_address.clone(),
        web_url: Some(camera.web_url.clone()),
        http_port: camera.ports.http.map(u32::from),
        https_port: camera.ports.https.map(u32::from),
        rtsp_port: camera.ports.rtsp.map(u32::from),
        onvif_port: camera.ports.onvif.map(u32::from),
        is_reolink: camera.is_reolink,
        device_capabilities: Some(proto::CameraDeviceCapabilities {
            audio: camera.capabilities.audio,
            events: camera.capabilities.events,
            recording: camera.capabilities.recording,
            analytics: camera.capabilities.analytics,
            imaging: camera.capabilities.imaging,
            two_way_audio: camera.capabilities.two_way_audio,
            quick_replies: camera
                .capabilities
                .quick_replies
                .iter()
                .map(proto_camera_audio_asset)
                .collect(),
            chimes: camera
                .capabilities
                .chimes
                .iter()
                .map(proto_camera_audio_asset)
                .collect(),
            talkback_duplex: match camera.capabilities.talkback_duplex {
                crate::cameras::TalkbackDuplexMode::Unknown => {
                    proto::TalkbackDuplexMode::Unspecified
                }
                crate::cameras::TalkbackDuplexMode::HalfDuplex => {
                    proto::TalkbackDuplexMode::HalfDuplex
                }
                crate::cameras::TalkbackDuplexMode::FullDuplex => {
                    proto::TalkbackDuplexMode::FullDuplex
                }
            } as i32,
            doorbell: camera.capabilities.doorbell.any().then(|| {
                let d = camera.capabilities.doorbell;
                proto::DoorbellCapabilities {
                    auto_reply: d.auto_reply,
                    doorbell_volumes: d.doorbell_volumes,
                    button_sound: d.button_sound,
                    doorbell_led: d.doorbell_led,
                    chime_settings: d.chime_settings,
                    hardwired_chime: d.hardwired_chime,
                }
            }),
            talkback: Some(proto_talkback_capability(&camera.capabilities.talkback)),
        }),
        ptz: Some(ptz),
        privacy: None,
        group_ids: group_ids.to_vec(),
        sleep_when_idle: false,
    }
}

fn proto_talkback_capability(
    talkback: &crate::cameras::TalkbackCapability,
) -> proto::TalkbackCapability {
    proto::TalkbackCapability {
        status: match talkback.status {
            crate::cameras::TalkbackStatus::Pending => proto::TalkbackStatus::Pending,
            crate::cameras::TalkbackStatus::Supported => proto::TalkbackStatus::Supported,
            crate::cameras::TalkbackStatus::Unsupported => proto::TalkbackStatus::Unsupported,
        } as i32,
        method: match talkback.method {
            None => proto::TalkbackMethod::Unspecified,
            Some(crate::cameras::TalkbackMethod::HikvisionIsapi) => {
                proto::TalkbackMethod::HikvisionIsapi
            }
            Some(crate::cameras::TalkbackMethod::DahuaCgi) => proto::TalkbackMethod::DahuaCgi,
            Some(crate::cameras::TalkbackMethod::Tapo8800) => proto::TalkbackMethod::Tapo8800,
            Some(crate::cameras::TalkbackMethod::TapoHub8800) => proto::TalkbackMethod::TapoHub8800,
            Some(crate::cameras::TalkbackMethod::ReolinkBaichuan) => {
                proto::TalkbackMethod::ReolinkBaichuan
            }
        } as i32,
        duplex: match talkback.duplex {
            crate::cameras::TalkbackDuplexMode::Unknown => proto::TalkbackDuplexMode::Unspecified,
            crate::cameras::TalkbackDuplexMode::HalfDuplex => proto::TalkbackDuplexMode::HalfDuplex,
            crate::cameras::TalkbackDuplexMode::FullDuplex => proto::TalkbackDuplexMode::FullDuplex,
        } as i32,
        codec: talkback.codec.clone(),
        label: talkback.label.clone(),
        reason: talkback.reason.clone(),
    }
}

fn proto_camera_audio_asset(asset: &crate::cameras::CameraAudioAsset) -> proto::CameraAudioAsset {
    proto::CameraAudioAsset {
        asset_id: asset.asset_id.clone(),
        display_name: asset.display_name.clone(),
    }
}

fn proto_privacy_schedule(schedule: &crate::privacy::PrivacySchedule) -> proto::PrivacySchedule {
    proto::PrivacySchedule {
        enabled: schedule.enabled,
        timezone: schedule.timezone.clone(),
        windows: schedule
            .windows
            .iter()
            .map(|window| proto::PrivacyWindow {
                weekdays: window.weekdays.iter().map(|day| u32::from(*day)).collect(),
                start: window.start.clone(),
                end: window.end.clone(),
            })
            .collect(),
        keep_camera_connected: Some(schedule.keep_camera_connected),
        temporary_override: schedule.temporary_override.as_ref().and_then(|override_| {
            Some(proto::PrivacyOverride {
                actor: override_.actor.clone(),
                reason: override_.reason.clone(),
                accepted_at_ms: chrono::DateTime::parse_from_rfc3339(&override_.accepted_at)
                    .ok()?
                    .timestamp_millis(),
                expires_at_ms: chrono::DateTime::parse_from_rfc3339(&override_.expires_at)
                    .ok()?
                    .timestamp_millis(),
            })
        }),
    }
}

fn privacy_status(
    schedule: Option<&crate::privacy::PrivacySchedule>,
    active: bool,
    epoch: u64,
    source: Option<PrivacySource>,
    mut error: Option<String>,
) -> proto::PrivacyStatus {
    let Some(schedule) = schedule else {
        return proto::PrivacyStatus {
            configured_source: proto::PrivacyEffectiveSource::None as i32,
            effective_source: proto::PrivacyEffectiveSource::None as i32,
            blocked_capabilities: Vec::new(),
            ..Default::default()
        };
    };
    let effective_source = if schedule
        .temporary_override
        .as_ref()
        .and_then(|override_| {
            chrono::DateTime::parse_from_rfc3339(&override_.accepted_at)
                .ok()
                .zip(chrono::DateTime::parse_from_rfc3339(&override_.expires_at).ok())
        })
        .is_some_and(|(accepted_at, expires_at)| {
            let now = chrono::Utc::now();
            now >= accepted_at && now < expires_at
        }) {
        proto::PrivacyEffectiveSource::Override
    } else {
        match source {
            Some(PrivacySource::Default) => proto::PrivacyEffectiveSource::Default,
            Some(PrivacySource::Camera) | None => proto::PrivacyEffectiveSource::Camera,
        }
    };
    let configured_source = match source {
        Some(PrivacySource::Default) => proto::PrivacyEffectiveSource::Default,
        Some(PrivacySource::Camera) | None => proto::PrivacyEffectiveSource::Camera,
    };
    let next_transition_at_ms = match schedule.next_transition(chrono::Utc::now()) {
        Ok(next_transition) => next_transition.map(|value| value.timestamp_millis()),
        Err(next_transition_error) => {
            if error.is_none() {
                error = Some(next_transition_error.to_string());
            }
            None
        }
    };
    proto::PrivacyStatus {
        configured: true,
        active,
        enabled: schedule.enabled,
        timezone: schedule.timezone.clone(),
        next_transition_at_ms,
        configured_source: configured_source as i32,
        effective_source: effective_source as i32,
        override_expires_at_ms: schedule.temporary_override.as_ref().and_then(|override_| {
            chrono::DateTime::parse_from_rfc3339(&override_.expires_at)
                .ok()
                .map(|value| value.timestamp_millis())
        }),
        override_actor: schedule
            .temporary_override
            .as_ref()
            .map(|override_| override_.actor.clone()),
        override_reason: schedule
            .temporary_override
            .as_ref()
            .map(|override_| override_.reason.clone()),
        blocked_capabilities: [
            "live_video",
            "live_audio",
            "recording",
            "snapshots",
            "event_attachments",
            "external_services",
            "group_publication",
            "ptz",
            "talkback",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        error,
        revision: epoch,
    }
}

fn privacy_override_active(
    schedule: Option<&crate::privacy::PrivacySchedule>,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    schedule
        .and_then(|schedule| schedule.temporary_override.as_ref())
        .and_then(|override_| {
            chrono::DateTime::parse_from_rfc3339(&override_.accepted_at)
                .ok()
                .zip(chrono::DateTime::parse_from_rfc3339(&override_.expires_at).ok())
        })
        .is_some_and(|(accepted_at, expires_at)| now >= accepted_at && now < expires_at)
}

impl ServerControlHandler {
    fn handle_configuration(
        &self,
        session_id: SessionId,
        principal: &ApiPrincipal,
        command: proto::ConfigurationCommand,
    ) -> Result<Option<control_ok::Result>, ControlCommandError> {
        configuration::dispatch_as(&self.state, session_id, principal, command).map(Some)
    }

    const fn new(state: ServerState, router_tx: FacadeSender<RouterMessage>) -> Self {
        Self { state, router_tx }
    }

    fn authorize_request(
        &self,
        session_id: SessionId,
        request: &proto::Request,
    ) -> Result<ApiPrincipal, (ControlCommandError, bool)> {
        let operation = access_operation(request.command.as_ref());
        let principal = self.authorize_api_session(
            session_id,
            required_access_role(request.command.as_ref()),
            operation,
        )?;
        camera_access::authorize_command(&self.state, &principal, request).map_err(|error| {
            self.state
                .access_metrics
                .authorization_denials
                .fetch_add(1, Ordering::Relaxed);
            record_access_audit(
                &self.state,
                i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                Some(&principal.id()),
                Some(principal.role),
                "command_denied",
                Some(operation),
                "camera_access_denied",
                self.session_classification(session_id),
            );
            (error, false)
        })?;
        Ok(principal)
    }

    fn access_session_capability(&self, session_id: SessionId) -> Option<proto::AccessSession> {
        if session_id.as_u64() == 0 {
            Some(proto::AccessSession {
                session_id: "0".to_owned(),
                principal_id: "local-administrator".to_owned(),
                display_name: "Local Administrator".to_owned(),
                role: proto::AccessRole::Administrator as i32,
                local: true,
                client_classification: ClientClassificationReason::DirectLocal.as_str().to_owned(),
                created_at_ms: 0,
                last_activity_at_ms: 0,
                absolute_expires_at_ms: i64::MAX,
                credential_expires_at_ms: None,
                authentication: Some(proto::AccessAuthentication {
                    method: proto::AccessAuthenticationMethod::TrustedLocal as i32,
                    ..Default::default()
                }),
            })
        } else {
            self.state
                .api_session_owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&session_id)
                .map(|session| proto_access_session(&self.state, session_id, session))
        }
    }

    fn authorize_api_session(
        &self,
        session_id: SessionId,
        required_role: AccessRole,
        operation: &'static str,
    ) -> Result<ApiPrincipal, (ControlCommandError, bool)> {
        self.check_api_session(session_id, required_role, operation, true)
    }

    fn check_api_session(
        &self,
        session_id: SessionId,
        required_role: AccessRole,
        operation: &'static str,
        client_activity: bool,
    ) -> Result<ApiPrincipal, (ControlCommandError, bool)> {
        if session_id.as_u64() == 0 {
            return Ok(ApiPrincipal::local(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        }
        let now_at = Instant::now();
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let mut sessions = self
            .state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(session) = sessions.get_mut(&session_id) else {
            drop(sessions);
            return Err(self.unknown_api_session(session_id, now_ms));
        };
        let credential_active =
            authentication::active(&self.state, &session.principal, now_at, now_ms);
        let expired = now_ms >= session.absolute_expires_at_ms
            || session.lifecycle.closed.load(Ordering::Acquire)
            || now_at.saturating_duration_since(session.last_activity)
                >= self.state.api_session_policy.idle_timeout
            || !credential_active;
        if expired {
            let session = session.clone();
            session.lifecycle.closed.store(true, Ordering::Release);
            drop(sessions);
            return Err(self.expired_api_session(session_id, &session, now_ms));
        }
        if !session.principal.role.permits(required_role) {
            let principal = session.principal.clone();
            let classification = session.classification;
            drop(sessions);
            return Err(self.insufficient_api_role(&principal, classification, operation, now_ms));
        }
        if !client_activity {
            return Ok(session.principal.clone());
        }
        session.last_activity = now_at;
        session.last_activity_at_ms = now_ms;
        if !authentication::touch(&self.state, &session.principal, now_at) {
            return Err((
                ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    401,
                    "API session expired or was revoked",
                ),
                true,
            ));
        }
        Ok(session.principal.clone())
    }

    fn unknown_api_session(
        &self,
        session_id: SessionId,
        now_ms: i64,
    ) -> (ControlCommandError, bool) {
        self.state
            .access_metrics
            .authorization_denials
            .fetch_add(1, Ordering::Relaxed);
        record_access_audit(
            &self.state,
            now_ms,
            None,
            None,
            "command_denied",
            Some(&session_id.to_string()),
            "unknown_session",
            ClientClassificationReason::UnknownSession,
        );
        (
            ControlCommandError::new(
                proto::ErrorCode::Rejected,
                401,
                "API session is unavailable",
            ),
            false,
        )
    }

    fn expired_api_session(
        &self,
        session_id: SessionId,
        session: &ApiSessionRecord,
        now_ms: i64,
    ) -> (ControlCommandError, bool) {
        close_api_session(&self.state, session_id);
        self.state
            .access_metrics
            .sessions_revoked_or_expired
            .fetch_add(1, Ordering::Relaxed);
        record_access_audit(
            &self.state,
            now_ms,
            Some(&session.principal.id()),
            Some(session.principal.role),
            "command_denied",
            Some(&session_id.to_string()),
            "expired_or_revoked_session",
            session.classification.reason,
        );
        (
            ControlCommandError::new(
                proto::ErrorCode::Rejected,
                401,
                "API session expired or was revoked",
            ),
            true,
        )
    }

    fn insufficient_api_role(
        &self,
        principal: &ApiPrincipal,
        classification: ClientClassification,
        operation: &'static str,
        now_ms: i64,
    ) -> (ControlCommandError, bool) {
        self.state
            .access_metrics
            .authorization_denials
            .fetch_add(1, Ordering::Relaxed);
        record_access_audit(
            &self.state,
            now_ms,
            Some(&principal.id()),
            Some(principal.role),
            "command_denied",
            Some(operation),
            "insufficient_role",
            classification.reason,
        );
        (
            ControlCommandError::new(
                proto::ErrorCode::Rejected,
                403,
                "Administrator role is required for this operation",
            ),
            false,
        )
    }

    fn handle_publish_event(
        &self,
        session_id: SessionId,
        command: proto::PublishEvent,
    ) -> Result<(), ControlCommandError> {
        let event = command.event.ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "published event is missing",
            )
        })?;
        validate_client_id(&event.event_id, "event ID")?;
        validate_client_id(&event.source_id, "event source ID")?;
        if event.revision == 0 {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "published event revision must be at least one",
            ));
        }
        if event.subscription_id.is_some() || !event.attachments.is_empty() {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "envelope-only event publication cannot include subscription or attachment data",
            ));
        }
        if event.canonical_attachment_id.is_some() || event.bounding_box_attachment_id.is_some() {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "envelope-only event publication cannot reference attachments",
            ));
        }
        if !PUBLISHED_DETECTION_EVENT_TYPES.contains(&event.event_type.as_str()) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::UnsupportedRequest,
                400,
                "published event type must be person or vehicle",
            ));
        }
        if let Some(media_kind) = event.media_kind
            && proto::MediaKind::try_from(media_kind) != Ok(proto::MediaKind::Video)
        {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "published detection media kind must be video",
            ));
        }
        let source_session_id = event.source_session_id.as_deref().ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "published event source session is missing",
            )
        })?;
        let camera = self
            .state
            .camera_entries()
            .into_iter()
            .find(|camera| camera.info.id == event.source_id)
            .ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::NotFound,
                    404,
                    "published event source was not found",
                )
            })?;
        if proto_camera_source_session_with_wake(
            &camera.info,
            &self.state.webrtc,
            camera.sleep_when_idle,
        )
        .is_none_or(|source| source.source_session_id != source_session_id)
        {
            return Err(ControlCommandError::new(
                proto::ErrorCode::NotFound,
                404,
                "published event source session is not active",
            ));
        }
        // Check rate limits after validating the camera/session identity so bogus source IDs
        // cannot fill the per-session tracked source bucket cap.
        if !self
            .state
            .event_rate_limit
            .check_publish_event(session_id, &event.source_id)
        {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Rejected,
                429,
                "event publication rate limit exceeded",
            ));
        }
        let start_time_ms = required_timestamp_ms(event.start_time.as_ref(), "event start time")?;
        let end_time_ms = event
            .end_time
            .as_ref()
            .map(|timestamp| required_timestamp_ms(Some(timestamp), "event end time"))
            .transpose()?;
        if end_time_ms.is_some_and(|end| end < start_time_ms) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event end time precedes its start time",
            ));
        }
        if event
            .confidence
            .is_some_and(|confidence| !confidence.is_finite() || !(0.0..=1.0).contains(&confidence))
        {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event confidence must be between zero and one",
            ));
        }
        let bbox = event
            .bounding_box
            .as_ref()
            .map(|bbox| [bbox.x, bbox.y, bbox.width, bbox.height]);
        if bbox.is_some_and(|[x, y, width, height]| {
            [x, y, width, height]
                .into_iter()
                .any(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
                || x + width > 1.0
                || y + height > 1.0
        }) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event bounding box must be normalized within the frame",
            ));
        }
        if !event_publication::text_and_payload_valid(&event) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "published event text or payload is invalid",
            ));
        }
        let payload = event_publication::json_payload(event.payload.as_ref()).map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "published event payload is invalid",
            )
        })?;
        let stream = event
            .payload
            .as_ref()
            .and_then(|payload| payload.fields.get("stream_id"))
            .and_then(|value| value.kind.as_ref())
            .and_then(|kind| match kind {
                prost_types::value::Kind::StringValue(stream) => Some(stream.as_str()),
                _ => None,
            })
            .filter(|stream| matches!(*stream, "main" | "sub"))
            .map(str::to_owned);
        let object = event
            .object
            .as_ref()
            .map(event_publication::proto_event_object_to_metadata)
            .transpose()
            .map_err(|message| {
                ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
            })?;
        let related_objects =
            event_publication::proto_related_objects_to_metadata(&event.related_objects).map_err(
                |message| ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message),
            )?;
        let scene = event
            .scene
            .as_ref()
            .map(event_publication::proto_scene_to_metadata)
            .transpose()
            .map_err(|message| {
                ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
            })?;
        let icon =
            crate::storage::metadata::event_icon(event.icon_key.as_deref(), &event.event_type);
        let mut published_event = event.clone();
        let stored_event = TimelineEvent {
            id: event.event_id,
            revision: event.revision,
            camera_id: event.source_id,
            stream,
            source: EventSource::KeepPeek,
            kind: event.event_type,
            start_time_ms,
            end_time_ms,
            confidence: event.confidence,
            bbox,
            bbox_attachment_id: None,
            zone: event.zone,
            text: event.text,
            payload,
            attachments: Vec::new(),
            canonical_attachment_id: None,
            icon_key: icon.key.to_owned(),
            rejected_icon_key: icon.rejected,
            thumbnail_filename: None,
            object,
            related_objects,
            scene,
        };
        let events = self.state.events.as_ref().ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "event storage is unavailable",
            )
        })?;
        if let Some(existing) = events.event_by_id(&stored_event.id).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                format!("unable to read existing event: {error}"),
            )
        })? {
            if existing == stored_event {
                if let Err(error) = self.forward_published_event(&existing, start_time_ms) {
                    tracing::warn!(
                        message = %error.message,
                        "committed event MQTT retry failed"
                    );
                }
                return Ok(());
            }
            if stored_event.revision <= existing.revision
                || stored_event.camera_id != existing.camera_id
                || stored_event.source != existing.source
            {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    409,
                    "event ID already exists with different content",
                ));
            }
            return self.commit_publish_event(
                events,
                &mut published_event,
                stored_event,
                start_time_ms,
                "unable to update published event",
            );
        }
        if stored_event.revision != 1 {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "new published event revision must be one",
            ));
        }
        self.commit_publish_event(
            events,
            &mut published_event,
            stored_event,
            start_time_ms,
            "unable to store published event",
        )
    }

    fn commit_publish_event(
        &self,
        events: &EventStore,
        published_event: &mut proto::Event,
        stored_event: TimelineEvent,
        start_time_ms: i64,
        context: &'static str,
    ) -> Result<(), ControlCommandError> {
        match events.insert_preserving_attachments(stored_event.clone()) {
            Ok(committed) => {
                // Copy any atomically preserved attachments/thumbnail descriptors onto the wire event.
                if !committed.attachments.is_empty() {
                    published_event.attachments = committed
                        .attachments
                        .iter()
                        .map(|attachment| proto::EventAttachmentDescriptor {
                            attachment_id: attachment.id.clone(),
                            attachment_type: attachment.attachment_type.clone(),
                            content_type: attachment.content_type.clone(),
                            byte_len: attachment.byte_len,
                            ordinal: attachment.ordinal,
                            timestamp: attachment.timestamp_ms.map(millis_timestamp),
                            text: attachment.text.clone(),
                        })
                        .collect();
                }
                published_event.canonical_attachment_id = committed.canonical_attachment_id.clone();
                published_event.bounding_box_attachment_id = committed.bbox_attachment_id.clone();
                self.state.event_rate_limit.record_publish_event_accepted();
                if let Some(camera_ip) = self
                    .state
                    .camera_entries()
                    .into_iter()
                    .find(|entry| entry.info.id == committed.camera_id)
                    .and_then(|entry| entry.info.ip.parse::<std::net::IpAddr>().ok())
                {
                    let label = committed
                        .object
                        .as_ref()
                        .map_or(committed.kind.as_str(), |obj| obj.class_name.as_str());
                    self.state.webrtc.live_metadata().record_motion_object(
                        camera_ip,
                        label,
                        committed.end_time_ms.is_none(),
                        std::time::Instant::now(),
                    );
                }
                self.route_committed_event(published_event.clone(), committed, None);
                Ok(())
            }
            Err(error) => {
                // Classify concurrent publish races instead of returning 503.
                if let Ok(Some(current)) = events.event_by_id(&stored_event.id) {
                    if current == stored_event {
                        if let Err(fwd_error) =
                            self.forward_published_event(&current, start_time_ms)
                        {
                            tracing::warn!(
                                message = %fwd_error.message,
                                "committed event MQTT retry failed"
                            );
                        }
                        return Ok(());
                    }
                    if stored_event.revision <= current.revision
                        || stored_event.camera_id != current.camera_id
                        || stored_event.source != current.source
                    {
                        return Err(ControlCommandError::new(
                            proto::ErrorCode::Rejected,
                            409,
                            "event ID already exists with different content",
                        ));
                    }
                }
                Err(ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    503,
                    format!("{context}: {error}"),
                ))
            }
        }
    }

    fn forward_published_event(
        &self,
        event: &TimelineEvent,
        occurred_at_ms: i64,
    ) -> Result<(), ControlCommandError> {
        let Some(forwarder) = &self.state.event_forwarder else {
            return Ok(());
        };
        let transition = if event.revision > 1 {
            crate::event_forwarder::model::EventTransition::Updated
        } else {
            crate::event_forwarder::model::EventTransition::Created
        };
        forwarder
            .publish_timeline(event, transition, occurred_at_ms)
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    503,
                    format!("event was stored but MQTT forwarding is unavailable: {error}"),
                )
            })
    }

    fn route_committed_event(
        &self,
        mut event: proto::Event,
        timeline_event: TimelineEvent,
        attachment_bytes: Option<Arc<[u8]>>,
    ) {
        event.origin = proto::EventOrigin::Keeppeek as i32;
        event.icon_key = Some(timeline_event.icon_key.clone());
        event.rejected_icon_key = timeline_event.rejected_icon_key.clone();
        event.image_availability = if timeline_event.canonical_attachment_id.is_none() {
            proto::EventImageAvailability::None as i32
        } else if attachment_bytes.is_some()
            || self.state.events.as_ref().is_some_and(|store| {
                timeline_event
                    .canonical_attachment()
                    .is_some_and(crate::storage::metadata::is_supported_event_image)
                    && store
                        .thumbnail_path(&timeline_event.camera_id, &timeline_event.id)
                        .ok()
                        .flatten()
                        .is_some()
            })
        {
            proto::EventImageAvailability::Available as i32
        } else {
            proto::EventImageAvailability::Unavailable as i32
        };
        if let Err(error) =
            self.forward_published_event(&timeline_event, timeline_event.start_time_ms)
        {
            tracing::warn!(message = %error.message, "committed event MQTT fanout failed");
        }
        event_subscription::publish(&self.state, &event, attachment_bytes.clone());
        let Some(notifications) = &self.state.notifications else {
            return;
        };
        if !matches!(
            self.state
                .privacy
                .decision(&timeline_event.camera_id, chrono::Utc::now()),
            Ok((false, _))
        ) {
            return;
        }
        let trigger = if timeline_event.end_time_ms.is_some() {
            crate::notifications::model::Trigger::EventEnded
        } else if timeline_event.revision <= 1 {
            crate::notifications::model::Trigger::EventCreated
        } else {
            crate::notifications::model::Trigger::EventUpdated
        };
        let stage = if timeline_event.end_time_ms.is_some()
            || timeline_event.canonical_image_available()
            || attachment_bytes.is_some()
        {
            Stage::Enriched
        } else {
            Stage::Preliminary
        };
        let source_name = self
            .state
            .camera_entries()
            .into_iter()
            .find(|entry| entry.info.id == timeline_event.camera_id)
            .and_then(|entry| entry.info.name)
            .filter(|name| !name.is_empty());
        let attachment_path = self
            .state
            .events
            .as_ref()
            .and_then(|store| {
                store
                    .thumbnail_path(&timeline_event.camera_id, &timeline_event.id)
                    .ok()
                    .flatten()
            })
            .map(|path| path.to_string_lossy().into_owned());
        let duration_ms = timeline_event.end_time_ms.and_then(|end_time_ms| {
            u64::try_from(end_time_ms.saturating_sub(timeline_event.start_time_ms)).ok()
        });
        let event_kind = timeline_event
            .object
            .as_ref()
            .map(|obj| obj.class_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| timeline_event.kind.clone());
        let deep_link =
            crate::keeppeek::event_deep_link(&timeline_event.camera_id, &timeline_event.id);
        let occurred_at_ms = timeline_event
            .end_time_ms
            .unwrap_or(timeline_event.start_time_ms);
        notifications.publish(crate::notifications::model::Candidate {
            trigger,
            source_id: timeline_event.camera_id.clone(),
            source_name,
            source_identity: timeline_event.id.clone(),
            lifecycle: crate::notifications::Lifecycle::Event,
            event_kind: Some(event_kind),
            payload: None,
            group_ids: Vec::new(),
            zone: timeline_event.zone.clone(),
            confidence: timeline_event.confidence,
            attachment_path,
            canonical_attachment: timeline_event.canonical_attachment().cloned(),
            icon_key: Some(timeline_event.icon_key.clone()),
            image_available: timeline_event.canonical_image_available(),
            duration_ms,
            severity: crate::notifications::model::Severity::Info,
            reviewed: None,
            bookmarked: None,
            privacy_active: false,
            revision: timeline_event.revision,
            stage,
            occurred_at_ms,
            deep_link,
        });
    }

    fn camera_database(&self) -> Result<&CameraDatabase, ControlCommandError> {
        self.state.camera_database.as_deref().ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "camera catalog is unavailable",
            )
        })
    }

    fn handle_notification_rules(
        &self,
        session_id: SessionId,
        command: proto::NotificationRuleCommand,
    ) -> Result<control_ok::Result, ControlCommandError> {
        let principal_id = self.notification_principal(session_id)?;
        let principal_id = principal_id.as_str();
        let notifications = self.state.notifications.as_ref().ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "notification runtime is unavailable",
            )
        })?;
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let result = match command.action {
            Some(notification_rule_command::Action::ListRules(_)) => {
                let rules = notifications
                    .rules(principal_id)
                    .map_err(|error| notification_command_error("list rules", error, false))?
                    .into_iter()
                    .map(proto_notification_rule_record)
                    .collect::<anyhow::Result<Vec<_>>>()
                    .map_err(|error| notification_command_error("encode rules", error, false))?;
                notification_rule_result::Result::Rules(proto::NotificationRuleList { rules })
            }
            Some(notification_rule_command::Action::SaveDraft(request)) => {
                if request.definition_json.len() > MAX_NOTIFICATION_RULE_JSON_BYTES {
                    return Err(ControlCommandError::new(
                        proto::ErrorCode::InvalidRequest,
                        413,
                        "notification rule definition is too large",
                    ));
                }
                let mut definition: serde_json::Value =
                    serde_json::from_str(&request.definition_json).map_err(|_| {
                        ControlCommandError::new(
                            proto::ErrorCode::InvalidRequest,
                            400,
                            "notification rule definition is invalid",
                        )
                    })?;
                let rule_id = definition
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        ControlCommandError::new(
                            proto::ErrorCode::InvalidRequest,
                            400,
                            "notification rule definition has no rule ID",
                        )
                    })?;
                let existing = notifications
                    .rules(principal_id)
                    .map_err(|error| notification_command_error("load rule draft", error, false))?
                    .into_iter()
                    .find(|record| record.id == rule_id);
                restore_notification_destinations(&mut definition, existing.as_ref())?;
                let mut rule: NotificationRule =
                    serde_json::from_value(definition).map_err(|_| {
                        ControlCommandError::new(
                            proto::ErrorCode::InvalidRequest,
                            400,
                            "notification rule definition is invalid",
                        )
                    })?;
                rule.owner_id = principal_id.to_owned();
                let record = notifications
                    .save_draft(rule, request.expected_draft_revision, now_ms)
                    .map_err(|error| notification_command_error("save draft", error, true))?;
                notification_rule_result::Result::Rule(
                    proto_notification_rule_record(record).map_err(|error| {
                        notification_command_error("encode saved rule", error, false)
                    })?,
                )
            }
            Some(notification_rule_command::Action::Activate(request)) => {
                validate_client_id(&request.rule_id, "notification rule ID")?;
                let record = notifications
                    .activate(
                        request.rule_id,
                        principal_id,
                        request.expected_active_revision,
                        request.expected_draft_revision,
                        now_ms,
                    )
                    .map_err(|error| notification_command_error("activate rule", error, true))?;
                notification_rule_result::Result::Rule(
                    proto_notification_rule_record(record).map_err(|error| {
                        notification_command_error("encode activated rule", error, false)
                    })?,
                )
            }
            Some(notification_rule_command::Action::Delete(request)) => {
                validate_client_id(&request.rule_id, "notification rule ID")?;
                notifications
                    .delete(
                        request.rule_id.clone(),
                        principal_id,
                        request.expected_active_revision,
                        request.expected_draft_revision,
                        now_ms,
                    )
                    .map_err(|error| notification_command_error("delete rule", error, false))?;
                notification_rule_result::Result::Mutation(proto::NotificationMutationResult {
                    logical_id: request.rule_id,
                })
            }
            Some(notification_rule_command::Action::Test(request)) => {
                validate_client_id(&request.rule_id, "notification rule ID")?;
                let summary = notifications
                    .test_rule(request.rule_id, principal_id, now_ms)
                    .map_err(|error| notification_command_error("test rule", error, true))?;
                notification_rule_result::Result::Test(proto::NotificationTestResult {
                    matched_rules: summary.matched,
                    created_notifications: summary.created,
                    queued_attempts: summary.queued_attempts,
                })
            }
            Some(notification_rule_command::Action::GetInbox(request)) => {
                let inbox = notifications
                    .inbox(
                        principal_id,
                        notification_page_limit(request.limit),
                        camera_access::for_session(&self.state, session_id)?,
                    )
                    .map_err(|error| notification_command_error("load inbox", error, false))?;
                notification_rule_result::Result::Inbox(proto_notification_inbox(inbox))
            }
            Some(notification_rule_command::Action::GetHistory(request)) => {
                let groups = notifications
                    .history(
                        principal_id,
                        notification_page_limit(request.limit),
                        camera_access::for_session(&self.state, session_id)?,
                    )
                    .map_err(|error| notification_command_error("load history", error, false))?;
                notification_rule_result::Result::History(proto::NotificationHistory {
                    groups: groups
                        .into_iter()
                        .map(proto_notification_history_group)
                        .collect(),
                })
            }
            Some(notification_rule_command::Action::MarkSeen(request)) => {
                validate_client_id(&request.logical_id, "logical notification ID")?;
                notifications
                    .mark_seen(request.logical_id.clone(), principal_id, now_ms)
                    .map_err(|error| {
                        notification_command_error("mark notification seen", error, false)
                    })?;
                notification_rule_result::Result::Mutation(proto::NotificationMutationResult {
                    logical_id: request.logical_id,
                })
            }
            Some(notification_rule_command::Action::Acknowledge(request)) => {
                validate_client_id(&request.logical_id, "logical notification ID")?;
                notifications
                    .acknowledge(request.logical_id.clone(), principal_id, now_ms)
                    .map_err(|error| {
                        notification_command_error("acknowledge notification", error, false)
                    })?;
                notification_rule_result::Result::Mutation(proto::NotificationMutationResult {
                    logical_id: request.logical_id,
                })
            }
            Some(notification_rule_command::Action::Clear(request)) => {
                validate_client_id(&request.logical_id, "logical notification ID")?;
                notifications
                    .clear(request.logical_id.clone(), principal_id, now_ms)
                    .map_err(|error| {
                        notification_command_error("clear notification", error, false)
                    })?;
                notification_rule_result::Result::Mutation(proto::NotificationMutationResult {
                    logical_id: request.logical_id,
                })
            }
            Some(notification_rule_command::Action::ClearScope(request)) => {
                let scope = match request.scope {
                    Some(proto::clear_notifications::Scope::All(true)) => ClearScope::All,
                    Some(proto::clear_notifications::Scope::RuleId(rule_id)) => {
                        validate_client_id(&rule_id, "notification rule ID")?;
                        ClearScope::Rule(rule_id)
                    }
                    Some(proto::clear_notifications::Scope::BeforeMs(before_ms)) => {
                        ClearScope::Before(before_ms)
                    }
                    Some(proto::clear_notifications::Scope::All(false)) | None => {
                        return Err(ControlCommandError::new(
                            proto::ErrorCode::InvalidRequest,
                            400,
                            "notification clear scope is required",
                        ));
                    }
                };
                let cleared_count = notifications
                    .clear_scope(principal_id, scope, now_ms)
                    .map_err(|error| {
                        notification_command_error("clear notifications", error, false)
                    })?;
                notification_rule_result::Result::Cleared(proto::NotificationClearResult {
                    cleared_count,
                })
            }
            None => {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "notification rule command has no action",
                ));
            }
        };
        Ok(control_ok::Result::NotificationRuleResult(
            proto::NotificationRuleResult {
                result: Some(result),
            },
        ))
    }

    fn notification_principal(&self, session_id: SessionId) -> Result<String, ControlCommandError> {
        if session_id.as_u64() == 0 {
            return Ok("local-administrator".to_owned());
        }
        let owners = self
            .state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        owners
            .get(&session_id)
            .map(|session| session.principal.id())
            .ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    403,
                    "notification commands require an authenticated API session",
                )
            })
    }

    fn handle_camera_control(
        &self,
        session_id: SessionId,
        principal: &ApiPrincipal,
        command: proto::CameraControlCommand,
    ) -> Result<(control_ok::Result, Vec<OutboundDataMessage>), ControlCommandError> {
        if let Some(camera_control_command::Action::GetSnapshot(request)) = command.action {
            return camera_snapshot::handle_get_camera_snapshot(&self.state, principal, request);
        }
        let result = self.handle_camera_control_inline(session_id, principal, command)?;
        Ok((result, Vec::new()))
    }

    fn handle_camera_control_inline(
        &self,
        session_id: SessionId,
        _principal: &ApiPrincipal,
        command: proto::CameraControlCommand,
    ) -> Result<control_ok::Result, ControlCommandError> {
        match command.action {
            Some(camera_control_command::Action::Ptz(command)) => {
                self.handle_ptz(session_id, command)
            }
            Some(camera_control_command::Action::GetMotionDetection(request)) => {
                let Some(camera) = self.state.camera(&request.source_id) else {
                    return Err(ControlCommandError::new(
                        proto::ErrorCode::NotFound,
                        404,
                        "camera not found",
                    ));
                };
                // Camera Details polls motion detection on load, so this retries incomplete identification cleanly.
                if camera.info.model.is_none() {
                    camera_metadata::enqueue_if_incomplete(&self.state, &camera.info.id);
                }
                let discovered = camera_control::discovered_kinds_for_camera(&self.state, &camera);
                Ok(control_ok::Result::MotionDetectionResult(
                    proto_motion_detection(camera_control::status(&camera, &discovered)),
                ))
            }
            Some(camera_control_command::Action::SetMotionDetection(update)) => {
                let result = set_camera_motion(
                    &self.state,
                    &update.source_id,
                    update.enabled,
                    update.detection_type.as_deref(),
                )?;
                Ok(control_ok::Result::MotionDetectionResult(
                    proto_motion_detection(result),
                ))
            }
            Some(camera_control_command::Action::SetManufacturer(update)) => {
                let manufacturer = match update.manufacturer.and_then(|update| update.value) {
                    Some(optional_string_update::Value::Set(manufacturer)) => Some(manufacturer),
                    Some(optional_string_update::Value::Clear(true)) => None,
                    Some(optional_string_update::Value::Clear(false)) | None => {
                        return Err(ControlCommandError::new(
                            proto::ErrorCode::InvalidRequest,
                            400,
                            "manufacturer update must set or clear the override",
                        ));
                    }
                };
                let camera = set_camera_manufacturer(&self.state, &update.source_id, manufacturer)?;
                Ok(control_ok::Result::CameraManufacturerResult(
                    proto::CameraManufacturerResult {
                        source_id: camera.id,
                        manufacturer: camera.manufacturer,
                    },
                ))
            }
            Some(camera_control_command::Action::PlayQuickReply(request)) => {
                play_camera_audio_asset(&self.state, &request.source_id, &request.asset_id, true)?;
                Ok(control_ok::Result::CameraAudioPlaybackResult(
                    proto::CameraAudioPlaybackResult {
                        source_id: request.source_id,
                        asset_id: request.asset_id,
                        kind: "quick_reply".to_owned(),
                    },
                ))
            }
            Some(camera_control_command::Action::PlayChime(request)) => {
                play_camera_audio_asset(&self.state, &request.source_id, &request.asset_id, false)?;
                Ok(control_ok::Result::CameraAudioPlaybackResult(
                    proto::CameraAudioPlaybackResult {
                        source_id: request.source_id,
                        asset_id: request.asset_id,
                        kind: "chime".to_owned(),
                    },
                ))
            }
            Some(camera_control_command::Action::GetSnapshot(_)) => unreachable!(),
            Some(camera_control_command::Action::GetDoorbellSettings(request)) => {
                camera_control::handle_get_doorbell_settings(&self.state, &request)
            }
            Some(camera_control_command::Action::SetDoorbellSettings(request)) => {
                camera_control::handle_set_doorbell_settings(&self.state, &request)
            }
            Some(camera_control_command::Action::GetChimeSettings(request)) => {
                camera_control::handle_get_chime_settings(&self.state, &request)
            }
            Some(camera_control_command::Action::SetChimeSettings(request)) => {
                camera_control::handle_set_chime_settings(&self.state, &request)
            }
            None => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "camera control command has no action",
            )),
        }
    }

    fn handle_ptz(
        &self,
        session_id: SessionId,
        command: proto::PtzCommand,
    ) -> Result<control_ok::Result, ControlCommandError> {
        camera_control::handle_ptz(&self.state, session_id, command)
    }

    fn handle_camera_configuration(
        &self,
        session_id: SessionId,
        command: proto::CameraConfigurationCommand,
    ) -> Result<control_ok::Result, ControlCommandError> {
        match command.action {
            Some(camera_configuration_command::Action::Get(_)) => {
                let _configuration_update = self
                    .state
                    .config_update
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let configuration_revision = camera_configuration_revision(&self.state)?;
                Ok(control_ok::Result::CameraConfigurationResult(
                    proto::CameraConfigurationResult {
                        camera: None,
                        restart_required: false,
                        removed: false,
                        cameras: camera_settings(&self.router_tx, &self.state)
                            .into_iter()
                            .map(proto_camera_settings)
                            .collect(),
                        configuration_revision,
                    },
                ))
            }
            Some(camera_configuration_command::Action::Discover(request)) => {
                camera_discovery::discover(&self.state, &self.router_tx, session_id, request)
            }
            Some(camera_configuration_command::Action::GetDiscovery(request)) => {
                camera_discovery::get(&self.state, &self.router_tx, session_id, request)
            }
            Some(camera_configuration_command::Action::CancelDiscovery(request)) => {
                camera_discovery::cancel(&self.state, &self.router_tx, session_id, request)
            }
            Some(camera_configuration_command::Action::ProbeStreams(request)) => {
                self.handle_camera_stream_probe(request)
            }
            Some(camera_configuration_command::Action::ProbeLogin(request)) => {
                camera_login_probe::probe_camera_login(&self.state, request)
            }
            Some(camera_configuration_command::Action::GetCatalog(_)) => {
                Ok(control_ok::Result::CameraCatalogInfo(
                    proto_camera_catalog_info(self.camera_database()?),
                ))
            }
            Some(camera_configuration_command::Action::GetOnboardingDefaults(_)) => {
                let defaults = self
                    .state
                    .camera_config_path
                    .as_deref()
                    .map(config::load_camera_defaults)
                    .transpose()
                    .map_err(|error| {
                        ControlCommandError::new(
                            proto::ErrorCode::Internal,
                            500,
                            format!("unable to load camera credential defaults: {error}"),
                        )
                    })?
                    .unwrap_or_default();
                let mut networks =
                    crate::cameras::camera_discovery_networks().unwrap_or_else(|error| {
                        tracing::debug!(%error, "camera discovery networks are unavailable");
                        Vec::new()
                    });
                networks = camera_discovery::prefer_configured_networks(
                    networks,
                    self.state
                        .camera_entries()
                        .into_iter()
                        .filter_map(|camera| camera.info.ip.parse::<Ipv4Addr>().ok()),
                );
                let networks = networks
                    .into_iter()
                    .map(|network| proto::CameraDiscoveryNetwork {
                        cidr: network.cidr,
                        interface_name: network.interface_name,
                        preferred: network.preferred,
                    })
                    .collect();
                Ok(control_ok::Result::CameraOnboardingDefaults(
                    proto::CameraOnboardingDefaults {
                        username_configured: !defaults.username.is_empty(),
                        password_configured: !defaults.password.is_empty(),
                        networks,
                    },
                ))
            }
            Some(camera_configuration_command::Action::SearchCatalog(request)) => {
                let query = request.query.trim();
                if query.is_empty() || query.chars().count() > MAX_CAMERA_CATALOG_QUERY_CHARS {
                    return Err(ControlCommandError::new(
                        proto::ErrorCode::InvalidRequest,
                        400,
                        "camera catalog search query must be between 1 and 128 characters",
                    ));
                }
                let ip = request
                    .ip
                    .as_deref()
                    .map(|value| {
                        value.parse::<IpAddr>().map_err(|_| {
                            ControlCommandError::new(
                                proto::ErrorCode::InvalidRequest,
                                400,
                                "camera catalog stream hints require a valid IP address",
                            )
                        })
                    })
                    .transpose()?;
                let limit = request
                    .limit
                    .and_then(|value| usize::try_from(value).ok())
                    .unwrap_or(DEFAULT_CAMERA_CATALOG_SEARCH_LIMIT);
                let database = self.camera_database()?;
                let cameras = database
                    .search(query, limit)
                    .into_iter()
                    .map(|camera| {
                        let stream_hints = ip.and_then(|ip| database.stream_hints(&camera.id, ip));
                        proto_camera_catalog_camera(camera, stream_hints)
                    })
                    .collect();
                Ok(control_ok::Result::CameraCatalogSearchResult(
                    proto::CameraCatalogSearchResult { cameras },
                ))
            }
            Some(camera_configuration_command::Action::Update(request)) => {
                let camera_id = request.ip.clone();
                let update = camera_settings_update_from_proto(request)?;
                let result =
                    save_camera_settings(update, &self.router_tx, &self.state, &camera_id)?;
                self.state.bump_capabilities_revision();
                Ok(control_ok::Result::CameraConfigurationResult(
                    proto::CameraConfigurationResult {
                        camera: Some(proto_camera_settings(result.camera)),
                        restart_required: result.restart_required,
                        removed: false,
                        cameras: Vec::new(),
                        configuration_revision: result.configuration_revision,
                    },
                ))
            }
            Some(camera_configuration_command::Action::Remove(request)) => {
                let configuration_revision = delete_camera_settings(
                    &self.state,
                    &request.ip,
                    &request.expected_configuration_revision,
                )?;
                self.state.bump_capabilities_revision();
                Ok(control_ok::Result::CameraConfigurationResult(
                    proto::CameraConfigurationResult {
                        camera: None,
                        restart_required: false,
                        removed: true,
                        cameras: Vec::new(),
                        configuration_revision,
                    },
                ))
            }
            None => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "camera configuration command has no action",
            )),
        }
    }

    fn handle_camera_stream_probe(
        &self,
        request: proto::ProbeCameraStreams,
    ) -> Result<control_ok::Result, ControlCommandError> {
        let ip = request.ip.parse::<IpAddr>().map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "camera stream probe requires a valid IP address",
            )
        })?;
        let onvif_port = request
            .onvif_port
            .map(|port| {
                let port = u16::try_from(port).map_err(|_| {
                    ControlCommandError::new(
                        proto::ErrorCode::InvalidRequest,
                        400,
                        "ONVIF port must be between 1 and 65535",
                    )
                })?;
                if port == 0 {
                    return Err(ControlCommandError::new(
                        proto::ErrorCode::InvalidRequest,
                        400,
                        "ONVIF port must be between 1 and 65535",
                    ));
                }
                Ok(port)
            })
            .transpose()?;
        let resolve = |field: &str, value: String| {
            if let Some(config_path) = &self.state.camera_config_path {
                resolve_setting_secret(config_path, field, &value)
            } else if config::contains_secret_reference(&value) {
                Err(ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    409,
                    format!("{field} secret references require configuration persistence"),
                ))
            } else {
                Ok(value)
            }
        };
        let defaults = self
            .state
            .camera_config_path
            .as_deref()
            .map(config::load_camera_defaults)
            .transpose()
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Internal,
                    500,
                    format!("unable to load camera credential defaults: {error}"),
                )
            })?
            .unwrap_or_default();
        let username = if request.username.trim().is_empty() {
            defaults.username
        } else {
            resolve("username", request.username.trim().to_owned())?
        };
        let password = if request.password.is_empty() {
            defaults.password
        } else {
            resolve("password", request.password)?
        };
        if username.is_empty() || password.is_empty() {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "camera stream probe requires an effective username and password",
            ));
        }
        let requested_main_rtsp_url = request
            .main_rtsp_url
            .map(|value| resolve("main RTSP URL", value))
            .transpose()?
            .map(Some)
            .map(normalize_rtsp_url)
            .transpose()
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("main RTSP URL {error}"),
                )
            })?
            .flatten();
        let requested_sub_rtsp_url = request
            .sub_rtsp_url
            .map(|value| resolve("sub RTSP URL", value))
            .transpose()?
            .map(Some)
            .map(normalize_rtsp_url)
            .transpose()
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("sub RTSP URL {error}"),
                )
            })?
            .flatten();
        let transport = optional_camera_transport(request.transport)?.unwrap_or_default();
        let rtsp_transport = match transport {
            CameraTransport::Tcp => RtspTransport::Tcp,
            CameraTransport::Udp => RtspTransport::Udp,
        };
        let config = CameraConfig {
            events: Default::default(),
            ip,
            name: None,
            display_name: None,
            manufacturer: None,
            username: username.clone(),
            password: password.clone(),
            onvif_port,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Retina,
            transport,
            record_generic_motion_events: false,
            recording_mode: Default::default(),
            event_recording_duration_secs: 60,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: Default::default(),
            recorded_audio: Default::default(),
            live_audio: Default::default(),
            tapo: None,
        };
        let (camera, onvif_error) = if request.query_onvif.unwrap_or(true) {
            match probe_onvif_camera(&config) {
                Ok(camera) => (Some(camera), None),
                Err(error) => {
                    tracing::debug!(%error, %ip, "candidate ONVIF stream probe failed");
                    if requested_main_rtsp_url.is_none() && requested_sub_rtsp_url.is_none() {
                        return Err(ControlCommandError::new(
                            proto::ErrorCode::Unavailable,
                            502,
                            "ONVIF could not retrieve stream endpoints for these credentials",
                        ));
                    }
                    (
                        None,
                        Some(
                            "ONVIF did not respond; supplied RTSP endpoints were verified directly."
                                .to_owned(),
                        ),
                    )
                }
            }
        } else {
            (None, None)
        };
        let main_rtsp_url = requested_main_rtsp_url.or_else(|| {
            camera
                .as_ref()
                .and_then(|camera| camera.main_rtsp_url.clone())
        });
        let sub_rtsp_url = requested_sub_rtsp_url.or_else(|| {
            camera
                .as_ref()
                .and_then(|camera| camera.sub_rtsp_url.clone())
        });
        let stream_requests = [
            ("main", main_rtsp_url.as_deref()),
            ("sub", sub_rtsp_url.as_deref()),
        ];
        let username = username.as_str();
        let password = password.as_str();
        let streams = std::thread::scope(|scope| {
            let handles = stream_requests.map(|(stream, rtsp_url)| {
                scope.spawn(move || {
                    proto_camera_stream_verification(
                        stream,
                        rtsp_url,
                        username,
                        password,
                        rtsp_transport,
                    )
                })
            });
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .expect("camera stream verification worker must not panic")
                })
                .collect::<Vec<_>>()
        });
        let profiles = camera
            .as_ref()
            .map(|camera| {
                camera
                    .profiles
                    .iter()
                    .enumerate()
                    .map(|(index, profile)| {
                        health_snapshot::proto_health_profile(ProfileSummary {
                            name: profile.name.clone(),
                            stream: if index == 0 { "main" } else { "sub" }.to_owned(),
                            encoding: profile
                                .video
                                .as_ref()
                                .map(|video| video.encoding.to_string()),
                            resolution: profile
                                .video
                                .as_ref()
                                .map(|video| format!("{}x{}", video.width, video.height)),
                            framerate: profile.video.as_ref().map(|video| video.framerate),
                            bitrate_kbps: profile
                                .video
                                .as_ref()
                                .and_then(|video| video.bitrate_kbps),
                            gop: profile.video.as_ref().and_then(|video| video.gov_length),
                            h264_profile: profile
                                .video
                                .as_ref()
                                .and_then(|video| video.h264_profile.clone()),
                            audio: profile.audio.as_ref().map(|audio| AudioProfileSummary {
                                encoding: audio.encoding.to_string(),
                                sample_rate: audio.sample_rate,
                                bitrate_kbps: audio.bitrate_kbps,
                            }),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(control_ok::Result::CameraStreamProbeResult(
            proto::CameraStreamProbeResult {
                main_rtsp_url,
                sub_rtsp_url,
                onvif_port: camera.as_ref().map(|camera| u32::from(camera.onvif_port)),
                manufacturer: camera
                    .as_ref()
                    .and_then(|camera| camera.device.manufacturer.clone()),
                model: camera
                    .as_ref()
                    .and_then(|camera| camera.device.model.clone()),
                firmware_version: camera
                    .as_ref()
                    .and_then(|camera| camera.device.firmware_version.clone()),
                serial_number: camera
                    .as_ref()
                    .and_then(|camera| camera.device.serial_number.clone()),
                hardware_id: camera
                    .as_ref()
                    .and_then(|camera| camera.device.hardware_id.clone()),
                profiles,
                streams,
                onvif_error,
            },
        ))
    }

    fn handle_server(
        &self,
        session_id: SessionId,
        principal: &ApiPrincipal,
        command: proto::ServerCommand,
    ) -> Result<(control_ok::Result, PostSendAction), ControlCommandError> {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let classification = self.session_classification(session_id);
        match command.action {
            Some(server_command::Action::Restart(_)) => {
                let Some(control) = self.state.restart_control.clone() else {
                    return Err(ControlCommandError::new(
                        proto::ErrorCode::Unavailable,
                        409,
                        "server restart is unavailable",
                    ));
                };
                record_access_audit(
                    &self.state,
                    now_ms,
                    Some(&principal.id()),
                    Some(principal.role),
                    "server_restart",
                    None,
                    "success",
                    classification,
                );
                let action = Box::new(move || {
                    control.restart.request();
                    control.shutdown.cancel();
                });
                Ok((
                    control_ok::Result::RestartResult(proto::RestartResult { restarting: true }),
                    action,
                ))
            }
            Some(server_command::Action::GetAccessKey(_)) => {
                self.require_local_administrator(principal)?;
                let access_key = *self
                    .state
                    .access_key
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if access_key.is_unset() {
                    return Err(ControlCommandError::new(
                        proto::ErrorCode::Unavailable,
                        409,
                        "remote access key is not configured",
                    ));
                }
                let issued = self
                    .state
                    .access_manager
                    .claim_initial_access_key(access_key)
                    .map_err(|error| access_command_error("retrieve initial access key", error))?;
                record_access_audit(
                    &self.state,
                    now_ms,
                    Some(&principal.id()),
                    Some(principal.role),
                    "credential_claim",
                    Some(&issued.metadata.id.to_string()),
                    "success",
                    classification,
                );
                Ok((
                    control_ok::Result::AccessKeyResult(proto::AccessKeyResult {
                        access_key: issued.access_key.canonical(),
                        rotated: false,
                    }),
                    Box::new(|| {}),
                ))
            }
            Some(server_command::Action::RotateAccessKey(_)) => {
                self.require_local_administrator(principal)?;
                let credential_id = self
                    .state
                    .access_manager
                    .legacy_credential_id()
                    .ok_or_else(|| {
                        ControlCommandError::new(
                            proto::ErrorCode::Unavailable,
                            409,
                            "initial Administrator credential is unavailable",
                        )
                    })?;
                let issued = self.rotate_credential(credential_id, now_ms)?;
                let revoked_sessions = self.remove_credential_sessions(credential_id);
                tracing::info!(
                    revoked_sessions = revoked_sessions.len(),
                    "initial remote Administrator credential rotated"
                );
                record_access_audit(
                    &self.state,
                    now_ms,
                    Some(&principal.id()),
                    Some(principal.role),
                    "credential_rotate",
                    Some(&credential_id.to_string()),
                    "success",
                    classification,
                );
                Ok((
                    control_ok::Result::AccessKeyResult(proto::AccessKeyResult {
                        access_key: issued.access_key.canonical(),
                        rotated: true,
                    }),
                    close_api_sessions_action(self.state.webrtc.clone(), revoked_sessions),
                ))
            }
            Some(server_command::Action::GetAccessSession(_)) => {
                let current = self.current_access_session(session_id)?;
                Ok((
                    control_ok::Result::AccessSessionResult(proto::AccessSessionResult {
                        current: Some(current),
                        sessions: Vec::new(),
                    }),
                    Box::new(|| {}),
                ))
            }
            Some(server_command::Action::ListAccessCredentials(_)) => Ok((
                control_ok::Result::AccessCredentialResult(proto::AccessCredentialResult {
                    credentials: self
                        .state
                        .access_manager
                        .list_credentials()
                        .into_iter()
                        .map(proto_access_credential)
                        .collect(),
                    access_key: None,
                }),
                Box::new(|| {}),
            )),
            Some(server_command::Action::CreateAccessCredential(request)) => {
                let role = access_role_from_proto(request.role)?;
                let issued = self
                    .state
                    .access_manager
                    .create_credential(
                        &request.name,
                        request.description.as_deref(),
                        role,
                        request.expires_at_ms,
                        now_ms,
                    )
                    .map_err(|error| access_command_error("create credential", error))?;
                let credential_id = issued.metadata.id;
                record_access_audit(
                    &self.state,
                    now_ms,
                    Some(&principal.id()),
                    Some(principal.role),
                    "credential_create",
                    Some(&credential_id.to_string()),
                    "success",
                    classification,
                );
                Ok((
                    control_ok::Result::AccessCredentialResult(proto_issued_credential(issued)),
                    Box::new(|| {}),
                ))
            }
            Some(server_command::Action::RotateAccessCredential(request)) => {
                let credential_id = parse_credential_id(&request.credential_id)?;
                let issued = self.rotate_credential(credential_id, now_ms)?;
                let revoked_sessions = self.remove_credential_sessions(credential_id);
                record_access_audit(
                    &self.state,
                    now_ms,
                    Some(&principal.id()),
                    Some(principal.role),
                    "credential_rotate",
                    Some(&credential_id.to_string()),
                    "success",
                    classification,
                );
                Ok((
                    control_ok::Result::AccessCredentialResult(proto_issued_credential(issued)),
                    close_api_sessions_action(self.state.webrtc.clone(), revoked_sessions),
                ))
            }
            Some(server_command::Action::SetAccessCredentialEnabled(request)) => {
                let credential_id = parse_credential_id(&request.credential_id)?;
                let credential = self
                    .state
                    .access_manager
                    .set_credential_enabled(credential_id, request.enabled)
                    .map_err(|error| access_command_error("change credential", error))?;
                let revoked_sessions = self.remove_credential_sessions(credential_id);
                record_access_audit(
                    &self.state,
                    now_ms,
                    Some(&principal.id()),
                    Some(principal.role),
                    if request.enabled {
                        "credential_enable"
                    } else {
                        "credential_disable"
                    },
                    Some(&credential_id.to_string()),
                    "success",
                    classification,
                );
                Ok((
                    control_ok::Result::AccessCredentialResult(proto::AccessCredentialResult {
                        credentials: vec![proto_access_credential(credential)],
                        access_key: None,
                    }),
                    close_api_sessions_action(self.state.webrtc.clone(), revoked_sessions),
                ))
            }
            Some(server_command::Action::RevokeAccessCredential(request)) => {
                let credential_id = parse_credential_id(&request.credential_id)?;
                let credential = self
                    .state
                    .access_manager
                    .revoke_credential(credential_id, now_ms)
                    .map_err(|error| access_command_error("revoke credential", error))?;
                let revoked_sessions = self.remove_credential_sessions(credential_id);
                record_access_audit(
                    &self.state,
                    now_ms,
                    Some(&principal.id()),
                    Some(principal.role),
                    "credential_revoke",
                    Some(&credential_id.to_string()),
                    "success",
                    classification,
                );
                Ok((
                    control_ok::Result::AccessCredentialResult(proto::AccessCredentialResult {
                        credentials: vec![proto_access_credential(credential)],
                        access_key: None,
                    }),
                    close_api_sessions_action(self.state.webrtc.clone(), revoked_sessions),
                ))
            }
            Some(server_command::Action::ListAccessSessions(_)) => {
                let sessions = self
                    .state
                    .api_session_owners
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .map(|(session_id, session)| {
                        proto_access_session(&self.state, *session_id, session)
                    })
                    .collect();
                Ok((
                    control_ok::Result::AccessSessionResult(proto::AccessSessionResult {
                        current: Some(self.current_access_session(session_id)?),
                        sessions,
                    }),
                    Box::new(|| {}),
                ))
            }
            Some(server_command::Action::RevokeAccessSession(request)) => {
                self.revoke_access_session(session_id, principal, request, classification, now_ms)
            }
            Some(server_command::Action::ListAccessAudit(request)) => Ok((
                control_ok::Result::AccessAuditResult(proto::AccessAuditResult {
                    events: self
                        .state
                        .access_manager
                        .list_audit(request.limit as usize)
                        .into_iter()
                        .map(proto_access_audit_event)
                        .collect(),
                }),
                Box::new(|| {}),
            )),
            Some(server_command::Action::ExternalAuthentication(command)) => Ok((
                authentication::admin::dispatch(
                    &self.state,
                    session_id,
                    principal,
                    classification,
                    command,
                )?,
                Box::new(|| {}),
            )),
            Some(server_command::Action::CheckForUpdates(request)) => Ok((
                supervisor_updates::dispatch_check_for_updates(
                    &self.state,
                    principal,
                    classification,
                    &request,
                    now_ms,
                )?,
                Box::new(|| {}),
            )),
            Some(server_command::Action::SetUpdateSettings(request)) => Ok((
                supervisor_updates::dispatch_set_update_settings(
                    &self.state,
                    principal,
                    classification,
                    &request,
                    now_ms,
                )?,
                Box::new(|| {}),
            )),
            Some(server_command::Action::ApplyUpdate(request)) => Ok((
                supervisor_updates::dispatch_apply_update(
                    &self.state,
                    principal,
                    classification,
                    &request,
                    now_ms,
                )?,
                Box::new(|| {}),
            )),
            None => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "server command has no action",
            )),
        }
    }

    fn revoke_access_session(
        &self,
        session_id: SessionId,
        principal: &ApiPrincipal,
        request: proto::RevokeAccessSession,
        classification: ClientClassificationReason,
        now_ms: i64,
    ) -> Result<(control_ok::Result, PostSendAction), ControlCommandError> {
        let current = self.current_access_session(session_id)?;
        let target_session_id = request
            .session_id
            .parse::<u64>()
            .map(SessionId::from_u64)
            .map_err(|_| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "session ID is invalid",
                )
            })?;
        let removed = session_lifecycle::close(&self.state, target_session_id);
        self.state.session_recovery.cancel(target_session_id, None);
        record_access_audit(
            &self.state,
            now_ms,
            Some(&principal.id()),
            Some(principal.role),
            "session_revoke",
            Some(&target_session_id.to_string()),
            if removed.is_some() {
                "success"
            } else {
                "not_found"
            },
            classification,
        );
        let sessions = removed.map(|_| vec![target_session_id]).unwrap_or_default();
        Ok((
            control_ok::Result::AccessSessionResult(proto::AccessSessionResult {
                current: Some(current),
                sessions: Vec::new(),
            }),
            close_api_sessions_action(self.state.webrtc.clone(), sessions),
        ))
    }

    fn require_local_administrator(
        &self,
        principal: &ApiPrincipal,
    ) -> Result<(), ControlCommandError> {
        if principal.is_local() && principal.role == AccessRole::Administrator {
            return Ok(());
        }
        Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            403,
            "initial access key material is available only to a local Administrator session",
        ))
    }

    fn current_access_session(
        &self,
        session_id: SessionId,
    ) -> Result<proto::AccessSession, ControlCommandError> {
        if session_id.as_u64() == 0 {
            return Ok(proto::AccessSession {
                session_id: "0".to_owned(),
                principal_id: "local-administrator".to_owned(),
                display_name: "Local Administrator".to_owned(),
                role: proto::AccessRole::Administrator as i32,
                local: true,
                client_classification: ClientClassificationReason::DirectLocal.as_str().to_owned(),
                created_at_ms: 0,
                last_activity_at_ms: 0,
                absolute_expires_at_ms: i64::MAX,
                credential_expires_at_ms: None,
                authentication: Some(proto::AccessAuthentication {
                    method: proto::AccessAuthenticationMethod::TrustedLocal as i32,
                    ..Default::default()
                }),
            });
        }
        self.state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .map(|session| proto_access_session(&self.state, session_id, session))
            .ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    401,
                    "API session is unavailable",
                )
            })
    }

    fn session_classification(&self, session_id: SessionId) -> ClientClassificationReason {
        if session_id.as_u64() == 0 {
            return ClientClassificationReason::DirectLocal;
        }
        self.state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&session_id)
            .map_or(ClientClassificationReason::UnknownSession, |session| {
                session.classification.reason
            })
    }

    fn rotate_credential(
        &self,
        credential_id: Uuid,
        now_ms: i64,
    ) -> Result<IssuedCredential, ControlCommandError> {
        if !self
            .state
            .access_manager
            .is_legacy_credential(credential_id)
        {
            return self
                .state
                .access_manager
                .rotate_credential(credential_id, now_ms)
                .map_err(|error| access_command_error("rotate credential", error));
        }
        let Some(config_path) = &self.state.camera_config_path else {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                409,
                "initial credential rotation requires persisted configuration",
            ));
        };
        let _update = self
            .state
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let access_key = config::rotate_access_key_secret(config_path)
            .map_err(|error| access_command_error("rotate initial credential", error))?;
        let issued = self
            .state
            .access_manager
            .replace_credential_key(credential_id, access_key, now_ms)
            .map_err(|error| access_command_error("rotate initial credential", error))?;
        *self
            .state
            .access_key
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = access_key;
        Ok(issued)
    }

    fn remove_credential_sessions(&self, credential_id: Uuid) -> Vec<SessionId> {
        let sessions = self
            .state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let revoked = sessions
            .iter()
            .filter_map(|(session_id, session)| {
                session
                    .principal
                    .credential_binding()
                    .is_some_and(|(id, _)| id == credential_id)
                    .then_some(*session_id)
            })
            .collect::<Vec<_>>();
        for id in &revoked {
            sessions[id].lifecycle.closed.store(true, Ordering::Release);
        }
        drop(sessions);
        for id in &revoked {
            close_api_session(&self.state, *id);
        }
        self.state
            .access_metrics
            .sessions_revoked_or_expired
            .fetch_add(revoked.len() as u64, Ordering::Relaxed);
        revoked
    }

    fn handle_export(
        &self,
        principal: &ApiPrincipal,
        command: proto::ExportCommand,
    ) -> Result<(control_ok::Result, Vec<OutboundDataMessage>), ControlCommandError> {
        cleanup_expired_exports(&self.state);
        let requester_id = principal.id();
        match command.action {
            Some(proto::export_command::Action::Create(request)) => {
                let job = export_storage::provenance::create_for_principal(
                    &self.state,
                    principal,
                    request,
                )?;
                Ok((control_ok::Result::ExportJob(job), Vec::new()))
            }
            Some(proto::export_command::Action::List(_)) => {
                let mut jobs = export_storage::archive::list(&self.state, &requester_id)?;
                if !jobs.jobs.is_empty() {
                    let access = camera_access::for_principal(&self.state, principal)?;
                    jobs.jobs.retain(|job| access.allows(&job.source_id));
                }
                Ok((control_ok::Result::ExportJobs(jobs), Vec::new()))
            }
            Some(proto::export_command::Action::Get(request)) => {
                let job =
                    export_storage::archive::get(&self.state, &requester_id, &request.job_id)?;
                let access = camera_access::for_principal(&self.state, principal)?;
                camera_access::require_camera(&access, &job.source_id)?;
                Ok((control_ok::Result::ExportJob(job), Vec::new()))
            }
            Some(proto::export_command::Action::Cancel(request)) => {
                let existing =
                    export_storage::archive::get(&self.state, &requester_id, &request.job_id)?;
                let access = camera_access::for_principal(&self.state, principal)?;
                camera_access::require_camera(&access, &existing.source_id)?;
                let job = cancel_export_job(&self.state, &requester_id, &request.job_id)?;
                Ok((control_ok::Result::ExportJob(job), Vec::new()))
            }
            Some(proto::export_command::Action::Retry(request)) => {
                let job = export_storage::provenance::retry_for_principal(
                    &self.state,
                    principal,
                    &request.job_id,
                )?;
                Ok((control_ok::Result::ExportJob(job), Vec::new()))
            }
            Some(proto::export_command::Action::Download(request)) => {
                let (result, messages) = export_storage::download::download_for_principal(
                    &self.state,
                    principal,
                    request,
                )?;
                Ok((control_ok::Result::ExportDownload(result), messages))
            }
            None => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "export command has no action",
            )),
        }
    }
}

fn storage_write_probe(path: &Path) -> anyhow::Result<()> {
    use std::io::Write as _;

    std::fs::create_dir_all(path)?;
    let nonce = rand::random::<u64>();
    let pending = path.join(format!(".keeppeek-write-probe-{nonce}.pending"));
    let renamed = path.join(format!(".keeppeek-write-probe-{nonce}.complete"));
    let cleanup = || {
        let _ = std::fs::remove_file(&pending);
        let _ = std::fs::remove_file(&renamed);
    };
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&pending)?;
        file.write_all(b"keeppeek storage write probe\n")?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&pending, &renamed)?;
        std::fs::remove_file(&renamed)?;
        Ok(())
    })();
    if result.is_err() {
        cleanup();
    }
    result
}

#[derive(Clone)]
struct StoredTimelineRange {
    source_id: String,
    stream_id: String,
    start_ms: i64,
    end_ms: i64,
}

struct StoredTimelineEvent {
    event: proto::Event,
    attachment: Option<StoredTimelineAttachment>,
}

struct StoredTimelineAttachment {
    event_id: String,
    revision: u64,
    descriptor: EventAttachment,
    path: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct StoredMediaIdentifiers {
    initialization_id: u64,
    sequence: u64,
}

struct StoredMediaBatch {
    identifiers: StoredMediaIdentifiers,
    audio_timing: Option<crate::storage::playback::AudioTimingEvidence>,
    archive: bool,
    content_type: String,
    active_recording_stream_id: String,
    fragment_time_ms: i64,
    delivered_through_ms: i64,
    messages: Vec<OutboundDataMessage>,
}

#[derive(PartialEq, Eq)]
struct StoredMediaPeriodKey {
    recording_id: String,
    sample_descriptions: Vec<u32>,
}

struct StoredMediaPeriod {
    sample_descriptions: Vec<u32>,
    initialization: Vec<u8>,
    fragment: Vec<u8>,
    content_type: String,
}

struct StoredMediaDispatch {
    frame_transfer: Option<Box<stored_frame_step::Delivery>>,
    result: Option<control_ok::Result>,
    messages: Vec<OutboundDataMessage>,
    notifications: Vec<proto::Notification>,
}

struct StoredMediaBatchRequest<'a> {
    identifiers: StoredMediaIdentifiers,
    stored_media_id: &'a str,
    source_id: &'a str,
    stream_id: &'a str,
    recording_stream_id: &'a str,
    fallback_recording_stream_id: Option<&'a str>,
    splice_fallback: bool,
    requested_time_ms: i64,
    end_time_ms: Option<i64>,
    mode: proto::StoredMediaMode,
    media_target: DataChannelTarget,
    max_buffer_ms: u64,
    generation: u64,
}

#[cfg(test)]
fn create_export_job(
    state: &ServerState,
    requester_id: &str,
    request: proto::CreateExportJob,
) -> Result<proto::ExportJob, ControlCommandError> {
    export_storage::creation::create(
        state,
        requester_id,
        request,
        export_storage::creation::TimingSource::Configured,
    )
}

fn export_event_seed(
    state: &ServerState,
    requested: Option<&proto::EventExportSeed>,
    source_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> Result<Option<proto::EventExportSeed>, ControlCommandError> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    validate_client_id(&requested.event_id, "export event ID")?;
    if requested.revision == 0 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "export event revision must be positive",
        ));
    }
    let store = state.events.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "event storage is unavailable",
        )
    })?;
    let event = store
        .event_by_id(&requested.event_id)
        .map_err(|error| stored_catalog_error("load export event seed", error))?
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::NotFound,
                404,
                "export event was not found",
            )
        })?;
    if event.camera_id != source_id
        || event.start_time_ms >= end_ms
        || event
            .end_time_ms
            .unwrap_or_else(|| event.start_time_ms.saturating_add(1))
            <= start_ms
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "export event is outside the requested source or range",
        ));
    }
    if event.revision != requested.revision {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "export event revision is stale",
        ));
    }
    let canonical_attachment = event
        .canonical_attachment()
        .cloned()
        .map(proto_event_attachment_descriptor);
    let requested_attachment_id = requested
        .canonical_attachment
        .as_ref()
        .map(|attachment| attachment.attachment_id.as_str());
    let actual_attachment_id = canonical_attachment
        .as_ref()
        .map(|attachment| attachment.attachment_id.as_str());
    if requested_attachment_id != actual_attachment_id {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "export canonical attachment identity is stale",
        ));
    }
    let image_available = event
        .canonical_attachment()
        .is_some_and(crate::storage::metadata::is_supported_event_image)
        && store
            .thumbnail_path(&event.camera_id, &event.id)
            .ok()
            .flatten()
            .is_some();
    let image_availability =
        proto_event_image_availability(event.canonical_attachment_id.is_some(), image_available);
    let bookmark_revision = export_bookmark_revision(state, source_id, &event.id)?;
    if requested.bookmark_revision.is_some() && requested.bookmark_revision != bookmark_revision {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "export bookmark revision is stale",
        ));
    }
    Ok(Some(proto::EventExportSeed {
        event_id: event.id,
        revision: event.revision,
        canonical_attachment,
        icon_key: Some(event.icon_key),
        image_availability,
        bookmark_revision,
    }))
}

fn export_bookmark_revision(
    state: &ServerState,
    source_id: &str,
    event_id: &str,
) -> Result<Option<u64>, ControlCommandError> {
    let Some(catalog) = state.catalog.as_ref() else {
        return Ok(None);
    };
    let states = catalog
        .event_workflow(
            "export",
            vec![crate::storage::catalog::workflow::EventKey {
                source_id: source_id.to_owned(),
                event_id: event_id.to_owned(),
            }],
        )
        .map_err(|error| stored_catalog_error("read export bookmark", error))?;
    assert_eq!(
        states.len(),
        1,
        "one export event must produce one workflow state"
    );
    Ok(states
        .into_iter()
        .next()
        .and_then(|state| state.bookmark)
        .filter(|bookmark| bookmark.active)
        .map(|bookmark| bookmark.revision))
}

fn export_requests_match_output(
    left: &proto::CreateExportJob,
    right: &proto::CreateExportJob,
) -> bool {
    left.source_id == right.source_id
        && left.stream_id == right.stream_id
        && left.start_time == right.start_time
        && left.end_time == right.end_time
        && left.allow_partial == right.allow_partial
        && left.burn_in_timestamp == right.burn_in_timestamp
        && left.timelapse == right.timelapse
}

fn export_requests_match_normalized(
    existing: &ExportJobRecord,
    requested: &proto::CreateExportJob,
    requested_has_gaps: bool,
) -> bool {
    let existing_has_gaps = !existing.job.missing_ranges.is_empty();
    existing.request.source_id == requested.source_id
        && existing.request.stream_id == requested.stream_id
        && existing.request.start_time == requested.start_time
        && existing.request.end_time == requested.end_time
        && (existing.request.allow_partial && existing_has_gaps)
            == (requested.allow_partial && requested_has_gaps)
        && existing.request.burn_in_timestamp == requested.burn_in_timestamp
        && existing.request.timelapse == requested.timelapse
}

fn spawn_export_worker(
    state: ServerState,
    request: proto::CreateExportJob,
    fragments: Vec<CatalogMediaFragment>,
    cancel: Arc<AtomicBool>,
    artifact_id: String,
    end_ms: i64,
    file_name: String,
) {
    export_storage::spawn(
        state,
        request,
        fragments,
        cancel,
        artifact_id,
        end_ms,
        file_name,
    );
}

enum ExportWorkerEvent {
    Heartbeat,
    Progress { per_mille: u32, bytes: u64 },
    Finished(anyhow::Result<(crate::storage::playback::ExportArtifact, String)>),
}

#[derive(Clone, Copy)]
struct ExportDeadlines {
    no_progress: Duration,
    total_runtime: Duration,
}

#[derive(Clone, Copy)]
struct ExportArtifactTarget<'a> {
    path: &'a Path,
    file_name: &'a str,
    artifact_id: &'a str,
}

fn monitor_export_worker(
    state: &ServerState,
    job_id: &str,
    cancel: &Arc<AtomicBool>,
    target: ExportArtifactTarget<'_>,
    receiver: mpsc::Receiver<ExportWorkerEvent>,
    deadlines: ExportDeadlines,
) {
    let started_at = Instant::now();
    let mut last_progress = started_at;
    let mut last_persisted = started_at;
    loop {
        let now = Instant::now();
        let total_remaining = deadlines
            .total_runtime
            .saturating_sub(now.duration_since(started_at));
        let progress_remaining = deadlines
            .no_progress
            .saturating_sub(now.duration_since(last_progress));
        let wait = total_remaining.min(progress_remaining);
        if wait.is_zero() {
            cancel.store(true, Ordering::Release);
            let message = if total_remaining.is_zero() {
                "Export exceeded the 5 minute runtime deadline"
            } else {
                "Export made no progress for 30 seconds"
            };
            fail_export_job(state, job_id, cancel, message.to_owned());
            let _ = cleanup_export_attempt_artifacts(state, job_id, target.artifact_id);
            return;
        }
        match receiver.recv_timeout(wait) {
            Ok(ExportWorkerEvent::Heartbeat) => {
                if cancel.load(Ordering::Acquire) {
                    return;
                }
                last_progress = Instant::now();
            }
            Ok(ExportWorkerEvent::Progress { per_mille, bytes }) => {
                last_progress = Instant::now();
                let mut jobs = state
                    .export_jobs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(record) = jobs.get_mut(job_id) else {
                    cancel.store(true, Ordering::Release);
                    return;
                };
                if !Arc::ptr_eq(&record.cancel, cancel)
                    || record.job.status != proto::ExportJobStatus::Running as i32
                {
                    cancel.store(true, Ordering::Release);
                    return;
                }
                record.job.progress_per_mille =
                    record.job.progress_per_mille.max(per_mille.min(990));
                record.job.bytes_written = record.job.bytes_written.max(bytes);
                record.updated_at_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
                if last_persisted.elapsed() >= EXPORT_PROGRESS_PERSIST_INTERVAL {
                    persist_export_jobs_logged(state, &jobs, "progress");
                    last_persisted = Instant::now();
                }
            }
            Ok(ExportWorkerEvent::Finished(result)) => {
                finish_export_worker(state, job_id, cancel, target, result);
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                fail_export_job(
                    state,
                    job_id,
                    cancel,
                    "Export worker stopped unexpectedly".to_owned(),
                );
                let _ = cleanup_export_attempt_artifacts(state, job_id, target.artifact_id);
                return;
            }
        }
    }
}

fn finish_export_worker(
    state: &ServerState,
    job_id: &str,
    cancel: &Arc<AtomicBool>,
    target: ExportArtifactTarget<'_>,
    result: anyhow::Result<(crate::storage::playback::ExportArtifact, String)>,
) {
    let mut jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let record = jobs.get_mut(job_id).filter(|record| {
        Arc::ptr_eq(&record.cancel, cancel)
            && record.artifact_id == target.artifact_id
            && record.job.status == proto::ExportJobStatus::Running as i32
    });
    let Some(record) = record else {
        drop(jobs);
        let _ = cleanup_export_attempt_artifacts(state, job_id, target.artifact_id);
        return;
    };
    if !Arc::ptr_eq(&record.cancel, cancel)
        || record.artifact_id != target.artifact_id
        || record.job.status != proto::ExportJobStatus::Running as i32
    {
        drop(jobs);
        let _ = cleanup_export_attempt_artifacts(state, job_id, target.artifact_id);
        return;
    }
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let proof = match result {
        Ok((artifact, checksum)) if !cancel.load(Ordering::Acquire) => {
            complete_export_record(record, target, artifact, checksum, now_ms)
        }
        Ok(_) => {
            unsuccessful_export_record(record, true, "Export was cancelled".into(), now_ms);
            None
        }
        Err(error) => {
            unsuccessful_export_record(
                record,
                cancel.load(Ordering::Acquire),
                error.to_string(),
                now_ms,
            );
            None
        }
    };
    let keep_artifact = record.job.status == proto::ExportJobStatus::Ready as i32;
    persist_export_completion(state, &mut jobs, job_id, proof);
    drop(jobs);
    if !keep_artifact {
        let _ = cleanup_export_attempt_artifacts(state, job_id, target.artifact_id);
    }
}

fn complete_export_record(
    record: &mut ExportJobRecord,
    target: ExportArtifactTarget<'_>,
    artifact: crate::storage::playback::ExportArtifact,
    checksum: String,
    now_ms: i64,
) -> Option<ExportMediaProof> {
    let expires_ms = unix_time_ms()
        .saturating_add(u64::try_from(EXPORT_JOB_EXPIRY.as_millis()).unwrap_or(u64::MAX));
    record.job.status = proto::ExportJobStatus::Ready as i32;
    record.job.progress_per_mille = 1_000;
    record.job.bytes_written = artifact.bytes;
    if let Some(timing) = &mut record.job.recorded_audio {
        recorded_audio::observe(timing, artifact.audio_timing);
    }
    record.job.aligned_start_time = Some(millis_timestamp(artifact.aligned_start_ms));
    record.job.file_name = Some(target.file_name.to_owned());
    record.job.sha256 = Some(checksum);
    record.job.expires_at = Some(millis_timestamp(
        i64::try_from(expires_ms).unwrap_or(i64::MAX),
    ));
    record.job.error = None;
    record.job.retryable = false;
    record.path = Some(target.path.to_path_buf());
    record.updated_at_ms = now_ms;
    record.completed_at_ms = Some(now_ms);
    record.media_proof = None;
    let proof = ExportMediaProof {
        version: SOURCE_BOUNDS_PROOF_VERSION,
        artifact_id: record.artifact_id.clone(),
        sha256: record.job.sha256.clone()?,
        bytes: artifact.bytes,
        bounds: artifact.media_bounds?,
        source_bounds: artifact.source_bounds,
    };
    proof.matches(record).then_some(proof)
}

fn unsuccessful_export_record(
    record: &mut ExportJobRecord,
    cancelled: bool,
    error: String,
    now: i64,
) {
    record.job.status = if cancelled {
        proto::ExportJobStatus::Cancelled
    } else {
        proto::ExportJobStatus::Failed
    } as i32;
    record.job.error = Some(if cancelled {
        "Export was cancelled".into()
    } else {
        error
    });
    record.job.retryable = true;
    record.updated_at_ms = now;
    record.completed_at_ms = Some(now);
    record.media_proof = None;
}

fn persist_export_completion(
    state: &ServerState,
    jobs: &mut HashMap<String, ExportJobRecord>,
    id: &str,
    proof: Option<ExportMediaProof>,
) {
    let persisted_history =
        state.storage_config.metadata.is_some() || state.export_history_path.is_some();
    let record = jobs.get_mut(id).expect("completed export remains locked");
    record.media_proof = proof.filter(|_| persisted_history);
    if let Err(error) = export_storage::history::persist(state, jobs) {
        // The caller holds the job lock until failed proof publication is withdrawn.
        jobs.get_mut(id).unwrap().media_proof = None;
        tracing::warn!(%error, "unable to persist export completion; guest proof withheld");
    }
}

fn fail_export_job(
    state: &ServerState,
    job_id: &str,
    cancel: &Arc<AtomicBool>,
    message: String,
) -> bool {
    let mut jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(record) = jobs.get_mut(job_id) else {
        return false;
    };
    if !Arc::ptr_eq(&record.cancel, cancel)
        || record.job.status != proto::ExportJobStatus::Running as i32
    {
        return false;
    }
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    record.job.status = proto::ExportJobStatus::Failed as i32;
    record.job.error = Some(message);
    record.job.retryable = true;
    record.updated_at_ms = now_ms;
    record.completed_at_ms = Some(now_ms);
    record.path = None;
    persist_export_jobs_logged(state, &jobs, "failure");
    true
}

fn persist_export_jobs_logged(
    state: &ServerState,
    jobs: &HashMap<String, ExportJobRecord>,
    transition: &str,
) {
    if let Err(error) = export_storage::history::persist(state, jobs) {
        tracing::warn!(%error, transition, "unable to persist export history");
    }
}

fn export_job(
    state: &ServerState,
    requester_id: &str,
    job_id: &str,
) -> Result<proto::ExportJob, ControlCommandError> {
    state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(job_id)
        .filter(|record| record.requester_id == requester_id)
        .map(|record| record.job.clone())
        .ok_or_else(|| {
            ControlCommandError::new(proto::ErrorCode::NotFound, 404, "export job was not found")
        })
}

fn export_jobs(state: &ServerState, requester_id: &str) -> Vec<proto::ExportJob> {
    let mut jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .filter(|record| record.requester_id == requester_id)
        .map(|record| record.job.clone())
        .collect::<Vec<_>>();
    jobs.sort_unstable_by(|left, right| {
        export_requested_start(right).cmp(&export_requested_start(left))
    });
    jobs
}

fn cancel_export_job(
    state: &ServerState,
    requester_id: &str,
    job_id: &str,
) -> Result<proto::ExportJob, ControlCommandError> {
    let mut jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let record = jobs
        .get_mut(job_id)
        .filter(|record| record.requester_id == requester_id)
        .ok_or_else(|| {
            ControlCommandError::new(proto::ErrorCode::NotFound, 404, "export job was not found")
        })?;
    if record.job.status != proto::ExportJobStatus::Running as i32 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "only a running export can be cancelled",
        ));
    }
    record.cancel.store(true, Ordering::Release);
    record.job.status = proto::ExportJobStatus::Cancelled as i32;
    record.job.error = Some("Export was cancelled".to_owned());
    record.job.retryable = true;
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    record.updated_at_ms = now_ms;
    record.completed_at_ms = Some(now_ms);
    let job = record.job.clone();
    let artifact_id = record.artifact_id.clone();
    export_storage::history::persist(state, &jobs).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            format!("unable to persist export cancellation: {error}"),
        )
    })?;
    drop(jobs);
    let _ = cleanup_export_attempt_artifacts(state, job_id, &artifact_id);
    Ok(job)
}

#[cfg(test)]
fn retry_export_job(
    state: &ServerState,
    requester_id: &str,
    job_id: &str,
) -> Result<proto::ExportJob, ControlCommandError> {
    export_storage::creation::retry(state, requester_id, job_id)
}

#[cfg(test)]
fn download_export(
    state: &ServerState,
    requester_id: &str,
    request: proto::DownloadExport,
) -> Result<(proto::ExportDownloadResult, Vec<OutboundDataMessage>), ControlCommandError> {
    export_storage::download::download(state, requester_id, request)
}

fn privacy_active_for_media(
    state: &ServerState,
    source_id: &str,
) -> Result<bool, ControlCommandError> {
    state
        .privacy
        .decision(source_id, chrono::Utc::now())
        .map(|(active, _)| active)
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "camera privacy policy could not be evaluated",
            )
        })
}

fn derived_media_permit(
    state: &ServerState,
    source_id: &str,
    denied_status: u16,
) -> Result<crate::privacy::MediaPermit, ControlCommandError> {
    if let Some(permit) = state.privacy.media_permit(source_id.into()) {
        return Ok(permit);
    }
    if privacy_active_for_media(state, source_id)? {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            denied_status,
            "camera privacy is active",
        ));
    }
    Err(ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        503,
        "camera privacy permission is unavailable",
    ))
}

fn cancel_privacy_exports(state: &ServerState, source_id: &str) {
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let mut cleanup = Vec::new();
    let mut jobs = state
        .export_jobs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut changed = false;
    for (job_id, record) in jobs.iter_mut() {
        if record.request.source_id != source_id
            || record.job.status != proto::ExportJobStatus::Running as i32
        {
            continue;
        }
        record.cancel.store(true, Ordering::Release);
        record.job.status = proto::ExportJobStatus::Cancelled as i32;
        record.job.error = Some("Export was cancelled because camera privacy is active".to_owned());
        record.job.retryable = true;
        record.updated_at_ms = now_ms;
        record.completed_at_ms = Some(now_ms);
        record.path = None;
        cleanup.push((job_id.clone(), record.artifact_id.clone()));
        changed = true;
    }
    if changed {
        persist_export_jobs_logged(state, &jobs, "privacy cancellation");
    }
    drop(jobs);
    for (job_id, artifact_id) in cleanup {
        let _ = cleanup_export_attempt_artifacts(state, &job_id, &artifact_id);
    }
}

fn cleanup_expired_exports(state: &ServerState) {
    export_storage::history::expire(state);
}

fn export_job_directory(state: &ServerState, job_id: &str) -> PathBuf {
    state
        .storage_config
        .long_term_path
        .join(".exports")
        .join(job_id)
}

fn export_attempt_directory(state: &ServerState, job_id: &str, artifact_id: &str) -> PathBuf {
    export_job_directory(state, job_id).join(artifact_id)
}

fn cleanup_export_attempt_artifacts(
    state: &ServerState,
    job_id: &str,
    artifact_id: &str,
) -> std::io::Result<()> {
    let managed = state.storage_config.volume_runtime.is_some()
        || export_storage::owned(state.catalog.as_ref(), artifact_id)
            .map_err(std::io::Error::other)?;
    if managed {
        export_storage::retire(state.catalog.as_ref(), artifact_id)
            .map_err(std::io::Error::other)?;
        let manifest_id = export_storage::timelapse::manifest_object_id(artifact_id);
        if export_storage::owned(state.catalog.as_ref(), &manifest_id)
            .map_err(std::io::Error::other)?
        {
            export_storage::retire(state.catalog.as_ref(), &manifest_id)
                .map_err(std::io::Error::other)?;
        }
    }
    if let Some(worker) = &state.storage_config.volume_mover
        && let Err(error) = worker.scan()
    {
        tracing::warn!(%error, "export cleanup remains journaled until the storage worker restarts");
    }
    if managed {
        return Ok(());
    }
    cleanup_export_attempt_directory(
        &state.storage_config.long_term_path.join(".exports"),
        job_id,
        artifact_id,
    )
}

fn cleanup_export_attempt_directory(
    export_root: &Path,
    job_id: &str,
    artifact_id: &str,
) -> std::io::Result<()> {
    if !safe_export_job_id(job_id) || !safe_export_job_id(artifact_id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid export artifact identity",
        ));
    }
    let job_directory = export_root.join(job_id);
    match std::fs::remove_dir_all(job_directory.join(artifact_id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }?;
    match std::fs::remove_dir(job_directory) {
        Ok(()) => Ok(()),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn export_missing_ranges(
    fragments: &[CatalogMediaFragment],
    start_ms: i64,
    end_ms: i64,
) -> Vec<(i64, i64)> {
    let mut cursor = start_ms;
    let mut missing = Vec::new();
    for fragment in fragments {
        let start = fragment.start_ms.max(start_ms);
        let end = fragment
            .start_ms
            .saturating_add(i64::try_from(fragment.duration_ms).unwrap_or(i64::MAX))
            .min(end_ms);
        if end <= cursor {
            continue;
        }
        if start > cursor {
            missing.push((cursor, start));
        }
        cursor = cursor.max(end);
    }
    if cursor < end_ms {
        missing.push((cursor, end_ms));
    }
    missing
}

fn export_estimated_bytes(fragments: &[CatalogMediaFragment]) -> u64 {
    let mut initialization = HashSet::new();
    fragments.iter().fold(0u64, |total, fragment| {
        let init = if initialization.insert(fragment.recording_id.as_str()) {
            fragment.init_len
        } else {
            0
        };
        total.saturating_add(init).saturating_add(fragment.byte_len)
    })
}

fn export_file_name(camera_name: &str, start_ms: i64, end_ms: i64) -> String {
    let camera_name = export_file_component(camera_name);
    format!(
        "{camera_name}_{}_to_{}.mp4",
        export_file_timestamp(start_ms),
        export_file_timestamp(end_ms),
    )
}

fn export_file_component(value: &str) -> String {
    let mut output = String::with_capacity(value.len().min(64));
    let mut separator = false;
    for character in value.trim().chars() {
        if character.is_alphanumeric() {
            if output.len().saturating_add(character.len_utf8()) > 64 {
                break;
            }
            output.push(character);
            separator = false;
        } else if !output.is_empty() && !separator && output.len() < 64 {
            output.push('-');
            separator = true;
        }
    }
    while output.ends_with('-') {
        output.pop();
    }
    if output.is_empty() {
        "camera".to_owned()
    } else {
        output
    }
}

fn export_file_timestamp(timestamp_ms: i64) -> String {
    let timestamp =
        time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp_ms) * 1_000_000)
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    format!(
        "{:04}-{:02}-{:02}T{:02}-{:02}-{:02}-{:03}Z",
        timestamp.year(),
        timestamp.month() as u8,
        timestamp.day(),
        timestamp.hour(),
        timestamp.minute(),
        timestamp.second(),
        timestamp.millisecond(),
    )
}

fn sha256_file_with_progress(
    path: &Path,
    cancelled: &AtomicBool,
    total_bytes: u64,
    progress: impl Fn(u64),
) -> anyhow::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1_024];
    let mut processed = 0u64;
    loop {
        if cancelled.load(Ordering::Acquire) {
            anyhow::bail!("export was cancelled");
        }
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
        processed = processed.saturating_add(u64::try_from(read).unwrap_or(u64::MAX));
        progress(processed.min(total_bytes));
    }
    Ok(encode_lower_hex(hasher.finalize()))
}

fn encode_lower_hex(bytes: impl AsRef<[u8]>) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = bytes.as_ref();
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(char::from(HEX[(byte >> 4) as usize]));
        output.push(char::from(HEX[(byte & 0x0f) as usize]));
    }
    output
}

fn export_requested_start(job: &proto::ExportJob) -> i64 {
    job.requested_start_time
        .as_ref()
        .and_then(timestamp_ms)
        .unwrap_or(0)
}

fn open_stored_media(
    state: &ServerState,
    open: proto::OpenStoredMedia,
) -> Result<
    (
        StoredMediaCursor,
        proto::StoredMediaState,
        Vec<OutboundDataMessage>,
    ),
    ControlCommandError,
> {
    stored_playback::open(state, open)
}

fn seek_stored_media(
    state: &ServerState,
    session_id: SessionId,
    seek: proto::SeekStoredMedia,
) -> Result<(proto::StoredMediaState, Vec<OutboundDataMessage>), ControlCommandError> {
    stored_playback::seek(state, session_id, seek)
}

fn refill_stored_media(
    state: &ServerState,
    session_id: SessionId,
    refill: proto::RefillStoredMedia,
) -> Result<(proto::StoredMediaState, Vec<OutboundDataMessage>), ControlCommandError> {
    stored_playback::refill(state, session_id, refill)
}

fn stored_media_cursor_state(
    state: &ServerState,
    session_id: SessionId,
    stored_media_id: &str,
) -> Result<proto::StoredMediaState, ControlCommandError> {
    let cursors = state
        .stored_media_cursors
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let cursor = cursors
        .get(&(session_id, stored_media_id.to_owned()))
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::NotFound,
                404,
                "stored media cursor was not found",
            )
        })?;
    Ok(proto_stored_media_state(stored_media_id, cursor))
}

fn set_stored_media_playback(
    state: &ServerState,
    session_id: SessionId,
    update: proto::SetStoredMediaPlayback,
) -> Result<(proto::StoredMediaState, Vec<OutboundDataMessage>), ControlCommandError> {
    stored_playback::update(state, session_id, update)
}

fn stored_media_batch(
    state: &ServerState,
    request: StoredMediaBatchRequest<'_>,
) -> Result<StoredMediaBatch, ControlCommandError> {
    let Some(catalog) = &state.catalog else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "recording catalog is unavailable",
        ));
    };
    let lookup_end = request.requested_time_ms.checked_add(1).ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "stored media time is out of range",
        )
    })?;
    if request.mode == proto::StoredMediaMode::Scrub {
        return encode_stored_media_keyframe(state, request);
    }
    let target_buffer_ms = request.max_buffer_ms.min(STORED_MEDIA_TARGET_BUFFER_MS);
    let buffer_end = request
        .requested_time_ms
        .saturating_add(i64::try_from(target_buffer_ms).unwrap_or(i64::MAX));
    let delivery_end = request
        .end_time_ms
        .map_or(buffer_end, |end_time_ms| end_time_ms.min(buffer_end));
    let query_end = delivery_end.max(lookup_end);
    let (mut fragments, _fragment_leases, active_recording_stream_id) =
        leased_stored_media_fragments(
            catalog,
            request.recording_stream_id,
            request.fallback_recording_stream_id,
            request.splice_fallback,
            Some(request.requested_time_ms),
            request.requested_time_ms,
            query_end,
        )?;
    let selected = fragments
        .iter()
        .filter(|fragment| fragment.start_ms < lookup_end)
        .max_by_key(|fragment| fragment.start_ms)
        .cloned()
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::NotFound,
                404,
                "stored media timestamp is unavailable",
            )
        })?;
    fragments.retain(|fragment| {
        fragment.start_ms >= selected.start_ms && fragment.start_ms < delivery_end
    });
    if fragments.is_empty() {
        fragments.push(selected.clone());
    }
    let mut batch = encode_stored_media_fragments(
        request.stored_media_id,
        request.generation,
        selected.start_ms,
        request.media_target,
        fragments,
        request.identifiers,
    )?;
    batch.active_recording_stream_id = active_recording_stream_id;
    Ok(batch)
}

/// Minimum uncovered span before bridging a preferred stream gap with fallback fragments.
const AUTO_STREAM_GAP_THRESHOLD_MS: i64 = 500;

fn fragment_end_ms(fragment: &CatalogMediaFragment) -> i64 {
    fragment
        .start_ms
        .saturating_add(i64::try_from(fragment.duration_ms).unwrap_or(i64::MAX))
}

fn coalesced_coverage_spans(fragments: &[CatalogMediaFragment]) -> Vec<(i64, i64)> {
    let mut spans: Vec<(i64, i64)> = fragments
        .iter()
        .map(|fragment| {
            let start = fragment.start_ms;
            let end = fragment_end_ms(fragment).max(start.saturating_add(1));
            (start, end)
        })
        .collect();
    spans.sort_unstable_by_key(|(start, _)| *start);
    let mut merged: Vec<(i64, i64)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        if let Some(last) = merged.last_mut()
            && start <= last.1.saturating_add(AUTO_STREAM_GAP_THRESHOLD_MS)
        {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

fn uncovered_span_ms(start: i64, end: i64, spans: &[(i64, i64)]) -> i64 {
    let mut cursor = start;
    let mut uncovered = 0_i64;
    for &(span_start, span_end) in spans {
        if span_end <= cursor {
            continue;
        }
        if span_start >= end {
            break;
        }
        if span_start > cursor {
            uncovered = uncovered.saturating_add(span_start - cursor);
        }
        cursor = cursor.max(span_end);
        if cursor >= end {
            break;
        }
    }
    if cursor < end {
        uncovered = uncovered.saturating_add(end - cursor);
    }
    uncovered
}

fn merge_preferred_fragments(
    preferred: Vec<CatalogMediaFragment>,
    fallback: Vec<CatalogMediaFragment>,
    requested_time_ms: Option<i64>,
    window_start_ms: i64,
) -> Vec<CatalogMediaFragment> {
    if fallback.is_empty() {
        return preferred;
    }
    if preferred.is_empty() {
        return fallback;
    }
    let primary_spans = coalesced_coverage_spans(&preferred);
    let request_covered_by_primary = requested_time_ms.is_some_and(|time_ms| {
        primary_spans
            .iter()
            .any(|&(start, end)| start <= time_ms && time_ms < end)
    });
    let mut merged = Vec::with_capacity(preferred.len() + fallback.len());
    for candidate in fallback {
        let start = candidate.start_ms;
        let end = fragment_end_ms(&candidate).max(start.saturating_add(1));
        let covers_uncovered_request = !request_covered_by_primary
            && requested_time_ms.is_some_and(|time_ms| start <= time_ms && time_ms < end);
        let effective_start = start.max(window_start_ms);
        let uncovered_ms = if effective_start < end {
            uncovered_span_ms(effective_start, end, &primary_spans)
        } else {
            0
        };
        if covers_uncovered_request || uncovered_ms >= AUTO_STREAM_GAP_THRESHOLD_MS {
            merged.push((candidate, true));
        }
    }
    for primary in preferred {
        merged.push((primary, false));
    }
    merged.sort_by_key(|(fragment, is_fallback)| (fragment.start_ms, *is_fallback));
    let mut ordered = Vec::with_capacity(merged.len());
    let mut last_start_ms = i64::MIN;
    let mut last_end_ms = i64::MIN;
    for (fragment, is_fallback) in merged {
        let end_ms = fragment_end_ms(&fragment);
        if !ordered.is_empty() && is_fallback && fragment.start_ms <= last_start_ms {
            continue;
        }
        if ordered.is_empty() || end_ms > last_end_ms {
            last_start_ms = fragment.start_ms;
            last_end_ms = end_ms;
            ordered.push(fragment);
        }
    }
    ordered
}

fn leased_stored_media_fragments(
    catalog: &crate::storage::RecordingCatalogHandle,
    primary_stream_id: &str,
    fallback_stream_id: Option<&str>,
    splice_fallback: bool,
    requested_time_ms: Option<i64>,
    start_ms: i64,
    end_ms: i64,
) -> Result<
    (
        Vec<CatalogMediaFragment>,
        Vec<crate::storage::catalog::readers::LeaseSet>,
        String,
    ),
    ControlCommandError,
> {
    let (primary, primary_lease) = catalog
        .leased_media_fragments_in_range(primary_stream_id, start_ms, end_ms)
        .map_err(|error| stored_catalog_error("query stored media fragments", error))?;
    let mut leases = vec![primary_lease];
    let Some(fallback_id) = fallback_stream_id.filter(|id| *id != primary_stream_id) else {
        return Ok((primary, leases, primary_stream_id.to_owned()));
    };
    if !splice_fallback {
        let primary_covers_request = requested_time_ms.map_or(!primary.is_empty(), |time_ms| {
            primary
                .iter()
                .any(|fragment| fragment.start_ms <= time_ms && time_ms < fragment_end_ms(fragment))
        });
        if primary_covers_request {
            return Ok((primary, leases, primary_stream_id.to_owned()));
        }
        let (fallback, fallback_lease) = catalog
            .leased_media_fragments_in_range(fallback_id, start_ms, end_ms)
            .map_err(|error| {
                stored_catalog_error("query fallback stored media fragments", error)
            })?;
        leases.push(fallback_lease);
        return Ok((fallback, leases, fallback_id.to_owned()));
    }
    let (fallback, fallback_lease) = catalog
        .leased_media_fragments_in_range(fallback_id, start_ms, end_ms)
        .map_err(|error| stored_catalog_error("query fallback stored media fragments", error))?;
    leases.push(fallback_lease);
    let active_stream_id = if primary.is_empty() && !fallback.is_empty() {
        fallback_id.to_owned()
    } else {
        primary_stream_id.to_owned()
    };
    Ok((
        merge_preferred_fragments(primary, fallback, requested_time_ms, start_ms),
        leases,
        active_stream_id,
    ))
}

fn encode_stored_media_keyframe(
    state: &ServerState,
    request: StoredMediaBatchRequest<'_>,
) -> Result<StoredMediaBatch, ControlCommandError> {
    let catalog = state.catalog.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "recording catalog is unavailable",
        )
    })?;
    let primary_keyframe = catalog
        .leased_scrub_keyframe_at(
            request.source_id,
            request.stream_id,
            request.recording_stream_id,
            request.requested_time_ms,
        )
        .map_err(|error| stored_catalog_error("resolve stored media keyframe", error))?;
    let (resolved, _location_lease, active_recording_stream_id) = match primary_keyframe {
        Some((resolved, lease)) => (resolved, lease, request.recording_stream_id.to_owned()),
        None => {
            let Some(fallback_id) = request
                .fallback_recording_stream_id
                .filter(|id| *id != request.recording_stream_id)
            else {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::NotFound,
                    404,
                    "stored media timestamp is unavailable",
                ));
            };
            let fallback_stream = if request.stream_id == "main" {
                "sub"
            } else {
                "main"
            };
            let (resolved, lease) = catalog
                .leased_scrub_keyframe_at(
                    request.source_id,
                    fallback_stream,
                    fallback_id,
                    request.requested_time_ms,
                )
                .map_err(|error| {
                    stored_catalog_error("resolve fallback stored media keyframe", error)
                })?
                .ok_or_else(|| {
                    ControlCommandError::new(
                        proto::ErrorCode::NotFound,
                        404,
                        "stored media timestamp is unavailable",
                    )
                })?;
            (resolved, lease, fallback_id.to_owned())
        }
    };
    let fragment_start_ms = resolved.fragment_start_ms;
    let location = resolved.location;
    if location.keyframe_len > MAX_STORED_KEYFRAME_BYTES {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            413,
            "stored media keyframe exceeds 4 MiB",
        ));
    }
    let cache_key = (
        location.path.clone(),
        location.initialization_offset,
        location.initialization_len,
    );
    let cached_format = if resolved.finalized && location.archive.is_none() {
        state
            .stored_keyframe_formats
            .lock()
            .ok()
            .and_then(|cache| cache.get(&cache_key))
    } else {
        None
    };
    let (format, payload) = if let Some(format) = cached_format {
        let payload = read_stored_range(
            Path::new(&location.path),
            None,
            location.keyframe_offset,
            location.keyframe_len,
        )?;
        (format, payload)
    } else if location.archive.is_none() {
        read_local_keyframe_and_format(
            Path::new(&location.path),
            &location,
            resolved.finalized,
            &state.stored_keyframe_formats,
        )?
    } else {
        let initialization = read_stored_range(
            Path::new(&location.path),
            location.archive.as_ref(),
            location.initialization_offset,
            location.initialization_len,
        )?;
        let format = match indexed_video_format_from_init(&initialization, false)? {
            Some(format) => format,
            None => {
                let fragment_bytes = read_stored_range(
                    Path::new(&location.path),
                    location.archive.as_ref(),
                    location.fragment_offset,
                    location.fragment_len,
                )?;
                indexed_video_format(&initialization, Some(&fragment_bytes))?
            }
        };
        let payload = read_stored_range(
            Path::new(&location.path),
            location.archive.as_ref(),
            location.keyframe_offset,
            location.keyframe_len,
        )?;
        (format, payload)
    };
    let stream_binding_id = format!("stored:{}:video", request.stored_media_id);
    let configuration = proto::MediaDataConfiguration {
        stream_binding_id: stream_binding_id.clone(),
        codec: Some(proto::CodecDescriptor {
            name: format.decoder.codec,
            parameters: HashMap::new(),
        }),
        format: Some(proto::MediaDataFormat {
            format: Some(proto::media_data_format::Format::Video(
                proto::VideoDataFormat {
                    width: u32::from(format.decoder.width),
                    height: u32::from(format.decoder.height),
                    decoder_config: format.decoder.description,
                },
            )),
        }),
        configuration_revision: request.generation,
    };
    let chunk_count = protobuf_chunk_count(payload.len())?;
    let messages = payload
        .chunks(DATA_MESSAGE_CHUNK_BYTES)
        .enumerate()
        .map(|(chunk_index, chunk)| OutboundDataMessage {
            permit: None,
            target: request.media_target,
            group: format!("stored:{}", request.stored_media_id),
            message: proto::Message {
                message: Some(proto::message::Message::StoredMedia(
                    proto::StoredMediaMessage {
                        message: Some(proto::stored_media_message::Message::KeyFrame(
                            proto::StoredMediaKeyFrame {
                                stored_media_id: request.stored_media_id.to_owned(),
                                generation: request.generation,
                                configuration: Some(configuration.clone()),
                                frame: Some(proto::VideoDataFrame {
                                    stream_binding_id: stream_binding_id.clone(),
                                    frame_id: request.generation,
                                    timestamp: Some(millis_timestamp(fragment_start_ms)),
                                    fragment_index: u32::try_from(chunk_index).unwrap_or(u32::MAX),
                                    fragment_count: chunk_count,
                                    key_frame: true,
                                    payload: chunk.to_vec(),
                                    decode_time: None,
                                    configuration_revision: request.generation,
                                }),
                            },
                        )),
                    },
                )),
            },
        })
        .collect();
    Ok(StoredMediaBatch {
        archive: location.archive.is_some(),
        audio_timing: None,
        identifiers: request.identifiers,
        content_type: format.keyframe_content_type,
        active_recording_stream_id,
        fragment_time_ms: fragment_start_ms,
        delivered_through_ms: fragment_start_ms,
        messages,
    })
}

fn read_local_keyframe_and_format(
    path: &Path,
    location: &crate::storage::CatalogMediaObjectLocation,
    finalized: bool,
    cache: &Mutex<StoredKeyframeFormatCache>,
) -> Result<(IndexedVideoFormat, Vec<u8>), ControlCommandError> {
    stored_read::validate_length(location.initialization_len)?;
    stored_read::validate_length(location.keyframe_len)?;
    let mut file = File::open(path).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to open indexed recording: {error}"),
        )
    })?;
    let file_len = file
        .metadata()
        .map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("unable to inspect indexed recording: {error}"),
            )
        })?
        .len();
    let initialization = read_file_range(
        &mut file,
        file_len,
        location.initialization_offset,
        location.initialization_len,
    )?;
    let format = match indexed_video_format_from_init(&initialization, false)? {
        Some(format) => {
            if finalized && let Ok(mut guard) = cache.lock() {
                guard.insert(
                    (
                        location.path.clone(),
                        location.initialization_offset,
                        location.initialization_len,
                    ),
                    format.clone(),
                );
            }
            format
        }
        None => {
            stored_read::validate_length(location.fragment_len)?;
            let fragment_bytes = read_file_range(
                &mut file,
                file_len,
                location.fragment_offset,
                location.fragment_len,
            )?;
            indexed_video_format(&initialization, Some(&fragment_bytes))?
        }
    };
    let payload = read_file_range(
        &mut file,
        file_len,
        location.keyframe_offset,
        location.keyframe_len,
    )?;
    Ok((format, payload))
}

fn read_file_range(
    file: &mut File,
    file_len: u64,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>, ControlCommandError> {
    if offset.checked_add(length).is_none_or(|end| end > file_len) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "stored media byte range exceeds its indexed recording",
        ));
    }
    file.seek(SeekFrom::Start(offset)).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to seek indexed recording: {error}"),
        )
    })?;
    let capacity = usize::try_from(length).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "stored media byte range does not fit memory",
        )
    })?;
    let mut payload = vec![0; capacity];
    file.read_exact(&mut payload).map_err(|error| {
        let message = if error.kind() == std::io::ErrorKind::UnexpectedEof {
            "indexed recording byte range was truncated".to_owned()
        } else {
            format!("unable to read indexed recording: {error}")
        };
        ControlCommandError::new(proto::ErrorCode::Internal, 500, message)
    })?;
    Ok(payload)
}

fn stored_media_continuation_batch(
    state: &ServerState,
    request: StoredMediaBatchRequest<'_>,
    end_time_ms: i64,
) -> Result<Option<StoredMediaBatch>, ControlCommandError> {
    let catalog = state.catalog.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "recording catalog is unavailable",
        )
    })?;
    let (mut fragments, _fragment_leases, active_recording_stream_id) =
        leased_stored_media_fragments(
            catalog,
            request.recording_stream_id,
            request.fallback_recording_stream_id,
            request.splice_fallback,
            None,
            request.requested_time_ms,
            end_time_ms,
        )?;
    fragments.retain(|fragment| fragment_end_ms(fragment) > request.requested_time_ms);
    let Some(time_ms) = fragments.first().map(|fragment| fragment.start_ms) else {
        return Ok(None);
    };
    let mut batch = encode_stored_media_fragments(
        request.stored_media_id,
        request.generation,
        time_ms,
        request.media_target,
        fragments,
        request.identifiers,
    )?;
    batch.active_recording_stream_id = active_recording_stream_id;
    Ok(Some(batch))
}

fn encode_stored_media_fragments(
    stored_media_id: &str,
    generation: u64,
    fragment_time_ms: i64,
    media_target: DataChannelTarget,
    fragments: Vec<CatalogMediaFragment>,
    identifiers: StoredMediaIdentifiers,
) -> Result<StoredMediaBatch, ControlCommandError> {
    stored_encoding::encode(
        stored_media_id,
        generation,
        fragment_time_ms,
        media_target,
        fragments,
        identifiers,
    )
}

fn stored_media_status(
    end_time_ms: Option<i64>,
    delivered_through_ms: i64,
) -> proto::StoredMediaStatus {
    if end_time_ms.is_some_and(|end_time_ms| delivered_through_ms >= end_time_ms) {
        proto::StoredMediaStatus::Ended
    } else {
        proto::StoredMediaStatus::Active
    }
}

fn terminal_stored_media_notification(state: &proto::StoredMediaState) -> Vec<proto::Notification> {
    if state.status != proto::StoredMediaStatus::Ended as i32 {
        return Vec::new();
    }
    vec![proto::Notification {
        event: Some(proto::notification::Event::StoredMediaState(state.clone())),
    }]
}

fn proto_stored_media_state(
    stored_media_id: &str,
    cursor: &StoredMediaCursor,
) -> proto::StoredMediaState {
    proto::StoredMediaState {
        archive: cursor.archive,
        recorded_audio: Some(cursor.recorded_audio.clone()),
        stored_media_id: stored_media_id.to_owned(),
        status: cursor.status as i32,
        generation: cursor.generation,
        requested_time: Some(millis_timestamp(cursor.requested_time_ms)),
        fragment_time: Some(millis_timestamp(cursor.fragment_time_ms)),
        end_time: cursor.end_time_ms.map(millis_timestamp),
        mode: cursor.mode as i32,
        playing: cursor.playing,
        playback_rate: cursor.playback_rate,
        delivery: Some(proto::StoredMediaDelivery {
            media_channel: cursor.media_channel as i32,
            content_type: cursor.content_type.clone(),
            data_payload_routes: Vec::new(),
            max_buffer_duration: Some(millis_duration(cursor.max_buffer_ms)),
        }),
    }
}

fn read_stored_range(
    path: &Path,
    archive: Option<&crate::storage::catalog::archive_playback::ArchiveRead>,
    offset: u64,
    length: u64,
) -> Result<Vec<u8>, ControlCommandError> {
    let work = crate::storage::archive::target::Work {
        deadline: Instant::now() + Duration::from_secs(30),
        cancelled: &|| false,
    };
    read_stored_range_with_work(
        StoredReadRange {
            path,
            archive,
            offset,
            length,
        },
        &work,
    )
}

fn read_stored_range_with_work(
    range: StoredReadRange<'_>,
    work: &crate::storage::archive::target::Work<'_>,
) -> Result<Vec<u8>, ControlCommandError> {
    stored_read::read(range, work)
}

fn fragmented_mp4_content_type(initialization: &[u8]) -> Result<String, ControlCommandError> {
    let reader = mp4::Mp4Reader::read_header(
        Cursor::new(initialization),
        initialization.len().try_into().unwrap_or(u64::MAX),
    )
    .map_err(|error| stored_mp4_period_error("parse initialization", error))?;
    let mut codecs = Vec::new();
    let mut has_video = false;
    for track in reader.tracks().values() {
        has_video |= append_fragmented_mp4_codecs(track, &mut codecs)?;
    }
    if !has_video {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "indexed MP4 initialization has no supported video track",
        ));
    }
    // Track maps do not retain order. Refill compares this MIME string across periods.
    codecs.sort_unstable();
    codecs.dedup();
    Ok(format!("video/mp4; codecs=\"{}\"", codecs.join(", ")))
}

fn append_fragmented_mp4_codecs(
    track: &mp4::Mp4Track,
    codecs: &mut Vec<String>,
) -> Result<bool, ControlCommandError> {
    let track_type = track
        .track_type()
        .map_err(|error| stored_mp4_period_error("read track type", error))?;
    match track_type {
        mp4::TrackType::Video => {
            let mut video = false;
            for index in 1..=track.sample_description_count() {
                let decoder = track
                    .video_decoder_config_for_description(u32::try_from(index).unwrap_or(u32::MAX))
                    .map_err(|error| stored_mp4_period_error("read video codec", error))?;
                if let Some(decoder) = decoder {
                    video = true;
                    codecs.push(decoder.codec);
                }
            }
            Ok(video)
        }
        mp4::TrackType::Audio => {
            if matches!(track.media_type(), Ok(mp4::MediaType::AAC)) {
                codecs.push("mp4a.40.2".to_owned());
            }
            Ok(false)
        }
        mp4::TrackType::Subtitle => Ok(false),
    }
}

fn stored_media_period(
    initialization: &[u8],
    mut fragment: Vec<u8>,
) -> Result<StoredMediaPeriod, ControlCommandError> {
    // Parse only initialization + leading moof header (avoid copying mdat payload).
    let moof_len = mp4::BoxHeader::read(&mut Cursor::new(fragment.as_slice()))
        .ok()
        .filter(|header| {
            header.name == mp4::BoxType::MoofBox
                && header.size >= 8
                && header.size <= fragment.len() as u64
        })
        .map_or(fragment.len(), |header| header.size as usize);
    let mut media = Vec::with_capacity(initialization.len() + moof_len);
    media.extend_from_slice(initialization);
    media.extend_from_slice(&fragment[..moof_len]);
    let reader = mp4::Mp4Reader::read_header(
        Cursor::new(media),
        (initialization.len() + moof_len)
            .try_into()
            .unwrap_or(u64::MAX),
    )
    .map_err(|error| stored_mp4_period_error("parse", error))?;
    let mut tracks = reader.tracks().iter().collect::<Vec<_>>();
    tracks.sort_unstable_by_key(|(track_id, _)| **track_id);
    let mut sample_descriptions = Vec::with_capacity(tracks.len());
    let mut track_configs = Vec::with_capacity(tracks.len());
    for (_, track) in tracks {
        let sample_description = if track.sample_count() == 0 {
            1
        } else {
            track
                .sample_description_index(1)
                .map_err(|error| stored_mp4_period_error("resolve sample description", error))?
        };
        sample_descriptions.push(sample_description);
        track_configs.push(mp4::FragmentedTrackConfig {
            track_type: track
                .track_type()
                .map_err(|error| stored_mp4_period_error("read track type", error))?,
            timescale: track.timescale(),
            language: track.language().to_owned(),
            sample_descriptions: vec![
                track
                    .media_config_for_description(sample_description)
                    .map_err(|error| stored_mp4_period_error("read sample description", error))?,
            ],
        });
    }
    let config = mp4::Mp4Config {
        major_brand: *reader.major_brand(),
        minor_version: reader.minor_version(),
        compatible_brands: reader.compatible_brands().to_vec(),
        timescale: reader.timescale(),
    };
    let writer = mp4::FragmentedMp4Writer::write_start_with_sample_descriptions(
        Cursor::new(Vec::new()),
        &config,
        &track_configs,
    )
    .map_err(|error| stored_mp4_period_error("write initialization", error))?;
    let range = writer.initialization();
    let bytes = writer.into_writer().into_inner();
    let initialization =
        bytes[range.offset as usize..(range.offset + range.size) as usize].to_vec();
    mp4::normalize_fragment_sample_description_indices_in_place(&mut fragment)
        .map_err(|error| stored_mp4_period_error("normalize fragment", error))?;
    let content_type = fragmented_mp4_content_type(&initialization)?;
    Ok(StoredMediaPeriod {
        sample_descriptions,
        initialization,
        fragment,
        content_type,
    })
}

fn stored_mp4_period_error(context: &str, error: mp4::Error) -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Internal,
        500,
        format!("unable to {context} stored MP4 period: {error}"),
    )
}

fn append_initialization_messages(
    messages: &mut Vec<OutboundDataMessage>,
    stored_media_id: &str,
    generation: u64,
    initialization_id: u64,
    content_type: &str,
    media_target: DataChannelTarget,
    payload: &[u8],
) -> Result<(), ControlCommandError> {
    let init_target = match media_target {
        DataChannelTarget::StoredMedia => DataChannelTarget::StoredMedia,
        DataChannelTarget::Reliable
        | DataChannelTarget::Unreliable
        | DataChannelTarget::StoredMediaScrub => DataChannelTarget::Reliable,
    };
    let chunk_count = protobuf_chunk_count(payload.len())?;
    for (chunk_index, chunk) in payload.chunks(DATA_MESSAGE_CHUNK_BYTES).enumerate() {
        messages.push(OutboundDataMessage {
            permit: None,
            target: init_target,
            group: format!("stored:{stored_media_id}"),
            message: proto::Message {
                message: Some(proto::message::Message::StoredMedia(
                    proto::StoredMediaMessage {
                        message: Some(proto::stored_media_message::Message::Initialization(
                            proto::StoredMediaInitialization {
                                stored_media_id: stored_media_id.to_owned(),
                                generation,
                                initialization_id,
                                content_type: content_type.to_owned(),
                                chunk_index: u32::try_from(chunk_index).unwrap_or(u32::MAX),
                                chunk_count,
                                payload: chunk.to_vec(),
                            },
                        )),
                    },
                )),
            },
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn append_fragment_messages(
    messages: &mut Vec<OutboundDataMessage>,
    stored_media_id: &str,
    generation: u64,
    initialization_id: u64,
    sequence: u64,
    start_time_ms: i64,
    duration_ms: u64,
    target: DataChannelTarget,
    payload: &[u8],
) -> Result<(), ControlCommandError> {
    let chunk_count = protobuf_chunk_count(payload.len())?;
    for (chunk_index, chunk) in payload.chunks(DATA_MESSAGE_CHUNK_BYTES).enumerate() {
        messages.push(OutboundDataMessage {
            permit: None,
            target,
            group: format!("stored:{stored_media_id}"),
            message: proto::Message {
                message: Some(proto::message::Message::StoredMedia(
                    proto::StoredMediaMessage {
                        message: Some(proto::stored_media_message::Message::Fragment(
                            proto::StoredMediaFragment {
                                stored_media_id: stored_media_id.to_owned(),
                                generation,
                                initialization_id,
                                sequence,
                                start_time: Some(millis_timestamp(start_time_ms)),
                                duration: Some(millis_duration(duration_ms)),
                                chunk_index: u32::try_from(chunk_index).unwrap_or(u32::MAX),
                                chunk_count,
                                payload: chunk.to_vec(),
                            },
                        )),
                    },
                )),
            },
        });
    }
    Ok(())
}

fn protobuf_chunk_count(payload_len: usize) -> Result<u32, ControlCommandError> {
    u32::try_from(payload_len.div_ceil(DATA_MESSAGE_CHUNK_BYTES)).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "stored media object requires too many protobuf chunks",
        )
    })
}

fn millis_duration(milliseconds: u64) -> prost_types::Duration {
    prost_types::Duration {
        seconds: i64::try_from(milliseconds / 1_000).unwrap_or(i64::MAX),
        nanos: i32::try_from((milliseconds % 1_000) * 1_000_000).unwrap_or(0),
    }
}

fn stored_catalog_error(context: &str, error: anyhow::Error) -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Internal,
        500,
        format!("unable to {context}: {error}"),
    )
}

fn start_event_search_query(
    state: &ServerState,
    session_id: SessionId,
    request: proto::QueryEvents,
    access: crate::access::CameraAccess,
    workflow: Option<crate::storage::catalog::workflow::Query>,
    query_principal: event_search::EventSearchQueryPrincipal,
) -> Result<proto::EventSearchDelivery, ControlCommandError> {
    validate_client_id(&request.query_id, "event search query ID")?;
    let (_, channel) = data_channel_target(request.channel)?;
    if channel != proto::DataChannelKind::ReliableData {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search results require reliable-data",
        ));
    }
    event_search_catalog(state)?;
    let group = format!("event-search-query:{}", request.query_id);
    let cancelled = register_event_search_task(state, session_id, &group)?;
    let worker_state = state.clone();
    let query_id = request.query_id.clone();
    let delivery = proto::EventSearchDelivery {
        query_id: query_id.clone(),
        channel: channel as i32,
    };
    let worker_group = group.clone();
    let worker_cancelled = cancelled.clone();
    let spawn = std::thread::Builder::new()
        .name("event-search-query".to_owned())
        .spawn(move || {
            let result = query_events(
                &worker_state,
                request,
                &access,
                workflow,
                query_principal,
                Some(worker_cancelled.clone()),
            )
            .map(|(_, messages)| messages);
            deliver_event_search_task(
                &worker_state,
                session_id,
                &worker_group,
                &worker_cancelled,
                result,
                Some(query_id),
                None,
            );
        });
    if let Err(error) = spawn {
        finish_event_search_task(state, session_id, &group, &cancelled);
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            format!("unable to start event search query: {error}"),
        ));
    }
    Ok(delivery)
}

fn start_event_search_media(
    state: &ServerState,
    session_id: SessionId,
    request: proto::FetchEventSearchMedia,
) -> Result<proto::EventSearchMediaDelivery, ControlCommandError> {
    validate_client_id(&request.transfer_id, "event search transfer ID")?;
    if request.objects.is_empty() || request.objects.len() > MAX_EVENT_SEARCH_MEDIA_OBJECTS {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search media transfer requires 1 to 64 objects",
        ));
    }
    let (_, channel) = data_channel_target(request.channel)?;
    event_search_catalog(state)?;
    let object_count = u32::try_from(request.objects.len()).unwrap_or(u32::MAX);
    let group = format!("event-search-media:{}", request.transfer_id);
    let cancelled = register_event_search_task(state, session_id, &group)?;
    let worker_state = state.clone();
    let transfer_id = request.transfer_id.clone();
    let delivery = proto::EventSearchMediaDelivery {
        transfer_id: transfer_id.clone(),
        channel: channel as i32,
        object_count,
    };
    let worker_group = group.clone();
    let worker_cancelled = cancelled.clone();
    let spawn = std::thread::Builder::new()
        .name("event-search-media".to_owned())
        .spawn(move || {
            let result =
                stream_event_search_media(&worker_state, &request, &worker_cancelled, |message| {
                    worker_state
                        .webrtc
                        .enqueue_api_data(session_id, message, worker_cancelled.clone())
                        .map_err(|error| {
                            ControlCommandError::new(
                                proto::ErrorCode::Unavailable,
                                503,
                                format!("event search media delivery stopped: {error}"),
                            )
                        })
                });
            if let Err(error) = result
                && !worker_cancelled.load(Ordering::Acquire)
            {
                let message = event_search_message(
                    DataChannelTarget::Reliable,
                    &worker_group,
                    proto::event_search_message::Message::Error(proto::EventSearchError {
                        context: Some(proto::event_search_error::Context::TransferId(transfer_id)),
                        code: error.code as i32,
                        message: error.message,
                    }),
                );
                let _ = worker_state.webrtc.enqueue_api_data(
                    session_id,
                    message,
                    worker_cancelled.clone(),
                );
            }
            let completion_state = worker_state.clone();
            let completion_group = worker_group.clone();
            let completion_cancelled = worker_cancelled.clone();
            let _ = worker_state.webrtc.complete_api_data_group(
                session_id,
                worker_group,
                Box::new(move || {
                    finish_event_search_task(
                        &completion_state,
                        session_id,
                        &completion_group,
                        &completion_cancelled,
                    );
                }),
            );
        });
    if let Err(error) = spawn {
        finish_event_search_task(state, session_id, &group, &cancelled);
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            format!("unable to start event search media transfer: {error}"),
        ));
    }
    Ok(delivery)
}

fn register_event_search_task(
    state: &ServerState,
    session_id: SessionId,
    group: &str,
) -> Result<Arc<AtomicBool>, ControlCommandError> {
    session_lifecycle::admit(state, session_id, || {
        insert_event_search_task(state, session_id, group)
    })
}

fn insert_event_search_task(
    state: &ServerState,
    session_id: SessionId,
    group: &str,
) -> Result<Arc<AtomicBool>, ControlCommandError> {
    let mut tasks = state
        .event_search_tasks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (session_id, group.to_owned());
    if tasks.contains_key(&key) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "event search query or transfer ID is already active",
        ));
    }
    if tasks.len() >= MAX_EVENT_SEARCH_TASKS
        || tasks
            .keys()
            .filter(|(owner_session_id, _)| *owner_session_id == session_id)
            .count()
            >= MAX_EVENT_SEARCH_TASKS_PER_SESSION
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            429,
            "event search task limit is reached",
        ));
    }
    let cancelled = Arc::new(AtomicBool::new(false));
    tasks.insert(key, cancelled.clone());
    Ok(cancelled)
}

fn cancel_event_search_task(state: &ServerState, session_id: SessionId, group: &str) {
    let cancelled = state
        .event_search_tasks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&(session_id, group.to_owned()))
        .cloned();
    if let Some(cancelled) = cancelled {
        cancelled.store(true, Ordering::Release);
    }
}

#[allow(clippy::too_many_arguments)]
fn deliver_event_search_task(
    state: &ServerState,
    session_id: SessionId,
    group: &str,
    cancelled: &Arc<AtomicBool>,
    result: Result<Vec<OutboundDataMessage>, ControlCommandError>,
    query_id: Option<String>,
    transfer_id: Option<String>,
) {
    let messages = match result {
        Ok(messages) => messages,
        Err(error) if !cancelled.load(Ordering::Acquire) => vec![event_search_message(
            DataChannelTarget::Reliable,
            group,
            proto::event_search_message::Message::Error(proto::EventSearchError {
                context: query_id
                    .map(proto::event_search_error::Context::QueryId)
                    .or_else(|| transfer_id.map(proto::event_search_error::Context::TransferId)),
                code: error.code as i32,
                message: error.message,
            }),
        )],
        Err(_) => Vec::new(),
    };
    for message in messages {
        if cancelled.load(Ordering::Acquire)
            || state
                .webrtc
                .enqueue_api_data(session_id, message, cancelled.clone())
                .is_err()
        {
            break;
        }
    }
    let completion_state = state.clone();
    let completion_group = group.to_owned();
    let completion_cancelled = cancelled.clone();
    let _ = state.webrtc.complete_api_data_group(
        session_id,
        group.to_owned(),
        Box::new(move || {
            finish_event_search_task(
                &completion_state,
                session_id,
                &completion_group,
                &completion_cancelled,
            );
        }),
    );
}

fn finish_event_search_task(
    state: &ServerState,
    session_id: SessionId,
    group: &str,
    cancelled: &Arc<AtomicBool>,
) {
    let mut tasks = state
        .event_search_tasks
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (session_id, group.to_owned());
    if tasks
        .get(&key)
        .is_some_and(|active| Arc::ptr_eq(active, cancelled))
    {
        tasks.remove(&key);
    }
}

fn replace_event_search_terms(
    state: &ServerState,
    request: &proto::ReplaceEventSearchTerms,
) -> Result<(), ControlCommandError> {
    validate_client_id(&request.event_id, "event ID")?;
    validate_client_id(&request.source_id, "event source ID")?;
    if request.terms.len() > 64 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search term count exceeds 64",
        ));
    }
    let catalog = event_search_catalog(state)?;
    require_stored_event(catalog, &request.event_id, &request.source_id)?;
    let terms = request
        .terms
        .iter()
        .map(|term| {
            let field = storage_event_search_field(term.field)?;
            if field == EventSearchField::EventType {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "event type search terms are catalog-owned",
                ));
            }
            let value = term.value.split_whitespace().collect::<Vec<_>>().join(" ");
            if value.is_empty() || value.len() > 256 {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "event search terms must contain 1 to 256 UTF-8 bytes",
                ));
            }
            Ok(EventSearchTerm { field, value })
        })
        .collect::<Result<Vec<_>, _>>()?;
    EventSearch::new(catalog.clone())
        .replace_terms(&request.event_id, &terms)
        .map_err(|error| stored_catalog_error("replace event search terms", error))
}

fn set_event_search_embedding(
    state: &ServerState,
    request: &proto::SetEventSearchEmbedding,
) -> Result<(), ControlCommandError> {
    validate_client_id(&request.event_id, "event ID")?;
    validate_client_id(&request.source_id, "event source ID")?;
    let catalog = event_search_catalog(state)?;
    require_stored_event(catalog, &request.event_id, &request.source_id)?;
    let input = event_search_proto::parse_embedding_input(request.embedding.as_ref())?;
    EventSearch::new(catalog.clone())
        .set_embedding_with_provenance(&request.event_id, input)
        .map_err(|error| event_search_error("set event search embedding", error))
}

fn delete_event_search_embedding(
    state: &ServerState,
    request: &proto::DeleteEventSearchEmbedding,
) -> Result<(), ControlCommandError> {
    validate_client_id(&request.event_id, "event ID")?;
    validate_client_id(&request.source_id, "event source ID")?;
    let catalog = event_search_catalog(state)?;
    require_stored_event(catalog, &request.event_id, &request.source_id)?;
    let version =
        (!request.model_version.trim().is_empty()).then_some(request.model_version.as_str());
    EventSearch::new(catalog.clone())
        .delete_embedding(&request.event_id, &request.model_id, version)
        .map(|_| ())
        .map_err(|error| event_search_error("delete event search embedding", error))
}

struct AdvancedEventQueryScope {
    start_ms: i64,
    end_ms: i64,
    preview_before_ms: u64,
    preview_after_ms: u64,
    page_size: u32,
    page_token: Option<String>,
    workflow: Option<crate::storage::catalog::workflow::Query>,
    query_principal: event_search::EventSearchQueryPrincipal,
    cancelled: Option<Arc<AtomicBool>>,
}

type AuthorizedCameraGroups =
    std::collections::BTreeMap<String, std::collections::BTreeSet<String>>;

fn collect_authorized_camera_scope(
    state: &ServerState,
    access: &crate::access::CameraAccess,
    source_id: Option<&str>,
    stream_id: &str,
) -> Result<(Vec<String>, AuthorizedCameraGroups), ControlCommandError> {
    let requested_sources: Vec<String> = source_id.map(str::to_owned).into_iter().collect();
    let visible_entries = camera_access::query_cameras(state, access, &requested_sources)?;
    let mut authorized_cameras = Vec::with_capacity(visible_entries.len());
    let mut camera_groups: AuthorizedCameraGroups = std::collections::BTreeMap::new();
    for entry in visible_entries {
        if !entry
            .info
            .profiles
            .iter()
            .any(|profile| profile.stream == stream_id)
        {
            continue;
        }
        let camera_id = entry.info.id;
        for group in entry.groups {
            camera_groups
                .entry(group)
                .or_default()
                .insert(camera_id.clone());
        }
        authorized_cameras.push(camera_id);
    }
    Ok((authorized_cameras, camera_groups))
}

fn normalize_camera_query_text(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

const RESERVED_EVENT_KIND_QUERY_TOKENS: &[&str] = &[
    "animal", "audio", "doorbell", "face", "human", "motion", "package", "person", "pet", "sound",
    "story", "vehicle",
];

fn camera_name_matches_query(name: &str, normalized_query: &str) -> bool {
    let normalized_name = normalize_camera_query_text(name);
    if normalized_name == normalized_query {
        return true;
    }
    let name_words: Vec<&str> = normalized_name.split_whitespace().collect();
    let query_words: Vec<&str> = normalized_query.split_whitespace().collect();
    if name_words.is_empty() || query_words.is_empty() {
        return false;
    }
    if query_words.len() >= 2 && query_words.len() <= name_words.len() {
        // Match full-phrase or multi-token word prefixes in order (e.g. "front ga" -> "Front Gate").
        let mut cursor = 0usize;
        for token in query_words {
            if token.len() < 2 {
                return false;
            }
            let Some(offset) = name_words[cursor..]
                .iter()
                .position(|word| word.starts_with(token))
            else {
                return false;
            };
            cursor += offset + 1;
        }
        return true;
    }
    // Single-token camera queries match whole words or prefixes (e.g. "argus" -> "Argus Solar"),
    // except generic event kinds (e.g. "person", "vehicle") so event-type searches stay unfiltered.
    query_words.len() == 1
        && normalized_query.len() >= 3
        && !RESERVED_EVENT_KIND_QUERY_TOKENS.contains(&normalized_query)
        && name_words
            .iter()
            .any(|word| word.starts_with(normalized_query))
}

fn matching_camera_source_ids(
    state: &ServerState,
    allowed_sources: &[String],
    normalized_text: &str,
) -> Vec<String> {
    if normalized_text.len() < 2 {
        return Vec::new();
    }
    let mut matched = Vec::new();
    for source_id in allowed_sources {
        let Some(camera) = state.camera(source_id) else {
            continue;
        };
        let matches_name = camera
            .info
            .name
            .as_deref()
            .is_some_and(|name| camera_name_matches_query(name, normalized_text));
        if matches_name
            || normalize_camera_query_text(&camera.info.id) == normalized_text
            || normalize_camera_query_text(&camera.info.ip) == normalized_text
        {
            matched.push(camera.info.id);
        }
    }
    matched.sort_unstable();
    matched.dedup();
    matched
}

fn expand_camera_name_text_predicates(
    state: &ServerState,
    authorized_cameras: &[String],
    expression: crate::storage::search::expression::Expression<
        crate::storage::search::predicate::Predicate,
    >,
) -> crate::storage::search::expression::Expression<crate::storage::search::predicate::Predicate> {
    use crate::storage::search::{
        expression::Expression,
        predicate::{LabelField, Predicate},
    };
    match expression {
        Expression::Predicate(Predicate::Text {
            field: None,
            prefix,
        }) => {
            let normalized = normalize_camera_query_text(&prefix);
            let matched = matching_camera_source_ids(state, authorized_cameras, &normalized);
            let text_leaf = Expression::Predicate(Predicate::Text {
                field: None,
                prefix,
            });
            if matched.is_empty() {
                text_leaf
            } else {
                Expression::Or(vec![
                    Expression::Predicate(Predicate::Label(LabelField::Camera, matched)),
                    text_leaf,
                ])
            }
        }
        Expression::Predicate(other) => Expression::Predicate(other),
        Expression::Not(child) => Expression::Not(Box::new(expand_camera_name_text_predicates(
            state,
            authorized_cameras,
            *child,
        ))),
        Expression::And(children) => Expression::And(
            children
                .into_iter()
                .map(|child| expand_camera_name_text_predicates(state, authorized_cameras, child))
                .collect(),
        ),
        Expression::Or(children) => Expression::Or(
            children
                .into_iter()
                .map(|child| expand_camera_name_text_predicates(state, authorized_cameras, child))
                .collect(),
        ),
    }
}

fn execute_advanced_event_query(
    state: &ServerState,
    search: &EventSearch,
    access: &crate::access::CameraAccess,
    source_id: Option<&str>,
    stream_id: &str,
    advanced: proto::EventAdvancedSearch,
    scope: AdvancedEventQueryScope,
) -> Result<crate::storage::EventSearchPage, ControlCommandError> {
    let raw_expr = advanced.expression.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "advanced event search expression is required",
        )
    })?;
    let parsed_expr = event_search_proto::parse_proto_expression(raw_expr)?;
    let validated_expr = crate::storage::search::predicate::validate_expression(
        advanced.expression_version,
        &parsed_expr,
    )
    .map_err(|error| {
        ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, error.message())
    })?;
    let normalized_summary =
        crate::storage::search::predicate::summarize_expression(&validated_expr);
    let semantic = event_search_proto::parse_semantic_ranking(advanced.semantic.as_ref())?;
    let (authorized_cameras, camera_groups) =
        collect_authorized_camera_scope(state, access, source_id, stream_id)?;
    let expression = expand_camera_name_text_predicates(state, &authorized_cameras, validated_expr);
    let canonical_hash =
        crate::storage::search::predicate::canonical_hash(advanced.expression_version, &expression);
    search
        .search_advanced(crate::storage::EventAdvancedSearchQuery {
            expression_version: advanced.expression_version,
            expression,
            canonical_hash,
            normalized_summary,
            authorized_cameras,
            camera_groups,
            stream_id: stream_id.to_owned(),
            start_time_ms: scope.start_ms,
            end_time_ms: scope.end_ms,
            preview_before_ms: scope.preview_before_ms,
            preview_after_ms: scope.preview_after_ms,
            page_size: scope.page_size,
            page_token: scope.page_token,
            include_preview_keyframes: false,
            workflow: scope.workflow,
            workflow_actor: scope.query_principal.workflow_actor,
            semantic,
            policy_revision: scope.query_principal.policy_revision,
            is_admin: scope.query_principal.is_admin,
            max_candidates: 10_000,
            cancelled: scope.cancelled,
        })
        .map_err(|error| event_search_error("search event expression", error))
}

fn query_events(
    state: &ServerState,
    request: proto::QueryEvents,
    access: &crate::access::CameraAccess,
    workflow: Option<crate::storage::catalog::workflow::Query>,
    query_principal: event_search::EventSearchQueryPrincipal,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<(proto::EventSearchDelivery, Vec<OutboundDataMessage>), ControlCommandError> {
    camera_access::authorize_event_query(access, &request)?;
    validate_client_id(&request.query_id, "event search query ID")?;
    let (target, channel) = data_channel_target(request.channel)?;
    if target != DataChannelTarget::Reliable {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search results require reliable-data",
        ));
    }
    validate_event_search_stream(&request.stream_id)?;
    if let Some(source_id) = request.source_id.as_deref() {
        validate_event_search_source(state, source_id, &request.stream_id)?;
    }
    let start_ms = required_timestamp_ms(request.start_time.as_ref(), "event search start time")?;
    let end_ms = required_timestamp_ms(request.end_time.as_ref(), "event search end time")?;
    if start_ms >= end_ms {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search start must precede its end",
        ));
    }
    if end_ms.saturating_sub(start_ms) > 31 * 86_400_000 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search window exceeds 31 days",
        ));
    }
    let preview_before_ms =
        event_search_preview_ms(request.preview_before.as_ref(), DEFAULT_PREVIEW_BEFORE_MS)?;
    let preview_after_ms =
        event_search_preview_ms(request.preview_after.as_ref(), DEFAULT_PREVIEW_AFTER_MS)?;
    if preview_before_ms.saturating_add(preview_after_ms) > 60_000 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event preview window exceeds 60 seconds",
        ));
    }
    let page_size = if request.page_size == 0 {
        50
    } else {
        request.page_size
    };
    if page_size > 128 || request.offset != 0 || request.page_token.len() > 4_096 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search page size, offset, or page token is invalid",
        ));
    }
    let page_token = (!request.page_token.is_empty())
        .then(|| open_event_page_token(state, &request.page_token))
        .transpose()?;

    let is_admin = query_principal.is_admin;
    let catalog = event_search_catalog(state)?;
    let search = EventSearch::new(catalog.clone());
    let mut include_preview_keyframes = true;
    let mut page = match request.search {
        Some(proto::query_events::Search::Metadata(metadata)) => {
            validate_event_metadata_search(&metadata)?;
            include_preview_keyframes = metadata.include_preview_keyframes;
            if request.source_id.is_some() {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "metadata search sources must use the metadata filter",
                ));
            }
            let source_ids = if metadata.source_ids.is_empty() {
                camera_access::query_cameras(state, access, &[])?
                    .into_iter()
                    .filter(|camera| {
                        camera
                            .info
                            .profiles
                            .iter()
                            .any(|profile| profile.stream == request.stream_id)
                    })
                    .map(|camera| camera.info.id)
                    .collect()
            } else {
                for source_id in &metadata.source_ids {
                    validate_event_search_source(state, source_id, &request.stream_id)?;
                }
                metadata.source_ids
            };
            let origins = metadata
                .origins
                .into_iter()
                .map(storage_event_source)
                .collect::<Result<Vec<_>, _>>()?;
            let image = match proto::EventImageFilter::try_from(metadata.image) {
                Ok(proto::EventImageFilter::Any) => EventImageFilter::Any,
                Ok(proto::EventImageFilter::WithImage) => EventImageFilter::WithImage,
                Ok(proto::EventImageFilter::WithoutImage) => EventImageFilter::WithoutImage,
                Err(_) => {
                    return Err(ControlCommandError::new(
                        proto::ErrorCode::InvalidRequest,
                        400,
                        "event image filter is invalid",
                    ));
                }
            };
            let confidence_bands = metadata
                .confidence_bands
                .iter()
                .copied()
                .map(analytics::proto_map::parse_confidence_band)
                .collect::<Result<Vec<_>, _>>()?;
            if source_ids.is_empty() {
                crate::storage::EventSearchPage {
                    hits: Vec::new(),
                    next_page_token: None,
                    candidates_truncated: false,
                    workflow_counts: workflow.as_ref().map(|_| Default::default()),
                    normalized_summary: None,
                    semantic_summary: None,
                    diagnostics: None,
                }
            } else {
                // ponytail: Route camera display-name free-text queries to matching source_ids
                // instead of scanning other cameras. Unioning cross-camera text hits needs a
                // multi-source cursor in storage/catalog.rs.
                let matched_sources = metadata
                    .text
                    .as_deref()
                    .map(|raw| {
                        matching_camera_source_ids(
                            state,
                            &source_ids,
                            &normalize_camera_query_text(raw),
                        )
                    })
                    .unwrap_or_default();
                let (effective_sources, effective_text) = if matched_sources.is_empty() {
                    (source_ids, metadata.text)
                } else {
                    (matched_sources, None)
                };
                search
                    .search_metadata(EventMetadataQuery {
                        event_ids: metadata.event_ids,
                        source_ids: effective_sources,
                        event_types: metadata.event_types,
                        origins,
                        zones: metadata.zones,
                        include_missing_zone: metadata.include_missing_zone,
                        minimum_confidence: metadata.minimum_confidence,
                        confidence_bands,
                        image,
                        text: effective_text,
                        stream_id: request.stream_id.clone(),
                        start_time_ms: start_ms,
                        end_time_ms: end_ms,
                        preview_before_ms,
                        preview_after_ms,
                        page_size,
                        page_token,
                        include_preview_keyframes: false,
                        workflow,
                    })
                    .map_err(|error| event_search_error("search event metadata", error))?
            }
        }
        Some(proto::query_events::Search::Text(text)) => {
            let query_text = text.query.trim();
            if query_text.is_empty() || query_text.len() > 256 {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "event text search must contain 1 to 256 UTF-8 bytes",
                ));
            }
            let field = text.field.map(storage_event_search_field).transpose()?;
            let matched_sources = if field.is_none() {
                let (authorized_cameras, _) = collect_authorized_camera_scope(
                    state,
                    access,
                    request.source_id.as_deref(),
                    &request.stream_id,
                )?;
                matching_camera_source_ids(
                    state,
                    &authorized_cameras,
                    &normalize_camera_query_text(query_text),
                )
            } else {
                Vec::new()
            };
            if !matched_sources.is_empty() {
                search
                    .search_metadata(EventMetadataQuery {
                        event_ids: Vec::new(),
                        source_ids: matched_sources,
                        event_types: Vec::new(),
                        origins: Vec::new(),
                        zones: Vec::new(),
                        include_missing_zone: false,
                        minimum_confidence: None,
                        confidence_bands: Vec::new(),
                        image: EventImageFilter::Any,
                        text: None,
                        stream_id: request.stream_id.clone(),
                        start_time_ms: start_ms,
                        end_time_ms: end_ms,
                        preview_before_ms,
                        preview_after_ms,
                        page_size,
                        page_token,
                        include_preview_keyframes: false,
                        workflow,
                    })
                    .map_err(|error| event_search_error("search event metadata", error))?
            } else {
                search
                    .search_text(EventTextSearchQuery {
                        query: query_text.to_owned(),
                        field,
                        source_id: request.source_id.clone(),
                        stream_id: request.stream_id.clone(),
                        start_time_ms: start_ms,
                        end_time_ms: end_ms,
                        preview_before_ms,
                        preview_after_ms,
                        page_size,
                        page_token,
                        workflow,
                    })
                    .map_err(|error| event_search_error("search event metadata", error))?
            }
        }
        Some(proto::query_events::Search::Semantic(semantic)) => search
            .search_semantic(EventSemanticSearchQuery {
                embedding: proto_event_embedding(semantic.embedding.as_ref())?,
                source_id: request.source_id.clone(),
                stream_id: request.stream_id.clone(),
                start_time_ms: start_ms,
                end_time_ms: end_ms,
                preview_before_ms,
                preview_after_ms,
                page_size,
                page_token,
                workflow,
            })
            .map_err(|error| event_search_error("search event embeddings", error))?,
        Some(proto::query_events::Search::Advanced(advanced)) => {
            include_preview_keyframes = advanced.include_preview_keyframes;
            execute_advanced_event_query(
                state,
                &search,
                access,
                request.source_id.as_deref(),
                &request.stream_id,
                advanced,
                AdvancedEventQueryScope {
                    start_ms,
                    end_ms,
                    preview_before_ms,
                    preview_after_ms,
                    page_size,
                    page_token,
                    workflow,
                    query_principal,
                    cancelled,
                },
            )?
        }
        None => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event search criterion is required",
            ));
        }
    };
    if include_preview_keyframes {
        remap_event_search_keyframes(state, catalog, &request.stream_id, &mut page.hits)?;
    }
    refresh_event_search_image_availability(state, &mut page.hits);
    let next_page_token = page
        .next_page_token
        .take()
        .map(|cursor| seal_event_page_token(state, cursor))
        .transpose()?;

    let group = format!("event-search-query:{}", request.query_id);
    let mut messages = page
        .hits
        .into_iter()
        .enumerate()
        .map(|(index, hit)| {
            event_search_message(
                DataChannelTarget::Reliable,
                &group,
                proto::event_search_message::Message::Result(proto::EventSearchResult {
                    query_id: request.query_id.clone(),
                    sequence: u64::try_from(index).unwrap_or(u64::MAX).saturating_add(1),
                    hit: Some(proto_event_search_hit(hit)),
                }),
            )
        })
        .collect::<Vec<_>>();
    let result_count = u64::try_from(messages.len()).unwrap_or(u64::MAX);
    messages.push(event_search_message(
        DataChannelTarget::Reliable,
        &group,
        proto::event_search_message::Message::QueryEnd(proto::EventSearchQueryEnd {
            query_id: request.query_id.clone(),
            result_count,
            next_offset: None,
            next_page_token: next_page_token.unwrap_or_default(),
            candidates_truncated: page.candidates_truncated,
            workflow_counts: page.workflow_counts.map(event_workflow::proto_counts),
            normalized_summary: page.normalized_summary.unwrap_or_default(),
            semantic: page
                .semantic_summary
                .map(event_search_proto::proto_semantic_summary),
            diagnostics: is_admin
                .then_some(page.diagnostics)
                .flatten()
                .map(event_search_proto::proto_diagnostics),
        }),
    ));
    Ok((
        proto::EventSearchDelivery {
            query_id: request.query_id,
            channel: channel as i32,
        },
        messages,
    ))
}

fn fetch_event_search_media(
    state: &ServerState,
    request: proto::FetchEventSearchMedia,
) -> Result<(proto::EventSearchMediaDelivery, Vec<OutboundDataMessage>), ControlCommandError> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut messages = Vec::new();
    let delivery = stream_event_search_media(state, &request, &cancelled, |message| {
        messages.push(message);
        Ok(())
    })?;
    Ok((delivery, messages))
}

struct ResolvedEventSearchMediaObject {
    _reader_lease: Option<crate::storage::catalog::readers::LeaseSet>,
    object_id: String,
    event_id: String,
    event_revision: u64,
    attachment_id: String,
    recording_id: String,
    fragment_sequence: u64,
    representation: proto::StoredMediaObjectRepresentation,
    content_type: String,
    path: PathBuf,
    open_file: Option<File>,
    archive: Option<crate::storage::catalog::archive_playback::ArchiveRead>,
    offset: u64,
    length: u64,
    codec: String,
    width: u32,
    height: u32,
    decoder_config: Vec<u8>,
    nal_length_size: u32,
}

trait MediaRead: Read + Seek {}
impl<T: Read + Seek> MediaRead for T {}

fn stream_event_search_media(
    state: &ServerState,
    request: &proto::FetchEventSearchMedia,
    cancelled: &AtomicBool,
    mut emit: impl FnMut(OutboundDataMessage) -> Result<(), ControlCommandError>,
) -> Result<proto::EventSearchMediaDelivery, ControlCommandError> {
    validate_client_id(&request.transfer_id, "event search transfer ID")?;
    if request.objects.is_empty() || request.objects.len() > MAX_EVENT_SEARCH_MEDIA_OBJECTS {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search media transfer requires 1 to 64 objects",
        ));
    }
    let (target, channel) = data_channel_target(request.channel)?;
    let catalog = event_search_catalog(state)?;
    let mut object_ids = HashSet::new();
    let mut total_bytes = 0u64;
    let group = format!("event-search-media:{}", request.transfer_id);
    let mut objects = Vec::with_capacity(request.objects.len());
    for object in &request.objects {
        validate_client_id(&object.object_id, "event search object ID")?;
        if !object_ids.insert(object.object_id.clone()) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event search object IDs must be unique within a transfer",
            ));
        }
        let representation = proto::StoredMediaObjectRepresentation::try_from(
            object.representation,
        )
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "stored media object representation is invalid",
            )
        })?;
        if representation == proto::StoredMediaObjectRepresentation::EventAttachment {
            let resolved = resolve_event_search_attachment(state, object)?;
            total_bytes = total_bytes.checked_add(resolved.length).ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    413,
                    "event search media transfer size overflowed",
                )
            })?;
            if total_bytes > MAX_EVENT_SEARCH_MEDIA_BYTES {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::Rejected,
                    413,
                    "event search media transfer exceeds 32 MiB",
                ));
            }
            objects.push(resolved);
            continue;
        }
        validate_client_id(&object.source_id, "event search media source ID")?;
        validate_client_id(&object.recording_id, "event search recording ID")?;
        if object.fragment_sequence == 0 {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event search fragment sequence must be positive",
            ));
        }
        validate_event_search_stream(&object.stream_id)?;
        let camera = state.camera(&object.source_id);
        let stored_stream_id = camera.as_ref().map_or(object.stream_id.as_str(), |camera| {
            recording_stream(camera, &object.stream_id)
        });
        let legacy_recording_stream_id = camera
            .as_ref()
            .map(|camera| format!("{}/{}", camera.recording_label, stored_stream_id));
        let (location, location_lease) = catalog
            .leased_resolve_media_object(
                &object.source_id,
                stored_stream_id,
                legacy_recording_stream_id.as_deref(),
                &object.recording_id,
                object.fragment_sequence,
            )
            .map_err(|error| stored_catalog_error("resolve event search media", error))?
            .ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::NotFound,
                    404,
                    "event search media object was not found",
                )
            })?;
        let initialization = read_stored_range(
            Path::new(&location.path),
            location.archive.as_ref(),
            location.initialization_offset,
            location.initialization_len,
        )?;
        let need_mp4_content_type =
            representation != proto::StoredMediaObjectRepresentation::EncodedKeyframe;
        let video_format =
            match indexed_video_format_from_init(&initialization, need_mp4_content_type)? {
                Some(format) => format,
                None => {
                    let fragment = read_stored_range(
                        Path::new(&location.path),
                        location.archive.as_ref(),
                        location.fragment_offset,
                        location.fragment_len,
                    )?;
                    indexed_video_format(&initialization, Some(&fragment))?
                }
            };
        let (offset, length, content_type) = match representation {
            proto::StoredMediaObjectRepresentation::EncodedKeyframe => (
                location.keyframe_offset,
                location.keyframe_len,
                video_format.keyframe_content_type.clone(),
            ),
            proto::StoredMediaObjectRepresentation::Fmp4Initialization => (
                location.initialization_offset,
                location.initialization_len,
                video_format.mp4_content_type.clone(),
            ),
            proto::StoredMediaObjectRepresentation::Fmp4Gop => (
                location.fragment_offset,
                location.fragment_len,
                video_format.mp4_content_type.clone(),
            ),
            proto::StoredMediaObjectRepresentation::Unspecified
            | proto::StoredMediaObjectRepresentation::EventAttachment => {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "stored media object representation is required",
                ));
            }
        };
        total_bytes = total_bytes.checked_add(length).ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                413,
                "event search media transfer size overflowed",
            )
        })?;
        if total_bytes > MAX_EVENT_SEARCH_MEDIA_BYTES {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Rejected,
                413,
                "event search media transfer exceeds 32 MiB",
            ));
        }
        objects.push(ResolvedEventSearchMediaObject {
            _reader_lease: Some(location_lease),
            object_id: object.object_id.clone(),
            event_id: String::new(),
            event_revision: 0,
            attachment_id: String::new(),
            recording_id: location.recording_id,
            fragment_sequence: location.fragment_sequence,
            representation,
            content_type,
            path: PathBuf::from(location.path),
            open_file: None,
            archive: location.archive,
            offset,
            length,
            codec: video_format.decoder.codec,
            width: u32::from(video_format.decoder.width),
            height: u32::from(video_format.decoder.height),
            decoder_config: video_format.decoder.description,
            nal_length_size: u32::from(video_format.decoder.nal_length_size),
        });
    }
    objects.sort_by_key(|object| match object.representation {
        proto::StoredMediaObjectRepresentation::Fmp4Initialization => 0,
        proto::StoredMediaObjectRepresentation::EventAttachment => 1,
        proto::StoredMediaObjectRepresentation::EncodedKeyframe => 2,
        proto::StoredMediaObjectRepresentation::Fmp4Gop => 3,
        proto::StoredMediaObjectRepresentation::Unspecified => 4,
    });
    for mut object in objects {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let object_target = if object.representation
            == proto::StoredMediaObjectRepresentation::Fmp4Initialization
        {
            DataChannelTarget::Reliable
        } else {
            target
        };
        stream_event_search_object(
            request,
            object_target,
            &group,
            &mut object,
            cancelled,
            &mut emit,
        )?;
    }
    if !cancelled.load(Ordering::Acquire) {
        emit(event_search_message(
            DataChannelTarget::Reliable,
            &group,
            proto::event_search_message::Message::MediaEnd(proto::EventSearchMediaEnd {
                transfer_id: request.transfer_id.clone(),
                object_count: u32::try_from(request.objects.len()).unwrap_or(u32::MAX),
            }),
        ))?;
    }
    Ok(proto::EventSearchMediaDelivery {
        transfer_id: request.transfer_id.clone(),
        channel: channel as i32,
        object_count: u32::try_from(request.objects.len()).unwrap_or(u32::MAX),
    })
}

fn resolve_event_search_attachment(
    state: &ServerState,
    object: &proto::EventSearchMediaObject,
) -> Result<ResolvedEventSearchMediaObject, ControlCommandError> {
    let store = state.events.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "event attachment storage is unavailable",
        )
    })?;
    let event = load_event_search_attachment(store, object)?;
    let descriptor = event_search_attachment_descriptor(&event, object)?;
    let (file, length, reader_lease) = store
        .open_leased_attachment(&event, &object.attachment_id)
        .map_err(|error| stored_catalog_error("resolve event attachment", error))?
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "canonical event attachment is unavailable",
            )
        })?;
    if descriptor
        .byte_len
        .is_some_and(|expected| expected != length)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "canonical event attachment length changed",
        ));
    }
    Ok(ResolvedEventSearchMediaObject {
        _reader_lease: reader_lease,
        object_id: object.object_id.clone(),
        event_id: event.id,
        event_revision: event.revision,
        attachment_id: descriptor.id,
        recording_id: String::new(),
        fragment_sequence: 0,
        representation: proto::StoredMediaObjectRepresentation::EventAttachment,
        content_type: descriptor.content_type,
        path: PathBuf::new(),
        open_file: Some(file),
        archive: None,
        offset: 0,
        length,
        codec: String::new(),
        width: 0,
        height: 0,
        decoder_config: Vec::new(),
        nal_length_size: 0,
    })
}

fn load_event_search_attachment(
    store: &crate::storage::events::EventStore,
    object: &proto::EventSearchMediaObject,
) -> Result<TimelineEvent, ControlCommandError> {
    validate_client_id(&object.source_id, "event attachment source ID")?;
    validate_client_id(&object.event_id, "event attachment event ID")?;
    validate_client_id(&object.attachment_id, "event attachment ID")?;
    if object.event_revision == 0 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event attachment revision must be positive",
        ));
    }
    let event = store
        .event_by_id(&object.event_id)
        .map_err(|error| stored_catalog_error("load event attachment metadata", error))?
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::NotFound,
                404,
                "event attachment was not found",
            )
        })?;
    if event.camera_id != object.source_id {
        return Err(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "event attachment was not found",
        ));
    }
    if event.revision != object.event_revision {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "event attachment revision is stale",
        ));
    }
    Ok(event)
}

fn event_search_attachment_descriptor(
    event: &TimelineEvent,
    object: &proto::EventSearchMediaObject,
) -> Result<crate::storage::metadata::EventAttachment, ControlCommandError> {
    let native_image =
        event.source == EventSource::Camera && object.attachment_id.starts_with("isapi-");
    if !native_image
        && event.canonical_attachment_id.as_deref() != Some(object.attachment_id.as_str())
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "requested attachment is not canonical for this event revision",
        ));
    }
    let descriptor = event
        .attachments
        .iter()
        .find(|descriptor| descriptor.id == object.attachment_id)
        .cloned()
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                "stored event has no canonical attachment descriptor",
            )
        })?;
    if !crate::storage::metadata::is_supported_event_image(&descriptor) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "canonical event attachment is unavailable",
        ));
    }
    Ok(descriptor)
}

fn stream_event_search_object(
    request: &proto::FetchEventSearchMedia,
    target: DataChannelTarget,
    group: &str,
    object: &mut ResolvedEventSearchMediaObject,
    cancelled: &AtomicBool,
    emit: &mut impl FnMut(OutboundDataMessage) -> Result<(), ControlCommandError>,
) -> Result<(), ControlCommandError> {
    let chunk_count = protobuf_chunk_count(usize::try_from(object.length).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "event search media length does not fit this platform",
        )
    })?)?;
    let cancelled_read = || cancelled.load(Ordering::Acquire);
    let mut file = open_event_search_object_reader(object, &cancelled_read)?;
    let mut remaining = object.length;
    let mut chunk_index = 0u32;
    let mut buffer = vec![0; DATA_MESSAGE_CHUNK_BYTES];
    while remaining > 0 && !cancelled.load(Ordering::Acquire) {
        let length = usize::try_from(remaining.min(DATA_MESSAGE_CHUNK_BYTES as u64)).unwrap();
        file.read_exact(&mut buffer[..length]).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                format!("event search media range was truncated: {error}"),
            )
        })?;
        emit(event_search_message(
            target,
            group,
            proto::event_search_message::Message::MediaChunk(proto::EventSearchMediaChunk {
                transfer_id: request.transfer_id.clone(),
                object_id: object.object_id.clone(),
                representation: object.representation as i32,
                content_type: object.content_type.clone(),
                byte_len: object.length,
                chunk_index,
                chunk_count,
                payload: buffer[..length].to_vec(),
                recording_id: object.recording_id.clone(),
                fragment_sequence: object.fragment_sequence,
                codec: object.codec.clone(),
                width: object.width,
                height: object.height,
                decoder_config: object.decoder_config.clone(),
                nal_length_size: object.nal_length_size,
                event_id: object.event_id.clone(),
                event_revision: object.event_revision,
                attachment_id: object.attachment_id.clone(),
            }),
        ))?;
        remaining -= length as u64;
        chunk_index = chunk_index.saturating_add(1);
    }
    Ok(())
}

fn open_event_search_object_reader<'a>(
    object: &mut ResolvedEventSearchMediaObject,
    cancelled: &'a dyn Fn() -> bool,
) -> Result<Box<dyn MediaRead + 'a>, ControlCommandError> {
    let mut file: Box<dyn MediaRead + 'a> = if let Some(archive) = &object.archive {
        Box::new(
            crate::storage::archive::VerifiedReader::new(
                archive.clone(),
                crate::storage::archive::target::Work {
                    deadline: Instant::now() + Duration::from_secs(30),
                    cancelled,
                },
            )
            .map_err(|error| stored_catalog_error("open archive event media", error))?,
        )
    } else if let Some(open_file) = object.open_file.take() {
        Box::new(open_file)
    } else {
        Box::new(File::open(&object.path).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                format!("event search media file is unavailable: {error}"),
            )
        })?)
    };
    let file_len = file.seek(SeekFrom::End(0)).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            format!("event search media file cannot be inspected: {error}"),
        )
    })?;
    if object
        .offset
        .checked_add(object.length)
        .is_none_or(|end| end > file_len)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "event search media range is no longer available",
        ));
    }
    file.seek(SeekFrom::Start(object.offset)).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            format!("event search media range cannot be opened: {error}"),
        )
    })?;
    Ok(file)
}

fn event_search_catalog(
    state: &ServerState,
) -> Result<&RecordingCatalogHandle, ControlCommandError> {
    state.catalog.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "recording catalog is unavailable",
        )
    })
}

fn event_search_error(context: &str, error: anyhow::Error) -> ControlCommandError {
    let text = error.to_string();
    if text.contains("event search page token") || text.contains("advanced search page token") {
        return ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, text);
    }
    if text.contains("event search snapshot changed")
        || text.contains("advanced search snapshot changed")
        || text.contains("event revision changed")
    {
        return ControlCommandError::new(proto::ErrorCode::Rejected, 409, text);
    }
    if text.contains("candidate budget exceeded") || text.contains("camera limit exceeded") {
        return ControlCommandError::new(proto::ErrorCode::Rejected, 429, text);
    }
    if text.contains("deadline exceeded") {
        return ControlCommandError::new(proto::ErrorCode::Timeout, 504, text);
    }
    if text.contains("semantic event search is currently unavailable") {
        return ControlCommandError::new(proto::ErrorCode::Unavailable, 503, text);
    }
    if text.contains("must contain")
        || text.contains("must be")
        || text.contains("must not")
        || text.contains("workflow predicates require")
    {
        return ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, text);
    }
    stored_catalog_error(context, error)
}

fn seal_event_page_token(
    state: &ServerState,
    cursor: String,
) -> Result<String, ControlCommandError> {
    let ttl_ms = EVENT_PAGE_TOKEN_TTL
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX);
    seal_event_page_token_until(state, cursor, unix_time_ms().saturating_add(ttl_ms))
}

fn seal_event_page_token_until(
    state: &ServerState,
    cursor: String,
    expires_at_ms: u64,
) -> Result<String, ControlCommandError> {
    let payload = serde_json::to_vec(&EventPageToken {
        cursor,
        expires_at_ms,
    })
    .map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "event search page token could not be encoded",
        )
    })?;
    let signature = hmac_sha256(&state.event_page_token_key, &payload);
    Ok(format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(payload),
        URL_SAFE_NO_PAD.encode(signature)
    ))
}

fn open_event_page_token(state: &ServerState, token: &str) -> Result<String, ControlCommandError> {
    let invalid = || {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search page token is invalid",
        )
    };
    let (payload, signature) = token.split_once('.').ok_or_else(invalid)?;
    let payload = URL_SAFE_NO_PAD.decode(payload).map_err(|_| invalid())?;
    let signature = URL_SAFE_NO_PAD.decode(signature).map_err(|_| invalid())?;
    let mut verifier = Hmac::<Sha256>::new_from_slice(state.event_page_token_key.as_ref())
        .expect("HMAC-SHA256 accepts 32-byte keys");
    verifier.update(&payload);
    if verifier.verify_slice(&signature).is_err() {
        return Err(invalid());
    }
    let token: EventPageToken = serde_json::from_slice(&payload).map_err(|_| invalid())?;
    if token.cursor.is_empty() || token.cursor.len() > 4_096 {
        return Err(invalid());
    }
    if token.expires_at_ms <= unix_time_ms() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "event search page token expired; restart the query",
        ));
    }
    Ok(token.cursor)
}

fn hmac_sha256(key: &[u8; 32], message: &[u8]) -> [u8; 32] {
    let mut signer = Hmac::<Sha256>::new_from_slice(key).expect("HMAC-SHA256 accepts 32-byte keys");
    signer.update(message);
    signer.finalize().into_bytes().into()
}

fn require_stored_event(
    catalog: &RecordingCatalogHandle,
    event_id: &str,
    source_id: &str,
) -> Result<(), ControlCommandError> {
    let event = catalog
        .event_by_id(event_id)
        .map_err(|error| stored_catalog_error("locate stored event", error))?;
    if event
        .as_ref()
        .is_none_or(|event| event.camera_id != source_id)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "stored event was not found for the requested source",
        ));
    }
    Ok(())
}

fn storage_event_search_field(value: i32) -> Result<EventSearchField, ControlCommandError> {
    match proto::EventSearchField::try_from(value) {
        Ok(proto::EventSearchField::EventType) => Ok(EventSearchField::EventType),
        Ok(proto::EventSearchField::FaceName) => Ok(EventSearchField::FaceName),
        Ok(proto::EventSearchField::ObjectClass) => Ok(EventSearchField::ObjectClass),
        Ok(proto::EventSearchField::Text) => Ok(EventSearchField::Text),
        _ => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search field is invalid",
        )),
    }
}

fn storage_event_source(value: i32) -> Result<EventSource, ControlCommandError> {
    match proto::EventOrigin::try_from(value) {
        Ok(proto::EventOrigin::Camera) => Ok(EventSource::Camera),
        Ok(proto::EventOrigin::Keeppeek) => Ok(EventSource::KeepPeek),
        _ => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event origin filter is invalid",
        )),
    }
}

fn validate_event_metadata_search(
    search: &proto::EventMetadataSearch,
) -> Result<(), ControlCommandError> {
    const MAX_FILTER_VALUES: usize = 64;
    if search.event_ids.len() > MAX_FILTER_VALUES
        || search.source_ids.len() > crate::storage::analytics::MAX_CAMERAS
        || search.event_types.len() > MAX_FILTER_VALUES
        || search.origins.len() > MAX_FILTER_VALUES
        || search.zones.len() > MAX_FILTER_VALUES
        || search.confidence_bands.len() > 4
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event metadata filter count exceeds limit",
        ));
    }
    for event_id in &search.event_ids {
        validate_client_id(event_id, "event metadata event ID")?;
    }
    for value in search.event_types.iter().chain(&search.zones) {
        let value = value.trim();
        if value.is_empty() || value.len() > 256 {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event metadata filter values must contain 1 to 256 UTF-8 bytes",
            ));
        }
    }
    if search
        .minimum_confidence
        .is_some_and(|value| !value.is_finite() || !(0.0..=1.0).contains(&value))
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event minimum confidence must be between zero and one",
        ));
    }
    if let Some(text) = search.text.as_deref() {
        let text = text.trim();
        if text.is_empty() || text.len() > 256 {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event metadata text must contain 1 to 256 UTF-8 bytes",
            ));
        }
    }
    Ok(())
}

fn proto_event_embedding(
    embedding: Option<&proto::EventSearchEmbedding>,
) -> Result<EventEmbedding, ControlCommandError> {
    let embedding = embedding.ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search embedding is required",
        )
    })?;
    let model_id = embedding.model_id.trim();
    if model_id.is_empty() || model_id.len() > 128 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "embedding model ID must contain 1 to 128 UTF-8 bytes",
        ));
    }
    if embedding.values.is_empty()
        || embedding.values.len() > 4_096
        || embedding.values.iter().any(|value| !value.is_finite())
        || embedding
            .values
            .iter()
            .map(|value| f64::from(*value) * f64::from(*value))
            .sum::<f64>()
            <= f64::EPSILON
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "embedding must contain 1 to 4096 finite, non-zero dimensions",
        ));
    }
    Ok(EventEmbedding {
        model_id: model_id.to_owned(),
        values: embedding.values.clone(),
    })
}

fn event_search_preview_ms(
    duration: Option<&prost_types::Duration>,
    default_ms: u64,
) -> Result<u64, ControlCommandError> {
    duration.map_or(Ok(default_ms), |duration| {
        optional_duration_ms(Some(duration))
    })
}

fn validate_event_search_stream(stream_id: &str) -> Result<(), ControlCommandError> {
    if !matches!(stream_id, "main" | "sub") {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event search stream must be main or sub",
        ));
    }
    Ok(())
}

fn validate_event_search_source(
    state: &ServerState,
    source_id: &str,
    stream_id: &str,
) -> Result<(), ControlCommandError> {
    validate_client_id(source_id, "event search source ID")?;
    let camera = state.camera(source_id).ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "event search source was not found",
        )
    })?;
    if !camera
        .info
        .profiles
        .iter()
        .any(|profile| profile.stream == stream_id)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "event search stream was not found",
        ));
    }
    Ok(())
}

fn remap_event_search_keyframes(
    state: &ServerState,
    catalog: &RecordingCatalogHandle,
    stream_id: &str,
    hits: &mut [crate::storage::EventSearchHit],
) -> Result<(), ControlCommandError> {
    for hit in hits {
        if !hit.keyframes.is_empty() {
            continue;
        }
        let Some(camera) = state.camera(&hit.source_id) else {
            continue;
        };
        let stored_stream_id = recording_stream(&camera, stream_id);
        if let Some(mut keyframe) = catalog
            .resolve_event_keyframe(&hit.event_id, stored_stream_id)
            .map_err(|error| stored_catalog_error("resolve event keyframe", error))?
        {
            keyframe.stream_id = stream_id.to_owned();
            hit.keyframes = vec![keyframe];
        }
    }
    Ok(())
}

fn refresh_event_search_image_availability(
    state: &ServerState,
    hits: &mut [crate::storage::EventSearchHit],
) {
    let Some(store) = state.events.as_ref() else {
        for hit in hits {
            hit.image_available = false;
        }
        return;
    };
    let mut candidate_indices = Vec::new();
    let mut requests = Vec::new();
    for (index, hit) in hits.iter_mut().enumerate() {
        let supported = hit
            .canonical_attachment
            .as_ref()
            .is_some_and(crate::storage::metadata::is_supported_event_image);
        if !supported {
            hit.image_available = false;
            continue;
        }
        candidate_indices.push(index);
        requests.push((
            hit.event_id.as_str(),
            hit.canonical_attachment
                .as_ref()
                .map(|attachment| attachment.id.as_str()),
            hit.thumbnail_filename.as_deref(),
        ));
    }
    if requests.is_empty() {
        return;
    }
    let available = store.batch_thumbnail_availability(&requests);
    for (hit_index, is_available) in candidate_indices.into_iter().zip(available) {
        hits[hit_index].image_available = is_available;
    }
}

fn proto_event_search_hit(hit: crate::storage::EventSearchHit) -> proto::EventSearchHit {
    let source_id = hit.source_id.clone();
    let image_availability =
        proto_event_image_availability(hit.has_image_attachment, hit.image_available);
    proto::EventSearchHit {
        workflow: hit
            .workflow
            .map(|workflow| event_workflow::proto_state(workflow, false)),
        event_id: hit.event_id,
        revision: hit.revision,
        source_id: source_id.clone(),
        event_type: hit.event_type,
        origin: match hit.origin {
            EventSource::Camera => proto::EventOrigin::Camera as i32,
            EventSource::KeepPeek => proto::EventOrigin::Keeppeek as i32,
        },
        start_time: Some(millis_timestamp(hit.start_time_ms)),
        end_time: hit.end_time_ms.map(millis_timestamp),
        confidence: hit.confidence,
        bounding_box: hit
            .bbox
            .map(|[x, y, width, height]| proto::EventBoundingBox {
                x,
                y,
                width,
                height,
            }),
        zone: hit.zone,
        text: hit.text,
        has_image_attachment: hit.has_image_attachment,
        canonical_attachment: hit
            .canonical_attachment
            .map(proto_event_attachment_descriptor),
        attachments: hit
            .attachments
            .into_iter()
            .map(proto_event_attachment_descriptor)
            .collect(),
        icon_key: Some(hit.icon_key),
        rejected_icon_key: hit.rejected_icon_key,
        bounding_box_attachment_id: hit.bbox_attachment_id,
        image_availability,
        score: hit.score,
        preview_start_time: Some(millis_timestamp(hit.preview_start_ms)),
        preview_end_time: Some(millis_timestamp(hit.preview_end_ms)),
        keyframes: hit
            .keyframes
            .into_iter()
            .map(|keyframe| proto::EventSearchKeyframe {
                source_id: source_id.clone(),
                stream_id: keyframe.stream_id,
                recording_id: keyframe.recording_id,
                fragment_sequence: keyframe.fragment_sequence,
                event_time: Some(millis_timestamp(keyframe.event_time_ms)),
                fragment_start_time: Some(millis_timestamp(keyframe.fragment_start_ms)),
                byte_len: keyframe.byte_len,
            })
            .collect(),
        keyframes_truncated: hit.keyframes_truncated,
    }
}

fn proto_event_attachment_descriptor(
    attachment: EventAttachment,
) -> proto::EventAttachmentDescriptor {
    proto::EventAttachmentDescriptor {
        attachment_id: attachment.id,
        attachment_type: attachment.attachment_type,
        content_type: attachment.content_type,
        byte_len: attachment.byte_len,
        ordinal: attachment.ordinal,
        timestamp: attachment.timestamp_ms.map(millis_timestamp),
        text: attachment.text,
    }
}

fn proto_event_payload(payload: serde_json::Map<String, serde_json::Value>) -> prost_types::Struct {
    prost_types::Struct {
        fields: payload
            .into_iter()
            .map(|(key, value)| (key, proto_event_payload_value(value)))
            .collect(),
    }
}

fn proto_event_payload_value(value: serde_json::Value) -> prost_types::Value {
    let kind = match value {
        serde_json::Value::Null => prost_types::value::Kind::NullValue(0),
        serde_json::Value::Bool(value) => prost_types::value::Kind::BoolValue(value),
        serde_json::Value::Number(value) => {
            prost_types::value::Kind::NumberValue(value.as_f64().unwrap_or_default())
        }
        serde_json::Value::String(value) => prost_types::value::Kind::StringValue(value),
        serde_json::Value::Array(values) => {
            prost_types::value::Kind::ListValue(prost_types::ListValue {
                values: values.into_iter().map(proto_event_payload_value).collect(),
            })
        }
        serde_json::Value::Object(value) => {
            prost_types::value::Kind::StructValue(proto_event_payload(value))
        }
    };
    prost_types::Value { kind: Some(kind) }
}

const fn proto_event_image_availability(has_image: bool, available: bool) -> i32 {
    if !has_image {
        proto::EventImageAvailability::None as i32
    } else if available {
        proto::EventImageAvailability::Available as i32
    } else {
        proto::EventImageAvailability::Unavailable as i32
    }
}

fn event_search_message(
    target: DataChannelTarget,
    group: &str,
    message: proto::event_search_message::Message,
) -> OutboundDataMessage {
    OutboundDataMessage {
        permit: None,
        target,
        group: group.to_owned(),
        message: proto::Message {
            message: Some(proto::message::Message::EventSearch(
                proto::EventSearchMessage {
                    message: Some(message),
                },
            )),
        },
    }
}

#[derive(Clone)]
struct IndexedVideoFormat {
    mp4_content_type: String,
    keyframe_content_type: String,
    decoder: mp4::Mp4VideoDecoderConfig,
}

#[derive(Default)]
struct StoredKeyframeFormatCache {
    entries: HashMap<(String, u64, u64), IndexedVideoFormat>,
    order: std::collections::VecDeque<(String, u64, u64)>,
}

impl StoredKeyframeFormatCache {
    const MAX_ENTRIES: usize = 256;

    fn get(&self, key: &(String, u64, u64)) -> Option<IndexedVideoFormat> {
        self.entries.get(key).cloned()
    }

    fn insert(&mut self, key: (String, u64, u64), value: IndexedVideoFormat) {
        if let Some(existing) = self.entries.get_mut(&key) {
            *existing = value;
            return;
        }
        // ponytail: Bounded FIFO cache for immutable finalized recording headers.
        while self.entries.len() >= Self::MAX_ENTRIES {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.entries.remove(&oldest);
        }
        self.order.push_back(key.clone());
        self.entries.insert(key, value);
    }
}

fn indexed_video_format_from_init(
    initialization: &[u8],
    include_mp4_content_type: bool,
) -> Result<Option<IndexedVideoFormat>, ControlCommandError> {
    let reader = mp4::Mp4Reader::read_header(
        Cursor::new(initialization),
        initialization.len().try_into().unwrap_or(u64::MAX),
    )
    .map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to parse indexed MP4 initialization: {error}"),
        )
    })?;
    for track in reader.tracks().values() {
        if track.track_type().ok() != Some(mp4::TrackType::Video) {
            continue;
        }
        if track.sample_description_count() > 1 {
            return Ok(None);
        }
        let decoder = track
            .video_decoder_config_for_description(1)
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Internal,
                    500,
                    format!("unable to read indexed video decoder configuration: {error}"),
                )
            })?;
        if let Some(mut decoder) = decoder {
            let (coded_width, coded_height) = indexed_video_coded_dimensions(track, 1)?;
            decoder.width = coded_width;
            decoder.height = coded_height;
            let keyframe_content_type = if decoder.codec.starts_with("avc1") {
                "video/h264; format=avcc"
            } else {
                "video/h265; format=hvcc"
            };
            let mp4_content_type = if include_mp4_content_type {
                fragmented_mp4_content_type(initialization)?
            } else {
                String::new()
            };
            return Ok(Some(IndexedVideoFormat {
                mp4_content_type,
                keyframe_content_type: keyframe_content_type.to_owned(),
                decoder,
            }));
        }
    }
    Err(ControlCommandError::new(
        proto::ErrorCode::Internal,
        500,
        "indexed MP4 initialization has no supported video track",
    ))
}

fn indexed_video_format(
    initialization: &[u8],
    fragment: Option<&[u8]>,
) -> Result<IndexedVideoFormat, ControlCommandError> {
    let mut media = Vec::with_capacity(initialization.len() + fragment.map_or(0, <[u8]>::len));
    media.extend_from_slice(initialization);
    if let Some(fragment) = fragment {
        media.extend_from_slice(fragment);
    }
    let reader = mp4::Mp4Reader::read_header(
        Cursor::new(media.as_slice()),
        media.len().try_into().unwrap_or(u64::MAX),
    )
    .map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to parse indexed MP4 initialization: {error}"),
        )
    })?;
    for track in reader.tracks().values() {
        if track.track_type().ok() != Some(mp4::TrackType::Video) {
            continue;
        }
        let description_index = if track.sample_count() > 0 {
            track.sample_description_index(1).map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Internal,
                    500,
                    format!("unable to resolve indexed video sample description: {error}"),
                )
            })?
        } else {
            1
        };
        let decoder = track
            .video_decoder_config_for_description(description_index)
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Internal,
                    500,
                    format!("unable to read indexed video decoder configuration: {error}"),
                )
            })?;
        if let Some(mut decoder) = decoder {
            let (coded_width, coded_height) =
                indexed_video_coded_dimensions(track, description_index)?;
            decoder.width = coded_width;
            decoder.height = coded_height;
            let keyframe_content_type = if decoder.codec.starts_with("avc1") {
                "video/h264; format=avcc"
            } else {
                "video/h265; format=hvcc"
            };
            return Ok(IndexedVideoFormat {
                mp4_content_type: fragmented_mp4_content_type(initialization)?,
                keyframe_content_type: keyframe_content_type.to_owned(),
                decoder,
            });
        }
    }
    Err(ControlCommandError::new(
        proto::ErrorCode::Internal,
        500,
        "indexed MP4 initialization has no supported video track",
    ))
}

fn indexed_video_coded_dimensions(
    track: &mp4::Mp4Track,
    description_index: u32,
) -> Result<(u16, u16), ControlCommandError> {
    let dimensions = match track
        .media_config_for_description(description_index)
        .map_err(indexed_video_config_error)?
    {
        mp4::MediaConfig::AvcConfig(config) => {
            let parameters = retina::codec::h264::parameters_from_sps_and_pps(
                &config.seq_param_set,
                &config.pic_param_set,
                retina::codec::h26x::Framing::FourByteLength,
            )
            .map_err(indexed_video_config_error)?;
            parameters.coded_pixel_dimensions()
        }
        mp4::MediaConfig::HevcConfig(config) => {
            let parameters = retina::codec::h265::parameters_from_vps_sps_pps(
                &config.vps,
                &config.sps,
                &config.pps,
                retina::codec::h26x::Framing::FourByteLength,
            )
            .map_err(indexed_video_config_error)?;
            parameters.coded_pixel_dimensions()
        }
        _ => return Err(indexed_video_config_error("unsupported video codec")),
    };
    Ok((
        u16::try_from(dimensions.0)
            .map_err(|_| indexed_video_config_error("coded video width exceeds u16"))?,
        u16::try_from(dimensions.1)
            .map_err(|_| indexed_video_config_error("coded video height exceeds u16"))?,
    ))
}

fn indexed_video_config_error(error: impl std::fmt::Display) -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Internal,
        500,
        format!("indexed video decoder configuration is invalid: {error}"),
    )
}

fn query_stored_media_timeline(
    state: &ServerState,
    query: proto::QueryStoredMediaTimeline,
    access: &crate::access::CameraAccess,
) -> Result<(proto::StoredMediaQueryDelivery, Vec<OutboundDataMessage>), ControlCommandError> {
    validate_client_id(&query.query_id, "stored media query ID")?;
    if !query.payload_types.is_empty() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "stored timed-data payload queries are unavailable",
        ));
    }
    let start_ms = required_timestamp_ms(query.start_time.as_ref(), "query start time")?;
    let end_ms = required_timestamp_ms(query.end_time.as_ref(), "query end time")?;
    if start_ms >= end_ms {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "stored media query start must precede its end",
        ));
    }
    let bucket_ms = optional_duration_ms(query.availability_bucket.as_ref())?;
    let (target, channel) = data_channel_target(query.channel)?;
    let Some(catalog) = &state.catalog else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "recording catalog is unavailable",
        ));
    };

    let mut cameras = camera_access::query_cameras(state, access, &query.source_ids)?;
    if !query.source_ids.is_empty() {
        let requested = query.source_ids.into_iter().collect::<HashSet<_>>();
        if requested.len() > cameras.len()
            || requested
                .iter()
                .any(|source_id| !cameras.iter().any(|camera| camera.info.id == *source_id))
        {
            return Err(ControlCommandError::new(
                proto::ErrorCode::NotFound,
                404,
                "stored media source was not found",
            ));
        }
        cameras.retain(|camera| requested.contains(&camera.info.id));
    }

    let mut ranges = Vec::new();
    if !query.omit_availability {
        for camera in &cameras {
            let mut physical_ranges = HashMap::<String, Vec<(i64, i64)>>::new();
            let mut streams = camera
                .info
                .profiles
                .iter()
                .map(|profile| profile.stream.as_str())
                .filter(|stream| matches!(*stream, "main" | "sub"))
                .collect::<Vec<_>>();
            streams.sort_unstable();
            streams.dedup();
            for stream in streams {
                let stream_id = recording_stream_id(camera, stream);
                let physical = if let Some(ranges) = physical_ranges.get(&stream_id) {
                    ranges.clone()
                } else {
                    let queried = if bucket_ms > 0 {
                        catalog
                            .bucketed_timeline_ranges_in_range(
                                &stream_id, start_ms, end_ms, bucket_ms,
                            )
                            .map_err(|error| {
                                ControlCommandError::new(
                                    proto::ErrorCode::Internal,
                                    500,
                                    format!("unable to query recording availability: {error}"),
                                )
                            })?
                    } else {
                        catalog
                            .timeline_ranges_in_range(&stream_id, start_ms, end_ms)
                            .map_err(|error| {
                                ControlCommandError::new(
                                    proto::ErrorCode::Internal,
                                    500,
                                    format!("unable to query recording availability: {error}"),
                                )
                            })?
                    };
                    physical_ranges.insert(stream_id, queried.clone());
                    queried
                };
                ranges.extend(physical.into_iter().map(|(range_start, range_end)| {
                    StoredTimelineRange {
                        source_id: camera.info.id.clone(),
                        stream_id: stream.to_owned(),
                        start_ms: range_start,
                        end_ms: range_end,
                    }
                }));
            }
        }
    }
    ranges.sort_unstable_by(|left, right| {
        (&left.source_id, &left.stream_id, left.start_ms).cmp(&(
            &right.source_id,
            &right.stream_id,
            right.start_ms,
        ))
    });
    let ranges = coalesce_timeline_ranges(ranges);

    let mut events = if let Some(selection) = query.events {
        query_stored_events(state, &cameras, start_ms, end_ms, selection)?
    } else {
        Vec::new()
    };
    events.sort_unstable_by(|left, right| {
        let left_time = left
            .event
            .start_time
            .as_ref()
            .and_then(timestamp_ms)
            .unwrap_or(i64::MIN);
        let right_time = right
            .event
            .start_time
            .as_ref()
            .and_then(timestamp_ms)
            .unwrap_or(i64::MIN);
        (left_time, &left.event.event_id).cmp(&(right_time, &right.event.event_id))
    });

    let mut data_messages = Vec::new();
    let mut range_offset = 0;
    let mut event_offset = 0;
    let mut page_count = 0u64;
    while range_offset < ranges.len() || event_offset < events.len() {
        let range_count = (ranges.len() - range_offset).min(STORED_QUERY_PAGE_ITEMS);
        let remaining = STORED_QUERY_PAGE_ITEMS - range_count;
        let event_count = (events.len() - event_offset).min(remaining);
        let availability = ranges[range_offset..range_offset + range_count]
            .iter()
            .map(|range| proto::StoredMediaRange {
                source_id: range.source_id.clone(),
                stream_id: range.stream_id.clone(),
                start_time: Some(millis_timestamp(range.start_ms)),
                end_time: Some(millis_timestamp(range.end_ms)),
            })
            .collect();
        let page_events = events[event_offset..event_offset + event_count]
            .iter()
            .map(|event| event.event.clone())
            .collect();
        page_count = page_count.saturating_add(1);
        data_messages.push(stored_query_message(
            target,
            proto::stored_media_query_message::Message::Page(proto::StoredMediaQueryPage {
                query_id: query.query_id.clone(),
                sequence: page_count,
                availability,
                data: Vec::new(),
                events: page_events,
            }),
        ));
        range_offset += range_count;
        event_offset += event_count;
    }

    let mut attachment_count = 0u64;
    for event in &events {
        let Some(attachment) = &event.attachment else {
            continue;
        };
        let Ok(payload) = std::fs::read(&attachment.path) else {
            continue;
        };
        if attachment
            .descriptor
            .byte_len
            .is_some_and(|byte_len| byte_len != payload.len() as u64)
        {
            continue;
        }
        attachment_count = attachment_count.saturating_add(1);
        let chunk_count = payload.len().div_ceil(DATA_MESSAGE_CHUNK_BYTES).max(1);
        let chunk_count = u32::try_from(chunk_count).map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                "stored event attachment requires too many chunks",
            )
        })?;
        for (chunk_index, chunk) in payload.chunks(DATA_MESSAGE_CHUNK_BYTES).enumerate() {
            data_messages.push(OutboundDataMessage {
                permit: None,
                target,
                group: format!("query:{}", query.query_id),
                message: proto::Message {
                    message: Some(proto::message::Message::Event(proto::EventMessage {
                        message: Some(proto::event_message::Message::Attachment(
                            proto::EventAttachmentChunk {
                                context: Some(proto::event_attachment_chunk::Context::QueryId(
                                    query.query_id.clone(),
                                )),
                                event_id: attachment.event_id.clone(),
                                revision: attachment.revision,
                                attachment_id: attachment.descriptor.id.clone(),
                                attachment_type: attachment.descriptor.attachment_type.clone(),
                                content_type: attachment.descriptor.content_type.clone(),
                                ordinal: attachment.descriptor.ordinal,
                                timestamp: attachment.descriptor.timestamp_ms.map(millis_timestamp),
                                sequence: attachment_count,
                                chunk_index: u32::try_from(chunk_index).unwrap_or(u32::MAX),
                                chunk_count,
                                payload: chunk.to_vec(),
                            },
                        )),
                    })),
                },
            });
        }
    }
    data_messages.push(stored_query_message(
        target,
        proto::stored_media_query_message::Message::End(proto::StoredMediaQueryEnd {
            query_id: query.query_id.clone(),
            page_count,
            attachment_count,
        }),
    ));

    Ok((
        proto::StoredMediaQueryDelivery {
            query_id: query.query_id,
            channel: channel as i32,
        },
        data_messages,
    ))
}

fn query_stored_events(
    state: &ServerState,
    cameras: &[CameraEntry],
    start_ms: i64,
    end_ms: i64,
    selection: proto::StoredMediaEventQuery,
) -> Result<Vec<StoredTimelineEvent>, ControlCommandError> {
    let Some(store) = &state.events else {
        return Ok(Vec::new());
    };
    let event_types = selection.event_types.into_iter().collect::<HashSet<_>>();
    let mut results = Vec::new();
    for camera in cameras {
        let events = store
            .events_in_range(&camera.info.id, start_ms, end_ms)
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Internal,
                    500,
                    format!("unable to query stored events: {error}"),
                )
            })?;
        let filtered_events: Vec<_> = events
            .into_iter()
            .filter(|event| event_types.is_empty() || event_types.contains(&event.kind))
            .collect();
        let mut candidate_indices = Vec::new();
        let mut requests = Vec::new();
        for (index, event) in filtered_events.iter().enumerate() {
            if event
                .canonical_attachment()
                .is_some_and(crate::storage::metadata::is_supported_event_image)
            {
                candidate_indices.push(index);
                requests.push((
                    event.id.as_str(),
                    event.canonical_attachment_id.as_deref(),
                    event.thumbnail_filename.as_deref(),
                ));
            }
        }
        let mut availability_flags = vec![false; filtered_events.len()];
        let mut resolved_paths: Vec<Option<PathBuf>> = vec![None; filtered_events.len()];
        if !requests.is_empty() {
            if selection.include_attachments {
                let paths = store.batch_thumbnail_paths(&requests);
                for (event_index, path) in candidate_indices.into_iter().zip(paths) {
                    resolved_paths[event_index] = path;
                }
            } else {
                let available = store.batch_thumbnail_availability(&requests);
                for (event_index, is_available) in candidate_indices.into_iter().zip(available) {
                    availability_flags[event_index] = is_available;
                }
            }
        }
        for (index, event) in filtered_events.into_iter().enumerate() {
            let canonical_descriptor = event.canonical_attachment().cloned();
            let attachment = if selection.include_attachments {
                resolved_paths[index].take().and_then(|path| {
                    let byte_len = path.metadata().ok()?.len();
                    Some((path, byte_len))
                })
            } else {
                None
            };
            let image_available = if selection.include_attachments {
                attachment.is_some()
            } else {
                availability_flags[index]
            };
            let descriptors = event
                .attachments
                .clone()
                .into_iter()
                .map(proto_event_attachment_descriptor)
                .collect();
            let stored_attachment = if selection.include_attachments {
                attachment.and_then(|(path, byte_len)| {
                    let descriptor = canonical_descriptor.clone()?;
                    (descriptor
                        .byte_len
                        .is_none_or(|expected| expected == byte_len))
                    .then_some(StoredTimelineAttachment {
                        event_id: event.id.clone(),
                        revision: event.revision,
                        descriptor,
                        path,
                    })
                })
            } else {
                None
            };
            let image_availability = proto_event_image_availability(
                event.canonical_attachment_id.is_some(),
                image_available,
            );
            results.push(StoredTimelineEvent {
                event: proto::Event {
                    event_id: event.id,
                    revision: event.revision,
                    source_id: event.camera_id,
                    media_kind: event
                        .stream
                        .as_ref()
                        .map(|_| proto::MediaKind::Video as i32),
                    origin: match event.source {
                        crate::storage::metadata::EventSource::Camera => {
                            proto::EventOrigin::Camera as i32
                        }
                        crate::storage::metadata::EventSource::KeepPeek => {
                            proto::EventOrigin::Keeppeek as i32
                        }
                    },
                    event_type: event.kind,
                    start_time: Some(millis_timestamp(event.start_time_ms)),
                    end_time: event.end_time_ms.map(millis_timestamp),
                    confidence: event.confidence,
                    bounding_box: event
                        .bbox
                        .map(|[x, y, width, height]| proto::EventBoundingBox {
                            x,
                            y,
                            width,
                            height,
                        }),
                    zone: event.zone,
                    text: event.text,
                    payload: event.payload.map(proto_event_payload),
                    attachments: descriptors,
                    source_session_id: None,
                    subscription_id: None,
                    canonical_attachment_id: event.canonical_attachment_id,
                    icon_key: Some(event.icon_key),
                    rejected_icon_key: event.rejected_icon_key,
                    bounding_box_attachment_id: event.bbox_attachment_id,
                    image_availability,
                    object: event
                        .object
                        .as_ref()
                        .map(event_publication::metadata_event_object_to_proto),
                    related_objects: event
                        .related_objects
                        .iter()
                        .map(event_publication::metadata_event_object_to_proto)
                        .collect(),
                    scene: event
                        .scene
                        .as_ref()
                        .map(event_publication::metadata_scene_to_proto),
                },
                attachment: stored_attachment,
            });
        }
        let operational_events = store
            .operational_events_in_range(&camera.info.id, start_ms, end_ms)
            .map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::Internal,
                    500,
                    format!("unable to query stored operational events: {error}"),
                )
            })?;
        for event in operational_events {
            if !event_types.is_empty() && !event_types.contains(event.key.kind.as_str()) {
                continue;
            }
            results.push(StoredTimelineEvent {
                event: health_snapshot::proto_operational_event(event),
                attachment: None,
            });
        }
    }
    results.sort_unstable_by(|left, right| {
        let timestamp = |event: &proto::Event| {
            event
                .start_time
                .as_ref()
                .map_or((i64::MIN, i32::MIN), |value| (value.seconds, value.nanos))
        };
        timestamp(&left.event)
            .cmp(&timestamp(&right.event))
            .then(left.event.event_id.cmp(&right.event.event_id))
    });
    Ok(results)
}

fn validate_client_id(value: &str, name: &str) -> Result<(), ControlCommandError> {
    if value.is_empty() || value.len() > 64 || !value.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("{name} must contain 1 to 64 visible ASCII characters"),
        ));
    }
    Ok(())
}

fn validate_export_job_id(value: &str) -> Result<(), ControlCommandError> {
    validate_client_id(value, "export job ID")?;
    if !safe_export_job_id(value) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "export job ID may contain only letters, digits, periods, hyphens, and underscores",
        ));
    }
    Ok(())
}

fn safe_export_job_id(value: &str) -> bool {
    !matches!(value, "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
}

fn required_timestamp_ms(
    timestamp: Option<&prost_types::Timestamp>,
    name: &str,
) -> Result<i64, ControlCommandError> {
    timestamp.and_then(timestamp_ms).ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("{name} is missing or invalid"),
        )
    })
}

fn timestamp_ms(timestamp: &prost_types::Timestamp) -> Option<i64> {
    if !(0..1_000_000_000).contains(&timestamp.nanos) {
        return None;
    }
    timestamp
        .seconds
        .checked_mul(1_000)?
        .checked_add(i64::from(timestamp.nanos / 1_000_000))
}

fn millis_timestamp(milliseconds: i64) -> prost_types::Timestamp {
    prost_types::Timestamp {
        seconds: milliseconds.div_euclid(1_000),
        nanos: i32::try_from(milliseconds.rem_euclid(1_000) * 1_000_000).unwrap_or(0),
    }
}

fn optional_duration_ms(
    duration: Option<&prost_types::Duration>,
) -> Result<u64, ControlCommandError> {
    let Some(duration) = duration else {
        return Ok(0);
    };
    if duration.seconds < 0 || !(0..1_000_000_000).contains(&duration.nanos) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "availability bucket duration is invalid",
        ));
    }
    u64::try_from(duration.seconds)
        .ok()
        .and_then(|seconds| seconds.checked_mul(1_000))
        .and_then(|milliseconds| {
            milliseconds.checked_add(u64::try_from(duration.nanos / 1_000_000).ok()?)
        })
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "availability bucket duration is too large",
            )
        })
}

fn data_channel_target(
    value: i32,
) -> Result<(DataChannelTarget, proto::DataChannelKind), ControlCommandError> {
    match proto::DataChannelKind::try_from(value) {
        Ok(proto::DataChannelKind::ReliableData) => Ok((
            DataChannelTarget::Reliable,
            proto::DataChannelKind::ReliableData,
        )),
        Ok(proto::DataChannelKind::UnreliableData) => Ok((
            DataChannelTarget::Unreliable,
            proto::DataChannelKind::UnreliableData,
        )),
        _ => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "stored media query requires a negotiated data channel",
        )),
    }
}

fn coalesce_timeline_ranges(ranges: Vec<StoredTimelineRange>) -> Vec<StoredTimelineRange> {
    let mut merged: Vec<StoredTimelineRange> = Vec::new();
    for range in ranges {
        if let Some(previous) = merged.last_mut()
            && previous.source_id == range.source_id
            && previous.stream_id == range.stream_id
            && range.start_ms <= previous.end_ms
        {
            previous.end_ms = previous.end_ms.max(range.end_ms);
        } else {
            merged.push(range);
        }
    }
    merged
}

fn stored_query_message(
    target: DataChannelTarget,
    message: proto::stored_media_query_message::Message,
) -> OutboundDataMessage {
    OutboundDataMessage {
        permit: None,
        target,
        group: format!(
            "query:{}",
            match &message {
                proto::stored_media_query_message::Message::Page(page) => &page.query_id,
                proto::stored_media_query_message::Message::End(end) => &end.query_id,
            }
        ),
        message: proto::Message {
            message: Some(proto::message::Message::StoredMediaQuery(
                proto::StoredMediaQueryMessage {
                    message: Some(message),
                },
            )),
        },
    }
}

fn proto_runtime_configuration_result(
    result: RuntimeSettingsUpdateResponse,
) -> proto::RuntimeConfigurationResult {
    let config = result.config;
    proto::RuntimeConfigurationResult {
        config: Some(proto::SanitizedRuntimeConfiguration {
            host: config.host,
            port: u32::from(config.port),
            configuration_revision: config.configuration_revision,
            storage: Some(proto::RuntimeStorageConfiguration {
                archive: config.storage.archive.map(storage_archive::to_wire),
                named_volumes: config.storage.named_volumes.map(storage_volumes::to_wire),
                medium_term_path: config.storage.medium_term_path,
                long_term_path: config.storage.long_term_path,
                recording_catalog_path: config.storage.recording_catalog_path,
                event_thumbnail_path: config.storage.event_thumbnail_path,
                event_thumbnail_max_mb: config.storage.event_thumbnail_max_mb,
                short_term_secs: config.storage.short_term_secs,
                medium_term_secs: config.storage.medium_term_secs,
                flush_interval_secs: config.storage.flush_interval_secs,
                write_buffer_bytes: config
                    .storage
                    .write_buffer_bytes
                    .try_into()
                    .unwrap_or(u64::MAX),
                long_term_max_gb: config.storage.long_term_max_gb,
                minimum_free_gb: Some(config.storage.minimum_free_gb),
                maximum_used_percent: Some(
                    config.storage.maximum_used_percent.map_or(0, u32::from),
                ),
                warning_free_gb: Some(config.storage.warning_free_gb),
                critical_free_gb: Some(config.storage.critical_free_gb),
                cleanup_hysteresis_gb: Some(config.storage.cleanup_hysteresis_gb),
                pre_recording_stream_max_bytes: Some(config.storage.pre_recording_stream_max_bytes),
                pre_recording_global_max_bytes: Some(config.storage.pre_recording_global_max_bytes),
            }),
            camera_count: config.camera_count.try_into().unwrap_or(u64::MAX),
            recording_estimate: Some(proto::RecordingCapacityEstimate {
                estimated_bitrate_bps: config.recording_estimate.estimated_bitrate_bps,
                bytes_per_day: config.recording_estimate.bytes_per_day,
                known_streams: config
                    .recording_estimate
                    .known_streams
                    .try_into()
                    .unwrap_or(u64::MAX),
                unknown_streams: config
                    .recording_estimate
                    .unknown_streams
                    .try_into()
                    .unwrap_or(u64::MAX),
                estimated_retention_days: config.recording_estimate.estimated_retention_days,
            }),
        }),
        restart_required: result.restart_required,
    }
}

fn proto_camera_stream_verification(
    stream: &str,
    rtsp_url: Option<&str>,
    username: &str,
    password: &str,
    transport: RtspTransport,
) -> proto::CameraStreamVerification {
    let Some(rtsp_url) = rtsp_url else {
        return proto::CameraStreamVerification {
            stream: stream.to_owned(),
            verified: false,
            codec: None,
            resolution: None,
            declared_fps: None,
            frames_received: 0,
            keyframe_received: false,
            elapsed_ms: 0,
            error: Some("No RTSP endpoint is available for this stream.".to_owned()),
        };
    };
    match probe_rtsp_video(
        rtsp_url,
        username,
        password,
        transport,
        CAMERA_STREAM_VERIFICATION_TIMEOUT,
    ) {
        Ok(evidence) => proto::CameraStreamVerification {
            stream: stream.to_owned(),
            verified: true,
            codec: Some(evidence.codec),
            resolution: Some(format!("{}x{}", evidence.width, evidence.height)),
            declared_fps: evidence.declared_fps,
            frames_received: evidence.frames_received,
            keyframe_received: evidence.keyframe_received,
            elapsed_ms: evidence.elapsed.as_millis().try_into().unwrap_or(u64::MAX),
            error: None,
        },
        Err(error) => {
            tracing::debug!(%error, stream, "candidate RTSP media verification failed");
            let detail = error.to_string().to_ascii_lowercase();
            let message = if detail.contains("unauthorized")
                || detail.contains("authentication")
                || detail.contains("401")
            {
                "RTSP authentication was rejected."
            } else if detail.contains("keyframe") || detail.contains("no media progress") {
                "No video keyframe arrived before the verification deadline."
            } else if detail.contains("did not describe a video stream") {
                "The RTSP endpoint did not describe a video stream."
            } else {
                "RTSP connection or media verification failed."
            };
            proto::CameraStreamVerification {
                stream: stream.to_owned(),
                verified: false,
                codec: None,
                resolution: None,
                declared_fps: None,
                frames_received: 0,
                keyframe_received: false,
                elapsed_ms: 0,
                error: Some(message.to_owned()),
            }
        }
    }
}

fn proto_discovered_camera(camera: DiscoveredCameraSettings) -> proto::DiscoveredCamera {
    proto::DiscoveredCamera {
        ip: camera.ip,
        brand: camera.brand,
        name: camera.name,
        model: camera.model,
        onvif_port: camera.onvif_port.map(u32::from),
        sources: camera.sources,
        configured: camera.configured,
        health: camera.health,
        catalog: camera
            .catalog
            .map(|catalog| proto_camera_catalog_camera(catalog.camera, catalog.stream_hints)),
    }
}

fn proto_camera_discovery_result(
    discovery_id: String,
    cameras: Vec<DiscoveredCameraSettings>,
    complete: bool,
    cancelled: bool,
) -> proto::CameraDiscoveryResult {
    proto::CameraDiscoveryResult {
        cameras: cameras.into_iter().map(proto_discovered_camera).collect(),
        discovery_id,
        complete,
        cancelled,
    }
}

fn proto_camera_catalog_info(database: &CameraDatabase) -> proto::CameraCatalogInfo {
    let metadata = database.metadata();
    proto::CameraCatalogInfo {
        version: metadata.version.clone(),
        tag: metadata.tag.clone(),
        generated_at: metadata.generated_at.clone(),
        camera_count: u32::try_from(metadata.camera_count).unwrap_or(u32::MAX),
        website_url: CAMERA_CATALOG_WEBSITE.to_owned(),
    }
}

fn proto_camera_catalog_camera(
    camera: CatalogCamera,
    stream_hints: Option<StreamHints>,
) -> proto::CameraCatalogCamera {
    proto::CameraCatalogCamera {
        id: camera.id,
        brand: camera.brand,
        model: camera.model,
        aliases: camera.aliases.into_vec(),
        camera_type: camera.camera_type,
        resolution_label: camera.resolution_label,
        megapixels: camera.megapixels,
        sensor: camera.sensor,
        field_of_view: camera.field_of_view,
        night_vision: camera.night_vision,
        ip_rating: camera.ip_rating,
        ik_rating: camera.ik_rating,
        two_way_audio: camera.two_way_audio,
        release_year: camera.release_year.map(u32::from),
        community_notes_count: camera.community_notes_count,
        protocols: camera.protocols.into_vec(),
        codecs: camera.codecs.into_vec(),
        streams: camera
            .streams
            .into_vec()
            .into_iter()
            .map(|stream| proto::CameraCatalogStream {
                name: stream.name,
                resolution: stream.resolution,
                fps: stream.fps.map(u32::from),
                codec: stream.codec,
            })
            .collect(),
        sources: camera.sources.into_vec(),
        stream_hints: stream_hints.map(|hints| proto::CameraCatalogStreamHints {
            main_rtsp_url: hints.main,
            sub_rtsp_url: hints.sub,
        }),
    }
}

fn proto_motion_detection(motion: MotionDetection) -> proto::MotionDetectionResult {
    proto::MotionDetectionResult {
        supported: motion.supported,
        controllable: motion.controllable,
        enabled: motion.enabled,
        error: motion.error,
        detections: motion
            .detections
            .into_iter()
            .map(|d| proto::DetectionControl {
                detection_type: d.detection_type,
                supported: d.supported,
                controllable: d.controllable,
                enabled: d.enabled,
                error: d.error,
            })
            .collect(),
    }
}

fn ptz_continuous_operation(
    movement: &proto::PtzContinuous,
) -> Result<(PtzOp, u32), ControlCommandError> {
    for (axis, value) in [
        ("pan", movement.pan),
        ("tilt", movement.tilt),
        ("zoom", movement.zoom),
    ] {
        if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("PTZ {axis} must be finite and between -1 and 1"),
            ));
        }
    }
    let has_pan_tilt = movement.pan != 0.0 || movement.tilt != 0.0;
    if has_pan_tilt && movement.zoom != 0.0 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "simultaneous PTZ steering and zoom is unavailable",
        ));
    }
    let operation = match (
        movement.pan.partial_cmp(&0.0).unwrap(),
        movement.tilt.partial_cmp(&0.0).unwrap(),
        movement.zoom.partial_cmp(&0.0).unwrap(),
    ) {
        (std::cmp::Ordering::Less, std::cmp::Ordering::Greater, _) => PtzOp::LeftUp,
        (std::cmp::Ordering::Less, std::cmp::Ordering::Less, _) => PtzOp::LeftDown,
        (std::cmp::Ordering::Greater, std::cmp::Ordering::Greater, _) => PtzOp::RightUp,
        (std::cmp::Ordering::Greater, std::cmp::Ordering::Less, _) => PtzOp::RightDown,
        (std::cmp::Ordering::Less, std::cmp::Ordering::Equal, _) => PtzOp::Left,
        (std::cmp::Ordering::Greater, std::cmp::Ordering::Equal, _) => PtzOp::Right,
        (std::cmp::Ordering::Equal, std::cmp::Ordering::Greater, _) => PtzOp::Up,
        (std::cmp::Ordering::Equal, std::cmp::Ordering::Less, _) => PtzOp::Down,
        (_, _, std::cmp::Ordering::Greater) => PtzOp::ZoomIn,
        (_, _, std::cmp::Ordering::Less) => PtzOp::ZoomOut,
        _ => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "PTZ movement must include a nonzero axis",
            ));
        }
    };
    let magnitude = f64::from(
        movement
            .pan
            .abs()
            .max(movement.tilt.abs())
            .max(movement.zoom.abs()),
    );
    let speed = (magnitude * 64.0).ceil().clamp(1.0, 64.0) as u32;
    Ok((operation, speed))
}

fn reolink_ptz(control: &CameraControl, operation: PtzOp, speed: u32) -> anyhow::Result<()> {
    let client = logged_in_reolink(control)?;
    client.ptz_ctrl(0, operation, speed)
}

fn reolink_ptz_presets(
    control: &CameraControl,
) -> Result<Vec<crate::cameras::PtzPreset>, ControlCommandError> {
    let client = logged_in_reolink(control).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            format!("camera PTZ login failed: {error}"),
        )
    })?;
    client.get_ptz_presets(0).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            format!("camera PTZ preset list failed: {error}"),
        )
    })
}

fn reolink_goto_preset(control: &CameraControl, preset_id: u32) -> anyhow::Result<()> {
    let client = logged_in_reolink(control)?;
    client.goto_preset(0, preset_id, 32)
}

fn play_camera_audio_asset(
    state: &ServerState,
    source_id: &str,
    asset_id: &str,
    quick_reply: bool,
) -> Result<(), ControlCommandError> {
    let camera = state.camera(source_id).ok_or_else(|| {
        ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
    })?;
    let assets = if quick_reply {
        &camera.info.capabilities.quick_replies
    } else {
        &camera.info.capabilities.chimes
    };
    if !assets.iter().any(|asset| asset.asset_id == asset_id) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "camera audio asset not found",
        ));
    }
    if state.webrtc.live().talkback_is_armed(source_id) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "cannot play doorbell audio while talkback is active on this camera",
        ));
    }
    let control = camera.control.as_ref().ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::UnsupportedRequest,
            501,
            "camera audio assets are unsupported for this camera",
        )
    })?;
    let mut client = logged_in_reolink(control).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            format!("camera audio login failed: {error}"),
        )
    })?;
    let channel = u32::from(crate::reolink::CONFIGURED_CHANNEL);
    let result = if quick_reply {
        client.quick_reply_play(channel, asset_id)
    } else {
        client.ding_dong_play(channel, asset_id)
    };
    let _ = client.logout();
    result.map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            format!("camera audio playback failed: {error}"),
        )
    })
}

fn logged_in_reolink(control: &CameraControl) -> anyhow::Result<ReolinkClient> {
    let mut client = ReolinkClient::new_with_http_port(control.ip, control.http_port);
    client.login(&control.username, &control.password)?;
    Ok(client)
}

fn proto_ptz_preset(
    preset: crate::cameras::PtzPreset,
) -> Result<proto::PtzPreset, ControlCommandError> {
    let preset_id = preset.token.parse().map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "camera returned an invalid PTZ preset ID",
        )
    })?;
    Ok(proto::PtzPreset {
        preset_id,
        name: preset.name.unwrap_or_else(|| format!("Preset {preset_id}")),
    })
}
fn proto_camera_settings(camera: CameraSettings) -> proto::CameraSettings {
    proto::CameraSettings {
        id: camera.id,
        ip: camera.ip,
        display_name: camera.display_name,
        manufacturer_override: camera.manufacturer_override,
        username_configured: camera.username_configured,
        password_configured: camera.password_configured,
        onvif_port: camera.onvif_port.map(u32::from),
        http_port: camera.http_port.map(u32::from),
        main_rtsp_url: camera.main_rtsp_url,
        sub_rtsp_url: camera.sub_rtsp_url,
        uid_configured: camera.uid_configured,
        backend: match camera.backend.as_str() {
            "retina" => proto::CameraBackend::Retina as i32,
            "reo-proto" => proto::CameraBackend::ReoProto as i32,
            _ => proto::CameraBackend::Auto as i32,
        },
        transport: match camera.transport.as_str() {
            "udp" => proto::CameraTransport::Udp as i32,
            _ => proto::CameraTransport::Tcp as i32,
        },
        record_generic_motion_events: camera.record_generic_motion_events,
        recording_mode: match camera.recording_mode.as_str() {
            "off" => proto::CameraRecordingMode::Off as i32,
            "main" => proto::CameraRecordingMode::Main as i32,
            "both" => proto::CameraRecordingMode::Both as i32,
            "event-boost" => proto::CameraRecordingMode::EventBoost as i32,
            "event-only" => proto::CameraRecordingMode::EventOnly as i32,
            _ => proto::CameraRecordingMode::Sub as i32,
        },
        event_pre_recording_duration_secs: u32::try_from(camera.event_pre_recording_duration_secs)
            .unwrap_or(u32::MAX),
        event_recording_stream: match camera.event_recording_stream {
            crate::cameras::EventRecordingStream::Sub => proto::EventRecordingStream::Sub as i32,
            crate::cameras::EventRecordingStream::Main => proto::EventRecordingStream::Main as i32,
        },
        event_recording_duration_secs: u32::try_from(camera.event_recording_duration_secs)
            .unwrap_or(u32::MAX),
        health: camera.health,
        model: camera.model,
        recorded_audio: Some(recorded_audio_settings::to_proto(camera.recorded_audio)),
        live_audio: Some(proto::LiveAudioSettings {
            default_offset_ms: camera.live_audio.default_offset_ms,
            main_offset_ms: camera.live_audio.main_offset_ms,
            sub_offset_ms: camera.live_audio.sub_offset_ms,
        }),
    }
}

fn camera_settings_update_from_proto(
    update: proto::UpdateCameraConfiguration,
) -> Result<CameraSettingsUpdate, ControlCommandError> {
    Ok(CameraSettingsUpdate {
        expected_configuration_revision: update.expected_configuration_revision,
        display_name: optional_string_update(update.display_name, "display name")?,
        manufacturer: optional_string_update(update.manufacturer, "manufacturer")?,
        username: update.username,
        password: update.password,
        onvif_port: optional_port_update(update.onvif_port, "ONVIF port")?,
        http_port: optional_port_update(update.http_port, "HTTP port")?,
        main_rtsp_url: optional_string_update(update.main_rtsp_url, "main RTSP URL")?,
        sub_rtsp_url: optional_string_update(update.sub_rtsp_url, "sub RTSP URL")?,
        uid: optional_string_update(update.uid, "UID")?,
        backend: optional_camera_backend(update.backend)?,
        transport: optional_camera_transport(update.transport)?,
        record_generic_motion_events: update.record_generic_motion_events,
        recording_mode: optional_camera_recording_mode(update.recording_mode)?,
        event_recording_duration_secs: update.event_recording_duration_secs.map(u64::from),
        event_pre_recording_duration_secs: update.event_pre_recording_duration_secs.map(u64::from),
        event_recording_stream: optional_event_recording_stream(update.event_recording_stream)?,
        live_audio: update
            .live_audio
            .map(|settings| crate::cameras::LiveAudioSettings {
                default_offset_ms: settings.default_offset_ms,
                main_offset_ms: settings.main_offset_ms,
                sub_offset_ms: settings.sub_offset_ms,
            })
            .map(recorded_audio_settings::validated)
            .transpose()?,
        recorded_audio: update
            .recorded_audio
            .map(recorded_audio_settings::from_proto)
            .transpose()?,
        ..CameraSettingsUpdate::default()
    })
}

fn optional_string_update(
    update: Option<proto::OptionalStringUpdate>,
    field: &str,
) -> Result<Option<Option<String>>, ControlCommandError> {
    update
        .map(|update| match update.value {
            Some(optional_string_update::Value::Set(value)) => Ok(Some(value)),
            Some(optional_string_update::Value::Clear(true)) => Ok(None),
            Some(optional_string_update::Value::Clear(false)) | None => {
                Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("{field} update must set or clear the value"),
                ))
            }
        })
        .transpose()
}

fn optional_port_update(
    update: Option<proto::OptionalUint32Update>,
    field: &str,
) -> Result<Option<Option<u16>>, ControlCommandError> {
    update
        .map(|update| match update.value {
            Some(proto::optional_uint32_update::Value::Set(value)) => {
                u16::try_from(value).map(Some).map_err(|_| {
                    ControlCommandError::new(
                        proto::ErrorCode::InvalidRequest,
                        400,
                        format!("{field} must be between 1 and 65535"),
                    )
                })
            }
            Some(proto::optional_uint32_update::Value::Clear(true)) => Ok(None),
            Some(proto::optional_uint32_update::Value::Clear(false)) | None => {
                Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("{field} update must set or clear the value"),
                ))
            }
        })
        .transpose()
}

fn optional_camera_backend(
    value: Option<i32>,
) -> Result<Option<CameraBackend>, ControlCommandError> {
    value
        .map(|value| match proto::CameraBackend::try_from(value) {
            Ok(proto::CameraBackend::Auto) => Ok(CameraBackend::Auto),
            Ok(proto::CameraBackend::Retina) => Ok(CameraBackend::Retina),
            Ok(proto::CameraBackend::ReoProto) => Ok(CameraBackend::ReoProto),
            Ok(proto::CameraBackend::Unspecified) | Err(_) => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "camera backend is invalid",
            )),
        })
        .transpose()
}

fn optional_camera_transport(
    value: Option<i32>,
) -> Result<Option<CameraTransport>, ControlCommandError> {
    value
        .map(|value| match proto::CameraTransport::try_from(value) {
            Ok(proto::CameraTransport::Tcp) => Ok(CameraTransport::Tcp),
            Ok(proto::CameraTransport::Udp) => Ok(CameraTransport::Udp),
            Ok(proto::CameraTransport::Unspecified) | Err(_) => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "camera transport is invalid",
            )),
        })
        .transpose()
}

fn optional_camera_recording_mode(
    value: Option<i32>,
) -> Result<Option<CameraRecordingMode>, ControlCommandError> {
    value
        .map(|value| match proto::CameraRecordingMode::try_from(value) {
            Ok(proto::CameraRecordingMode::Off) => Ok(CameraRecordingMode::Off),
            Ok(proto::CameraRecordingMode::Sub) => Ok(CameraRecordingMode::Sub),
            Ok(proto::CameraRecordingMode::Main) => Ok(CameraRecordingMode::Main),
            Ok(proto::CameraRecordingMode::Both) => Ok(CameraRecordingMode::Both),
            Ok(proto::CameraRecordingMode::EventBoost) => Ok(CameraRecordingMode::EventBoost),
            Ok(proto::CameraRecordingMode::EventOnly) => Ok(CameraRecordingMode::EventOnly),
            Ok(proto::CameraRecordingMode::Unspecified) | Err(_) => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "camera recording mode is invalid",
            )),
        })
        .transpose()
}

fn proto_logging_settings(settings: LoggingSettings) -> proto::LoggingSettingsResult {
    proto::LoggingSettingsResult {
        active_filter: settings.active_filter,
        default_filter: settings.default_filter.to_owned(),
        filter_error: settings.filter_error,
        version: settings.version.to_owned(),
        buffer: Some(proto::LogBufferStats {
            entry_count: settings.buffer.entry_count.try_into().unwrap_or(u64::MAX),
            byte_count: settings.buffer.byte_count.try_into().unwrap_or(u64::MAX),
            evicted_entries: settings.buffer.evicted_entries,
            max_entries: settings.buffer.max_entries.try_into().unwrap_or(u64::MAX),
            max_bytes: settings.buffer.max_bytes.try_into().unwrap_or(u64::MAX),
            active_streams: settings
                .buffer
                .active_streams
                .try_into()
                .unwrap_or(u64::MAX),
            max_streams: settings.buffer.max_streams.try_into().unwrap_or(u64::MAX),
        }),
    }
}

fn profile_summary(index: usize, profile: &MediaProfile) -> ProfileSummary {
    ProfileSummary {
        name: profile.name.clone(),
        stream: if index == 0 { "main" } else { "sub" }.to_owned(),
        encoding: profile
            .video
            .as_ref()
            .map(|video| video.encoding.to_string()),
        resolution: profile
            .video
            .as_ref()
            .map(|video| format!("{}x{}", video.width, video.height)),
        framerate: profile.video.as_ref().map(|video| video.framerate),
        bitrate_kbps: profile.video.as_ref().and_then(|video| video.bitrate_kbps),
        gop: profile.video.as_ref().and_then(|video| video.gov_length),
        h264_profile: profile.video.as_ref().and_then(|video| {
            (video.encoding == crate::cameras::VideoEncoding::H264)
                .then(|| video.h264_profile.clone())
                .flatten()
        }),
        audio: profile.audio.as_ref().map(|audio| AudioProfileSummary {
            encoding: audio.encoding.to_string(),
            sample_rate: audio.sample_rate,
            bitrate_kbps: audio.bitrate_kbps,
        }),
    }
}

fn profile_summaries(profiles: &[MediaProfile]) -> Vec<ProfileSummary> {
    profiles
        .iter()
        .enumerate()
        .map(|(index, profile)| profile_summary(index, profile))
        .collect()
}

fn camera_profile_summaries(
    camera_config: &CameraConfig,
    camera: Option<&Camera>,
) -> Vec<ProfileSummary> {
    let manual_rtsp = camera_config.has_manual_rtsp_urls();
    match camera {
        Some(camera) => camera
            .profiles
            .iter()
            .enumerate()
            .filter(|(_, profile)| !manual_rtsp || profile.stream_uri.is_some())
            .map(|(index, profile)| profile_summary(index, profile))
            .collect(),
        None if manual_rtsp => [
            ("main", camera_config.main_rtsp_url.as_deref()),
            ("sub", camera_config.sub_rtsp_url.as_deref()),
        ]
        .into_iter()
        .filter(|(_, url)| url.is_some_and(|value| !value.trim().is_empty()))
        .map(|(stream, _)| default_profile_summary(stream))
        .collect(),
        None => default_profile_summaries(),
    }
}

fn camera_entry(camera_config: &CameraConfig, camera: Option<&Camera>) -> CameraEntry {
    let id = camera_config.ip.to_string();
    let reported_manufacturer = camera.and_then(|camera| camera.reported_manufacturer.clone());
    let mut ports = camera.map_or_else(
        || CameraPorts {
            onvif: camera_config.onvif_port,
            ..CameraPorts::default()
        },
        |camera| camera.ports.clone(),
    );
    ports.http = camera_config.http_port.or(ports.http);
    let control = (camera.is_some_and(|camera| camera.is_reolink)
        || camera_config.backend == CameraBackend::ReoProto)
        .then(|| CameraControl {
            ip: camera_config.ip,
            username: camera_config.username.clone(),
            password: camera_config.password.clone(),
            http_port: camera_config.http_port.or(ports.http),
        });
    let profiles = camera_profile_summaries(camera_config, camera);
    let mut capabilities = camera
        .map(|camera| camera.capabilities.clone())
        .unwrap_or_default();
    capabilities.ptz |= camera.is_some_and(|camera| camera.ptz.is_some());
    let battery_uid = camera_config
        .uid
        .clone()
        .or_else(|| camera.and_then(|camera| camera.device.p2p_uid.clone()));

    CameraEntry {
        info: CameraInfo {
            id: id.clone(),
            ip: id,
            name: camera_config.display_name().map(str::to_owned),
            manufacturer: reported_manufacturer.clone(),
            model: camera.and_then(|camera| camera.device.model.clone()),
            firmware_version: camera.and_then(|camera| camera.device.firmware_version.clone()),
            serial_number: camera.and_then(|camera| camera.device.serial_number.clone()),
            hardware_id: camera.and_then(|camera| camera.device.hardware_id.clone()),
            hostname: camera.and_then(|camera| camera.hostname.clone()),
            mac_address: camera.and_then(|camera| camera.mac_address.clone()),
            is_reolink: camera.is_some_and(|camera| camera.is_reolink)
                || camera_config.backend == CameraBackend::ReoProto,
            backend: camera_backend_name(camera_config.backend).to_owned(),
            transport: camera_transport_name(camera_config.transport).to_owned(),
            web_url: camera_web_url(camera_config.ip, &ports),
            ports,
            capabilities,
            profiles,
        },
        reported_manufacturer,
        configuration: camera_config.clone(),
        groups: Vec::new(),
        battery_uid,
        sleep_when_idle: false,
        recording_label: camera_config
            .name
            .clone()
            .unwrap_or_else(|| camera_config.ip.to_string()),
        control,
        control_revision: Arc::new(()),
        talkback_probed: false,
        reolink_talk_probed: false,
        reolink_speaker_probed: false,
        reolink_profile_verified: false,
        reolink_talk_permitted: false,
        reolink_talk_duplex: crate::cameras::TalkbackDuplexMode::Unknown,
        reolink_talk_sample_rate_hz: None,
        tapo_talkback: None,
        hikvision: None,
        dahua: None,
        runtime_camera: camera.cloned(),
    }
}

fn initial_access_manager(config: &Config) -> AccessManager {
    let manager = AccessManager::ephemeral(config.access_key);
    manager.configure_rate_limit(
        config.access.failed_authentication_limit,
        Duration::from_secs(config.access.failed_authentication_window_secs),
    );
    manager
}

const fn initial_session_policy(config: &Config) -> ApiSessionPolicy {
    ApiSessionPolicy {
        idle_timeout: Duration::from_secs(config.access.session_idle_timeout_secs),
        absolute_timeout: Duration::from_secs(config.access.session_absolute_timeout_secs),
        max_per_principal: config.access.max_sessions_per_principal as usize,
        max_per_address: config.access.max_sessions_per_address as usize,
        failed_authentication_limit: config.access.failed_authentication_limit,
        failed_authentication_window: Duration::from_secs(
            config.access.failed_authentication_window_secs,
        ),
    }
}

fn configured_camera_entries(
    configs: &HashMap<String, Vec<CameraConfig>>,
    cameras: &HashMap<IpAddr, Camera>,
) -> (Vec<CameraEntry>, HashMap<String, String>) {
    let mut groups_by_ip = HashMap::<IpAddr, Vec<String>>::new();
    for (group, group_cameras) in configs {
        for camera in group_cameras {
            groups_by_ip
                .entry(camera.ip)
                .or_default()
                .push(group.clone());
        }
    }
    for groups in groups_by_ip.values_mut() {
        groups.sort_unstable();
        groups.dedup();
    }
    let mut configured = configs.values().flatten().collect::<Vec<_>>();
    configured.sort_unstable_by_key(|camera| camera.ip);
    configured.dedup_by_key(|camera| camera.ip);
    let mut overrides = HashMap::new();
    let mut entries = Vec::with_capacity(configured.len());
    for config in configured {
        if let Some(manufacturer) = config.manufacturer_override() {
            overrides.insert(config.ip.to_string(), manufacturer.to_owned());
        }
        let mut entry = camera_entry(config, cameras.get(&config.ip));
        entry.groups = groups_by_ip.remove(&config.ip).unwrap_or_default();
        entries.push(entry);
    }
    entries.sort_unstable_by(|left, right| left.info.id.cmp(&right.info.id));
    (entries, overrides)
}

fn default_profile_summary(stream: &str) -> ProfileSummary {
    ProfileSummary {
        name: format!("{stream}Stream"),
        stream: stream.to_owned(),
        encoding: None,
        resolution: None,
        framerate: None,
        bitrate_kbps: None,
        gop: None,
        h264_profile: None,
        audio: None,
    }
}

fn default_profile_summaries() -> Vec<ProfileSummary> {
    ["main", "sub"]
        .into_iter()
        .map(default_profile_summary)
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ApiPrincipalIdentity {
    Local(IpAddr),
    Credential {
        id: Uuid,
        revision: u64,
    },
    External {
        id: Uuid,
        revision: u64,
        browser: Uuid,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ApiPrincipal {
    identity: ApiPrincipalIdentity,
    display_name: String,
    role: AccessRole,
    credential_expires_at_ms: Option<i64>,
}

impl ApiPrincipal {
    fn local(address: IpAddr) -> Self {
        Self {
            identity: ApiPrincipalIdentity::Local(address),
            display_name: "Local Administrator".to_owned(),
            role: AccessRole::Administrator,
            credential_expires_at_ms: None,
        }
    }

    fn credential(credential: AuthenticatedCredential) -> Self {
        Self {
            identity: ApiPrincipalIdentity::Credential {
                id: credential.id,
                revision: credential.revision,
            },
            display_name: credential.name,
            role: credential.role,
            credential_expires_at_ms: credential.expires_at_ms,
        }
    }

    const fn sharing_issuer(&self) -> crate::shares::IssuerBinding {
        match self.identity {
            ApiPrincipalIdentity::Local(_) => crate::shares::IssuerBinding::LocalAdministrator,
            ApiPrincipalIdentity::Credential { id, revision } => {
                crate::shares::IssuerBinding::Credential { id, revision }
            }
            ApiPrincipalIdentity::External { id, revision, .. } => {
                crate::shares::IssuerBinding::ExternalIdentity { id, revision }
            }
        }
    }
    fn id(&self) -> String {
        match self.identity {
            ApiPrincipalIdentity::Local(_) => "local-administrator".to_owned(),
            ApiPrincipalIdentity::Credential { id, .. }
            | ApiPrincipalIdentity::External { id, .. } => id.to_string(),
        }
    }

    const fn is_local(&self) -> bool {
        matches!(self.identity, ApiPrincipalIdentity::Local(_))
    }

    fn same_identity(&self, other: &Self) -> bool {
        match (&self.identity, &other.identity) {
            (ApiPrincipalIdentity::Local(left), ApiPrincipalIdentity::Local(right)) => {
                left == right
            }
            (
                ApiPrincipalIdentity::Credential { id: left, .. },
                ApiPrincipalIdentity::Credential { id: right, .. },
            )
            | (
                ApiPrincipalIdentity::External { id: left, .. },
                ApiPrincipalIdentity::External { id: right, .. },
            ) => left == right,
            _ => false,
        }
    }

    fn owns_session(&self, other: &Self) -> bool {
        self.identity == other.identity
    }

    const fn credential_binding(&self) -> Option<(Uuid, u64)> {
        match self.identity {
            ApiPrincipalIdentity::Local(_) | ApiPrincipalIdentity::External { .. } => None,
            ApiPrincipalIdentity::Credential { id, revision } => Some((id, revision)),
        }
    }
}

#[derive(Clone)]
struct ApiSessionRecord {
    lifecycle: Arc<session_lifecycle::Lifecycle>,
    principal: ApiPrincipal,
    classification: ClientClassification,
    created_at_ms: i64,
    last_activity_at_ms: i64,
    absolute_expires_at_ms: i64,
    last_activity: Instant,
}

#[derive(Clone, Copy)]
struct ApiSessionPolicy {
    idle_timeout: Duration,
    absolute_timeout: Duration,
    max_per_principal: usize,
    max_per_address: usize,
    failed_authentication_limit: u32,
    failed_authentication_window: Duration,
}

#[derive(Default)]
struct AccessMetrics {
    authentication_successes: AtomicU64,
    authentication_failures: AtomicU64,
    authorization_denials: AtomicU64,
    sessions_created: AtomicU64,
    sessions_revoked_or_expired: AtomicU64,
}

const fn proto_access_role(role: AccessRole) -> i32 {
    match role {
        AccessRole::Administrator => proto::AccessRole::Administrator as i32,
        AccessRole::User => proto::AccessRole::User as i32,
    }
}

fn proto_access_credential(credential: CredentialMetadata) -> proto::AccessCredential {
    proto::AccessCredential {
        credential_id: credential.id.to_string(),
        name: credential.name,
        description: credential.description,
        role: proto_access_role(credential.role),
        created_at_ms: credential.created_at_ms,
        last_used_at_ms: credential.last_used_at_ms,
        expires_at_ms: credential.expires_at_ms,
        disabled: credential.disabled,
        revoked_at_ms: credential.revoked_at_ms,
        revision: credential.revision,
        rotated_at_ms: credential.rotated_at_ms,
        initial_access_key_pending: credential.initial_access_key_pending,
    }
}

fn proto_issued_credential(credential: IssuedCredential) -> proto::AccessCredentialResult {
    proto::AccessCredentialResult {
        credentials: vec![proto_access_credential(credential.metadata)],
        access_key: Some(credential.access_key.canonical()),
    }
}

fn proto_access_session(
    state: &ServerState,
    session_id: SessionId,
    session: &ApiSessionRecord,
) -> proto::AccessSession {
    proto::AccessSession {
        session_id: session_id.to_string(),
        principal_id: session.principal.id(),
        display_name: session.principal.display_name.clone(),
        role: proto_access_role(session.principal.role),
        local: session.principal.is_local(),
        client_classification: session.classification.reason.as_str().to_owned(),
        created_at_ms: session.created_at_ms,
        last_activity_at_ms: session.last_activity_at_ms,
        absolute_expires_at_ms: session.absolute_expires_at_ms,
        credential_expires_at_ms: session.principal.credential_expires_at_ms,
        authentication: authentication::session_metadata(state, &session.principal),
    }
}

fn proto_access_audit_event(event: AccessAuditEvent) -> proto::AccessAuditEvent {
    proto::AccessAuditEvent {
        event_id: event.id.to_string(),
        timestamp_ms: event.timestamp_ms,
        principal_id: event.principal_id,
        role: event.role.map_or(0, proto_access_role),
        action: event.action,
        target_id: event.target_id,
        result: event.result,
        client_classification: event.client_classification,
    }
}

struct StoredMediaCursor {
    frames: stored_frame_step::CursorFrames,
    requested_stream_id: String,
    incarnation: Uuid,
    identifiers: StoredMediaIdentifiers,
    recorded_audio: proto::RecordedAudioTiming,
    archive: bool,
    source_id: String,
    stream_id: String,
    recording_stream_id: String,
    active_recording_stream_id: String,
    fallback_recording_stream_id: Option<String>,
    splice_fallback: bool,
    requested_time_ms: i64,
    end_time_ms: Option<i64>,
    mode: proto::StoredMediaMode,
    playing: bool,
    playback_rate: f64,
    media_target: DataChannelTarget,
    media_channel: proto::DataChannelKind,
    max_buffer_ms: u64,
    generation: u64,
    content_type: String,
    fragment_time_ms: i64,
    delivered_through_ms: i64,
    status: proto::StoredMediaStatus,
    _demand: RecordingDemandGuard,
    _fallback_demand: Option<RecordingDemandGuard>,
}

#[derive(Clone)]
struct ExportJobRecord {
    recording_stream_id: Option<String>,
    requester_id: String,
    artifact_id: String,
    /// Camera incarnation configured when this export started.
    /// Does not prove the hardware origin of all retained fragments.
    source_identity: Option<Uuid>,
    owner_key: Option<String>,
    media_proof: Option<ExportMediaProof>,
    request: proto::CreateExportJob,
    job: proto::ExportJob,
    path: Option<PathBuf>,
    cancel: Arc<AtomicBool>,
    created_at_ms: i64,
    started_at_ms: Option<i64>,
    updated_at_ms: i64,
    completed_at_ms: Option<i64>,
    downloaded_at_ms: Option<i64>,
}

// V1 carries output timing. V3 additionally binds a separate original source extent.
const SOURCE_BOUNDS_PROOF_VERSION: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportMediaProof {
    version: u32,
    artifact_id: String,
    sha256: String,
    bytes: u64,
    bounds: crate::storage::playback::ExportMediaBounds,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_bounds: Option<crate::storage::playback::ExportMediaBounds>,
}

impl ExportMediaProof {
    fn matches(&self, record: &ExportJobRecord) -> bool {
        matches!(self.version, 1 | SOURCE_BOUNDS_PROOF_VERSION)
            && Uuid::parse_str(&self.artifact_id).is_ok_and(|id| !id.is_nil())
            && self.artifact_id == record.artifact_id
            && self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
            && record.job.sha256.as_deref() == Some(self.sha256.as_str())
            && self.bytes > 0
            && self.bytes == record.job.bytes_written
            && self.bounds.start_ms < self.bounds.end_ms
            && record.job.status == proto::ExportJobStatus::Ready as i32
    }
}

impl ExportJobRecord {
    fn verified_media_bounds(&self) -> Option<crate::storage::playback::ExportMediaBounds> {
        let proof = self
            .media_proof
            .as_ref()
            .filter(|proof| proof.matches(self))?;
        let duration = proof.bounds.end_ms.checked_sub(proof.bounds.start_ms)?;
        (duration <= i64::try_from(MAX_EXPORT_DURATION.as_millis()).ok()?
            && proof.bytes <= MAX_EXPORT_DOWNLOAD_BYTES)
            .then_some(proof.bounds)
    }
}

#[derive(Serialize, Deserialize)]
struct PersistedExportHistory {
    version: u32,
    jobs: Vec<PersistedExportJobRecord>,
}

#[derive(Serialize, Deserialize)]
struct PersistedExportJobRecord {
    #[serde(default)]
    recording_stream_id: Option<String>,
    requester_id: String,
    artifact_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_identity: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    media_proof: Option<ExportMediaProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_bounds_proof: Option<ExportMediaProof>,
    request: String,
    job: String,
    created_at_ms: i64,
    started_at_ms: Option<i64>,
    updated_at_ms: i64,
    completed_at_ms: Option<i64>,
    downloaded_at_ms: Option<i64>,
}

impl PersistedExportJobRecord {
    fn from_record(record: &ExportJobRecord) -> Self {
        Self {
            recording_stream_id: record.recording_stream_id.clone(),
            requester_id: record.requester_id.clone(),
            artifact_id: record.artifact_id.clone(),
            source_identity: record.source_identity,
            owner_key: record.owner_key.clone(),
            // Older recorders round-trip this proof and ignore the additive source evidence.
            media_proof: record.media_proof.clone().map(|mut proof| {
                if proof.version == SOURCE_BOUNDS_PROOF_VERSION {
                    proof.version = 1;
                    proof.source_bounds = None;
                }
                proof
            }),
            source_bounds_proof: record
                .media_proof
                .clone()
                .filter(|proof| proof.version == SOURCE_BOUNDS_PROOF_VERSION),
            request: URL_SAFE_NO_PAD.encode(record.request.encode_to_vec()),
            job: URL_SAFE_NO_PAD.encode(record.job.encode_to_vec()),
            created_at_ms: record.created_at_ms,
            started_at_ms: record.started_at_ms,
            updated_at_ms: record.updated_at_ms,
            completed_at_ms: record.completed_at_ms,
            downloaded_at_ms: record.downloaded_at_ms,
        }
    }

    fn messages(&self) -> anyhow::Result<(proto::CreateExportJob, proto::ExportJob)> {
        anyhow::ensure!(
            self.source_identity
                .is_none_or(|identity| !identity.is_nil()),
            "persisted export source identity is invalid"
        );
        let request =
            proto::CreateExportJob::decode(URL_SAFE_NO_PAD.decode(&self.request)?.as_slice())?;
        let job = proto::ExportJob::decode(URL_SAFE_NO_PAD.decode(&self.job)?.as_slice())?;
        recorded_audio::validate_snapshot(job.recorded_audio.as_ref())
            .map_err(|error| anyhow::anyhow!(error.message))?;
        if job.recorded_audio.is_some() {
            anyhow::ensure!(
                self.recording_stream_id
                    .as_ref()
                    .is_some_and(|stream| !stream.is_empty()
                        && stream.len() <= 1024
                        && !stream.chars().any(char::is_control)),
                "corrected export is missing its captured recording source"
            );
        }
        anyhow::ensure!(
            request.job_id == job.job_id
                && safe_export_job_id(&job.job_id)
                && safe_export_job_id(&self.artifact_id),
            "persisted export job identity is invalid"
        );
        let status = proto::ExportJobStatus::try_from(job.status)?;
        anyhow::ensure!(
            status != proto::ExportJobStatus::Unspecified,
            "persisted export job status is invalid"
        );
        if status == proto::ExportJobStatus::Ready {
            anyhow::ensure!(
                job.file_name
                    .as_deref()
                    .is_some_and(safe_export_path_component),
                "ready export has an invalid file name"
            );
        }
        Ok((request, job))
    }

    fn into_record(
        self,
        export_root: &Path,
        now_ms: i64,
        catalog: Option<&RecordingCatalogHandle>,
    ) -> anyhow::Result<ExportJobRecord> {
        let (request, job) = self.messages()?;
        let mut record = ExportJobRecord {
            recording_stream_id: self.recording_stream_id,
            requester_id: self.requester_id,
            artifact_id: self.artifact_id,
            source_identity: self.source_identity,
            owner_key: self.owner_key,
            media_proof: self.media_proof,
            request,
            job,
            path: None,
            cancel: Arc::new(AtomicBool::new(false)),
            created_at_ms: self.created_at_ms,
            started_at_ms: self.started_at_ms,
            updated_at_ms: self.updated_at_ms,
            completed_at_ms: self.completed_at_ms,
            downloaded_at_ms: self.downloaded_at_ms,
        };
        export_storage::history::recover(&mut record, export_root, catalog, now_ms)?;
        if let (Some(base), Some(mut source)) = (&record.media_proof, self.source_bounds_proof)
            && base.version == 1
            && source.version == SOURCE_BOUNDS_PROOF_VERSION
        {
            let source_bounds = source.source_bounds.take();
            source.version = 1;
            // An orphaned or mismatched companion cannot promote a different generation.
            if &source == base {
                source.version = SOURCE_BOUNDS_PROOF_VERSION;
                source.source_bounds = source_bounds;
                record.media_proof = Some(source);
            }
        }
        if record
            .media_proof
            .as_ref()
            .is_some_and(|proof| !proof.matches(&record))
        {
            record.media_proof = None;
        }
        Ok(record)
    }
}

fn safe_export_path_component(value: &str) -> bool {
    let mut components = Path::new(value).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

fn export_history_path(storage: &StorageConfig) -> PathBuf {
    storage.metadata_history_path.clone().unwrap_or_else(|| {
        storage
            .long_term_path
            .join(".exports")
            .join(EXPORT_HISTORY_FILE)
    })
}

fn load_export_jobs(
    history_path: &Path,
    export_root: &Path,
    catalog: Option<&RecordingCatalogHandle>,
) -> anyhow::Result<HashMap<String, ExportJobRecord>> {
    let metadata = match std::fs::metadata(history_path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashMap::new()),
        Err(error) => return Err(error.into()),
    };
    anyhow::ensure!(
        metadata.len() <= MAX_EXPORT_HISTORY_BYTES,
        "export history exceeds {MAX_EXPORT_HISTORY_BYTES} bytes"
    );
    let bytes = std::fs::read(history_path)?;
    restore_export_history(&bytes, export_root, catalog)
}

fn parse_export_history(bytes: &[u8]) -> anyhow::Result<PersistedExportHistory> {
    anyhow::ensure!(
        u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_EXPORT_HISTORY_BYTES,
        "export history exceeds {MAX_EXPORT_HISTORY_BYTES} bytes"
    );
    let history: PersistedExportHistory = serde_json::from_slice(bytes)?;
    anyhow::ensure!(
        history.version == EXPORT_HISTORY_VERSION,
        "unsupported export history version {}",
        history.version
    );
    let mut jobs = HashSet::new();
    let mut artifacts = HashSet::new();
    for record in &history.jobs {
        let (_, job) = record.messages()?;
        anyhow::ensure!(
            jobs.insert(job.job_id) && artifacts.insert(&record.artifact_id),
            "export history contains duplicate ownership"
        );
    }
    Ok(history)
}

pub(crate) fn validate_export_history_snapshot(bytes: &[u8]) -> anyhow::Result<()> {
    parse_export_history(bytes).map(|_| ())
}

fn restore_export_history(
    bytes: &[u8],
    export_root: &Path,
    catalog: Option<&RecordingCatalogHandle>,
) -> anyhow::Result<HashMap<String, ExportJobRecord>> {
    let history = parse_export_history(bytes)?;
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let mut jobs = HashMap::new();
    for persisted in history.jobs {
        let record = persisted.into_record(export_root, now_ms, catalog)?;
        jobs.insert(record.job.job_id.clone(), record);
    }
    let retention_ms = i64::try_from(EXPORT_METADATA_RETENTION.as_millis()).unwrap_or(i64::MAX);
    let retained_after_ms = now_ms.saturating_sub(retention_ms);
    let mut records = jobs.into_values().collect::<Vec<_>>();
    records.sort_unstable_by_key(|record| std::cmp::Reverse(record.updated_at_ms));
    let mut retained = HashMap::new();
    for record in records {
        if record.updated_at_ms >= retained_after_ms && retained.len() < MAX_EXPORT_HISTORY_JOBS {
            retained.insert(record.job.job_id.clone(), record);
        } else {
            if export_storage::owned(catalog, &record.artifact_id)? {
                export_storage::retire(catalog, &record.artifact_id)?;
            }
            if !export_storage::owned(catalog, &record.artifact_id)? {
                cleanup_export_attempt_directory(
                    export_root,
                    &record.job.job_id,
                    &record.artifact_id,
                )?;
            }
        }
    }
    Ok(retained)
}

fn persist_export_jobs(
    history_path: &Path,
    jobs: &HashMap<String, ExportJobRecord>,
) -> anyhow::Result<()> {
    config::write_private_file_atomically(history_path, &export_history_bytes(jobs)?)?;
    Ok(())
}

fn export_history_bytes(jobs: &HashMap<String, ExportJobRecord>) -> anyhow::Result<Vec<u8>> {
    let mut records = jobs.values().collect::<Vec<_>>();
    records.sort_unstable_by(|left, right| left.job.job_id.cmp(&right.job.job_id));
    let history = PersistedExportHistory {
        version: EXPORT_HISTORY_VERSION,
        jobs: records
            .into_iter()
            .map(PersistedExportJobRecord::from_record)
            .collect(),
    };
    Ok(serde_json::to_vec(&history)?)
}

#[derive(Clone)]
pub struct ServerState {
    host: String,
    port: u16,
    site_timezone: Option<String>,
    access_key: Arc<RwLock<AccessKey>>,
    access_manager: AccessManager,
    authentication: Arc<Mutex<authentication::Registry>>,
    sharing: Arc<sharing::Runtime>,
    guest_review: Arc<guest_review::Registry>,
    oidc_cache: Arc<Mutex<crate::access::oidc::Cache>>,
    oidc_issuer_budgets: crate::access::oidc::IssuerBudgets,
    privacy: Arc<PrivacyRegistry>,
    runtime_profiles: Arc<RwLock<crate::profiles::ProfileRegistry>>,
    runtime_profile_status: Arc<RwLock<crate::profiles::RuntimeProfileStatus>>,
    profile_application: Arc<Mutex<state_store::profiles::ProfileApplicationQueue>>,
    runtime_profile_drafts: Arc<Mutex<state_store::profiles::RuntimeProfileDrafts>>,
    profile_generation_cache: Arc<state_store::profiles::observed::GenerationCache>,
    privacy_sources: Arc<RwLock<BTreeMap<String, PrivacySource>>>,
    privacy_epochs: Arc<Mutex<HashMap<IpAddr, u64>>>,
    privacy_override_states: Arc<Mutex<HashMap<IpAddr, bool>>>,
    access_metrics: Arc<AccessMetrics>,
    network_access: NetworkAccessPolicy,
    require_secure_remote: bool,
    api_session_policy: ApiSessionPolicy,
    allowed_origins: Arc<HashSet<String>>,
    direct_card_origins_cache: Arc<Mutex<DirectCardOriginsCache>>,
    api_session_owners: Arc<Mutex<HashMap<SessionId, ApiSessionRecord>>>,
    session_recovery: Arc<session_recovery::Directory>,
    log_streams: Arc<Mutex<HashMap<SessionId, logging::ActiveLogStream>>>,
    stored_media_cursors: Arc<Mutex<HashMap<(SessionId, String), StoredMediaCursor>>>,
    stored_keyframe_formats: Arc<Mutex<StoredKeyframeFormatCache>>,
    recorded_audio_workers: Arc<AtomicUsize>,
    frame_step_workers: Arc<AtomicUsize>,
    timelapse: Arc<timelapse::Registry>,
    stored_media_cursor_reservations: Arc<Mutex<HashMap<(SessionId, String), uuid::Uuid>>>,
    ptz_owners: Arc<Mutex<HashMap<String, camera_control::Owner>>>,
    ptz_timers: Arc<Mutex<HashMap<String, camera_control::PtzTimerSlot>>>,
    export_jobs: Arc<Mutex<HashMap<String, ExportJobRecord>>>,
    maintenance_active: Arc<AtomicBool>,
    maintenance_reconciliation: Arc<recording_maintenance::reconciliation::Registry>,
    volume_previews: Arc<storage_volumes::management::Registry>,
    export_history_path: Option<Arc<PathBuf>>,
    export_history_error: Option<Arc<str>>,
    event_search_tasks: EventSearchTasks,
    event_publications: event_publication::Registry,
    event_rate_limit: Arc<event_rate_limit::Registry>,
    event_subscriptions: event_subscription::Registry,
    worker_metrics: Arc<worker_metrics::Registry>,
    talkback: talkback::Registry,
    event_page_token_key: Arc<[u8; 32]>,
    camera_discovery_tasks: camera_discovery::Registry,
    camera_metadata: Arc<camera_metadata::Queue>,
    camera_snapshots: Arc<camera_snapshot::CameraSnapshotCache>,
    configuration_plans: configuration::Registry,
    state_store: Arc<Mutex<state_store::Registry>>,
    durable_state_store: Option<Arc<Mutex<state_store_durable::DurableStore>>>,
    state_store_watches: Arc<state_store_watch::WatchRegistry>,
    state_store_generic_enabled: bool,
    cameras: Arc<RwLock<Vec<CameraEntry>>>,
    sleep_when_idle_ips: Arc<HashSet<IpAddr>>,
    events: Option<EventStore>,
    recording_demand: RecordingDemand,
    recording_health: RecordingHealthRegistry,
    storage_handle: Option<crate::storage::StorageHandle>,
    battery_wake: Option<BatteryWakeHandle>,
    config: SanitizedConfig,
    manufacturer_overrides: Arc<Mutex<HashMap<String, String>>>,
    camera_config_path: Option<PathBuf>,
    config_update: Arc<Mutex<()>>,
    restart_control: Option<RestartControl>,
    camera_runtime: Option<KeepPeekControl>,
    webrtc: WebRtc,
    health: HealthRegistry,
    system: Arc<Mutex<SystemMonitor>>,
    storage_config: StorageConfig,
    camera_database: Option<Arc<CameraDatabase>>,
    baichuan_port: u16,
    catalog: Option<RecordingCatalogHandle>,
    backup_manager: Option<Arc<BackupManager>>,
    logging: Option<LoggingService>,
    mcp: mcp::Runtime,
    reporting: reporting::Runtime,
    analytics: analytics::Runtime,
    usage_reporting: usage_reporting::Runtime,
    notifications: Option<NotificationHandle>,
    cloud_notifications: Option<crate::notifications::cloud::CloudSignalRuntime>,
    remote_relay: Option<crate::relay::RemoteRelayHandle>,
    event_forwarder: Option<EventForwarderHandle>,
    supervisor_runtime: supervisor_updates::SupervisorRuntime,
    capabilities_revision: Arc<AtomicU64>,
    homekit: Option<HomeKitHandle>,
    started_at: Instant,
}

impl ServerState {
    pub(super) fn bump_capabilities_revision(&self) {
        self.capabilities_revision.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn mcp_enabled(&self) -> bool {
        self.mcp.enabled()
    }

    #[cfg(test)]
    pub(crate) fn with_mcp_config(mut self, mcp: crate::config::mcp::McpConfig) -> Self {
        self.mcp = mcp::Runtime::new(mcp, crate::config::Secrets::default());
        self
    }

    #[cfg(test)]
    fn with_camera_debug_service(
        mut self,
        service: Arc<dyn mcp_camera_debug::CameraDebugService>,
    ) -> Self {
        self.mcp = self.mcp.with_camera_debug_service(service);
        self
    }

    pub(crate) fn privacy_registry(&self) -> Arc<PrivacyRegistry> {
        self.privacy.clone()
    }

    pub(crate) const fn access_manager(&self) -> &AccessManager {
        &self.access_manager
    }

    pub(crate) fn register_relayed_session_owner(
        &self,
        session_id: SessionId,
        credential: crate::access::AuthenticatedCredential,
    ) {
        let now_at = Instant::now();
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let absolute_timeout_ms =
            i64::try_from(self.api_session_policy.absolute_timeout.as_millis()).unwrap_or(i64::MAX);
        let principal = ApiPrincipal::credential(credential);
        let absolute_expires_at_ms = now_ms
            .saturating_add(absolute_timeout_ms)
            .min(principal.credential_expires_at_ms.unwrap_or(i64::MAX));
        let classification = ClientClassification {
            peer_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            effective_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            local: false,
            reason: ClientClassificationReason::RelayRemote,
        };
        let record = ApiSessionRecord {
            lifecycle: Arc::default(),
            principal,
            classification,
            created_at_ms: now_ms,
            last_activity_at_ms: now_ms,
            absolute_expires_at_ms,
            last_activity: now_at,
        };
        self.api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session_id, record);
    }

    pub(crate) fn reload_privacy_from_configuration(
        &self,
        root: &toml::Table,
    ) -> anyhow::Result<()> {
        if let Some(path) = self.camera_config_path.as_deref() {
            sharing::refresh_sources(self, path)
                .map_err(|_| anyhow::anyhow!("sharing source refresh failed"))?;
        }
        let privacy: crate::config::PrivacyConfig = root
            .get("privacy")
            .cloned()
            .map(toml::Value::try_into)
            .transpose()?
            .unwrap_or_default();
        let mut schedules = privacy.cameras.clone();
        let mut sources = privacy
            .cameras
            .keys()
            .map(|camera_id| (camera_id.clone(), PrivacySource::Camera))
            .collect::<BTreeMap<_, _>>();
        for camera in self.camera_entries() {
            if let Some(schedule) = privacy.schedule_for(&camera.info.id, &camera.info.ip) {
                let source = if privacy.cameras.contains_key(&camera.info.id)
                    || privacy.cameras.contains_key(&camera.info.ip)
                {
                    PrivacySource::Camera
                } else {
                    PrivacySource::Default
                };
                sources.insert(camera.info.id.clone(), source);
                schedules.insert(camera.info.id, schedule.clone());
            }
        }
        self.privacy.replace_schedules(schedules)?;
        *self
            .privacy_sources
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = sources;
        let now = chrono::Utc::now();
        for camera in self.camera_entries() {
            if !matches!(self.privacy.decision(&camera.info.id, now), Ok((false, _)))
                || !matches!(self.privacy.decision(&camera.info.ip, now), Ok((false, _)))
            {
                self.camera_snapshots.evict(&camera.info.id);
            }
        }
        Ok(())
    }

    fn is_reolink_battery_capable(entry: &CameraEntry) -> bool {
        crate::keeppeek::is_reolink_battery_sleep_eligible(
            &entry.configuration,
            entry.runtime_camera.as_ref(),
        )
    }

    pub fn new(
        config: &Config,
        camera_configs: &HashMap<String, Vec<CameraConfig>>,
        cameras: &HashMap<IpAddr, Camera>,
        storage: &StorageConfig,
        recording_demand: RecordingDemand,
        webrtc: WebRtc,
    ) -> Self {
        let (mut entries, manufacturer_overrides) =
            configured_camera_entries(camera_configs, cameras);
        let sleep_ips = config
            .camera_ingest
            .as_ref()
            .map(|ingest| {
                ingest
                    .sources
                    .iter()
                    .filter(|source| source.sleep_when_idle)
                    .map(|source| source.ip)
                    .collect::<HashSet<_>>()
            })
            .unwrap_or_default();
        for entry in &mut entries {
            if sleep_ips.contains(&entry.configuration.ip)
                && Self::is_reolink_battery_capable(entry)
            {
                entry.sleep_when_idle = true;
            }
        }
        let camera_count = entries.len();
        let sanitized_config = sanitized_config(config, storage, camera_count, &entries);
        let access_manager = initial_access_manager(config);
        let export_history_path = export_history_path(storage);
        let export_jobs = HashMap::new();
        let mut privacy_schedules = config.privacy.cameras.clone();
        let mut privacy_sources = config
            .privacy
            .cameras
            .keys()
            .map(|camera_id| (camera_id.clone(), PrivacySource::Camera))
            .collect::<BTreeMap<_, _>>();
        for camera in &entries {
            webrtc.configure_live_audio(camera.configuration.ip, camera.configuration.live_audio);
            if let Some(schedule) = config
                .privacy
                .schedule_for(&camera.info.id, &camera.info.ip)
            {
                let source = if config.privacy.cameras.contains_key(&camera.info.id)
                    || config.privacy.cameras.contains_key(&camera.info.ip)
                {
                    PrivacySource::Camera
                } else {
                    PrivacySource::Default
                };
                privacy_sources.insert(camera.info.id.clone(), source);
                privacy_schedules.insert(camera.info.id.clone(), schedule.clone());
            }
        }
        let privacy = PrivacyRegistry::new(privacy_schedules)
            .expect("privacy configuration must be validated before server startup");
        let privacy = Arc::new(privacy);
        let profile_camera_ids = crate::keeppeek::CameraProfileIds::new(
            config
                .camera_profile_identities()
                .expect("camera profile identities must be validated before startup"),
        )
        .expect("camera profile identities must be unique before startup");
        privacy
            .replace_profile_overrides(
                profile_camera_ids.privacy_overrides(&config.runtime_profiles),
            )
            .expect("profile privacy configuration must be bounded before startup");
        webrtc.set_privacy_registry(privacy.clone());
        for camera in &entries {
            if let Ok(camera_ip) = camera.info.ip.parse::<IpAddr>() {
                privacy.set_alias(camera_ip.to_string(), camera.info.id.clone());
            }
        }

        Self {
            host: config.host.clone(),
            port: config.port,
            site_timezone: config.server.site_timezone.clone(),
            access_key: Arc::new(RwLock::new(config.access_key)),
            access_manager,
            authentication: Arc::new(Mutex::new(authentication::Registry::new(
                config,
                initial_session_policy(config),
            ))),
            sharing: Arc::new(sharing::Runtime::new(config)),
            guest_review: Arc::new(guest_review::Registry::default()),
            oidc_cache: Arc::new(Mutex::new(crate::access::oidc::Cache::default())),
            oidc_issuer_budgets: crate::access::oidc::IssuerBudgets::default(),
            privacy,
            runtime_profiles: Arc::new(RwLock::new(config.runtime_profiles.clone())),
            runtime_profile_status: Arc::new(RwLock::new(crate::profiles::RuntimeProfileStatus {
                revision: config.runtime_profiles.revision,
                active_profile_id: config.runtime_profiles.active_profile_id.clone(),
                definition_revision: config.runtime_profiles.active_definition_revision(),
                cameras: BTreeMap::new(),
            })),
            profile_generation_cache: Arc::default(),
            runtime_profile_drafts: Arc::new(Mutex::new(
                state_store::profiles::RuntimeProfileDrafts::default(),
            )),
            profile_application: Arc::default(),
            privacy_sources: Arc::new(RwLock::new(privacy_sources)),
            privacy_epochs: Arc::new(Mutex::new(HashMap::new())),
            privacy_override_states: Arc::new(Mutex::new(HashMap::new())),
            access_metrics: Arc::new(AccessMetrics::default()),
            network_access: NetworkAccessPolicy::new(
                config.access.local_networks.clone(),
                config.access.trusted_proxies.clone(),
            ),
            require_secure_remote: config.access.require_secure_remote,
            api_session_policy: initial_session_policy(config),
            allowed_origins: Arc::new(config.direct_card.allowed_origins.iter().cloned().collect()),
            direct_card_origins_cache: Arc::new(Mutex::new(DirectCardOriginsCache::default())),
            api_session_owners: Arc::new(Mutex::new(HashMap::new())),
            session_recovery: Arc::default(),
            log_streams: Arc::new(Mutex::new(HashMap::new())),
            stored_media_cursors: Arc::new(Mutex::new(HashMap::new())),
            stored_keyframe_formats: Arc::new(Mutex::new(StoredKeyframeFormatCache::default())),
            recorded_audio_workers: Arc::new(AtomicUsize::new(0)),
            frame_step_workers: Arc::new(AtomicUsize::new(0)),
            timelapse: Arc::new(timelapse::Registry::default()),
            stored_media_cursor_reservations: Arc::new(Mutex::new(HashMap::new())),
            ptz_owners: Arc::new(Mutex::new(HashMap::new())),
            ptz_timers: Arc::new(Mutex::new(HashMap::new())),
            export_jobs: Arc::new(Mutex::new(export_jobs)),
            maintenance_active: Arc::new(AtomicBool::new(false)),
            maintenance_reconciliation: Arc::new(
                recording_maintenance::reconciliation::Registry::default(),
            ),
            volume_previews: Arc::new(storage_volumes::management::Registry::default()),
            export_history_path: Some(Arc::new(export_history_path)),
            export_history_error: None,
            event_search_tasks: Arc::new(Mutex::new(HashMap::new())),
            event_publications: event_publication::Registry::default(),
            event_rate_limit: Arc::new(event_rate_limit::Registry::default()),
            event_subscriptions: event_subscription::Registry::default(),
            worker_metrics: Arc::new(worker_metrics::Registry::default()),
            talkback: talkback::Registry::default(),
            event_page_token_key: Arc::new(rand::random()),
            camera_discovery_tasks: camera_discovery::Registry::default(),
            camera_metadata: Arc::new(camera_metadata::Queue::default()),
            camera_snapshots: Arc::new(camera_snapshot::CameraSnapshotCache::default()),
            configuration_plans: configuration::Registry::default(),
            state_store: Arc::new(Mutex::new(state_store::Registry::default())),
            durable_state_store: None,
            state_store_watches: Arc::new(state_store_watch::WatchRegistry::default()),
            state_store_generic_enabled: false,
            cameras: Arc::new(RwLock::new(entries)),
            sleep_when_idle_ips: Arc::new(sleep_ips),
            events: None,
            recording_demand,
            recording_health: RecordingHealthRegistry::default(),
            storage_handle: None,
            battery_wake: None,
            config: sanitized_config,
            manufacturer_overrides: Arc::new(Mutex::new(manufacturer_overrides)),
            camera_config_path: None,
            config_update: Arc::new(Mutex::new(())),
            restart_control: None,
            camera_runtime: None,
            webrtc,
            health: HealthRegistry::new(),
            system: Arc::new(Mutex::new(SystemMonitor::new())),
            storage_config: storage.clone(),
            camera_database: None,
            baichuan_port: crate::cameras::BAICHUAN_PORT,
            catalog: None,
            backup_manager: None,
            logging: None,
            mcp: mcp::Runtime::new(config.mcp.clone(), config.secrets_snapshot.clone()),
            reporting: reporting::Runtime::new(config.reporting.clone()),
            analytics: analytics::Runtime::new(config.analytics.clone()),
            usage_reporting: usage_reporting::Runtime::new(config.usage_reporting.clone()),
            notifications: None,
            cloud_notifications: None,
            remote_relay: None,
            event_forwarder: None,
            supervisor_runtime: supervisor_updates::SupervisorRuntime::from_env_and_config(
                &config.updates,
            ),
            capabilities_revision: Arc::new(AtomicU64::new(2)),
            homekit: None,
            started_at: Instant::now(),
        }
    }

    pub(crate) fn open_guest_store(&self) {
        if self.sharing.open(&self.storage_config).is_err() {
            tracing::warn!("guest review store unavailable; guest access stays disabled");
        }
    }

    pub(crate) fn start_usage_reporting_if_enabled(&self, router_tx: &FacadeSender<RouterMessage>) {
        self.usage_reporting
            .ensure_scheduler_if_enabled(self, router_tx);
    }

    pub(crate) fn open_state_store(&mut self) {
        let path = self.storage_config.long_term_path.join("state-store.db");
        let now = unix_time_ms();
        let durable = match state_store_durable::DurableStore::open(&path, now) {
            Ok(durable) => durable,
            Err(error) => {
                tracing::warn!(%error, "state-store database unavailable; generic dispatch stays disabled");
                return;
            }
        };
        let namespaces = match durable.export(now) {
            Ok(namespaces) => namespaces,
            Err(error) => {
                tracing::warn!(
                    ?error,
                    "state-store restore failed; generic dispatch stays disabled"
                );
                return;
            }
        };
        {
            let mut registry = self
                .state_store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for export in namespaces {
                registry.import_namespace(export.namespace, export.revision, export.entries);
            }
        }
        self.durable_state_store = Some(Arc::new(Mutex::new(durable)));
        self.state_store_generic_enabled = true;
    }

    fn empty() -> Self {
        let config = Config::default();
        let storage = StorageConfig {
            long_term_path: std::env::temp_dir().join(format!(
                "keeppeek-test-export-history-{}",
                rand::random::<u64>()
            )),
            ..StorageConfig::default()
        };
        let mut state = Self::new(
            &config,
            &HashMap::new(),
            &HashMap::new(),
            &storage,
            RecordingDemand::new(TEST_RECORDING_DEMAND_GRACE),
            WebRtc::new(),
        );
        let _ = std::fs::remove_dir_all(&storage.long_term_path);
        state.export_history_path = None;
        state.supervisor_runtime =
            supervisor_updates::SupervisorRuntime::standalone(&config.updates);
        state
    }

    #[doc(hidden)]
    pub fn for_test() -> Self {
        Self::empty()
    }

    fn camera_entries(&self) -> Vec<CameraEntry> {
        self.cameras
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn enforce_privacy_transitions(&self) {
        let now = chrono::Utc::now();
        for camera in self.camera_entries() {
            let Ok(camera_ip) = camera.info.ip.parse::<IpAddr>() else {
                continue;
            };
            let Ok((active, epoch)) = self.privacy.decision(&camera.info.id, now) else {
                self.camera_snapshots.evict(&camera.info.id);
                self.webrtc.live().reset_camera(camera_ip);
                let first_failure = self
                    .privacy_epochs
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(camera_ip, u64::MAX)
                    .is_none_or(|previous| previous != u64::MAX);
                if first_failure {
                    record_access_audit(
                        self,
                        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                        None,
                        Some(AccessRole::Administrator),
                        "privacy_policy_evaluation",
                        Some(&camera.info.id),
                        "failed_closed",
                        ClientClassificationReason::DirectLocal,
                    );
                }
                continue;
            };
            let previous_epoch = self
                .privacy_epochs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(camera_ip, epoch);
            let changed = previous_epoch.is_none_or(|previous| previous != epoch);
            let schedule = self.privacy.schedule(&camera.info.id);
            let override_active = privacy_override_active(schedule.as_ref(), now);
            let previous_override_active = self
                .privacy_override_states
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(camera_ip, override_active);
            let override_changed =
                previous_override_active.is_none_or(|previous| previous != override_active);
            if changed && (previous_epoch.is_some() || active) {
                let override_transition = override_changed.then(|| {
                    if override_active {
                        ("privacy_override_applied", "override_active")
                    } else if schedule
                        .as_ref()
                        .is_some_and(|schedule| schedule.temporary_override.is_some())
                    {
                        ("privacy_override_expired", "override_expired")
                    } else {
                        ("privacy_override_cancelled", "administrator_cancelled")
                    }
                });
                record_access_audit(
                    self,
                    i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                    None,
                    Some(AccessRole::Administrator),
                    override_transition.map_or(
                        if active {
                            "privacy_activated"
                        } else {
                            "privacy_deactivated"
                        },
                        |(action, _)| action,
                    ),
                    Some(&camera.info.id),
                    override_transition.map_or(
                        if active {
                            "policy_disabled"
                        } else {
                            "policy_enabled"
                        },
                        |(_, reason)| reason,
                    ),
                    ClientClassificationReason::DirectLocal,
                );
                self.webrtc.refresh_camera_capabilities(&camera.info.id);
            }
            if active {
                self.camera_snapshots.evict(&camera.info.id);
                if changed {
                    camera_control::sync_tapo_privacy_mask(&camera, true);
                    self.webrtc.live().reset_camera(camera_ip);
                }
                cancel_privacy_exports(self, &camera.info.id);
                if changed
                    && schedule
                        .as_ref()
                        .is_some_and(|schedule| !schedule.keep_camera_connected)
                    && let Some(runtime) = &self.camera_runtime
                    && let Err(error) = self.update_scheduled_camera(&camera.info.id, true, runtime)
                {
                    tracing::warn!(%camera_ip, %error, "privacy could not stop camera ingress");
                    record_access_audit(
                        self,
                        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                        None,
                        Some(AccessRole::Administrator),
                        "privacy_camera_stop_failed",
                        Some(&camera.info.id),
                        "policy_active",
                        ClientClassificationReason::DirectLocal,
                    );
                }
                if !camera_control::stop_for_privacy(self, &camera.info.id) && changed {
                    record_access_audit(
                        self,
                        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                        None,
                        Some(AccessRole::Administrator),
                        "privacy_ptz_stop_failed",
                        Some(&camera.info.id),
                        "policy_active",
                        ClientClassificationReason::DirectLocal,
                    );
                }
            } else if changed && previous_epoch.is_some() {
                camera_control::sync_tapo_privacy_mask(&camera, false);
                if schedule
                    .as_ref()
                    .is_some_and(|schedule| !schedule.keep_camera_connected)
                    && let Some(runtime) = &self.camera_runtime
                    && let Err(error) =
                        self.update_scheduled_camera(&camera.info.id, false, runtime)
                {
                    tracing::warn!(%camera_ip, %error, "privacy could not restart camera ingress");
                    record_access_audit(
                        self,
                        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                        None,
                        Some(AccessRole::Administrator),
                        "privacy_camera_start_failed",
                        Some(&camera.info.id),
                        "policy_inactive",
                        ClientClassificationReason::DirectLocal,
                    );
                }
            }
        }
    }

    fn update_scheduled_camera(
        &self,
        id: &str,
        stop: bool,
        runtime: &KeepPeekControl,
    ) -> anyhow::Result<()> {
        if let Some(reply) = self.submit_scheduled_camera(id, stop, runtime)? {
            reply
                .recv_timeout(crate::keeppeek::CAMERA_CONTROL_TIMEOUT)
                .map_err(|error| {
                    anyhow::anyhow!("Recorder did not acknowledge the privacy transition: {error}")
                })??;
        }
        Ok(())
    }

    fn submit_scheduled_camera(
        &self,
        id: &str,
        stop: bool,
        runtime: &KeepPeekControl,
    ) -> anyhow::Result<Option<std::sync::mpsc::Receiver<anyhow::Result<()>>>> {
        let _update = self
            .config_update
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The schedule snapshot may predate a removal, credential edit or renewed deny.
        if self.privacy.decision(id, chrono::Utc::now())?.0 != stop {
            return Ok(None);
        }
        let Some(entry) = self.camera(id) else {
            return Ok(None);
        };
        if stop {
            return runtime
                .submit_privacy_stop(entry.configuration.ip)
                .map(Some);
        }
        entry
            .runtime_camera
            .map(|camera| runtime.submit_start_camera(camera))
            .transpose()
    }

    fn camera(&self, id: &str) -> Option<CameraEntry> {
        self.cameras
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .find(|camera| camera.info.id == id)
            .cloned()
    }

    fn upsert_camera(&self, mut entry: CameraEntry) {
        let inventory = self.state_store_watches.lock_profile_views();
        let source_ip = entry.configuration.ip;
        let battery_capable = Self::is_reolink_battery_capable(&entry);
        if battery_capable && self.sleep_when_idle_ips.contains(&source_ip) {
            entry.sleep_when_idle = true;
        }
        let mut cameras = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.webrtc
            .configure_live_audio(source_ip, entry.configuration.live_audio);
        let changed_groups;
        let volume_groups;
        if let Some(existing) = cameras
            .iter_mut()
            .find(|camera| camera.info.id == entry.info.id)
        {
            if !Arc::ptr_eq(&existing.control_revision, &entry.control_revision) {
                self.talkback.retire_source(&existing.info.id, &self.webrtc);
            }
            if battery_capable && existing.sleep_when_idle {
                entry.sleep_when_idle = true;
            }
            if entry.groups.is_empty() {
                entry.groups.clone_from(&existing.groups);
            }
            volume_groups = entry.groups.clone();
            changed_groups = if entry.groups == existing.groups {
                Vec::new()
            } else {
                entry
                    .groups
                    .iter()
                    .chain(&existing.groups)
                    .cloned()
                    .collect()
            };
            *existing = entry;
        } else {
            volume_groups = entry.groups.clone();
            changed_groups = entry.groups.clone();
            cameras.push(entry);
        }
        if let Err(error) = self.update_volume_groups(source_ip, Some(volume_groups)) {
            tracing::error!(ip = %source_ip, %error, "named recording group registry is unavailable; recording remains fail-closed");
        }
        cameras.sort_unstable_by(|left, right| left.info.id.cmp(&right.info.id));
        drop(cameras);
        drop(inventory);
        sync_event_forwarder_cameras(self);
        if !changed_groups.is_empty() {
            camera_access::invalidate_group_sessions(self, &changed_groups);
        }
    }

    fn update_volume_groups(&self, ip: IpAddr, groups: Option<Vec<String>>) -> anyhow::Result<()> {
        let mut registry = self
            .storage_config
            .volume_groups
            .write()
            .map_err(|_| anyhow::anyhow!("volume group registry unavailable"))?;
        if let Some(groups) = groups {
            registry.insert(ip.to_string(), groups);
        } else {
            registry.remove(&ip.to_string());
        }
        Ok(())
    }

    fn camera_info(&self, camera: &CameraEntry) -> CameraInfo {
        let mut info = camera.info.clone();
        let talkback = camera_metadata::evaluate_camera_talkback(camera);
        info.capabilities.two_way_audio = camera.speaker_available();
        info.capabilities.talkback_duplex = talkback.duplex;
        debug_assert_eq!(
            info.capabilities.two_way_audio,
            talkback.status == crate::cameras::TalkbackStatus::Supported
        );
        info.capabilities.talkback = talkback;
        if let Ok(ip) = info.ip.parse() {
            if !self.webrtc.live_audio_sources(ip).is_empty() {
                info.capabilities.audio = true;
            }
            if let Some(evidence) = self.health.events.snapshot(ip) {
                info.capabilities.events |= evidence.pull_capable
                    || evidence.metadata_available
                    || !evidence.kinds.is_empty();
                info.capabilities.analytics |= evidence.kinds.iter().any(|kind| {
                    !matches!(
                        kind.as_str(),
                        "motion" | "tamper" | "digital_input" | "audio_detected" | "video_loss"
                    )
                });
            }
        }
        if camera.sleep_when_idle {
            info.capabilities.events = true;
        }
        if camera.configuration.events.mode == crate::cameras::events::EventMode::Disabled
            || !self.health.events.enabled(camera.configuration.ip)
        {
            info.capabilities.events = false;
            info.capabilities.analytics = false;
        }
        let manufacturer_override = self
            .manufacturer_overrides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&camera.info.id)
            .cloned();
        info.manufacturer = manufacturer_override.or_else(|| camera.reported_manufacturer.clone());
        info
    }

    pub(super) fn camera_is_sleep_when_idle(&self, ip: IpAddr) -> bool {
        self.camera_entries()
            .into_iter()
            .any(|camera| camera.configuration.ip == ip && camera.sleep_when_idle)
    }

    pub(super) fn shutdown_token(&self) -> Option<&Shutdown> {
        self.restart_control
            .as_ref()
            .map(|control| &control.shutdown)
    }

    pub(super) fn active_snapshot_session_camera_access(&self) -> Vec<crate::access::CameraAccess> {
        let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
        let principals = {
            let owners = self
                .api_session_owners
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            owners
                .values()
                .filter(|session| {
                    now_ms < session.absolute_expires_at_ms
                        && !session
                            .lifecycle
                            .closed
                            .load(std::sync::atomic::Ordering::Acquire)
                        && session.last_activity.elapsed() < self.api_session_policy.idle_timeout
                        && session.principal.role.permits(AccessRole::User)
                })
                .map(|session| session.principal.clone())
                .collect::<Vec<_>>()
        };
        principals
            .into_iter()
            .filter_map(|principal| camera_access::for_principal(self, &principal).ok())
            .collect()
    }

    pub(crate) fn enrich_camera_metadata_in_background(&self, configs: Vec<CameraConfig>) {
        camera_metadata::enqueue(self, configs);
    }

    fn activate_camera_entry(&self, entry: CameraEntry) {
        let config = entry.configuration.clone();
        self.upsert_camera(entry);
        self.publish_runtime_profile_status();
        self.enrich_camera_metadata_in_background(vec![config]);
    }

    #[cfg(test)]
    fn apply_camera_metadata(
        &self,
        previous: &CameraEntry,
        probe: &crate::cameras::ProbedOnvifCamera,
    ) {
        let identified = crate::cameras::identify::IdentifiedCamera::from_onvif_probe(probe);
        self.apply_identified_camera(previous, &identified);
    }

    pub(in crate::server) fn apply_identified_camera(
        &self,
        previous: &CameraEntry,
        identified: &crate::cameras::identify::IdentifiedCamera,
    ) {
        let mut clues = identified.clues.clone();
        if let Some(name) = previous.configuration.display_name() {
            clues.push(name.to_owned());
        }
        let manufacturer_hint = previous
            .configuration
            .manufacturer_override()
            .or(identified.device.manufacturer.as_deref())
            .or(previous.reported_manufacturer.as_deref());
        let model_hint = identified
            .device
            .model
            .as_deref()
            .or(previous.info.model.as_deref());
        let catalog_match = self.camera_database.as_ref().and_then(|database| {
            database.match_for_enrichment(manufacturer_hint, model_hint, &clues)
        });
        let profiles = profile_summaries(&identified.profiles);
        let mut cameras = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = cameras
            .iter_mut()
            .find(|camera| camera.info.id == previous.info.id)
        else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision) {
            return;
        }
        apply_identified_fields_locked(camera, identified, catalog_match.as_ref(), profiles);
        self.record_identified_events(camera.configuration.ip, identified);
        drop(cameras);
        self.webrtc.refresh_camera_capabilities(&previous.info.id);
        sync_event_forwarder_cameras(self);
    }

    fn record_identified_events(
        &self,
        ip: IpAddr,
        identified: &crate::cameras::identify::IdentifiedCamera,
    ) {
        if let Some(service) = &identified.event_service {
            self.health.events.record_service(ip, service);
        }
        for profile in &identified.profiles {
            self.health
                .events
                .record_snapshot(ip, profile.snapshot_uri.as_deref());
            if profile
                .video
                .as_ref()
                .is_some_and(|v| v.encoding == crate::cameras::VideoEncoding::JPEG)
            {
                self.health
                    .events
                    .record_rtsp_jpeg(ip, profile.stream_uri.as_deref());
            }
        }
    }

    fn apply_reolink_profiles(&self, previous: &CameraEntry, profiles: &[MediaProfile]) {
        let mut summaries = profile_summaries(profiles);
        let mut cameras = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = cameras
            .iter_mut()
            .find(|camera| camera.info.id == previous.info.id)
        else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision)
            || summaries.is_empty()
        {
            return;
        }
        for summary in &mut summaries {
            if summary.audio.is_none()
                && let Some(existing) = camera
                    .info
                    .profiles
                    .iter()
                    .find(|existing| existing.stream == summary.stream)
            {
                summary.audio.clone_from(&existing.audio);
            }
        }
        camera.info.profiles = summaries;
    }
}

fn apply_identified_fields_locked(
    camera: &mut CameraEntry,
    identified: &crate::cameras::identify::IdentifiedCamera,
    catalog_match: Option<&crate::camera_database::CatalogCamera>,
    profiles: Vec<ProfileSummary>,
) {
    let manufacturer = catalog_match
        .map(|catalog| catalog.brand.clone())
        .or_else(|| identified.device.manufacturer.clone());
    if let Some(manufacturer) = manufacturer {
        camera.reported_manufacturer = Some(manufacturer.clone());
        camera.info.manufacturer = Some(manufacturer);
    }
    if let Some(model) = resolve_model_name(identified.device.model.as_deref(), catalog_match) {
        camera.info.model = Some(model);
    }
    fill_missing_text(
        &mut camera.info.firmware_version,
        identified.device.firmware_version.as_deref(),
    );
    fill_missing_text(
        &mut camera.info.serial_number,
        identified.device.serial_number.as_deref(),
    );
    let hardware_fallback =
        catalog_match.and_then(crate::camera_database::CatalogCamera::hardware_fallback);
    fill_missing_text(
        &mut camera.info.hardware_id,
        identified
            .device
            .hardware_id
            .as_deref()
            .or(hardware_fallback.as_deref()),
    );
    fill_missing_text(&mut camera.info.hostname, identified.hostname.as_deref());
    fill_missing_text(
        &mut camera.info.mac_address,
        identified.mac_address.as_deref(),
    );
    merge_camera_ports(&mut camera.info.ports, &identified.ports, catalog_match);
    camera.info.web_url = camera_web_url(camera.configuration.ip, &camera.info.ports);
    if !profiles.is_empty() {
        camera.info.profiles = profiles;
    }
    if let Some(catalog) = catalog_match {
        enrich_profile_summaries_from_catalog(&mut camera.info.profiles, catalog);
    }
    if let Some(ptz) = &identified.ptz {
        apply_identified_ptz_locked(camera, ptz);
    }
}

fn apply_identified_ptz_locked(camera: &mut CameraEntry, ptz: &crate::cameras::PtzInfo) {
    camera.info.capabilities.ptz = true;
    let Some(runtime) = &mut camera.runtime_camera else {
        camera.runtime_camera = Some(camera_control::minimal_runtime_camera(camera, ptz.clone()));
        return;
    };
    runtime.capabilities.ptz = true;
    if let Some(existing) = &mut runtime.ptz {
        existing.continuous_move |= ptz.continuous_move;
        existing.absolute_move |= ptz.absolute_move;
        existing.relative_move |= ptz.relative_move;
        if existing.onvif.is_none() {
            existing.onvif.clone_from(&ptz.onvif);
        }
        if existing.presets.is_empty() && !ptz.presets.is_empty() {
            existing.presets.clone_from(&ptz.presets);
        }
    } else {
        runtime.ptz = Some(ptz.clone());
    }
}

fn resolve_model_name(
    discovered_model: Option<&str>,
    catalog: Option<&crate::camera_database::CatalogCamera>,
) -> Option<String> {
    let clean = discovered_model.and_then(crate::cameras::clean_identity_text);
    match (clean, catalog) {
        (Some(raw), Some(cat)) => {
            let norm_raw = normalize_catalog_token(&raw);
            let norm_cat = normalize_catalog_token(&cat.model);
            if !norm_raw.is_empty() && norm_cat != norm_raw && norm_cat.contains(&norm_raw) {
                Some(cat.model.clone())
            } else {
                Some(raw)
            }
        }
        (Some(raw), None) => Some(raw),
        (None, Some(cat)) => Some(cat.model.clone()),
        (None, None) => None,
    }
}

fn normalize_catalog_token(value: &str) -> String {
    value
        .chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn fill_missing_text(slot: &mut Option<String>, candidate: Option<&str>) {
    if slot.is_some() {
        return;
    }
    if let Some(clean) = candidate.and_then(crate::cameras::clean_identity_text) {
        *slot = Some(clean);
    }
}

fn merge_camera_ports(
    dst: &mut CameraPorts,
    src: &CameraPorts,
    catalog: Option<&crate::camera_database::CatalogCamera>,
) {
    dst.http = dst.http.or(src.http);
    dst.https = dst.https.or(src.https);
    dst.rtsp = dst.rtsp.or(src.rtsp);
    dst.onvif = dst.onvif.or(src.onvif);
    if let Some(cat) = catalog {
        if dst.onvif.is_none() {
            dst.onvif = cat.effective_onvif_port();
        }
        if dst.rtsp.is_none() {
            dst.rtsp = cat.template_rtsp_port();
        }
    }
}

fn enrich_profile_summaries_from_catalog(
    profiles: &mut [ProfileSummary],
    catalog: &crate::camera_database::CatalogCamera,
) {
    let fallback_codec = catalog
        .codecs
        .first()
        .map(|codec| normalize_catalog_codec(codec));
    let main_resolution = catalog
        .max_width
        .zip(catalog.max_height)
        .map(|(w, h)| format!("{w}x{h}"));
    for profile in profiles {
        let cat_stream = catalog
            .streams
            .iter()
            .find(|stream| stream.name.eq_ignore_ascii_case(&profile.stream));
        if profile.encoding.is_none() {
            profile.encoding = cat_stream
                .and_then(|stream| stream.codec.as_deref())
                .map(normalize_catalog_codec)
                .or_else(|| fallback_codec.clone());
        }
        if profile.resolution.is_none() {
            profile.resolution = cat_stream
                .and_then(|stream| stream.resolution.clone())
                .or_else(|| {
                    (profile.stream == "main")
                        .then(|| main_resolution.clone())
                        .flatten()
                });
        }
        if profile.framerate.is_none() {
            profile.framerate = cat_stream.and_then(|stream| stream.fps.map(f64::from));
        }
    }
}

fn normalize_catalog_codec(codec: &str) -> String {
    let lower = codec.trim().to_ascii_lowercase();
    match lower.as_str() {
        "h.264" | "h264" | "avc" => "h264".to_owned(),
        "h.265" | "h265" | "hevc" => "h265".to_owned(),
        "mjpeg" | "jpeg" => "jpeg".to_owned(),
        _ => lower,
    }
}

impl ServerState {
    pub fn with_camera_config_path(mut self, config_path: PathBuf) -> Self {
        let initial_signature = config_file_signature(&config_path);
        self.direct_card_origins_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .last_signature = initial_signature;
        self.camera_config_path = Some(config_path);
        self
    }

    #[cfg(test)]
    fn with_supervisor_runtime(
        mut self,
        supervisor_runtime: supervisor_updates::SupervisorRuntime,
    ) -> Self {
        self.supervisor_runtime = supervisor_runtime;
        self
    }

    pub(crate) fn with_access_manager(mut self, access_manager: AccessManager) -> Self {
        access_manager.configure_rate_limit(
            self.api_session_policy.failed_authentication_limit,
            self.api_session_policy.failed_authentication_window,
        );
        self.access_manager = access_manager;
        self
    }

    pub(crate) fn with_camera_database(mut self, camera_database: Arc<CameraDatabase>) -> Self {
        self.camera_database = Some(camera_database);
        self
    }

    #[doc(hidden)]
    pub fn with_test_camera_catalog(
        mut self,
        catalog: crate::test_support::TestCameraCatalog,
    ) -> Self {
        self.camera_database = Some(Arc::new(catalog.into_database()));
        self
    }

    #[doc(hidden)]
    pub const fn with_baichuan_port_for_test(mut self, port: u16) -> Self {
        self.baichuan_port = port;
        self
    }

    pub fn with_restart_control(mut self, shutdown: Shutdown, restart: Restart) -> Self {
        self.restart_control = Some(RestartControl {
            shutdown,
            restart,
            supervised: keeppeek_supervisor::is_supervised_process(),
        });
        self
    }

    #[doc(hidden)]
    pub fn with_supervised_restart_for_test(
        mut self,
        shutdown: Shutdown,
        restart: Restart,
    ) -> Self {
        self.restart_control = Some(RestartControl {
            shutdown,
            restart,
            supervised: true,
        });
        self
    }

    pub fn with_camera_runtime(mut self, runtime: KeepPeekControl) -> Self {
        self.runtime_profile_status = runtime.runtime_profile_status_handle();
        self.camera_runtime = Some(runtime);
        self
    }

    pub(crate) fn publish_runtime_profile_status(&self) {
        state_store::profiles::publish_status_event(self, unix_time_ms());
    }

    pub fn with_event_store(mut self, events: EventStore) -> Self {
        self.events = Some(events);
        self
    }

    pub fn with_health_registry(mut self, health: HealthRegistry) -> Self {
        self.health = health;
        self
    }

    pub fn with_recording_catalog(mut self, catalog: RecordingCatalogHandle) -> Self {
        if let Err(error) =
            catalog.set_analytics_max_rollup_rows(self.analytics.config().max_rollup_rows)
        {
            tracing::warn!(%error, "unable to apply configured analytics rollup row quota");
        }
        self.catalog = Some(catalog);
        export_storage::history::restore(&mut self);
        self
    }

    pub fn with_backup_manager(mut self, manager: BackupManager) -> Self {
        self.backup_manager = Some(Arc::new(manager));
        self
    }

    pub(crate) fn with_recording_health(mut self, health: RecordingHealthRegistry) -> Self {
        self.recording_health = health;
        self
    }

    pub(crate) fn with_storage_handle(mut self, handle: crate::storage::StorageHandle) -> Self {
        self.storage_handle = Some(handle);
        self
    }

    pub(crate) fn with_battery_wake(mut self, battery_wake: Option<BatteryWakeHandle>) -> Self {
        self.battery_wake = battery_wake;
        self
    }

    pub fn with_logging(mut self, logging: LoggingService) -> Self {
        self.logging = Some(logging);
        self
    }

    pub(crate) fn with_notifications(mut self, notifications: NotificationHandle) -> Self {
        self.notifications = Some(notifications);
        self
    }

    pub(crate) fn with_cloud_notifications(
        mut self,
        cloud_notifications: crate::notifications::cloud::CloudSignalRuntime,
    ) -> Self {
        self.cloud_notifications = Some(cloud_notifications);
        self
    }

    pub(crate) fn with_remote_relay(
        mut self,
        remote_relay: crate::relay::RemoteRelayHandle,
    ) -> Self {
        self.remote_relay = Some(remote_relay);
        self
    }

    pub(crate) fn with_configuration_update_lock(mut self, lock: Arc<Mutex<()>>) -> Self {
        self.config_update = lock;
        self
    }

    pub(crate) fn configuration_update_lock(&self) -> Arc<Mutex<()>> {
        self.config_update.clone()
    }

    pub(crate) fn with_event_forwarder(mut self, event_forwarder: EventForwarderHandle) -> Self {
        self.event_forwarder = Some(event_forwarder);
        sync_event_forwarder_cameras(&self);
        self
    }

    pub(crate) fn is_allowed_origin(&self, origin: &str) -> bool {
        let Some(config_path) = self.camera_config_path.as_deref() else {
            return self.allowed_origins.contains(origin);
        };
        let mut cache = self
            .direct_card_origins_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.refresh_if_due(config_path, &self.allowed_origins);
        cache.reloaded_origins.as_ref().map_or_else(
            || self.allowed_origins.contains(origin),
            |set| set.contains(origin),
        )
    }

    #[cfg(test)]
    pub(crate) fn reload_direct_card_origins_now(&self) {
        let Some(config_path) = self.camera_config_path.as_deref() else {
            return;
        };
        let mut cache = self
            .direct_card_origins_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.last_checked = None;
        cache.refresh_if_due(config_path, &self.allowed_origins);
    }

    pub(crate) fn with_homekit(mut self, homekit: HomeKitHandle) -> Self {
        self.homekit = Some(homekit);
        self
    }

    pub(crate) fn capture_homekit_snapshot(
        &self,
        camera_id: &str,
        max_width: u32,
        max_height: u32,
    ) -> Result<Vec<u8>, crate::homekit::connection::SnapshotError> {
        camera_snapshot::capture_camera_jpeg_for_homekit(self, camera_id, max_width, max_height)
            .map(|snapshot| snapshot.jpeg_bytes)
            .map_err(|error| {
                if error._http_status == 400 || error._http_status == 422 {
                    crate::homekit::connection::SnapshotError::InvalidRequest
                } else {
                    crate::homekit::connection::SnapshotError::Unavailable
                }
            })
    }

    pub(crate) fn capture_cloud_push_event_snapshot(
        &self,
        event_id: &str,
        camera_id: &str,
    ) -> Option<Vec<u8>> {
        camera_snapshot::capture_event_jpeg_for_cloud_push(self, event_id, camera_id)
    }
}

#[allow(clippy::too_many_arguments)]
fn record_access_audit(
    state: &ServerState,
    timestamp_ms: i64,
    principal_id: Option<&str>,
    role: Option<AccessRole>,
    action: &str,
    target_id: Option<&str>,
    result: &str,
    classification: ClientClassificationReason,
) {
    state.access_manager.record_audit(NewAccessAuditEvent {
        timestamp_ms,
        principal_id,
        role,
        action,
        target_id,
        result,
        client_classification: classification,
        profile: None,
    });
}

fn access_role_from_proto(role: i32) -> Result<AccessRole, ControlCommandError> {
    match proto::AccessRole::try_from(role) {
        Ok(proto::AccessRole::Administrator) => Ok(AccessRole::Administrator),
        Ok(proto::AccessRole::User) => Ok(AccessRole::User),
        Ok(proto::AccessRole::Unspecified) | Err(_) => Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "credential role must be Administrator or User",
        )),
    }
}

fn parse_credential_id(value: &str) -> Result<Uuid, ControlCommandError> {
    Uuid::parse_str(value).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "credential ID is invalid",
        )
    })
}

fn access_command_error(operation: &str, error: anyhow::Error) -> ControlCommandError {
    tracing::warn!(%error, %operation, "access command failed");
    ControlCommandError::new(
        proto::ErrorCode::Rejected,
        409,
        format!("unable to {operation}: {error}"),
    )
}

fn is_privacy_denial(message: &str) -> bool {
    message.contains("camera privacy is active")
        || message.contains("camera privacy policy could not be evaluated")
        || message.contains("camera privacy policy is unavailable")
}

fn privacy_denial_target(
    state: &ServerState,
    command: Option<&control_request::Command>,
) -> Option<String> {
    match command {
        Some(control_request::Command::CameraControlCommand(command)) => match &command.action {
            Some(camera_control_command::Action::GetSnapshot(request)) => {
                Some(request.source_id.clone())
            }
            _ => None,
        },
        Some(control_request::Command::ExportCommand(command)) => match &command.action {
            Some(proto::export_command::Action::Create(request)) => Some(request.source_id.clone()),
            _ => None,
        },
        Some(control_request::Command::SubscribeMedia(command)) => state
            .camera_entries()
            .into_iter()
            .find(|camera| {
                proto_camera_source_session_with_wake(
                    &camera.info,
                    &state.webrtc,
                    camera.sleep_when_idle,
                )
                .is_some_and(|source| source.source_session_id == command.source_session_id)
            })
            .map(|camera| camera.info.id),
        Some(control_request::Command::EventPublicationCommand(command)) => match &command.action {
            Some(event_publication_command::Action::Start(request)) => {
                request.event.as_ref().map(|event| event.source_id.clone())
            }
            _ => None,
        },
        _ => None,
    }
}

fn close_api_session(state: &ServerState, session_id: SessionId) {
    let closed_session = session_lifecycle::close(state, session_id);
    if let Some(session) = closed_session {
        record_access_audit(
            state,
            i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
            Some(&session.principal.id()),
            Some(session.principal.role),
            "session_closed",
            Some(&session_id.to_string()),
            "success",
            session.classification.reason,
        );
    }
}

fn close_api_sessions_action(webrtc: WebRtc, sessions: Vec<SessionId>) -> PostSendAction {
    Box::new(move || {
        for session_id in sessions {
            webrtc.request_api_session_close(session_id);
        }
    })
}

fn notification_command_error(
    operation: &str,
    error: anyhow::Error,
    invalid_fallback: bool,
) -> ControlCommandError {
    match error.downcast_ref::<RuleStoreError>() {
        Some(RuleStoreError::Conflict {
            active_revision,
            draft_revision,
        }) => ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "notification rule revision conflict",
        )
        .with_detail(prost_types::Any {
            type_url: "type.googleapis.com/keeppeek.webrtc.v1.NotificationRuleConflictError"
                .to_owned(),
            value: proto::NotificationRuleConflictError {
                active_revision: *active_revision,
                draft_revision: *draft_revision,
            }
            .encode_to_vec(),
        }),
        Some(RuleStoreError::NotFound) => ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "notification rule was not found",
        ),
        Some(RuleStoreError::NotAuthorized) => ControlCommandError::new(
            proto::ErrorCode::Rejected,
            403,
            "notification resource is not owned by this principal",
        ),
        None if invalid_fallback => ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("unable to {operation}: {error}"),
        ),
        None => {
            tracing::warn!(%operation, error = %error, "notification command failed");
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("unable to {operation}"),
            )
        }
    }
}

fn notification_page_limit(limit: Option<u32>) -> usize {
    usize::try_from(limit.unwrap_or(100).clamp(1, 200)).unwrap_or(200)
}

fn proto_notification_rule_record(
    record: RuleRecord,
) -> anyhow::Result<proto::NotificationRuleRecord> {
    Ok(proto::NotificationRuleRecord {
        rule_id: record.id,
        owner_id: record.owner_id,
        active_definition_json: record
            .active
            .map(|rule| redacted_notification_rule_json(&rule))
            .transpose()?,
        active_revision: record.active_revision,
        draft_definition_json: redacted_notification_rule_json(&record.draft)?,
        draft_revision: record.draft_revision,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
        last_match_at_ms: record.last_match_at_ms,
        last_delivery_at_ms: record.last_delivery_at_ms,
    })
}

fn redacted_notification_rule_json(rule: &NotificationRule) -> anyhow::Result<String> {
    let mut definition = serde_json::to_value(rule)?;
    if let Some(actions) = definition
        .get_mut("actions")
        .and_then(serde_json::Value::as_array_mut)
    {
        for (action, configured_action) in actions.iter_mut().zip(&rule.actions) {
            let Some(action) = action.as_object_mut() else {
                continue;
            };
            if !configured_action.destination.is_empty() {
                if configured_action.channel == crate::notifications::model::Channel::Push
                    && let Ok(public_config) = crate::notifications::pushover::public_config(
                        &configured_action.destination,
                    )
                {
                    action.insert("pushover".to_owned(), serde_json::to_value(public_config)?);
                }
                action.insert(
                    "destination".to_owned(),
                    serde_json::Value::String(String::new()),
                );
                action.insert(
                    "destination_configured".to_owned(),
                    serde_json::Value::Bool(true),
                );
                action.insert(
                    "destination_ref".to_owned(),
                    serde_json::Value::String(notification_destination_ref(
                        &configured_action.destination,
                    )),
                );
            }
        }
    }
    serde_json::to_string(&definition).map_err(Into::into)
}

fn restore_notification_destinations(
    definition: &mut serde_json::Value,
    existing: Option<&RuleRecord>,
) -> Result<(), ControlCommandError> {
    let Some(actions) = definition
        .get_mut("actions")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return Ok(());
    };
    for action in actions.iter_mut() {
        let Some(action) = action.as_object_mut() else {
            continue;
        };
        let pushover_config = action.remove("pushover");
        let preserve = action
            .remove("destination_configured")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        if !preserve {
            action.remove("destination_ref");
            continue;
        }
        let destination_ref = action
            .remove("destination_ref")
            .and_then(|value| value.as_str().map(str::to_owned))
            .ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "configured notification destination has no redacted reference",
                )
            })?;
        let channel = action.get("channel").and_then(serde_json::Value::as_str);
        let previous = existing
            .into_iter()
            .flat_map(|record| record.draft.actions.iter())
            .find(|previous| {
                Some(previous.channel.as_str()) == channel
                    && notification_destination_ref(&previous.destination) == destination_ref
            })
            .map(|previous| previous.destination.as_str())
            .filter(|destination| !destination.is_empty())
            .ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "configured notification destination could not be preserved",
                )
            })?;
        let destination = if channel == Some("push") {
            pushover_config
                .map(|config| {
                    crate::notifications::pushover::merge_public_config(previous, config).map_err(
                        |_| {
                            ControlCommandError::new(
                                proto::ErrorCode::InvalidRequest,
                                400,
                                "Pushover public configuration is invalid",
                            )
                        },
                    )
                })
                .transpose()?
                .unwrap_or_else(|| previous.to_owned())
        } else {
            previous.to_owned()
        };
        action.insert(
            "destination".to_owned(),
            serde_json::Value::String(destination),
        );
    }
    Ok(())
}

fn notification_destination_ref(destination: &str) -> String {
    encode_lower_hex(Sha256::digest(destination.as_bytes()))
}

fn proto_notification_inbox(inbox: Inbox) -> proto::NotificationInbox {
    proto::NotificationInbox {
        items: inbox
            .items
            .into_iter()
            .map(proto_notification_item)
            .collect(),
        unread_count: inbox.unread_count,
    }
}

fn proto_notification_item(item: NotificationItem) -> proto::NotificationItem {
    let has_image = item.canonical_attachment.is_some();
    proto::NotificationItem {
        logical_id: item.logical_id,
        rule_id: item.rule_id,
        source_id: item.source_id,
        source_identity: item.source_identity,
        lifecycle: item.lifecycle,
        stage: notification_stage_name(item.stage).to_owned(),
        revision: item.revision,
        title: item.title,
        body: item.body,
        deep_link: item.deep_link,
        attachment_available: item.attachment_available,
        canonical_attachment: item
            .canonical_attachment
            .map(proto_event_attachment_descriptor),
        icon_key: item.icon_key,
        image_availability: proto_event_image_availability(has_image, item.image_available),
        severity: item.severity.as_str().to_owned(),
        created_at_ms: item.created_at_ms,
        updated_at_ms: item.updated_at_ms,
        seen_at_ms: item.seen_at_ms,
        acknowledged_at_ms: item.acknowledged_at_ms,
    }
}

fn proto_notification_history_group(group: HistoryGroup) -> proto::NotificationHistoryGroup {
    proto::NotificationHistoryGroup {
        notification: Some(proto_notification_item(group.notification)),
        events: group
            .events
            .into_iter()
            .map(proto_notification_history_event)
            .collect(),
        attempts: group
            .attempts
            .into_iter()
            .map(proto_notification_attempt)
            .collect(),
    }
}

fn proto_notification_history_event(event: HistoryEvent) -> proto::NotificationHistoryEvent {
    proto::NotificationHistoryEvent {
        sequence: event.sequence,
        revision: event.revision,
        stage: notification_stage_name(event.stage).to_owned(),
        outcome: event.outcome,
        reason: event.reason,
        occurred_at_ms: event.occurred_at_ms,
        next_eligible_at_ms: event.next_eligible_at_ms,
    }
}

fn proto_notification_attempt(attempt: AttemptRecord) -> proto::NotificationDeliveryAttempt {
    proto::NotificationDeliveryAttempt {
        sequence: attempt.sequence,
        channel: attempt.channel,
        stage: notification_stage_name(attempt.stage).to_owned(),
        attempt: attempt.attempt,
        outcome: attempt.outcome,
        target_hash: attempt.target_hash,
        provider_status: attempt.provider_status.map(u32::from),
        reason: attempt.reason,
        attempted_at_ms: attempt.attempted_at_ms,
        retry_at_ms: attempt.retry_at_ms,
        provider_request_id: attempt.provider_request_id,
        provider_acknowledged_at_ms: attempt.provider_acknowledged_at_ms,
        provider_expired_at_ms: attempt.provider_expired_at_ms,
        provider_acknowledged_by_hash: attempt.provider_acknowledged_by_hash,
        provider_acknowledgement_state: attempt.provider_acknowledgement_state,
    }
}

const fn notification_stage_name(stage: Stage) -> &'static str {
    match stage {
        Stage::Preliminary => "preliminary",
        Stage::Enriched => "enriched",
        Stage::Recovery => "recovery",
    }
}

fn sanitized_config(
    config: &Config,
    storage_config: &StorageConfig,
    camera_count: usize,
    cameras: &[CameraEntry],
) -> SanitizedConfig {
    let resolved_medium_term_path = storage_config.medium_term_path.to_string_lossy();
    let resolved_long_term_path = storage_config.long_term_path.to_string_lossy();
    let medium_term_path =
        config.reference_or_value(&["storage", "medium_term_path"], &resolved_medium_term_path);
    let long_term_path =
        config.reference_or_value(&["storage", "long_term_path"], &resolved_long_term_path);
    let recording_catalog_path = if config.storage.recording_catalog_path.is_none()
        && long_term_path != resolved_long_term_path
    {
        format!(
            "{}/recordings.db",
            long_term_path.trim_end_matches(['/', '\\'])
        )
    } else {
        config.reference_or_value(
            &["storage", "recording_catalog_path"],
            &storage_config.recording_catalog_path.to_string_lossy(),
        )
    };
    let event_thumbnail_path = if config.storage.event_thumbnail_path.is_none()
        && long_term_path != resolved_long_term_path
    {
        format!(
            "{}/.event-thumbnails",
            long_term_path.trim_end_matches(['/', '\\'])
        )
    } else {
        config.reference_or_value(
            &["storage", "event_thumbnail_path"],
            &storage_config.event_thumbnail_path.to_string_lossy(),
        )
    };
    SanitizedConfig {
        host: config.reference_or_value(&["host"], &config.host),
        port: config.port,
        configuration_revision: configuration_revision(config),
        storage: SanitizedStorage {
            archive: storage_archive::sanitized(config),
            named_volumes: storage_volumes::sanitized(config),
            medium_term_path,
            long_term_path,
            recording_catalog_path,
            event_thumbnail_path,
            event_thumbnail_max_mb: config.storage.event_thumbnail_max_mb,
            short_term_secs: config.storage.short_term_secs,
            medium_term_secs: config.storage.medium_term_secs,
            flush_interval_secs: config.storage.flush_interval_secs,
            write_buffer_bytes: config.storage.write_buffer_bytes,
            long_term_max_gb: config.storage.long_term_max_gb,
            minimum_free_gb: config.storage.minimum_free_gb,
            maximum_used_percent: config.storage.maximum_used_percent,
            warning_free_gb: config.storage.warning_free_gb,
            critical_free_gb: config.storage.critical_free_gb,
            cleanup_hysteresis_gb: config.storage.cleanup_hysteresis_gb,
            pre_recording_stream_max_bytes: config.storage.pre_recording_stream_max_bytes,
            pre_recording_global_max_bytes: config.storage.pre_recording_global_max_bytes,
        },
        camera_count,
        recording_estimate: recording_capacity_estimate(
            cameras.iter().flat_map(|camera| {
                camera.info.profiles.iter().filter(|profile| {
                    recording_mode_includes_stream(
                        camera.configuration.recording_mode,
                        &profile.stream,
                    )
                })
            }),
            storage_config.long_term_max_bytes,
        ),
    }
}

fn configuration_revision(config: &Config) -> String {
    let serialized = toml::to_string(&config.source).unwrap_or_default();
    Sha256::digest(serialized.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn camera_configuration_revision(state: &ServerState) -> Result<String, ControlCommandError> {
    let Some(config_path) = state.camera_config_path.as_deref() else {
        return Ok(String::new());
    };
    let current = config::load_config(config_path).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to load camera configuration revision: {error}"),
        )
    })?;
    Ok(configuration_revision(&current))
}

fn recording_mode_includes_stream(mode: CameraRecordingMode, stream: &str) -> bool {
    match mode {
        CameraRecordingMode::Off | CameraRecordingMode::EventOnly => false,
        CameraRecordingMode::Sub | CameraRecordingMode::EventBoost => stream == "sub",
        CameraRecordingMode::Main => stream == "main",
        CameraRecordingMode::Both => matches!(stream, "main" | "sub"),
    }
}

fn recording_stream<'a>(camera: &CameraEntry, requested_stream: &'a str) -> &'a str {
    if camera.configuration.recording_mode == CameraRecordingMode::EventBoost {
        "sub"
    } else {
        requested_stream
    }
}

fn recording_stream_id(camera: &CameraEntry, requested_stream: &str) -> String {
    format!(
        "{}/{}",
        camera.recording_label,
        recording_stream(camera, requested_stream)
    )
}

fn recording_capacity_estimate<'a>(
    profiles: impl IntoIterator<Item = &'a ProfileSummary>,
    long_term_max_bytes: u64,
) -> RecordingCapacityEstimate {
    const SECONDS_PER_DAY: u64 = 86_400;
    const BITS_PER_BYTE: u64 = 8;

    let mut estimated_bitrate_bps = 0_u64;
    let mut known_streams = 0;
    let mut unknown_streams = 0;
    for profile in profiles {
        match profile.bitrate_kbps {
            Some(bitrate_kbps) => {
                known_streams += 1;
                estimated_bitrate_bps = estimated_bitrate_bps
                    .saturating_add(u64::from(bitrate_kbps).saturating_mul(1_000));
            }
            None => unknown_streams += 1,
        }
        if let Some(audio_bitrate_kbps) =
            profile.audio.as_ref().and_then(|audio| audio.bitrate_kbps)
        {
            estimated_bitrate_bps = estimated_bitrate_bps
                .saturating_add(u64::from(audio_bitrate_kbps).saturating_mul(1_000));
        }
    }
    let bytes_per_day = estimated_bitrate_bps
        .saturating_mul(SECONDS_PER_DAY)
        .saturating_div(BITS_PER_BYTE);

    RecordingCapacityEstimate {
        estimated_bitrate_bps,
        bytes_per_day,
        known_streams,
        unknown_streams,
        estimated_retention_days: (long_term_max_bytes != 0 && bytes_per_day != 0)
            .then_some(long_term_max_bytes as f64 / bytes_per_day as f64),
    }
}

fn current_config(state: &ServerState) -> SanitizedConfig {
    let Some(path) = &state.camera_config_path else {
        return state.config.clone();
    };
    let loaded = (|| -> anyhow::Result<SanitizedConfig> {
        let config = config::load_config(path)?;
        let camera_count = config::load_cameras(path)?.values().map(Vec::len).sum();
        let storage = StorageConfig::from_toml(&config.storage);
        Ok(sanitized_config(
            &config,
            &storage,
            camera_count,
            &state.camera_entries(),
        ))
    })();
    match loaded {
        Ok(config) => config,
        Err(error) => {
            tracing::warn!(%error, path = %path.display(), "unable to read persisted settings");
            state.config.clone()
        }
    }
}

pub fn serve_on_listener(
    listener: TcpListener,
    shutdown: Shutdown,
    router_tx: FacadeSender<RouterMessage>,
) -> anyhow::Result<std::net::SocketAddr> {
    serve_with_state_on_listener(listener, shutdown, router_tx, ServerState::empty())
}

pub(crate) fn bind_server_listener(host: &str, port: u16) -> std::io::Result<TcpListener> {
    TcpListener::bind(server_bind_address(host, port))
}

pub fn serve_with_state_on_listener(
    listener: TcpListener,
    shutdown: Shutdown,
    router_tx: FacadeSender<RouterMessage>,
    state: ServerState,
) -> anyhow::Result<std::net::SocketAddr> {
    serve_with_state_on_listener_inner(listener, shutdown, router_tx, state, None)
}

pub(crate) fn serve_with_state_on_listener_ready(
    listener: TcpListener,
    shutdown: Shutdown,
    router_tx: FacadeSender<RouterMessage>,
    state: ServerState,
    ready: std::sync::mpsc::SyncSender<std::net::SocketAddr>,
) -> anyhow::Result<std::net::SocketAddr> {
    serve_with_state_on_listener_inner(listener, shutdown, router_tx, state, Some(ready))
}

fn serve_with_state_on_listener_inner(
    listener: TcpListener,
    shutdown: Shutdown,
    router_tx: FacadeSender<RouterMessage>,
    state: ServerState,
    ready: Option<std::sync::mpsc::SyncSender<std::net::SocketAddr>>,
) -> anyhow::Result<std::net::SocketAddr> {
    let logging = state.logging.clone();
    let session_reaper_state = state.clone();
    let control_handler: Arc<dyn ControlRequestHandler> =
        Arc::new(ServerControlHandler::new(state.clone(), router_tx.clone()));
    state
        .webrtc
        .set_control_handler(Arc::downgrade(&control_handler));
    // Match rouille's 64-thread ceiling so guest media transfers cannot starve admin API requests.
    let server = Server::from_tcp_listener(listener, move |request| {
        let _control_handler = &control_handler;
        handle_request(request, &router_tx, &state)
    })
    .map_err(|error| anyhow::anyhow!(error.to_string()))?
    .pool_size(64);
    let guest_watchdog = session_reaper_state
        .guest_review
        .start_deadline_watchdog(shutdown.clone())?;
    let battery_snapshot_refresher = camera_snapshot::spawn_battery_snapshot_refresher(
        session_reaper_state.clone(),
        shutdown.clone(),
    )?;
    let addr = server.server_addr();
    tracing::info!(%addr, port = addr.port(), "KeepPeek is up and listening on http://{addr}");
    session_reaper_state.mcp.emit_startup_warning();
    if let Some(ready) = ready {
        let _ = ready.send(addr);
    }

    while !shutdown.is_cancelled() {
        session_reaper_state.enforce_privacy_transitions();
        expire_api_sessions(&session_reaper_state);
        expire_event_publications(&session_reaper_state);
        guest_review::tick(&session_reaper_state, &guest_watchdog);
        expire_state_store_watches(&session_reaper_state);
        if let Err(error) = session_reaper_state.access_manager.flush_audit(false) {
            tracing::warn!(%error, "unable to flush access audit events");
        }
        server.poll_timeout(SERVER_POLL_INTERVAL);
    }
    if let Err(error) = session_reaper_state.access_manager.flush_audit(true) {
        tracing::warn!(%error, "unable to flush access audit events during shutdown");
    }
    guest_review::stop(&session_reaper_state, guest_watchdog);
    let _ = battery_snapshot_refresher.join();
    server.poll_timeout(Duration::ZERO);
    if let Some(logging) = logging {
        logging.close_streams();
    }
    logging::close_all_sessions(&session_reaper_state);
    if !server.join_timeout(SERVER_SHUTDOWN_GRACE_PERIOD) {
        tracing::warn!(
            timeout_seconds = SERVER_SHUTDOWN_GRACE_PERIOD.as_secs(),
            "HTTP requests still active after shutdown grace period"
        );
    }

    Ok(addr)
}

fn expire_state_store_watches(state: &ServerState) {
    let now = unix_time_ms();
    state_store::expire_leases(state, now);
    state
        .state_store_watches
        .expire_watches(state, now, |session_id, notification| {
            state_store_watch::enqueue_notification(state, session_id, notification)
        });
}

fn expire_event_publications(state: &ServerState) {
    for (session_id, publication) in state.event_publications.expire(unix_time_ms()) {
        let notification = proto::Notification {
            event: Some(proto::notification::Event::EventPublicationState(
                publication,
            )),
        };
        match state
            .webrtc
            .try_enqueue_api_notification(session_id, notification)
        {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(%session_id, "closing API session with a saturated notification queue");
                state.webrtc.request_api_session_close(session_id);
            }
            Err(error) if state.webrtc.has_api_session(session_id) => {
                tracing::warn!(%session_id, %error, "unable to enqueue event publication expiry");
                state.webrtc.request_api_session_close(session_id);
            }
            Err(_) => {}
        }
    }
}

fn expire_api_sessions(state: &ServerState) {
    let now_at = Instant::now();
    state.session_recovery.prune(now_at);
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let expired = {
        let sessions = state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let expired = sessions
            .iter()
            .filter_map(|(session_id, session)| {
                let result = if session.lifecycle.closed.load(Ordering::Acquire) {
                    Some("session_closed")
                } else if now_ms >= session.absolute_expires_at_ms {
                    Some("absolute_expiry")
                } else if now_at.saturating_duration_since(session.last_activity)
                    >= state.api_session_policy.idle_timeout
                {
                    Some("idle_expiry")
                } else if !authentication::active(state, &session.principal, now_at, now_ms) {
                    Some("identity_inactive")
                } else {
                    None
                }?;
                Some((*session_id, session.clone(), result))
            })
            .collect::<Vec<_>>();
        for (_, session, _) in &expired {
            session.lifecycle.closed.store(true, Ordering::Release);
        }
        expired
    };
    for (session_id, session, result) in expired {
        state
            .access_metrics
            .sessions_revoked_or_expired
            .fetch_add(1, Ordering::Relaxed);
        record_access_audit(
            state,
            now_ms,
            Some(&session.principal.id()),
            Some(session.principal.role),
            "session_expiry",
            Some(&session_id.to_string()),
            result,
            session.classification.reason,
        );
        close_api_session(state, session_id);
        state.webrtc.request_api_session_close(session_id);
    }
    state
        .configuration_plans
        .restore_proofs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .expire(now_at, now_ms);
}

pub fn run_server(
    state: ServerState,
    shutdown: Shutdown,
    router_tx: FacadeSender<RouterMessage>,
) -> anyhow::Result<()> {
    let listener = bind_server_listener(&state.host, state.port)?;
    let _ = serve_with_state_on_listener(listener, shutdown, router_tx, state)?;
    Ok(())
}

fn handle_request(
    request: &Request,
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> Response {
    if let Some(response) = guest_review::handle(request, state) {
        return response;
    }
    if let Some(response) = authentication::handle(request, state) {
        return response;
    }
    let request_path = request.url();
    if request_path == "/mcp" && !matches!(request.method(), "POST" | "OPTIONS") {
        return mcp::handle_unsupported_method(state);
    }
    if request_path == "/mcp/secret-entry" && !matches!(request.method(), "GET" | "POST") {
        return mcp_secret_handoff::handle_unsupported_method(state);
    }
    if request.method() == "OPTIONS"
        && matches!(
            request_path.as_str(),
            "/config/apply"
                | "/config/export"
                | "/cloud-notifications/status"
                | "/cloud-notifications/pairing"
                | "/cloud-notifications/test"
        )
    {
        return cloud_or_config_preflight(request, state, &request_path);
    }
    if let Some(allowed) = match request_path.as_str() {
        "/cloud-notifications/status" if request.method() != "GET" => Some("GET, OPTIONS"),
        "/cloud-notifications/pairing" if !matches!(request.method(), "PUT" | "DELETE") => {
            Some("PUT, DELETE, OPTIONS")
        }
        "/cloud-notifications/test" if request.method() != "POST" => Some("POST, OPTIONS"),
        _ => None,
    } {
        return api_status(405, "method not allowed")
            .with_additional_header("Allow", allowed)
            .with_additional_header("Cache-Control", "no-store");
    }
    router!(request,
        (POST) (/create) => {
            authenticated_api_request(request, state, true, AccessRole::User, |identity| {
                create_api_session(request, state, identity)
            })
        },
        (POST) (/delete) => {
            authenticated_api_request(request, state, true, AccessRole::User, |identity| {
                delete_api_session(request, state, identity)
            })
        },
        (OPTIONS) (/create) => {
            api_preflight(request, state)
        },
        (OPTIONS) (/delete) => {
            api_preflight(request, state)
        },
        (GET) (/metrics) => {
            authenticated_api_request(request, state, false, AccessRole::Administrator, |_| {
                prometheus_metrics(request, router_tx, state)
            })
        },
        (GET) (/config/export) => {
            authenticated_api_request(request, state, true, AccessRole::Administrator, |identity| {
                config_export(state, &identity)
            })
        },
        (POST) (/config/apply) => {
            authenticated_api_request(request, state, true, AccessRole::Administrator, |identity| {
                config_apply(request, state, &identity)
            })
        },
        (POST) (/mcp) => {
            mcp::handle_http(request, router_tx, state)
        },
        (OPTIONS) (/mcp) => {
            mcp::handle_options(request, state)
        },
        (GET) (/mcp/secret-entry) => {
            mcp_secret_handoff::handle_get(request, state)
        },
        (POST) (/mcp/secret-entry) => {
            mcp_secret_handoff::handle_post(request, state)
        },
        (GET) (/cloud-notifications/status) => {
            authenticated_api_request(request, state, true, AccessRole::User, |_| {
                cloud_notifications::http_get_status(state)
            })
        },
        (PUT) (/cloud-notifications/pairing) => {
            authenticated_api_request(request, state, true, AccessRole::User, |identity| {
                cloud_notifications::http_put_pairing(request, state, &identity)
            })
        },
        (DELETE) (/cloud-notifications/pairing) => {
            authenticated_api_request(request, state, true, AccessRole::User, |identity| {
                cloud_notifications::http_delete_pairing(state, &identity)
            })
        },
        (POST) (/cloud-notifications/test) => {
            authenticated_api_request(request, state, true, AccessRole::User, |identity| {
                cloud_notifications::http_post_test(state, &identity)
            })
        },
        _ => serve_ui(request)
    )
}

fn config_export(state: &ServerState, identity: &AuthenticatedApiRequest) -> Response {
    let result =
        backup_manager(state).and_then(|manager| manager.export_configuration(unix_time_ms()));
    match result {
        Ok((file_name, bytes)) => {
            record_backup_http_audit(state, identity, "config_export", None, "success");
            Response::from_data("application/zip", bytes)
                .with_additional_header("Cache-Control", "no-store")
                .with_additional_header(
                    "Content-Disposition",
                    format!("attachment; filename=\"{file_name}\""),
                )
        }
        Err(error) => {
            record_backup_http_audit(state, identity, "config_export", None, "failed");
            backup_error_from_anyhow(error)
        }
    }
}

fn config_apply(
    request: &Request,
    state: &ServerState,
    identity: &AuthenticatedApiRequest,
) -> Response {
    if request
        .header("Content-Type")
        .and_then(|value| value.split(';').next())
        .map(str::trim)
        != Some("application/zip")
    {
        return backup_rejected_response(
            state,
            identity,
            "config_apply",
            415,
            "configuration apply requires application/zip",
        );
    }
    let Some(content_length) = request
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok())
    else {
        return backup_rejected_response(
            state,
            identity,
            "config_apply",
            411,
            "configuration apply requires Content-Length",
        );
    };
    let Some(body) = request.data() else {
        return backup_rejected_response(
            state,
            identity,
            "config_apply",
            400,
            "configuration archive body is required",
        );
    };
    backup_json_result(state, identity, "config_apply", None, 202, || {
        backup_manager(state)?.apply_configuration_authorized(
            body,
            content_length,
            unix_time_ms(),
            |context| {
                authentication::verification::restore::authorize_upload(
                    state,
                    &identity.principal,
                    context,
                )
            },
        )
    })
}

fn cloud_or_config_preflight(request: &Request, state: &ServerState, path: &str) -> Response {
    let methods = match path {
        "/cloud-notifications/status" => "GET, OPTIONS",
        "/cloud-notifications/pairing" => "PUT, DELETE, OPTIONS",
        "/cloud-notifications/test" => "POST, OPTIONS",
        _ => "GET, POST, OPTIONS",
    };
    preflight_with_methods(
        request,
        state,
        methods,
        "Authorization, Content-Type, Content-Encoding, Prefer",
    )
}

fn backup_manager(state: &ServerState) -> anyhow::Result<&BackupManager> {
    state
        .backup_manager
        .as_deref()
        .ok_or_else(|| crate::backup::ServiceError::busy("backup service is unavailable").into())
}

fn backup_rejected_response(
    state: &ServerState,
    identity: &AuthenticatedApiRequest,
    action: &str,
    status: u16,
    message: &str,
) -> Response {
    record_backup_http_audit(state, identity, action, None, "failed");
    backup_error_response(status, message)
}

fn backup_json_result<T: Serialize>(
    state: &ServerState,
    identity: &AuthenticatedApiRequest,
    action: &str,
    target_id: Option<&str>,
    success_status: u16,
    operation: impl FnOnce() -> anyhow::Result<T>,
) -> Response {
    match operation() {
        Ok(value) => {
            record_backup_http_audit(state, identity, action, target_id, "success");
            Response::json(&value)
                .with_status_code(success_status)
                .with_additional_header("Cache-Control", "no-store")
        }
        Err(error) => {
            record_backup_http_audit(state, identity, action, target_id, "failed");
            backup_error_from_anyhow(error)
        }
    }
}

fn record_backup_http_audit(
    state: &ServerState,
    identity: &AuthenticatedApiRequest,
    action: &str,
    target_id: Option<&str>,
    result: &str,
) {
    if let Some(manager) = &state.backup_manager {
        manager.record_http_result(result == "success");
    }
    record_access_audit(
        state,
        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
        Some(&identity.principal.id()),
        Some(identity.principal.role),
        action,
        target_id,
        result,
        identity.classification.reason,
    );
}

fn backup_error_from_anyhow(error: anyhow::Error) -> Response {
    if let Some(error) = error.downcast_ref::<crate::backup::ServiceError>() {
        let (status, body) = error.response();
        return Response::json(&body)
            .with_status_code(status)
            .with_additional_header("Cache-Control", "no-store");
    }
    tracing::warn!("backup operation failed without a public error classification");
    api_status(500, "backup operation failed").with_additional_header("Cache-Control", "no-store")
}

fn backup_error_response(status: u16, message: &str) -> Response {
    let message: String = message.chars().take(512).collect();
    api_status(status, &message).with_additional_header("Cache-Control", "no-store")
}

fn authenticated_api_request(
    request: &Request,
    state: &ServerState,
    cors: bool,
    required_role: AccessRole,
    action: impl FnOnce(AuthenticatedApiRequest) -> Response,
) -> Response {
    let origin = if cors {
        match api_request_origin(request, state) {
            Ok(origin) => origin,
            Err(response) => return response,
        }
    } else {
        None
    };
    let response = match api_principal(request, state) {
        Ok(identity) if identity.principal.role.permits(required_role) => action(identity),
        Ok(identity) => {
            state
                .access_metrics
                .authorization_denials
                .fetch_add(1, Ordering::Relaxed);
            record_access_audit(
                state,
                i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
                Some(&identity.principal.id()),
                Some(identity.principal.role),
                "http_denied",
                Some(&request.url()),
                "insufficient_role",
                identity.classification.reason,
            );
            api_status(403, "Administrator role is required for this operation")
        }
        Err(response) => response,
    };
    with_api_cors(response, origin)
}

fn api_preflight(request: &Request, state: &ServerState) -> Response {
    let headers = if request.url() == "/create" {
        "Authorization, Content-Type, Content-Encoding, Prefer, X-KeepPeek-Previous-Session, X-KeepPeek-Protocol-Version, X-KeepPeek-Card-Version"
    } else {
        "Authorization, Content-Type, Content-Encoding, Prefer"
    };
    preflight_with_methods(request, state, "POST, OPTIONS", headers)
}

fn preflight_with_methods(
    request: &Request,
    state: &ServerState,
    methods: &'static str,
    headers: &'static str,
) -> Response {
    let Some(origin) = request.header("Origin") else {
        return api_status(403, "CORS origin is required");
    };
    if !state.is_allowed_origin(origin) {
        return api_status(403, "CORS origin is not allowed");
    };
    with_api_cors(Response::empty_204(), Some(origin.to_owned()))
        .with_additional_header("Access-Control-Allow-Methods", methods)
        .with_additional_header("Access-Control-Allow-Headers", headers)
}

fn api_request_origin(request: &Request, state: &ServerState) -> Result<Option<String>, Response> {
    let Some(origin) = request.header("Origin") else {
        return Ok(None);
    };
    if (local_host_matches(request) && request_origin(request).as_deref() == Some(origin))
        || state.is_allowed_origin(origin)
        || authentication::allows_origin(request, state, origin)
    {
        return Ok(Some(origin.to_owned()));
    }
    Err(api_status(403, "CORS origin is not allowed"))
}

const DIRECT_CARD_ORIGINS_POLL_INTERVAL: Duration = Duration::from_secs(1);
const DIRECT_CARD_MTIME_REREAD_WINDOW: Duration = Duration::from_secs(2);
const MAX_DIRECT_CARD_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

type ConfigFileSignature = (Option<std::time::SystemTime>, u64);

#[derive(Default)]
struct DirectCardOriginsCache {
    last_checked: Option<Instant>,
    last_signature: Option<ConfigFileSignature>,
    reloaded_origins: Option<HashSet<String>>,
    last_error_signature: Option<ConfigFileSignature>,
}

impl DirectCardOriginsCache {
    fn refresh_if_due(&mut self, path: &Path, startup_origins: &HashSet<String>) {
        if self
            .last_checked
            .is_some_and(|checked| checked.elapsed() < DIRECT_CARD_ORIGINS_POLL_INTERVAL)
        {
            return;
        }
        self.last_checked = Some(Instant::now());
        let Some(signature) = config_file_signature(path) else {
            self.warn_once(
                None,
                path,
                "unable to inspect config.toml for [direct_card] reload",
            );
            return;
        };
        if signature.1 > MAX_DIRECT_CARD_CONFIG_BYTES {
            self.warn_once(
                Some(signature),
                path,
                "config.toml exceeds size bound for [direct_card] reload",
            );
            return;
        }
        let mtime_is_recent = signature.0.is_some_and(|modified| {
            !std::time::SystemTime::now()
                .duration_since(modified)
                .is_ok_and(|age| age >= DIRECT_CARD_MTIME_REREAD_WINDOW)
        });
        if self.last_signature == Some(signature) && !mtime_is_recent {
            return;
        }
        match load_direct_card_origins(path) {
            Ok(next) => {
                let current = self.reloaded_origins.as_ref().unwrap_or(startup_origins);
                if *current != next {
                    tracing::info!(
                        count = next.len(),
                        "reloaded [direct_card].allowed_origins from config.toml"
                    );
                }
                self.reloaded_origins = Some(next);
                self.last_signature = Some(signature);
                self.last_error_signature = None;
            }
            Err(error) => {
                if self.last_error_signature != Some(signature) {
                    tracing::warn!(
                        %error,
                        path = %path.display(),
                        "keeping previous [direct_card].allowed_origins after invalid config.toml update"
                    );
                    self.last_error_signature = Some(signature);
                }
            }
        }
    }

    fn warn_once(&mut self, signature: Option<ConfigFileSignature>, path: &Path, message: &str) {
        if signature.is_none() || self.last_error_signature != signature {
            tracing::warn!(path = %path.display(), "{message}");
            self.last_error_signature = signature;
        }
    }
}

fn config_file_signature(path: &Path) -> Option<ConfigFileSignature> {
    let metadata = std::fs::metadata(path).ok()?;
    Some((metadata.modified().ok(), metadata.len()))
}

fn load_direct_card_origins(path: &Path) -> anyhow::Result<HashSet<String>> {
    let text = std::fs::read_to_string(path)?;
    if text.trim().is_empty() {
        anyhow::bail!("config.toml is empty during [direct_card] reload");
    }
    let root: toml::Table = toml::from_str(&text)?;
    let direct_card = match root.get("direct_card") {
        Some(value) => value.clone().try_into::<config::DirectCardConfig>()?,
        None => config::DirectCardConfig::default(),
    };
    direct_card.validate()?;
    Ok(direct_card.allowed_origins.into_iter().collect())
}

fn local_host_matches(request: &Request) -> bool {
    let Some(host) = request.header("Host") else {
        return false;
    };
    let scheme = if request.is_secure() { "https" } else { "http" };
    let Ok(parsed) = Url::parse(&format!("{scheme}://{host}")) else {
        return false;
    };
    match parsed.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || (ip.segments()[0] & 0xfe00) == 0xfc00
                || (ip.segments()[0] & 0xffc0) == 0xfe80
        }
        Some(url::Host::Domain(domain)) => {
            domain.eq_ignore_ascii_case("localhost")
                || domain.to_ascii_lowercase().ends_with(".local")
        }
        None => false,
    }
}

fn request_origin(request: &Request) -> Option<String> {
    let host = request.header("Host")?;
    let scheme = if request.is_secure() { "https" } else { "http" };
    Url::parse(&format!("{scheme}://{host}"))
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

fn with_api_cors(response: Response, origin: Option<String>) -> Response {
    let Some(origin) = origin else {
        return response;
    };
    response
        .with_additional_header("Access-Control-Allow-Origin", origin)
        .with_additional_header("Vary", "Origin")
}

#[derive(Clone)]
struct AuthenticatedApiRequest {
    principal: ApiPrincipal,
    classification: ClientClassification,
}

fn api_principal(
    request: &Request,
    state: &ServerState,
) -> Result<AuthenticatedApiRequest, Response> {
    let classification = state
        .network_access
        .classify(request.remote_addr().ip(), request.headers());
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    validate_api_authentication_transport(request, state, &classification, now_ms)?;
    if classification.local {
        return Ok(AuthenticatedApiRequest {
            principal: ApiPrincipal::local(classification.effective_address),
            classification,
        });
    }
    if let Some(principal) = authentication::http_principal(request, state, now_ms)? {
        state
            .access_metrics
            .authentication_successes
            .fetch_add(1, Ordering::Relaxed);
        return Ok(AuthenticatedApiRequest {
            principal,
            classification,
        });
    }
    authenticate_api_bearer(request, state, classification, now_ms)
}

fn validate_api_authentication_transport(
    request: &Request,
    state: &ServerState,
    classification: &ClientClassification,
    now_ms: i64,
) -> Result<(), Response> {
    if request_has_credential_query(request) {
        state
            .access_metrics
            .authentication_failures
            .fetch_add(1, Ordering::Relaxed);
        record_access_audit(
            state,
            now_ms,
            None,
            None,
            "authentication_failure",
            Some(&request.url()),
            "credential_in_query",
            classification.reason,
        );
        return Err(api_status(
            400,
            "credentials are not accepted in query parameters",
        ));
    }
    if classification.local {
        return Ok(());
    }
    let trusted_proxy = matches!(
        classification.reason,
        ClientClassificationReason::TrustedProxyLocal
            | ClientClassificationReason::TrustedProxyRemote
    );
    if state.require_secure_remote && !request.is_secure() && !trusted_proxy {
        state
            .access_metrics
            .authentication_failures
            .fetch_add(1, Ordering::Relaxed);
        record_access_audit(
            state,
            now_ms,
            None,
            None,
            "authentication_failure",
            Some(&request.url()),
            "insecure_remote_transport",
            classification.reason,
        );
        return Err(api_status(
            426,
            "remote access requires HTTPS or a configured trusted proxy",
        ));
    }
    Ok(())
}

fn authenticate_api_bearer(
    request: &Request,
    state: &ServerState,
    classification: ClientClassification,
    now_ms: i64,
) -> Result<AuthenticatedApiRequest, Response> {
    let authorizations = request
        .headers()
        .filter_map(|(name, value)| name.eq_ignore_ascii_case("Authorization").then_some(value))
        .collect::<Vec<_>>();
    let authenticated = state.access_manager.authenticate(
        classification.effective_address,
        &authorizations,
        now_ms,
        Instant::now(),
    );
    let credential = match authenticated {
        Ok(credential) => credential,
        Err(failure) => {
            state
                .access_metrics
                .authentication_failures
                .fetch_add(1, Ordering::Relaxed);
            record_access_audit(
                state,
                now_ms,
                None,
                None,
                "authentication_failure",
                Some(&request.url()),
                failure.as_str(),
                classification.reason,
            );
            let response = if failure == AuthenticationFailure::RateLimited {
                tracing::warn!(
                    url = %request.url(),
                    client = %classification.effective_address,
                    reason = failure.as_str(),
                    "HTTP API request rate-limited with 429",
                );
                api_status(429, "remote authentication is temporarily rate limited")
                    .with_additional_header("Retry-After", "60")
            } else {
                tracing::warn!(
                    url = %request.url(),
                    client = %classification.effective_address,
                    reason = failure.as_str(),
                    "HTTP API authentication failed with 401",
                );
                api_status(401, "Bearer access key is required or invalid")
            };
            return Err(response);
        }
    };
    state
        .access_metrics
        .authentication_successes
        .fetch_add(1, Ordering::Relaxed);
    let principal = ApiPrincipal::credential(credential);
    if request.url() == "/create" {
        record_access_audit(
            state,
            now_ms,
            Some(&principal.id()),
            Some(principal.role),
            "remote_login",
            None,
            "success",
            classification.reason,
        );
    }
    Ok(AuthenticatedApiRequest {
        principal,
        classification,
    })
}

fn request_has_credential_query(request: &Request) -> bool {
    url::form_urlencoded::parse(request.raw_query_string().as_bytes()).any(|(name, _)| {
        ["access_key", "access_token", "authorization", "token"]
            .iter()
            .any(|credential_name| name.eq_ignore_ascii_case(credential_name))
    })
}

fn filter_unusable_ipv4_ice_candidates(sdp: &str) -> (String, usize) {
    let mut filtered = String::with_capacity(sdp.len());
    let mut removed = 0usize;
    for line in sdp.split_inclusive('\n') {
        let content = line.trim_end_matches(&['\r', '\n'][..]);
        let unusable = content
            .strip_prefix("a=candidate:")
            .and_then(|candidate| candidate.split_ascii_whitespace().nth(4))
            .and_then(|address| address.parse::<IpAddr>().ok())
            .is_some_and(|address| match address {
                IpAddr::V4(address) => {
                    address.is_link_local()
                        || address.is_broadcast()
                        || address.is_multicast()
                        || address.is_unspecified()
                }
                IpAddr::V6(_) => false,
            });
        if unusable {
            removed = removed.saturating_add(1);
        } else {
            filtered.push_str(line);
        }
    }
    (filtered, removed)
}

const MAX_CREATE_PREVIEW_ITEM_BYTES: usize = 128 * 1_024;
const MAX_CREATE_PREVIEWS_TOTAL_BYTES: usize = 1_536 * 1_024;
const CREATE_PREVIEW_SNAPSHOT_MAX_AGE: Duration = Duration::from_secs(3_600);

const MAX_RELAY_PREVIEW_ITEM_BYTES: usize = 64 * 1_024;
const MAX_RELAY_PREVIEWS_TOTAL_BYTES: usize = 512 * 1_024;

pub(crate) fn collect_relay_previews_json(
    state: &ServerState,
    credential: crate::access::AuthenticatedCredential,
) -> Option<Vec<u8>> {
    let principal = ApiPrincipal::credential(credential);
    let previews = collect_create_previews_with_limits(
        state,
        &principal,
        MAX_RELAY_PREVIEW_ITEM_BYTES,
        MAX_RELAY_PREVIEWS_TOTAL_BYTES,
    );
    if previews.is_empty() {
        return None;
    }
    serde_json::to_vec(&previews).ok()
}

fn collect_create_previews(
    state: &ServerState,
    principal: &ApiPrincipal,
) -> Vec<CreateCameraPreview> {
    collect_create_previews_with_limits(
        state,
        principal,
        MAX_CREATE_PREVIEW_ITEM_BYTES,
        MAX_CREATE_PREVIEWS_TOTAL_BYTES,
    )
}

fn collect_create_previews_with_limits(
    state: &ServerState,
    principal: &ApiPrincipal,
    max_item_bytes: usize,
    max_total_bytes: usize,
) -> Vec<CreateCameraPreview> {
    let Ok(policy) = camera_access::for_principal(state, principal) else {
        return Vec::new();
    };
    let Ok(cameras) = camera_access::query_cameras(state, &policy, &[]) else {
        return Vec::new();
    };
    let now_utc = chrono::Utc::now();
    let now_instant = Instant::now();
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let mut previews = Vec::with_capacity(cameras.len());
    let mut total_raw_bytes = 0usize;

    for entry in cameras {
        if !matches!(
            state.privacy.decision(&entry.info.id, now_utc),
            Ok((false, _))
        ) || !matches!(
            state.privacy.decision(&entry.info.ip, now_utc),
            Ok((false, _))
        ) {
            continue;
        }
        let mut chosen: Option<(&'static str, Vec<u8>, Option<i64>)> = None;
        if !entry.sleep_when_idle
            && let Ok(camera_ip) = entry.info.ip.parse::<IpAddr>()
            && let Some(keyframe) = state.webrtc.cached_preview_keyframe(camera_ip)
            && keyframe.annex_b.len() <= max_item_bytes
        {
            let codec = match keyframe.codec {
                crate::storage::VideoCodec::H264 => "h264",
                crate::storage::VideoCodec::H265 => "h265",
            };
            let age_ms = i64::try_from(keyframe.age.as_millis()).unwrap_or(0);
            chosen = Some((
                codec,
                keyframe.annex_b.to_vec(),
                Some(now_ms.saturating_sub(age_ms)),
            ));
        }
        if chosen.is_none()
            && let Some((jpeg, captured_at_ms)) = state.camera_snapshots.peek_cached(
                &entry.info.id,
                now_instant,
                CREATE_PREVIEW_SNAPSHOT_MAX_AGE,
            )
            && jpeg.len() <= max_item_bytes
        {
            chosen = Some(("jpeg", jpeg, Some(captured_at_ms)));
        }
        let Some((codec, raw_bytes, captured_at_ms)) = chosen else {
            continue;
        };
        if total_raw_bytes.saturating_add(raw_bytes.len()) > max_total_bytes {
            break;
        }
        total_raw_bytes = total_raw_bytes.saturating_add(raw_bytes.len());
        previews.push(CreateCameraPreview {
            source_id: entry.info.id,
            codec: codec.to_owned(),
            data_base64: BASE64_STANDARD.encode(&raw_bytes),
            captured_at_ms,
        });
    }
    previews
}

/// Monotonic wire protocol version for direct Home Assistant card / WebRTC sessions.
/// Bumped only on breaking HTTP, SDP, or data-channel contract changes.
pub(crate) const CARD_PROTOCOL_VERSION: u32 = 1;
/// Minimum wire protocol version accepted by this KeepPeek server.
pub(crate) const MIN_CARD_PROTOCOL_VERSION: u32 = 1;
const CARD_PROTOCOL_HEADER: &str = "X-KeepPeek-Protocol-Version";
const CARD_MIN_PROTOCOL_HEADER: &str = "X-KeepPeek-Min-Protocol-Version";
const CARD_VERSION_HEADER: &str = "X-KeepPeek-Card-Version";
const SERVER_VERSION_HEADER: &str = "X-KeepPeek-Server-Version";
const VERSION_EXPOSE_HEADERS: &str =
    "X-KeepPeek-Server-Version, X-KeepPeek-Protocol-Version, X-KeepPeek-Min-Protocol-Version";

fn with_version_headers(response: Response, extra_expose: Option<&str>) -> Response {
    let expose = extra_expose.map_or_else(
        || VERSION_EXPOSE_HEADERS.to_owned(),
        |extra| format!("{VERSION_EXPOSE_HEADERS}, {extra}"),
    );
    response
        .with_additional_header(SERVER_VERSION_HEADER, env!("CARGO_PKG_VERSION"))
        .with_additional_header(CARD_PROTOCOL_HEADER, CARD_PROTOCOL_VERSION.to_string())
        .with_additional_header(
            CARD_MIN_PROTOCOL_HEADER,
            MIN_CARD_PROTOCOL_VERSION.to_string(),
        )
        .with_additional_header("Access-Control-Expose-Headers", expose)
}

fn validate_card_protocol_version(request: &Request) -> Result<(), Response> {
    if let Some(card_version) = request.header(CARD_VERSION_HEADER) {
        let sanitized: String = card_version
            .trim()
            .chars()
            .filter(|ch| ch.is_ascii_graphic())
            .take(64)
            .collect();
        if !sanitized.is_empty() {
            tracing::debug!(card_version = %sanitized, "direct card session requested");
        }
    }
    let Some(raw) = request.header(CARD_PROTOCOL_HEADER) else {
        return Ok(());
    };
    let parsed = raw.trim().parse::<u32>().ok();
    if let Some(version) = parsed
        && (MIN_CARD_PROTOCOL_VERSION..=CARD_PROTOCOL_VERSION).contains(&version)
    {
        return Ok(());
    }
    let body = serde_json::json!({
        "error": "protocol_version_mismatch",
        "server_version": env!("CARGO_PKG_VERSION"),
        "protocol_version": CARD_PROTOCOL_VERSION,
        "min_protocol_version": MIN_CARD_PROTOCOL_VERSION,
    });
    let response = Response::from_data("application/json", body.to_string().into_bytes())
        .with_status_code(426)
        .with_additional_header("Cache-Control", "no-store");
    Err(with_version_headers(response, None))
}

fn create_api_session(
    request: &Request,
    state: &ServerState,
    identity: AuthenticatedApiRequest,
) -> Response {
    if let Err(response) = validate_card_protocol_version(request) {
        return response;
    }
    let (offer, include_previews) = match decode_api_offer(request) {
        Ok(decoded) => decoded,
        Err(response) => return response,
    };
    let previous = match session_recovery::requested(request) {
        Ok(previous) => previous,
        Err(response) => return response,
    };
    let mut prepared = match state.webrtc.prepare_api_offer(offer) {
        Ok(session) => session,
        Err(error) => return api_status(400, &format!("unable to accept SDP offer: {error}")),
    };
    let session_id = prepared.id();
    let previews = if include_previews {
        collect_create_previews(state, &identity.principal)
    } else {
        Vec::new()
    };
    let response = CreateResponse {
        session_id: session_id.to_string(),
        answer: ApiSdpAnswer {
            sdp_type: "answer".to_owned(),
            sdp: prepared.answer().to_sdp_string(),
        },
        previews,
    };
    let compressed = match encode_api_session_response(&response) {
        Ok(compressed) => compressed,
        Err(response) => return response,
    };
    remove_stale_api_sessions(state);
    if let Err(response) = register_api_session(state, &identity, &mut prepared, previous) {
        return response;
    }
    // Register ownership before starting the session thread so mutual-SNAP ChannelOpen always
    // finds the session in api_session_owners when building InitialCapabilities.
    if let Err(error) = prepared.start() {
        close_api_session(state, session_id);
        return api_status(500, &format!("unable to start WebRTC session: {error}"));
    }
    let response = Response::from_data("application/json", compressed)
        .with_status_code(201)
        .with_additional_header("Content-Encoding", "gzip")
        .with_additional_header("Cache-Control", "no-store");
    if let Some(id) = previous {
        with_version_headers(
            response.with_additional_header(session_recovery::HEADER, id.to_string()),
            Some(session_recovery::HEADER),
        )
    } else {
        with_version_headers(response, None)
    }
}

fn decode_api_offer(request: &Request) -> Result<(crate::webrtc::SdpOffer, bool), Response> {
    if request.header("Content-Encoding") != Some("gzip") {
        return Err(api_status(
            415,
            "create request must use gzip content encoding",
        ));
    }
    let Some(body) = request.data() else {
        return Err(api_status(400, "missing create request body"));
    };
    let mut decoded = Vec::new();
    let decoded_result = GzDecoder::new(body)
        .take(MAX_CREATE_BODY_BYTES + 1)
        .read_to_end(&mut decoded);
    if decoded_result.is_err() {
        return Err(api_status(400, "create request body is not valid gzip"));
    }
    if decoded.len() as u64 > MAX_CREATE_BODY_BYTES {
        return Err(api_status(400, "create request body exceeds 4 MiB"));
    }
    let create: CreateRequest = match serde_json::from_slice(&decoded) {
        Ok(create) => create,
        Err(error) => {
            return Err(api_status(
                400,
                &format!("invalid create request JSON: {error}"),
            ));
        }
    };
    if create.offer.sdp_type != "offer" || create.offer.sdp.is_empty() {
        return Err(api_status(
            400,
            "create request must contain a nonempty SDP offer",
        ));
    }
    let (sdp, ignored_ice_candidates) = filter_unusable_ipv4_ice_candidates(&create.offer.sdp);
    if ignored_ice_candidates > 0 {
        tracing::debug!(
            ignored_ice_candidates,
            "ignored unusable IPv4 ICE candidates in SDP offer"
        );
    }
    let offer = crate::webrtc::SdpOffer::from_sdp_string(&sdp)
        .map_err(|error| api_status(400, &format!("invalid SDP offer: {error}")))?;
    Ok((offer, create.include_previews))
}

fn encode_api_session_response(response: &CreateResponse) -> Result<Vec<u8>, Response> {
    let json = serde_json::to_vec(response)
        .map_err(|error| api_status(500, &format!("unable to encode create response: {error}")))?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    if let Err(error) = encoder.write_all(&json) {
        return Err(api_status(
            500,
            &format!("unable to compress create response: {error}"),
        ));
    }
    encoder
        .finish()
        .map_err(|error| api_status(500, &format!("unable to compress create response: {error}")))
}

fn remove_stale_api_sessions(state: &ServerState) {
    // Snapshot owners before active_api_session_ids: registration inserts WebRTC control before
    // api_session_owners, so a concurrent POST /create cannot look stale.
    let owned_sessions = state
        .api_session_owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .keys()
        .copied()
        .collect::<Vec<_>>();
    let active_sessions = state.webrtc.active_api_session_ids();
    for id in owned_sessions {
        if !active_sessions.contains(&id) {
            close_api_session(state, id);
        }
    }
}

fn register_api_session(
    state: &ServerState,
    identity: &AuthenticatedApiRequest,
    prepared: &mut crate::webrtc::PreparedApiSession,
    previous: Option<SessionId>,
) -> Result<(), Response> {
    let session_id = prepared.id();
    let mut owners = state
        .api_session_owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if api_session_limit_reached(state, identity, &owners) {
        drop(owners);
        return Err(api_session_limit_response(state, identity));
    }
    let now_at = Instant::now();
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let absolute_timeout_ms =
        i64::try_from(state.api_session_policy.absolute_timeout.as_millis()).unwrap_or(i64::MAX);
    let absolute_expires_at_ms = now_ms.saturating_add(absolute_timeout_ms).min(
        identity
            .principal
            .credential_expires_at_ms
            .unwrap_or(i64::MAX),
    );
    if !authentication::active(state, &identity.principal, now_at, now_ms) {
        drop(owners);
        tracing::warn!(
            session_id = %session_id,
            principal_id = %identity.principal.id(),
            "POST /create rejected with 401: authentication expired during session creation",
        );
        return Err(api_status(
            401,
            "authentication expired during session creation",
        ));
    }
    let mut record = ApiSessionRecord {
        lifecycle: Arc::default(),
        principal: identity.principal.clone(),
        classification: identity.classification,
        created_at_ms: now_ms,
        last_activity_at_ms: now_ms,
        absolute_expires_at_ms,
        last_activity: now_at,
    };
    if let Some(previous) = previous
        && !state.session_recovery.restore(
            previous,
            &mut record,
            state.api_session_policy.idle_timeout,
        )
    {
        drop(owners);
        tracing::warn!(
            session_id = %session_id,
            previous_session_id = %previous,
            principal_id = %identity.principal.id(),
            "POST /create rejected with 409: previous session cannot be resumed",
        );
        return Err(api_status(409, "the previous session cannot be resumed"));
    }
    // Publish WebRTC control before ownership so concurrent stale-session sweeps see it active.
    prepared.register_control();
    owners.insert(session_id, record);
    drop(owners);
    state
        .access_metrics
        .sessions_created
        .fetch_add(1, Ordering::Relaxed);
    record_access_audit(
        state,
        now_ms,
        Some(&identity.principal.id()),
        Some(identity.principal.role),
        "session_create",
        Some(&session_id.to_string()),
        "success",
        identity.classification.reason,
    );
    Ok(())
}

fn api_session_limit_reached(
    state: &ServerState,
    identity: &AuthenticatedApiRequest,
    owners: &HashMap<SessionId, ApiSessionRecord>,
) -> bool {
    let principal_sessions = owners
        .values()
        .filter(|owner| owner.principal.same_identity(&identity.principal))
        .count();
    let address_sessions = owners
        .values()
        .filter(|owner| {
            owner.classification.effective_address == identity.classification.effective_address
        })
        .count();
    principal_sessions >= state.api_session_policy.max_per_principal
        || address_sessions >= state.api_session_policy.max_per_address
}

fn api_session_limit_response(state: &ServerState, identity: &AuthenticatedApiRequest) -> Response {
    record_access_audit(
        state,
        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
        Some(&identity.principal.id()),
        Some(identity.principal.role),
        "session_create",
        None,
        "session_limit",
        identity.classification.reason,
    );
    api_status(429, "API session limit reached")
}

fn delete_api_session(
    request: &Request,
    state: &ServerState,
    identity: AuthenticatedApiRequest,
) -> Response {
    let delete = match decode_delete_request(request) {
        Ok(delete) => delete,
        Err(response) => return response,
    };
    delete_owned_api_session(request, state, identity, delete)
}

fn decode_delete_request(request: &Request) -> Result<DeleteRequest, Response> {
    let Some(body) = request.data() else {
        return Err(api_status(400, "missing delete request body"));
    };
    let mut encoded = Vec::new();
    if body
        .take(MAX_DELETE_BODY_BYTES + 1)
        .read_to_end(&mut encoded)
        .is_err()
    {
        return Err(api_status(400, "unable to read delete request body"));
    }
    if encoded.len() as u64 > MAX_DELETE_BODY_BYTES {
        return Err(api_status(413, "delete request body exceeds 16 KiB"));
    }
    serde_json::from_slice(&encoded)
        .map_err(|error| api_status(400, &format!("invalid delete request JSON: {error}")))
}

fn delete_owned_api_session(
    request: &Request,
    state: &ServerState,
    identity: AuthenticatedApiRequest,
    delete: DeleteRequest,
) -> Response {
    let return_representation = request
        .header("Prefer")
        .is_some_and(|value| value.eq_ignore_ascii_case("return=representation"));
    let Ok(session_id) = delete.session_id.parse::<u64>() else {
        return deleted_session_response(return_representation);
    };
    let session_id = SessionId::from_u64(session_id);
    let owned_session = {
        let owners = state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match owners.get(&session_id) {
            None => {
                state.session_recovery.cancel(session_id, Some(&identity));
                return if return_representation {
                    Response::text_static("deleted").with_status_code(200)
                } else {
                    Response::empty_204()
                };
            }
            Some(owner)
                if !owner.principal.owns_session(&identity.principal)
                    || owner.classification.effective_address
                        != identity.classification.effective_address =>
            {
                None
            }
            Some(owner) => Some(owner.clone()),
        }
    };
    let Some(owned_session) = owned_session else {
        record_access_audit(
            state,
            i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
            Some(&identity.principal.id()),
            Some(identity.principal.role),
            "session_delete",
            Some(&session_id.to_string()),
            "not_owner",
            identity.classification.reason,
        );
        return api_status(404, "WebRTC session not found");
    };
    close_api_session(state, session_id);
    state.session_recovery.cancel(session_id, Some(&identity));
    record_access_audit(
        state,
        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
        Some(&owned_session.principal.id()),
        Some(owned_session.principal.role),
        "session_delete",
        Some(&session_id.to_string()),
        "success",
        owned_session.classification.reason,
    );
    close_deleted_session_response(state, session_id, return_representation)
}

fn close_deleted_session_response(
    state: &ServerState,
    session_id: SessionId,
    return_representation: bool,
) -> Response {
    if return_representation {
        state.webrtc.close_api_session(session_id);
        return Response::text_static("deleted")
            .with_status_code(200)
            .with_additional_header("Cache-Control", "no-store");
    }
    Response {
        status_code: 204,
        headers: vec![("Cache-Control".into(), "no-store".into())],
        data: ResponseBody::from_reader_and_size(
            CloseApiSessionAfterResponse {
                webrtc: state.webrtc.clone(),
                session_id,
            },
            0,
        ),
        upgrade: None,
    }
}

fn deleted_session_response(return_representation: bool) -> Response {
    if return_representation {
        Response::text_static("deleted")
            .with_status_code(200)
            .with_additional_header("Cache-Control", "no-store")
    } else {
        Response::empty_204().with_additional_header("Cache-Control", "no-store")
    }
}

struct CloseApiSessionAfterResponse {
    webrtc: WebRtc,
    session_id: SessionId,
}

impl Read for CloseApiSessionAfterResponse {
    fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
        Ok(0)
    }
}

impl Drop for CloseApiSessionAfterResponse {
    fn drop(&mut self) {
        self.webrtc.close_api_session(self.session_id);
    }
}

fn api_status(status: u16, message: &str) -> Response {
    Response::json(&Status {
        code: i32::from(status),
        message: message.to_owned(),
        details: Vec::new(),
    })
    .with_status_code(status)
}

fn get_logging_settings(state: &ServerState) -> Result<LoggingSettings, ControlCommandError> {
    state
        .logging
        .as_ref()
        .map(LoggingService::settings)
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "logging service is unavailable",
            )
        })
}

fn set_logging_filter(
    state: &ServerState,
    filter: &str,
) -> Result<LoggingSettings, ControlCommandError> {
    let Some(logging) = &state.logging else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "logging service is unavailable",
        ));
    };
    let filter = filter.trim();
    if filter.is_empty() || filter.len() > TRACE_FILTER_MAX_BYTES {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("log filter must be between 1 and {TRACE_FILTER_MAX_BYTES} bytes"),
        ));
    }
    if let Err(error) = tracing_subscriber::EnvFilter::try_new(filter) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("invalid log filter: {error}"),
        ));
    }
    logging.update_filter(filter).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to update log filter: {error}"),
        )
    })?;
    Ok(logging.settings())
}

struct StreamProjectionContext<'a> {
    camera: &'a CameraEntry,
    expected_streams: &'a [String],
    router_status: Option<&'a CameraStatus>,
    recording_health: &'a HashMap<String, RecordingStreamHealthSnapshot>,
    recording_threshold_ms: u64,
    uptime_ms: u64,
    startup_grace: bool,
    battery_sleeping: Option<bool>,
}

// Cameras with automatic low-light slow shutter routinely halve their configured frame rate at night.
const MIN_HEALTHY_FRAME_RATE_RATIO: f64 = 0.4;

fn is_frame_rate_healthy(fps: f64, expected_fps: f64) -> bool {
    !expected_fps.is_finite()
        || expected_fps <= 0.0
        || (fps.is_finite() && fps >= expected_fps * MIN_HEALTHY_FRAME_RATE_RATIO)
}

fn project_stream_snapshot(
    context: &StreamProjectionContext<'_>,
    stream: StreamHealthReport,
) -> StreamHealth {
    let stream_id = normalized_video_stream_id(&stream.report.kind);
    let is_video = stream_id.is_some();
    let transport_stream_id = match stream.report.kind.as_str() {
        "audio_main" => Some("main"),
        "audio_sub" => Some("sub"),
        _ => stream_id,
    };
    let expected = transport_stream_id.is_none_or(|stream_id| {
        context
            .expected_streams
            .iter()
            .any(|expected| expected == stream_id)
    });
    let transport_connected = transport_stream_id.map_or_else(
        || {
            Some(
                context
                    .router_status
                    .is_some_and(|status| status.lifecycle == CameraLifecycle::Connected),
            )
        },
        |id| stream_transport_connected(id, context.router_status),
    );
    let report_fresh = stream.report_age_ms <= STREAM_REPORT_FRESHNESS_THRESHOLD_MS;
    let frame_threshold_ms = frame_freshness_threshold_ms(stream.report.expected_fps);
    let frames_fresh = report_fresh
        && stream
            .frame_age_ms
            .is_some_and(|age_ms| age_ms <= frame_threshold_ms);
    let profile = stream_id.and_then(|stream_id| {
        context
            .camera
            .info
            .profiles
            .iter()
            .find(|profile| normalized_video_stream_id(&profile.stream) == Some(stream_id))
    });
    let keyframe_threshold_ms = keyframe_freshness_threshold_ms(profile, stream.report.kf_fps);
    let decodable = if is_video {
        report_fresh
            && stream
                .keyframe_age_ms
                .is_some_and(|age_ms| age_ms <= keyframe_threshold_ms)
    } else {
        frames_fresh
    };
    let frame_rate_healthy = is_frame_rate_healthy(stream.report.fps, stream.report.expected_fps);
    let recording_requested = stream_id.is_some_and(|stream_id| {
        recording_mode_includes_stream(context.camera.configuration.recording_mode, stream_id)
    });
    let recording_key =
        stream_id.map(|stream_id| format!("{}/{stream_id}", context.camera.recording_label));
    let writer_health = recording_key
        .as_ref()
        .and_then(|stream_id| context.recording_health.get(stream_id));
    let recording_progress = recording_requested
        .then(|| {
            recording_progressing(
                writer_health,
                context.recording_threshold_ms,
                context.uptime_ms,
                frames_fresh,
            )
        })
        .flatten();
    let lifecycle = match transport_connected {
        Some(true) => Some(CameraLifecycle::Connected),
        Some(false) => Some(CameraLifecycle::Reconnecting),
        None => context.router_status.map(|status| status.lifecycle),
    };
    let projection = project_camera_health(&CameraHealthEvidence {
        expected,
        lifecycle,
        startup_grace: context.startup_grace,
        report_age_ms: Some(stream.report_age_ms),
        frames_fresh: Some(frames_fresh),
        decodable: Some(decodable),
        frame_rate_healthy: Some(frame_rate_healthy),
        recent_reconnects: stream.recent_reconnects,
        recent_drops: stream.recent_drops,
        recent_errors: stream.recent_errors,
        recording_requested,
        recording_progressing: recording_progress,
        battery_sleeping: context.battery_sleeping,
    });
    let detail = projection.reason.detail().to_owned();

    StreamHealth {
        state: projection.state,
        reason: projection.reason,
        reason_codes: projection.reasons,
        detail,
        dimensions: StreamHealthDimensions {
            expected,
            transport_connected,
            report_fresh,
            report_freshness_threshold_ms: STREAM_REPORT_FRESHNESS_THRESHOLD_MS,
            frames_fresh,
            frame_freshness_threshold_ms: frame_threshold_ms,
            decodable,
            keyframe_freshness_threshold_ms: keyframe_threshold_ms,
            recent_reconnects: stream.recent_reconnects,
            recent_drops: stream.recent_drops,
            recent_errors: stream.recent_errors,
            recording_requested,
            recording_progressing: recording_progress,
            recording_progress_age_ms: writer_health.and_then(|health| health.progress_age_ms),
            session_duration_ms: stream.report.session_duration_ms,
            recorded_duration_ms: writer_health.map_or(0, |health| health.recorded_duration_ms),
        },
        ingress: stream,
    }
}

struct CameraProjectionContext<'a> {
    router_status: Option<&'a CameraStatus>,
    recording_health: &'a HashMap<String, RecordingStreamHealthSnapshot>,
    battery_wake: Option<&'a BatteryWakeHandle>,
    storage_config: &'a StorageConfig,
    uptime_seconds: u64,
    session_grace: bool,
}

fn project_camera_snapshot(
    camera: &CameraEntry,
    info: CameraInfo,
    streams: Vec<StreamHealthReport>,
    context: &CameraProjectionContext<'_>,
) -> CameraHealth {
    let expected_streams = expected_video_stream_ids(camera, context.router_status, &streams);
    let connected_streams = connected_video_stream_ids(context.router_status);
    let uptime_ms = context.uptime_seconds.saturating_mul(1_000);
    let startup_grace =
        crate::health::in_startup_grace(context.uptime_seconds) || context.session_grace;
    let battery_configured = camera.battery_uid.is_some() || camera.sleep_when_idle;
    let battery_source = context.battery_wake.zip(camera.battery_uid.as_deref());
    let battery_health = battery_source.map(|(wake, uid)| wake.health(uid));
    let lifecycle = context.router_status.map(|status| status.lifecycle);
    let is_active_session = matches!(
        lifecycle,
        Some(
            CameraLifecycle::Connected | CameraLifecycle::Degraded | CameraLifecycle::Reconnecting
        )
    );
    let battery_sleeping = if (camera.sleep_when_idle
        || battery_health.is_some_and(|battery| battery.sleeping))
        && !is_active_session
    {
        Some(true)
    } else if (camera.sleep_when_idle || battery_health.is_some()) && is_active_session {
        Some(false)
    } else {
        None
    };
    let recording_threshold_ms = recording_freshness_threshold_ms(context.storage_config);
    let stream_context = StreamProjectionContext {
        camera,
        expected_streams: &expected_streams,
        router_status: context.router_status,
        recording_health: context.recording_health,
        recording_threshold_ms,
        uptime_ms,
        startup_grace,
        battery_sleeping,
    };
    let projected_streams = streams
        .into_iter()
        .map(|stream| project_stream_snapshot(&stream_context, stream))
        .collect::<Vec<_>>();
    let video_streams = projected_streams
        .iter()
        .filter(|stream| normalized_video_stream_id(&stream.ingress.report.kind).is_some())
        .collect::<Vec<_>>();
    let mut reporting_stream_ids = video_streams
        .iter()
        .filter_map(|stream| normalized_video_stream_id(&stream.ingress.report.kind))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    reporting_stream_ids.sort_unstable();
    reporting_stream_ids.dedup();
    let mut fresh_stream_ids = video_streams
        .iter()
        .filter(|stream| stream.dimensions.frames_fresh)
        .filter_map(|stream| normalized_video_stream_id(&stream.ingress.report.kind))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    fresh_stream_ids.sort_unstable();
    fresh_stream_ids.dedup();
    let mut decodable_stream_ids = video_streams
        .iter()
        .filter(|stream| stream.dimensions.decodable)
        .filter_map(|stream| normalized_video_stream_id(&stream.ingress.report.kind))
        .map(str::to_owned)
        .collect::<Vec<_>>();
    decodable_stream_ids.sort_unstable();
    decodable_stream_ids.dedup();
    let recording_stream_ids = expected_streams
        .iter()
        .filter(|stream| {
            recording_mode_includes_stream(camera.configuration.recording_mode, stream)
        })
        .cloned()
        .collect::<Vec<_>>();
    let recording_states = recording_stream_ids
        .iter()
        .map(|stream_id| {
            let key = format!("{}/{stream_id}", camera.recording_label);
            let frames_fresh = fresh_stream_ids.iter().any(|fresh| fresh == stream_id);
            let health = context.recording_health.get(&key);
            (
                stream_id.clone(),
                recording_progressing(health, recording_threshold_ms, uptime_ms, frames_fresh),
                health,
            )
        })
        .collect::<Vec<_>>();
    let recording_progressing_stream_ids = recording_states
        .iter()
        .filter(|(_, progressing, _)| *progressing == Some(true))
        .map(|(stream_id, _, _)| stream_id.clone())
        .collect::<Vec<_>>();
    let recording_requested = !recording_stream_ids.is_empty();
    let recording_progress = if !recording_requested {
        None
    } else if recording_states
        .iter()
        .any(|(_, progressing, _)| *progressing == Some(false))
    {
        Some(false)
    } else if recording_states
        .iter()
        .all(|(_, progressing, _)| *progressing == Some(true))
    {
        Some(true)
    } else {
        None
    };
    let recording_progress_age_ms = recording_states
        .iter()
        .filter_map(|(_, _, health)| health.and_then(|health| health.progress_age_ms))
        .max();
    let recorded_duration_ms = |stream_id: &str| {
        recording_states
            .iter()
            .find(|(candidate, _, _)| candidate == stream_id)
            .and_then(|(_, _, health)| *health)
            .map_or(0, |health| health.recorded_duration_ms)
    };
    let recorded_main_duration_ms = recorded_duration_ms("main");
    let recorded_sub_duration_ms = recorded_duration_ms("sub");
    let recorded_total_duration_ms =
        recording_states
            .iter()
            .fold(0_u64, |total, (_, _, health)| {
                total.saturating_add(health.map_or(0, |health| health.recorded_duration_ms))
            });
    let reporting_video_streams = reporting_stream_ids.len();
    let fresh_video_streams = fresh_stream_ids.len();
    let decodable_video_streams = decodable_stream_ids.len();
    let expected_count = expected_streams.len();
    let frames_fresh = (expected_count > 0).then_some(fresh_video_streams == expected_count);
    let decodable = (expected_count > 0).then_some(decodable_video_streams == expected_count);
    let report_age_ms = video_streams
        .iter()
        .map(|stream| stream.ingress.report_age_ms)
        .max();
    let latest_report_at_ms = video_streams
        .iter()
        .map(|stream| stream.ingress.updated_at_ms)
        .max();
    let frame_rate_healthy = (expected_count > 0).then_some(
        video_streams.len() == expected_count
            && video_streams.iter().all(|stream| {
                is_frame_rate_healthy(
                    stream.ingress.report.fps,
                    stream.ingress.report.expected_fps,
                )
            }),
    );
    let recent_reconnects = video_streams
        .iter()
        .map(|stream| stream.ingress.recent_reconnects)
        .sum();
    let recent_drops = video_streams
        .iter()
        .map(|stream| stream.ingress.recent_drops)
        .sum();
    let recent_errors = video_streams
        .iter()
        .map(|stream| stream.ingress.recent_errors)
        .sum();
    let expected = !matches!(
        context.router_status.map(|status| status.lifecycle),
        Some(CameraLifecycle::Stopped | CameraLifecycle::ShuttingDown)
    );
    let projection = project_camera_health(&CameraHealthEvidence {
        expected,
        lifecycle: context.router_status.map(|status| status.lifecycle),
        startup_grace,
        report_age_ms,
        frames_fresh,
        decodable,
        frame_rate_healthy,
        recent_reconnects,
        recent_drops,
        recent_errors,
        recording_requested,
        recording_progressing: recording_progress,
        battery_sleeping,
    });
    let recording_error = recording_states
        .iter()
        .find_map(|(_, _, health)| health.and_then(|health| health.last_error.as_deref()));
    let last_error = context
        .router_status
        .and_then(|status| status.last_error.as_deref())
        .or(recording_error)
        .map(bounded_health_detail);
    let detail = last_error
        .clone()
        .unwrap_or_else(|| projection.reason.detail().to_owned());

    CameraHealth {
        id: camera.info.id.clone(),
        ip: camera.info.ip.clone(),
        name: camera
            .info
            .name
            .clone()
            .unwrap_or_else(|| camera.info.ip.clone()),
        manufacturer: info.manufacturer,
        model: camera.info.model.clone(),
        firmware_version: camera.info.firmware_version.clone(),
        backend: camera.info.backend.clone(),
        transport: camera.info.transport.clone(),
        state: projection.state,
        reason: projection.reason,
        reason_codes: projection.reasons,
        detail,
        dimensions: CameraHealthDimensions {
            configured: true,
            expected,
            configured_video_streams: expected_count,
            connected_video_streams: connected_streams.as_ref().map(Vec::len),
            reporting_video_streams,
            fresh_video_streams,
            decodable_video_streams,
            configured_video_stream_ids: expected_streams,
            connected_video_stream_ids: connected_streams,
            reporting_video_stream_ids: reporting_stream_ids,
            fresh_video_stream_ids: fresh_stream_ids,
            decodable_video_stream_ids: decodable_stream_ids,
            transport_connected: context
                .router_status
                .map(|status| status.lifecycle == CameraLifecycle::Connected),
            latest_report_at_ms,
            report_age_ms,
            frames_fresh,
            decodable,
            recent_reconnects,
            recent_drops,
            recent_errors,
            recording_requested,
            recording_video_streams: recording_stream_ids.len(),
            recording_streams_progressing: recording_progressing_stream_ids.len(),
            recording_video_stream_ids: recording_stream_ids,
            recording_progressing_stream_ids,
            recording_progressing: recording_progress,
            recording_progress_age_ms,
            session_duration_ms: video_streams
                .iter()
                .map(|stream| stream.ingress.report.session_duration_ms)
                .max(),
            recorded_main_duration_ms,
            recorded_sub_duration_ms,
            recorded_total_duration_ms,
            battery_configured,
            battery_registered: battery_health.map(|health| health.registered),
            battery_last_seen_age_ms: battery_health.and_then(|health| health.last_seen_age_ms),
            battery_wake_pending_age_ms: battery_health
                .and_then(|health| health.wake_pending_age_ms),
            battery_sleeping,
        },
        lifecycle: context
            .router_status
            .map(|status| format!("{:?}", status.lifecycle).to_lowercase()),
        last_error,
        configured_profiles: effective_configured_profiles(&camera.info.profiles, &video_streams),
        talkback: info.capabilities.talkback,
        streams: projected_streams,
    }
}

fn effective_configured_profiles(
    configured: &[ProfileSummary],
    video_streams: &[&StreamHealth],
) -> Vec<ProfileSummary> {
    configured
        .iter()
        .cloned()
        .map(|mut profile| {
            if let Some(observed) = video_streams.iter().find(|stream| {
                normalized_video_stream_id(&stream.ingress.report.kind)
                    == Some(profile.stream.as_str())
            }) {
                if let Some(codec) = observed
                    .ingress
                    .report
                    .codec
                    .as_deref()
                    .filter(|codec| !codec.trim().is_empty())
                {
                    profile.encoding = Some(codec.to_owned());
                    if !codec.eq_ignore_ascii_case("h264") {
                        profile.h264_profile = None;
                    }
                }
                if let Some(resolution) = observed
                    .ingress
                    .report
                    .resolution
                    .as_deref()
                    .filter(|resolution| !resolution.trim().is_empty())
                {
                    profile.resolution = Some(resolution.to_owned());
                }
                if profile.framerate.is_none_or(|fps| fps <= 0.0)
                    && observed.ingress.report.expected_fps.is_finite()
                    && observed.ingress.report.expected_fps > 0.0
                {
                    profile.framerate = Some(observed.ingress.report.expected_fps);
                }
            }
            profile
        })
        .collect()
}

fn server_health_status(issues: &[HealthIssue]) -> &'static str {
    if issues
        .iter()
        .any(|issue| matches!(issue.severity.as_str(), "critical" | "warning"))
    {
        "degraded"
    } else {
        "healthy"
    }
}

pub(crate) fn camera_health_snapshots(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> anyhow::Result<Vec<CameraHealth>> {
    let lifecycle = match query_router(router_tx, RouterQuery::ListCameras)
        .map_err(|_| anyhow::anyhow!("camera lifecycle router is unavailable"))?
    {
        RouterResponse::Cameras(statuses) => statuses
            .into_iter()
            .map(|status| (status.id.to_string(), status))
            .collect::<HashMap<_, _>>(),
        RouterResponse::Camera(_) => anyhow::bail!("router returned an unexpected camera response"),
    };
    let mut ingress = state
        .health
        .snapshot()
        .into_iter()
        .map(|report| (report.ip, report))
        .collect::<HashMap<_, _>>();
    let recording_health = state
        .recording_health
        .snapshot()
        .streams
        .into_iter()
        .map(|stream| (stream.stream_id.clone(), stream))
        .collect::<HashMap<_, _>>();
    let uptime_seconds = state.started_at.elapsed().as_secs();
    Ok(state
        .camera_entries()
        .into_iter()
        .map(|camera| {
            let info = state.camera_info(&camera);
            let ip = camera.info.ip.parse::<IpAddr>().ok();
            let streams = ip
                .and_then(|ip| ingress.remove(&ip))
                .map_or_else(Vec::new, |report| report.streams);
            let context = CameraProjectionContext {
                router_status: lifecycle.get(&camera.recording_label),
                recording_health: &recording_health,
                battery_wake: state.battery_wake.as_ref(),
                storage_config: &state.storage_config,
                uptime_seconds,
                session_grace: ip.is_some_and(|ip| state.health.in_session_grace(ip)),
            };
            project_camera_snapshot(&camera, info, streams, &context)
        })
        .collect())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HealthHistoryMode {
    Full,
    LiveOnly,
}

fn server_health(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> ServerHealthResponse {
    collect_server_health(
        router_tx,
        state,
        HealthRegistry::snapshot,
        HealthHistoryMode::Full,
    )
    .0
}

pub(crate) fn dashboard_health(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> Option<ServerHealthResponse> {
    let (health, lifecycle_available) = collect_server_health(
        router_tx,
        state,
        HealthRegistry::local_stream_snapshot,
        HealthHistoryMode::LiveOnly,
    );
    lifecycle_available.then_some(health)
}

fn collect_server_health(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    ingress_snapshot: impl FnOnce(&HealthRegistry) -> Vec<crate::stats::CameraHealthReport>,
    history_mode: HealthHistoryMode,
) -> (ServerHealthResponse, bool) {
    let uptime_seconds = state.started_at.elapsed().as_secs();
    let mut system = {
        let mut monitor = state
            .system
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match history_mode {
            HealthHistoryMode::Full => monitor.snapshot(&state.storage_config.long_term_path),
            HealthHistoryMode::LiveOnly => monitor.live_snapshot(),
        }
    };
    if history_mode == HealthHistoryMode::Full {
        if let Some(configured_timezone) = state.site_timezone.as_deref() {
            let (timezone_name, timezone_offset_seconds) =
                crate::health::resolve_site_timezone(Some(configured_timezone));
            system.timezone_name = timezone_name;
            system.timezone_offset_seconds = timezone_offset_seconds;
        }
        system.config_file_path =
            supervisor_updates::sanitized_config_file_path(state.camera_config_path.as_deref());
        system.supervisor = Some(state.supervisor_runtime.status());
    }
    let HealthAcquisition {
        lifecycle,
        operational_events,
        mut issues,
        lifecycle_available,
    } = acquire_health_sources(router_tx, state, history_mode);
    let ingress = ingress_snapshot(&state.health);
    let recording = state.recording_health.snapshot();
    let (totals, cameras) = collect_camera_health(
        state,
        ingress,
        recording.streams,
        &lifecycle,
        &operational_events,
        uptime_seconds,
        &mut issues,
    );
    let storage = collect_storage_health(state, history_mode, recording.storage, &mut issues);
    let webrtc = state.webrtc.health_snapshot();
    let mcp_config = state.mcp.config();
    append_server_health_issues(&system, &storage, &webrtc, &mcp_config, &mut issues);
    if let Some(issue) = crate::health::mcp_camera_debugging_health_issue(&mcp_config) {
        issues.push(issue);
    }
    if let Some(issue) = crate::health::mcp_data_access_health_issue(&mcp_config) {
        issues.push(issue);
    }
    let status = server_health_status(&issues);

    (
        ServerHealthResponse {
            status: status.to_owned(),
            health_contract_version: CAMERA_HEALTH_CONTRACT_VERSION,
            generated_at_ms: unix_time_ms(),
            uptime_seconds,
            version: env!("CARGO_PKG_VERSION"),
            totals,
            system,
            storage,
            webrtc,
            cameras,
            issues,
            operational_events,
        },
        lifecycle_available,
    )
}

struct HealthAcquisition {
    lifecycle: HashMap<String, CameraStatus>,
    operational_events: Vec<crate::operational_events::OperationalEvent>,
    issues: Vec<HealthIssue>,
    lifecycle_available: bool,
}

fn acquire_health_sources(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    history_mode: HealthHistoryMode,
) -> HealthAcquisition {
    let mut issues = Vec::new();
    let mut lifecycle_available = true;
    // The foreground dashboard skips serial catalog reads so monitoring stays bounded and isolated.
    let operational_events = if history_mode == HealthHistoryMode::Full {
        state.events.as_ref().map_or_else(Vec::new, |events| {
            match events.open_operational_events() {
                Ok(events) => events,
                Err(error) => {
                    issues.push(HealthIssue {
                        severity: "warning".to_owned(),
                        scope: "storage".to_owned(),
                        message: format!("Operational event history is unavailable: {error}"),
                        camera_id: None,
                        operational_event_id: None,
                        timeline_start_ms: None,
                        timeline_end_ms: None,
                    });
                    Vec::new()
                }
            }
        })
    } else {
        Vec::new()
    };
    let lifecycle = match query_router(router_tx, RouterQuery::ListCameras) {
        Ok(RouterResponse::Cameras(statuses)) => statuses
            .into_iter()
            .map(|status| (status.id.to_string(), status))
            .collect::<HashMap<_, _>>(),
        Ok(RouterResponse::Camera(_)) => {
            lifecycle_available = false;
            issues.push(HealthIssue {
                severity: "warning".to_owned(),
                scope: "runtime".to_owned(),
                message: "Router returned an unexpected camera response".to_owned(),
                camera_id: None,
                operational_event_id: None,
                timeline_start_ms: None,
                timeline_end_ms: None,
            });
            HashMap::new()
        }
        Err(_) => {
            lifecycle_available = false;
            issues.push(HealthIssue {
                severity: "warning".to_owned(),
                scope: "runtime".to_owned(),
                message: "Camera lifecycle router did not answer the health query".to_owned(),
                camera_id: None,
                operational_event_id: None,
                timeline_start_ms: None,
                timeline_end_ms: None,
            });
            HashMap::new()
        }
    };
    HealthAcquisition {
        lifecycle,
        operational_events,
        issues,
        lifecycle_available,
    }
}

fn collect_camera_health(
    state: &ServerState,
    ingress: Vec<crate::stats::CameraHealthReport>,
    recording: Vec<RecordingStreamHealthSnapshot>,
    lifecycle: &HashMap<String, CameraStatus>,
    operational_events: &[crate::operational_events::OperationalEvent],
    uptime_seconds: u64,
    issues: &mut Vec<HealthIssue>,
) -> (HealthTotals, Vec<CameraHealth>) {
    let mut ingress = ingress
        .into_iter()
        .map(|report| (report.ip, report))
        .collect::<HashMap<_, _>>();
    let recording_health = recording
        .into_iter()
        .map(|stream| (stream.stream_id.clone(), stream))
        .collect::<HashMap<_, _>>();
    let configured_cameras = state.camera_entries();
    let mut totals = HealthTotals {
        configured_cameras: configured_cameras.len(),
        ..HealthTotals::default()
    };
    let mut cameras = Vec::with_capacity(configured_cameras.len());

    for camera in &configured_cameras {
        let info = state.camera_info(camera);
        let ip = camera.info.ip.parse::<IpAddr>().ok();
        let report = ip.and_then(|ip| ingress.remove(&ip));
        let streams = report.map_or_else(Vec::new, |report| report.streams);
        health_snapshot::aggregate_video_streams(camera, &streams, &mut totals, issues);

        let router_status = lifecycle.get(&camera.recording_label);
        let projection_context = CameraProjectionContext {
            router_status,
            recording_health: &recording_health,
            battery_wake: state.battery_wake.as_ref(),
            storage_config: &state.storage_config,
            uptime_seconds,
            session_grace: ip.is_some_and(|ip| state.health.in_session_grace(ip)),
        };
        let camera_health = project_camera_snapshot(camera, info, streams, &projection_context);
        let dimensions = &camera_health.dimensions;
        totals.configured_video_streams += dimensions.configured_video_streams;
        totals.connected_video_streams += dimensions.connected_video_streams.unwrap_or(0);
        totals.fresh_video_streams += dimensions.fresh_video_streams;
        totals.decodable_video_streams += dimensions.decodable_video_streams;
        totals.recording_requested_video_streams += dimensions.recording_video_streams;
        totals.recording_video_streams += dimensions.recording_streams_progressing;
        totals.connected_cameras += usize::from(dimensions.transport_connected == Some(true));
        totals.fresh_cameras += usize::from(dimensions.frames_fresh == Some(true));
        totals.decodable_cameras += usize::from(dimensions.decodable == Some(true));
        totals.recording_requested_cameras += usize::from(dimensions.recording_requested);
        totals.recording_cameras += usize::from(dimensions.recording_progressing == Some(true));
        totals.unknown_cameras += usize::from(camera_health.state == CameraHealthState::Unknown);
        if !matches!(
            camera_health.state,
            CameraHealthState::Healthy | CameraHealthState::Starting | CameraHealthState::Stopped
        ) {
            let related = operational_events
                .iter()
                .filter(|event| event.key.camera_id == camera_health.id)
                .collect::<Vec<_>>();
            if related.is_empty() {
                issues.push(HealthIssue {
                    severity: "warning".to_owned(),
                    scope: camera_health.id.clone(),
                    message: camera_health.detail.clone(),
                    camera_id: Some(camera_health.id.clone()),
                    operational_event_id: None,
                    timeline_start_ms: None,
                    timeline_end_ms: None,
                });
            } else {
                issues.extend(related.into_iter().map(|event| HealthIssue {
                    severity: event.severity.as_str().to_owned(),
                    scope: camera_health.id.clone(),
                    message: event.evidence.explanation.clone(),
                    camera_id: Some(camera_health.id.clone()),
                    operational_event_id: Some(event.id.clone()),
                    timeline_start_ms: Some(event.start_time_ms),
                    timeline_end_ms: event.end_time_ms,
                }));
            }
        }
        cameras.push(camera_health);
    }

    (totals, cameras)
}

fn collect_storage_health(
    state: &ServerState,
    history_mode: HealthHistoryMode,
    safety: crate::storage::safety::StorageSafetyHealthSnapshot,
    issues: &mut Vec<HealthIssue>,
) -> StorageHealth {
    let include_history = history_mode == HealthHistoryMode::Full;
    let catalog = include_history
        .then_some(state.catalog.as_ref())
        .flatten()
        .and_then(|catalog| match catalog.stats() {
            Ok(stats) => Some(stats),
            Err(error) => {
                issues.push(HealthIssue {
                    severity: "warning".to_owned(),
                    scope: "storage".to_owned(),
                    message: format!("Recording catalog statistics are unavailable: {error}"),
                    camera_id: None,
                    operational_event_id: None,
                    timeline_start_ms: None,
                    timeline_end_ms: None,
                });
                None
            }
        });
    let catalog_bytes = include_history
        .then(|| {
            std::fs::metadata(&state.storage_config.recording_catalog_path)
                .ok()
                .map(|metadata| metadata.len())
        })
        .flatten();
    StorageHealth {
        medium_term_path: state.config.storage.medium_term_path.clone(),
        long_term_path: state.config.storage.long_term_path.clone(),
        paths_are_same: state.storage_config.medium_term_path
            == state.storage_config.long_term_path,
        short_term_seconds: state.storage_config.short_term_duration.as_secs(),
        medium_term_seconds: state.storage_config.medium_term_duration.as_secs(),
        flush_interval_seconds: state.storage_config.flush_interval.as_secs(),
        write_buffer_bytes: state.storage_config.write_buffer_bytes,
        long_term_max_bytes: state.storage_config.long_term_max_bytes,
        minimum_free_bytes: state.storage_config.minimum_free_bytes,
        maximum_used_percent: state.storage_config.maximum_used_percent,
        warning_free_bytes: state.storage_config.warning_free_bytes,
        critical_free_bytes: state.storage_config.critical_free_bytes,
        cleanup_hysteresis_bytes: state.storage_config.cleanup_hysteresis_bytes,
        catalog_bytes,
        catalog,
        safety,
        demand: state.recording_demand.health_snapshot(),
    }
}

fn format_byte_count(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["kB", "MB", "GB", "TB", "PB", "EB"];
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1_000.0;
    let mut unit_index = 0_usize;
    while value >= 999.5 && unit_index + 1 < UNITS.len() {
        value /= 1_000.0;
        unit_index += 1;
    }
    let precision = if value >= 99.95 {
        0
    } else if value >= 9.995 {
        1
    } else {
        2
    };
    let unit = UNITS[unit_index];
    format!("{value:.precision$} {unit}")
}

fn storage_safety_health_issue(
    safety: &crate::storage::safety::StorageSafetyHealthSnapshot,
) -> Option<HealthIssue> {
    if safety.recording_state.as_str() == "paused" {
        return Some(HealthIssue {
            severity: "critical".to_owned(),
            scope: "storage".to_owned(),
            message: safety.last_failure.as_ref().map_or_else(
                || {
                    "Recording is paused because storage cleanup could not restore headroom"
                        .to_owned()
                },
                |failure| format!("Recording is paused: {failure}"),
            ),
            camera_id: None,
            operational_event_id: None,
            timeline_start_ms: None,
            timeline_end_ms: None,
        });
    }
    if matches!(safety.pressure.as_str(), "warning" | "critical") {
        let available = format_byte_count(safety.available_bytes.unwrap_or(0));
        let recovery_target = format_byte_count(safety.recovery_free_bytes);
        let message = if safety.blocked_by_retention {
            format!(
                "Recording storage has {available} available; cleanup recovery target is {recovery_target}, but {} recording(s) are held by active retention policies",
                safety.retention_held_files
            )
        } else {
            format!(
                "Recording storage has {available} available; cleanup recovery target is {recovery_target}"
            )
        };
        return Some(HealthIssue {
            severity: safety.pressure.as_str().to_owned(),
            scope: "storage".to_owned(),
            message,
            camera_id: None,
            operational_event_id: None,
            timeline_start_ms: None,
            timeline_end_ms: None,
        });
    }
    None
}

fn append_server_health_issues(
    system: &crate::health::SystemHealth,
    storage: &StorageHealth,
    webrtc: &crate::webrtc::WebRtcHealth,
    mcp_config: &crate::config::mcp::McpConfig,
    issues: &mut Vec<HealthIssue>,
) {
    if let Some(issue) = storage_safety_health_issue(&storage.safety) {
        issues.push(issue);
    }
    if system.memory.total_bytes > 0
        && system.memory.available_bytes.saturating_mul(100) / system.memory.total_bytes < 5
    {
        issues.push(HealthIssue {
            severity: "critical".to_owned(),
            scope: "system".to_owned(),
            message: "System memory has less than 5% available".to_owned(),
            camera_id: None,
            operational_event_id: None,
            timeline_start_ms: None,
            timeline_end_ms: None,
        });
    }
    if webrtc.queue_drops > 0 {
        issues.push(HealthIssue {
            severity: "info".to_owned(),
            scope: "webrtc".to_owned(),
            message: format!(
                "{} WebRTC frames were dropped by full session queues; {} queued frames were discarded, including {} during keyframe recovery",
                webrtc.queue_drops,
                webrtc.queue_discarded_frames,
                webrtc.queue_recovery_drops
            ),
            camera_id: None,
            operational_event_id: None,
            timeline_start_ms: None,
            timeline_end_ms: None,
        });
    }
    let now_unix_secs = unix_time_ms() / 1_000;
    if mcp_config.long_enabled_warning_active(now_unix_secs) {
        let days = mcp_config.enabled_duration_secs(now_unix_secs) / 86_400;
        issues.push(HealthIssue {
            severity: "warning".to_owned(),
            scope: "mcp".to_owned(),
            message: format!(
                "MCP server access has been enabled for {days} days. Disable MCP when no longer needed or silence this warning in Settings -> Integrations."
            ),
            camera_id: None,
            operational_event_id: None,
            timeline_start_ms: None,
            timeline_end_ms: None,
        });
    }
}

fn render_prometheus_metrics(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> Result<String, ControlCommandError> {
    let health = server_health(router_tx, state);
    let recording =
        recording_coverage::metric_snapshot(state, &health, unix_time_ms()).map_err(|error| {
            tracing::warn!(%error, "recording coverage metrics are unavailable");
        });
    let mqtt = state
        .event_forwarder
        .as_ref()
        .map(EventForwarderHandle::status);
    let external_analysis = external_analysis_metrics_snapshot(state, &health);
    let backup = state.backup_manager.as_ref().and_then(|manager| {
        manager
            .metric_snapshot(unix_time_ms())
            .map_err(|error| tracing::warn!(%error, "backup metrics are unavailable"))
            .ok()
    });
    let notifications = state
        .notifications
        .as_ref()
        .map(NotificationHandle::metric_snapshot);
    let event_reports = state
        .camera_entries()
        .into_iter()
        .filter_map(|camera| {
            let events = state.health.events.snapshot(camera.configuration.ip)?;
            Some(crate::stats::CameraHealthReport {
                ip: camera.configuration.ip,
                name: camera.configuration.name,
                brand: camera.info.manufacturer,
                port: camera.configuration.onvif_port.unwrap_or(0),
                streams: Vec::new(),
                events: Some(events),
            })
        })
        .collect::<Vec<_>>();
    crate::metrics::encode_health_with_events(
        &health,
        crate::metrics::HealthMetricSnapshots {
            access: Some(access_metrics_snapshot(state)),
            recording: recording.as_ref().ok(),
            backup,
            notifications,
            cloud_notifications: state.cloud_notifications.as_ref().map(|cloud| {
                let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
                cloud.metrics_snapshot(now_ms)
            }),
            mqtt: mqtt.as_ref(),
            external_analysis: Some(external_analysis),
            worker_metrics: Some(state.worker_metrics.snapshot(unix_time_ms())),
            analytics: state.analytics.metric_snapshot(state),
        },
        &event_reports,
    )
    .map_err(|error| {
        tracing::error!(%error, "unable to encode Prometheus metrics");
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "Prometheus metrics are unavailable",
        )
    })
}

fn prometheus_metrics(
    request: &Request,
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> Response {
    match render_prometheus_metrics(router_tx, state) {
        Ok(metrics) => rouille::content_encoding::apply(
            request,
            Response::from_data(
                "text/plain; version=0.0.4; charset=utf-8",
                metrics.into_bytes(),
            )
            .with_unique_header("Vary", "Accept-Encoding")
            .with_additional_header("Cache-Control", "no-store"),
        ),
        Err(error) => api_status(503, &error.message),
    }
}

fn external_analysis_metrics_snapshot(
    state: &ServerState,
    health: &ServerHealthResponse,
) -> crate::metrics::ExternalAnalysisMetricsSnapshot {
    let publications = state.event_publications.metrics_snapshot();
    let rate_limits = state.event_rate_limit.metrics_snapshot();
    let subscriptions = state.event_subscriptions.metrics_snapshot();
    let queue = state.webrtc.api_event_queue_metrics_snapshot();
    crate::metrics::ExternalAnalysisMetricsSnapshot {
        sessions_active: queue.sessions_active,
        media_subscriptions_active: health.webrtc.multi_tracks as u64,
        event_subscriptions_active: subscriptions.active,
        event_subscription_starts: subscriptions.starts,
        event_subscription_rejections: subscriptions.rejections,
        event_subscription_deliveries: subscriptions.deliveries,
        event_subscription_sheds: subscriptions.sheds,
        event_delivery_queue_depth: queue.queue_depth,
        event_delivery_queue_depth_high_water: queue.queue_depth_high_water,
        event_delivery_pending_bytes: queue.pending_bytes,
        event_delivery_pending_bytes_high_water: queue.pending_bytes_high_water,
        event_deliveries_queued: queue.deliveries_queued,
        event_delivery_drops: queue.delivery_drops,
        event_publications_active: publications.active,
        event_publication_staged_bytes: publications.staged_bytes,
        event_publication_starts: publications.starts,
        event_publication_commits: publications.commits,
        event_publication_aborts: publications.aborts,
        event_publication_expirations: publications.expirations,
        event_publication_rejections: publications.rejections,
        event_publication_storage_failures: publications.storage_failures,
        event_publication_commit_latency_ms_p50: publications.commit_latency_ms_p50,
        event_publication_commit_latency_ms_p95: publications.commit_latency_ms_p95,
        publish_events_accepted: rate_limits.publish_events_accepted,
        publish_events_rate_limited: rate_limits.publish_events_rate_limited,
        event_publication_rate_limited: rate_limits.event_publication_rate_limited,
    }
}

fn access_metrics_snapshot(state: &ServerState) -> crate::metrics::AccessMetricsSnapshot {
    let now_ms = i64::try_from(unix_time_ms()).unwrap_or(i64::MAX);
    let active_credentials = state
        .access_manager
        .list_credentials()
        .into_iter()
        .filter(|credential| {
            !credential.disabled
                && credential.revoked_at_ms.is_none()
                && credential
                    .expires_at_ms
                    .is_none_or(|expires_at| expires_at > now_ms)
        })
        .count() as u64;
    crate::metrics::AccessMetricsSnapshot {
        authentication_successes: state
            .access_metrics
            .authentication_successes
            .load(Ordering::Relaxed),
        authentication_failures: state
            .access_metrics
            .authentication_failures
            .load(Ordering::Relaxed),
        authorization_denials: state
            .access_metrics
            .authorization_denials
            .load(Ordering::Relaxed),
        sessions_created: state
            .access_metrics
            .sessions_created
            .load(Ordering::Relaxed),
        sessions_revoked_or_expired: state
            .access_metrics
            .sessions_revoked_or_expired
            .load(Ordering::Relaxed),
        active_sessions: state
            .api_session_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len() as u64,
        active_credentials,
    }
}

fn camera_settings(
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> Vec<CameraSettings> {
    let entries = state.camera_entries();
    let health = server_health(router_tx, state)
        .cameras
        .into_iter()
        .map(|camera| (camera.id, camera.state.as_str().to_owned()))
        .collect::<HashMap<_, _>>();
    let mut configured = state.camera_config_path.as_ref().map_or_else(
        || {
            entries
                .iter()
                .map(|camera| camera.configuration.clone())
                .collect::<Vec<_>>()
        },
        |config_path| match config::load_cameras(config_path) {
            Ok(configs) => configs.into_values().flatten().collect::<Vec<_>>(),
            Err(error) => {
                tracing::warn!(%error, path = %config_path.display(), "unable to read persisted camera settings");
                entries
                    .iter()
                    .map(|camera| camera.configuration.clone())
                    .collect()
            }
        },
    );
    configured.sort_unstable_by_key(|camera| camera.ip);
    configured.dedup_by_key(|camera| camera.ip);
    configured
        .iter()
        .map(|config| {
            entries
                .iter()
                .find(|camera| camera.info.ip == config.ip.to_string())
                .map_or_else(
                    || {
                        camera_settings_entry(
                            config,
                            None,
                            health.get(&config.ip.to_string()).cloned(),
                            state.camera_config_path.as_deref(),
                        )
                    },
                    |camera| {
                        camera_settings_entry(
                            config,
                            Some(camera),
                            health.get(&camera.info.id).cloned(),
                            state.camera_config_path.as_deref(),
                        )
                    },
                )
        })
        .collect()
}

fn camera_settings_entry(
    configuration: &CameraConfig,
    camera: Option<&CameraEntry>,
    health: Option<String>,
    config_path: Option<&Path>,
) -> CameraSettings {
    CameraSettings {
        id: configuration.ip.to_string(),
        ip: configuration.ip.to_string(),
        display_name: configuration.display_name.clone(),
        manufacturer_override: configuration.manufacturer_override().map(str::to_owned),
        username_configured: !configuration.username.is_empty(),
        password_configured: !configuration.password.is_empty(),
        onvif_port: configuration.onvif_port,
        http_port: configuration.http_port,
        main_rtsp_url: camera_setting_for_output(
            config_path,
            configuration,
            "main_rtsp_url",
            configuration.main_rtsp_url.as_deref(),
        ),
        sub_rtsp_url: camera_setting_for_output(
            config_path,
            configuration,
            "sub_rtsp_url",
            configuration.sub_rtsp_url.as_deref(),
        ),
        uid_configured: configuration.uid.is_some(),
        backend: camera_backend_name(configuration.backend).to_owned(),
        transport: camera_transport_name(configuration.transport).to_owned(),
        record_generic_motion_events: configuration.record_generic_motion_events,
        recording_mode: match configuration.recording_mode {
            CameraRecordingMode::Off => "off",
            CameraRecordingMode::Sub => "sub",
            CameraRecordingMode::Main => "main",
            CameraRecordingMode::Both => "both",
            CameraRecordingMode::EventBoost => "event-boost",
            CameraRecordingMode::EventOnly => "event-only",
        }
        .to_owned(),
        event_recording_duration_secs: configuration.event_recording_duration_secs,
        event_pre_recording_duration_secs: configuration.event_pre_recording_duration_secs,
        event_recording_stream: configuration.event_recording_stream,
        recorded_audio: configuration.recorded_audio,
        live_audio: configuration.live_audio,
        health,
        model: camera.and_then(|camera| camera.info.model.clone()),
    }
}

fn camera_setting_for_output(
    config_path: Option<&Path>,
    configuration: &CameraConfig,
    key: &str,
    resolved: Option<&str>,
) -> Option<String> {
    let resolved = resolved?;
    config_path
        .and_then(|path| {
            config::camera_reference_or_value(path, configuration.ip, key, resolved).ok()
        })
        .or_else(|| Some(resolved.to_owned()))
}

fn discover_camera_settings(
    networks: Vec<ipnet::Ipv4Net>,
    subnets: Vec<u8>,
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    task: &camera_discovery::TaskHandle,
) -> Result<Vec<DiscoveredCameraSettings>, ControlCommandError> {
    let cancelled = task.cancellation_token();
    let discovered = match if networks.is_empty() {
        crate::cameras::discover_with_progress(
            Some(Duration::from_secs(5)),
            &subnets,
            &cancelled,
            |cameras| task.update(cameras),
        )
    } else {
        crate::cameras::discover_on_networks_with_progress(
            Some(Duration::from_secs(5)),
            &networks,
            &cancelled,
            |cameras| task.update(cameras),
        )
    } {
        Ok(discovered) => discovered,
        Err(error) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                format!("camera discovery failed: {error}"),
            ));
        }
    };
    Ok(present_discovered_cameras(discovered, router_tx, state))
}

fn present_discovered_cameras(
    discovered: Vec<crate::cameras::DiscoveredCamera>,
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
) -> Vec<DiscoveredCameraSettings> {
    let health = server_health(router_tx, state)
        .cameras
        .into_iter()
        .map(|camera| (camera.ip, camera.state.as_str().to_owned()))
        .collect::<HashMap<_, _>>();
    let configured = state
        .camera_entries()
        .into_iter()
        .map(|camera| camera.info.ip)
        .collect::<HashSet<_>>();
    discovered
        .into_iter()
        .map(|camera| {
            let catalog = camera.model.as_deref().and_then(|model| {
                let database = state.camera_database.as_deref()?;
                match database.match_camera(camera.brand, model) {
                    CameraMatch::Exact(catalog_camera) => {
                        let catalog_camera = *catalog_camera;
                        Some(DiscoveredCameraCatalog {
                            stream_hints: database.stream_hints(&catalog_camera.id, camera.ip),
                            camera: catalog_camera,
                        })
                    }
                    CameraMatch::Ambiguous | CameraMatch::Missing => None,
                }
            });
            let ip = camera.ip.to_string();
            DiscoveredCameraSettings {
                onvif_port: camera.onvif_urls.iter().find_map(|url| {
                    matches!(url.scheme(), "http" | "https")
                        .then(|| url.port_or_known_default())
                        .flatten()
                }),
                brand: camera.brand.to_owned(),
                name: camera.name,
                model: camera.model,
                sources: camera.sources.into_iter().map(str::to_owned).collect(),
                configured: configured.contains(&ip),
                health: health.get(&ip).cloned(),
                ip,
                catalog,
            }
        })
        .collect::<Vec<_>>()
}

fn validate_storage_destination(
    state: &ServerState,
    next: &StorageConfig,
    move_existing: bool,
) -> Result<(), ControlCommandError> {
    if next.named_volumes.is_some() {
        if move_existing {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "Use named-volume move controls to relocate stored objects",
            ));
        }
        return Ok(());
    }
    validate_raw_storage_destination(state, next, move_existing)
}

fn validate_raw_storage_destination(
    state: &ServerState,
    next: &StorageConfig,
    move_existing: bool,
) -> Result<(), ControlCommandError> {
    probe_storage_paths(next)?;
    let catalog_recording_bytes = state
        .catalog
        .as_ref()
        .and_then(|catalog| catalog.stats().ok())
        .map_or(0, |stats| stats.recording_bytes);
    let capacity = filesystem_capacity(
        &next.long_term_path,
        if next.long_term_path == state.storage_config.long_term_path || move_existing {
            catalog_recording_bytes
        } else {
            0
        },
    )
    .map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("storage filesystem is unavailable: {error}"),
        )
    })?;
    let safety = next.safety_policy().evaluate(capacity);
    if safety.critical_free_bytes > capacity.total_bytes
        || safety.warning_free_bytes > capacity.total_bytes
        || safety.recovery_free_bytes > capacity.total_bytes
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "storage headroom thresholds exceed destination filesystem capacity",
        ));
    }
    let reclaimable_bytes =
        if next.long_term_path == state.storage_config.long_term_path || move_existing {
            catalog_recording_bytes
        } else {
            0
        };
    if capacity.available_bytes.saturating_add(reclaimable_bytes) < safety.recovery_free_bytes {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "destination filesystem cannot provide the configured cleanup recovery headroom",
        ));
    }
    if move_existing
        && next.long_term_path != state.storage_config.long_term_path
        && capacity.available_bytes
            < catalog_recording_bytes.saturating_add(safety.critical_free_bytes)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "destination filesystem cannot hold indexed recordings and critical headroom",
        ));
    }
    Ok(())
}

fn probe_storage_paths(next: &StorageConfig) -> Result<(), ControlCommandError> {
    let mut probe_paths = HashSet::new();
    probe_paths.insert(next.medium_term_path.clone());
    probe_paths.insert(next.long_term_path.clone());
    probe_paths.insert(next.event_thumbnail_path.clone());
    probe_paths.insert(
        next.recording_catalog_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf(),
    );
    for path in probe_paths {
        if let Err(error) = storage_write_probe(&path) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("storage path is not writable: {error}"),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
fn save_runtime_settings(
    update: RuntimeSettingsUpdate,
    state: &ServerState,
) -> Result<RuntimeSettingsUpdateResponse, ControlCommandError> {
    save_runtime_settings_with_overrides(update, state, None, None)
}

fn save_runtime_settings_with_overrides(
    update: RuntimeSettingsUpdate,
    state: &ServerState,
    profile_override: Option<Option<config::StorageProfile>>,
    short_term_max_bytes_override: Option<u64>,
) -> Result<RuntimeSettingsUpdateResponse, ControlCommandError> {
    let Some(config_path) = &state.camera_config_path else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "settings persistence is unavailable",
        ));
    };
    let resolve = |field: &str, value: &str| {
        config::resolve_secret_references(config_path, value).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("{field} secret reference is invalid: {error}"),
            )
        })
    };
    if let Some(volumes) = &update.storage.named_volumes {
        config::validate_volume_configuration(config_path, volumes).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("invalid named-volume configuration: {error}"),
            )
        })?;
    }
    let resolved_host = resolve("host", &update.host)?;
    let Some(host) = normalize_server_host(&resolved_host) else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "host must be a nonempty address or hostname",
        ));
    };
    if update.port == 0 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "server port must be between 1 and 65535",
        ));
    }
    if server_bind_address(&host, update.port)
        .to_socket_addrs()
        .is_err()
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "host must resolve to an address",
        ));
    }
    if update.storage.write_buffer_bytes == 0
        || update.storage.write_buffer_bytes > MAX_WRITE_BUFFER_BYTES
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("write buffer size must be between 1 and {MAX_WRITE_BUFFER_BYTES} bytes"),
        ));
    }
    if update.storage.long_term_max_gb > u64::MAX / GIBIBYTE_BYTES {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "long-term storage limit is too large",
        ));
    }
    for (value, name) in [
        (update.storage.minimum_free_gb, "minimum free space"),
        (update.storage.warning_free_gb, "warning free space"),
        (update.storage.critical_free_gb, "critical free space"),
        (update.storage.cleanup_hysteresis_gb, "cleanup hysteresis"),
    ] {
        if value > u64::MAX / GIBIBYTE_BYTES {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                format!("{name} is too large"),
            ));
        }
    }
    if update.storage.event_thumbnail_max_mb > u64::MAX / MEBIBYTE_BYTES {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event thumbnail storage limit is too large",
        ));
    }
    let medium_term_path_value =
        resolve("medium-term storage path", &update.storage.medium_term_path)?;
    let Some(medium_term_path) = normalize_storage_path(&medium_term_path_value) else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "medium-term storage path must be nonempty and cannot contain NUL",
        ));
    };
    let long_term_path_value = resolve("long-term storage path", &update.storage.long_term_path)?;
    let Some(long_term_path) = normalize_storage_path(&long_term_path_value) else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "long-term storage path must be nonempty and cannot contain NUL",
        ));
    };
    let recording_catalog_path_value = resolve(
        "recording metadata database path",
        &update.storage.recording_catalog_path,
    )?;
    let Some(recording_catalog_path) = normalize_storage_path(&recording_catalog_path_value) else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "recording metadata database path must be nonempty and cannot contain NUL",
        ));
    };
    let event_thumbnail_path_value = resolve(
        "event thumbnail storage path",
        &update.storage.event_thumbnail_path,
    )?;
    let Some(event_thumbnail_path) = normalize_storage_path(&event_thumbnail_path_value) else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event thumbnail storage path must be nonempty and cannot contain NUL",
        ));
    };
    let recording_catalog_is_default = state.storage_config.recording_catalog_path
        == state.storage_config.long_term_path.join("recordings.db");
    let event_thumbnail_is_default = state.storage_config.event_thumbnail_path
        == state
            .storage_config
            .long_term_path
            .join(".event-thumbnails");
    let recording_catalog_path = settings_recording_catalog_path(
        state,
        recording_catalog_path,
        recording_catalog_is_default,
    )?;
    let event_thumbnail_path = (!event_thumbnail_is_default
        || Path::new(&event_thumbnail_path) != state.storage_config.event_thumbnail_path)
        .then_some(event_thumbnail_path);
    let preserved = preserved_storage_settings(config_path)?;
    let persisted_storage_config = StorageConfig::from_toml(&preserved);
    let (mut profile, mut short_term_max_bytes) =
        resolve_runtime_storage_profile(&preserved, &update.storage);
    if let Some(explicit_profile) = profile_override {
        profile = explicit_profile;
    }
    if let Some(explicit_max_bytes) = short_term_max_bytes_override {
        short_term_max_bytes = explicit_max_bytes;
    }
    let retention = match update.storage.retention {
        Some(Some(next)) => {
            next.validate().map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("invalid storage retention settings: {error}"),
                )
            })?;
            Some(next)
        }
        Some(None) => None,
        None => preserved.retention,
    };
    let effective_named_volumes = preserved
        .named_volumes
        .or_else(|| state.storage_config.named_volumes.clone());
    let mut settings = Config {
        host,
        port: update.port,
        storage: StorageToml {
            profile,
            archive: update.storage.archive,
            retention,
            medium_term_path: Some(medium_term_path),
            metadata: state.storage_config.metadata.clone(),
            named_volumes: effective_named_volumes,
            long_term_path: Some(long_term_path),
            recording_catalog_path,
            event_thumbnail_path,
            event_thumbnail_max_mb: update.storage.event_thumbnail_max_mb,
            short_term_secs: update.storage.short_term_secs,
            medium_term_secs: update.storage.medium_term_secs,
            flush_interval_secs: update.storage.flush_interval_secs,
            write_buffer_bytes: update.storage.write_buffer_bytes,
            short_term_max_bytes,
            long_term_max_gb: update.storage.long_term_max_gb,
            minimum_free_gb: update.storage.minimum_free_gb,
            maximum_used_percent: update.storage.maximum_used_percent,
            warning_free_gb: update.storage.warning_free_gb,
            critical_free_gb: update.storage.critical_free_gb,
            cleanup_hysteresis_gb: update.storage.cleanup_hysteresis_gb,
            pre_recording_stream_max_bytes: update.storage.pre_recording_stream_max_bytes,
            pre_recording_global_max_bytes: update.storage.pre_recording_global_max_bytes,
        },
        ..Config::default()
    };
    if let Err(error) = settings.storage.validate_safety_thresholds() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("invalid storage safety thresholds: {error}"),
        ));
    }
    if update.storage.named_volumes.is_none()
        && let Some(mut named_volumes) = settings.storage.named_volumes.take()
    {
        sync_named_volumes_with_storage_limits(
            &persisted_storage_config,
            &settings.storage,
            &mut named_volumes,
        );
        settings.storage.named_volumes = Some(named_volumes);
    }
    let next_storage_config = StorageConfig::from_toml(&settings.storage);
    let _config_update = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !update.expected_configuration_revision.is_empty() {
        let current = config::load_config(config_path).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("unable to verify current settings revision: {error}"),
            )
        })?;
        if !locked_revision_matches(
            config_path,
            &current,
            &update.expected_configuration_revision,
        ) {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Rejected,
                409,
                "runtime configuration changed after this editor was opened; reload before applying the draft",
            ));
        }
    }
    // Omitted archive settings stay unchanged in config.toml, so only Some(...) modifies or disables the target.
    if let Some(settings) = settings.storage.archive.as_ref() {
        let resolved =
            config::validate_archive_configuration(config_path, settings).map_err(|_| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "archive settings are invalid",
                )
            })?;
        storage_archive::validate_claim_recovery(state, Some(&resolved))?;
    }
    storage_volumes::settings::validate_removals(
        state,
        config_path,
        update.storage.named_volumes.as_ref(),
    )?;
    let migration = if update.move_existing_recordings {
        match StorageMigration::between_with_metadata(
            StorageMigrationPaths::new(
                &state.storage_config.medium_term_path,
                &state.storage_config.long_term_path,
                &state.storage_config.recording_catalog_path,
                &state.storage_config.event_thumbnail_path,
            ),
            StorageMigrationPaths::new(
                &next_storage_config.medium_term_path,
                &next_storage_config.long_term_path,
                &next_storage_config.recording_catalog_path,
                &next_storage_config.event_thumbnail_path,
            ),
        ) {
            Ok(migration) => migration,
            Err(error) => {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("invalid storage migration: {error}"),
                ));
            }
        }
    } else {
        None
    };
    validate_storage_destination(state, &next_storage_config, update.move_existing_recordings)?;
    let saved = match config::update_settings_with_volume_draft(
        config_path,
        &settings,
        migration.as_ref(),
        update.storage.named_volumes.as_ref(),
    ) {
        Ok(saved) => saved,
        Err(error) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("unable to save settings: {error}"),
            ));
        }
    };
    sync_catalog_volume_limits(state, saved.storage.named_volumes.as_ref());
    let camera_count = config::load_cameras(config_path)
        .map(|cameras| cameras.values().map(Vec::len).sum())
        .unwrap_or(state.config.camera_count);
    let storage = StorageConfig::from_toml(&saved.storage);
    Ok(RuntimeSettingsUpdateResponse {
        config: sanitized_config(&saved, &storage, camera_count, &state.camera_entries()),
        restart_required: true,
    })
}

fn locked_revision_matches(config_path: &Path, current: &Config, expected: &str) -> bool {
    expected == configuration_revision(current)
        || configuration::snapshot_revision_for_table(config_path, &current.source)
            .ok()
            .as_deref()
            == Some(expected)
}

fn validate_camera_events_with_secrets(
    config_path: &Path,
    ip: IpAddr,
    events: &crate::cameras::events::EventConfig,
) -> Result<(), ControlCommandError> {
    let mut resolved = events.clone();
    if let Some(url) = resolved.event_service_url.as_deref() {
        resolved.event_service_url = Some(
            config::resolve_secret_references(config_path, url).map_err(|error| {
                ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("invalid camera events secret reference: {error}"),
                )
            })?,
        );
    }
    resolved.validate(ip).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("invalid camera events configuration: {error}"),
        )
    })
}

pub(crate) fn merge_tapo_camera_config(
    base: Option<crate::cameras::tapo::TapoCameraConfig>,
    patch: crate::cameras::tapo::TapoCameraConfig,
) -> crate::cameras::tapo::TapoCameraConfig {
    let Some(mut merged) = base else {
        return patch;
    };
    if patch.protocol.is_some() {
        merged.protocol = patch.protocol;
    }
    if patch.control_port.is_some() {
        merged.control_port = patch.control_port;
    }
    if patch.media_port.is_some() {
        merged.media_port = patch.media_port;
    }
    if patch.media_backend.is_some() {
        merged.media_backend = patch.media_backend;
    }
    if patch.account_username.is_some() {
        merged.account_username = patch.account_username;
    }
    if patch.account_password.is_some() {
        merged.account_password = patch.account_password;
    }
    if patch.cloud_email.is_some() {
        merged.cloud_email = patch.cloud_email;
    }
    if patch.cloud_password.is_some() {
        merged.cloud_password = patch.cloud_password;
    }
    if patch.tls_mode.is_some() {
        merged.tls_mode = patch.tls_mode;
    }
    if patch.tls_sha256.is_some() {
        merged.tls_sha256 = patch.tls_sha256;
    }
    if patch.child_device_id.is_some() {
        merged.child_device_id = patch.child_device_id;
    }
    if patch.event_poll_interval_secs.is_some() {
        merged.event_poll_interval_secs = patch.event_poll_interval_secs;
    }
    if patch.ptz_step_ms.is_some() {
        merged.ptz_step_ms = patch.ptz_step_ms;
    }
    if patch.doorbell_listen_udp.is_some() {
        merged.doorbell_listen_udp = patch.doorbell_listen_udp;
    }
    if patch.dual_lens.is_some() {
        merged.dual_lens = patch.dual_lens;
    }
    if patch.media_channel.is_some() {
        merged.media_channel = patch.media_channel;
    }
    merged
}

fn resolve_merged_tapo_update(
    config_path: &Path,
    existing: Option<crate::cameras::tapo::TapoCameraConfig>,
    incoming: Option<Option<crate::cameras::tapo::TapoCameraConfig>>,
) -> Result<Option<crate::cameras::tapo::TapoCameraConfig>, ControlCommandError> {
    let Some(opt) = incoming else {
        return Ok(existing);
    };
    let Some(patch) = opt else {
        return Ok(None);
    };
    let mut merged = merge_tapo_camera_config(existing, patch);
    merged.account_username = resolve_optional_setting_secret(
        config_path,
        "tapo.account_username",
        merged.account_username.map(Some),
    )?
    .flatten();
    merged.account_password = resolve_optional_setting_secret(
        config_path,
        "tapo.account_password",
        merged.account_password.map(Some),
    )?
    .flatten();
    merged.cloud_email = resolve_optional_setting_secret(
        config_path,
        "tapo.cloud_email",
        merged.cloud_email.map(Some),
    )?
    .flatten();
    merged.cloud_password = resolve_optional_setting_secret(
        config_path,
        "tapo.cloud_password",
        merged.cloud_password.map(Some),
    )?
    .flatten();
    Ok(Some(merged))
}

fn sync_catalog_volume_limits(
    state: &ServerState,
    named_volumes: Option<&crate::storage::volumes::VolumeConfiguration>,
) {
    let (Some(catalog), Some(volumes)) = (state.catalog.as_ref(), named_volumes) else {
        return;
    };
    for volume in &volumes.volumes {
        let minimum_free_bytes = volume.minimum_free_bytes.max(volume.critical_free_bytes);
        if let Err(error) =
            catalog.volume_location(crate::storage::catalog::locations::Request::UpdateLimits {
                volume: volume.id.to_string(),
                limit_bytes: volume.capacity_bytes,
                minimum_free_bytes,
            })
        {
            tracing::warn!(
                volume_id = %volume.id,
                %error,
                "failed to sync storage_volume_bindings limits in catalog"
            );
        }
    }
}

fn sync_named_volumes_with_storage_limits(
    current_storage: &StorageConfig,
    next_storage: &StorageToml,
    named_volumes: &mut crate::storage::volumes::VolumeConfiguration,
) {
    use crate::storage::volumes::VolumeRole;

    let old_policy = current_storage.safety_policy();
    let new_policy = StorageConfig::from_toml(next_storage).safety_policy();
    let old_long_term_gb = current_storage.long_term_max_bytes / GIBIBYTE_BYTES;
    if next_storage.long_term_max_gb != old_long_term_gb {
        let recording_indices: Vec<_> = named_volumes
            .volumes
            .iter()
            .enumerate()
            .filter(|(_, volume)| {
                volume
                    .roles
                    .iter()
                    .any(|role| matches!(role, VolumeRole::Active | VolumeRole::Archive))
            })
            .map(|(index, _)| index)
            .collect();
        if let [index] = recording_indices.as_slice() {
            named_volumes.volumes[*index].capacity_bytes = (next_storage.long_term_max_gb != 0)
                .then(|| next_storage.long_term_max_gb.saturating_mul(GIBIBYTE_BYTES));
        }
    }
    let old_thumbnail_mb = current_storage.event_thumbnail_max_bytes / MEBIBYTE_BYTES;
    if next_storage.event_thumbnail_max_mb != old_thumbnail_mb {
        let thumbnail_indices: Vec<_> = named_volumes
            .volumes
            .iter()
            .enumerate()
            .filter(|(_, volume)| volume.roles.contains(&VolumeRole::Thumbnail))
            .map(|(index, _)| index)
            .collect();
        if let [index] = thumbnail_indices.as_slice() {
            named_volumes.volumes[*index].capacity_bytes =
                (next_storage.event_thumbnail_max_mb != 0).then(|| {
                    next_storage
                        .event_thumbnail_max_mb
                        .saturating_mul(MEBIBYTE_BYTES)
                });
        }
    }
    for volume in &mut named_volumes.volumes {
        if volume.minimum_free_bytes == old_policy.minimum_free_bytes {
            volume.minimum_free_bytes = new_policy.minimum_free_bytes;
        }
        if volume.warning_free_bytes == old_policy.warning_free_bytes {
            volume.warning_free_bytes = new_policy.warning_free_bytes;
        }
        if volume.critical_free_bytes == old_policy.critical_free_bytes {
            volume.critical_free_bytes = new_policy.critical_free_bytes;
        }
    }
}

fn settings_recording_catalog_path(
    state: &ServerState,
    path: String,
    is_default: bool,
) -> Result<Option<String>, ControlCommandError> {
    if state.storage_config.metadata.is_some() {
        if Path::new(&path) != state.storage_config.recording_catalog_path {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Rejected,
                409,
                "Managed metadata requires a confirmed relocation",
            ));
        }
        Ok(None)
    } else {
        Ok(
            (!is_default || Path::new(&path) != state.storage_config.recording_catalog_path)
                .then_some(path),
        )
    }
}

fn preserved_storage_settings(path: &Path) -> Result<StorageToml, ControlCommandError> {
    config::load_config(path)
        .map(|config| config.storage)
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "Cannot preserve storage settings from the current configuration",
            )
        })
}

fn resolve_runtime_storage_profile(
    current: &StorageToml,
    next: &RuntimeStorageSettingsUpdate,
) -> (Option<config::StorageProfile>, u64) {
    let buffering_changed = current.short_term_secs != next.short_term_secs
        || current.medium_term_secs != next.medium_term_secs
        || current.flush_interval_secs != next.flush_interval_secs
        || current.write_buffer_bytes != next.write_buffer_bytes
        || current.pre_recording_stream_max_bytes != next.pre_recording_stream_max_bytes
        || current.pre_recording_global_max_bytes != next.pre_recording_global_max_bytes;
    if !buffering_changed {
        return (current.profile, current.short_term_max_bytes);
    }
    config::StorageProfile::match_runtime_settings(
        next.short_term_secs,
        next.medium_term_secs,
        next.flush_interval_secs,
        next.write_buffer_bytes,
        next.pre_recording_stream_max_bytes,
        next.pre_recording_global_max_bytes,
    )
    .map_or(
        (
            Some(config::StorageProfile::Custom),
            current.short_term_max_bytes,
        ),
        |profile| (Some(profile), profile.settings().short_term_max_bytes),
    )
}

fn save_camera_settings(
    update: CameraSettingsUpdate,
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    camera_id: &str,
) -> Result<CameraSettingsUpdateResponse, ControlCommandError> {
    if recorded_audio_settings::only(&update) {
        return recorded_audio_settings::save(&update, state, camera_id);
    }
    save_camera_connection_settings(update, router_tx, state, camera_id)
}

fn save_camera_connection_settings(
    mut update: CameraSettingsUpdate,
    router_tx: &FacadeSender<RouterMessage>,
    state: &ServerState,
    camera_id: &str,
) -> Result<CameraSettingsUpdateResponse, ControlCommandError> {
    let Ok(ip) = camera_id.parse::<IpAddr>() else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "camera ID must be an IP address",
        ));
    };
    if update.onvif_port == Some(Some(0)) || update.http_port == Some(Some(0)) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "camera ports must be between 1 and 65535",
        ));
    }
    let Some(config_path) = &state.camera_config_path else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "camera configuration persistence is unavailable",
        ));
    };
    let _config_update = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current_cfg = config::load_config(config_path).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to load camera configuration revision: {error}"),
        )
    })?;
    let current_revision = configuration_revision(&current_cfg);
    if !update.expected_configuration_revision.is_empty()
        && !locked_revision_matches(
            config_path,
            &current_cfg,
            &update.expected_configuration_revision,
        )
    {
        return Err(configuration::revision_conflict(
            &current_revision,
            "camera configuration changed after this editor was opened; reload current values before retrying",
        ));
    }
    let credential_defaults = config::load_camera_defaults(config_path).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to load camera credential defaults: {error}"),
        )
    })?;
    let submitted_username = update.username.clone();
    let submitted_password = update.password.clone();
    let submitted_main_rtsp_url = update.main_rtsp_url.clone().flatten();
    let submitted_sub_rtsp_url = update.sub_rtsp_url.clone().flatten();
    let submitted_uid = update.uid.clone().flatten();
    update.username = update
        .username
        .map(|value| resolve_setting_secret(config_path, "username", &value))
        .transpose()?;
    update.password = update
        .password
        .map(|value| resolve_setting_secret(config_path, "password", &value))
        .transpose()?;
    update.main_rtsp_url =
        resolve_optional_setting_secret(config_path, "main RTSP URL", update.main_rtsp_url)?;
    update.sub_rtsp_url =
        resolve_optional_setting_secret(config_path, "sub RTSP URL", update.sub_rtsp_url)?;
    update.uid = resolve_optional_setting_secret(config_path, "UID", update.uid)?;
    let persisted = match config::load_cameras(config_path) {
        Ok(cameras) => cameras
            .into_values()
            .flatten()
            .find(|camera| camera.ip == ip),
        Err(error) => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("unable to load camera configuration: {error}"),
            ));
        }
    };
    let existing = state.camera(camera_id);
    let existing_config =
        persisted.or_else(|| existing.as_ref().map(|camera| camera.configuration.clone()));
    let is_new_camera = existing_config.is_none();
    let username = nonempty_setting(update.username)
        .or_else(|| {
            existing_config
                .as_ref()
                .map(|camera| camera.username.clone())
        })
        .or_else(|| nonempty_setting(Some(credential_defaults.username.clone())));
    let password = nonempty_setting(update.password)
        .or_else(|| {
            existing_config
                .as_ref()
                .map(|camera| camera.password.clone())
        })
        .or_else(|| nonempty_setting(Some(credential_defaults.password.clone())));
    let (Some(username), Some(password)) = (username, password) else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "username and password are required for a new camera",
        ));
    };
    let display_name = update.display_name.map_or_else(
        || {
            existing_config
                .as_ref()
                .and_then(|camera| camera.display_name.clone())
        },
        |display_name| display_name.and_then(|display_name| normalize_display_name(&display_name)),
    );
    let manufacturer = match update.manufacturer {
        Some(Some(manufacturer)) => {
            let normalized = normalize_manufacturer(&manufacturer);
            if normalized.is_none() && !manufacturer.trim().is_empty() {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "manufacturer must be at most 120 printable characters",
                ));
            }
            normalized
        }
        Some(None) => None,
        None => existing_config
            .as_ref()
            .and_then(|camera| camera.manufacturer.clone()),
    };
    let main_rtsp_url = match update.main_rtsp_url {
        Some(url) => match normalize_rtsp_url(url) {
            Ok(url) => url,
            Err(error) => {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("main RTSP URL {error}"),
                ));
            }
        },
        None => existing_config
            .as_ref()
            .and_then(|camera| camera.main_rtsp_url.clone()),
    };
    let sub_rtsp_url = match update.sub_rtsp_url {
        Some(url) => match normalize_rtsp_url(url) {
            Ok(url) => url,
            Err(error) => {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    format!("sub RTSP URL {error}"),
                ));
            }
        },
        None => existing_config
            .as_ref()
            .and_then(|camera| camera.sub_rtsp_url.clone()),
    };
    let replace_events = update.events.is_some();
    let events = match update.events {
        Some(Some(next_events)) => {
            validate_camera_events_with_secrets(config_path, ip, &next_events)?;
            next_events
        }
        Some(None) => crate::cameras::events::EventConfig::default(),
        None => existing_config
            .as_ref()
            .map(|camera| camera.events.clone())
            .unwrap_or_default(),
    };
    let rename_to = match update.name.as_ref() {
        Some(Some(raw_name)) => {
            let trimmed = raw_name.trim();
            if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "camera name must contain printable text",
                ));
            }
            Some(trimmed.to_owned())
        }
        Some(None) if existing_config.is_some() => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "cannot clear the storage key name of an existing camera",
            ));
        }
        Some(None) | None => None,
    };
    let name = rename_to.clone().or_else(|| {
        existing_config
            .as_ref()
            .and_then(|camera| camera.name.clone())
    });
    let submitted_tapo = update.tapo.clone();
    let resolved_tapo = resolve_merged_tapo_update(
        config_path,
        existing_config.as_ref().and_then(|c| c.tapo.clone()),
        update.tapo,
    )?;
    let mut config = CameraConfig {
        events,
        ip,
        name,
        display_name,
        manufacturer,
        username,
        password,
        onvif_port: update.onvif_port.unwrap_or_else(|| {
            existing_config
                .as_ref()
                .and_then(|camera| camera.onvif_port)
        }),
        http_port: update
            .http_port
            .unwrap_or_else(|| existing_config.as_ref().and_then(|camera| camera.http_port)),
        main_rtsp_url,
        sub_rtsp_url,
        uid: update.uid.map_or_else(
            || {
                existing_config
                    .as_ref()
                    .and_then(|camera| camera.uid.clone())
            },
            |uid| uid.and_then(|uid| nonempty_setting(Some(uid))),
        ),
        backend: update
            .backend
            .or_else(|| existing_config.as_ref().map(|camera| camera.backend))
            .unwrap_or_default(),
        transport: update
            .transport
            .or_else(|| existing_config.as_ref().map(|camera| camera.transport))
            .unwrap_or_default(),
        record_generic_motion_events: update
            .record_generic_motion_events
            .or_else(|| {
                existing_config
                    .as_ref()
                    .map(|camera| camera.record_generic_motion_events)
            })
            .unwrap_or_default(),
        recording_mode: update
            .recording_mode
            .or_else(|| existing_config.as_ref().map(|camera| camera.recording_mode))
            .unwrap_or_default(),
        event_pre_recording_duration_secs: update
            .event_pre_recording_duration_secs
            .or_else(|| {
                existing_config
                    .as_ref()
                    .map(|camera| camera.event_pre_recording_duration_secs)
            })
            .or(credential_defaults.event_pre_recording_duration_secs)
            .unwrap_or_default(),
        event_recording_stream: update
            .event_recording_stream
            .or_else(|| {
                existing_config
                    .as_ref()
                    .map(|camera| camera.event_recording_stream)
            })
            .or(credential_defaults.event_recording_stream)
            .unwrap_or_default(),
        event_recording_duration_secs: update
            .event_recording_duration_secs
            .or_else(|| {
                existing_config
                    .as_ref()
                    .map(|camera| camera.event_recording_duration_secs)
            })
            .unwrap_or(60),
        live_audio: recorded_audio_settings::validated(
            update
                .live_audio
                .or_else(|| existing_config.as_ref().map(|c| c.live_audio))
                .unwrap_or_default(),
        )?,
        recorded_audio: recorded_audio_settings::merged(
            update.recorded_audio,
            existing_config.as_ref(),
        )?,
        tapo: resolved_tapo,
    };
    if config.event_pre_recording_duration_secs > 30 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event pre-recording duration must be between 0 and 30 seconds",
        ));
    }
    if config.event_recording_duration_secs == 0 || config.event_recording_duration_secs > 3_600 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "event recording duration must be between 1 and 3600 seconds",
        ));
    }
    let mut persisted_config = config.clone();
    for (submitted, persisted) in [
        (submitted_username, &mut persisted_config.username),
        (submitted_password, &mut persisted_config.password),
    ] {
        if let Some(reference) = submitted.filter(|value| config::contains_secret_reference(value))
        {
            *persisted = reference;
        }
    }
    for (submitted, persisted) in [
        (submitted_main_rtsp_url, &mut persisted_config.main_rtsp_url),
        (submitted_sub_rtsp_url, &mut persisted_config.sub_rtsp_url),
        (submitted_uid, &mut persisted_config.uid),
    ] {
        if let Some(reference) = submitted.filter(|value| config::contains_secret_reference(value))
        {
            *persisted = Some(reference);
        }
    }
    if let Some(Some(raw_tapo)) = submitted_tapo
        && let Some(persisted_tapo) = persisted_config.tapo.as_mut()
    {
        for (submitted, persisted) in [
            (
                raw_tapo.account_username,
                &mut persisted_tapo.account_username,
            ),
            (
                raw_tapo.account_password,
                &mut persisted_tapo.account_password,
            ),
            (raw_tapo.cloud_email, &mut persisted_tapo.cloud_email),
            (raw_tapo.cloud_password, &mut persisted_tapo.cloud_password),
        ] {
            if let Some(reference) =
                submitted.filter(|value| config::contains_secret_reference(value))
            {
                *persisted = Some(reference);
            }
        }
    }
    let persisted_name = config::upsert_camera_with_options(
        config_path,
        &persisted_config,
        replace_events,
        rename_to.as_deref(),
    )
    .map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to save camera configuration: {error}"),
        )
    })?;
    sharing::refresh_sources(state, config_path)?;
    config.name = Some(persisted_name);
    let started_config = start_runtime_camera(state, &config, !is_new_camera, true);
    let dynamically_started = started_config.is_some();
    if let Some(started_config) = started_config {
        config = started_config;
    }
    let health = server_health(router_tx, state)
        .cameras
        .into_iter()
        .find(|camera| camera.ip == config.ip.to_string())
        .map(|camera| camera.state.as_str().to_owned());
    let health = if dynamically_started && health.as_deref().is_none_or(|state| state == "offline")
    {
        Some("starting".to_owned())
    } else {
        health
    };
    let camera = camera_settings_entry(&config, existing.as_ref(), health, Some(config_path));
    Ok(CameraSettingsUpdateResponse {
        camera,
        restart_required: !dynamically_started,
        configuration_revision: camera_configuration_revision(state)?,
    })
}

fn resolve_optional_setting_secret(
    config_path: &Path,
    field: &str,
    value: Option<Option<String>>,
) -> Result<Option<Option<String>>, ControlCommandError> {
    value
        .map(|value| {
            value
                .map(|value| resolve_setting_secret(config_path, field, &value))
                .transpose()
        })
        .transpose()
}

fn resolve_setting_secret(
    config_path: &Path,
    field: &str,
    value: &str,
) -> Result<String, ControlCommandError> {
    config::resolve_secret_references(config_path, value).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("{field} secret reference is invalid: {error}"),
        )
    })
}

fn start_runtime_camera(
    state: &ServerState,
    config: &CameraConfig,
    restart: bool,
    persist_prepared: bool,
) -> Option<CameraConfig> {
    let Some(runtime) = &state.camera_runtime else {
        return None;
    };
    let configured = HashMap::from([("runtime".to_owned(), vec![config.clone()])]);
    let mut cameras = if config.backend == CameraBackend::ReoProto || config.has_manual_rtsp_urls()
    {
        crate::cameras::configured_cameras(&configured)
    } else {
        crate::cameras::query_cameras(&configured)
    };
    let Some(camera) = cameras.remove(&config.ip) else {
        tracing::warn!(ip = %config.ip, "new camera could not be prepared for a live start");
        return None;
    };
    let Some(config_path) = &state.camera_config_path else {
        tracing::warn!(ip = %config.ip, "new camera configuration cannot be persisted");
        return None;
    };
    if persist_prepared && let Err(error) = config::upsert_camera(config_path, &camera.config) {
        tracing::warn!(ip = %config.ip, %error, "discovered camera endpoints could not be persisted");
        return None;
    }
    let before_start = match refresh_runtime_profile_camera_ids(state, config_path) {
        Ok(profile_privacy) => profile_privacy,
        Err(error) => {
            tracing::warn!(ip = %config.ip, %error, "camera profile identity could not be applied live");
            return None;
        }
    };
    let groups = runtime_camera_groups(config_path, camera.config.ip)?;
    if let Err(error) = state.update_volume_groups(camera.config.ip, Some(groups.clone())) {
        tracing::error!(ip = %camera.config.ip, %error, "camera cannot start with an unavailable volume group registry");
        return None;
    }
    let mut entry = camera_entry(&camera.config, Some(&camera));
    entry.groups = groups;
    if state.sleep_when_idle_ips.contains(&entry.configuration.ip)
        && ServerState::is_reolink_battery_capable(&entry)
    {
        entry.sleep_when_idle = true;
    }
    let privacy_suspended = state
        .privacy
        .decision(&entry.info.id, chrono::Utc::now())
        .is_ok_and(|(active, _)| active)
        && state
            .privacy
            .schedule(&entry.info.id)
            .is_some_and(|schedule| !schedule.keep_camera_connected);
    if !privacy_suspended {
        // Start per-camera session grace before exposing the entry so /api/health projects Starting, not Stale.
        state.health.note_session_started(camera.config.ip);
    }
    // A queued start may outlive this request. Future schedule transitions need the saved endpoints.
    state.activate_camera_entry(entry);
    let runtime_result = if restart {
        runtime.restart_camera(camera.clone())
    } else {
        runtime.start_camera(camera.clone())
    };
    if let Err(error) = runtime_result {
        tracing::warn!(ip = %config.ip, %error, "camera configuration could not be applied live");
        return None;
    }
    if let Err(error) = before_start.confirm_after_start(state, config_path) {
        tracing::warn!(ip = %config.ip, %error, "camera profile privacy could not finish its transition");
        return None;
    }
    Some(camera.config)
}

struct RuntimeCameraProfileRefresh {
    fingerprint: [u8; 32],
    registry: crate::profiles::ProfileRegistry,
    ids: crate::keeppeek::CameraProfileIds,
    applications: Vec<crate::profiles::CameraRuntimeApplication>,
}

impl RuntimeCameraProfileRefresh {
    fn confirm_after_start(&self, state: &ServerState, path: &Path) -> anyhow::Result<()> {
        let config = config::load_config(path)?;
        anyhow::ensure!(
            config.runtime_profiles == self.registry
                && state_store::profiles::camera_fingerprint(&config)? == self.fingerprint,
            "camera or profile configuration changed during restart"
        );
        let runtime = state
            .camera_runtime
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("camera runtime is unavailable"))?;
        let observations = runtime.set_runtime_profiles_with_camera_ids(
            self.registry.clone(),
            config.camera_profile_identities()?,
        )?;
        state_store::profiles::apply_confirmed_privacy(
            state,
            &self.registry,
            &self.ids,
            &observations,
            None,
        )
    }

    fn apply(&self, state: &ServerState, stopped: Option<IpAddr>) -> anyhow::Result<()> {
        state_store::profiles::apply_confirmed_privacy(
            state,
            &self.registry,
            &self.ids,
            &self.applications,
            stopped,
        )
    }
}

fn refresh_runtime_profile_camera_ids(
    state: &ServerState,
    config_path: &Path,
) -> anyhow::Result<RuntimeCameraProfileRefresh> {
    let configuration = config::load_config(config_path)?;
    sharing::update_sources(state, &configuration)?;
    let identities = configuration.camera_profile_identities()?;
    sync_homekit_camera_targets(state, &configuration, &identities);
    sync_event_forwarder_cameras(state);
    let profile_camera_ids = crate::keeppeek::CameraProfileIds::new(identities.clone())?;
    let next_privacy = profile_camera_ids.privacy_overrides(&configuration.runtime_profiles);
    let mut restrictive_privacy = state.privacy.profile_overrides_snapshot();
    for (source, enforced) in &next_privacy {
        restrictive_privacy
            .entry(source.clone())
            .and_modify(|previous| *previous |= *enforced)
            .or_insert(*enforced);
    }
    state
        .privacy
        .replace_profile_overrides(restrictive_privacy)?;
    let applications = if let Some(runtime) = &state.camera_runtime {
        runtime.set_runtime_profiles_with_camera_ids(
            configuration.runtime_profiles.clone(),
            identities,
        )?
    } else {
        Vec::new()
    };
    Ok(RuntimeCameraProfileRefresh {
        fingerprint: state_store::profiles::camera_fingerprint(&configuration)?,
        registry: configuration.runtime_profiles,
        ids: profile_camera_ids,
        applications,
    })
}

fn sync_homekit_camera_targets(
    state: &ServerState,
    configuration: &crate::config::Config,
    identities: &std::collections::BTreeMap<IpAddr, String>,
) {
    let Some(homekit) = &state.homekit else {
        return;
    };
    let live_entries = state
        .cameras
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let configured_groups = configuration.camera_configurations().unwrap_or_default();
    let mut configured_by_ip = std::collections::HashMap::new();
    for group in configured_groups.values() {
        for cam in group {
            configured_by_ip.insert(cam.ip, cam);
        }
    }
    let mut targets = Vec::with_capacity(identities.len());
    for (ip, profile_identity) in identities {
        let camera_id = ip.to_string();
        let cfg_cam = configured_by_ip.get(ip).copied();
        let entry = live_entries
            .iter()
            .find(|item| item.configuration.ip == *ip);
        let camera_name = cfg_cam
            .and_then(|cam| cam.name.as_deref())
            .or_else(|| entry.and_then(|item| item.info.name.as_deref()))
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map_or_else(|| camera_id.clone(), ToOwned::to_owned);
        let manufacturer = entry
            .and_then(|item| {
                item.info
                    .manufacturer
                    .as_deref()
                    .or(item.reported_manufacturer.as_deref())
            })
            .or_else(|| cfg_cam.and_then(|cam| cam.manufacturer.as_deref()))
            .unwrap_or("KeepPeek")
            .to_owned();
        let model = entry
            .and_then(|item| item.info.model.as_deref())
            .unwrap_or("IP Camera")
            .to_owned();
        let serial_number = entry
            .and_then(|item| item.info.serial_number.as_deref())
            .unwrap_or(profile_identity)
            .to_owned();
        let firmware_revision = entry
            .and_then(|item| item.info.firmware_version.as_deref())
            .unwrap_or(env!("CARGO_PKG_VERSION"))
            .to_owned();
        targets.push(crate::homekit::HomeKitCameraTarget {
            profile_identity: profile_identity.clone(),
            camera_id,
            camera_ip: *ip,
            camera_name,
            manufacturer,
            model,
            serial_number,
            firmware_revision,
        });
    }
    if let Err(error) = homekit.apply_config(homekit.config(), Some(targets)) {
        tracing::warn!(%error, "failed to sync HomeKit camera targets after camera update");
    }
}

fn sync_event_forwarder_cameras(state: &ServerState) {
    let Some(event_forwarder) = &state.event_forwarder else {
        return;
    };
    let cameras = state
        .cameras
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|entry| crate::event_forwarder::DiscoveryCamera {
            source_id: entry.info.id.clone(),
            display_name: entry
                .info
                .name
                .clone()
                .filter(|name| !name.trim().is_empty())
                .unwrap_or_else(|| entry.info.id.clone()),
            manufacturer: entry
                .info
                .manufacturer
                .clone()
                .or_else(|| entry.reported_manufacturer.clone()),
            model: entry.info.model.clone(),
        })
        .collect();
    event_forwarder.sync_cameras(cameras);
}

fn runtime_camera_groups(config_path: &Path, camera_ip: IpAddr) -> Option<Vec<String>> {
    let configured = match config::load_cameras(config_path) {
        Ok(configured) => configured,
        Err(_) => {
            tracing::warn!("camera group membership could not be loaded for a live start");
            return None;
        }
    };
    let mut groups = configured
        .into_iter()
        .filter_map(|(group, cameras)| {
            cameras
                .iter()
                .any(|camera| camera.ip == camera_ip)
                .then_some(group)
        })
        .collect::<Vec<_>>();
    if groups.is_empty() {
        tracing::warn!("camera configuration has no group membership for a live start");
        return None;
    }
    groups.sort_unstable();
    Some(groups)
}

fn delete_camera_settings(
    state: &ServerState,
    camera_id: &str,
    expected_configuration_revision: &str,
) -> Result<String, ControlCommandError> {
    let Ok(ip) = camera_id.parse::<IpAddr>() else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "camera ID must be an IP address",
        ));
    };
    let Some(config_path) = &state.camera_config_path else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "camera configuration persistence is unavailable",
        ));
    };
    let _config_update = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let current_cfg = config::load_config(config_path).map_err(|error| {
        ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to load camera configuration revision: {error}"),
        )
    })?;
    let current_revision = configuration_revision(&current_cfg);
    if !expected_configuration_revision.is_empty()
        && !locked_revision_matches(config_path, &current_cfg, expected_configuration_revision)
        && configured_camera_present(config_path, ip)?
    {
        return Err(configuration::revision_conflict(
            &current_revision,
            "camera configuration changed before removal; reload current values before retrying",
        ));
    }
    camera_metadata::forget_removed_audio(state, camera_id);
    reconcile_removed_camera(state, config_path, ip)?;
    sharing::refresh_sources(state, config_path)?;
    camera_configuration_revision(state)
}

fn configured_camera_present(config_path: &Path, ip: IpAddr) -> Result<bool, ControlCommandError> {
    config::load_cameras(config_path)
        .map(|groups| groups.values().flatten().any(|camera| camera.ip == ip))
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                "unable to read camera configuration",
            )
        })
}

fn reconcile_removed_camera(
    state: &ServerState,
    config_path: &Path,
    ip: IpAddr,
) -> Result<(), ControlCommandError> {
    if let Some(runtime) = &state.camera_runtime {
        runtime.stop_camera(ip).map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "camera stop could not be confirmed; retry removal after its workers retire",
            )
        })?;
    }
    // Keep the camera and privacy holds retryable until camera stop completes.
    if configured_camera_present(config_path, ip)? {
        config::remove_camera(config_path, ip).map_err(|error| {
            ControlCommandError::new(
                proto::ErrorCode::Internal,
                500,
                format!("unable to remove camera configuration: {error}"),
            )
        })?;
    }
    state
        .cameras
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .retain(|entry| entry.configuration.ip != ip);
    state.health.remove(ip);
    state.camera_snapshots.evict(&ip.to_string());
    state.webrtc.live().reset_camera(ip);
    refresh_runtime_profile_camera_ids(state, config_path)
        .and_then(|refresh| refresh.apply(state, Some(ip)))
        .map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "camera was removed but profile reconciliation could not be confirmed; retry removal",
            )
        })?;
    state.webrtc.remove_live_audio(ip);
    state.update_volume_groups(ip, None).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "camera was removed but its volume group registry is unavailable",
        )
    })?;
    Ok(())
}

fn nonempty_setting(value: Option<String>) -> Option<String> {
    value.and_then(|value| {
        let value = value.trim();
        (!value.is_empty()).then(|| value.to_owned())
    })
}

fn deserialize_optional_string_setting<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

fn normalize_display_name(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && !value.chars().any(char::is_control)).then(|| value.to_owned())
}

fn normalize_server_host(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()
        && value.len() <= 255
        && !value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace()))
    .then(|| value.to_owned())
}

fn normalize_storage_path(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && !value.contains('\0')).then(|| value.to_owned())
}

fn normalize_rtsp_url(value: Option<String>) -> Result<Option<String>, &'static str> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let url = Url::parse(value).map_err(|_| "must be a valid RTSP URL")?;
    if url.scheme() != "rtsp" || url.host_str().is_none() {
        return Err("must use the rtsp scheme and include a host");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must use the configured camera username and password");
    }
    Ok(Some(value.to_owned()))
}

fn server_bind_address(host: &str, port: u16) -> String {
    let host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    };
    format!("{host}:{port}")
}

fn normalize_manufacturer(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty() && value.chars().count() <= 120 && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

fn set_camera_manufacturer(
    state: &ServerState,
    camera_id: &str,
    manufacturer: Option<String>,
) -> Result<CameraInfo, ControlCommandError> {
    let Some(camera) = state.camera(camera_id) else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "camera not found",
        ));
    };
    let manufacturer = match manufacturer {
        Some(manufacturer) => {
            let normalized = normalize_manufacturer(&manufacturer);
            if normalized.is_none() && !manufacturer.trim().is_empty() {
                return Err(ControlCommandError::new(
                    proto::ErrorCode::InvalidRequest,
                    400,
                    "manufacturer must be at most 120 printable characters",
                ));
            }
            normalized
        }
        None => None,
    };
    let Some(config_path) = &state.camera_config_path else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "camera configuration persistence is unavailable",
        ));
    };
    let Ok(camera_ip) = camera.info.ip.parse::<IpAddr>() else {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "camera has an invalid IP address",
        ));
    };

    let _config_update = state
        .config_update
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Err(error) =
        config::set_camera_manufacturer(config_path, camera_ip, manufacturer.as_deref())
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            format!("unable to save manufacturer override: {error}"),
        ));
    }
    {
        let mut overrides = state
            .manufacturer_overrides
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &manufacturer {
            Some(manufacturer) => {
                overrides.insert(camera.info.id.clone(), manufacturer.clone());
            }
            None => {
                overrides.remove(&camera.info.id);
            }
        }
    }
    let mut updated_config = None;
    {
        let mut cameras = state
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = cameras
            .iter_mut()
            .find(|entry| entry.info.id == camera.info.id)
        {
            entry.configuration.manufacturer.clone_from(&manufacturer);
            updated_config = Some(entry.configuration.clone());
        }
    }
    state.webrtc.refresh_camera_capabilities(&camera.info.id);
    if let Some(config) = updated_config {
        state.enrich_camera_metadata_in_background(vec![config]);
    }

    let refreshed = state.camera(&camera.info.id).unwrap_or(camera);
    Ok(state.camera_info(&refreshed))
}

#[cfg(test)]
fn motion_detection_status(camera: &CameraEntry) -> MotionDetection {
    camera_control::status(camera, &[])
}

fn set_camera_motion(
    state: &ServerState,
    camera_id: &str,
    enabled: bool,
    detection_type: Option<&str>,
) -> Result<MotionDetection, ControlCommandError> {
    camera_control::set_motion(state, camera_id, enabled, detection_type)
}

const fn camera_backend_name(backend: CameraBackend) -> &'static str {
    match backend {
        CameraBackend::Auto => "auto",
        CameraBackend::Retina => "retina",
        CameraBackend::ReoProto => "reo-proto",
    }
}

const fn camera_transport_name(transport: CameraTransport) -> &'static str {
    match transport {
        CameraTransport::Tcp => "tcp",
        CameraTransport::Udp => "udp",
    }
}

fn camera_web_url(ip: IpAddr, ports: &CameraPorts) -> String {
    let host = match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    };
    if let Some(port) = ports.https {
        return if port == 443 {
            format!("https://{host}")
        } else {
            format!("https://{host}:{port}")
        };
    }
    if let Some(port) = ports.http {
        return if port == 80 {
            format!("http://{host}")
        } else {
            format!("http://{host}:{port}")
        };
    }
    format!("http://{host}")
}

fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn serve_ui(request: &Request) -> Response {
    ui_assets::serve(request)
}

fn query_router(
    router_tx: &FacadeSender<RouterMessage>,
    query: RouterQuery,
) -> Result<RouterResponse, Response> {
    let (reply, rx) = mpsc::sync_channel(1);
    router_tx
        .send(RouterMessage::Query { query, reply })
        .map_err(|error| match error {
            FacadeSendError::Disconnected(_) => service_error(503, "router unavailable"),
            FacadeSendError::Notify(error) => {
                tracing::error!(%error, "unable to wake router");
                service_error(503, "router unavailable")
            }
        })?;

    match rx.recv_timeout(ROUTER_REPLY_TIMEOUT) {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(RouterError::CameraNotFound(id))) => {
            Err(service_error(404, &format!("camera '{id}' not found")))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => Err(service_error(504, "router timed out")),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(service_error(503, "router unavailable")),
    }
}

fn service_error(status: u16, message: &str) -> Response {
    Response::json(&ApiError {
        error: message.to_owned(),
    })
    .with_status_code(status)
}

fn optional_event_recording_stream(
    value: Option<i32>,
) -> Result<Option<crate::cameras::EventRecordingStream>, ControlCommandError> {
    value
        .map(|value| match proto::EventRecordingStream::try_from(value) {
            Ok(proto::EventRecordingStream::Sub) => Ok(crate::cameras::EventRecordingStream::Sub),
            Ok(proto::EventRecordingStream::Main) => Ok(crate::cameras::EventRecordingStream::Main),
            _ => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "event recording stream is invalid",
            )),
        })
        .transpose()
}

#[cfg(test)]
#[path = "server/profile_camera_identity_tests.rs"]
mod profile_camera_identity_tests;

#[cfg(test)]
mod tests;
