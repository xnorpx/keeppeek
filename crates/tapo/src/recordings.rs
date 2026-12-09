//! Bounded read-only device storage probes, recording search, and `sdvod` download.

use serde_json::{Value, json};

use crate::error::{Error, ErrorKind};
use crate::events::ClockCalibration;
use crate::legacy::{BatchSubRequest, parse_i64_flexible};
use crate::media::{MediaClient, MediaStreamParams};
use crate::model::{RecordingClip, StorageStatus};

/// Maximum `sdvod` download payload accumulated in memory per bounded transfer (64 MiB).
pub const SDVOD_DOWNLOAD_BYTES_MAX: usize = 64 * 1024 * 1024;
/// Maximum recording search clips requested per page (1000).
pub const RECORDING_PAGE_MAX: u32 = 1000;

/// Builds a read-only `getSdCardStatus` request.
#[must_use]
pub fn build_sd_card_status_request() -> BatchSubRequest {
    crate::control::probe_sd_card_status()
}

/// Parses SD card status from a `getSdCardStatus` response.
///
/// # Errors
/// Returns [`ErrorKind::StorageUnavailable`] or [`ErrorKind::MalformedResponse`].
pub fn parse_sd_card_status(response: &Value) -> Result<StorageStatus, Error> {
    StorageStatus::from_sd_json(response)
}

/// Builds a `getUserID` request required for playback search queries.
#[must_use]
pub fn build_get_user_id_request() -> BatchSubRequest {
    BatchSubRequest::new(
        "getUserID",
        Some(json!({ "system": { "get_user_id": "null" } })),
    )
}

/// Parses `user_id` from a `getUserID` response.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if `user_id` is absent or empty.
pub fn parse_user_id(response: &Value) -> Result<String, Error> {
    let id = match response.get("user_id") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return Err(Error::new(ErrorKind::MalformedResponse)),
    };
    Ok(id)
}

/// Builds a `searchDateWithVideo` request for `YYYYMMDD` date bounds.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if either date is not 8 ASCII digits or `start_date > end_date`.
pub fn build_search_dates_request(
    channel: u32,
    start_date: &str,
    end_date: &str,
) -> Result<BatchSubRequest, Error> {
    if !is_yyyymmdd(start_date) || !is_yyyymmdd(end_date) || start_date > end_date {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(BatchSubRequest::new(
        "searchDateWithVideo",
        Some(json!({
            "playback": {
                "search_year_utility": {
                    "channel": [channel],
                    "start_date": start_date,
                    "end_date": end_date,
                }
            }
        })),
    ))
}

/// Parses available recording date strings (`YYYYMMDD`) from `searchDateWithVideo`.
///
/// # Errors
/// Returns [`ErrorKind::UnsupportedMethod`] if `playback` is missing, or
/// [`ErrorKind::LimitExceeded`] if the result exceeds 4096 dates.
pub fn parse_search_dates(response: &Value) -> Result<Vec<String>, Error> {
    let results = response
        .pointer("/playback/search_results")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::new(ErrorKind::UnsupportedMethod))?;
    if results.len() > 4096 {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    let mut dates = Vec::with_capacity(results.len());
    for entry in results {
        let Some(date_str) = entry
            .get("date")
            .and_then(Value::as_str)
            .or_else(|| entry.as_str())
        else {
            continue;
        };
        if is_yyyymmdd(date_str) {
            dates.push(date_str.to_owned());
        }
    }
    Ok(dates)
}

/// Builds a `searchVideoWithUTC` request bounded to at most [`RECORDING_PAGE_MAX`] clips.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if ranges or `user_id` are invalid.
pub fn build_search_videos_utc_request(
    channel: u32,
    user_id: &str,
    start_time_secs: i64,
    end_time_secs: i64,
    start_index: u32,
    end_index: u32,
) -> Result<BatchSubRequest, Error> {
    if user_id.is_empty()
        || start_time_secs > end_time_secs
        || start_index > end_index
        || end_index - start_index > RECORDING_PAGE_MAX
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(BatchSubRequest::new(
        "searchVideoWithUTC",
        Some(json!({
            "playback": {
                "search_video_with_utc": {
                    "channel": channel,
                    "id": user_id,
                    "start_time": start_time_secs,
                    "end_time": end_time_secs,
                    "start_index": start_index,
                    "end_index": end_index,
                }
            }
        })),
    ))
}

/// Builds a `searchVideoOfDay` request bounded to at most [`RECORDING_PAGE_MAX`] clips.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `date`, `user_id`, or index range is invalid.
pub fn build_search_videos_of_day_request(
    channel: u32,
    user_id: &str,
    date: &str,
    start_index: u32,
    end_index: u32,
) -> Result<BatchSubRequest, Error> {
    if !is_yyyymmdd(date)
        || user_id.is_empty()
        || start_index > end_index
        || end_index - start_index > RECORDING_PAGE_MAX
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(BatchSubRequest::new(
        "searchVideoOfDay",
        Some(json!({
            "playback": {
                "search_video_utility": {
                    "channel": channel,
                    "date": date,
                    "id": user_id,
                    "start_index": start_index,
                    "end_index": end_index,
                }
            }
        })),
    ))
}

/// Parses and time-corrects [`RecordingClip`] entries from `searchVideoOfDay` or `searchVideoWithUTC`.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if clips are missing or have reversed timestamps.
pub fn parse_recording_clips(
    response: &Value,
    calibration: &ClockCalibration,
    default_channel: u32,
) -> Result<Vec<RecordingClip>, Error> {
    let list = response
        .pointer("/playback/search_video_results")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    if list.len() > RECORDING_PAGE_MAX as usize + 1 {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    let correction = calibration.time_correction_secs();
    let mut clips = Vec::with_capacity(list.len());
    for entry in list {
        let raw_start = entry
            .get("startTime")
            .or_else(|| entry.get("start_time"))
            .and_then(parse_i64_flexible)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let raw_end = entry
            .get("endTime")
            .or_else(|| entry.get("end_time"))
            .and_then(parse_i64_flexible)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if raw_end < raw_start {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        let start_time_secs = raw_start
            .checked_add(correction)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let end_time_secs = raw_end
            .checked_add(correction)
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        let event_type = entry
            .get("eventType")
            .or_else(|| entry.get("event_type"))
            .and_then(parse_i64_flexible)
            .unwrap_or(0);
        let channel = entry
            .get("channel")
            .and_then(parse_i64_flexible)
            .and_then(|c| u32::try_from(c).ok())
            .unwrap_or(default_channel);
        clips.push(RecordingClip {
            start_time_secs,
            end_time_secs,
            event_type,
            channel,
        });
    }
    Ok(clips)
}

/// Builds TCP 8800 query parameters for an `sdvod` recording download session.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `player_id` is empty.
pub fn build_sdvod_stream_params(
    device_id: Option<&str>,
    player_id: &str,
    start_time_secs: i64,
) -> Result<MediaStreamParams, Error> {
    if player_id.is_empty() {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(MediaStreamParams {
        device_id: device_id.map(str::to_owned),
        player_id: Some(player_id.to_owned()),
        stream_type: Some("sdvod".to_owned()),
        talk_mode: None,
        start_time: Some(start_time_secs),
    })
}

/// Builds the JSON playback payload sent after opening an `sdvod` TCP 8800 connection.
///
/// # Errors
/// Returns [`ErrorKind::InvalidInput`] if `user_id` is empty, `channels` is empty,
/// or `start_time_secs > end_time_secs`.
pub fn build_sdvod_playback_request(
    user_id: &str,
    channels: &[u32],
    start_time_secs: i64,
    end_time_secs: i64,
) -> Result<Value, Error> {
    if user_id.is_empty() || channels.is_empty() || start_time_secs > end_time_secs {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(json!({
        "type": "request",
        "params": {
            "method": "get",
            "playback": {
                "client_id": user_id,
                "channels": channels,
                "scale": "1/1",
                "start_time": start_time_secs.to_string(),
                "end_time": end_time_secs.to_string(),
                "event_type": [1, 2],
            }
        }
    }))
}

/// Executes a bounded `sdvod` download over [`MediaClient`], refreshing `user_id` once if expired.
///
/// # Errors
/// Returns [`ErrorKind::LimitExceeded`] if received MPEG-TS bytes exceed `max_bytes`,
/// [`ErrorKind::SessionExpired`] if both initial and refreshed user IDs fail, or
/// transport/cancellation errors.
pub fn download_sdvod_bounded<F>(
    media: &mut MediaClient,
    initial_user_id: &str,
    channels: &[u32],
    start_time_secs: i64,
    end_time_secs: i64,
    max_bytes: usize,
    mut refresh_user_id: F,
) -> Result<Vec<u8>, Error>
where
    F: FnMut() -> Result<String, Error>,
{
    if max_bytes == 0 || max_bytes > SDVOD_DOWNLOAD_BYTES_MAX {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    let req =
        build_sdvod_playback_request(initial_user_id, channels, start_time_secs, end_time_secs)?;
    let session_id = match media.send_session_request(req, false) {
        Ok(sid) => sid,
        Err(err) if err.is_session_expired() => {
            let refreshed = refresh_user_id()?;
            let retry_req =
                build_sdvod_playback_request(&refreshed, channels, start_time_secs, end_time_secs)?;
            media.send_session_request(retry_req, false)?
        }
        Err(err) => return Err(err),
    };

    let mut ts_bytes = Vec::new();
    while let Some(part) = media.next_session_part(session_id)? {
        if part.content_type != "video/mp2t" {
            continue;
        }
        if ts_bytes.len().saturating_add(part.body.len()) > max_bytes {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        ts_bytes.extend_from_slice(&part.body);
    }
    Ok(ts_bytes)
}

/// Executes a recording search with at-most-once `user_id` refresh on `-71103` / `-71105`.
///
/// # Errors
/// Propagates search or user-ID refresh failures.
pub fn search_with_user_id_refresh<S, R>(
    initial_user_id: &str,
    mut run_search: S,
    mut refresh_user_id: R,
) -> Result<Value, Error>
where
    S: FnMut(&str) -> Result<Value, Error>,
    R: FnMut() -> Result<String, Error>,
{
    match run_search(initial_user_id) {
        Ok(val) => Ok(val),
        Err(err) if err.is_session_expired() => {
            let fresh_id = refresh_user_id()?;
            run_search(&fresh_id)
        }
        Err(err) => Err(err),
    }
}

fn is_yyyymmdd(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit())
}
