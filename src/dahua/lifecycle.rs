use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use ::dahua::Channel;
use ::dahua::events::{Event, EventAction, EventCode};
use serde_json::Value;

use crate::keeppeek::KeepPeekEvent;
use crate::storage::metadata::{EventSource, TimelineEvent, event_icon};

const ACTIVE_COUNT_MAX: usize = 64;
const REPLAY_HISTORY_MAX: usize = 256;
const OBSERVATION_TIMEOUT: Duration = Duration::from_secs(30);
const RECONNECT_REPLAY_WINDOW: Duration = Duration::from_secs(5);
const PAYLOAD_BYTES_MAX: usize = 16 * 1024;
const EVENT_DATA_BYTES_MAX: usize = 12 * 1024;

struct ActiveContext {
    received: Instant,
    time_ms: i64,
    is_pulse: bool,
    camera_time: Option<String>,
    fingerprint: u64,
}

#[derive(Clone)]
struct Active {
    id: String,
    last_time_ms: i64,
    last_received: Instant,
    last_camera_time: Option<String>,
    payload_fingerprint: u64,
}

#[derive(Clone)]
struct ReplayMark {
    last_camera_time: Option<String>,
    closed_by_disconnect: bool,
    disconnected_at: Instant,
    payload_fingerprint: u64,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Key {
    camera_ip: IpAddr,
    channel: Channel,
    rule: &'static str,
    kind: &'static str,
    region: Option<String>,
    object: Option<String>,
}

/// Output of applying one Dahua event to a [`Tracker`].
pub struct Outcome {
    pub changes: Vec<KeepPeekEvent>,
    pub activity: bool,
    pub live_hint: Option<(&'static str, bool)>,
}

/// Stateful per-camera, per-channel lifecycle tracker for Dahua CGI events.
#[derive(Clone)]
pub struct Tracker {
    camera_ip: IpAddr,
    channel: Channel,
    record_generic_motion: bool,
    active: BTreeMap<Key, Active>,
    replays: BTreeMap<Key, ReplayMark>,
    replay_order: VecDeque<Key>,
}

impl Tracker {
    /// Creates a lifecycle tracker for one camera IP and 1-based channel.
    pub const fn new(camera_ip: IpAddr, channel: Channel, record_generic_motion: bool) -> Self {
        Self {
            camera_ip,
            channel,
            record_generic_motion,
            active: BTreeMap::new(),
            replays: BTreeMap::new(),
            replay_order: VecDeque::new(),
        }
    }

    /// Normalizes a Dahua CGI event into timeline start/end transitions.
    pub fn apply(
        &mut self,
        event: &Event,
        received: Instant,
        time_ms: i64,
    ) -> anyhow::Result<Outcome> {
        let mut outcome = Outcome {
            changes: Vec::new(),
            activity: false,
            live_hint: None,
        };
        if !matches_channel(event, self.channel) {
            return Ok(outcome);
        }
        let Some((rule, kind)) = rule_and_kind(event) else {
            return Ok(outcome);
        };
        let key = Key {
            camera_ip: self.camera_ip,
            channel: self.channel,
            rule,
            kind,
            region: extract_region(event),
            object: extract_object(event),
        };
        match event.action.as_ref() {
            Some(EventAction::Stop) => {
                outcome.live_hint = Some((kind, false));
                self.clear(&key, time_ms, received, &mut outcome.changes);
                return Ok(outcome);
            }
            Some(EventAction::Start | EventAction::Pulse) => {
                outcome.live_hint = Some((kind, true));
            }
            None | Some(_) => return Ok(outcome),
        }
        if key.kind == "motion" && !self.record_generic_motion {
            return Ok(outcome);
        }
        let is_pulse = matches!(event.action, Some(EventAction::Pulse));
        let camera_time = extract_camera_time(event);
        let fingerprint = event_fingerprint(event, camera_time.as_deref());
        self.apply_active(
            key,
            event,
            ActiveContext {
                received,
                time_ms,
                is_pulse,
                camera_time,
                fingerprint,
            },
            &mut outcome,
        )?;
        Ok(outcome)
    }

    fn apply_active(
        &mut self,
        key: Key,
        event: &Event,
        ctx: ActiveContext,
        outcome: &mut Outcome,
    ) -> anyhow::Result<()> {
        if let Some(active) = self.active.get_mut(&key) {
            active.last_received = ctx.received;
            active.last_time_ms = ctx.time_ms.max(active.last_time_ms);
            if ctx.camera_time.is_some() {
                active.last_camera_time.clone_from(&ctx.camera_time);
            }
            active.payload_fingerprint = ctx.fingerprint;
            outcome.activity = true;
            if ctx.is_pulse {
                self.clear(&key, ctx.time_ms, ctx.received, &mut outcome.changes);
            }
            return Ok(());
        }
        if self.is_replay(
            &key,
            ctx.received,
            ctx.camera_time.as_deref(),
            ctx.fingerprint,
        ) {
            return Ok(());
        }
        anyhow::ensure!(
            self.active.len() < ACTIVE_COUNT_MAX,
            "Dahua active observation limit exceeded"
        );
        let timeline = timeline_event(
            self.camera_ip,
            self.channel,
            key.kind,
            key.region.as_deref(),
            ctx.camera_time.as_deref(),
            event,
            ctx.time_ms,
        )?;
        let id = timeline.id.clone();
        outcome.activity = true;
        outcome.changes.push(KeepPeekEvent::TimelineEventStarted {
            event: Box::new(timeline),
        });
        if ctx.is_pulse {
            outcome.changes.push(KeepPeekEvent::TimelineEventEnded {
                id,
                end_time_ms: ctx.time_ms,
            });
            self.remember_replay(
                key,
                ReplayMark {
                    last_camera_time: ctx.camera_time,
                    closed_by_disconnect: false,
                    disconnected_at: ctx.received,
                    payload_fingerprint: ctx.fingerprint,
                },
            );
        } else {
            self.active.insert(
                key,
                Active {
                    id,
                    last_time_ms: ctx.time_ms,
                    last_received: ctx.received,
                    last_camera_time: ctx.camera_time,
                    payload_fingerprint: ctx.fingerprint,
                },
            );
        }
        Ok(())
    }

    fn clear(&mut self, key: &Key, time_ms: i64, now: Instant, changes: &mut Vec<KeepPeekEvent>) {
        let mut closed = Vec::new();
        self.active.retain(|existing, active| {
            let matches = existing == key
                || (key.region.is_none()
                    && key.object.is_none()
                    && existing.camera_ip == key.camera_ip
                    && existing.channel == key.channel
                    && existing.rule == key.rule
                    && existing.kind == key.kind);
            if matches {
                let end_time_ms = time_ms.max(active.last_time_ms);
                changes.push(ended(active, end_time_ms));
                closed.push((
                    existing.clone(),
                    ReplayMark {
                        last_camera_time: active.last_camera_time.clone(),
                        closed_by_disconnect: false,
                        disconnected_at: now,
                        payload_fingerprint: active.payload_fingerprint,
                    },
                ));
            }
            !matches
        });
        for (closed_key, mark) in closed {
            self.remember_replay(closed_key, mark);
        }
    }

    fn is_replay(
        &self,
        key: &Key,
        received: Instant,
        camera_time: Option<&str>,
        fingerprint: u64,
    ) -> bool {
        let Some(mark) = self.replays.get(key) else {
            return false;
        };
        if let (Some(incoming), Some(previous)) = (camera_time, mark.last_camera_time.as_deref()) {
            return is_stale_or_equal_camera_time(incoming, previous);
        }
        mark.closed_by_disconnect
            && mark.payload_fingerprint == fingerprint
            && received.saturating_duration_since(mark.disconnected_at) < RECONNECT_REPLAY_WINDOW
    }

    fn remember_replay(&mut self, key: Key, mark: ReplayMark) {
        if let Some(existing) = self.replays.get_mut(&key) {
            *existing = mark;
            return;
        }
        if self.replays.len() >= REPLAY_HISTORY_MAX
            && let Some(oldest) = self.replay_order.pop_front()
        {
            self.replays.remove(&oldest);
        }
        self.replay_order.push_back(key.clone());
        self.replays.insert(key, mark);
    }

    /// Expires active spans that have exceeded the observation timeout.
    pub fn expire(&mut self, now: Instant) -> Vec<KeepPeekEvent> {
        let mut changes = Vec::with_capacity(self.active.len());
        let mut expired = Vec::new();
        self.active.retain(|key, active| {
            if now.saturating_duration_since(active.last_received) >= OBSERVATION_TIMEOUT {
                changes.push(ended(active, active.last_time_ms));
                expired.push((
                    key.clone(),
                    ReplayMark {
                        last_camera_time: active.last_camera_time.clone(),
                        closed_by_disconnect: false,
                        disconnected_at: now,
                        payload_fingerprint: active.payload_fingerprint,
                    },
                ));
                return false;
            }
            true
        });
        for (key, mark) in expired {
            self.remember_replay(key, mark);
        }
        changes
    }

    /// Closes all active spans on stream disconnect and records replay marks.
    pub fn disconnect(&mut self) -> Vec<KeepPeekEvent> {
        self.disconnect_at(Instant::now())
    }

    pub(crate) fn disconnect_at(&mut self, now: Instant) -> Vec<KeepPeekEvent> {
        let drained = std::mem::take(&mut self.active);
        let mut changes = Vec::with_capacity(drained.len());
        for (key, active) in drained {
            changes.push(ended(&active, active.last_time_ms));
            self.remember_replay(
                key,
                ReplayMark {
                    last_camera_time: active.last_camera_time,
                    closed_by_disconnect: true,
                    disconnected_at: now,
                    payload_fingerprint: active.payload_fingerprint,
                },
            );
        }
        changes
    }

    /// Returns the number of currently active event spans.
    pub fn active_count(&self) -> usize {
        self.active.len()
    }
}

fn matches_channel(event: &Event, expected: Channel) -> bool {
    event.index.map_or_else(
        || expected.one_based() == 1,
        |idx| Channel::from_zero_based(idx).ok() == Some(expected),
    )
}

fn ended(active: &Active, time_ms: i64) -> KeepPeekEvent {
    KeepPeekEvent::TimelineEventEnded {
        id: active.id.clone(),
        end_time_ms: time_ms,
    }
}

fn rule_and_kind(event: &Event) -> Option<(&'static str, &'static str)> {
    match &event.code {
        EventCode::VideoMotion => Some(("video_motion", "motion")),
        EventCode::VideoMotionInfo => {
            let kind = classified_kind(event).unwrap_or("motion");
            Some(("video_motion_info", kind))
        }
        EventCode::AudioMutation => Some(("audio_mutation", "sound")),
        EventCode::SmartMotionHuman => Some(("smart_motion_human", "person")),
        EventCode::SmartMotionVehicle => Some(("smart_motion_vehicle", "vehicle")),
        EventCode::CrossLineDetection => Some(("cross_line", "line_crossing")),
        EventCode::CrossRegionDetection => Some(("cross_region", "intrusion")),
        EventCode::FaceDetection => Some(("face_detection", "face")),
        EventCode::VideoBlind => Some(("video_blind", "tamper")),
        EventCode::VideoLoss => Some(("video_loss", "video_loss")),
        EventCode::AlarmLocal => Some(("alarm_local", "alarm")),
        EventCode::Invite => Some(("vto_invite", "doorbell")),
        EventCode::CallNoAnswered => Some(("vto_call_no_answered", "doorbell")),
        EventCode::Hangup => Some(("vto_hangup", "doorbell")),
        EventCode::BackKeyLight => Some(("vto_back_key_light", "doorbell")),
        EventCode::AccessControl => Some(("access_control", "access_control")),
        _ => None,
    }
}

fn classified_kind(event: &Event) -> Option<&'static str> {
    let data = event.data.as_ref()?;
    for key in ["ObjectType", "Object", "SmartMotion"] {
        if let Some(value) = data.get(key)
            && let Some(kind) = classify_json_value(value)
        {
            return Some(kind);
        }
    }
    None
}

fn classify_json_value(value: &Value) -> Option<&'static str> {
    match value {
        Value::String(text) => classify_label(text),
        Value::Array(items) => items.iter().find_map(classify_json_value),
        Value::Object(map) => map
            .get("ObjectType")
            .or_else(|| map.get("Type"))
            .and_then(classify_json_value),
        _ => None,
    }
}

fn classify_label(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "human" | "person" => Some("person"),
        "vehicle" | "car" | "truck" => Some("vehicle"),
        _ => None,
    }
}

fn extract_region(event: &Event) -> Option<String> {
    let data = event.data.as_ref()?;
    for key in ["RegionName", "RuleName", "DetectRegion", "Name"] {
        if let Some(text) = data.get(key).and_then(json_scalar_string) {
            return Some(text);
        }
    }
    None
}

fn extract_object(event: &Event) -> Option<String> {
    let data = event.data.as_ref()?;
    for key in ["CallID", "ObjectID", "TrackID", "EventID", "Id"] {
        if let Some(text) = data.get(key).and_then(json_scalar_string) {
            return Some(text);
        }
    }
    data.get("Object")
        .and_then(|obj| obj.get("ObjectID"))
        .and_then(json_scalar_string)
}

fn extract_camera_time(event: &Event) -> Option<String> {
    if let Some(data) = &event.data {
        for key in ["UTC", "Time", "EventTime", "Timestamp"] {
            if let Some(text) = data.get(key).and_then(json_scalar_string) {
                return Some(text);
            }
        }
    }
    event
        .fields
        .get("UTC")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn json_scalar_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Value::Number(number) => Some(number.to_string()),
        Value::Array(items) => items.iter().find_map(json_scalar_string),
        _ => None,
    }
}

fn is_stale_or_equal_camera_time(incoming: &str, previous: &str) -> bool {
    if let (Ok(in_num), Ok(prev_num)) = (incoming.parse::<i64>(), previous.parse::<i64>()) {
        return in_num <= prev_num;
    }
    incoming <= previous
}

fn event_fingerprint(event: &Event, camera_time: Option<&str>) -> u64 {
    let mut hasher = DefaultHasher::new();
    event.code.as_str().hash(&mut hasher);
    event.index.hash(&mut hasher);
    camera_time.hash(&mut hasher);
    if let Some(data) = &event.data {
        data.to_string().hash(&mut hasher);
    }
    hasher.finish()
}

fn timeline_event(
    camera_ip: IpAddr,
    channel: Channel,
    kind: &str,
    region: Option<&str>,
    camera_time: Option<&str>,
    event: &Event,
    time_ms: i64,
) -> anyhow::Result<TimelineEvent> {
    let mut payload = serde_json::Map::new();
    payload.insert("protocol".to_owned(), Value::String("dahua".to_owned()));
    payload.insert(
        "event_type".to_owned(),
        Value::String(event.code.as_str().to_owned()),
    );
    payload.insert(
        "channel_id".to_owned(),
        Value::Number(serde_json::Number::from(channel.one_based())),
    );
    if let Some(camera_time) = camera_time {
        payload.insert(
            "camera_time".to_owned(),
            Value::String(camera_time.to_owned()),
        );
    }
    payload.insert(
        "timestamp_basis".to_owned(),
        Value::String("server_received".to_owned()),
    );
    payload.insert(
        "interval_semantics".to_owned(),
        Value::String("observed_activity".to_owned()),
    );
    payload.insert(
        "end_time_semantics".to_owned(),
        Value::String("last_evidence_or_explicit_clear_not_proof_of_physical_stop".to_owned()),
    );
    if let Some(data) = &event.data
        && serde_json::to_vec(data)?.len() <= EVENT_DATA_BYTES_MAX
    {
        payload.insert("data".to_owned(), data.clone());
    }
    anyhow::ensure!(
        serde_json::to_vec(&payload)?.len() <= PAYLOAD_BYTES_MAX,
        "Dahua event metadata exceeds storage contract"
    );
    Ok(TimelineEvent {
        id: uuid::Uuid::new_v4().to_string(),
        revision: 1,
        camera_id: camera_ip.to_string(),
        stream: None,
        source: EventSource::Camera,
        kind: kind.to_owned(),
        start_time_ms: time_ms,
        end_time_ms: None,
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: region.map(str::to_owned),
        text: None,
        payload: Some(payload),
        attachments: Vec::new(),
        canonical_attachment_id: None,
        icon_key: event_icon(None, kind).key.to_owned(),
        rejected_icon_key: None,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    })
}
