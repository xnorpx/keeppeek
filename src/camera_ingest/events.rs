//! Event classification and TimelineEvent emission for camera FTP/SMTP ingest.

use super::auth::CameraIngestTarget;
use crate::{
    keeppeek::KeepPeekEvent,
    privacy::{MediaPermit, PrivacyRegistry},
    storage::metadata::{EventAttachment, EventSource, TimelineEvent, event_icon},
};
use image::{ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder};
use std::{
    io::Cursor,
    sync::{
        Arc,
        mpsc::{SyncSender, TrySendError},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;

const MAX_EVENT_TEXT_CHARS: usize = 512;
const MAX_NATIVE_IMAGE_BYTES: usize = 1024 * 1024;
const MAX_DECODE_DIMENSION: u32 = 8192;
const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;
const EVENT_JPEG_QUALITY: u8 = 82;
const EVENT_SEND_TIMEOUT: Duration = Duration::from_millis(500);
const EVENT_SEND_POLL: Duration = Duration::from_millis(5);

/// Classifies an event kind from a filename, email subject, or body snippet.
pub fn classify_event_kind(hint: &str) -> &'static str {
    let lower = hint.to_ascii_lowercase();
    if contains_any_token(&lower, &["person", "human", "people", "face"]) {
        "person"
    } else if contains_any_token(&lower, &["vehicle", "car", "truck"]) {
        "vehicle"
    } else if contains_any_token(&lower, &["animal", "pet", "dog", "cat"]) {
        "animal"
    } else if contains_any_token(&lower, &["package", "parcel"]) {
        "package"
    } else if contains_any_token(&lower, &["doorbell", "visitor", "ring"]) {
        "doorbell"
    } else {
        "motion"
    }
}

fn contains_any_token(lower: &str, needles: &[&str]) -> bool {
    lower
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|token| !token.is_empty() && needles.contains(&token))
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Returns whether an FTP upload is a camera connectivity test rather than alert media.
pub fn is_ftp_test_upload(filename: &str, payload: &[u8]) -> bool {
    if payload.is_empty() {
        return true;
    }
    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".txt") {
        return true;
    }
    lower.contains("test") && !has_jpeg_magic(payload) && !has_mp4_magic(payload)
}

/// Returns whether an SMTP alert is a connectivity test email with no attached media.
pub fn is_smtp_test_message(subject: &str, body_text: &str, image_count: usize) -> bool {
    if image_count > 0 {
        return false;
    }
    let combined = format!("{subject}\n{body_text}").to_ascii_lowercase();
    contains_any(
        &combined,
        &[
            "test email",
            "test e-mail",
            "email test",
            "test mail",
            "test message",
        ],
    )
}

pub const fn has_jpeg_magic(payload: &[u8]) -> bool {
    payload.len() >= 3 && payload[0] == 0xFF && payload[1] == 0xD8 && payload[2] == 0xFF
}

pub fn has_mp4_magic(payload: &[u8]) -> bool {
    payload.len() >= 12 && &payload[4..8] == b"ftyp"
}

pub fn current_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

pub fn bound_event_text(raw: &str) -> Option<String> {
    let mut normalized = String::with_capacity(raw.len().min(MAX_EVENT_TEXT_CHARS));
    let mut char_count = 0usize;
    for word in raw.split_whitespace() {
        if char_count >= MAX_EVENT_TEXT_CHARS {
            break;
        }
        if !normalized.is_empty() {
            normalized.push(' ');
            char_count += 1;
        }
        for ch in word.chars() {
            if char_count >= MAX_EVENT_TEXT_CHARS {
                break;
            }
            normalized.push(ch);
            char_count += 1;
        }
    }
    (!normalized.is_empty()).then_some(normalized)
}

pub(super) fn acquire_media_permit(
    privacy: Option<&Arc<PrivacyRegistry>>,
    camera_id: &str,
) -> Option<Option<MediaPermit>> {
    match privacy {
        Some(registry) => Some(Some(registry.media_permit(camera_id.into())?)),
        None => Some(None),
    }
}

pub(super) fn send_keeppeek_event(
    tx: &SyncSender<KeepPeekEvent>,
    mut event: KeepPeekEvent,
) -> Result<(), &'static str> {
    let deadline = Instant::now() + EVENT_SEND_TIMEOUT;
    loop {
        match tx.try_send(event) {
            Ok(()) => return Ok(()),
            Err(TrySendError::Disconnected(_)) => return Err("event receiver disconnected"),
            Err(TrySendError::Full(returned)) => {
                if Instant::now() >= deadline {
                    return Err("event delivery queue saturated");
                }
                event = returned;
                std::thread::sleep(EVENT_SEND_POLL);
            }
        }
    }
}

pub fn normalize_event_jpeg(raw: Vec<u8>) -> Option<Vec<u8>> {
    if !has_jpeg_magic(&raw) {
        return None;
    }
    if raw.len() <= MAX_NATIVE_IMAGE_BYTES {
        crate::storage::events::jpeg_dimensions(&raw).ok()?;
        return Some(raw);
    }
    let mut reader = ImageReader::with_format(Cursor::new(&raw), ImageFormat::Jpeg);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    let decoded = reader.decode().ok()?;
    for (max_w, max_h) in [(1920, 1080), (1280, 720), (640, 360)] {
        let resized = decoded.thumbnail(max_w, max_h);
        let mut encoded = Vec::new();
        let mut encoder = JpegEncoder::new_with_quality(&mut encoded, EVENT_JPEG_QUALITY);
        if encoder.encode_image(&resized).is_ok() && encoded.len() <= MAX_NATIVE_IMAGE_BYTES {
            return Some(encoded);
        }
    }
    None
}

pub(super) fn emit_normalized_image_event_span(
    tx: &SyncSender<KeepPeekEvent>,
    target: &CameraIngestTarget,
    kind: &str,
    source_tag: &str,
    images: Vec<Vec<u8>>,
    text: Option<String>,
    (start_ms, end_ms): (i64, i64),
) -> Option<String> {
    if images.is_empty() {
        return None;
    }
    let bounded_end = end_ms.max(start_ms);
    let event_id = format!("{source_tag}-{}", Uuid::new_v4().simple());
    let mut attachments = Vec::with_capacity(images.len());
    let mut payloads = Vec::with_capacity(images.len());
    for (idx, bytes) in images.into_iter().enumerate() {
        let attachment_id = format!("ingest-{idx}");
        let Some(byte_len) = u64::try_from(bytes.len()).ok() else {
            continue;
        };
        attachments.push(EventAttachment {
            id: attachment_id.clone(),
            attachment_type: "snapshot".to_owned(),
            content_type: "image/jpeg".to_owned(),
            byte_len: Some(byte_len),
            ordinal: u32::try_from(idx).unwrap_or(u32::MAX),
            timestamp_ms: Some(start_ms),
            text: None,
        });
        payloads.push((attachment_id, Arc::<[u8]>::from(bytes)));
    }
    if payloads.is_empty() {
        return None;
    }
    let canonical_id = attachments.first().map(|item| item.id.clone());
    let event = TimelineEvent {
        id: event_id.clone(),
        revision: 1,
        camera_id: target.camera_id.clone(),
        stream: None,
        source: EventSource::Camera,
        kind: kind.to_owned(),
        start_time_ms: start_ms,
        end_time_ms: Some(bounded_end),
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text,
        payload: None,
        attachments,
        canonical_attachment_id: canonical_id,
        icon_key: event_icon(None, kind).key.to_owned(),
        rejected_icon_key: None,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    };
    if let Err(error) = send_keeppeek_event(
        tx,
        KeepPeekEvent::TimelineEventImages {
            event: Box::new(event),
            images: payloads,
        },
    ) {
        tracing::warn!(%error, camera_id = %target.camera_id, "failed to emit ingest image event");
        return None;
    }
    Some(event_id)
}

pub fn emit_text_or_clip_event(
    tx: &SyncSender<KeepPeekEvent>,
    target: &CameraIngestTarget,
    kind: &str,
    source_tag: &str,
    start_ms: i64,
    end_ms: i64,
    text: Option<String>,
) -> Option<String> {
    let event_id = format!("{source_tag}-{}", Uuid::new_v4().simple());
    let bounded_end = end_ms.max(start_ms);
    let event = TimelineEvent {
        id: event_id.clone(),
        revision: 1,
        camera_id: target.camera_id.clone(),
        stream: None,
        source: EventSource::Camera,
        kind: kind.to_owned(),
        start_time_ms: start_ms,
        end_time_ms: Some(bounded_end),
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text,
        payload: None,
        attachments: Vec::new(),
        canonical_attachment_id: None,
        icon_key: event_icon(None, kind).key.to_owned(),
        rejected_icon_key: None,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    };
    if let Err(error) = send_keeppeek_event(
        tx,
        KeepPeekEvent::TimelineEventStarted {
            event: Box::new(event),
        },
    ) {
        tracing::warn!(%error, camera_id = %target.camera_id, "failed to emit ingest event");
        return None;
    }
    Some(event_id)
}
