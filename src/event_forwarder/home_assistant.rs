use super::{
    config::MqttForwarderConfig,
    model::{Publication, event_topic, status_topic},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// ponytail: bound discovery payloads to keep retained broker state small.
pub(super) const MAX_DISCOVERY_CAMERAS: usize = 512;
const MAX_ID_PREFIX_BYTES: usize = 48;

const DETECTION_SENSORS: [(&str, &str, &str, bool); 6] = [
    ("motion", "Motion", "motion", false),
    ("person", "Person", "occupancy", false),
    ("vehicle", "Vehicle", "motion", false),
    ("animal", "Animal", "motion", false),
    ("package", "Package", "occupancy", false),
    ("doorbell_press", "Doorbell", "sound", true),
];

const HEALTH_SENSORS: [(&str, &str); 2] = [
    ("camera_offline", "Camera Offline"),
    ("recording_interrupted", "Recording Interrupted"),
];

const AVAILABILITY_TEMPLATE: &str =
    "{{ 'online' if value_json.state == 'connected' else 'offline' }}";
const CONNECTIVITY_VALUE_TEMPLATE: &str =
    "{{ 'ON' if value_json.state == 'connected' else 'OFF' }}";
const INTERVAL_EVENT_VALUE_TEMPLATE: &str = "{{ 'OFF' if value_json.transition == 'ended' else ('ON' if value_json.transition == 'created' or value_json.end_timestamp_ms is not defined else ('ON' if this is defined and this.state == 'on' else 'OFF')) }}";
const POINT_EVENT_VALUE_TEMPLATE: &str = "{{ 'ON' }}";
const HEALTH_EVENT_VALUE_TEMPLATE: &str =
    "{{ 'OFF' if value_json.transition == 'ended' else 'ON' }}";
const DETECTION_ATTRS_TEMPLATE: &str = "{{ {'event_id': value_json.event_id, 'transition': value_json.transition, 'confidence': value_json.confidence | default(none), 'zone': value_json.zone | default(none), 'timestamp_ms': value_json.timestamp_ms} | tojson }}";
const HEALTH_ATTRS_TEMPLATE: &str = "{{ {'event_id': value_json.event_id, 'transition': value_json.transition, 'severity': value_json.payload.severity | default(none), 'cause': value_json.payload.cause | default(none), 'timestamp_ms': value_json.timestamp_ms} | tojson }}";

/// Camera metadata used to build Home Assistant MQTT Discovery payloads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryCamera {
    pub source_id: String,
    pub display_name: String,
    pub manufacturer: Option<String>,
    pub model: Option<String>,
}

pub(super) fn discovery_publications(
    config: &MqttForwarderConfig,
    cameras: &[DiscoveryCamera],
) -> Vec<Publication> {
    if !config.home_assistant.enabled {
        return Vec::new();
    }
    let instance_key = sanitize_id(&config.instance_id);
    let node_id = format!("keeppeek_{instance_key}");
    let nvr_identifier = format!("keeppeek_nvr_{instance_key}");
    let status = status_topic(config);
    let availability = json!([{
        "topic": status,
        "value_template": AVAILABILITY_TEMPLATE,
    }]);
    let nvr_device = json!({
        "identifiers": [nvr_identifier],
        "name": format!("KeepPeek ({})", config.instance_id),
        "manufacturer": "KeepPeek",
        "model": "KeepPeek NVR",
        "sw_version": env!("CARGO_PKG_VERSION"),
    });

    let camera_slice = &cameras[..cameras.len().min(MAX_DISCOVERY_CAMERAS)];
    let mut publications = Vec::with_capacity(
        1 + camera_slice.len() * (DETECTION_SENSORS.len() + HEALTH_SENSORS.len()),
    );
    publications.push(nvr_connectivity_publication(
        config,
        &node_id,
        &nvr_identifier,
        &status,
        &nvr_device,
    ));

    for camera in camera_slice {
        append_camera_publications(
            &mut publications,
            config,
            camera,
            &node_id,
            &instance_key,
            &nvr_identifier,
            &availability,
        );
    }
    publications
}

pub(super) fn clear_discovery_publication(
    config: &MqttForwarderConfig,
    topic: String,
) -> Publication {
    Publication {
        dedup_key: format!("ha-discovery-clear:{topic}"),
        topic,
        payload: Vec::new(),
        qos: config.qos,
        retain: true,
        event_timestamp_ms: 0,
        content_type: "application/json".to_owned(),
        payload_format_indicator: Some(1),
        correlation_data: config.forwarder_id.as_bytes().to_vec(),
    }
}

fn nvr_connectivity_publication(
    config: &MqttForwarderConfig,
    node_id: &str,
    nvr_identifier: &str,
    status: &str,
    nvr_device: &Value,
) -> Publication {
    let topic = format!(
        "{}/binary_sensor/{node_id}/forwarder_connected/config",
        config.home_assistant.discovery_prefix
    );
    let payload = json!({
        "unique_id": format!("{nvr_identifier}_forwarder_connected"),
        "name": "MQTT Forwarder",
        "device_class": "connectivity",
        "entity_category": "diagnostic",
        "state_topic": status,
        "value_template": CONNECTIVITY_VALUE_TEMPLATE,
        "payload_on": "ON",
        "payload_off": "OFF",
        "device": nvr_device,
    });
    discovery_publication(config, topic, &payload)
}

fn append_camera_publications(
    publications: &mut Vec<Publication>,
    config: &MqttForwarderConfig,
    camera: &DiscoveryCamera,
    node_id: &str,
    instance_key: &str,
    nvr_identifier: &str,
    availability: &Value,
) {
    let cam_key = sanitize_id(&camera.source_id);
    let cam_identifier = format!("keeppeek_cam_{instance_key}_{cam_key}");
    let cam_device = json!({
        "identifiers": [cam_identifier],
        "via_device": nvr_identifier,
        "name": camera.display_name,
        "manufacturer": camera.manufacturer.as_deref().unwrap_or("KeepPeek"),
        "model": camera.model.as_deref().unwrap_or("IP Camera"),
    });
    for (event_type, label, device_class, is_point_event) in DETECTION_SENSORS {
        let state_topic = event_topic(config, &camera.source_id, event_type);
        let topic = format!(
            "{}/binary_sensor/{node_id}/{cam_key}_{event_type}/config",
            config.home_assistant.discovery_prefix
        );
        let value_template = if is_point_event {
            POINT_EVENT_VALUE_TEMPLATE
        } else {
            INTERVAL_EVENT_VALUE_TEMPLATE
        };
        let payload = json!({
            "unique_id": format!("{cam_identifier}_{event_type}"),
            "name": label,
            "device_class": device_class,
            "state_topic": state_topic,
            "value_template": value_template,
            "payload_on": "ON",
            "payload_off": "OFF",
            "off_delay": config.home_assistant.event_expiry_secs,
            "json_attributes_topic": state_topic,
            "json_attributes_template": DETECTION_ATTRS_TEMPLATE,
            "availability": availability,
            "device": cam_device,
        });
        publications.push(discovery_publication(config, topic, &payload));
    }
    for (event_type, label) in HEALTH_SENSORS {
        let state_topic = event_topic(config, &camera.source_id, event_type);
        let topic = format!(
            "{}/binary_sensor/{node_id}/{cam_key}_{event_type}/config",
            config.home_assistant.discovery_prefix
        );
        let payload = json!({
            "unique_id": format!("{cam_identifier}_{event_type}"),
            "name": label,
            "device_class": "problem",
            "entity_category": "diagnostic",
            "state_topic": state_topic,
            "value_template": HEALTH_EVENT_VALUE_TEMPLATE,
            "payload_on": "ON",
            "payload_off": "OFF",
            "json_attributes_topic": state_topic,
            "json_attributes_template": HEALTH_ATTRS_TEMPLATE,
            "availability": availability,
            "device": cam_device,
        });
        publications.push(discovery_publication(config, topic, &payload));
    }
}

fn discovery_publication(
    config: &MqttForwarderConfig,
    topic: String,
    payload: &Value,
) -> Publication {
    Publication {
        dedup_key: format!("ha-discovery:{topic}"),
        topic,
        payload: serde_json::to_vec(payload).unwrap_or_default(),
        qos: config.qos,
        retain: true,
        event_timestamp_ms: 0,
        content_type: "application/json".to_owned(),
        payload_format_indicator: Some(1),
        correlation_data: config.forwarder_id.as_bytes().to_vec(),
    }
}

pub(super) fn sanitize_id(raw: &str) -> String {
    let mut normalized = String::with_capacity(raw.len().min(MAX_ID_PREFIX_BYTES));
    let mut previous_underscore = false;
    for byte in raw.bytes() {
        let mapped = if byte.is_ascii_alphanumeric() || byte == b'-' {
            previous_underscore = false;
            byte.to_ascii_lowercase()
        } else if previous_underscore {
            continue;
        } else {
            previous_underscore = true;
            b'_'
        };
        if normalized.len() >= MAX_ID_PREFIX_BYTES {
            break;
        }
        normalized.push(char::from(mapped));
    }
    let trimmed = normalized.trim_matches('_');
    let prefix = if trimmed.is_empty() { "item" } else { trimmed };
    let result = if raw == prefix {
        prefix.to_owned()
    } else {
        let digest = Sha256::digest(raw.as_bytes());
        format!(
            "{prefix}_{:02x}{:02x}{:02x}{:02x}",
            digest[0], digest[1], digest[2], digest[3]
        )
    };
    debug_assert!(
        !result.is_empty(),
        "sanitized ID must not be empty for {raw:?}"
    );
    debug_assert!(
        result.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
        }),
        "sanitized ID {result:?} contains invalid characters for {raw:?}"
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event_forwarder::config::HomeAssistantDiscoveryConfig;

    fn enabled_config() -> MqttForwarderConfig {
        MqttForwarderConfig {
            enabled: true,
            username: Some("mqtt-user".to_owned()),
            password: Some("mqtt-secret".to_owned()),
            home_assistant: HomeAssistantDiscoveryConfig {
                enabled: true,
                discovery_prefix: "homeassistant".to_owned(),
                event_expiry_secs: 45,
            },
            ..MqttForwarderConfig::default()
        }
    }

    fn camera(id: &str, name: &str) -> DiscoveryCamera {
        DiscoveryCamera {
            source_id: id.to_owned(),
            display_name: name.to_owned(),
            manufacturer: Some("Reolink".to_owned()),
            model: Some("RLC-810A".to_owned()),
        }
    }

    #[test]
    fn disabled_discovery_emits_no_publications() {
        let config = MqttForwarderConfig::default();
        let pubs = discovery_publications(&config, &[camera("front", "Front Door")]);
        assert!(pubs.is_empty());
    }

    #[test]
    fn enabled_discovery_emits_nvr_and_camera_sensors_without_credentials() {
        let config = enabled_config();
        let cameras = [
            camera("192.168.1.10", "Front Door"),
            camera("driveway", "Driveway"),
        ];
        let pubs = discovery_publications(&config, &cameras);
        assert_eq!(pubs.len(), 1 + 2 * 8);

        let nvr_pub = &pubs[0];
        assert_eq!(
            nvr_pub.topic,
            "homeassistant/binary_sensor/keeppeek_home-nvr/forwarder_connected/config"
        );
        assert!(nvr_pub.retain);
        let nvr_json: Value = serde_json::from_slice(&nvr_pub.payload).unwrap();
        assert_eq!(nvr_json["device_class"], "connectivity");
        assert_eq!(nvr_json["state_topic"], status_topic(&config));

        for publication in &pubs {
            assert!(publication.retain);
            assert!(!publication.topic.contains("mqtt-user"));
            assert!(!publication.topic.contains("mqtt-secret"));
            let text = std::str::from_utf8(&publication.payload).unwrap();
            assert!(!text.contains("mqtt-user"));
            assert!(!text.contains("mqtt-secret"));
        }

        let front_motion = pubs
            .iter()
            .find(|item| {
                item.topic.ends_with("_motion/config") && item.topic.contains("192_168_1_10")
            })
            .unwrap();
        let motion_json: Value = serde_json::from_slice(&front_motion.payload).unwrap();
        assert_eq!(
            motion_json["state_topic"],
            event_topic(&config, "192.168.1.10", "motion")
        );
        assert_eq!(motion_json["off_delay"], 45);
        assert_eq!(
            motion_json["value_template"],
            "{{ 'OFF' if value_json.transition == 'ended' else ('ON' if value_json.transition == 'created' or value_json.end_timestamp_ms is not defined else ('ON' if this is defined and this.state == 'on' else 'OFF')) }}"
        );
        assert_eq!(motion_json["device"]["via_device"], "keeppeek_nvr_home-nvr");

        let front_offline = pubs
            .iter()
            .find(|item| {
                item.topic.ends_with("_camera_offline/config")
                    && item.topic.contains("192_168_1_10")
            })
            .unwrap();
        let offline_json: Value = serde_json::from_slice(&front_offline.payload).unwrap();
        assert_eq!(offline_json["device_class"], "problem");
        assert!(offline_json.get("off_delay").is_none());

        let front_doorbell = pubs
            .iter()
            .find(|item| {
                item.topic.ends_with("_doorbell_press/config")
                    && item.topic.contains("192_168_1_10")
            })
            .unwrap();
        let doorbell_json: Value = serde_json::from_slice(&front_doorbell.payload).unwrap();
        assert_eq!(
            doorbell_json["state_topic"],
            event_topic(&config, "192.168.1.10", "doorbell_press")
        );
        assert_eq!(doorbell_json["value_template"], "{{ 'ON' }}");
        assert_eq!(doorbell_json["off_delay"], 45);
    }

    #[test]
    fn sanitize_id_avoids_collisions_and_uses_safe_alphabet() {
        let dotted = sanitize_id("192.168.1.10");
        let dashed = sanitize_id("192-168-1-10");
        let spaced = sanitize_id("Front Door");
        let underscored = sanitize_id("front_door");
        assert_ne!(dotted, dashed);
        assert_ne!(spaced, underscored);
        assert_eq!(underscored, "front_door");
        for id in [dotted, dashed, spaced, underscored, sanitize_id("///")] {
            assert!(!id.is_empty());
            assert!(id.bytes().all(|byte| byte.is_ascii_lowercase()
                || byte.is_ascii_digit()
                || byte == b'_'
                || byte == b'-'));
        }
    }

    #[test]
    fn discovery_camera_count_is_bounded() {
        let config = enabled_config();
        let cameras: Vec<DiscoveryCamera> = (0..MAX_DISCOVERY_CAMERAS + 5)
            .map(|idx| camera(&format!("cam-{idx}"), &format!("Camera {idx}")))
            .collect();
        let pubs = discovery_publications(&config, &cameras);
        assert_eq!(pubs.len(), 1 + MAX_DISCOVERY_CAMERAS * 8);
    }
}
