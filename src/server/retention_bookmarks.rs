use super::{ApiPrincipal, ControlCommandError, ServerState, camera_access, event_search_catalog};
use crate::access::AccessRole;
use crate::api::proto;
use crate::storage::catalog::retention_bookmarks::{
    self, CreateRetentionBookmarkInput, DEFAULT_PAGE_SIZE, Failure, RetentionBookmark,
    RetentionBookmarkQuery,
};
use prost::Message as _;

pub(super) const CAPABILITY_ID: &str = "keeppeek.bookmarks.v1";

pub(super) fn dispatch(
    state: &ServerState,
    principal: &ApiPrincipal,
    command: proto::RetentionBookmarkCommand,
) -> Result<proto::ok::Result, ControlCommandError> {
    let policy = camera_access::for_principal(state, principal)?;
    match command.action {
        Some(proto::retention_bookmark_command::Action::Create(request)) => {
            create(state, principal, &policy, request)
        }
        Some(proto::retention_bookmark_command::Action::List(request)) => {
            list(state, &policy, request)
        }
        Some(proto::retention_bookmark_command::Action::Delete(request)) => {
            delete(state, principal, &policy, request)
        }
        None => Err(invalid("retention bookmark action is required")),
    }
}

fn create(
    state: &ServerState,
    principal: &ApiPrincipal,
    policy: &crate::access::CameraAccess,
    request: proto::CreateRetentionBookmark,
) -> Result<proto::ok::Result, ControlCommandError> {
    camera_access::require_camera(policy, &request.source_id)?;
    if state.camera(&request.source_id).is_none() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::NotFound,
            404,
            "camera source does not exist",
        ));
    }
    let bookmark = event_search_catalog(state)?
        .create_retention_bookmark(CreateRetentionBookmarkInput {
            source_id: request.source_id,
            stream_id: request.stream_id,
            start_ms: request.start_ms,
            end_ms: request.end_ms,
            event_id: request.event_id,
            label: request.label,
            note: request.note,
            created_by: principal.id(),
        })
        .map_err(command_error)?;
    bounded_result(proto::RetentionBookmarkResult {
        result: Some(proto::retention_bookmark_result::Result::Bookmark(
            proto_bookmark(bookmark),
        )),
    })
}

fn list(
    state: &ServerState,
    policy: &crate::access::CameraAccess,
    request: proto::ListRetentionBookmarks,
) -> Result<proto::ok::Result, ControlCommandError> {
    camera_access::require_cameras(policy, &request.source_ids)?;
    let source_ids = if request.source_ids.is_empty() && !policy.all_cameras {
        policy.camera_ids.clone()
    } else {
        request.source_ids
    };
    let page_size = if request.page_size == 0 {
        DEFAULT_PAGE_SIZE
    } else {
        request.page_size
    };
    let page_token = if request.page_token.is_empty() {
        String::new()
    } else {
        super::open_event_page_token(state, &request.page_token)?
    };
    let page = event_search_catalog(state)?
        .list_retention_bookmarks(RetentionBookmarkQuery {
            source_ids,
            all_sources: policy.all_cameras,
            start_ms: request.start_ms,
            end_ms: request.end_ms,
            page_size,
            page_token,
        })
        .map_err(command_error)?;
    let next_page_token = if page.next_page_token.is_empty() {
        String::new()
    } else {
        super::seal_event_page_token(state, page.next_page_token)?
    };
    bounded_result(proto::RetentionBookmarkResult {
        result: Some(proto::retention_bookmark_result::Result::List(
            proto::RetentionBookmarkList {
                bookmarks: page.bookmarks.into_iter().map(proto_bookmark).collect(),
                total: page.total,
                next_page_token,
                catalog_protected_files: page.catalog_protected_files,
            },
        )),
    })
}

fn delete(
    state: &ServerState,
    principal: &ApiPrincipal,
    policy: &crate::access::CameraAccess,
    request: proto::DeleteRetentionBookmark,
) -> Result<proto::ok::Result, ControlCommandError> {
    let allowed_sources = if policy.all_cameras {
        None
    } else {
        Some(policy.camera_ids.clone())
    };
    let outcome = event_search_catalog(state)?
        .delete_retention_bookmark(
            &request.bookmark_id,
            &principal.id(),
            principal.role == AccessRole::Administrator,
            allowed_sources,
        )
        .map_err(command_error)?;
    bounded_result(proto::RetentionBookmarkResult {
        result: Some(proto::retention_bookmark_result::Result::DeleteResult(
            proto::RetentionBookmarkDeleteResult {
                bookmark_id: outcome.bookmark_id,
                deleted: outcome.deleted,
                catalog_protected_files: outcome.catalog_protected_files,
            },
        )),
    })
}

fn proto_bookmark(item: RetentionBookmark) -> proto::RetentionBookmark {
    proto::RetentionBookmark {
        id: item.id,
        source_id: item.source_id,
        stream_id: item.stream_id,
        start_ms: item.start_ms,
        end_ms: item.end_ms,
        event_id: item.event_id,
        label: item.label,
        note: item.note,
        created_by: item.created_by,
        created_at_ms: item.created_at_ms,
        protected_files: item.protected_files,
    }
}

fn bounded_result(
    result: proto::RetentionBookmarkResult,
) -> Result<proto::ok::Result, ControlCommandError> {
    if result.encoded_len() > crate::webrtc::MAX_CONTROL_MESSAGE_BYTES - 1_024 {
        return Err(invalid(
            "retention bookmark response exceeds its bound; request a smaller page",
        ));
    }
    Ok(proto::ok::Result::RetentionBookmarkResult(result))
}

fn invalid(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

fn command_error(error: anyhow::Error) -> ControlCommandError {
    let failure = error
        .downcast_ref::<retention_bookmarks::Failure>()
        .unwrap_or(&Failure::Unavailable);
    let (code, status) = match failure {
        Failure::Invalid(_) => (proto::ErrorCode::InvalidRequest, 400),
        Failure::Limit(_) => (proto::ErrorCode::Rejected, 429),
        Failure::Conflict(_) => (proto::ErrorCode::Rejected, 409),
        Failure::CameraForbidden | Failure::Forbidden => (proto::ErrorCode::Rejected, 403),
        Failure::NotFound => (proto::ErrorCode::NotFound, 404),
        Failure::Unavailable => (proto::ErrorCode::Unavailable, 503),
    };
    ControlCommandError::new(code, status, failure.message())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::access::CameraAccess;
    use crate::api::proto::ok as control_ok;
    use crate::api::proto::retention_bookmark_command::Action;
    use crate::api::proto::retention_bookmark_result::Result as BookmarkOk;
    use crate::server::{AuthenticatedCredential, CameraEntry};
    use crate::storage::catalog::{CatalogRecording, RecordingCatalog};

    fn camera_entry(ip: &str, name: &str) -> CameraEntry {
        let config: crate::cameras::CameraConfig =
            toml::from_str(&format!("ip = '{ip}'\nname = '{name}'")).unwrap();
        super::super::camera_entry(&config, None)
    }

    fn user_principal(state: &ServerState, name: &str, cameras: &[&str]) -> ApiPrincipal {
        let issued = state
            .access_manager
            .create_credential(name, None, AccessRole::User, None, 1_000)
            .unwrap();
        let policy = CameraAccess {
            all_cameras: false,
            group_ids: Vec::new(),
            camera_ids: cameras.iter().map(|id| (*id).to_owned()).collect(),
        };
        let updated = state
            .access_manager
            .set_camera_access(issued.metadata.id, issued.metadata.revision, policy)
            .unwrap();
        ApiPrincipal::credential(AuthenticatedCredential {
            id: updated.id,
            name: name.to_owned(),
            role: AccessRole::User,
            revision: updated.revision,
            expires_at_ms: None,
        })
    }

    #[test]
    fn capability_advertised_when_catalog_present_and_enforces_camera_auth() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-server-retention-bookmarks-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("catalog.db")).unwrap();
        let handle = catalog.handle();
        let cam_a = "192.0.2.10";
        let cam_b = "192.0.2.11";
        let media_a = directory.join("cam-a.mp4");
        let media_b = directory.join("cam-b.mp4");
        std::fs::write(&media_a, b"a").unwrap();
        std::fs::write(&media_b, b"b").unwrap();
        for (id, source, path) in [("rec-a", cam_a, &media_a), ("rec-b", cam_b, &media_b)] {
            handle
                .upsert_recording(CatalogRecording {
                    id: id.to_owned(),
                    stream_id: format!("{source}/main"),
                    source_id: Some(source.to_owned()),
                    logical_stream_id: Some("main".to_owned()),
                    started_at_ms: 1_000,
                    ended_at_ms: Some(10_000),
                    path: path.to_string_lossy().into_owned(),
                    init_offset: 0,
                    init_len: 4,
                    finalized: true,
                })
                .unwrap();
        }

        let state = ServerState::empty().with_recording_catalog(handle.clone());
        state.upsert_camera(camera_entry(cam_a, "Front"));
        state.upsert_camera(camera_entry(cam_b, "Driveway"));
        assert!(
            super::super::server_capability_ids(&state)
                .iter()
                .any(|id| id == CAPABILITY_ID)
        );

        let admin = ApiPrincipal::local(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        let user_a = user_principal(&state, "Alice", &[cam_a]);
        let user_b = user_principal(&state, "Bob", &[cam_b]);

        // Admin creates a pin on cam_b; user_a must be denied reading or deleting it.
        let control_ok::Result::RetentionBookmarkResult(proto::RetentionBookmarkResult {
            result: Some(BookmarkOk::Bookmark(admin_pin)),
        }) = dispatch(
            &state,
            &admin,
            proto::RetentionBookmarkCommand {
                action: Some(Action::Create(proto::CreateRetentionBookmark {
                    source_id: cam_b.to_owned(),
                    stream_id: None,
                    start_ms: 2_000,
                    end_ms: 8_000,
                    event_id: None,
                    label: "Admin pin".to_owned(),
                    note: String::new(),
                })),
            },
        )
        .unwrap()
        else {
            panic!("expected created bookmark");
        };

        // Negative auth: user_a cannot create on cam_b.
        let denied_create = dispatch(
            &state,
            &user_a,
            proto::RetentionBookmarkCommand {
                action: Some(Action::Create(proto::CreateRetentionBookmark {
                    source_id: cam_b.to_owned(),
                    stream_id: None,
                    start_ms: 2_000,
                    end_ms: 8_000,
                    event_id: None,
                    label: "Denied".to_owned(),
                    note: String::new(),
                })),
            },
        )
        .unwrap_err();
        assert_eq!(denied_create.code, proto::ErrorCode::Rejected);
        assert_eq!(denied_create._http_status, 403);

        // Negative auth: user_a cannot list cam_b explicitly.
        let denied_list = dispatch(
            &state,
            &user_a,
            proto::RetentionBookmarkCommand {
                action: Some(Action::List(proto::ListRetentionBookmarks {
                    source_ids: vec![cam_b.to_owned()],
                    start_ms: None,
                    end_ms: None,
                    page_size: 16,
                    page_token: String::new(),
                })),
            },
        )
        .unwrap_err();
        assert_eq!(denied_list.code, proto::ErrorCode::Rejected);
        assert_eq!(denied_list._http_status, 403);

        // Unfiltered list for user_a excludes cam_b's pin.
        let control_ok::Result::RetentionBookmarkResult(proto::RetentionBookmarkResult {
            result: Some(BookmarkOk::List(list_a)),
        }) = dispatch(
            &state,
            &user_a,
            proto::RetentionBookmarkCommand {
                action: Some(Action::List(proto::ListRetentionBookmarks {
                    source_ids: vec![],
                    start_ms: None,
                    end_ms: None,
                    page_size: 16,
                    page_token: String::new(),
                })),
            },
        )
        .unwrap()
        else {
            panic!("expected bookmark list");
        };
        assert_eq!(list_a.total, 0);
        assert!(list_a.bookmarks.is_empty());

        // Negative auth: user_a cannot delete cam_b's pin; user_b also cannot delete admin's pin.
        let denied_delete_cam = dispatch(
            &state,
            &user_a,
            proto::RetentionBookmarkCommand {
                action: Some(Action::Delete(proto::DeleteRetentionBookmark {
                    bookmark_id: admin_pin.id.clone(),
                })),
            },
        )
        .unwrap_err();
        assert_eq!(denied_delete_cam.code, proto::ErrorCode::Rejected);
        assert_eq!(denied_delete_cam.message, "camera access is not permitted");

        let denied_delete_owner = dispatch(
            &state,
            &user_b,
            proto::RetentionBookmarkCommand {
                action: Some(Action::Delete(proto::DeleteRetentionBookmark {
                    bookmark_id: admin_pin.id,
                })),
            },
        )
        .unwrap_err();
        assert_eq!(denied_delete_owner.code, proto::ErrorCode::Rejected);
        assert_eq!(
            denied_delete_owner.message,
            "only the bookmark creator or an administrator can remove this retention pin"
        );

        // Authorized user_a creates and deletes on cam_a; non-existent camera returns 404 for admin.
        let missing_cam = dispatch(
            &state,
            &admin,
            proto::RetentionBookmarkCommand {
                action: Some(Action::Create(proto::CreateRetentionBookmark {
                    source_id: "cam-missing".to_owned(),
                    stream_id: None,
                    start_ms: 1_000,
                    end_ms: 2_000,
                    event_id: None,
                    label: "Missing".to_owned(),
                    note: String::new(),
                })),
            },
        )
        .unwrap_err();
        assert_eq!(missing_cam.code, proto::ErrorCode::NotFound);
        assert_eq!(missing_cam._http_status, 404);

        let control_ok::Result::RetentionBookmarkResult(proto::RetentionBookmarkResult {
            result: Some(BookmarkOk::Bookmark(user_a_pin)),
        }) = dispatch(
            &state,
            &user_a,
            proto::RetentionBookmarkCommand {
                action: Some(Action::Create(proto::CreateRetentionBookmark {
                    source_id: cam_a.to_owned(),
                    stream_id: None,
                    start_ms: 1_000,
                    end_ms: 5_000,
                    event_id: Some("evt-a".to_owned()),
                    label: "Door event".to_owned(),
                    note: String::new(),
                })),
            },
        )
        .unwrap()
        else {
            panic!("expected user_a bookmark");
        };
        assert_eq!(user_a_pin.protected_files, 1);

        let control_ok::Result::RetentionBookmarkResult(proto::RetentionBookmarkResult {
            result: Some(BookmarkOk::DeleteResult(deleted)),
        }) = dispatch(
            &state,
            &user_a,
            proto::RetentionBookmarkCommand {
                action: Some(Action::Delete(proto::DeleteRetentionBookmark {
                    bookmark_id: user_a_pin.id,
                })),
            },
        )
        .unwrap()
        else {
            panic!("expected delete result");
        };
        assert!(deleted.deleted);
        assert_eq!(deleted.catalog_protected_files, 1);

        drop(state);
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }
}
