//! Bounded, isolated read-only Tapo SD/VOD search and `sdvod` download helpers.
//!
//! Control queries (`getUserID`, `getClockStatus`, `searchVideoWithUTC`) share
//! [`TapoControlPool`] so `seq` remains monotonic alongside live controls, while `sdvod`
//! downloads stream over a dedicated TCP 8800 connection with strict byte and duration caps.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tapo::blocking::{ControlClient, RequestIdempotency};
use tapo::error::{Error as TapoError, ErrorKind as TapoErrorKind};
use tapo::events::ClockCalibration;
use tapo::media::{MediaClient, MediaClientConfig};
use tapo::model::RecordingClip;
use tapo::recordings::{
    RECORDING_PAGE_MAX, SDVOD_DOWNLOAD_BYTES_MAX, build_get_user_id_request,
    build_sdvod_stream_params, build_search_videos_of_day_request, build_search_videos_utc_request,
    download_sdvod_bounded, parse_recording_clips, parse_user_id, search_with_user_id_refresh,
};

use crate::cameras::Camera;
use crate::cameras::tapo::TapoControlPool;
use crate::shutdown::Shutdown;

/// Maximum clip duration allowed per bounded `sdvod` download (30 minutes).
pub const SDVOD_DURATION_SECS_MAX: u64 = 1_800;

/// Flow-window ACK interval used for TCP 8800 `sdvod` transfers.
pub const SDVOD_WINDOW_SIZE: u32 = 500;

const SDVOD_CHANNELS_MAX: usize = 16;
const SDVOD_TIMEOUT_MAX: Duration = Duration::from_secs(120);
const DEFAULT_SDVOD_TIMEOUT: Duration = Duration::from_secs(30);

const _: () = {
    assert!(SDVOD_DURATION_SECS_MAX > 0 && SDVOD_DURATION_SECS_MAX <= 86_400);
    assert!(SDVOD_DOWNLOAD_BYTES_MAX > 0);
    assert!(SDVOD_WINDOW_SIZE > 0);
};

/// Parameters bounding a read-only TCP 8800 `sdvod` recording download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdvodRequest {
    /// Camera stream channels requested for playback (non-empty, at most 16).
    pub channels: Vec<u32>,
    /// Inclusive clip start timestamp in device seconds.
    pub start_time_secs: i64,
    /// Inclusive clip end timestamp in device seconds.
    pub end_time_secs: i64,
    /// Hard byte ceiling (`1..=SDVOD_DOWNLOAD_BYTES_MAX`).
    pub max_bytes: usize,
    /// Maximum wall-clock duration permitted for the transfer (`1ms..=120s`).
    pub timeout: Duration,
}

impl SdvodRequest {
    /// Creates a bounded `sdvod` download request for `[start_time_secs, end_time_secs]`.
    ///
    /// # Errors
    /// Returns an error if the time range, duration cap, or `max_bytes` bound is invalid.
    pub fn new(start_time_secs: i64, end_time_secs: i64, max_bytes: usize) -> anyhow::Result<Self> {
        let req = Self {
            channels: vec![0],
            start_time_secs,
            end_time_secs,
            max_bytes,
            timeout: DEFAULT_SDVOD_TIMEOUT,
        };
        req.validate()?;
        Ok(req)
    }

    /// Validates all channel, duration, byte, and timeout caps.
    ///
    /// # Errors
    /// Rejects empty/oversized channels, reversed or over-long ranges, zero/oversized byte
    /// caps, and zero/excessive timeouts.
    pub fn validate(&self) -> anyhow::Result<u64> {
        anyhow::ensure!(
            !self.channels.is_empty() && self.channels.len() <= SDVOD_CHANNELS_MAX,
            "sdvod channel count must be between 1 and {SDVOD_CHANNELS_MAX}"
        );
        anyhow::ensure!(
            self.end_time_secs >= self.start_time_secs,
            "sdvod end_time_secs must not precede start_time_secs"
        );
        let span = u64::try_from(self.end_time_secs.saturating_sub(self.start_time_secs))
            .map_err(|_| anyhow::anyhow!("sdvod time range overflow"))?;
        anyhow::ensure!(
            span <= SDVOD_DURATION_SECS_MAX,
            "sdvod duration ({span}s) exceeds max {SDVOD_DURATION_SECS_MAX}s"
        );
        anyhow::ensure!(
            self.max_bytes > 0 && self.max_bytes <= SDVOD_DOWNLOAD_BYTES_MAX,
            "sdvod max_bytes must be within 1..={SDVOD_DOWNLOAD_BYTES_MAX}"
        );
        anyhow::ensure!(
            !self.timeout.is_zero() && self.timeout <= SDVOD_TIMEOUT_MAX,
            "sdvod timeout must be nonzero and at most {}s",
            SDVOD_TIMEOUT_MAX.as_secs()
        );
        Ok(span)
    }
}

/// Result of a bounded read-only `sdvod` recording download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdvodDownload {
    /// Raw MPEG-TS bytes received within `max_bytes`.
    pub ts_bytes: Vec<u8>,
    /// True when `user_id` expired (`-71103`/`-71105`) and was refreshed once mid-transfer.
    pub user_id_refreshed: bool,
    /// Requested clip duration in seconds.
    pub duration_secs: u64,
}

/// Executes a bounded read-only `sdvod` download using [`TapoControlPool::global`].
///
/// # Errors
/// Returns validation, control, auth, limit, cancellation, or transport errors.
pub fn download_sdvod(
    camera: &Camera,
    request: &SdvodRequest,
    shutdown: &Shutdown,
) -> anyhow::Result<SdvodDownload> {
    download_sdvod_with_pool(camera, TapoControlPool::global(), request, shutdown)
}

/// Executes a bounded read-only `sdvod` download using an explicit [`TapoControlPool`].
///
/// # Errors
/// Returns validation, control, auth, limit, cancellation, or transport errors.
pub fn download_sdvod_with_pool(
    camera: &Camera,
    pool: &TapoControlPool,
    request: &SdvodRequest,
    shutdown: &Shutdown,
) -> anyhow::Result<SdvodDownload> {
    anyhow::ensure!(
        super::is_tapo_camera(camera),
        "sdvod download requires a Tapo camera"
    );
    let duration_secs = request.validate()?;
    anyhow::ensure!(!shutdown.is_cancelled(), "sdvod download cancelled");

    let (_key, is_klap, control) = pool.get_or_create_for_camera(&camera.config)?;
    anyhow::ensure!(!is_klap, "Tapo sdvod requires legacy HTTPS control");
    let child_id = camera
        .config
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.child_device_id.as_deref());
    let initial_user_id = fetch_user_id(&control, child_id)?;

    let credentials = super::media_credentials(&camera.config)?;
    let addr = SocketAddr::new(camera.config.ip, super::effective_media_port(camera));
    let player_id = uuid::Uuid::new_v4().to_string();
    let mut media_cfg = MediaClientConfig::new(addr, credentials);
    media_cfg.timeout = request.timeout;
    media_cfg.window_size = Some(SDVOD_WINDOW_SIZE);
    let stop = shutdown.clone();
    media_cfg.cancelled = Arc::new(move || stop.is_cancelled());
    media_cfg.params = build_sdvod_stream_params(child_id, &player_id, request.start_time_secs)?;

    let cnonce = super::random_cnonce_hex();
    let mut media = MediaClient::connect(media_cfg, &cnonce)?;
    let refreshed = AtomicBool::new(false);
    let ts_result = download_sdvod_bounded(
        &mut media,
        &initial_user_id,
        &request.channels,
        request.start_time_secs,
        request.end_time_secs,
        request.max_bytes,
        || {
            refreshed.store(true, Ordering::Release);
            fetch_user_id(&control, child_id)
        },
    );
    media.close();
    let ts_bytes = ts_result?;
    Ok(SdvodDownload {
        ts_bytes,
        user_id_refreshed: refreshed.load(Ordering::Acquire),
        duration_secs,
    })
}

/// Searches SD/VOD recording clips in `[start_time_secs, end_time_secs]` using [`TapoControlPool::global`].
///
/// # Errors
/// Returns validation, control, auth, or parsing errors.
pub fn search_recordings(
    camera: &Camera,
    channel: u32,
    start_time_secs: i64,
    end_time_secs: i64,
) -> anyhow::Result<Vec<RecordingClip>> {
    search_recordings_with_pool(
        camera,
        TapoControlPool::global(),
        channel,
        start_time_secs,
        end_time_secs,
    )
}

/// Searches SD/VOD recording clips using an explicit [`TapoControlPool`].
///
/// # Errors
/// Returns validation, control, auth, or parsing errors.
pub fn search_recordings_with_pool(
    camera: &Camera,
    pool: &TapoControlPool,
    channel: u32,
    start_time_secs: i64,
    end_time_secs: i64,
) -> anyhow::Result<Vec<RecordingClip>> {
    anyhow::ensure!(
        super::is_tapo_camera(camera),
        "recording search requires a Tapo camera"
    );
    anyhow::ensure!(
        end_time_secs >= start_time_secs,
        "recording search end_time_secs must not precede start_time_secs"
    );
    let (_key, is_klap, control) = pool.get_or_create_for_camera(&camera.config)?;
    anyhow::ensure!(
        !is_klap,
        "Tapo recording search requires legacy HTTPS control"
    );
    let child_id = camera
        .config
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.child_device_id.as_deref());
    let local_now_secs = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    )
    .unwrap_or(i64::MAX);
    let calibration = super::query_clock_calibration(&control, child_id, local_now_secs)?;
    let initial_user_id = fetch_user_id(&control, child_id)?;
    let page_end = RECORDING_PAGE_MAX.saturating_sub(1);
    let utc_result = search_with_user_id_refresh(
        &initial_user_id,
        |uid| {
            let sub = build_search_videos_utc_request(
                channel,
                uid,
                start_time_secs,
                end_time_secs,
                0,
                page_end,
            )?;
            super::execute_control_subrequest(
                &control,
                child_id,
                sub,
                RequestIdempotency::IdempotentRead,
            )
        },
        || fetch_user_id(&control, child_id),
    );
    match utc_result {
        Ok(response) => Ok(parse_recording_clips(&response, &calibration, channel)?),
        Err(err) if matches!(err.kind(), TapoErrorKind::UnsupportedMethod) => search_videos_by_day(
            &control,
            child_id,
            channel,
            &initial_user_id,
            &calibration,
            start_time_secs,
            end_time_secs,
        ),
        Err(err) => Err(err.into()),
    }
}

fn search_videos_by_day(
    control: &ControlClient,
    child_id: Option<&str>,
    channel: u32,
    initial_user_id: &str,
    calibration: &ClockCalibration,
    start_time_secs: i64,
    end_time_secs: i64,
) -> anyhow::Result<Vec<RecordingClip>> {
    const MAX_SEARCH_DAYS: usize = 8;
    const SECS_PER_DAY: i64 = 86_400;
    let page_end = RECORDING_PAGE_MAX.saturating_sub(1);
    let correction = calibration.time_correction_secs();
    let dev_start = start_time_secs.saturating_sub(correction);
    let dev_end = end_time_secs.saturating_sub(correction).max(dev_start);
    let mut dates = Vec::new();
    let mut cursor = dev_start.div_euclid(SECS_PER_DAY) * SECS_PER_DAY;
    let end_day = dev_end.div_euclid(SECS_PER_DAY) * SECS_PER_DAY;
    while cursor <= end_day && dates.len() < MAX_SEARCH_DAYS {
        if let Ok(dt) = time::OffsetDateTime::from_unix_timestamp(cursor) {
            dates.push(format!(
                "{:04}{:02}{:02}",
                dt.year(),
                u8::from(dt.month()),
                dt.day()
            ));
        }
        cursor = cursor.saturating_add(SECS_PER_DAY);
    }
    let mut clips = Vec::new();
    for date in dates {
        let response = search_with_user_id_refresh(
            initial_user_id,
            |uid| {
                let sub = build_search_videos_of_day_request(channel, uid, &date, 0, page_end)?;
                super::execute_control_subrequest(
                    control,
                    child_id,
                    sub,
                    RequestIdempotency::IdempotentRead,
                )
            },
            || fetch_user_id(control, child_id),
        )?;
        for clip in parse_recording_clips(&response, calibration, channel)? {
            if clip.end_time_secs >= start_time_secs && clip.start_time_secs <= end_time_secs {
                clips.push(clip);
            }
        }
    }
    Ok(clips)
}

fn fetch_user_id(client: &ControlClient, child_id: Option<&str>) -> Result<String, TapoError> {
    let resp = super::execute_control_subrequest(
        client,
        child_id,
        build_get_user_id_request(),
        RequestIdempotency::IdempotentRead,
    )?;
    parse_user_id(&resp)
}
