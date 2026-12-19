//! Bounded, durable plan-then-confirm types and validation for permanent event history deletion.
//!
//! Pure synchronous definitions live here so async Turso execution stays isolated inside
//! `event_write.rs`. Every plan caps selected targets at `MAX_EVENTS_PER_PLAN`, protects
//! retention-pinned events unconditionally, and requires exact nonce, confirmation phrase,
//! revision, process epoch, and per-target state verification at confirm time.

use crate::storage::metadata::EventSource;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fmt};

/// Maximum canonical events snapshotted in one deletion plan.
pub const MAX_EVENTS_PER_PLAN: usize = 1_000;
/// Maximum events deleted per `BEGIN IMMEDIATE` SQLite transaction during confirmation.
pub const CONFIRM_CHUNK_SIZE: usize = 250;
/// Lifetime of an unconfirmed event deletion plan in milliseconds (10 minutes).
pub const PLAN_TTL_MS: i64 = 10 * 60 * 1_000;
/// Maximum simultaneous prepared plans owned by one actor.
pub const MAX_ACTIVE_PLANS_PER_ACTOR: i64 = 32;
/// Maximum historical terminal plans retained per actor.
pub const MAX_RETAINED_PLANS_PER_ACTOR: i64 = 128;
/// Maximum camera IDs in a single deletion filter.
pub const MAX_CAMERA_FILTERS: usize = 127;
/// Maximum event type strings in a single deletion filter.
pub const MAX_EVENT_TYPE_FILTERS: usize = 64;
/// Maximum origin filters in a single deletion filter.
pub const MAX_ORIGIN_FILTERS: usize = 4;
/// Maximum explicit event IDs in a single deletion filter.
pub const MAX_EVENT_ID_FILTERS: usize = 500;
/// Maximum time window span for a deletion filter (366 days).
pub const MAX_WINDOW_MS: i64 = 366 * 86_400_000;
const MAX_IDENTIFIER_BYTES: usize = 256;

const _: () = {
    assert!(CONFIRM_CHUNK_SIZE >= 1);
    assert!(CONFIRM_CHUNK_SIZE <= MAX_EVENTS_PER_PLAN);
    assert!(PLAN_TTL_MS > 0);
    assert!(MAX_ACTIVE_PLANS_PER_ACTOR >= 1);
    assert!(MAX_RETAINED_PLANS_PER_ACTOR >= MAX_ACTIVE_PLANS_PER_ACTOR);
    assert!(MAX_WINDOW_MS > 0);
    // Keep worst-case SQL bind count safely below SQLite's historical 999-parameter ceiling.
    assert!(
        MAX_CAMERA_FILTERS + MAX_EVENT_TYPE_FILTERS + MAX_ORIGIN_FILTERS + MAX_EVENT_ID_FILTERS + 4
            <= 900
    );
};

/// Domain failure returned by catalog event deletion operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventDeletionFailure {
    Invalid(&'static str),
    NotFound,
    ScopeDenied,
    Conflict(&'static str),
    Expired,
}

impl fmt::Display for EventDeletionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) | Self::Conflict(msg) => f.write_str(msg),
            Self::NotFound => f.write_str("event deletion plan is unavailable to this actor"),
            Self::ScopeDenied => {
                f.write_str("event deletion plan targets cameras outside permitted data scope")
            }
            Self::Expired => f.write_str("event deletion plan expired; preview again"),
        }
    }
}

impl std::error::Error for EventDeletionFailure {}

/// Filter selecting historical events for a bounded deletion plan.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EventDeletionFilter {
    pub camera_ids: Vec<String>,
    pub event_types: Vec<String>,
    pub origins: Vec<EventSource>,
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
    pub event_ids: Vec<String>,
    pub include_bookmarked: bool,
    pub purge_workflow_metadata: bool,
    pub limit: Option<usize>,
}

impl EventDeletionFilter {
    /// Normalizes filter lists and validates every explicit bound.
    pub fn normalize_and_validate(&mut self) -> Result<usize, EventDeletionFailure> {
        self.camera_ids = normalize_list(
            &self.camera_ids,
            MAX_CAMERA_FILTERS,
            "camera_ids exceeds 127 entries",
            "camera_ids contains an invalid camera identifier",
        )?;
        self.event_types = normalize_list(
            &self.event_types,
            MAX_EVENT_TYPE_FILTERS,
            "event_types exceeds 64 entries",
            "event_types contains an invalid event type",
        )?;
        self.event_ids = normalize_list(
            &self.event_ids,
            MAX_EVENT_ID_FILTERS,
            "event_ids exceeds 500 entries",
            "event_ids contains an invalid event identifier",
        )?;
        if self.origins.len() > MAX_ORIGIN_FILTERS {
            return Err(EventDeletionFailure::Invalid("origins exceeds 4 entries"));
        }
        let mut seen_camera = false;
        let mut seen_keeppeek = false;
        self.origins.retain(|origin| match origin {
            EventSource::Camera => {
                let keep = !seen_camera;
                seen_camera = true;
                keep
            }
            EventSource::KeepPeek => {
                let keep = !seen_keeppeek;
                seen_keeppeek = true;
                keep
            }
        });
        if let (Some(start), Some(end)) = (self.start_ms, self.end_ms) {
            if start >= end {
                return Err(EventDeletionFailure::Invalid(
                    "start_ms must precede end_ms",
                ));
            }
            if end.saturating_sub(start) > MAX_WINDOW_MS {
                return Err(EventDeletionFailure::Invalid(
                    "event deletion window cannot exceed 366 days",
                ));
            }
        }
        let has_selector = !self.camera_ids.is_empty()
            || !self.event_types.is_empty()
            || !self.origins.is_empty()
            || self.start_ms.is_some()
            || self.end_ms.is_some()
            || !self.event_ids.is_empty();
        if !has_selector {
            return Err(EventDeletionFailure::Invalid(
                "specify at least one filter (camera_ids, event_types, origins, start_ms, end_ms, or event_ids)",
            ));
        }
        let limit = self.limit.unwrap_or(MAX_EVENTS_PER_PLAN);
        if !(1..=MAX_EVENTS_PER_PLAN).contains(&limit) {
            return Err(EventDeletionFailure::Invalid(
                "limit must be between 1 and 1000",
            ));
        }
        Ok(limit)
    }
}

/// Exact event identity and revision captured inside a prepared plan snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct SnapshotTarget {
    pub camera_id: String,
    pub event_id: String,
    pub revision: i64,
}

/// Preview summary returned by `preview_event_deletion`.
#[derive(Debug, Clone, Serialize)]
pub struct EventDeletionPreview {
    pub plan_id: Option<String>,
    pub revision: u64,
    pub matched_count: usize,
    pub total_matching_count: u64,
    pub has_more: bool,
    pub skipped_pinned_count: u64,
    pub skipped_bookmarked_count: u64,
    pub include_bookmarked: bool,
    pub purge_workflow_metadata: bool,
    pub earliest_ms: Option<i64>,
    pub latest_ms: Option<i64>,
    pub camera_ids: Vec<String>,
    pub by_camera: BTreeMap<String, u64>,
    pub by_event_type: BTreeMap<String, u64>,
    pub confirmation_nonce: Option<String>,
    pub confirmation_text: Option<String>,
    pub expires_at_ms: Option<i64>,
}

/// Confirmation parameters validated against a durable prepared plan.
#[derive(Debug, Clone)]
pub struct EventDeletionConfirmRequest {
    pub actor_id: String,
    pub plan_id: String,
    pub confirmation_nonce: String,
    pub confirmation_text: String,
    pub expected_revision: u64,
    pub allowed_camera_ids: Option<Vec<String>>,
}

/// Result returned after all deletion chunks commit durably.
#[derive(Debug, Clone)]
pub struct EventDeletionConfirmResult {
    pub plan_id: String,
    pub deleted_count: usize,
    pub camera_ids: Vec<String>,
    pub unreferenced_legacy_thumbnails: Vec<String>,
    pub detached_managed_image_ids: Vec<String>,
    pub completed_at_ms: i64,
}

/// Formats the exact operator confirmation phrase for a batch size.
#[must_use]
pub fn confirmation_text(count: usize) -> String {
    format!("DELETE {count} EVENTS")
}

pub(super) fn generate_plan_id() -> String {
    format!("{:032x}", rand::random::<u128>())
}

pub(super) fn generate_nonce() -> String {
    format!(
        "{:032x}{:032x}",
        rand::random::<u128>(),
        rand::random::<u128>()
    )
}

pub(super) fn nonce_sha256_hex(nonce: &str) -> String {
    let mut out = String::with_capacity(64);
    for byte in Sha256::digest(nonce.as_bytes()) {
        use fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(super) fn validate_actor_id(actor: &str) -> Result<(), EventDeletionFailure> {
    if actor.is_empty() || actor.len() > MAX_IDENTIFIER_BYTES || actor.chars().any(char::is_control)
    {
        return Err(EventDeletionFailure::Invalid("invalid actor identity"));
    }
    Ok(())
}

pub(super) fn validate_plan_id(plan_id: &str) -> Result<(), EventDeletionFailure> {
    if plan_id.len() != 32
        || !plan_id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(EventDeletionFailure::Invalid(
            "invalid event deletion plan_id",
        ));
    }
    Ok(())
}

pub(super) fn validate_nonce(nonce: &str) -> Result<(), EventDeletionFailure> {
    if nonce.len() != 64 || !nonce.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(EventDeletionFailure::Invalid(
            "confirmation_nonce must be a 64-character hexadecimal token",
        ));
    }
    Ok(())
}

pub(super) fn constant_time_eq_hex(left: &str, right: &str) -> bool {
    let left_bytes = left.as_bytes();
    let right_bytes = right.as_bytes();
    if left_bytes.len() != right_bytes.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left_bytes.iter().zip(right_bytes.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

pub(super) const fn origin_sql_label(source: EventSource) -> &'static str {
    match source {
        EventSource::Camera => "camera",
        EventSource::KeepPeek => "keeppeek",
    }
}

fn normalize_list(
    values: &[String],
    max_len: usize,
    too_many: &'static str,
    invalid_entry: &'static str,
) -> Result<Vec<String>, EventDeletionFailure> {
    if values.len() > max_len {
        return Err(EventDeletionFailure::Invalid(too_many));
    }
    let mut normalized = Vec::with_capacity(values.len());
    for raw in values {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.len() > MAX_IDENTIFIER_BYTES
            || trimmed.chars().any(char::is_control)
        {
            return Err(EventDeletionFailure::Invalid(invalid_entry));
        }
        normalized.push(trimmed.to_owned());
    }
    normalized.sort_unstable();
    normalized.dedup();
    Ok(normalized)
}
