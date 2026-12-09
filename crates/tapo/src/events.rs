//! Detection-history reconciliation, clock plausibility checks, and event normalization.

use std::collections::{HashSet, VecDeque};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::{Error, ErrorKind};
use crate::legacy::{BatchSubRequest, parse_i64_flexible};

const DEDUP_CACHE_MAX: usize = 4096;
const DETECTION_PAGE_MAX: u32 = 1000;
const MAX_FUTURE_SKEW_MS: i64 = 120_000;
const MAX_STALE_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const DEFAULT_LOOKBACK_SECS: i64 = 600;

/// Normalized KeepPeek event category derived from Tapo detector names or codes.
#[derive(Clone, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum EventKind {
    /// Generic video or PIR motion detection.
    Motion,
    /// Person / human detection.
    Person,
    /// Vehicle detection.
    Vehicle,
    /// Pet / animal detection.
    Pet,
    /// Package detection.
    Package,
    /// Line-crossing / tripwire detection.
    LineCrossing,
    /// Camera tamper / occlusion detection.
    Tamper,
    /// Baby-cry audio detection.
    BabyCry,
    /// Dog bark audio detection.
    Bark,
    /// Cat meow audio detection.
    Meow,
    /// Glass-break audio detection.
    GlassBreak,
    /// Doorbell ring event.
    DoorbellRing,
    /// Video signal loss or offline event.
    VideoLoss,
    /// Unrecognized vendor event preserved verbatim for trace diagnostics.
    Unknown(String),
}

/// Normalizes a Tapo event type name or numeric code into [`EventKind`].
#[must_use]
pub fn normalize_event_kind(raw: &str) -> EventKind {
    let normalized = raw.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "2" | "motion" | "motion_det" | "md" => EventKind::Motion,
        "6" | "person" | "people" | "human" | "people_detection" => EventKind::Person,
        "32" | "vehicle" | "vehicle_detection" => EventKind::Vehicle,
        "31" | "pet" | "animal" | "pet_detection" => EventKind::Pet,
        "33" | "package" | "package_detection" => EventKind::Package,
        "7" | "linecrossing" | "line_crossing" | "line" => EventKind::LineCrossing,
        "8" | "tamper" | "tamper_det" => EventKind::Tamper,
        "10" | "babycry" | "baby_cry" | "bcd" => EventKind::BabyCry,
        "34" | "bark" | "bark_detection" => EventKind::Bark,
        "35" | "meow" | "meow_detection" => EventKind::Meow,
        "36" | "glassbreak" | "glass_break" | "glass_detection" => EventKind::GlassBreak,
        "1" | "ring" | "doorbell" | "doorbell_ring" => EventKind::DoorbellRing,
        "videoloss" | "video_loss" => EventKind::VideoLoss,
        _ => EventKind::Unknown(raw.trim().to_owned()),
    }
}

/// Camera clock and timezone offset used to convert device timestamps into Unix UTC seconds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockCalibration {
    /// Device Unix timestamp observed from `getClockStatus` / `get_device_time`.
    pub camera_now_secs: i64,
    /// Local host Unix timestamp captured alongside the device clock query.
    pub local_now_secs: i64,
    /// Optional timezone offset in seconds reported by the camera.
    pub timezone_offset_secs: Option<i32>,
}

impl ClockCalibration {
    /// Returns the offset `local_now_secs - camera_now_secs` added to raw device timestamps.
    #[must_use]
    pub const fn time_correction_secs(&self) -> i64 {
        self.local_now_secs.saturating_sub(self.camera_now_secs)
    }

    /// Converts a raw device timestamp in seconds to corrected UTC milliseconds.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] on integer overflow.
    pub fn to_utc_ms(&self, raw_secs: i64) -> Result<i64, Error> {
        let corrected = raw_secs
            .checked_add(self.time_correction_secs())
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        corrected
            .checked_mul(1000)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))
    }
}

/// Stable deduplication key across ONVIF, detection polling, and reconnect replays.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct EventDedupKey {
    /// Physical device or configured camera identifier.
    pub device_id: String,
    /// Optional hub child identifier.
    pub child_id: Option<String>,
    /// Zero-based camera lens channel.
    pub channel: u32,
    /// Normalized event kind.
    pub kind: EventKind,
    /// Event start timestamp in UTC milliseconds.
    pub start_ms: i64,
    /// Event end timestamp in UTC milliseconds.
    pub end_ms: i64,
}

/// Reconciled detection event with clock-plausibility flag.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReconciledEvent {
    /// Stable deduplication key for this event interval.
    pub key: EventDedupKey,
    /// Whether the corrected camera timestamp passed skew/staleness plausibility checks.
    pub camera_clock_plausible: bool,
    /// Raw uncorrected start timestamp in device seconds for diagnostics.
    pub raw_start_secs: i64,
    /// Raw uncorrected end timestamp in device seconds for diagnostics.
    pub raw_end_secs: i64,
}

/// Bounded watermark and overlap deduplication tracker for `searchDetectionList`.
#[derive(Debug)]
pub struct DetectionWatermark {
    last_timestamp_secs: Option<i64>,
    overlap_secs: i64,
    seen: HashSet<EventDedupKey>,
    order: VecDeque<EventDedupKey>,
}

impl DetectionWatermark {
    /// Creates a watermark tracker with overlap window `overlap_secs` (`0..=3600`).
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if `overlap_secs` is outside `0..=3600`.
    pub fn new(overlap_secs: i64) -> Result<Self, Error> {
        if !(0..=3600).contains(&overlap_secs) {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        Ok(Self {
            last_timestamp_secs: None,
            overlap_secs,
            seen: HashSet::new(),
            order: VecDeque::new(),
        })
    }

    /// Returns the most recent reconciled UTC timestamp in seconds, if any.
    #[must_use]
    pub const fn last_timestamp_secs(&self) -> Option<i64> {
        self.last_timestamp_secs
    }

    /// Computes the bounded `(start_time, end_time)` device-clock search range.
    #[must_use]
    pub fn next_device_window(
        &self,
        local_now_secs: i64,
        calibration: &ClockCalibration,
    ) -> (i64, i64) {
        let correction = calibration.time_correction_secs();
        let utc_start = self
            .last_timestamp_secs
            .map_or(local_now_secs - DEFAULT_LOOKBACK_SECS, |last| {
                last.saturating_sub(self.overlap_secs)
            });
        let utc_end = local_now_secs.saturating_add(60);
        (
            utc_start.saturating_sub(correction),
            utc_end.saturating_sub(correction),
        )
    }

    /// Records `key` in the bounded cache, returning `true` if it was not previously seen.
    pub fn insert_if_new(&mut self, key: EventDedupKey) -> bool {
        if self.seen.contains(&key) {
            return false;
        }
        if self.order.len() >= DEDUP_CACHE_MAX
            && let Some(evicted) = self.order.pop_front()
        {
            self.seen.remove(&evicted);
        }
        self.seen.insert(key.clone());
        self.order.push_back(key);
        true
    }
}

/// Builds a bounded `searchDetectionList` subrequest.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if time or index ranges are reversed or exceed 1000 items.
pub fn build_search_detection_list(
    channel: u32,
    start_time_secs: i64,
    end_time_secs: i64,
    start_index: u32,
    end_index: u32,
) -> Result<BatchSubRequest, Error> {
    if start_time_secs > end_time_secs
        || start_index > end_index
        || end_index - start_index > DETECTION_PAGE_MAX
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(BatchSubRequest::new(
        "searchDetectionList",
        Some(json!({
            "playback": {
                "search_detection_list": {
                    "start_index": start_index,
                    "end_index": end_index,
                    "channel": channel,
                    "start_time": start_time_secs,
                    "end_time": end_time_secs,
                }
            }
        })),
    ))
}

/// Parses, clock-corrects, validates, and deduplicates `searchDetectionList` entries.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if the list structure or record bounds are invalid.
pub fn reconcile_detection_list(
    device_id: &str,
    child_id: Option<&str>,
    channel: u32,
    response: &Value,
    calibration: &ClockCalibration,
    watermark: &mut DetectionWatermark,
    local_now_secs: i64,
) -> Result<Vec<ReconciledEvent>, Error> {
    assert!(!device_id.is_empty(), "device_id must not be empty");
    let list = response
        .pointer("/playback/search_detection_list")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    if list.len() > DETECTION_PAGE_MAX as usize + 1 {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    let local_now_ms = local_now_secs
        .checked_mul(1000)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let mut reconciled = Vec::new();
    for entry in list {
        if let Some(event) = parse_and_reconcile_entry(
            device_id,
            child_id,
            channel,
            entry,
            calibration,
            watermark,
            local_now_ms,
        )? {
            reconciled.push(event);
        }
    }
    reconciled.sort_by_key(|ev| ev.key.start_ms);
    Ok(reconciled)
}

fn parse_and_reconcile_entry(
    device_id: &str,
    child_id: Option<&str>,
    channel: u32,
    entry: &Value,
    calibration: &ClockCalibration,
    watermark: &mut DetectionWatermark,
    local_now_ms: i64,
) -> Result<Option<ReconciledEvent>, Error> {
    let raw_start = entry
        .get("start_time")
        .and_then(parse_i64_flexible)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let raw_end = entry
        .get("end_time")
        .and_then(parse_i64_flexible)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    if raw_end < raw_start {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let kind_raw = match entry.get("alarm_type") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return Err(Error::new(ErrorKind::MalformedResponse)),
    };
    let corrected_start_ms = calibration.to_utc_ms(raw_start)?;
    let corrected_end_ms = calibration.to_utc_ms(raw_end)?;
    let plausible = is_timestamp_plausible(corrected_start_ms, corrected_end_ms, local_now_ms);
    let (start_ms, end_ms) = if plausible {
        (corrected_start_ms, corrected_end_ms)
    } else {
        (local_now_ms, local_now_ms)
    };
    let key = EventDedupKey {
        device_id: device_id.to_owned(),
        child_id: child_id.map(str::to_owned),
        channel,
        kind: normalize_event_kind(&kind_raw),
        start_ms,
        end_ms,
    };
    if !watermark.insert_if_new(key.clone()) {
        return Ok(None);
    }
    if plausible {
        let end_secs = corrected_end_ms / 1000;
        watermark.last_timestamp_secs = Some(
            watermark
                .last_timestamp_secs
                .map_or(end_secs, |prev| prev.max(end_secs)),
        );
    }
    Ok(Some(ReconciledEvent {
        key,
        camera_clock_plausible: plausible,
        raw_start_secs: raw_start,
        raw_end_secs: raw_end,
    }))
}

const fn is_timestamp_plausible(start_ms: i64, end_ms: i64, local_now_ms: i64) -> bool {
    start_ms <= local_now_ms + MAX_FUTURE_SKEW_MS
        && end_ms <= local_now_ms + MAX_FUTURE_SKEW_MS
        && end_ms >= local_now_ms - MAX_STALE_AGE_MS
}
