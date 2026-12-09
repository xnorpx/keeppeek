//! Aligned canonical camera detection status and per-detector toggle helpers.

use std::collections::{BTreeMap, HashSet};

use ::isapi::management::{Motion, Rule, RuleKind};
use serde_json::Value;
use tapo::blocking::{ControlClient, RequestIdempotency};
use tapo::control::{AiDetectorKind, probe_ai_detector, set_ai_detector};

use crate::api::{CANONICAL_DETECTION_TYPES, DetectionControl, MotionDetection};

use super::{
    CameraEntry, ControlCommandError, ReolinkClient, ServerState, VendorControl,
    execute_tapo_subrequest, hikvision_client, is_reolink_bcudp, proto, tapo_child_id, tapo_client,
    vendor_control,
};

/// Normalizes a raw detection name onto KeepPeek's 8 canonical detection types.
pub(in crate::server) fn normalize_detection_type(raw: &str) -> Option<&'static str> {
    let trimmed = raw.trim().to_ascii_lowercase();
    match trimmed.as_str() {
        "motion" => Some("motion"),
        "person" | "people" | "human" => Some("person"),
        "vehicle" | "car" => Some("vehicle"),
        "animal" | "pet" | "dog_cat" => Some("animal"),
        "package" => Some("package"),
        "line_crossing" | "linecrossing" | "line" => Some("line_crossing"),
        "intrusion" | "field" | "field_detection" => Some("intrusion"),
        "tamper" => Some("tamper"),
        _ => None,
    }
}

/// Builds the fixed-order 8-item canonical detection capability matrix for a camera.
pub(in crate::server) fn build_detections(
    camera: &CameraEntry,
    motion: &MotionDetection,
    discovered_kinds: &[String],
) -> Vec<DetectionControl> {
    let discovered = normalized_discovered_set(discovered_kinds);
    let mut non_motion = probe_non_motion_detections(camera);
    CANONICAL_DETECTION_TYPES
        .iter()
        .map(|&kind| {
            if kind == "motion" {
                return DetectionControl {
                    detection_type: kind.to_owned(),
                    supported: motion.supported || discovered.contains(kind),
                    controllable: motion.controllable,
                    enabled: motion.enabled,
                    error: motion.error.clone(),
                };
            }
            if let Some(mut item) = non_motion.remove(kind) {
                item.supported = item.supported || discovered.contains(kind);
                return item;
            }
            DetectionControl {
                detection_type: kind.to_owned(),
                supported: discovered.contains(kind),
                controllable: false,
                enabled: None,
                error: None,
            }
        })
        .collect()
}

/// Updates a specific non-motion canonical detector on cameras whose protocol supports it.
pub(in crate::server) fn set_specific_detection(
    camera: &CameraEntry,
    canonical_kind: &str,
    enabled: bool,
) -> Result<(), ControlCommandError> {
    if is_reolink_bcudp(camera) {
        return Err(unavailable_detection(canonical_kind));
    }
    match vendor_control(camera) {
        Some(VendorControl::Tapo) => set_tapo_detector(camera, canonical_kind, enabled),
        Some(VendorControl::Hikvision(route)) => {
            set_isapi_detector(camera, &route, canonical_kind, enabled)
        }
        _ => Err(unavailable_detection(canonical_kind)),
    }
}

fn normalized_discovered_set(discovered_kinds: &[String]) -> HashSet<&'static str> {
    discovered_kinds
        .iter()
        .filter_map(|raw| normalize_detection_type(raw))
        .collect()
}

fn probe_non_motion_detections(camera: &CameraEntry) -> BTreeMap<&'static str, DetectionControl> {
    if is_reolink_bcudp(camera) {
        return BTreeMap::new();
    }
    match vendor_control(camera) {
        Some(VendorControl::Tapo) => probe_tapo_detectors(camera),
        Some(VendorControl::Hikvision(route)) => probe_isapi_detectors(camera, &route),
        Some(VendorControl::Reolink) | None => probe_reolink_detectors(camera),
        Some(VendorControl::Dahua(_) | VendorControl::OnvifPtz(_)) => BTreeMap::new(),
    }
}

const fn canonical_tapo_ai_kind(kind: AiDetectorKind) -> Option<&'static str> {
    match kind {
        AiDetectorKind::People => Some("person"),
        AiDetectorKind::Vehicle => Some("vehicle"),
        AiDetectorKind::Pet => Some("animal"),
        AiDetectorKind::Package => Some("package"),
        AiDetectorKind::LineCrossing => Some("line_crossing"),
        AiDetectorKind::Tamper => Some("tamper"),
        AiDetectorKind::BabyCry => None,
    }
}

fn tapo_ai_kind_for_canonical(kind: &str) -> Option<AiDetectorKind> {
    match kind {
        "person" => Some(AiDetectorKind::People),
        "vehicle" => Some(AiDetectorKind::Vehicle),
        "animal" => Some(AiDetectorKind::Pet),
        "package" => Some(AiDetectorKind::Package),
        "line_crossing" => Some(AiDetectorKind::LineCrossing),
        "tamper" => Some(AiDetectorKind::Tamper),
        _ => None,
    }
}

fn tapo_media_channel(camera: &CameraEntry) -> Option<u32> {
    camera
        .configuration
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.media_channel)
}

fn tapo_detection_control(canonical: &str, enabled: bool) -> DetectionControl {
    DetectionControl {
        detection_type: canonical.to_owned(),
        supported: true,
        controllable: true,
        enabled: Some(enabled),
        error: None,
    }
}

fn probe_tapo_detectors(camera: &CameraEntry) -> BTreeMap<&'static str, DetectionControl> {
    let Ok((_, client)) = tapo_client(camera) else {
        return BTreeMap::new();
    };
    let child_id = tapo_child_id(camera);
    let channel = tapo_media_channel(camera);
    let mapped: Vec<(&'static str, AiDetectorKind)> = AiDetectorKind::ALL
        .iter()
        .filter_map(|&ai_kind| Some((canonical_tapo_ai_kind(ai_kind)?, ai_kind)))
        .collect();
    let mut map = BTreeMap::new();
    if child_id.is_none() {
        let subs: Vec<_> = mapped
            .iter()
            .map(|(_, ai_kind)| probe_ai_detector(*ai_kind, channel))
            .collect();
        if let Ok(items) = client.execute_batch(&subs, RequestIdempotency::IdempotentRead) {
            for ((canonical, ai_kind), item) in mapped.into_iter().zip(items) {
                if let Some(res) = item
                    && res.error_code == 0
                    && let Some(val) = res.result
                    && let Ok(cfg) = ai_kind.parse_response(&val, channel)
                {
                    map.insert(canonical, tapo_detection_control(canonical, cfg.enabled));
                }
            }
            return map;
        }
    }
    for (canonical, ai_kind) in mapped {
        if let Ok(val) = execute_tapo_subrequest(
            &client,
            child_id,
            probe_ai_detector(ai_kind, channel),
            RequestIdempotency::IdempotentRead,
        ) && let Ok(cfg) = ai_kind.parse_response(&val, channel)
        {
            map.insert(canonical, tapo_detection_control(canonical, cfg.enabled));
        }
    }
    map
}

fn probe_isapi_detectors(
    camera: &CameraEntry,
    route: &crate::isapi::Route,
) -> BTreeMap<&'static str, DetectionControl> {
    let mut map = BTreeMap::new();
    let Ok(mut client) = hikvision_client(camera, route) else {
        return map;
    };
    if let Ok(query) = Motion::query(route.channel)
        && let Ok(motion) = client.query(&query)
        && let Some(targets) = motion.target_types()
    {
        for (canonical, token) in [("person", "human"), ("vehicle", "vehicle")] {
            map.insert(
                canonical,
                DetectionControl {
                    detection_type: canonical.to_owned(),
                    supported: true,
                    controllable: true,
                    enabled: Some(targets.iter().any(|item| item == token)),
                    error: None,
                },
            );
        }
    }
    for (canonical, rule_kind) in [
        ("line_crossing", RuleKind::Line),
        ("intrusion", RuleKind::Field),
    ] {
        if let Ok(query) = Rule::query(rule_kind, route.channel)
            && let Ok(rule) = client.query(&query)
        {
            map.insert(
                canonical,
                DetectionControl {
                    detection_type: canonical.to_owned(),
                    supported: true,
                    controllable: true,
                    enabled: Some(rule.enabled()),
                    error: None,
                },
            );
        }
    }
    map
}

fn probe_reolink_detectors(camera: &CameraEntry) -> BTreeMap<&'static str, DetectionControl> {
    let Some(control) = camera.control.as_ref() else {
        return BTreeMap::new();
    };
    let mut client = ReolinkClient::new_with_http_port(control.ip, control.http_port);
    if client.login(&control.username, &control.password).is_err() {
        return BTreeMap::new();
    }
    let Ok(ai_state) = client.get_ai_state(0) else {
        return BTreeMap::new();
    };
    parse_reolink_ai_state(&ai_state)
}

pub(in crate::server) fn parse_reolink_ai_state(
    value: &Value,
) -> BTreeMap<&'static str, DetectionControl> {
    let root = value.get("AiState").unwrap_or(value);
    let mut map = BTreeMap::new();
    for (canonical, wire_key) in [
        ("person", "people"),
        ("vehicle", "vehicle"),
        ("animal", "dog_cat"),
        ("package", "package"),
    ] {
        let supported = root
            .get(wire_key)
            .and_then(|item| item.get("support"))
            .is_some_and(json_truthy);
        if supported {
            map.insert(
                canonical,
                DetectionControl {
                    detection_type: canonical.to_owned(),
                    supported: true,
                    controllable: false,
                    enabled: None,
                    error: None,
                },
            );
        }
    }
    map
}

fn json_truthy(val: &Value) -> bool {
    val.as_bool()
        .unwrap_or_else(|| val.as_i64().is_some_and(|n| n != 0))
}

fn set_tapo_detector(
    camera: &CameraEntry,
    canonical_kind: &str,
    enabled: bool,
) -> Result<(), ControlCommandError> {
    let ai_kind = tapo_ai_kind_for_canonical(canonical_kind)
        .ok_or_else(|| unavailable_detection(canonical_kind))?;
    let (_, client) = tapo_client(camera)
        .map_err(|err| ControlCommandError::new(proto::ErrorCode::Unavailable, 502, err.message))?;
    let child_id = tapo_child_id(camera);
    let channel = tapo_media_channel(camera);
    let current = read_tapo_ai_detector(&client, child_id, ai_kind, channel)
        .map_err(|_| unavailable_detection(canonical_kind))?;
    let sub = set_ai_detector(ai_kind, &current, enabled, None, channel).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("invalid {canonical_kind} detection update"),
        )
    })?;
    execute_tapo_subrequest(
        &client,
        child_id,
        sub,
        RequestIdempotency::NonIdempotentWrite,
    )
    .map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            format!("camera {canonical_kind} detection update failed"),
        )
    })?;
    let verified = read_tapo_ai_detector(&client, child_id, ai_kind, channel).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            format!("camera {canonical_kind} detection verification failed"),
        )
    })?;
    verify_detection_state(canonical_kind, enabled, verified.enabled)
}

fn read_tapo_ai_detector(
    client: &ControlClient,
    child_id: Option<&str>,
    ai_kind: AiDetectorKind,
    channel: Option<u32>,
) -> Result<tapo::model::DetectorConfig, tapo::error::Error> {
    let val = execute_tapo_subrequest(
        client,
        child_id,
        probe_ai_detector(ai_kind, channel),
        RequestIdempotency::IdempotentRead,
    )?;
    ai_kind.parse_response(&val, channel)
}

fn set_isapi_detector(
    camera: &CameraEntry,
    route: &crate::isapi::Route,
    canonical_kind: &str,
    enabled: bool,
) -> Result<(), ControlCommandError> {
    let mut client = hikvision_client(camera, route).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera client could not be opened",
        )
    })?;
    match canonical_kind {
        "person" | "vehicle" => {
            set_isapi_motion_target(&mut client, route, canonical_kind, enabled)
        }
        "line_crossing" | "intrusion" => {
            let rule_kind = if canonical_kind == "line_crossing" {
                RuleKind::Line
            } else {
                RuleKind::Field
            };
            set_isapi_rule(&mut client, route, canonical_kind, rule_kind, enabled)
        }
        _ => Err(unavailable_detection(canonical_kind)),
    }
}

fn set_isapi_motion_target(
    client: &mut ::isapi::blocking::Client,
    route: &crate::isapi::Route,
    canonical_kind: &str,
    enabled: bool,
) -> Result<(), ControlCommandError> {
    let target_token = if canonical_kind == "person" {
        "human"
    } else {
        "vehicle"
    };
    let mut motion = Motion::query(route.channel)
        .ok()
        .and_then(|q| client.query(&q).ok())
        .ok_or_else(|| unavailable_detection(canonical_kind))?;
    let Some(existing) = motion.target_types() else {
        return Err(unavailable_detection(canonical_kind));
    };
    let next: Vec<String> = next_isapi_targets(existing, target_token, enabled);
    let refs: Vec<&str> = next.iter().map(String::as_str).collect();
    motion.set_target_types(&refs).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("invalid Motion 2.0 target_types for {canonical_kind}"),
        )
    })?;
    let result = motion
        .update(route.channel)
        .ok()
        .and_then(|req| client.command(&req).ok())
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                format!("camera {canonical_kind} detection update failed"),
            )
        })?;
    if result.reboot_required() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera accepted detection change but requires a reboot",
        ));
    }
    let verified = Motion::query(route.channel)
        .ok()
        .and_then(|q| client.query(&q).ok())
        .and_then(|m| {
            m.target_types()
                .map(|t| t.iter().any(|item| item == target_token))
        })
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                format!("camera {canonical_kind} detection verification failed"),
            )
        })?;
    verify_detection_state(canonical_kind, enabled, verified)
}

fn next_isapi_targets(existing: &[String], target_token: &str, enabled: bool) -> Vec<String> {
    let mut next: Vec<String> = existing
        .iter()
        .filter(|item| item.as_str() != target_token)
        .cloned()
        .collect();
    if enabled && next.len() < 8 {
        next.push(target_token.to_owned());
    }
    next
}

fn set_isapi_rule(
    client: &mut ::isapi::blocking::Client,
    route: &crate::isapi::Route,
    canonical_kind: &str,
    rule_kind: RuleKind,
    enabled: bool,
) -> Result<(), ControlCommandError> {
    let mut rule = Rule::query(rule_kind, route.channel)
        .ok()
        .and_then(|q| client.query(&q).ok())
        .ok_or_else(|| unavailable_detection(canonical_kind))?;
    rule.set_enabled(enabled).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            format!("unable to update {canonical_kind} rule state"),
        )
    })?;
    let result = rule
        .update(route.channel)
        .ok()
        .and_then(|req| client.command(&req).ok())
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                format!("camera {canonical_kind} rule update failed"),
            )
        })?;
    if result.reboot_required() {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera accepted rule change but requires a reboot",
        ));
    }
    let verified = Rule::query(rule_kind, route.channel)
        .ok()
        .and_then(|q| client.query(&q).ok())
        .map(|r| r.enabled())
        .ok_or_else(|| {
            ControlCommandError::new(
                proto::ErrorCode::Unavailable,
                502,
                format!("camera {canonical_kind} rule verification failed"),
            )
        })?;
    verify_detection_state(canonical_kind, enabled, verified)
}

fn verify_detection_state(
    canonical_kind: &str,
    requested: bool,
    actual: bool,
) -> Result<(), ControlCommandError> {
    if actual != requested {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            502,
            format!("camera {canonical_kind} state was {actual} after requesting {requested}"),
        ));
    }
    Ok(())
}

pub(in crate::server) fn discovered_kinds_for_camera(
    state: &ServerState,
    camera: &CameraEntry,
) -> Vec<String> {
    camera
        .info
        .ip
        .parse()
        .ok()
        .and_then(|ip| state.health.events.snapshot(ip))
        .map(|snapshot| snapshot.kinds)
        .unwrap_or_default()
}

fn unavailable_detection(canonical_kind: &str) -> ControlCommandError {
    ControlCommandError::new(
        proto::ErrorCode::Unavailable,
        409,
        format!("{canonical_kind} detection control is unavailable for this camera"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cameras::{
        CameraBackend, CameraConfig, CameraRecordingMode, CameraTransport, EventRecordingStream,
    };
    use std::collections::HashMap;

    fn test_entry(ip: &str) -> CameraEntry {
        let config = CameraConfig {
            ip: ip.parse().unwrap(),
            name: None,
            display_name: None,
            manufacturer: None,
            username: "admin".to_owned(),
            password: "secret".to_owned(),
            onvif_port: None,
            http_port: None,
            main_rtsp_url: None,
            sub_rtsp_url: None,
            uid: None,
            backend: CameraBackend::Auto,
            transport: CameraTransport::Tcp,
            record_generic_motion_events: false,
            recording_mode: CameraRecordingMode::EventBoost,
            event_pre_recording_duration_secs: 0,
            event_recording_stream: EventRecordingStream::Main,
            event_recording_duration_secs: 60,
            live_audio: Default::default(),
            recorded_audio: Default::default(),
            tapo: None,
            events: Default::default(),
        };
        crate::server::camera_entry(&config, None)
    }

    #[test]
    fn canonical_detections_always_emit_fixed_order_and_mark_unsupported_disabled() {
        let entry = test_entry("192.0.2.10");
        let motion = MotionDetection {
            supported: true,
            controllable: false,
            enabled: None,
            error: None,
            detections: Vec::new(),
        };
        let discovered = vec![
            "Motion".to_owned(),
            "linecrossing".to_owned(),
            "Tamper".to_owned(),
        ];
        let rows = build_detections(&entry, &motion, &discovered);
        let types: Vec<&str> = rows.iter().map(|r| r.detection_type.as_str()).collect();
        assert_eq!(types, CANONICAL_DETECTION_TYPES);
        assert!(rows[0].supported && !rows[0].controllable); // motion
        assert!(!rows[1].supported && !rows[1].controllable); // person
        assert!(!rows[2].supported && !rows[2].controllable); // vehicle
        assert!(!rows[3].supported && !rows[3].controllable); // animal
        assert!(!rows[4].supported && !rows[4].controllable); // package
        assert!(rows[5].supported && !rows[5].controllable); // line_crossing
        assert!(!rows[6].supported && !rows[6].controllable); // intrusion
        assert!(rows[7].supported && !rows[7].controllable); // tamper
    }

    #[test]
    fn parses_reolink_ai_state_wrapped_and_unwrapped() {
        let wrapped = serde_json::json!({
            "AiState": {
                "channel": 0,
                "people": { "support": 1, "alarm_state": 0 },
                "vehicle": { "support": 1, "alarm_state": 1 },
                "dog_cat": { "support": 0, "alarm_state": 0 },
                "package": { "support": 1, "alarm_state": 0 }
            }
        });
        let parsed = parse_reolink_ai_state(&wrapped);
        assert!(
            parsed
                .get("person")
                .is_some_and(|d| d.supported && !d.controllable)
        );
        assert!(
            parsed
                .get("vehicle")
                .is_some_and(|d| d.supported && !d.controllable)
        );
        assert!(!parsed.contains_key("animal"));
        assert!(parsed.get("package").is_some_and(|d| d.supported));
    }

    #[test]
    fn reolink_udp_battery_never_wakes_and_rejects_specific_toggle() {
        let mut entry = test_entry("192.0.2.20");
        entry.info.is_reolink = true;
        entry.configuration.backend = CameraBackend::ReoProto;
        entry.configuration.transport = CameraTransport::Udp;
        entry.configuration.http_port = Some(9); // unreachable port: would fail/block if called
        let motion = MotionDetection {
            supported: true,
            controllable: false,
            enabled: None,
            error: None,
            detections: Vec::new(),
        };
        let rows = build_detections(&entry, &motion, &["person".to_owned()]);
        assert!(rows[1].supported);
        assert!(!rows[1].controllable);
        let err = set_specific_detection(&entry, "person", true).unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::Unavailable);
    }

    #[test]
    fn isapi_motion_targets_and_rules_read_and_toggle_cleanly() {
        let fake = test_hikvision::FakeHikvision::builder().start().unwrap();
        let config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nmanufacturer='Hikvision'\nusername='test'\npassword='test'\nhttp_port={}\n",
            fake.address().port()
        ))
        .unwrap();
        let mut cameras = crate::cameras::configured_cameras(&HashMap::from([(
            "test".to_owned(),
            vec![config.clone()],
        )]));
        let cam = cameras.remove(&config.ip).unwrap();
        let entry = crate::server::camera_entry(&config, Some(&cam));
        let state = ServerState::empty();
        state.upsert_camera(entry.clone());

        let initial = super::super::status(&entry, &[]);
        let find = |k: &str| {
            initial
                .detections
                .iter()
                .find(|d| d.detection_type == k)
                .unwrap()
        };
        assert_eq!(find("motion").enabled, Some(true));
        assert!(find("line_crossing").supported);
        assert!(find("line_crossing").controllable);
        assert_eq!(find("line_crossing").enabled, Some(true));
        assert_eq!(find("intrusion").enabled, Some(true));

        let disabled = super::super::set_motion(&state, "127.0.0.1", false, Some("intrusion"))
            .expect("ISAPI intrusion disable should succeed");
        let intrusion_off = disabled
            .detections
            .iter()
            .find(|d| d.detection_type == "intrusion")
            .unwrap();
        assert_eq!(intrusion_off.enabled, Some(false));

        let enabled = super::super::set_motion(&state, "127.0.0.1", true, Some("intrusion"))
            .expect("ISAPI intrusion enable should succeed");
        let intrusion_on = enabled
            .detections
            .iter()
            .find(|d| d.detection_type == "intrusion")
            .unwrap();
        assert_eq!(intrusion_on.enabled, Some(true));
    }

    #[test]
    fn unknown_detection_type_returns_invalid_request() {
        let entry = test_entry("192.0.2.30");
        let state = ServerState::empty();
        state.upsert_camera(entry);
        let err =
            super::super::set_motion(&state, "192.0.2.30", true, Some("laser_sharks")).unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::InvalidRequest);
    }

    #[test]
    fn normalize_maps_all_canonical_aliases() {
        assert_eq!(normalize_detection_type("Human"), Some("person"));
        assert_eq!(normalize_detection_type("dog_cat"), Some("animal"));
        assert_eq!(
            normalize_detection_type("linecrossing"),
            Some("line_crossing")
        );
        assert_eq!(normalize_detection_type("field"), Some("intrusion"));
        assert_eq!(normalize_detection_type("Tamper"), Some("tamper"));
        assert_eq!(normalize_detection_type("unknown"), None);
    }
}
