use super::config::MqttForwarderConfig;
use serde::Serialize;
use serde_json::Value;
use url::form_urlencoded::byte_serialize;

pub const SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventTransition {
    Created,
    Updated,
    Ended,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NormalizedEvent {
    pub schema_version: u8,
    pub instance_id: String,
    pub event_id: String,
    pub revision: u64,
    pub transition: EventTransition,
    pub source_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_kind: Option<String>,
    pub origin: String,
    pub event_type: String,
    pub timestamp_ms: i64,
    pub start_timestamp_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_timestamp_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounding_box: Option<BoundingBox>,
    #[serde(skip_serializing_if = "Value::is_null")]
    pub payload: Value,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<NormalizedAttachment>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BoundingBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NormalizedAttachment {
    pub attachment_id: String,
    pub attachment_type: String,
    pub content_type: String,
    pub ordinal: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub byte_len: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_ms: Option<i64>,
    pub status: AttachmentStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentStatus {
    Available,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Publication {
    pub dedup_key: String,
    pub topic: String,
    pub payload: Vec<u8>,
    pub qos: u8,
    pub retain: bool,
    pub event_timestamp_ms: i64,
    pub content_type: String,
    pub payload_format_indicator: Option<u8>,
    pub correlation_data: Vec<u8>,
}

impl Publication {
    pub(crate) fn event(
        config: &MqttForwarderConfig,
        event: &NormalizedEvent,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            dedup_key: format!(
                "event:{}:{}:{}",
                event.instance_id, event.event_id, event.revision
            ),
            topic: event_topic(config, &event.source_id, &event.event_type),
            payload: serde_json::to_vec(event)?,
            qos: config.qos,
            retain: config.retain_events,
            event_timestamp_ms: event.timestamp_ms,
            content_type: "application/json".to_owned(),
            payload_format_indicator: Some(1),
            correlation_data: event.event_id.as_bytes().to_vec(),
        })
    }
}

pub fn event_topic(config: &MqttForwarderConfig, source_id: &str, event_type: &str) -> String {
    format!(
        "{}/{}/sources/{}/events/{}",
        config.topic_prefix,
        encode_topic_segment(&config.instance_id),
        encode_topic_segment(source_id),
        encode_topic_segment(event_type)
    )
}

pub fn status_topic(config: &MqttForwarderConfig) -> String {
    format!(
        "{}/{}/forwarders/{}/status",
        config.topic_prefix,
        encode_topic_segment(&config.instance_id),
        encode_topic_segment(&config.forwarder_id)
    )
}

fn encode_topic_segment(value: &str) -> String {
    byte_serialize(value.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalized_event(revision: u64, transition: EventTransition) -> NormalizedEvent {
        NormalizedEvent {
            schema_version: SCHEMA_VERSION,
            instance_id: "home-nvr".to_owned(),
            event_id: "motion-42".to_owned(),
            revision,
            transition,
            source_id: "front-door".to_owned(),
            media_kind: Some("sub".to_owned()),
            origin: "camera".to_owned(),
            event_type: "motion".to_owned(),
            timestamp_ms: 1_786_800_001_000,
            start_timestamp_ms: 1_786_800_000_000,
            end_timestamp_ms: Some(1_786_800_006_500),
            confidence: Some(0.94),
            zone: Some("porch".to_owned()),
            text: Some("Person waiting at the porch".to_owned()),
            bounding_box: Some(BoundingBox {
                x: 0.31,
                y: 0.16,
                width: 0.22,
                height: 0.71,
            }),
            payload: serde_json::json!({
                "object_class": "person",
                "icon_key": "motion",
            }),
            attachments: vec![NormalizedAttachment {
                attachment_id: "snapshot-0".to_owned(),
                attachment_type: "thumbnail".to_owned(),
                content_type: "image/jpeg".to_owned(),
                ordinal: 0,
                byte_len: Some(1_024),
                timestamp_ms: Some(1_786_800_000_000),
                status: AttachmentStatus::Available,
            }],
        }
    }

    #[test]
    fn publication_key_preserves_revision_for_redelivery() {
        let config = MqttForwarderConfig::default();
        let event = normalized_event(3, EventTransition::Updated);
        let publication = Publication::event(&config, &event).unwrap();
        assert_eq!(publication.dedup_key, "event:home-nvr:motion-42:3");
        assert_eq!(publication.content_type, "application/json");
        assert_eq!(publication.payload_format_indicator, Some(1));
        assert_eq!(publication.correlation_data, b"motion-42");
        assert_eq!(
            publication.topic,
            "keeppeek/home-nvr/sources/front-door/events/motion"
        );
    }

    #[test]
    fn topic_segments_cannot_inject_hierarchy_or_wildcards() {
        let config = MqttForwarderConfig::default();
        assert_eq!(
            event_topic(&config, "front/door+#", "motion/person"),
            "keeppeek/home-nvr/sources/front%2Fdoor%2B%23/events/motion%2Fperson"
        );
    }
}
