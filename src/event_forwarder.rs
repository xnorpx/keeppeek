use crate::{
    operational_events::{OperationalTransition, OperationalTransitionKind},
    shutdown::Shutdown,
    storage::metadata::TimelineEvent,
};
use keeppeek_event_forwarder::{
    config::MqttForwarderConfig,
    model::{
        AttachmentStatus, BoundingBox, EventTransition, NormalizedAttachment, NormalizedEvent,
        SCHEMA_VERSION,
    },
};
use serde_json::{Value, json};
use std::time::Duration;

pub use keeppeek_event_forwarder::{
    BrokerFailure, BrokerFailureKind, DiscoveryCamera, MqttConnectionState, MqttStatus, config,
    remove_legacy_outbox,
};

pub mod model {
    pub use keeppeek_event_forwarder::model::EventTransition;
}

impl keeppeek_event_forwarder::ShutdownSignal for Shutdown {
    fn is_cancelled(&self) -> bool {
        Self::is_cancelled(self)
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        Self::wait_timeout(self, timeout)
    }
}

#[derive(Clone)]
pub struct Handle(keeppeek_event_forwarder::Handle);

impl Handle {
    pub fn publish_timeline(
        &self,
        event: &TimelineEvent,
        transition: EventTransition,
        occurred_at_ms: i64,
    ) -> anyhow::Result<()> {
        self.0.publish_normalized(|config| {
            normalize_timeline_event(config, event, transition, occurred_at_ms)
        })
    }

    pub fn publish_operational(&self, transition: &OperationalTransition) -> anyhow::Result<()> {
        self.0
            .publish_normalized(|config| normalize_operational_event(config, transition))
    }

    pub fn update_config(&self, config: MqttForwarderConfig) -> anyhow::Result<()> {
        self.0.update_config(config)
    }

    pub fn sync_cameras(&self, cameras: Vec<DiscoveryCamera>) {
        self.0.sync_cameras(cameras);
    }

    pub fn test_config(&self, config: &MqttForwarderConfig) -> Result<(), BrokerFailure> {
        self.0.test_config(config)
    }

    pub fn config(&self) -> MqttForwarderConfig {
        self.0.config()
    }

    pub fn status(&self) -> MqttStatus {
        self.0.status()
    }

    pub fn revision(&self) -> u64 {
        self.0.revision()
    }
}

pub struct Runtime(keeppeek_event_forwarder::Runtime);

impl Runtime {
    pub fn open(config: MqttForwarderConfig, shutdown: Shutdown) -> anyhow::Result<Self> {
        Ok(Self(keeppeek_event_forwarder::Runtime::open(
            config, shutdown,
        )?))
    }

    pub fn handle(&self) -> Handle {
        Handle(self.0.handle())
    }

    pub fn join(self) {
        self.0.join();
    }
}

fn normalize_timeline_event(
    config: &MqttForwarderConfig,
    event: &TimelineEvent,
    transition: EventTransition,
    timestamp_ms: i64,
) -> NormalizedEvent {
    let canonical_attachment_id = event.canonical_attachment_id.as_deref();
    let mut payload = event.payload.clone().unwrap_or_default();
    payload.insert("icon_key".to_owned(), json!(event.icon_key));
    payload.insert(
        "rejected_icon_key".to_owned(),
        json!(event.rejected_icon_key),
    );
    payload.insert(
        "bounding_box_attachment_id".to_owned(),
        json!(event.bbox_attachment_id),
    );
    payload.insert(
        "canonical_attachment_id".to_owned(),
        json!(event.canonical_attachment_id),
    );
    NormalizedEvent {
        schema_version: SCHEMA_VERSION,
        instance_id: config.instance_id.clone(),
        event_id: event.id.clone(),
        revision: event.revision,
        transition,
        source_id: event.camera_id.clone(),
        media_kind: event.stream.clone(),
        origin: event.source.as_str().to_owned(),
        event_type: event.kind.clone(),
        timestamp_ms,
        start_timestamp_ms: event.start_time_ms,
        end_timestamp_ms: event.end_time_ms,
        confidence: event.confidence,
        zone: event.zone.clone(),
        text: event.text.clone(),
        bounding_box: event.bbox.map(|[x, y, width, height]| BoundingBox {
            x,
            y,
            width,
            height,
        }),
        payload: Value::Object(payload),
        attachments: event
            .attachments
            .iter()
            .map(|attachment| NormalizedAttachment {
                attachment_id: attachment.id.clone(),
                attachment_type: attachment.attachment_type.clone(),
                content_type: attachment.content_type.clone(),
                ordinal: attachment.ordinal,
                byte_len: attachment.byte_len,
                timestamp_ms: attachment.timestamp_ms,
                status: if Some(attachment.id.as_str()) == canonical_attachment_id
                    && event.thumbnail_filename.is_some()
                {
                    AttachmentStatus::Available
                } else {
                    AttachmentStatus::Unavailable
                },
            })
            .collect(),
    }
}

fn normalize_operational_event(
    config: &MqttForwarderConfig,
    transition: &OperationalTransition,
) -> NormalizedEvent {
    let event = &transition.event;
    NormalizedEvent {
        schema_version: SCHEMA_VERSION,
        instance_id: config.instance_id.clone(),
        event_id: event.id.clone(),
        revision: event.revision,
        transition: match transition.kind {
            OperationalTransitionKind::Started => EventTransition::Created,
            OperationalTransitionKind::Updated | OperationalTransitionKind::Flap => {
                EventTransition::Updated
            }
            OperationalTransitionKind::Recovered => EventTransition::Ended,
        },
        source_id: event.key.camera_id.clone(),
        media_kind: event.key.stream_id.clone(),
        origin: "keeppeek".to_owned(),
        event_type: event.key.kind.as_str().to_owned(),
        timestamp_ms: transition.occurred_at_ms,
        start_timestamp_ms: event.start_time_ms,
        end_timestamp_ms: event.end_time_ms,
        confidence: None,
        zone: None,
        text: None,
        bounding_box: None,
        payload: json!({
            "severity": event.severity.as_str(),
            "cause": event.evidence.cause,
            "explanation": event.evidence.explanation,
            "affected_streams": event.evidence.affected_streams,
            "recording_interrupted": event.evidence.recording_interrupted,
            "evidence_source": event.evidence.source,
            "duration_ms": event.duration_ms,
        }),
        attachments: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::metadata::{EventAttachment, EventSource};

    #[test]
    fn normalizes_stable_event_identity_and_revision() {
        let config = MqttForwarderConfig::default();
        let timeline = TimelineEvent {
            id: "motion-42".to_owned(),
            revision: 3,
            camera_id: "front-door".to_owned(),
            stream: Some("sub".to_owned()),
            source: EventSource::Camera,
            kind: "motion".to_owned(),
            start_time_ms: 1_786_800_000_000,
            end_time_ms: Some(1_786_800_006_500),
            confidence: Some(0.94),
            bbox: Some([0.31, 0.16, 0.22, 0.71]),
            bbox_attachment_id: Some("snapshot-0".to_owned()),
            zone: Some("porch".to_owned()),
            text: Some("Person waiting at the porch".to_owned()),
            payload: Some(serde_json::Map::from_iter([
                (
                    "object_class".to_owned(),
                    Value::String("person".to_owned()),
                ),
                (
                    "icon_key".to_owned(),
                    Value::String("producer-value".to_owned()),
                ),
            ])),
            attachments: vec![EventAttachment {
                id: "snapshot-0".to_owned(),
                attachment_type: "thumbnail".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(1_024),
                ordinal: 0,
                timestamp_ms: Some(1_786_800_000_000),
                text: None,
            }],
            canonical_attachment_id: Some("snapshot-0".to_owned()),
            icon_key: "motion".to_owned(),
            rejected_icon_key: None,
            thumbnail_filename: Some("motion-42.jpg".to_owned()),
            object: None,
            related_objects: Vec::new(),
            scene: None,
        };
        let event = normalize_timeline_event(
            &config,
            &timeline,
            EventTransition::Ended,
            1_786_800_006_500,
        );
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["instance_id"], "home-nvr");
        assert_eq!(value["event_id"], "motion-42");
        assert_eq!(value["revision"], 3);
        assert_eq!(value["transition"], "ended");
        assert_eq!(value["source_id"], "front-door");
        assert_eq!(value["timestamp_ms"], 1_786_800_006_500_i64);
        assert_eq!(value["text"], "Person waiting at the porch");
        assert_eq!(value["payload"]["object_class"], "person");
        assert_eq!(value["payload"]["icon_key"], "motion");
        assert_eq!(value["attachments"][0]["status"], "available");
    }
}
