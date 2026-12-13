//! Optional HTTPS bug reporting grant issuance and non-sensitive audit endpoints.

use super::{ApiPrincipal, ControlCommandError, ServerState, record_access_audit, unix_time_ms};
use crate::{
    access::ClientClassificationReason,
    api::proto::{self, ok as control_ok, reporting_command, reporting_result},
    config::{self, reporting::Settings},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use url::Url;

const MAX_GRANT_RESPONSE_BYTES: usize = 8 * 1024;
const MAX_DIAGNOSTICS_BYTES: u64 = 29_360_128;
const MAX_SCREEN_BYTES: u64 = 104_857_600;
const MAX_TOTAL_ARTIFACT_BYTES: u64 = 134_217_728;
const MAX_EVIDENCE_WARNINGS: usize = 16;
const MAX_IN_FLIGHT_GRANTS: usize = 4;
const UPSTREAM_TIMEOUT: Duration = Duration::from_secs(10);

const ALLOWED_EVIDENCE_WARNINGS: &[&str] = &[
    "browser-log-window-incomplete",
    "server-log-window-incomplete",
    "server-log-filter-active",
    "server-log-stream-gap",
    "server-log-generation-changed",
    "server-log-generation-unverified",
    "server-logs-unavailable",
    "diagnostics-logging-settings-unavailable",
    "diagnostics-health-unavailable",
    "diagnostics-runtime-config-unavailable",
    "diagnostics-cameras-unavailable",
    "diagnostics-metrics-unavailable",
    "diagnostics-package-unavailable",
];

#[derive(Debug, Eq, PartialEq)]
pub enum TransportError {
    Timeout,
    Unavailable,
    InvalidResponse,
}

#[derive(Debug)]
pub struct UpstreamResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

pub trait GrantTransport: Send + Sync {
    fn create_grant(
        &self,
        origin: &str,
        bearer: Option<&str>,
        body: &[u8],
    ) -> Result<UpstreamResponse, TransportError>;
}

struct HttpsGrantTransport {
    agent: ureq::Agent,
}

impl HttpsGrantTransport {
    fn new() -> Self {
        let config = ureq::Agent::config_builder()
            .https_only(true)
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .max_response_header_size(32_768)
            .timeout_global(Some(UPSTREAM_TIMEOUT))
            .tls_config(
                ureq::tls::TlsConfig::builder()
                    .provider(ureq::tls::TlsProvider::NativeTls)
                    .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                    .build(),
            )
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
        }
    }
}

impl GrantTransport for HttpsGrantTransport {
    fn create_grant(
        &self,
        origin: &str,
        bearer: Option<&str>,
        body: &[u8],
    ) -> Result<UpstreamResponse, TransportError> {
        verify_canonical_https_origin(origin)?;
        let url = format!("{origin}/v1/reports");
        let mut request = self
            .agent
            .post(&url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        if let Some(secret) = bearer {
            request = request.header("Authorization", &format!("Bearer {secret}"));
        }
        let response = request.send(body).map_err(|error| match error {
            ureq::Error::Timeout(_) => TransportError::Timeout,
            _ => TransportError::Unavailable,
        })?;
        let status = response.status().as_u16();
        if response.status().is_redirection() {
            return Err(TransportError::InvalidResponse);
        }
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(MAX_GRANT_RESPONSE_BYTES as u64 + 1)
            .read_to_vec()
            .map_err(|_| TransportError::InvalidResponse)?;
        if bytes.len() > MAX_GRANT_RESPONSE_BYTES {
            return Err(TransportError::InvalidResponse);
        }
        Ok(UpstreamResponse {
            status,
            body: bytes,
        })
    }
}

#[derive(Clone)]
pub struct Runtime {
    settings: Option<Settings>,
    transport: Arc<dyn GrantTransport>,
    in_flight: Arc<AtomicUsize>,
}

impl Runtime {
    pub fn new(settings: Option<Settings>) -> Self {
        Self {
            settings,
            transport: Arc::new(HttpsGrantTransport::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }

    #[cfg(test)]
    pub fn with_transport(settings: Option<Settings>, transport: Arc<dyn GrantTransport>) -> Self {
        Self {
            settings,
            transport,
            in_flight: Arc::new(AtomicUsize::new(0)),
        }
    }
}

struct InFlightGuard {
    counter: Arc<AtomicUsize>,
}

impl InFlightGuard {
    fn try_acquire(counter: &Arc<AtomicUsize>) -> Option<Self> {
        let mut current = counter.load(Ordering::Acquire);
        loop {
            if current >= MAX_IN_FLIGHT_GRANTS {
                return None;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Some(Self {
                        counter: Arc::clone(counter),
                    });
                }
                Err(observed) => current = observed,
            }
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReportingArtifact {
    #[serde(rename = "type")]
    mime_type: String,
    bytes: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReportingArtifacts {
    diagnostics: ReportingArtifact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    screen: Option<ReportingArtifact>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReportingManifest {
    version: u8,
    title: String,
    description: String,
    reproduction: String,
    expected: String,
    actual: String,
    #[serde(rename = "evidenceWarnings")]
    evidence_warnings: Vec<String>,
    artifacts: ReportingArtifacts,
}

struct ReportingGrantRequest {
    idempotency_key: String,
    manifest: ReportingManifest,
}

#[derive(Serialize)]
struct UpstreamGrantRequest<'a> {
    #[serde(rename = "idempotencyKey")]
    idempotency_key: &'a str,
    manifest: &'a ReportingManifest,
    #[serde(rename = "retentionDays")]
    retention_days: u8,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReportingGrantResponse {
    id: String,
    grant: String,
    expires: i64,
}

impl ReportingAuditKind {
    fn from_proto(value: i32) -> Result<Self, ControlCommandError> {
        match proto::ReportingAuditEventKind::try_from(value) {
            Ok(proto::ReportingAuditEventKind::Start) => Ok(Self::Start),
            Ok(proto::ReportingAuditEventKind::Cancel) => Ok(Self::Cancel),
            Ok(proto::ReportingAuditEventKind::LocalDownload) => Ok(Self::LocalDownload),
            Ok(proto::ReportingAuditEventKind::Complete) => Ok(Self::Complete),
            Ok(proto::ReportingAuditEventKind::Failed) => Ok(Self::Failed),
            _ => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "reporting audit event kind is invalid",
            )),
        }
    }

    const fn action_name(self) -> &'static str {
        match self {
            Self::Start => "bug_report_start",
            Self::Cancel => "bug_report_cancel",
            Self::LocalDownload => "bug_report_local_download",
            Self::Complete => "bug_report_complete",
            Self::Failed => "bug_report_failed",
        }
    }
}

#[derive(Clone, Copy)]
enum ReportingAuditKind {
    Start,
    Cancel,
    LocalDownload,
    Complete,
    Failed,
}

#[derive(Clone, Copy)]
enum ReportingAuditMode {
    LogsOnly,
    Screen,
}

impl ReportingAuditMode {
    fn from_proto(value: i32) -> Result<Option<Self>, ControlCommandError> {
        match proto::ReportingAuditMode::try_from(value) {
            Ok(proto::ReportingAuditMode::Unspecified) => Ok(None),
            Ok(proto::ReportingAuditMode::LogsOnly) => Ok(Some(Self::LogsOnly)),
            Ok(proto::ReportingAuditMode::Screen) => Ok(Some(Self::Screen)),
            Err(_) => Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "reporting audit mode is invalid",
            )),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::LogsOnly => "logs_only",
            Self::Screen => "screen",
        }
    }
}

pub(super) fn dispatch(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    command: proto::ReportingCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    let result = match command.action {
        Some(reporting_command::Action::GetStatus(_)) => {
            reporting_result::Result::Status(status(state))
        }
        Some(reporting_command::Action::CreateGrant(request)) => reporting_result::Result::Grant(
            create_grant(state, principal, classification, request)?,
        ),
        Some(reporting_command::Action::RecordAudit(request)) => {
            record_audit(state, principal, classification, request)?;
            reporting_result::Result::Audit(proto::ReportingAuditResult {})
        }
        None => {
            return Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "reporting command has no action",
            ));
        }
    };
    Ok(control_ok::Result::ReportingResult(
        proto::ReportingResult {
            result: Some(result),
        },
    ))
}

fn status(state: &ServerState) -> proto::ReportingStatusResult {
    state.reporting.settings.as_ref().map_or(
        proto::ReportingStatusResult {
            configured: false,
            origin: None,
            retention_days: None,
        },
        |settings| proto::ReportingStatusResult {
            configured: true,
            origin: Some(settings.origin.clone()),
            retention_days: Some(u32::from(settings.retention_days)),
        },
    )
}

fn create_grant(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    request: proto::CreateReportingGrant,
) -> Result<proto::ReportingGrantResult, ControlCommandError> {
    let Some(settings) = state.reporting.settings.as_ref() else {
        audit(
            state,
            principal,
            classification,
            "bug_report_submit",
            None,
            "unconfigured",
        );
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            503,
            "remote bug reporting is not configured",
        ));
    };
    let parsed = parse_grant_request(request).map_err(|message| {
        audit(
            state,
            principal,
            classification,
            "bug_report_submit",
            None,
            "invalid_request",
        );
        ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
    })?;
    if let Err(message) = validate_grant_request(&parsed) {
        audit(
            state,
            principal,
            classification,
            "bug_report_submit",
            None,
            "invalid_request",
        );
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            message,
        ));
    }
    let bearer = match resolve_credential(state, settings) {
        Ok(secret) => secret,
        Err(()) => {
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                None,
                "failed",
            );
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                503,
                "reporting credentials are unavailable",
            ));
        }
    };
    let Some(_permit) = InFlightGuard::try_acquire(&state.reporting.in_flight) else {
        audit(
            state,
            principal,
            classification,
            "bug_report_submit",
            None,
            "rate_limited",
        );
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            429,
            "too many bug report submissions are in progress",
        ));
    };
    forward_grant_request(
        state,
        principal,
        classification,
        settings,
        bearer.as_deref(),
        &parsed,
    )
}

fn parse_grant_request(
    request: proto::CreateReportingGrant,
) -> Result<ReportingGrantRequest, &'static str> {
    let manifest = request.manifest.ok_or("report manifest is required")?;
    let artifacts = manifest.artifacts.ok_or("report artifacts are required")?;
    let diagnostics = artifacts
        .diagnostics
        .ok_or("diagnostics artifact descriptor is required")?;
    let version =
        u8::try_from(manifest.version).map_err(|_| "unsupported report manifest version")?;
    Ok(ReportingGrantRequest {
        idempotency_key: request.idempotency_key,
        manifest: ReportingManifest {
            version,
            title: manifest.title,
            description: manifest.description,
            reproduction: manifest.reproduction,
            expected: manifest.expected,
            actual: manifest.actual,
            evidence_warnings: manifest.evidence_warnings,
            artifacts: ReportingArtifacts {
                diagnostics: ReportingArtifact {
                    mime_type: diagnostics.mime_type,
                    bytes: diagnostics.bytes,
                },
                screen: artifacts.screen.map(|screen| ReportingArtifact {
                    mime_type: screen.mime_type,
                    bytes: screen.bytes,
                }),
            },
        },
    })
}

fn record_audit(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    request: proto::RecordReportingAudit,
) -> Result<(), ControlCommandError> {
    let kind = ReportingAuditKind::from_proto(request.event)?;
    let mode = ReportingAuditMode::from_proto(request.mode)?;
    if let Some(report_id) = request.report_id.as_deref()
        && !is_valid_report_id(report_id)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "invalid report identifier",
        ));
    }
    let outcome = mode.map_or("recorded", ReportingAuditMode::as_str);
    audit(
        state,
        principal,
        classification,
        kind.action_name(),
        request.report_id.as_deref(),
        outcome,
    );
    Ok(())
}

fn forward_grant_request(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    settings: &Settings,
    bearer: Option<&str>,
    parsed: &ReportingGrantRequest,
) -> Result<proto::ReportingGrantResult, ControlCommandError> {
    let payload = UpstreamGrantRequest {
        idempotency_key: &parsed.idempotency_key,
        manifest: &parsed.manifest,
        retention_days: settings.retention_days,
    };
    let Ok(body) = serde_json::to_vec(&payload) else {
        audit(
            state,
            principal,
            classification,
            "bug_report_submit",
            None,
            "failed",
        );
        return Err(ControlCommandError::new(
            proto::ErrorCode::Internal,
            500,
            "unable to encode report grant request",
        ));
    };
    let response = match state
        .reporting
        .transport
        .create_grant(&settings.origin, bearer, &body)
    {
        Ok(response) => response,
        Err(TransportError::Timeout) => {
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                None,
                "timeout",
            );
            return Err(ControlCommandError::new(
                proto::ErrorCode::Timeout,
                504,
                "reporting service timed out",
            ));
        }
        Err(TransportError::Unavailable | TransportError::InvalidResponse) => {
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                None,
                "upstream_error",
            );
            return Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                "reporting service is unavailable",
            ));
        }
    };
    handle_upstream_response(state, principal, classification, response)
}

fn handle_upstream_response(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    response: UpstreamResponse,
) -> Result<proto::ReportingGrantResult, ControlCommandError> {
    match response.status {
        200 => {
            let Ok(grant) = serde_json::from_slice::<ReportingGrantResponse>(&response.body) else {
                audit(
                    state,
                    principal,
                    classification,
                    "bug_report_submit",
                    None,
                    "upstream_error",
                );
                return Err(ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    502,
                    "reporting service returned an invalid grant",
                ));
            };
            if !validate_grant_response(&grant) {
                audit(
                    state,
                    principal,
                    classification,
                    "bug_report_submit",
                    None,
                    "upstream_error",
                );
                return Err(ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    502,
                    "reporting service returned an invalid grant",
                ));
            }
            if let Some(logging) = &state.logging {
                logging.redact_secret(&grant.grant);
            }
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                Some(&grant.id),
                "success",
            );
            Ok(proto::ReportingGrantResult {
                id: grant.id,
                grant: grant.grant,
                expires: grant.expires,
            })
        }
        409 => {
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                None,
                "conflict",
            );
            Err(ControlCommandError::new(
                proto::ErrorCode::Rejected,
                409,
                "report submission conflicts with an existing report",
            ))
        }
        400 | 413 | 415 | 422 => {
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                None,
                "invalid_request",
            );
            Err(ControlCommandError::new(
                proto::ErrorCode::InvalidRequest,
                400,
                "reporting service rejected the report manifest",
            ))
        }
        401 | 403 => {
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                None,
                "upstream_error",
            );
            Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                "reporting service rejected recorder authentication",
            ))
        }
        _ => {
            audit(
                state,
                principal,
                classification,
                "bug_report_submit",
                None,
                "upstream_error",
            );
            Err(ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                "reporting service is unavailable",
            ))
        }
    }
}

fn resolve_credential(state: &ServerState, settings: &Settings) -> Result<Option<String>, ()> {
    let Some(reference) = settings.credential.as_deref() else {
        return Ok(None);
    };
    let Some(config_path) = state.camera_config_path.as_deref() else {
        return Err(());
    };
    let resolved = config::resolve_secret_references(config_path, reference).map_err(|_| ())?;
    if resolved.trim().is_empty() || resolved.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(());
    }
    if let Some(logging) = &state.logging {
        logging.redact_secret(&resolved);
    }
    Ok(Some(resolved))
}

fn validate_grant_request(request: &ReportingGrantRequest) -> Result<(), &'static str> {
    if !is_valid_idempotency_key(&request.idempotency_key) {
        return Err("invalid idempotency key");
    }
    let manifest = &request.manifest;
    if manifest.version != 1 {
        return Err("unsupported report manifest version");
    }
    validate_text_field(&manifest.title, 120)?;
    validate_text_field(&manifest.description, 4_000)?;
    validate_text_field(&manifest.reproduction, 4_000)?;
    validate_text_field(&manifest.expected, 2_000)?;
    validate_text_field(&manifest.actual, 2_000)?;
    validate_evidence_warnings(&manifest.evidence_warnings)?;
    validate_artifacts(&manifest.artifacts)
}

fn validate_text_field(value: &str, max_chars: usize) -> Result<(), &'static str> {
    if value.trim().is_empty() || value.chars().count() > max_chars {
        return Err("invalid report text field");
    }
    Ok(())
}

fn validate_evidence_warnings(warnings: &[String]) -> Result<(), &'static str> {
    if warnings.len() > MAX_EVIDENCE_WARNINGS {
        return Err("too many evidence warnings");
    }
    let mut seen = HashSet::with_capacity(warnings.len());
    for warning in warnings {
        if !ALLOWED_EVIDENCE_WARNINGS.contains(&warning.as_str()) || !seen.insert(warning.as_str())
        {
            return Err("invalid evidence warning");
        }
    }
    Ok(())
}

fn validate_artifacts(artifacts: &ReportingArtifacts) -> Result<(), &'static str> {
    if artifacts.diagnostics.mime_type != "application/gzip"
        || artifacts.diagnostics.bytes == 0
        || artifacts.diagnostics.bytes > MAX_DIAGNOSTICS_BYTES
    {
        return Err("invalid diagnostics artifact description");
    }
    let mut total = artifacts.diagnostics.bytes;
    if let Some(screen) = &artifacts.screen {
        if !matches!(screen.mime_type.as_str(), "video/webm" | "video/mp4")
            || screen.bytes == 0
            || screen.bytes > MAX_SCREEN_BYTES
        {
            return Err("invalid screen artifact description");
        }
        total = total.saturating_add(screen.bytes);
    }
    if total > MAX_TOTAL_ARTIFACT_BYTES {
        return Err("combined artifacts exceed the 128 MiB limit");
    }
    Ok(())
}

fn validate_grant_response(grant: &ReportingGrantResponse) -> bool {
    is_valid_report_id(&grant.id)
        && !grant.grant.is_empty()
        && grant.grant.len() <= 4_096
        && !grant
            .grant
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte.is_ascii_whitespace())
        && grant.expires > 0
}

fn verify_canonical_https_origin(origin: &str) -> Result<(), TransportError> {
    if origin.len() > 512 {
        return Err(TransportError::InvalidResponse);
    }
    let url = Url::parse(origin).map_err(|_| TransportError::InvalidResponse)?;
    if url.scheme() != "https" || url.origin().ascii_serialization() != origin {
        return Err(TransportError::InvalidResponse);
    }
    Ok(())
}

fn is_valid_idempotency_key(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn is_valid_report_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn audit(
    state: &ServerState,
    principal: &ApiPrincipal,
    classification: ClientClassificationReason,
    action: &str,
    target_id: Option<&str>,
    result: &str,
) {
    record_access_audit(
        state,
        i64::try_from(unix_time_ms()).unwrap_or(i64::MAX),
        Some(&principal.id()),
        Some(principal.role),
        action,
        target_id,
        result,
        classification,
    );
}

#[cfg(test)]
mod tests;
