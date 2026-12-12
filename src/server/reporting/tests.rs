use super::*;
use crate::{
    access::{AccessKey, AccessManager, AccessRole},
    api::proto::{request as control_request, response as control_response},
    logging::{LogHub, LogLevel},
    runtime::Router,
    server::{
        ServerControlHandler, handle_request,
        tests::{bind_credential_test_session, test_control_handler},
    },
    webrtc::{ControlRequestHandler, SessionId},
};
use rouille::Request;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    sync::{Barrier, Mutex},
};

type RecordedCall = (String, Option<String>, Vec<u8>);
type StubHandler = Box<
    dyn Fn(&str, Option<&str>, &[u8]) -> Result<UpstreamResponse, TransportError> + Send + Sync,
>;

struct StubTransport {
    calls: Mutex<Vec<RecordedCall>>,
    handler: StubHandler,
}

impl StubTransport {
    fn new(
        handler: impl Fn(&str, Option<&str>, &[u8]) -> Result<UpstreamResponse, TransportError>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            handler: Box::new(handler),
        })
    }
}

impl GrantTransport for StubTransport {
    fn create_grant(
        &self,
        origin: &str,
        bearer: Option<&str>,
        body: &[u8],
    ) -> Result<UpstreamResponse, TransportError> {
        self.calls.lock().unwrap().push((
            origin.to_owned(),
            bearer.map(str::to_owned),
            body.to_vec(),
        ));
        (self.handler)(origin, bearer, body)
    }
}

fn valid_grant_request(title: &str) -> proto::CreateReportingGrant {
    proto::CreateReportingGrant {
        idempotency_key: "report-key-001".to_owned(),
        manifest: Some(proto::ReportingManifest {
            version: 1,
            title: title.to_owned(),
            description: "canary-issue-desc playback stalled".to_owned(),
            reproduction: "Open clip and press play.".to_owned(),
            expected: "Video advances.".to_owned(),
            actual: "Video freezes.".to_owned(),
            evidence_warnings: vec!["server-log-filter-active".to_owned()],
            artifacts: Some(proto::ReportingArtifacts {
                diagnostics: Some(proto::ReportingArtifactDescriptor {
                    mime_type: "application/gzip".to_owned(),
                    bytes: 4096,
                }),
                screen: Some(proto::ReportingArtifactDescriptor {
                    mime_type: "video/webm".to_owned(),
                    bytes: 65536,
                }),
            }),
        }),
    }
}

fn reporting_request(action: reporting_command::Action) -> proto::Request {
    proto::Request {
        request_id: 1,
        command: Some(control_request::Command::ReportingCommand(
            proto::ReportingCommand {
                action: Some(action),
            },
        )),
    }
}

fn send_local_reporting(
    handler: &ServerControlHandler,
    action: reporting_command::Action,
) -> Result<reporting_result::Result, proto::Error> {
    match handler.handle(reporting_request(action)).response.result {
        Some(control_response::Result::Ok(ok)) => {
            let Some(control_ok::Result::ReportingResult(res)) = ok.result else {
                panic!("unexpected WebRTC ok result");
            };
            Ok(res.result.expect("reporting result missing oneof"))
        }
        Some(control_response::Result::Error(error)) => Err(error),
        other => panic!("unexpected response: {other:?}"),
    }
}

fn send_session_reporting(
    handler: &ServerControlHandler,
    session_id: SessionId,
    action: reporting_command::Action,
) -> Result<reporting_result::Result, proto::Error> {
    match handler
        .handle_for_session(session_id, reporting_request(action))
        .response
        .result
    {
        Some(control_response::Result::Ok(ok)) => {
            let Some(control_ok::Result::ReportingResult(res)) = ok.result else {
                panic!("unexpected WebRTC ok result");
            };
            Ok(res.result.expect("reporting result missing oneof"))
        }
        Some(control_response::Result::Error(error)) => Err(error),
        other => panic!("unexpected response: {other:?}"),
    }
}

fn configured_state(
    transport: Arc<dyn GrantTransport>,
    credential: Option<&str>,
) -> (ServerState, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("keeppeek-report-test-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("config.toml");
    std::fs::write(&config_path, "host = \"127.0.0.1\"\n").unwrap();
    std::fs::write(
        dir.join("secrets.toml"),
        "REPORT_KEY = \"canary-service-secret-value\"\n",
    )
    .unwrap();
    let mut state = ServerState::empty().with_camera_config_path(config_path);
    state.reporting = Runtime::with_transport(
        Some(Settings {
            origin: "https://reports.example".to_owned(),
            credential: credential.map(str::to_owned),
            retention_days: 14,
        }),
        transport,
    );
    (state, dir)
}

#[test]
fn unconfigured_reporting_keeps_local_default_and_rejects_grant_requests() {
    let (_router, router_tx) = Router::new().unwrap();
    let state = ServerState::empty();
    let handler = ServerControlHandler::new(state.clone(), router_tx.clone());

    let reporting_result::Result::Status(status) = send_local_reporting(
        &handler,
        reporting_command::Action::GetStatus(proto::GetReportingStatus {}),
    )
    .unwrap() else {
        panic!("expected reporting status");
    };
    assert!(!status.configured);
    assert_eq!(status.origin, None);
    assert_eq!(status.retention_days, None);

    let grant_err = send_local_reporting(
        &handler,
        reporting_command::Action::CreateGrant(valid_grant_request("Local only")),
    )
    .unwrap_err();
    assert_eq!(grant_err.code, proto::ErrorCode::Unavailable as i32);

    let audit = state.access_manager.list_audit(10);
    assert!(
        audit
            .iter()
            .any(|event| event.action == "bug_report_submit" && event.result == "unconfigured")
    );

    // Retired HTTP routes must not expose reporting endpoints anymore.
    for (method, path) in [
        ("GET", "/reporting/status"),
        ("POST", "/reporting/grants"),
        ("POST", "/reporting/audit"),
    ] {
        let http = handle_request(
            &Request::fake_http(
                method,
                path,
                vec![("Host".into(), "127.0.0.1:8081".into())],
                Vec::new(),
            ),
            &router_tx,
            &state,
        );
        assert_eq!(http.status_code, 404, "{method} {path} should be retired");
    }
}

#[test]
fn enforces_administrator_authorization_on_reporting_commands() {
    let transport = StubTransport::new(|_, _, _| {
        Ok(UpstreamResponse {
            status: 200,
            body: br#"{"id":"rep-1","grant":"tok-1","expires":1900000000000}"#.to_vec(),
        })
    });
    let (mut state, dir) = configured_state(transport, None);
    let manager = AccessManager::ephemeral(AccessKey::unset());
    let admin = manager
        .create_credential("admin", None, AccessRole::Administrator, None, 1_000)
        .unwrap();
    let user = manager
        .create_credential("viewer", None, AccessRole::User, None, 1_000)
        .unwrap();
    state = state.with_access_manager(manager);
    let viewer_session = SessionId::from_u64(501);
    let admin_session = SessionId::from_u64(502);
    bind_credential_test_session(&state, viewer_session, user.access_key);
    bind_credential_test_session(&state, admin_session, admin.access_key);
    let handler = test_control_handler(state);

    for action in [
        reporting_command::Action::GetStatus(proto::GetReportingStatus {}),
        reporting_command::Action::CreateGrant(valid_grant_request("Auth test")),
        reporting_command::Action::RecordAudit(proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::Start as i32,
            mode: proto::ReportingAuditMode::LogsOnly as i32,
            report_id: None,
        }),
    ] {
        let anon_err =
            send_session_reporting(&handler, SessionId::from_u64(599), action.clone()).unwrap_err();
        assert_eq!(anon_err.code, proto::ErrorCode::Rejected as i32);

        let viewer_err =
            send_session_reporting(&handler, viewer_session, action.clone()).unwrap_err();
        assert_eq!(viewer_err.code, proto::ErrorCode::Rejected as i32);

        assert!(send_session_reporting(&handler, admin_session, action).is_ok());
    }

    std::fs::remove_dir_all(dir).unwrap();
}

fn assert_audit_and_logs_free_of_canaries(state: &ServerState, hub: &LogHub) {
    let entry = hub.record(
        LogLevel::Info,
        "keeppeek::test",
        "leaked canary-upload-grant-token and canary-service-secret-value".to_owned(),
        BTreeMap::from([("grant".to_owned(), Value::String("direct-grant".to_owned()))]),
        None,
        None,
    );
    assert!(!entry.message.contains("canary-upload-grant-token"));
    assert!(!entry.message.contains("canary-service-secret-value"));
    assert_eq!(entry.fields["grant"], "[REDACTED]");

    let audit_serialized = serde_json::to_string(&state.access_manager.list_audit(20)).unwrap();
    assert!(audit_serialized.contains("bug_report_submit"));
    assert!(audit_serialized.contains("report-opaque-1"));
    for canary in [
        "canary-service-secret-value",
        "canary-upload-grant-token",
        "canary-issue-title",
        "canary-issue-desc",
    ] {
        assert!(!audit_serialized.contains(canary));
    }
}

#[test]
fn resolves_server_secret_redacts_grant_and_keeps_audit_free_of_canaries() {
    let transport = StubTransport::new(|origin, bearer, body| {
        assert_eq!(origin, "https://reports.example");
        assert_eq!(bearer, Some("canary-service-secret-value"));
        let sent: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(sent["retentionDays"], 14);
        assert_eq!(sent["idempotencyKey"], "report-key-001");
        Ok(UpstreamResponse {
            status: 200,
            body: br#"{"id":"report-opaque-1","grant":"canary-upload-grant-token","expires":1900000000000}"#
                .to_vec(),
        })
    });
    let (mut state, dir) = configured_state(transport.clone(), Some("{secret:REPORT_KEY}"));
    let filter_file = crate::logging::LogFilterFile::beside_config(&dir.join("config.toml"));
    let (logging, _dispatch) = crate::logging::LoggingService::for_test(filter_file, "info");
    let hub = logging.dashboard_redactor();
    state.logging = Some(logging);
    let handler = test_control_handler(state.clone());

    let reporting_result::Result::Status(status) = send_local_reporting(
        &handler,
        reporting_command::Action::GetStatus(proto::GetReportingStatus {}),
    )
    .unwrap() else {
        panic!("expected reporting status");
    };
    assert!(status.configured);
    assert_eq!(status.origin.as_deref(), Some("https://reports.example"));
    assert_eq!(status.retention_days, Some(14));

    let reporting_result::Result::Grant(grant) = send_local_reporting(
        &handler,
        reporting_command::Action::CreateGrant(valid_grant_request("canary-issue-title")),
    )
    .unwrap() else {
        panic!("expected reporting grant");
    };
    assert_eq!(grant.id, "report-opaque-1");
    assert_eq!(grant.grant, "canary-upload-grant-token");
    assert_eq!(transport.calls.lock().unwrap().len(), 1);
    assert_audit_and_logs_free_of_canaries(&state, &hub);

    std::fs::remove_dir_all(dir).unwrap();
}

fn invalid_manifest_cases() -> Vec<proto::CreateReportingGrant> {
    let bad_key = proto::CreateReportingGrant {
        idempotency_key: "../bad".to_owned(),
        ..valid_grant_request("t")
    };
    let mut blank_title = valid_grant_request("   ");
    blank_title.idempotency_key = "k1".to_owned();
    let mut unknown_warning = valid_grant_request("t");
    unknown_warning.idempotency_key = "k1".to_owned();
    unknown_warning.manifest.as_mut().unwrap().evidence_warnings =
        vec!["unknown-warning".to_owned()];
    let mut oversized_diag = valid_grant_request("t");
    oversized_diag.idempotency_key = "k1".to_owned();
    oversized_diag
        .manifest
        .as_mut()
        .unwrap()
        .artifacts
        .as_mut()
        .unwrap()
        .diagnostics
        .as_mut()
        .unwrap()
        .bytes = MAX_DIAGNOSTICS_BYTES + 1;
    let mut bad_screen_mime = valid_grant_request("t");
    bad_screen_mime.idempotency_key = "k1".to_owned();
    bad_screen_mime
        .manifest
        .as_mut()
        .unwrap()
        .artifacts
        .as_mut()
        .unwrap()
        .screen
        .as_mut()
        .unwrap()
        .mime_type = "video/avi".to_owned();
    vec![
        bad_key,
        blank_title,
        unknown_warning,
        oversized_diag,
        bad_screen_mime,
    ]
}

#[test]
fn validates_manifest_bounds_and_request_limits() {
    let transport = StubTransport::new(|_, _, _| {
        panic!("invalid manifests must be rejected before contacting the service")
    });
    let (state, dir) = configured_state(transport, None);
    let handler = test_control_handler(state);

    for invalid in invalid_manifest_cases() {
        let err = send_local_reporting(&handler, reporting_command::Action::CreateGrant(invalid))
            .unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::InvalidRequest as i32);
    }

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn maps_upstream_failures_without_echoing_bodies() {
    let next = Arc::new(Mutex::new(Ok(UpstreamResponse {
        status: 500,
        body: b"upstream-private-detail-canary".to_vec(),
    })));
    let shared = Arc::clone(&next);
    let transport = StubTransport::new(move |_, _, _| match &*shared.lock().unwrap() {
        Ok(response) => Ok(UpstreamResponse {
            status: response.status,
            body: response.body.clone(),
        }),
        Err(TransportError::Timeout) => Err(TransportError::Timeout),
        Err(TransportError::Unavailable) => Err(TransportError::Unavailable),
        Err(TransportError::InvalidResponse) => Err(TransportError::InvalidResponse),
    });
    let (state, dir) = configured_state(transport, None);
    let handler = test_control_handler(state);

    for (upstream, expected_code) in [
        (
            Ok((409, b"conflict-canary".as_slice())),
            proto::ErrorCode::Rejected,
        ),
        (
            Ok((400, b"bad-manifest-canary".as_slice())),
            proto::ErrorCode::InvalidRequest,
        ),
        (
            Ok((401, b"bad-auth-canary".as_slice())),
            proto::ErrorCode::Unavailable,
        ),
        (
            Ok((500, b"internal-canary".as_slice())),
            proto::ErrorCode::Unavailable,
        ),
        (
            Ok((
                200,
                b"{\"id\":\"../bad\",\"grant\":\"ok\",\"expires\":1}".as_slice(),
            )),
            proto::ErrorCode::Unavailable,
        ),
        (Err(TransportError::Timeout), proto::ErrorCode::Timeout),
        (
            Err(TransportError::InvalidResponse),
            proto::ErrorCode::Unavailable,
        ),
    ] {
        *next.lock().unwrap() = upstream.map(|(status, body)| UpstreamResponse {
            status,
            body: body.to_vec(),
        });
        let err = send_local_reporting(
            &handler,
            reporting_command::Action::CreateGrant(valid_grant_request("Failure mapping")),
        )
        .unwrap_err();
        assert_eq!(err.code, expected_code as i32);
        assert!(!err.message.contains("canary"));
    }

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn records_closed_audit_events_and_rejects_invalid_inputs() {
    let state = ServerState::empty();
    let handler = test_control_handler(state.clone());

    for audit in [
        proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::Start as i32,
            mode: proto::ReportingAuditMode::LogsOnly as i32,
            report_id: None,
        },
        proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::Start as i32,
            mode: proto::ReportingAuditMode::Screen as i32,
            report_id: None,
        },
        proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::Cancel as i32,
            mode: proto::ReportingAuditMode::Unspecified as i32,
            report_id: None,
        },
        proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::LocalDownload as i32,
            mode: proto::ReportingAuditMode::Unspecified as i32,
            report_id: None,
        },
        proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::Complete as i32,
            mode: proto::ReportingAuditMode::Unspecified as i32,
            report_id: Some("report-abc_123".to_owned()),
        },
        proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::Failed as i32,
            mode: proto::ReportingAuditMode::Unspecified as i32,
            report_id: Some("report-abc_123".to_owned()),
        },
    ] {
        send_local_reporting(&handler, reporting_command::Action::RecordAudit(audit)).unwrap();
    }

    for invalid in [
        proto::RecordReportingAudit {
            event: proto::ReportingAuditEventKind::Complete as i32,
            mode: proto::ReportingAuditMode::Unspecified as i32,
            report_id: Some("../escape".to_owned()),
        },
        proto::RecordReportingAudit {
            event: 99,
            mode: proto::ReportingAuditMode::Unspecified as i32,
            report_id: None,
        },
    ] {
        let err = send_local_reporting(&handler, reporting_command::Action::RecordAudit(invalid))
            .unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::InvalidRequest as i32);
    }

    let actions = state
        .access_manager
        .list_audit(20)
        .into_iter()
        .map(|event| event.action)
        .collect::<Vec<_>>();
    for expected in [
        "bug_report_start",
        "bug_report_cancel",
        "bug_report_local_download",
        "bug_report_complete",
        "bug_report_failed",
    ] {
        assert!(actions.iter().any(|action| action == expected));
    }
}

#[test]
fn bounds_concurrent_in_flight_grant_requests() {
    let barrier = Arc::new(Barrier::new(MAX_IN_FLIGHT_GRANTS + 1));
    let release = Arc::new(Barrier::new(MAX_IN_FLIGHT_GRANTS + 1));
    let enter = Arc::clone(&barrier);
    let exit = Arc::clone(&release);
    let transport = StubTransport::new(move |_, _, _| {
        enter.wait();
        exit.wait();
        Ok(UpstreamResponse {
            status: 200,
            body: br#"{"id":"rep-ok","grant":"tok-ok","expires":1900000000000}"#.to_vec(),
        })
    });
    let (state, dir) = configured_state(transport, None);
    let state = Arc::new(state);
    let mut workers = Vec::new();
    for _ in 0..MAX_IN_FLIGHT_GRANTS {
        let worker_state = Arc::clone(&state);
        workers.push(std::thread::spawn(move || {
            let handler = test_control_handler((*worker_state).clone());
            send_local_reporting(
                &handler,
                reporting_command::Action::CreateGrant(valid_grant_request("Concurrent")),
            )
            .is_ok()
        }));
    }
    barrier.wait();
    let handler = test_control_handler((*state).clone());
    let rejected = send_local_reporting(
        &handler,
        reporting_command::Action::CreateGrant(valid_grant_request("Overflow")),
    )
    .unwrap_err();
    assert_eq!(rejected.code, proto::ErrorCode::Rejected as i32);
    release.wait();
    for worker in workers {
        assert!(worker.join().unwrap());
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn log_hub_snapshots_report_stable_unique_generation_across_restarts() {
    let first = LogHub::default();
    let second = LogHub::default();
    let snap_a = first.snapshot(None, 10);
    let snap_b = first.snapshot(None, 10);
    let snap_restarted = second.snapshot(None, 10);
    assert!(
        snap_a
            .generation
            .as_deref()
            .is_some_and(|value| !value.is_empty())
    );
    assert_eq!(snap_a.generation, snap_b.generation);
    assert_ne!(snap_a.generation, snap_restarted.generation);
}
