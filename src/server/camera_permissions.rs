use super::{ApiPrincipal, ControlCommandError, ServerControlHandler};
use crate::{
    access::{AccessRole, CameraAccess, CameraAccessConflict},
    api::proto::{self, ok as control_ok},
    webrtc::ControlRequestHandler as _,
};
use prost::Message as _;
use uuid::Uuid;

pub(super) const NAMESPACE: &str = "keeppeek.camera-access";
pub(super) const CAPABILITY_ID: &str = "keeppeek.camera-access.v1";

pub(super) fn dispatch(
    handler: &ServerControlHandler,
    principal: &ApiPrincipal,
    command: proto::CameraAccessCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    if principal.role != AccessRole::Administrator {
        return Err(super::camera_access::denied());
    }
    let group_ids = available_groups(handler)?;
    let credential_id = match command.action {
        Some(proto::camera_access_command::Action::Get(request)) => {
            parse_credential_id(&request.credential_id)?
        }
        Some(proto::camera_access_command::Action::Update(request)) => update(handler, request)?,
        None => {
            return Err(invalid("camera access command has no action"));
        }
    };
    entry(handler, credential_id, group_ids).map(control_ok::Result::CameraAccessResult)
}

fn parse_credential_id(raw: &str) -> Result<Uuid, ControlCommandError> {
    let id = Uuid::parse_str(raw).map_err(|_| invalid("credential identity is invalid"))?;
    if id.to_string() != raw {
        return Err(invalid("credential identity must be a canonical UUID"));
    }
    Ok(id)
}

fn update(
    handler: &ServerControlHandler,
    request: proto::UpdateCameraAccess,
) -> Result<Uuid, ControlCommandError> {
    let id = parse_credential_id(&request.credential_id)?;
    let policy = validate_policy(CameraAccess {
        all_cameras: request.all_cameras,
        group_ids: request.group_ids,
        camera_ids: request.camera_ids,
    })?;
    let cameras = handler.state.camera_entries();
    if policy
        .camera_ids
        .iter()
        .any(|id| !cameras.iter().any(|camera| camera.info.id == *id))
    {
        return Err(invalid("camera access contains an unknown camera"));
    }
    if policy
        .group_ids
        .iter()
        .any(|group| !cameras.iter().any(|camera| camera.groups.contains(group)))
    {
        return Err(invalid("user access contains an unknown camera group"));
    }
    handler
        .state
        .access_manager
        .set_camera_access(id, request.expected_revision, policy)
        .map_err(|error| mutation_error(error, &request.credential_id))?;
    for session_id in handler.remove_credential_sessions(id) {
        handler.session_closed(session_id);
        handler.state.webrtc.request_api_session_close(session_id);
    }
    Ok(id)
}

fn validate_policy(policy: CameraAccess) -> Result<CameraAccess, ControlCommandError> {
    policy
        .validate()
        .map_err(|_| invalid("camera access IDs are invalid or duplicated"))?;
    Ok(policy)
}

fn entry(
    handler: &ServerControlHandler,
    id: Uuid,
    available_group_ids: Vec<String>,
) -> Result<proto::CameraAccessResult, ControlCommandError> {
    let (policy, metadata) = handler
        .state
        .access_manager
        .camera_access_settings(id)
        .ok_or_else(|| {
            ControlCommandError::new(proto::ErrorCode::NotFound, 404, "credential was not found")
        })?;
    Ok(proto::CameraAccessResult {
        credential_id: id.to_string(),
        revision: metadata.revision,
        all_cameras: policy.all_cameras,
        group_ids: policy.group_ids,
        camera_ids: policy.camera_ids,
        available_group_ids,
    })
}

fn available_groups(handler: &ServerControlHandler) -> Result<Vec<String>, ControlCommandError> {
    let group_ids = handler
        .state
        .camera_entries()
        .into_iter()
        .flat_map(|camera| camera.groups)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let inventory = CameraAccess {
        group_ids,
        ..Default::default()
    };
    inventory.validate().map_err(|_| {
        invalid("available camera groups exceed the user access ID or count limits")
    })?;
    Ok(inventory.group_ids)
}

fn mutation_error(error: anyhow::Error, key: &str) -> ControlCommandError {
    if let Some(conflict) = error.downcast_ref::<CameraAccessConflict>() {
        return ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "camera access changed; reload before saving",
        )
        .with_detail(prost_types::Any {
            type_url: "type.googleapis.com/keeppeek.webrtc.v1.StateStoreError".to_owned(),
            value: proto::StateStoreError {
                namespace: NAMESPACE.to_owned(),
                key: key.to_owned(),
                code: proto::StateStoreErrorCode::Conflict as i32,
                current_revision: Some(conflict.current_revision),
            }
            .encode_to_vec(),
        });
    }
    tracing::warn!(
        event = "camera_access_save_failed",
        "camera access update was rejected or could not be persisted"
    );
    ControlCommandError::new(
        proto::ErrorCode::Rejected,
        400,
        "camera access could not be saved",
    )
}

fn invalid(message: &'static str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_access_accepts_group_and_camera_lists_without_broadening_legacy_policies() {
        let policy = validate_policy(CameraAccess {
            all_cameras: false,
            group_ids: vec!["outdoor".to_owned()],
            camera_ids: vec!["192.0.2.10".to_owned()],
        })
        .expect("per-user access must accept group IDs");
        assert_eq!(policy.group_ids, ["outdoor"]);
        assert_eq!(policy.camera_ids, ["192.0.2.10"]);
        let without_groups = validate_policy(CameraAccess {
            all_cameras: false,
            group_ids: Vec::new(),
            camera_ids: vec!["192.0.2.10".to_owned()],
        })
        .unwrap();
        assert!(without_groups.group_ids.is_empty());
        assert!(
            validate_policy(CameraAccess {
                all_cameras: true,
                group_ids: vec!["outdoor".to_owned()],
                camera_ids: vec!["192.0.2.10".to_owned()],
            })
            .is_err()
        );
    }
}
