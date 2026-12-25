use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use rouille::Request;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::{
    access::{AccessRole, CameraAccess, ClientClassificationReason},
    api::proto::{
        self, cloud_notification_command, cloud_notification_result, event_search_command,
        ok as control_ok, request as control_request, response as control_response,
    },
    config::cloud_notifications::{
        KEEPPEEK_PUSH_RELAY_AUDIENCE, KEEPPEEK_PUSH_RELAY_ORIGIN, KEEPPEEK_PUSH_RELAY_SCOPE,
        KEEPPEEK_PUSH_RELAY_SECRET_KEY, KEEPPEEK_PUSH_RELAY_SECRET_REF,
        RELAY_TOKEN_ROTATE_LEAD_SECS, RelayBearerToken, Settings,
    },
    notifications::{
        cloud::{CloudSignalRuntime, SignalTransport},
        cloud_limits::{CloudFailureCode, CloudState},
        cloud_protocol::CANONICAL_BODY_BYTES,
        cloud_state::SignalDeliveryOutcome,
    },
    server::{
        ApiPrincipal, ServerState, handle_request,
        tests::{local_test_session, test_control_handler, test_session_record},
    },
    storage::metadata::{EventAttachment, EventSource, TimelineEvent},
    webrtc::{ControlRequestHandler, SessionId},
};

const TEST_SEED: [u8; 32] = [0x44; 32];
const NVR_A: &str = "01020304-0506-0708-090a-0b0c0d0e0f10";
const NVR_B: &str = "f1f2f3f4-f5f6-f7f8-f9fa-fbfcfdfeff00";

struct AlwaysAcceptTransport;

impl SignalTransport for AlwaysAcceptTransport {
    fn send_signal(
        &self,
        _service_origin: &str,
        _body: &[u8; CANONICAL_BODY_BYTES],
    ) -> SignalDeliveryOutcome {
        SignalDeliveryOutcome::Accepted
    }

    fn send_bearer_json_signal(
        &self,
        _service_origin: &str,
        _bearer_token: &RelayBearerToken,
        _body: &[u8],
    ) -> SignalDeliveryOutcome {
        SignalDeliveryOutcome::Accepted
    }
}

struct CountingBearerTransport {
    calls: std::sync::atomic::AtomicUsize,
}

impl SignalTransport for CountingBearerTransport {
    fn send_signal(
        &self,
        _service_origin: &str,
        _body: &[u8; CANONICAL_BODY_BYTES],
    ) -> SignalDeliveryOutcome {
        panic!("expected bearer JSON transport");
    }

    fn send_bearer_json_signal(
        &self,
        _service_origin: &str,
        _bearer_token: &RelayBearerToken,
        _body: &[u8],
    ) -> SignalDeliveryOutcome {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        SignalDeliveryOutcome::Accepted
    }
}

fn setup_server(
    name: &str,
    paired: bool,
) -> (
    PathBuf,
    ServerState,
    crate::notifications::Runtime,
    CloudSignalRuntime,
    crate::storage::RecordingCatalog,
) {
    let dir = std::env::temp_dir().join(format!("keeppeek-cloud-srv-{name}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("config.toml");
    std::fs::write(&config_path, "").unwrap();
    std::fs::write(
        dir.join("secrets.toml"),
        format!("CLOUD_KEY = \"{}\"\n", STANDARD.encode(TEST_SEED)),
    )
    .unwrap();
    let settings = if paired {
        Settings {
            revision: 0,
            enabled: false,
            image_previews_enabled: false,
            nvr_id: Some(NVR_A.to_owned()),
            signing_key_version: Some(1),
            signing_key: Some("{secret:CLOUD_KEY}".to_owned()),
            relay_token: None,
            relay_token_expires_at: None,
        }
    } else {
        Settings::default()
    };
    let cloud = CloudSignalRuntime::open_with_transport(
        config_path.clone(),
        &dir.join("cloud-notifications.db"),
        settings,
        Arc::new(AlwaysAcceptTransport),
        1_000_000,
    )
    .unwrap();
    let notifications =
        crate::notifications::Runtime::open_with_cloud(&config_path, cloud.clone()).unwrap();
    let catalog = crate::storage::RecordingCatalog::open(&dir.join("recordings.db")).unwrap();
    let event_store =
        crate::storage::EventStore::new(catalog.handle(), &dir.join("events"), 10 * 1024 * 1024)
            .unwrap();
    let state = ServerState::empty()
        .with_camera_config_path(config_path)
        .with_event_store(event_store)
        .with_notifications(notifications.handle())
        .with_cloud_notifications(cloud.clone());
    (dir, state, notifications, cloud, catalog)
}

fn insert_session(state: &ServerState, session_id: SessionId, principal: ApiPrincipal) {
    state.api_session_owners.lock().unwrap().insert(
        session_id,
        test_session_record(
            principal,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            ClientClassificationReason::DirectLocal,
        ),
    );
}

fn send_cloud(
    handler: &crate::server::ServerControlHandler,
    session_id: SessionId,
    action: cloud_notification_command::Action,
) -> proto::Response {
    handler
        .handle_for_session(
            session_id,
            proto::Request {
                request_id: 1,
                command: Some(control_request::Command::CloudNotificationCommand(
                    proto::CloudNotificationCommand {
                        action: Some(action),
                    },
                )),
            },
        )
        .response
}

#[test]
fn capability_gate_revision_conflicts_and_admin_authorization_matrix() {
    // Capability is absent when cloud runtime is not attached.
    let bare_state = ServerState::empty();
    let bare_session = SessionId::from_u64(1);
    bare_state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(bare_session, local_test_session());
    let bare_handler = test_control_handler(bare_state);
    assert!(
        !bare_handler
            .initial_capabilities(bare_session)
            .unwrap()
            .capability_ids
            .contains(&super::CAPABILITY_ID.to_owned())
    );

    let (dir, state, runtime, _cloud, catalog) = setup_server("auth-matrix", true);
    let admin_session = SessionId::from_u64(10);
    let user_session = SessionId::from_u64(11);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(admin_session, local_test_session());

    let user_cred = state
        .access_manager
        .create_credential("Standard user", None, AccessRole::User, None, 1_000)
        .unwrap();
    let user_auth = state
        .access_manager
        .authenticate(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            &[&format!("Bearer {}", user_cred.access_key.canonical())],
            1_000,
            std::time::Instant::now(),
        )
        .unwrap();
    insert_session(&state, user_session, ApiPrincipal::credential(user_auth));

    let handler = test_control_handler(state);
    assert!(
        handler
            .initial_capabilities(admin_session)
            .unwrap()
            .capability_ids
            .contains(&super::CAPABILITY_ID.to_owned())
    );

    // Non-admin user cannot inspect or mutate cloud notification settings or status.
    for action in [
        cloud_notification_command::Action::GetSettings(proto::GetCloudNotificationSettings {}),
        cloud_notification_command::Action::GetStatus(proto::GetCloudNotificationStatus {}),
        cloud_notification_command::Action::Test(proto::TestCloudNotification {}),
        cloud_notification_command::Action::UpdateSettings(
            proto::UpdateCloudNotificationSettings {
                expected_revision: 0,
                enabled: true,
                image_previews_enabled: false,
            },
        ),
    ] {
        let resp = send_cloud(&handler, user_session, action);
        assert!(matches!(
            resp.result,
            Some(control_response::Result::Error(ref err))
                if err.code == proto::ErrorCode::Rejected as i32
        ));
    }

    // Expect image_previews updates while cloud notifications stay disabled to fail without
    // bumping revision.
    let invalid_preview = send_cloud(
        &handler,
        admin_session,
        cloud_notification_command::Action::UpdateSettings(
            proto::UpdateCloudNotificationSettings {
                expected_revision: 0,
                enabled: false,
                image_previews_enabled: true,
            },
        ),
    );
    assert!(matches!(
        invalid_preview.result,
        Some(control_response::Result::Error(ref err))
            if err.code == proto::ErrorCode::InvalidRequest as i32
    ));

    // Valid update increments revision atomically and persists to config.toml without secrets.
    let updated = send_cloud(
        &handler,
        admin_session,
        cloud_notification_command::Action::UpdateSettings(
            proto::UpdateCloudNotificationSettings {
                expected_revision: 0,
                enabled: true,
                image_previews_enabled: false,
            },
        ),
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result:
            Some(control_ok::Result::CloudNotificationResult(proto::CloudNotificationResult {
                result: Some(cloud_notification_result::Result::Settings(settings)),
            })),
    })) = updated.result
    else {
        panic!("expected updated CloudNotificationSettings");
    };
    assert_eq!(settings.revision, 1);
    assert!(settings.enabled);
    assert!(!settings.image_previews_enabled);

    // Stale expected_revision conflicts without altering persisted state.
    let stale = send_cloud(
        &handler,
        admin_session,
        cloud_notification_command::Action::UpdateSettings(
            proto::UpdateCloudNotificationSettings {
                expected_revision: 0,
                enabled: false,
                image_previews_enabled: false,
            },
        ),
    );
    assert!(matches!(
        stale.result,
        Some(control_response::Result::Error(ref err))
            if err.code == proto::ErrorCode::Rejected as i32
    ));

    // Test signal succeeds up to 3 times/hour, then fails with LOCAL_LIMIT.
    for attempt in 0..4 {
        let test_resp = send_cloud(
            &handler,
            admin_session,
            cloud_notification_command::Action::Test(proto::TestCloudNotification {}),
        );
        let Some(control_response::Result::Ok(proto::Ok {
            result:
                Some(control_ok::Result::CloudNotificationResult(proto::CloudNotificationResult {
                    result: Some(cloud_notification_result::Result::Test(res)),
                })),
        })) = test_resp.result
        else {
            panic!("expected CloudNotificationTestResult");
        };
        if attempt < 3 {
            assert!(res.accepted);
            assert_eq!(
                res.failure,
                proto::CloudNotificationFailureCode::None as i32
            );
        } else {
            assert!(!res.accepted);
            assert_eq!(
                res.failure,
                proto::CloudNotificationFailureCode::LocalLimit as i32
            );
            assert!(res.next_eligible_at.is_some());
        }
    }

    drop(handler);
    runtime.shutdown();
    catalog.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn paired_mobile_preview_resolution_enforces_authoritative_nvr_setting_binding_and_media_types() {
    let (dir, state, runtime, cloud, catalog) = setup_server("preview-matrix", true);
    let now_ms = super::unix_time_ms();
    let admin_session = SessionId::from_u64(20);
    let mobile_ok_session = SessionId::from_u64(21);
    let mobile_wrong_nvr_session = SessionId::from_u64(22);
    let standard_user_session = SessionId::from_u64(23);

    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(admin_session, local_test_session());

    let mobile_ok = state
        .access_manager
        .create_paired_mobile_credential("Phone A", None, AccessRole::User, NVR_A, None, now_ms)
        .unwrap();
    let mobile_wrong = state
        .access_manager
        .create_paired_mobile_credential("Phone B", None, AccessRole::User, NVR_B, None, now_ms)
        .unwrap();
    let standard = state
        .access_manager
        .create_credential("Desktop", None, AccessRole::User, None, now_ms)
        .unwrap();

    for (session_id, key) in [
        (mobile_ok_session, mobile_ok.access_key),
        (mobile_wrong_nvr_session, mobile_wrong.access_key),
        (standard_user_session, standard.access_key),
    ] {
        let auth = state
            .access_manager
            .authenticate(
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                &[&format!("Bearer {}", key.canonical())],
                now_ms,
                std::time::Instant::now(),
            )
            .unwrap();
        insert_session(&state, session_id, ApiPrincipal::credential(auth));
    }

    // Seed three events: valid JPEG with thumbnail, JPEG retained-away, and unsupported GIF/video.
    let events = state.events.as_ref().unwrap();
    let thumb_path = dir.join("events").join("evt-still.jpg");
    std::fs::create_dir_all(thumb_path.parent().unwrap()).unwrap();
    std::fs::write(&thumb_path, b"\xff\xd8\xff\xd9").unwrap();

    for (id, ctype, thumb) in [
        ("evt-still", "image/jpeg", Some("evt-still.jpg".to_owned())),
        ("evt-retained", "image/jpeg", None),
        ("evt-animated", "image/gif", None),
        ("evt-video", "video/mp4", None),
    ] {
        events
            .insert(TimelineEvent {
                id: id.to_owned(),
                revision: 1,
                camera_id: "front-door".to_owned(),
                stream: None,
                source: EventSource::KeepPeek,
                kind: "person".to_owned(),
                start_time_ms: now_ms,
                end_time_ms: None,
                confidence: None,
                bbox: None,
                bbox_attachment_id: None,
                zone: None,
                text: None,
                payload: None,
                attachments: vec![EventAttachment {
                    id: format!("att-{id}"),
                    attachment_type: "snapshot".to_owned(),
                    content_type: ctype.to_owned(),
                    byte_len: Some(4),
                    ordinal: 0,
                    timestamp_ms: Some(now_ms),
                    text: None,
                }],
                canonical_attachment_id: (ctype == "image/jpeg").then(|| format!("att-{id}")),
                icon_key: "person".to_owned(),
                rejected_icon_key: None,
                thumbnail_filename: thumb,
                object: None,
                related_objects: Vec::new(),
                scene: None,
            })
            .unwrap();
    }

    // Enable cloud notifications WITHOUT previews first.
    let handler = test_control_handler(state.clone());
    let _ = send_cloud(
        &handler,
        admin_session,
        cloud_notification_command::Action::UpdateSettings(
            proto::UpdateCloudNotificationSettings {
                expected_revision: 0,
                enabled: true,
                image_previews_enabled: false,
            },
        ),
    );

    let alias_still = cloud
        .enqueue_logical_event("log-still", "rule-1", "evt-still", "front-door", 1, now_ms)
        .unwrap()
        .unwrap()
        .cloud_event_id;
    let alias_retained = cloud
        .enqueue_logical_event(
            "log-retained",
            "rule-1",
            "evt-retained",
            "front-door",
            1,
            now_ms,
        )
        .unwrap()
        .unwrap()
        .cloud_event_id;
    let alias_gif = cloud
        .enqueue_logical_event("log-gif", "rule-1", "evt-animated", "front-door", 1, now_ms)
        .unwrap()
        .unwrap()
        .cloud_event_id;
    let alias_video = cloud
        .enqueue_logical_event("log-vid", "rule-1", "evt-video", "front-door", 1, now_ms)
        .unwrap()
        .unwrap()
        .cloud_event_id;

    // While image_previews_enabled == false, resolve AND FetchMedia fail generically for mobile.
    let disabled_resp = send_cloud(
        &handler,
        mobile_ok_session,
        cloud_notification_command::Action::Resolve(proto::ResolveCloudNotification {
            cloud_event_id: alias_still.to_vec(),
        }),
    );
    assert!(matches!(
        disabled_resp.result,
        Some(control_response::Result::Error(ref err))
            if err.code == proto::ErrorCode::NotFound as i32
                && err.message == super::GENERIC_PREVIEW_UNAVAILABLE
    ));

    let media_blocked = handler
        .handle_for_session(
            mobile_ok_session,
            proto::Request {
                request_id: 2,
                command: Some(control_request::Command::EventSearchCommand(
                    proto::EventSearchCommand {
                        action: Some(event_search_command::Action::FetchMedia(
                            proto::FetchEventSearchMedia {
                                transfer_id: "tx-1".to_owned(),
                                objects: Vec::new(),
                                channel: proto::DataChannelKind::ReliableData as i32,
                            },
                        )),
                    },
                )),
            },
        )
        .response;
    assert!(matches!(
        media_blocked.result,
        Some(control_response::Result::Error(ref err))
            if err.message == super::GENERIC_PREVIEW_UNAVAILABLE
    ));

    // Now enable image_previews_enabled = true.
    let _ = send_cloud(
        &handler,
        admin_session,
        cloud_notification_command::Action::UpdateSettings(
            proto::UpdateCloudNotificationSettings {
                expected_revision: 1,
                enabled: true,
                image_previews_enabled: true,
            },
        ),
    );

    // Wrong endpoint kind, wrong NVR, local admin, and unknown alias all get identical generic error.
    for (sess, id) in [
        (standard_user_session, alias_still.to_vec()),
        (mobile_wrong_nvr_session, alias_still.to_vec()),
        (admin_session, alias_still.to_vec()),
        (mobile_ok_session, vec![0x99; 16]),
    ] {
        let resp = send_cloud(
            &handler,
            sess,
            cloud_notification_command::Action::Resolve(proto::ResolveCloudNotification {
                cloud_event_id: id,
            }),
        );
        assert!(matches!(
            resp.result,
            Some(control_response::Result::Error(ref err))
                if err.code == proto::ErrorCode::NotFound as i32
                    && err.message == super::GENERIC_PREVIEW_UNAVAILABLE
        ));
    }

    // Authorized paired mobile resolves canonical still image cleanly.
    let ok_resp = send_cloud(
        &handler,
        mobile_ok_session,
        cloud_notification_command::Action::Resolve(proto::ResolveCloudNotification {
            cloud_event_id: alias_still.to_vec(),
        }),
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result:
            Some(control_ok::Result::CloudNotificationResult(proto::CloudNotificationResult {
                result: Some(cloud_notification_result::Result::Context(ctx)),
            })),
    })) = ok_resp.result
    else {
        panic!("expected CloudNotificationContext for still image");
    };
    assert_eq!(ctx.event_id, "evt-still");
    assert_eq!(ctx.revision, 1);
    assert_eq!(
        ctx.canonical_attachment
            .as_ref()
            .map(|a| a.attachment_id.as_str()),
        Some("att-evt-still")
    );
    assert_eq!(
        ctx.image_availability,
        proto::EventImageAvailability::Available as i32
    );

    // Retained-away image reports Unavailable cleanly (preserving generic mobile notification).
    let retained_resp = send_cloud(
        &handler,
        mobile_ok_session,
        cloud_notification_command::Action::Resolve(proto::ResolveCloudNotification {
            cloud_event_id: alias_retained.to_vec(),
        }),
    );
    let Some(control_response::Result::Ok(proto::Ok {
        result:
            Some(control_ok::Result::CloudNotificationResult(proto::CloudNotificationResult {
                result: Some(cloud_notification_result::Result::Context(retained_ctx)),
            })),
    })) = retained_resp.result
    else {
        panic!("expected CloudNotificationContext for retained image");
    };
    assert_eq!(
        retained_ctx.image_availability,
        proto::EventImageAvailability::Unavailable as i32
    );

    // Unsupported animated GIF and video attachments yield None attachment + None availability.
    for alias in [alias_gif, alias_video] {
        let resp = send_cloud(
            &handler,
            mobile_ok_session,
            cloud_notification_command::Action::Resolve(proto::ResolveCloudNotification {
                cloud_event_id: alias.to_vec(),
            }),
        );
        let Some(control_response::Result::Ok(proto::Ok {
            result:
                Some(control_ok::Result::CloudNotificationResult(proto::CloudNotificationResult {
                    result: Some(cloud_notification_result::Result::Context(ctx)),
                })),
        })) = resp.result
        else {
            panic!("expected generic context without unsupported media");
        };
        assert!(ctx.canonical_attachment.is_none());
        assert_eq!(
            ctx.image_availability,
            proto::EventImageAvailability::None as i32
        );
    }

    // Restricting camera access bumps credential revision. Re-authenticating enforces the
    // restricted camera set and denies resolution with the same generic error.
    state
        .access_manager
        .set_camera_access(
            mobile_ok.metadata.id,
            mobile_ok.metadata.revision,
            CameraAccess {
                all_cameras: false,
                group_ids: Vec::new(),
                camera_ids: vec!["back-door".to_owned()],
            },
        )
        .unwrap();
    let stale_cam = send_cloud(
        &handler,
        mobile_ok_session,
        cloud_notification_command::Action::Resolve(proto::ResolveCloudNotification {
            cloud_event_id: alias_still.to_vec(),
        }),
    );
    assert!(matches!(
        stale_cam.result,
        Some(control_response::Result::Error(_))
    ));
    let mobile_restricted_auth = state
        .access_manager
        .authenticate(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            &[&format!("Bearer {}", mobile_ok.access_key.canonical())],
            now_ms,
            std::time::Instant::now(),
        )
        .unwrap();
    insert_session(
        &state,
        mobile_ok_session,
        ApiPrincipal::credential(mobile_restricted_auth),
    );
    let denied_cam = send_cloud(
        &handler,
        mobile_ok_session,
        cloud_notification_command::Action::Resolve(proto::ResolveCloudNotification {
            cloud_event_id: alias_still.to_vec(),
        }),
    );
    assert!(matches!(
        denied_cam.result,
        Some(control_response::Result::Error(ref err))
            if err.code == proto::ErrorCode::NotFound as i32
                && err.message == super::GENERIC_PREVIEW_UNAVAILABLE
    ));

    drop(handler);
    drop(state);
    runtime.shutdown();
    catalog.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}

fn make_relay_jwt(nvr_id: &str, iss: &str, aud: &str, scope: &str, exp: i64) -> String {
    let header = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&json!({ "alg": "ES256" })).unwrap());
    let payload = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "iss": iss,
            "aud": aud,
            "scope": scope,
            "nvr_id": nvr_id,
            "exp": exp
        }))
        .unwrap(),
    );
    format!("{header}.{payload}.c2ln")
}

fn read_json_response(response: rouille::Response) -> (u16, Value, Option<String>) {
    let status = response.status_code;
    let cache = response
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Cache-Control"))
        .map(|(_, v)| v.to_string());
    let mut body = Vec::new();
    let (mut reader, _) = response.data.into_reader_and_size();
    reader.read_to_end(&mut body).unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (status, json, cache)
}

fn http_json(
    state: &ServerState,
    router_tx: &crate::server::FacadeSender<crate::server::RouterMessage>,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: Option<Value>,
) -> (u16, Value, Option<String>) {
    let mut headers = Vec::new();
    if let Some(key) = bearer {
        headers.push(("Authorization".to_owned(), format!("Bearer {key}")));
    }
    let bytes = body.map_or_else(Vec::new, |value| {
        headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
        serde_json::to_vec(&value).unwrap()
    });
    let req = Request::fake_http(method, path, headers, bytes);
    read_json_response(handle_request(&req, router_tx, state))
}

fn now_unix_secs() -> i64 {
    super::unix_time_ms().max(0) / 1_000
}

#[test]
fn http_routes_allow_user_role_reject_unauthenticated_and_wrong_methods() {
    let (dir, state, runtime, _cloud, catalog) = setup_server("http-auth", false);
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let user_cred = state
        .access_manager
        .create_credential("Standard user", None, AccessRole::User, None, 1_000)
        .unwrap();
    let user_key = user_cred.access_key.canonical();

    let remote = SocketAddr::from(([203, 0, 113, 7], 42_000));
    for (method, path) in [
        ("GET", "/cloud-notifications/status"),
        ("PUT", "/cloud-notifications/pairing"),
        ("DELETE", "/cloud-notifications/pairing"),
        ("POST", "/cloud-notifications/test"),
    ] {
        let unauth_req = Request::fake_https_from(remote, method, path, Vec::new(), Vec::new());
        assert_eq!(
            handle_request(&unauth_req, &router_tx, &state).status_code,
            401,
            "{method} {path} must reject unauthenticated remote request"
        );
    }

    let auth_header = ("Authorization".to_owned(), format!("Bearer {user_key}"));
    let status_req = Request::fake_https_from(
        remote,
        "GET",
        "/cloud-notifications/status",
        vec![auth_header.clone()],
        Vec::new(),
    );
    let (status_code, initial, _) =
        read_json_response(handle_request(&status_req, &router_tx, &state));
    assert_eq!(status_code, 200, "GET status must allow User role");
    let nvr_id = initial["nvr_id"].as_str().unwrap().to_owned();

    let future_exp = now_unix_secs() + 10 * 24 * 3_600;
    let valid_jwt = make_relay_jwt(
        &nvr_id,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        future_exp,
    );
    let put_body = serde_json::to_vec(&json!({
        "expected_revision": 0,
        "nvr_id": nvr_id,
        "relay_token": valid_jwt,
        "relay_token_expires_at": future_exp,
        "enabled": true
    }))
    .unwrap();
    let put_req = Request::fake_https_from(
        remote,
        "PUT",
        "/cloud-notifications/pairing",
        vec![
            auth_header.clone(),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ],
        put_body,
    );
    assert_eq!(
        handle_request(&put_req, &router_tx, &state).status_code,
        200,
        "PUT pairing must allow User role"
    );

    let test_req = Request::fake_https_from(
        remote,
        "POST",
        "/cloud-notifications/test",
        vec![auth_header.clone()],
        Vec::new(),
    );
    assert_eq!(
        handle_request(&test_req, &router_tx, &state).status_code,
        200,
        "POST test must allow User role"
    );

    let delete_req = Request::fake_https_from(
        remote,
        "DELETE",
        "/cloud-notifications/pairing",
        vec![auth_header],
        Vec::new(),
    );
    assert_eq!(
        handle_request(&delete_req, &router_tx, &state).status_code,
        204,
        "DELETE pairing must allow User role"
    );

    for (method, path, allow) in [
        ("POST", "/cloud-notifications/status", "GET, OPTIONS"),
        (
            "POST",
            "/cloud-notifications/pairing",
            "PUT, DELETE, OPTIONS",
        ),
        ("GET", "/cloud-notifications/test", "POST, OPTIONS"),
    ] {
        let req = Request::fake_http(method, path, Vec::new(), Vec::new());
        let resp = handle_request(&req, &router_tx, &state);
        assert_eq!(resp.status_code, 405);
        assert!(
            resp.headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("Allow") && v == allow)
        );
    }

    runtime.shutdown();
    catalog.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn admin_http_pairing_validation_rejects_bad_inputs() {
    let (dir, state, runtime, _cloud, catalog) = setup_server("http-validate", false);
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let (_, initial, cache) = http_json(
        &state,
        &router_tx,
        "GET",
        "/cloud-notifications/status",
        None,
        None,
    );
    assert_eq!(cache.as_deref(), Some("no-store"));
    let nvr_id = initial["nvr_id"].as_str().unwrap().to_owned();
    let future_exp = now_unix_secs() + 10 * 24 * 3_600;
    let valid_jwt = make_relay_jwt(
        &nvr_id,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        future_exp,
    );

    // Wrong Content-Type -> 415.
    let bad_ct = Request::fake_http(
        "PUT",
        "/cloud-notifications/pairing",
        vec![("Content-Type".to_owned(), "text/plain".to_owned())],
        b"{}".to_vec(),
    );
    assert_eq!(handle_request(&bad_ct, &router_tx, &state).status_code, 415);

    // Oversized body > 4096 B -> 413.
    let oversized = Request::fake_http(
        "PUT",
        "/cloud-notifications/pairing",
        vec![("Content-Type".to_owned(), "application/json".to_owned())],
        vec![b' '; 4_097],
    );
    assert_eq!(
        handle_request(&oversized, &router_tx, &state).status_code,
        413
    );

    // Reject unknown service_origin field, stale revision, and invalid JWT claims.
    let bad_cases = [
        (
            400,
            json!({
                "expected_revision": 0, "nvr_id": nvr_id,
                "relay_token": valid_jwt, "relay_token_expires_at": future_exp,
                "enabled": true, "service_origin": "https://evil.example"
            }),
        ),
        (
            409,
            json!({
                "expected_revision": 9, "nvr_id": nvr_id,
                "relay_token": valid_jwt, "relay_token_expires_at": future_exp,
                "enabled": true
            }),
        ),
        (
            400,
            json!({
                "expected_revision": 0, "nvr_id": nvr_id,
                "relay_token": make_relay_jwt(&nvr_id, "https://evil.example", KEEPPEEK_PUSH_RELAY_AUDIENCE, KEEPPEEK_PUSH_RELAY_SCOPE, future_exp),
                "relay_token_expires_at": future_exp, "enabled": true
            }),
        ),
        (
            400,
            json!({
                "expected_revision": 0, "nvr_id": nvr_id,
                "relay_token": make_relay_jwt(&nvr_id, KEEPPEEK_PUSH_RELAY_ORIGIN, "wrong-aud", KEEPPEEK_PUSH_RELAY_SCOPE, future_exp),
                "relay_token_expires_at": future_exp, "enabled": true
            }),
        ),
        (
            400,
            json!({
                "expected_revision": 0, "nvr_id": nvr_id,
                "relay_token": make_relay_jwt(&nvr_id, KEEPPEEK_PUSH_RELAY_ORIGIN, KEEPPEEK_PUSH_RELAY_AUDIENCE, "wrong_scope", future_exp),
                "relay_token_expires_at": future_exp, "enabled": true
            }),
        ),
        (
            400,
            json!({
                "expected_revision": 0, "nvr_id": nvr_id,
                "relay_token": make_relay_jwt(NVR_B, KEEPPEEK_PUSH_RELAY_ORIGIN, KEEPPEEK_PUSH_RELAY_AUDIENCE, KEEPPEEK_PUSH_RELAY_SCOPE, future_exp),
                "relay_token_expires_at": future_exp, "enabled": true
            }),
        ),
        (
            400,
            json!({
                "expected_revision": 0, "nvr_id": nvr_id,
                "relay_token": make_relay_jwt(&nvr_id, KEEPPEEK_PUSH_RELAY_ORIGIN, KEEPPEEK_PUSH_RELAY_AUDIENCE, KEEPPEEK_PUSH_RELAY_SCOPE, now_unix_secs() - 10),
                "relay_token_expires_at": future_exp, "enabled": true
            }),
        ),
    ];
    for (expected_status, payload) in bad_cases {
        let (status, _, _) = http_json(
            &state,
            &router_tx,
            "PUT",
            "/cloud-notifications/pairing",
            None,
            Some(payload),
        );
        assert_eq!(status, expected_status);
    }

    runtime.shutdown();
    catalog.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn admin_http_pairing_lifecycle_stores_secret_tests_and_deletes() {
    let (dir, state, runtime, _cloud, catalog) = setup_server("http-lifecycle", false);
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    // First GET lazily creates stable nvr_id; second GET preserves it.
    let (s1, first, _) = http_json(
        &state,
        &router_tx,
        "GET",
        "/cloud-notifications/status",
        None,
        None,
    );
    let (s2, second, _) = http_json(
        &state,
        &router_tx,
        "GET",
        "/cloud-notifications/status",
        None,
        None,
    );
    assert_eq!((s1, s2), (200, 200));
    let nvr_id = first["nvr_id"].as_str().unwrap().to_owned();
    assert_eq!(second["nvr_id"].as_str(), Some(nvr_id.as_str()));
    assert_eq!(first["paired"].as_bool(), Some(false));

    // Pair with token expiring inside 7 days -> relay_token_expiring_soon == true.
    let soon_exp = now_unix_secs() + RELAY_TOKEN_ROTATE_LEAD_SECS - 3_600;
    let jwt = make_relay_jwt(
        &nvr_id,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        soon_exp,
    );
    let (put_status, paired, cache) = http_json(
        &state,
        &router_tx,
        "PUT",
        "/cloud-notifications/pairing",
        None,
        Some(json!({
            "expected_revision": 0,
            "nvr_id": nvr_id,
            "relay_token": jwt,
            "relay_token_expires_at": soon_exp + 86_400,
            "enabled": true
        })),
    );
    assert_eq!(put_status, 200);
    assert_eq!(cache.as_deref(), Some("no-store"));
    assert_eq!(paired["paired"].as_bool(), Some(true));
    assert_eq!(paired["relay_token_expires_at"].as_i64(), Some(soon_exp));
    assert_eq!(paired["relay_token_expiring_soon"].as_bool(), Some(true));
    assert!(!paired.to_string().contains(&jwt));

    // Verify config.toml stores only secret reference and secrets.toml has 0600 permissions.
    let config_text = std::fs::read_to_string(dir.join("config.toml")).unwrap();
    assert!(config_text.contains(KEEPPEEK_PUSH_RELAY_SECRET_REF));
    assert!(!config_text.contains(&jwt));
    let secrets_path = dir.join("secrets.toml");
    let secrets_text = std::fs::read_to_string(&secrets_path).unwrap();
    assert!(secrets_text.contains(KEEPPEEK_PUSH_RELAY_SECRET_KEY));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&secrets_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    // POST /test returns cloud_event_id and enforces 3/hr cap.
    for attempt in 0..4 {
        let (ts, body, _) = http_json(
            &state,
            &router_tx,
            "POST",
            "/cloud-notifications/test",
            None,
            None,
        );
        assert_eq!(ts, 200);
        if attempt < 3 {
            assert_eq!(body["accepted"].as_bool(), Some(true));
            assert!(body["cloud_event_id"].as_str().is_some());
        } else {
            assert_eq!(body["accepted"].as_bool(), Some(false));
            assert_eq!(body["failure"].as_str(), Some("cloud_local_limit"));
        }
    }

    // DELETE clears pairing, removes secret, and preserves stable nvr_id.
    let (del_status, _, del_cache) = http_json(
        &state,
        &router_tx,
        "DELETE",
        "/cloud-notifications/pairing",
        None,
        None,
    );
    assert_eq!(del_status, 204);
    assert_eq!(del_cache.as_deref(), Some("no-store"));
    let secrets_after = std::fs::read_to_string(&secrets_path).unwrap();
    assert!(!secrets_after.contains(KEEPPEEK_PUSH_RELAY_SECRET_KEY));
    let (_, after, _) = http_json(
        &state,
        &router_tx,
        "GET",
        "/cloud-notifications/status",
        None,
        None,
    );
    assert_eq!(after["paired"].as_bool(), Some(false));
    assert_eq!(after["nvr_id"].as_str(), Some(nvr_id.as_str()));

    runtime.shutdown();
    catalog.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn tamper_proof_jwt_expiry_blocks_outbound_calls_and_rotation_recovers() {
    let dir = std::env::temp_dir().join(format!("keeppeek-cloud-exp-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("config.toml");
    let now_secs = 2_000_000_000_i64;
    let now_ms = now_secs * 1_000;
    let expired_jwt = make_relay_jwt(
        NVR_A,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        now_secs - 60,
    );
    std::fs::write(
        dir.join("secrets.toml"),
        format!("{KEEPPEEK_PUSH_RELAY_SECRET_KEY} = \"{expired_jwt}\"\n"),
    )
    .unwrap();
    // Tamper config metadata far into the future. Runtime must still enforce JWT exp.
    let tampered = Settings {
        revision: 1,
        enabled: true,
        image_previews_enabled: false,
        nvr_id: Some(NVR_A.to_owned()),
        signing_key_version: None,
        signing_key: None,
        relay_token: Some(KEEPPEEK_PUSH_RELAY_SECRET_REF.to_owned()),
        relay_token_expires_at: Some(now_secs + 365 * 86_400),
    };
    let transport = Arc::new(CountingBearerTransport {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let cloud = CloudSignalRuntime::open_with_transport(
        config_path,
        &dir.join("cloud-notifications.db"),
        tampered,
        transport.clone(),
        now_ms,
    )
    .unwrap();

    let status = cloud.status(now_ms);
    assert_eq!(status.state, CloudState::Unavailable);
    assert_eq!(status.last_failure, CloudFailureCode::Expired);
    cloud
        .enqueue_logical_event("exp-1", "rule-1", "evt-1", "cam-1", 1, now_ms)
        .unwrap();
    assert!(!cloud.step_once(now_ms, 0.5).unwrap());
    let test_res = cloud.send_test_signal(now_ms).unwrap();
    assert!(!test_res.accepted);
    assert_eq!(test_res.failure, CloudFailureCode::Expired);
    assert_eq!(transport.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Rotating to a fresh JWT clears expiry and allows outbound delivery.
    let fresh_exp = now_secs + 30 * 86_400;
    let fresh_jwt = make_relay_jwt(
        NVR_A,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        fresh_exp,
    );
    std::fs::write(
        dir.join("secrets.toml"),
        format!("{KEEPPEEK_PUSH_RELAY_SECRET_KEY} = \"{fresh_jwt}\"\n"),
    )
    .unwrap();
    cloud
        .apply_settings(
            Settings {
                revision: 2,
                enabled: true,
                image_previews_enabled: false,
                nvr_id: Some(NVR_A.to_owned()),
                signing_key_version: None,
                signing_key: None,
                relay_token: Some(KEEPPEEK_PUSH_RELAY_SECRET_REF.to_owned()),
                relay_token_expires_at: Some(fresh_exp),
            },
            now_ms + 1_000,
        )
        .unwrap();
    assert_eq!(cloud.status(now_ms + 1_000).state, CloudState::Ready);
    assert!(cloud.send_test_signal(now_ms + 1_000).unwrap().accepted);
    assert_eq!(transport.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    drop(cloud);
    std::fs::remove_dir_all(dir).unwrap();
}
