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
            ..Settings::default()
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
        ..Settings::default()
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
                ..Settings::default()
            },
            now_ms + 1_000,
        )
        .unwrap();
    let rotated_status = cloud.status(now_ms + 1_000);
    assert_eq!(rotated_status.state, CloudState::Ready);
    assert_eq!(rotated_status.last_failure, CloudFailureCode::None);
    assert!(cloud.send_test_signal(now_ms + 1_000).unwrap().accepted);
    assert_eq!(transport.calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    drop(cloud);
    std::fs::remove_dir_all(dir).unwrap();
}

struct CapturingBearerTransport {
    bodies: std::sync::Mutex<Vec<Vec<u8>>>,
}

impl SignalTransport for CapturingBearerTransport {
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
        body: &[u8],
    ) -> SignalDeliveryOutcome {
        self.bodies.lock().unwrap().push(body.to_vec());
        SignalDeliveryOutcome::Accepted
    }
}

#[test]
fn http_e2ee_pairing_and_test_signal_round_trips_encrypted_metadata_and_blob() {
    use crate::config::cloud_notifications::{
        KEEPPEEK_PUSH_E2EE_SECRET_KEY, KEEPPEEK_PUSH_E2EE_SECRET_REF,
    };
    use crate::notifications::cloud_e2ee::{
        NvrE2eePrivateKey, PushAadContext, decode_fixed_b64url, generate_synthetic_test_jpeg,
        open_push_blob, open_push_payload,
    };

    let dir = std::env::temp_dir().join(format!("keeppeek-cloud-e2ee-http-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("config.toml");
    std::fs::write(&config_path, "").unwrap();
    let transport = Arc::new(CapturingBearerTransport {
        bodies: std::sync::Mutex::new(Vec::new()),
    });
    let cloud = CloudSignalRuntime::open_with_transport(
        config_path.clone(),
        &dir.join("cloud-notifications.db"),
        Settings::default(),
        transport.clone(),
        1_000_000,
    )
    .unwrap();
    let runtime =
        crate::notifications::Runtime::open_with_cloud(&config_path, cloud.clone()).unwrap();
    let catalog = crate::storage::RecordingCatalog::open(&dir.join("recordings.db")).unwrap();
    let event_store =
        crate::storage::EventStore::new(catalog.handle(), &dir.join("events"), 10 * 1024 * 1024)
            .unwrap();
    let state = ServerState::empty()
        .with_camera_config_path(config_path.clone())
        .with_event_store(event_store)
        .with_notifications(runtime.handle())
        .with_cloud_notifications(cloud);
    let cam_cfg: crate::cameras::CameraConfig =
        toml::from_str("ip = '192.0.2.42'\nname = 'Garden Cam'").unwrap();
    let cam_entry = super::super::camera_entry(&cam_cfg, None);
    let cam_id = cam_entry.info.id.clone();
    state.cameras.write().unwrap().push(cam_entry);
    let sample_jpeg = generate_synthetic_test_jpeg().unwrap();
    state.camera_snapshots.seed_from_jpeg(&cam_id, &sample_jpeg);
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();

    let (status_code, initial, _) = http_json(
        &state,
        &router_tx,
        "GET",
        "/cloud-notifications/status",
        None,
        None,
    );
    assert_eq!(status_code, 200);
    let nvr_id = initial["nvr_id"].as_str().unwrap().to_owned();
    let nvr_pub_b64 = initial["nvr_e2ee_public_key"].as_str().unwrap().to_owned();
    assert!(!nvr_pub_b64.is_empty());
    assert_eq!(initial["e2ee_enabled"].as_bool(), Some(false));
    assert_eq!(initial["encrypted_details_enabled"].as_bool(), Some(false));
    assert_eq!(
        initial["encrypted_snapshots_enabled"].as_bool(),
        Some(false)
    );

    let app_priv_bytes = [0x22_u8; 32];
    let app_key = NvrE2eePrivateKey::from_raw_bytes(app_priv_bytes).unwrap();
    let future_exp = now_unix_secs() + 10 * 24 * 3_600;
    let jwt = make_relay_jwt(
        &nvr_id,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        future_exp,
    );

    // 1) Default pairing sends regular v1 wake signals with zero encryption flags enabled.
    let (put_status, default_paired, _) = http_json(
        &state,
        &router_tx,
        "PUT",
        "/cloud-notifications/pairing",
        None,
        Some(json!({
            "expected_revision": 0,
            "nvr_id": nvr_id,
            "relay_token": jwt,
            "relay_token_expires_at": future_exp,
            "enabled": true,
            "device_e2ee_public_key": app_key.public_key_b64url()
        })),
    );
    assert_eq!(put_status, 200);
    assert_eq!(default_paired["e2ee_enabled"].as_bool(), Some(false));
    assert_eq!(
        default_paired["encrypted_details_enabled"].as_bool(),
        Some(false)
    );
    assert_eq!(
        default_paired["encrypted_snapshots_enabled"].as_bool(),
        Some(false)
    );

    let (test1_status, test1_resp, _) = http_json(
        &state,
        &router_tx,
        "POST",
        "/cloud-notifications/test",
        None,
        None,
    );
    assert_eq!(test1_status, 200);
    assert_eq!(test1_resp["accepted"].as_bool(), Some(true));
    let wire1: Value = serde_json::from_slice(&transport.bodies.lock().unwrap()[0]).unwrap();
    assert_eq!(wire1["v"].as_u64(), Some(1));
    assert!(wire1.get("enc").is_none());
    assert!(wire1.get("encrypted_blob").is_none());

    // 2) Details-only pairing sends v2 with camera name + "Peekaboo" and no snapshot blob.
    let (put2_status, details_paired, _) = http_json(
        &state,
        &router_tx,
        "PUT",
        "/cloud-notifications/pairing",
        None,
        Some(json!({
            "expected_revision": 1,
            "nvr_id": nvr_id,
            "relay_token": jwt,
            "relay_token_expires_at": future_exp,
            "enabled": true,
            "encrypted_details_enabled": true,
            "encrypted_snapshots_enabled": false
        })),
    );
    assert_eq!(put2_status, 200);
    assert_eq!(details_paired["e2ee_enabled"].as_bool(), Some(true));
    assert_eq!(
        details_paired["encrypted_details_enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        details_paired["encrypted_snapshots_enabled"].as_bool(),
        Some(false)
    );

    let (test2_status, test2_resp, _) = http_json(
        &state,
        &router_tx,
        "POST",
        "/cloud-notifications/test",
        None,
        None,
    );
    assert_eq!(test2_status, 200);
    assert_eq!(test2_resp["accepted"].as_bool(), Some(true));
    let wire2: Value = serde_json::from_slice(&transport.bodies.lock().unwrap()[1]).unwrap();
    assert_eq!(wire2["v"].as_u64(), Some(2));
    assert!(wire2.get("encrypted_blob").is_none());
    let nvr_pub = decode_fixed_b64url::<32>(&nvr_pub_b64, "nvr_e2ee_public_key").unwrap();
    let ctx2 = PushAadContext {
        nvr_id: *Uuid::parse_str(&nvr_id).unwrap().as_bytes(),
        cloud_event_id: *Uuid::parse_str(wire2["cloud_event_id"].as_str().unwrap())
            .unwrap()
            .as_bytes(),
        issued_at: wire2["issued_at"].as_i64().unwrap(),
    };
    let (meta2, _, _) = open_push_payload(
        wire2["enc"].as_str().unwrap(),
        &app_priv_bytes,
        &nvr_pub,
        ctx2,
    )
    .unwrap();
    assert_eq!(meta2.camera_name.as_deref(), Some("Garden Cam"));
    assert_eq!(meta2.label.as_deref(), Some("Peekaboo"));
    assert!(meta2.blob.is_none());

    // 3) Details + snapshots pairing captures the seeded camera JPEG and seals it in v2 blob.
    let (put3_status, full_paired, _) = http_json(
        &state,
        &router_tx,
        "PUT",
        "/cloud-notifications/pairing",
        None,
        Some(json!({
            "expected_revision": 2,
            "nvr_id": nvr_id,
            "relay_token": jwt,
            "relay_token_expires_at": future_exp,
            "enabled": true,
            "encrypted_details_enabled": true,
            "encrypted_snapshots_enabled": true
        })),
    );
    assert_eq!(put3_status, 200);
    assert_eq!(full_paired["e2ee_enabled"].as_bool(), Some(true));
    assert_eq!(full_paired["e2ee_recipient_count"].as_u64(), Some(1));
    assert_eq!(
        full_paired["encrypted_details_enabled"].as_bool(),
        Some(true)
    );
    assert_eq!(
        full_paired["encrypted_snapshots_enabled"].as_bool(),
        Some(true)
    );

    let config_text = std::fs::read_to_string(&config_path).unwrap();
    assert!(config_text.contains(KEEPPEEK_PUSH_E2EE_SECRET_REF));
    let secrets_path = dir.join("secrets.toml");
    let secrets_text = std::fs::read_to_string(&secrets_path).unwrap();
    assert!(secrets_text.contains(KEEPPEEK_PUSH_E2EE_SECRET_KEY));
    assert!(
        !config_text.contains(
            secrets_text
                .lines()
                .find(|l| l.contains(KEEPPEEK_PUSH_E2EE_SECRET_KEY))
                .unwrap()
                .split('"')
                .nth(1)
                .unwrap()
        )
    );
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

    let (test3_status, test3_resp, _) = http_json(
        &state,
        &router_tx,
        "POST",
        "/cloud-notifications/test",
        None,
        None,
    );
    assert_eq!(test3_status, 200);
    assert_eq!(test3_resp["accepted"].as_bool(), Some(true));

    let wire3: Value = serde_json::from_slice(&transport.bodies.lock().unwrap()[2]).unwrap();
    assert_eq!(wire3["v"].as_u64(), Some(2));
    assert_eq!(wire3["nvr_id"].as_str(), Some(nvr_id.as_str()));
    let cloud_event_id = wire3["cloud_event_id"].as_str().unwrap();
    let issued_at = wire3["issued_at"].as_i64().unwrap();
    let enc = wire3["enc"].as_str().unwrap();
    let blob_id = wire3["blob_id"].as_str().unwrap();
    let blob_token_sha256 = wire3["blob_token_sha256"].as_str().unwrap();
    let encrypted_blob_b64 = wire3["encrypted_blob"].as_str().unwrap();
    assert_eq!(blob_id.len(), 32);
    assert_eq!(blob_token_sha256.len(), 64);

    let ctx3 = PushAadContext {
        nvr_id: *Uuid::parse_str(&nvr_id).unwrap().as_bytes(),
        cloud_event_id: *Uuid::parse_str(cloud_event_id).unwrap().as_bytes(),
        issued_at,
    };
    let (meta3, dek3, eph_pub3) = open_push_payload(enc, &app_priv_bytes, &nvr_pub, ctx3).unwrap();
    assert_eq!(meta3.camera_name.as_deref(), Some("Garden Cam"));
    assert_eq!(meta3.label.as_deref(), Some("Peekaboo"));
    let descriptor = meta3
        .blob
        .expect("test signal should attach encrypted JPEG descriptor");
    assert_eq!(descriptor.id, blob_id);
    let raw_blob = URL_SAFE_NO_PAD
        .decode(encrypted_blob_b64.as_bytes())
        .unwrap();
    let jpeg = open_push_blob(&raw_blob, &descriptor, &dek3, &eph_pub3, ctx3).unwrap();
    assert!(jpeg.starts_with(&[0xFF, 0xD8, 0xFF]));

    let (del_status, _, _) = http_json(
        &state,
        &router_tx,
        "DELETE",
        "/cloud-notifications/pairing",
        None,
        None,
    );
    assert_eq!(del_status, 204);
    let (_, after, _) = http_json(
        &state,
        &router_tx,
        "GET",
        "/cloud-notifications/status",
        None,
        None,
    );
    assert_eq!(after["e2ee_enabled"].as_bool(), Some(false));
    assert_eq!(after["e2ee_recipient_count"].as_u64(), Some(0));
    assert_eq!(after["encrypted_details_enabled"].as_bool(), Some(false));
    assert_eq!(after["encrypted_snapshots_enabled"].as_bool(), Some(false));
    assert_eq!(
        after["nvr_e2ee_public_key"].as_str(),
        Some(nvr_pub_b64.as_str())
    );

    runtime.shutdown();
    catalog.shutdown();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn e2ee_rbac_disable_validation_and_no_cross_camera_mixup() {
    use crate::config::cloud_notifications::{
        KEEPPEEK_PUSH_E2EE_SECRET_KEY, KEEPPEEK_PUSH_E2EE_SECRET_REF,
    };
    use crate::notifications::cloud::StagedCloudContext;
    use crate::notifications::cloud_e2ee::{
        NvrE2eePrivateKey, PushAadContext, decode_fixed_b64url, encode_b64url, open_push_blob,
        open_push_payload,
    };

    // 1) Restricted User cannot enroll E2EE keys or enable encrypted details/snapshots.
    let (dir, state, runtime, cloud, catalog) = setup_server("e2ee-guards", false);
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let (_, initial, _) = http_json(
        &state,
        &router_tx,
        "GET",
        "/cloud-notifications/status",
        None,
        None,
    );
    let nvr_id = initial["nvr_id"].as_str().unwrap().to_owned();
    let nvr_pub_b64 = initial["nvr_e2ee_public_key"].as_str().unwrap().to_owned();
    let nvr_pub = decode_fixed_b64url::<32>(&nvr_pub_b64, "nvr_pub").unwrap();
    let future_exp = now_unix_secs() + 10 * 24 * 3_600;
    let jwt = make_relay_jwt(
        &nvr_id,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        future_exp,
    );

    let restricted = state
        .access_manager
        .create_credential("Restricted User", None, AccessRole::User, None, 1_000)
        .unwrap();
    state
        .access_manager
        .set_camera_access(
            restricted.metadata.id,
            restricted.metadata.revision,
            CameraAccess {
                all_cameras: false,
                group_ids: Vec::new(),
                camera_ids: vec!["front-gate".to_owned()],
            },
        )
        .unwrap();
    let restricted_key = restricted.access_key.canonical();
    let app_priv = [0x22_u8; 32];
    let app_key = NvrE2eePrivateKey::from_raw_bytes(app_priv).unwrap();
    let remote = SocketAddr::from(([203, 0, 113, 9], 42_001));
    let restricted_body = serde_json::to_vec(&json!({
        "expected_revision": 0,
        "nvr_id": nvr_id,
        "relay_token": jwt,
        "relay_token_expires_at": future_exp,
        "enabled": true,
        "device_e2ee_public_key": app_key.public_key_b64url(),
        "encrypted_details_enabled": true
    }))
    .unwrap();
    let restricted_req = Request::fake_https_from(
        remote,
        "PUT",
        "/cloud-notifications/pairing",
        vec![
            (
                "Authorization".to_owned(),
                format!("Bearer {restricted_key}"),
            ),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ],
        restricted_body,
    );
    let (status_403, _, _) =
        read_json_response(handle_request(&restricted_req, &router_tx, &state));
    assert_eq!(status_403, 403);

    // 2) Low-order device key returns 400 without mutating secrets.toml.
    let secrets_path = dir.join("secrets.toml");
    let secrets_before = std::fs::read_to_string(&secrets_path).unwrap();
    let (status_400, _, _) = http_json(
        &state,
        &router_tx,
        "PUT",
        "/cloud-notifications/pairing",
        None,
        Some(json!({
            "expected_revision": 0,
            "nvr_id": nvr_id,
            "relay_token": jwt,
            "relay_token_expires_at": future_exp,
            "enabled": true,
            "device_e2ee_public_key": encode_b64url(&[0_u8; 32]),
            "encrypted_details_enabled": true
        })),
    );
    assert_eq!(status_400, 400);
    assert_eq!(
        std::fs::read_to_string(&secrets_path).unwrap(),
        secrets_before
    );

    // 3) Valid E2EE pairing succeeds; WebRTC UpdateCloudNotificationSettings(enabled=false)
    //    disables cleanly instead of failing validation with 400.
    let (status_ok, _, _) = http_json(
        &state,
        &router_tx,
        "PUT",
        "/cloud-notifications/pairing",
        None,
        Some(json!({
            "expected_revision": 0,
            "nvr_id": nvr_id,
            "relay_token": jwt,
            "relay_token_expires_at": future_exp,
            "enabled": true,
            "device_e2ee_public_key": app_key.public_key_b64url(),
            "encrypted_details_enabled": true,
            "encrypted_snapshots_enabled": true
        })),
    );
    assert_eq!(status_ok, 200);
    let admin_session = SessionId::from_u64(40);
    state
        .api_session_owners
        .lock()
        .unwrap()
        .insert(admin_session, local_test_session());
    let handler = test_control_handler(state);
    let disable_resp = send_cloud(
        &handler,
        admin_session,
        cloud_notification_command::Action::UpdateSettings(
            proto::UpdateCloudNotificationSettings {
                expected_revision: 1,
                enabled: false,
                image_previews_enabled: false,
            },
        ),
    );
    assert!(matches!(
        disable_resp.result,
        Some(control_response::Result::Ok(_))
    ));
    let after_disable = cloud.settings();
    assert!(!after_disable.enabled);
    assert!(!after_disable.encrypted_details_enabled);
    assert!(!after_disable.encrypted_snapshots_enabled);
    drop(handler);
    runtime.shutdown();
    catalog.shutdown();

    // 4) Production event pipeline binds E2EE context to pending.logical_id so a post-accept
    //    revision update for Front Door cannot overwrite Backyard Camera's payload, and retries
    //    reuse the exact same persisted v2 bytes.
    struct FlakyOnceCapture {
        calls: std::sync::Mutex<Vec<Vec<u8>>>,
    }
    impl SignalTransport for FlakyOnceCapture {
        fn send_signal(&self, _: &str, _: &[u8; CANONICAL_BODY_BYTES]) -> SignalDeliveryOutcome {
            panic!("expected bearer JSON");
        }
        fn send_bearer_json_signal(
            &self,
            _: &str,
            _: &RelayBearerToken,
            body: &[u8],
        ) -> SignalDeliveryOutcome {
            let mut guard = self.calls.lock().unwrap();
            guard.push(body.to_vec());
            if guard.len() == 2 {
                SignalDeliveryOutcome::DependencyFailure
            } else {
                SignalDeliveryOutcome::Accepted
            }
        }
    }

    let nvr_key_b64 = std::fs::read_to_string(&secrets_path)
        .unwrap()
        .lines()
        .find(|l| l.contains(KEEPPEEK_PUSH_E2EE_SECRET_KEY))
        .unwrap()
        .split('"')
        .nth(1)
        .unwrap()
        .to_owned();
    let nvr_key_bytes = decode_fixed_b64url::<32>(&nvr_key_b64, "nvr_priv").unwrap();
    let nvr_key = NvrE2eePrivateKey::from_raw_bytes(nvr_key_bytes).unwrap();
    let recipient = crate::notifications::cloud_e2ee::E2eeRecipient::from_public_key_b64url(
        &app_key.public_key_b64url(),
    )
    .unwrap();
    let e2ee_transport = Arc::new(FlakyOnceCapture {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let settings = Settings {
        revision: 1,
        enabled: true,
        encrypted_details_enabled: true,
        encrypted_snapshots_enabled: true,
        nvr_id: Some(nvr_id.clone()),
        relay_token: Some(KEEPPEEK_PUSH_RELAY_SECRET_REF.to_owned()),
        relay_token_expires_at: Some(future_exp),
        e2ee_private_key: Some(KEEPPEEK_PUSH_E2EE_SECRET_REF.to_owned()),
        e2ee_recipients: vec![crate::config::cloud_notifications::E2eeRecipientConfig {
            key_id: recipient.key_id_hex(),
            public_key: recipient.public_key_b64url(),
        }],
        ..Settings::default()
    };
    let e2ee_cloud = CloudSignalRuntime::open_with_transport(
        dir.join("config.toml"),
        &dir.join("cloud-e2ee-mixup.db"),
        settings,
        e2ee_transport.clone(),
        2_000_000,
    )
    .unwrap();
    let thumb_path = dir.join("backyard.jpg");
    std::fs::write(
        &thumb_path,
        crate::notifications::cloud_e2ee::generate_synthetic_test_jpeg().unwrap(),
    )
    .unwrap();

    // Deliver logical-A (Front Door) so it becomes accepted.
    assert!(e2ee_cloud.stage_logical_event_with_context(
        "logical-A",
        "rule-1",
        "evt-A",
        "front-door",
        1,
        2_000_000,
        StagedCloudContext {
            camera_name: Some("Front Door".to_owned()),
            label: Some("person".to_owned()),
            score: Some(0.95),
            attachment_path: None,
            suppress_snapshot: false,
        },
    ));
    assert!(e2ee_cloud.step_once(2_000_000, 0.5).unwrap());

    // Queue logical-B (Backyard) and flush BEFORE claim.
    assert!(e2ee_cloud.stage_logical_event_with_context(
        "logical-B",
        "rule-1",
        "evt-B",
        "backyard",
        1,
        2_005_000,
        StagedCloudContext {
            camera_name: Some("Backyard".to_owned()),
            label: Some("dog".to_owned()),
            score: Some(f64::NAN),
            attachment_path: Some(thumb_path.to_string_lossy().into_owned()),
            suppress_snapshot: false,
        },
    ));
    e2ee_cloud.flush_staged().unwrap();

    // Now stage a post-accept revision update for logical-A (Front Door).
    assert!(e2ee_cloud.stage_logical_event_with_context(
        "logical-A",
        "rule-1",
        "evt-A",
        "front-door",
        2,
        2_006_000,
        StagedCloudContext {
            camera_name: Some("Front Door".to_owned()),
            label: Some("intruder".to_owned()),
            score: Some(0.99),
            attachment_path: None,
            suppress_snapshot: false,
        },
    ));

    // Attempt 1 for logical-B returns DependencyFailure; Attempt 2 succeeds with identical bytes.
    assert!(e2ee_cloud.step_once(2_040_000, 0.5).unwrap());
    assert!(e2ee_cloud.step_once(2_100_000, 0.5).unwrap());

    let calls = e2ee_transport.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[1], calls[2],
        "retry must resend exact persisted v2 bytes"
    );
    let wire_b: Value = serde_json::from_slice(&calls[1]).unwrap();
    assert_eq!(wire_b["v"].as_u64(), Some(2));
    let ctx_b = PushAadContext {
        nvr_id: *Uuid::parse_str(&nvr_id).unwrap().as_bytes(),
        cloud_event_id: *Uuid::parse_str(wire_b["cloud_event_id"].as_str().unwrap())
            .unwrap()
            .as_bytes(),
        issued_at: wire_b["issued_at"].as_i64().unwrap(),
    };
    let (meta_b, dek_b, eph_b) = open_push_payload(
        wire_b["enc"].as_str().unwrap(),
        &app_priv,
        nvr_key.public_key_bytes(),
        ctx_b,
    )
    .unwrap();
    assert_eq!(meta_b.camera_name.as_deref(), Some("Backyard"));
    assert_eq!(meta_b.label.as_deref(), Some("dog"));
    assert_eq!(meta_b.score, None);
    let desc_b = meta_b.blob.expect("Backyard JPEG descriptor expected");
    let raw_b = URL_SAFE_NO_PAD
        .decode(wire_b["encrypted_blob"].as_str().unwrap().as_bytes())
        .unwrap();
    let jpeg_b = open_push_blob(&raw_b, &desc_b, &dek_b, &eph_b, ctx_b).unwrap();
    assert!(jpeg_b.starts_with(&[0xFF, 0xD8, 0xFF]));
    assert_eq!(nvr_pub, *nvr_key.public_key_bytes());

    drop(calls);
    drop(e2ee_cloud);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn safe_secrets_error_reason_classifies_without_leaking_paths_or_secrets() {
    let raw_io = std::io::Error::from_raw_os_error(5);
    let expected_io = format!("{}, os error 5", raw_io.kind());
    let io_err = anyhow::Error::new(raw_io)
        .context("unable to write C:\\private\\secrets.toml with SECRET_VALUE_123");
    let reason = super::safe_secrets_error_reason(&io_err);
    assert_eq!(reason, expected_io);
    assert!(!reason.contains("secrets.toml"));
    assert!(!reason.contains("SECRET_VALUE_123"));

    let io_no_code = anyhow::Error::new(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "private export ACL could not be verified",
    ));
    assert_eq!(
        super::safe_secrets_error_reason(&io_no_code),
        "permission denied"
    );

    let parse_err =
        anyhow::anyhow!("unable to parse /secret/path/secrets.toml; bad TOML SECRET_ABC");
    assert_eq!(
        super::safe_secrets_error_reason(&parse_err),
        "invalid TOML format"
    );
    let utf8_err = anyhow::anyhow!("secrets file /secret/path must be valid UTF-8");
    assert_eq!(
        super::safe_secrets_error_reason(&utf8_err),
        "invalid UTF-8 encoding"
    );
    let count_err = anyhow::anyhow!("secrets file cannot contain more than 1024 entries");
    assert_eq!(
        super::safe_secrets_error_reason(&count_err),
        "too many secret entries"
    );
    let size_err = anyhow::anyhow!("secrets file /secret/path exceeds 1048576 bytes");
    assert_eq!(
        super::safe_secrets_error_reason(&size_err),
        "secrets file exceeds size limit"
    );
    let key_err = anyhow::anyhow!("invalid secret key 'BAD-KEY'");
    assert_eq!(
        super::safe_secrets_error_reason(&key_err),
        "invalid secret key"
    );
    let value_err = anyhow::anyhow!("secret value must not be empty");
    assert_eq!(
        super::safe_secrets_error_reason(&value_err),
        "invalid secret value"
    );
}

#[test]
fn http_pairing_on_fresh_nvr_writes_relay_and_e2ee_secrets_atomically() {
    use crate::config::cloud_notifications::KEEPPEEK_PUSH_E2EE_SECRET_KEY;

    let (dir, state, runtime, cloud, catalog) = setup_server("fresh-atomic-pair", false);
    let (_router, router_tx) = crate::runtime::Router::new().unwrap();
    let nvr_id = Uuid::new_v4().hyphenated().to_string();
    let future_exp = now_unix_secs() + 10 * 24 * 3_600;
    let jwt = make_relay_jwt(
        &nvr_id,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        future_exp,
    );

    let (put_status, paired, _) = http_json(
        &state,
        &router_tx,
        "PUT",
        "/cloud-notifications/pairing",
        None,
        Some(json!({
            "expected_revision": 0,
            "nvr_id": nvr_id,
            "relay_token": jwt,
            "relay_token_expires_at": future_exp,
            "enabled": true
        })),
    );
    assert_eq!(put_status, 200);
    assert!(paired["paired"].as_bool().unwrap_or(false));
    assert!(paired["nvr_e2ee_public_key"].as_str().is_some());

    let secrets_path = dir.join("secrets.toml");
    let keys = crate::config::secrets_store::list_secret_keys(&secrets_path).unwrap();
    assert!(keys.contains(&KEEPPEEK_PUSH_RELAY_SECRET_KEY.to_owned()));
    assert!(keys.contains(&KEEPPEEK_PUSH_E2EE_SECRET_KEY.to_owned()));

    drop(router_tx);
    drop(state);
    drop(runtime);
    drop(cloud);
    drop(catalog);
    std::fs::remove_dir_all(dir).unwrap();
}

struct E2eeResolverFixture {
    dir: std::path::PathBuf,
    nvr_id: String,
    nvr_key: crate::notifications::cloud_e2ee::NvrE2eePrivateKey,
    app_priv: [u8; 32],
    settings: Settings,
    resolver_calls: Arc<std::sync::atomic::AtomicUsize>,
    sent_calls: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
    cloud: CloudSignalRuntime,
    expected_jpeg: Vec<u8>,
}

fn setup_e2ee_resolver_fixture(label: &str, fail_first_send: bool) -> E2eeResolverFixture {
    use crate::config::cloud_notifications::{
        E2eeRecipientConfig, KEEPPEEK_PUSH_E2EE_SECRET_KEY, KEEPPEEK_PUSH_E2EE_SECRET_REF,
    };
    use crate::notifications::cloud_e2ee::{
        E2eeRecipient, NvrE2eePrivateKey, generate_synthetic_test_jpeg,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CapturingTransport {
        calls: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        fail_first_send: bool,
    }
    impl SignalTransport for CapturingTransport {
        fn send_signal(&self, _: &str, _: &[u8; CANONICAL_BODY_BYTES]) -> SignalDeliveryOutcome {
            panic!("expected bearer JSON");
        }
        fn send_bearer_json_signal(
            &self,
            _: &str,
            _: &RelayBearerToken,
            body: &[u8],
        ) -> SignalDeliveryOutcome {
            let mut guard = self.calls.lock().unwrap();
            guard.push(body.to_vec());
            if self.fail_first_send && guard.len() == 1 {
                SignalDeliveryOutcome::DependencyFailure
            } else {
                SignalDeliveryOutcome::Accepted
            }
        }
    }

    let dir = std::env::temp_dir().join(format!("cloud-e2ee-{label}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = dir.join("config.toml");
    std::fs::write(&config_path, "").unwrap();
    let secrets_path = dir.join("secrets.toml");
    let nvr_id = Uuid::new_v4().hyphenated().to_string();
    let future_exp = now_unix_secs() + 10 * 24 * 3_600;
    let jwt = make_relay_jwt(
        &nvr_id,
        KEEPPEEK_PUSH_RELAY_ORIGIN,
        KEEPPEEK_PUSH_RELAY_AUDIENCE,
        KEEPPEEK_PUSH_RELAY_SCOPE,
        future_exp,
    );
    let nvr_key = NvrE2eePrivateKey::generate().unwrap();
    let app_priv = [0x42_u8; 32];
    let app_key = NvrE2eePrivateKey::from_raw_bytes(app_priv).unwrap();
    let recipient = E2eeRecipient::from_public_key_b64url(&app_key.public_key_b64url()).unwrap();
    crate::config::secrets_store::set_secret_entry(
        &secrets_path,
        KEEPPEEK_PUSH_RELAY_SECRET_KEY,
        &jwt,
    )
    .unwrap();
    crate::config::secrets_store::set_secret_entry(
        &secrets_path,
        KEEPPEEK_PUSH_E2EE_SECRET_KEY,
        nvr_key.to_b64url().as_str(),
    )
    .unwrap();

    let expected_jpeg = generate_synthetic_test_jpeg().unwrap();
    let resolver_jpeg = expected_jpeg.clone();
    let resolver_calls = Arc::new(AtomicUsize::new(0));
    let resolver_counter = resolver_calls.clone();
    let sent_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let transport = Arc::new(CapturingTransport {
        calls: sent_calls.clone(),
        fail_first_send,
    });
    let settings = Settings {
        revision: 1,
        enabled: true,
        encrypted_details_enabled: true,
        encrypted_snapshots_enabled: true,
        nvr_id: Some(nvr_id.clone()),
        relay_token: Some(KEEPPEEK_PUSH_RELAY_SECRET_REF.to_owned()),
        relay_token_expires_at: Some(future_exp),
        e2ee_private_key: Some(KEEPPEEK_PUSH_E2EE_SECRET_REF.to_owned()),
        e2ee_recipients: vec![E2eeRecipientConfig {
            key_id: recipient.key_id_hex(),
            public_key: recipient.public_key_b64url(),
        }],
        ..Settings::default()
    };
    let cloud = CloudSignalRuntime::open_with_transport(
        config_path,
        &dir.join("cloud.db"),
        settings.clone(),
        transport,
        2_000_000,
    )
    .unwrap()
    .with_snapshot_resolver(Arc::new(move |event_id, source_id| {
        assert_eq!(event_id, "evt-1");
        assert_eq!(source_id, "front-door");
        resolver_counter.fetch_add(1, Ordering::SeqCst);
        Some(resolver_jpeg.clone())
    }));
    E2eeResolverFixture {
        dir,
        nvr_id,
        nvr_key,
        app_priv,
        settings,
        resolver_calls,
        sent_calls,
        cloud,
        expected_jpeg,
    }
}

#[test]
fn e2ee_cloud_resolves_snapshot_via_resolver_when_attachment_missing() {
    use crate::notifications::cloud::StagedCloudContext;
    use crate::notifications::cloud_e2ee::{PushAadContext, open_push_blob, open_push_payload};
    use std::sync::atomic::Ordering;

    let fixture = setup_e2ee_resolver_fixture("resolver-ok", true);

    assert!(fixture.cloud.stage_logical_event_with_context(
        "logical-1",
        "rule-1",
        "evt-1",
        "front-door",
        1,
        2_000_000,
        StagedCloudContext {
            camera_name: Some("Front Door".to_owned()),
            label: Some("person".to_owned()),
            score: Some(0.92),
            attachment_path: None,
            suppress_snapshot: false,
        },
    ));
    assert!(fixture.cloud.step_once(2_000_000, 0.5).unwrap());
    assert!(fixture.cloud.step_once(2_060_000, 0.5).unwrap());

    assert_eq!(fixture.resolver_calls.load(Ordering::SeqCst), 1);
    let calls = fixture.sent_calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0], calls[1],
        "retry must resend exact persisted v2 bytes without re-invoking resolver"
    );
    let wire: Value = serde_json::from_slice(&calls[0]).unwrap();
    let ctx = PushAadContext {
        nvr_id: *Uuid::parse_str(&fixture.nvr_id).unwrap().as_bytes(),
        cloud_event_id: *Uuid::parse_str(wire["cloud_event_id"].as_str().unwrap())
            .unwrap()
            .as_bytes(),
        issued_at: wire["issued_at"].as_i64().unwrap(),
    };
    let (meta, dek, eph) = open_push_payload(
        wire["enc"].as_str().unwrap(),
        &fixture.app_priv,
        fixture.nvr_key.public_key_bytes(),
        ctx,
    )
    .unwrap();
    let desc = meta.blob.expect("resolved JPEG descriptor expected");
    let raw = URL_SAFE_NO_PAD
        .decode(wire["encrypted_blob"].as_str().unwrap().as_bytes())
        .unwrap();
    let decrypted = open_push_blob(&raw, &desc, &dek, &eph, ctx).unwrap();
    assert_eq!(decrypted, fixture.expected_jpeg);

    drop(calls);
    drop(fixture.cloud);
    std::fs::remove_dir_all(fixture.dir).unwrap();
}

#[test]
fn e2ee_cloud_skips_snapshot_resolver_when_suppressed_or_disabled() {
    use crate::notifications::cloud::StagedCloudContext;
    use crate::notifications::cloud_e2ee::{PushAadContext, open_push_payload};
    use std::sync::atomic::Ordering;

    let mut fixture = setup_e2ee_resolver_fixture("resolver-skip", false);

    assert!(fixture.cloud.stage_logical_event_with_context(
        "logical-suppressed",
        "rule-1",
        "evt-1",
        "front-door",
        1,
        2_000_000,
        StagedCloudContext {
            camera_name: Some("Front Door".to_owned()),
            label: Some("person".to_owned()),
            score: None,
            attachment_path: None,
            suppress_snapshot: true,
        },
    ));
    assert!(fixture.cloud.step_once(2_000_000, 0.5).unwrap());

    fixture.settings.encrypted_snapshots_enabled = false;
    fixture
        .cloud
        .apply_settings(fixture.settings, 2_010_000)
        .unwrap();
    assert!(fixture.cloud.stage_logical_event_with_context(
        "logical-disabled",
        "rule-1",
        "evt-1",
        "front-door",
        1,
        2_015_000,
        StagedCloudContext {
            camera_name: Some("Front Door".to_owned()),
            label: Some("person".to_owned()),
            score: None,
            attachment_path: None,
            suppress_snapshot: false,
        },
    ));
    assert!(fixture.cloud.step_once(2_060_000, 0.5).unwrap());

    assert_eq!(fixture.resolver_calls.load(Ordering::SeqCst), 0);
    let calls = fixture.sent_calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    for body in calls.iter() {
        let wire: Value = serde_json::from_slice(body).unwrap();
        let ctx = PushAadContext {
            nvr_id: *Uuid::parse_str(&fixture.nvr_id).unwrap().as_bytes(),
            cloud_event_id: *Uuid::parse_str(wire["cloud_event_id"].as_str().unwrap())
                .unwrap()
                .as_bytes(),
            issued_at: wire["issued_at"].as_i64().unwrap(),
        };
        let (meta, _, _) = open_push_payload(
            wire["enc"].as_str().unwrap(),
            &fixture.app_priv,
            fixture.nvr_key.public_key_bytes(),
            ctx,
        )
        .unwrap();
        assert!(meta.blob.is_none());
    }

    drop(calls);
    drop(fixture.cloud);
    std::fs::remove_dir_all(fixture.dir).unwrap();
}

#[test]
fn publish_event_routes_person_detection_to_cloud_notification_runtime() {
    use crate::notifications::model::{
        Action, AttachmentPolicy, Channel, EnrichmentPolicy, FailurePolicy, Filter, Rule, Schedule,
        Template, Trigger,
    };

    let now_ms = i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    let (dir, state, runtime, cloud, catalog) = setup_server("publish-person-cloud", true);
    let mut settings = cloud.settings();
    settings.enabled = true;
    cloud.apply_settings(settings, now_ms).unwrap();

    let rule = Rule {
        id: "cloud-person".to_owned(),
        name: "Cloud person alerts".to_owned(),
        enabled: true,
        revision: 1,
        owner_id: "local".to_owned(),
        triggers: vec![Trigger::EventCreated, Trigger::EventUpdated],
        filter: Filter {
            event_kinds: vec!["person".to_owned()],
            ..Filter::default()
        },
        schedule: Schedule {
            timezone: "UTC".to_owned(),
            active_windows: Vec::new(),
            quiet_hours: None,
        },
        cooldowns: Vec::new(),
        rate_limits: Vec::new(),
        critical_bypass: None,
        enrichment: EnrichmentPolicy {
            deadline_ms: 5_000,
            maximum_revisions: 4,
            maximum_attempts: 2,
            maximum_attachment_bytes: 1_048_576,
            wake_after_deadline: true,
        },
        actions: vec![Action {
            enabled: true,
            channel: Channel::KeeppeekService,
            destination: String::new(),
            template: Template {
                title: "Person detected".to_owned(),
                body: String::new(),
            },
            attachment: AttachmentPolicy::WhenAvailable,
            allow_second_delivery: false,
        }],
        failure: FailurePolicy {
            maximum_attempts: 3,
            maximum_retry_interval_ms: 5_000,
            expiry_ms: 60_000,
        },
    };
    runtime.handle().save_draft(rule, 0, now_ms).unwrap();
    runtime
        .handle()
        .activate("cloud-person", "local", 0, 1, now_ms)
        .unwrap();

    let handler = test_control_handler(state);
    let timeline_event = TimelineEvent {
        id: "evt-person-1".to_owned(),
        revision: 1,
        camera_id: "testcam".to_owned(),
        stream: Some("sub".to_owned()),
        source: EventSource::KeepPeek,
        kind: "person".to_owned(),
        start_time_ms: now_ms,
        end_time_ms: None,
        confidence: Some(0.92),
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text: None,
        payload: None,
        attachments: Vec::new(),
        canonical_attachment_id: None,
        icon_key: "person".to_owned(),
        rejected_icon_key: None,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    };
    let wire_event = proto::Event {
        event_id: timeline_event.id.clone(),
        revision: timeline_event.revision,
        source_id: timeline_event.camera_id.clone(),
        event_type: timeline_event.kind.clone(),
        ..proto::Event::default()
    };

    handler.route_committed_event(wire_event, timeline_event, None);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        if cloud.metrics_snapshot(now_ms + 1_000).signals_accepted >= 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let metrics = cloud.metrics_snapshot(now_ms + 1_000);
    assert!(
        metrics.signals_accepted >= 1,
        "expected PublishEvent person detection to deliver cloud signal, got {metrics:?}"
    );

    drop(handler);
    runtime.shutdown();
    drop(cloud);
    drop(catalog);
    std::fs::remove_dir_all(dir).unwrap();
}
