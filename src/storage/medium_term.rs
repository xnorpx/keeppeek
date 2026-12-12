use crate::media_time::{duration_to_ticks, ticks_to_duration};
use crate::storage::volumes::runtime::Reservation;
use crate::storage::{
    adts,
    catalog::{CatalogFragment, CatalogKeyframe, CatalogRecording, RecordingCatalogHandle},
    frame::{AudioCodec, AudioFrame, MediaFrame, VideoCodec, VideoFrame},
    identity::RecordingStreamIdentity,
    layout, nal,
    segment::RecordingFrame,
};
use std::{
    io::BufWriter,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use uuid::Uuid;
mod initialization;
#[cfg(test)]
mod source_timing_measurement;
mod volume_file;
use volume_file::WriterFile;

const VIDEO_TIMESCALE: u32 = 90_000;
// 20 ms step keeps reordered/duplicate samples seekable and VSync-visible under CPU load
// (shorter steps can vanish between paints) while still fitting inside normal frame gaps.
const CLAMPED_DTS_STEP_TICKS: u64 = VIDEO_TIMESCALE as u64 / 50;
const DTS_CLAMP_LOG_INTERVAL: Duration = Duration::from_secs(60);
const CATALOG_FRAGMENT_BATCH_MAX: usize = 4_096;
// Each simultaneous writer can retain one undecoded or uncommitted GOP. This caps eight
// writers at 128 MiB of charged GOP data, independently of the shared event pre-roll budget.
// At 16 Mbit/s the 16 MiB allowance lasts less than 8.4 s including sample bookkeeping.
// Longer GOPs can produce a reported gap. Raising the limit increases memory per writer.
const PENDING_GOP_MIB: usize = 16;
const PENDING_GOP_BYTES: usize = PENDING_GOP_MIB * 1_048_576;

#[derive(Default)]
pub(super) struct WriteProgress {
    pub(super) accepted: bool,
    pub(super) recorded_duration: Duration,
    pub(super) keyframe_gap: bool,
}

pub struct MediumTermWriter {
    state: WriterState,
    path: PathBuf,
    final_path: PathBuf,
    recording_id: String,
    identity: RecordingStreamIdentity,
    started_at_ms: i64,
    catalog: Option<RecordingCatalogHandle>,
    catalog_batching: bool,
    pending_catalog_fragments: Vec<(CatalogFragment, Option<CatalogKeyframe>)>,
    started_at: Instant,
    segment_origin: Option<Instant>,
    camera_timestamp_origin: Option<Duration>,
    frames_written: u64,
    bytes_written: u64,
    committed_video_ticks: u64,
    reported_video_ticks: u64,
    // None after a rejected frame until a new video keyframe resumes this stream.
    pending_gop_bytes: Option<usize>,
    // Once the camera clock is discontinuous, advance from the committed boundary on receipt time.
    gap_clock: Option<(Instant, u64)>,
    write_buffer_bytes: usize,
    reservation: Option<Reservation>,
    named_volume: bool,
    file_failed: Arc<AtomicBool>,
    catalog_failed: bool,
    pub(super) recovery_limit_reached: bool,
}

enum WriterState {
    WaitingForKeyframe,
    Preparing(Vec<RecordingFrame>),
    Active(Box<ActiveWriter>),
}

struct ActiveWriter {
    writer: mp4::FragmentedMp4Writer<BufWriter<WriterFile>>,
    video_track: u32,
    video_codec: VideoCodec,
    video_media_config: mp4::MediaConfig,
    video_sample_description_index: u32,
    audio_track: Option<RecordingAudioTrack>,
    last_video_dts: Option<u64>,
    last_camera_dts: Option<u64>,
    last_video_duration: u32,
    fragment_start_dts: Option<u64>,
    next_audio_dts: Option<u64>,
    audio_after_gap: bool,
    last_dts_clamp_log: Option<Instant>,
    clamped_dts_suppressed: u64,
}

pub(super) struct PreparedFinalization {
    file: WriterFile,
    catalog: Option<RecordingCatalogHandle>,
    recording_id: String,
    path: PathBuf,
    final_path: PathBuf,
    unreported: Duration,
}

impl PreparedFinalization {
    pub(super) const fn unreported_duration(&self) -> Duration {
        self.unreported
    }

    pub(super) fn recording_id(&self) -> &str {
        &self.recording_id
    }

    pub(super) fn complete(self) -> std::io::Result<PathBuf> {
        self.file.complete(
            self.catalog.as_ref(),
            &self.recording_id,
            &self.path,
            &self.final_path,
        )?;
        Ok(self.final_path)
    }
}

struct RecordingAudioTrack {
    timescale: u32,
    description: mp4::AacConfig,
}

impl RecordingAudioTrack {
    fn accepts(&self, audio: &AudioFrame) -> bool {
        audio
            .raw_aac_config
            .as_ref()
            .is_none_or(|negotiated| negotiated == &self.description)
    }

    fn track_config(&self) -> mp4::TrackConfig {
        mp4::TrackConfig {
            track_type: mp4::TrackType::Audio,
            timescale: self.timescale,
            language: String::from("und"),
            media_conf: mp4::MediaConfig::AacConfig(self.description.clone()),
        }
    }
}

impl MediumTermWriter {
    pub fn create(
        root: &Path,
        camera_id: &str,
        started_at: Instant,
        write_buffer_bytes: usize,
    ) -> std::io::Result<Self> {
        Self::create_inner(
            root,
            RecordingStreamIdentity::legacy(camera_id),
            started_at,
            write_buffer_bytes,
            None,
            None,
        )
    }

    pub fn create_with_catalog(
        root: &Path,
        camera_id: &str,
        started_at: Instant,
        write_buffer_bytes: usize,
        catalog: RecordingCatalogHandle,
    ) -> std::io::Result<Self> {
        Self::create_inner(
            root,
            RecordingStreamIdentity::legacy(camera_id),
            started_at,
            write_buffer_bytes,
            Some(catalog),
            None,
        )
    }

    pub fn create_with_catalog_identity(
        root: &Path,
        identity: RecordingStreamIdentity,
        started_at: Instant,
        write_buffer_bytes: usize,
        catalog: RecordingCatalogHandle,
    ) -> std::io::Result<Self> {
        Self::create_inner(
            root,
            identity,
            started_at,
            write_buffer_bytes,
            Some(catalog),
            None,
        )
    }

    /// Creates a fixed-volume writer using an admitted capacity reservation.
    ///
    /// # Errors
    /// Returns an error if the reservation, catalog, or owned file is unavailable.
    pub fn create_with_reservation(
        reservation: Reservation,
        recording_id: String,
        identity: RecordingStreamIdentity,
        started_at: Instant,
        write_buffer_bytes: usize,
        catalog: RecordingCatalogHandle,
    ) -> std::io::Result<Self> {
        Self::create_inner(
            Path::new(""),
            identity,
            started_at,
            write_buffer_bytes,
            Some(catalog),
            Some((recording_id, reservation)),
        )
    }

    fn create_inner(
        root: &Path,
        identity: RecordingStreamIdentity,
        started_at: Instant,
        write_buffer_bytes: usize,
        catalog: Option<RecordingCatalogHandle>,
        reservation: Option<(String, Reservation)>,
    ) -> std::io::Result<Self> {
        let started_at_utc = time::OffsetDateTime::now_utc() - started_at.elapsed();
        let started_at_ms = i64::try_from(started_at_utc.unix_timestamp_nanos() / 1_000_000)
            .map_err(|_| std::io::Error::other("recording start timestamp is out of range"))?;
        let named_volume = reservation.is_some();
        let (recording_id, active_path, final_path, reservation) = match reservation {
            Some((id, reservation)) => (
                id,
                reservation.path().to_path_buf(),
                reservation.path().to_path_buf(),
                Some(reservation),
            ),
            None => {
                let active =
                    layout::active_segment_path(root, &identity.storage_key, started_at_utc, "mp4");
                if let Some(parent) = active.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                (
                    Uuid::new_v4().hyphenated().to_string(),
                    active,
                    layout::segment_path(root, &identity.storage_key, started_at_utc, "mp4"),
                    None,
                )
            }
        };

        Ok(Self {
            state: WriterState::WaitingForKeyframe,
            path: active_path,
            final_path,
            recording_id,
            identity,
            started_at_ms,
            catalog,
            catalog_batching: false,
            pending_catalog_fragments: Vec::new(),
            started_at,
            segment_origin: None,
            camera_timestamp_origin: None,
            frames_written: 0,
            bytes_written: 0,
            committed_video_ticks: 0,
            reported_video_ticks: 0,
            pending_gop_bytes: Some(0),
            gap_clock: None,
            write_buffer_bytes,
            reservation,
            named_volume,
            file_failed: Arc::new(AtomicBool::new(false)),
            catalog_failed: false,
            recovery_limit_reached: false,
        })
    }

    pub(super) fn is_broken(&self) -> bool {
        self.file_failed.load(Ordering::Acquire)
            || self.catalog_failed
            || (self.named_volume
                && self.reservation.is_none()
                && !matches!(self.state, WriterState::Active(_)))
    }

    #[cfg(test)]
    pub(super) fn mark_file_failed(&self) {
        self.file_failed.store(true, Ordering::Release);
    }

    /// Enables or disables deferred multi-fragment catalog batching on this writer.
    pub(super) const fn set_catalog_batching(&mut self, batching: bool) {
        self.catalog_batching = batching;
    }

    fn with_catalog_batch<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        let was_batching = self.catalog_batching;
        self.catalog_batching = true;
        let outcome = f(self);
        self.catalog_batching = was_batching;
        if !was_batching {
            let flush_result = self.flush_catalog_fragments();
            return match outcome {
                Ok(value) => {
                    flush_result?;
                    Ok(value)
                }
                Err(error) => {
                    if let Err(flush_error) = flush_result {
                        tracing::warn!(
                            recording = self.recording_id,
                            %flush_error,
                            "failed to flush batched catalog fragments after write error"
                        );
                    }
                    Err(error)
                }
            };
        }
        outcome
    }

    /// Flushes any accumulated committed fragments and keyframes to the catalog in bounded batches.
    pub(super) fn flush_catalog_fragments(&mut self) -> std::io::Result<()> {
        if self.pending_catalog_fragments.is_empty() {
            return Ok(());
        }
        let Some(catalog) = &self.catalog else {
            self.pending_catalog_fragments.clear();
            return Ok(());
        };
        let pending = std::mem::take(&mut self.pending_catalog_fragments);
        let mut keyed_batch = Vec::with_capacity(pending.len().min(CATALOG_FRAGMENT_BATCH_MAX));
        let flush_keyed =
            |batch: &mut Vec<(CatalogFragment, CatalogKeyframe)>| -> std::io::Result<()> {
                if batch.is_empty() {
                    return Ok(());
                }
                catalog
                    .insert_fragments_with_keyframes(std::mem::take(batch))
                    .map_err(catalog_err)
            };
        let mut result = Ok(());
        for (fragment, keyframe) in pending {
            if let Some(keyframe) = keyframe {
                keyed_batch.push((fragment, keyframe));
                if keyed_batch.len() >= CATALOG_FRAGMENT_BATCH_MAX
                    && let Err(error) = flush_keyed(&mut keyed_batch)
                {
                    result = Err(error);
                    break;
                }
            } else {
                if let Err(error) = flush_keyed(&mut keyed_batch) {
                    result = Err(error);
                    break;
                }
                if let Err(error) = catalog.insert_fragment(fragment).map_err(catalog_err) {
                    result = Err(error);
                    break;
                }
            }
        }
        if result.is_ok() {
            result = flush_keyed(&mut keyed_batch);
        }
        if result.is_err() {
            self.catalog_failed = true;
        }
        result
    }

    /// Append a caller-supplied batch while honoring the same GOP budget as single appends.
    pub fn append_batch(&mut self, frames: Vec<RecordingFrame>) -> std::io::Result<Duration> {
        self.with_catalog_batch(|writer| {
            let mut exceeded = false;
            let mut accepted = false;
            for rf in frames {
                let progress = writer.append_frame(rf)?;
                exceeded |= progress.keyframe_gap;
                accepted |= progress.accepted;
            }
            if exceeded {
                return Err(keyframe_budget_error());
            }
            Ok(if accepted {
                writer.take_video_progress()
            } else {
                Duration::ZERO
            })
        })
    }

    pub fn append_one(&mut self, rf: RecordingFrame) -> std::io::Result<Duration> {
        let progress = self.append_frame(rf)?;
        if progress.keyframe_gap {
            return Err(keyframe_budget_error());
        }
        Ok(if progress.accepted {
            self.take_video_progress()
        } else {
            Duration::ZERO
        })
    }

    #[cfg(test)]
    pub(super) const fn awaiting_recovery_keyframe(&self) -> bool {
        self.pending_gop_bytes.is_none()
    }

    pub(super) fn append_bounded(&mut self, rf: RecordingFrame) -> std::io::Result<WriteProgress> {
        let mut progress = self.append_frame(rf)?;
        if progress.accepted || progress.keyframe_gap {
            progress.recorded_duration = self.take_video_progress();
        }
        Ok(progress)
    }

    fn take_video_progress(&mut self) -> Duration {
        // Two observed DTS values establish elapsed time in the open fragment. Its terminal
        // sample gets its definitive duration when the MP4 writer commits the fragment.
        let open = match &self.state {
            WriterState::Active(active) => active
                .last_video_dts
                .zip(active.fragment_start_dts)
                .map_or(0, |(last, first)| last.saturating_sub(first)),
            _ => 0,
        };
        let ticks = self.committed_video_ticks.saturating_add(open);
        let before = ticks_to_duration(self.reported_video_ticks, VIDEO_TIMESCALE);
        self.reported_video_ticks = self.reported_video_ticks.max(ticks);
        ticks_to_duration(self.reported_video_ticks, VIDEO_TIMESCALE).saturating_sub(before)
    }

    fn append_frame(&mut self, rf: RecordingFrame) -> std::io::Result<WriteProgress> {
        if self.recovery_limit_reached {
            return Ok(WriteProgress::default());
        }
        let keyframe = rf.is_video_keyframe();
        if keyframe && self.segment_origin.is_none() {
            self.segment_origin = Some(rf.received_at);
            self.camera_timestamp_origin = rf.timestamp;
        }
        let previous_bytes = if keyframe {
            0
        } else if matches!(self.state, WriterState::WaitingForKeyframe) {
            return Ok(WriteProgress::default());
        } else if let Some(bytes) = self.pending_gop_bytes {
            bytes
        } else {
            return Ok(WriteProgress::default());
        };
        // Audio the muxer cannot use consumes no fragment memory and cannot signal writer progress.
        if let MediaFrame::Audio(audio) = &rf.frame
            && (audio.codec != AudioCodec::Aac
                || audio.aac_payload().is_empty()
                || matches!(&self.state, WriterState::Active(active) if !active.audio_track.as_ref().is_some_and(|track| track.accepts(audio))))
        {
            return Ok(WriteProgress::default());
        }
        // Charge frame metadata as well, so tiny or empty payloads cannot grow an unbounded Vec.
        let bytes = previous_bytes
            .saturating_add(rf.byte_len())
            .saturating_add(size_of::<RecordingFrame>());
        if bytes > PENDING_GOP_BYTES {
            if self.pending_gop_bytes.take().is_none() {
                return Ok(WriteProgress::default());
            }
            self.flush_before_keyframe_gap(&rf)?;
            return Ok(WriteProgress {
                accepted: false,
                recorded_duration: Duration::ZERO,
                keyframe_gap: true,
            });
        }
        // A frame error can leave the old fragment pending. Only a successful new keyframe
        // admits dependent frames, so failed boundaries cannot reset the previous GOP's budget.
        self.pending_gop_bytes = None;
        let accepted = if matches!(self.state, WriterState::WaitingForKeyframe) {
            self.state = WriterState::Preparing(vec![rf]);
            true
        } else {
            // Limit codec discovery to the largest GOP that could fit its sample table in one moof.
            const PREPARATION_FRAMES_MAX: usize = (super::RECORDING_BOX_BYTES_MAX
                / mp4::FragmentedMetadataUsage::SAMPLE_TABLE_ENTRY_BYTES_MAX)
                as usize;
            if matches!(&self.state, WriterState::Preparing(frames)
                if keyframe || frames.len() >= PREPARATION_FRAMES_MAX)
            {
                self.activate_prepared()?;
            }
            match &mut self.state {
                WriterState::Preparing(frames) => {
                    frames.push(rf);
                    true
                }
                WriterState::Active(_) => self.write_frame(rf)?,
                WriterState::WaitingForKeyframe => {
                    return Err(std::io::Error::other(
                        "fragmented MP4 writer lost its prepared state",
                    ));
                }
            }
        };
        self.pending_gop_bytes = Some(if accepted { bytes } else { previous_bytes });
        Ok(WriteProgress {
            accepted,
            recorded_duration: Duration::ZERO,
            keyframe_gap: false,
        })
    }

    fn elapsed_at(&self, received: Instant) -> Duration {
        self.gap_clock.map_or_else(
            || received.saturating_duration_since(self.segment_origin.unwrap_or(self.started_at)),
            |(dropped, end)| {
                ticks_to_duration(end, VIDEO_TIMESCALE)
                    .saturating_add(received.saturating_duration_since(dropped))
            },
        )
    }

    fn flush_before_keyframe_gap(&mut self, dropped: &RecordingFrame) -> std::io::Result<()> {
        let elapsed = self.elapsed_at(dropped.received_at);
        let timestamp = if dropped.frame.is_video() {
            dropped.timestamp
        } else {
            None
        };
        let mut end = timestamp_ticks_or_fallback(
            timestamp,
            self.camera_timestamp_origin,
            elapsed,
            VIDEO_TIMESCALE,
        );
        self.activate_prepared()?;
        if let WriterState::Active(active) = &mut self.state
            && active.writer.has_pending_samples()
        {
            if active.last_video_dts.is_some_and(|last| end <= last) {
                end = end.max(duration_to_ticks(elapsed, VIDEO_TIMESCALE));
            }
            end = resolve_video_dts(
                active.last_video_dts,
                end,
                active.last_video_duration.max(1),
            );
            let fragment = active
                .writer
                .flush_fragment_before_sample(active.video_track, end)
                .map_err(mp4_err)?
                .ok_or_else(|| std::io::Error::other("pending MP4 fragment was unavailable"))?;
            let start = active.fragment_start_dts.take().ok_or_else(|| {
                std::io::Error::other("active MP4 fragment has no start timestamp")
            })?;
            active.last_video_dts = None;
            active.last_video_duration = 0;
            active.audio_after_gap = true;
            self.commit_fragment(fragment, start, end)?;
        }
        self.gap_clock = Some((dropped.received_at, end));
        self.camera_timestamp_origin = None;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn append_received(&mut self, frame: RecordingFrame) -> std::io::Result<Duration> {
        let progress = self.append_received_bounded(frame)?;
        if progress.keyframe_gap {
            return Err(keyframe_budget_error());
        }
        Ok(progress.recorded_duration)
    }

    pub(super) fn append_received_bounded(
        &mut self,
        mut frame: RecordingFrame,
    ) -> std::io::Result<WriteProgress> {
        let origin = self.segment_origin.unwrap_or(frame.received_at);
        let elapsed = frame
            .received_at
            .checked_duration_since(origin)
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "replay precedes the recording origin",
                )
            })?;
        // Camera audio and video timestamps can use different session origins.
        frame.timestamp = Some(
            self.camera_timestamp_origin
                .unwrap_or_default()
                .checked_add(elapsed)
                .ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidInput,
                        "replay timestamp exceeds the recording timeline",
                    )
                })?,
        );
        self.append_bounded(frame)
    }

    pub(super) fn activate_for_rotation(&mut self) -> std::io::Result<Duration> {
        if !matches!(self.state, WriterState::Preparing(_)) {
            return Ok(Duration::ZERO);
        }
        self.activate_prepared()?;
        Ok(self.take_video_progress())
    }

    fn activate_prepared(&mut self) -> std::io::Result<()> {
        if !matches!(self.state, WriterState::Preparing(_)) {
            return Ok(());
        }
        let state = std::mem::replace(&mut self.state, WriterState::WaitingForKeyframe);
        let WriterState::Preparing(frames) = state else {
            self.state = state;
            return Ok(());
        };
        let active = self.init_mp4(&frames)?;
        self.state = WriterState::Active(Box::new(active));
        for frame in frames {
            self.write_frame(frame)?;
        }
        Ok(())
    }

    fn init_mp4(&mut self, frames: &[RecordingFrame]) -> std::io::Result<ActiveWriter> {
        let keyframe = frames
            .iter()
            .find(|frame| frame.frame.is_video_keyframe())
            .ok_or_else(|| std::io::Error::other("prepared MP4 segment has no keyframe"))?;
        let MediaFrame::Video(ref video) = keyframe.frame else {
            return Err(std::io::Error::other("prepared MP4 keyframe is not video"));
        };

        let mp4_config = mp4::Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec![
                "iso6".parse().unwrap(),
                "isom".parse().unwrap(),
                "mp41".parse().unwrap(),
            ],
            timescale: 1000,
        };

        let media_conf = required_video_media_config(video)?;

        let video_config = mp4::TrackConfig {
            track_type: mp4::TrackType::Video,
            timescale: VIDEO_TIMESCALE,
            language: String::from("und"),
            media_conf: media_conf.clone(),
        };
        let audio_track = audio_track_config(frames);
        let mut track_configs = vec![video_config];
        track_configs.extend(audio_track.as_ref().map(RecordingAudioTrack::track_config));
        let reservation = self.reservation.take();
        let initialize = |file| {
            let buffered = BufWriter::with_capacity(self.write_buffer_bytes, file);
            let writer =
                mp4::FragmentedMp4Writer::write_start(buffered, &mp4_config, &track_configs)
                    .map_err(mp4_err)?;
            self.catalog_initialization(writer.initialization())?;
            Ok(writer)
        };
        let mut file_failed = Arc::new(AtomicBool::new(false));
        let writer = match reservation {
            Some(reservation) => {
                let reserved = reservation.open().map_err(std::io::Error::other)?;
                file_failed = reserved.failed_handle();
                initialize(WriterFile::Named(Box::new(reserved)))?
            }
            None if !self.named_volume => initialization::legacy(&self.path, initialize)?,
            None => {
                return Err(std::io::Error::other(
                    "named recording reservation is no longer available",
                ));
            }
        };
        self.file_failed = file_failed;
        tracing::debug!(
            path = %self.path.display(),
            audio = audio_track.is_some(),
            init_bytes = writer.initialization().size,
            "fragmented MP4 segment initialized",
        );

        Ok(ActiveWriter {
            writer,
            video_track: 1,
            video_codec: video.codec,
            video_media_config: media_conf,
            video_sample_description_index: 1,
            audio_track,
            last_video_dts: None,
            last_camera_dts: None,
            last_video_duration: 0,
            fragment_start_dts: None,
            next_audio_dts: None,
            audio_after_gap: false,
            last_dts_clamp_log: None,
            clamped_dts_suppressed: 0,
        })
    }

    fn catalog_initialization(&self, initialization: mp4::Mp4ByteRange) -> std::io::Result<()> {
        if let Some(catalog) = &self.catalog {
            catalog
                .upsert_recording(CatalogRecording {
                    id: self.recording_id.clone(),
                    stream_id: self.identity.storage_key.clone(),
                    source_id: Some(self.identity.source_id.clone()),
                    logical_stream_id: Some(self.identity.stream_id.clone()),
                    started_at_ms: self.started_at_ms,
                    ended_at_ms: None,
                    path: self.path.to_string_lossy().into_owned(),
                    init_offset: initialization.offset,
                    init_len: initialization.size,
                    finalized: false,
                })
                .map_err(catalog_err)?;
        }
        Ok(())
    }

    fn write_frame(&mut self, rf: RecordingFrame) -> std::io::Result<bool> {
        let elapsed = self.elapsed_at(rf.received_at);
        let WriterState::Active(ref mut active) = self.state else {
            return Ok(false);
        };
        if self.recovery_limit_reached {
            return Ok(false);
        }
        if !recording_can_append_sample(active.writer.metadata_usage()) {
            self.recovery_limit_reached = true;
            tracing::warn!(
                recording = self.recording_id,
                "recording recovery budget exhausted; retaining valid prefix until the next keyframe"
            );
            return Ok(false);
        }

        match rf.frame {
            MediaFrame::Video(video) => {
                self.write_video_frame(video, rf.timestamp, rf.source_rtp, elapsed)
            }
            MediaFrame::Audio(audio) => {
                self.write_audio_frame(audio, rf.timestamp, rf.source_rtp, elapsed)
            }
        }
    }

    fn write_video_frame(
        &mut self,
        video: VideoFrame,
        timestamp: Option<Duration>,
        source_rtp: Option<super::segment::RecordingRtpTime>,
        elapsed: Duration,
    ) -> std::io::Result<bool> {
        let (camera_dts, fallback_duration, dts, clamped) = {
            let WriterState::Active(ref active) = self.state else {
                return Ok(false);
            };
            let camera_dts = timestamp_ticks_or_fallback(
                timestamp,
                self.camera_timestamp_origin,
                elapsed,
                VIDEO_TIMESCALE,
            );
            let fallback_duration = active.last_video_duration.max(1);
            let (raw_dts, clamped) = resolve_video_dts_step(
                active.last_video_dts,
                active.last_camera_dts,
                camera_dts,
                fallback_duration,
            );
            let gap_min = self.gap_clock.map_or(0, |(_, end)| end);
            let dts = raw_dts.max(gap_min);
            (camera_dts, fallback_duration, dts, clamped)
        };
        self.flush_keyframe_boundary_fragment(video.is_keyframe, dts)?;
        let WriterState::Active(ref mut active) = self.state else {
            unreachable!("indexing a flushed fragment keeps its writer active");
        };
        update_active_video_config(&self.recording_id, active, &video)?;
        let duration = active
            .last_video_dts
            .and_then(|last| u32::try_from(dts - last).ok())
            .filter(|duration| *duration > 0)
            .unwrap_or(fallback_duration);
        let data_len = video.data.len();
        let recording_id = self.recording_id.as_str();
        active
            .writer
            .write_sample_with_source_timing(
                active.video_track,
                active.video_sample_description_index,
                mp4::Mp4Sample {
                    start_time: dts,
                    duration,
                    rendering_offset: 0,
                    is_sync: video.is_keyframe,
                    bytes: video.data,
                },
                source_rtp
                    .as_ref()
                    .map(super::segment::RecordingRtpTime::packet),
            )
            .map_err(|error| log_sample_write_err(recording_id, "video", dts, duration, error))?;
        if tracing::enabled!(tracing::Level::TRACE) {
            tracing::trace!(
                recording = recording_id,
                camera_dts,
                dts,
                duration,
                is_keyframe = video.is_keyframe,
                bytes = data_len,
                "MP4 muxer wrote video sample"
            );
        }
        active.fragment_start_dts.get_or_insert(dts);
        let camera_reset = active.last_camera_dts.is_none_or(|prev| {
            camera_dts > prev || prev - camera_dts >= u64::from(VIDEO_TIMESCALE)
        });
        if !clamped || camera_reset {
            active.last_camera_dts = Some(camera_dts);
        }
        active.last_video_dts = Some(dts);
        if !clamped || active.last_video_duration == 0 {
            active.last_video_duration = duration;
        }
        if clamped {
            let now = Instant::now();
            if active
                .last_dts_clamp_log
                .is_none_or(|last| now.saturating_duration_since(last) >= DTS_CLAMP_LOG_INTERVAL)
            {
                let suppressed = std::mem::take(&mut active.clamped_dts_suppressed);
                active.last_dts_clamp_log = Some(now);
                tracing::debug!(
                    recording = recording_id,
                    camera_dts,
                    clamped_dts = dts,
                    suppressed,
                    "clamped non-monotonic video DTS in MP4 muxer"
                );
            } else {
                active.clamped_dts_suppressed = active.clamped_dts_suppressed.saturating_add(1);
            }
        }
        self.frames_written += 1;
        self.bytes_written += data_len as u64;
        Ok(true)
    }

    fn flush_keyframe_boundary_fragment(
        &mut self,
        is_keyframe: bool,
        dts: u64,
    ) -> std::io::Result<()> {
        let WriterState::Active(ref mut active) = self.state else {
            return Ok(());
        };
        if !is_keyframe || !active.writer.has_pending_samples() {
            return Ok(());
        }
        let fragment_start_dts = active
            .fragment_start_dts
            .ok_or_else(|| std::io::Error::other("active MP4 fragment has no start timestamp"))?;
        let fragment = active
            .writer
            .flush_fragment_before_sample(active.video_track, dts)
            .map_err(mp4_err)?;
        active.fragment_start_dts = None;
        if let Some(fragment) = fragment {
            self.commit_fragment(fragment, fragment_start_dts, dts)?;
        }
        Ok(())
    }

    fn write_audio_frame(
        &mut self,
        audio: AudioFrame,
        timestamp: Option<Duration>,
        source_rtp: Option<super::segment::RecordingRtpTime>,
        elapsed: Duration,
    ) -> std::io::Result<bool> {
        if audio.codec != AudioCodec::Aac {
            return Ok(false);
        }
        let raw_aac = audio.aac_payload();
        if raw_aac.is_empty() {
            return Ok(false);
        }
        let raw_aac_len = raw_aac.len();
        let WriterState::Active(ref mut active) = self.state else {
            return Ok(false);
        };
        let Some(track) = active
            .audio_track
            .as_ref()
            .filter(|track| track.accepts(&audio))
        else {
            return Ok(false);
        };
        let (camera_dts, dts) = resolve_audio_dts(
            timestamp,
            self.camera_timestamp_origin,
            elapsed,
            track.timescale,
            active.next_audio_dts,
            active.audio_after_gap,
        );
        let sample_duration = audio_sample_duration(audio.duration, track.timescale)?;
        let recording_id = self.recording_id.as_str();
        active
            .writer
            .write_sample_with_source_timing(
                2,
                1,
                mp4::Mp4Sample {
                    start_time: dts,
                    duration: sample_duration,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: audio.data.slice(audio.data.len() - raw_aac_len..),
                },
                source_rtp
                    .as_ref()
                    .map(super::segment::RecordingRtpTime::packet),
            )
            .map_err(|error| {
                log_sample_write_err(recording_id, "audio", dts, sample_duration, error)
            })?;
        if tracing::enabled!(tracing::Level::TRACE) {
            tracing::trace!(
                recording = recording_id,
                ?camera_dts,
                dts,
                duration = sample_duration,
                bytes = raw_aac_len,
                "MP4 muxer wrote audio sample"
            );
        }
        active.next_audio_dts = Some(dts + u64::from(sample_duration));
        active.audio_after_gap = false;
        self.frames_written += 1;
        self.bytes_written += raw_aac_len as u64;
        Ok(true)
    }

    fn commit_fragment(
        &mut self,
        fragment: mp4::Mp4FragmentInfo,
        start_dts: u64,
        end_dts: u64,
    ) -> std::io::Result<()> {
        if tracing::enabled!(tracing::Level::TRACE) {
            tracing::trace!(
                recording = self.recording_id,
                start_dts,
                end_dts,
                ticks = end_dts.saturating_sub(start_dts),
                "MP4 muxer committed fragment"
            );
        }
        self.insert_catalog_fragment(fragment, start_dts, end_dts)?;
        self.committed_video_ticks = self
            .committed_video_ticks
            .saturating_add(end_dts.saturating_sub(start_dts));
        Ok(())
    }

    fn insert_catalog_fragment(
        &mut self,
        fragment: mp4::Mp4FragmentInfo,
        start_dts: u64,
        end_dts: u64,
    ) -> std::io::Result<()> {
        if self.catalog.is_none() {
            return Ok(());
        }
        let start_offset_ms = ticks_to_millis(start_dts, VIDEO_TIMESCALE);
        let duration_ms =
            ticks_to_millis(end_dts.saturating_sub(start_dts), VIDEO_TIMESCALE).max(1);
        let start_ms = self
            .started_at_ms
            .saturating_add(i64::try_from(start_offset_ms).unwrap_or(i64::MAX));
        let catalog_fragment = CatalogFragment {
            recording_id: self.recording_id.clone(),
            sequence: u64::from(fragment.sequence_number),
            start_ms,
            duration_ms,
            byte_offset: fragment.range.offset,
            byte_len: fragment.range.size,
            random_access: true,
        };
        let catalog_keyframe = fragment.video_keyframe.map(|location| CatalogKeyframe {
            recording_id: self.recording_id.clone(),
            fragment_sequence: u64::from(fragment.sequence_number),
            byte_offset: location.offset,
            byte_len: u64::from(location.size),
        });
        assert!(
            self.pending_catalog_fragments.len() <= CATALOG_FRAGMENT_BATCH_MAX,
            "pending catalog fragment batch exceeded maximum capacity"
        );
        self.pending_catalog_fragments
            .push((catalog_fragment, catalog_keyframe));
        if !self.catalog_batching
            || self.pending_catalog_fragments.len() >= CATALOG_FRAGMENT_BATCH_MAX
        {
            self.flush_catalog_fragments()?;
        }
        Ok(())
    }

    pub fn finalize(self) -> std::io::Result<PathBuf> {
        let path = self.final_path.clone();
        Ok(self.finalize_recording()?.unwrap_or(path))
    }

    pub(super) fn finalize_recording(self) -> std::io::Result<Option<PathBuf>> {
        Ok(self.finalize_with_progress()?.map(|(path, _)| path))
    }

    pub(super) fn finalize_with_progress(self) -> std::io::Result<Option<(PathBuf, Duration)>> {
        let Some(prepared) = self.prepare_finalization()? else {
            return Ok(None);
        };
        let unreported = prepared.unreported_duration();
        let path = prepared.complete()?;
        Ok(Some((path, unreported)))
    }

    #[tracing::instrument(level = "trace", skip_all)]
    pub(super) fn prepare_finalization(mut self) -> std::io::Result<Option<PreparedFinalization>> {
        if let Err(error) = self.activate_prepared() {
            let _ = self.flush_catalog_fragments();
            return Err(error);
        }
        let state = std::mem::replace(&mut self.state, WriterState::WaitingForKeyframe);
        match state {
            WriterState::Active(active) => {
                let ActiveWriter {
                    mut writer,
                    last_video_dts,
                    last_video_duration,
                    fragment_start_dts,
                    ..
                } = *active;
                tracing::debug!(path = %self.path.display(), "writing final MP4 fragment");
                let final_result: std::io::Result<WriterFile> = (|| {
                    let final_fragment = writer.write_end().map_err(mp4_err)?;
                    let mut inner = writer.into_writer();
                    std::io::Write::flush(&mut inner)?;
                    let file = inner
                        .into_inner()
                        .map_err(std::io::IntoInnerError::into_error)?;
                    if let Some(fragment) = final_fragment {
                        let start_dts = fragment_start_dts.ok_or_else(|| {
                            std::io::Error::other("final MP4 fragment has no start timestamp")
                        })?;
                        let end_dts = last_video_dts
                            .unwrap_or(start_dts)
                            .saturating_add(u64::from(last_video_duration));
                        self.commit_fragment(fragment, start_dts, end_dts)?;
                    }
                    Ok(file)
                })();
                let flush_result = self.flush_catalog_fragments();
                let file = final_result?;
                flush_result?;
                let unreported = self.take_video_progress();
                Ok(Some(PreparedFinalization {
                    file,
                    catalog: self.catalog,
                    recording_id: self.recording_id,
                    path: self.path,
                    final_path: self.final_path,
                    unreported,
                }))
            }
            // No initialized segment exists to publish or relocate.
            _ => {
                self.flush_catalog_fragments()?;
                Ok(None)
            }
        }
    }

    pub(super) fn discard_pending(&mut self) -> Duration {
        if let Err(error) = self.flush_catalog_fragments() {
            tracing::warn!(
                recording = self.recording_id,
                %error,
                "failed to flush committed catalog fragments while discarding pending GOP"
            );
        }
        if let Some(bytes) = &mut self.pending_gop_bytes {
            *bytes = 0;
        }
        match &mut self.state {
            WriterState::Active(active) => {
                active.writer.discard_pending_samples();
                active.fragment_start_dts = None;
                active.last_video_dts = None;
                active.next_audio_dts = None;
            }
            _ => self.state = WriterState::WaitingForKeyframe,
        }
        // Append-time observations include elapsed samples in the open fragment.
        // Cancellation retains only committed fragments. Preserve any committed
        // duration that has yet to be reported after a failed append.
        let previous = ticks_to_duration(self.reported_video_ticks, VIDEO_TIMESCALE);
        self.reported_video_ticks = self.reported_video_ticks.min(self.committed_video_ticks);
        previous.saturating_sub(ticks_to_duration(
            self.reported_video_ticks,
            VIDEO_TIMESCALE,
        ))
    }

    #[cfg(test)]
    pub(super) fn finalize_before(self, end: Instant) -> std::io::Result<Option<PathBuf>> {
        Ok(self
            .finalize_before_with_progress(end)?
            .map(|(path, _)| path))
    }

    pub(super) fn finalize_before_with_progress(
        mut self,
        end: Instant,
    ) -> std::io::Result<Option<(PathBuf, Duration)>> {
        if let Err(error) = self.activate_prepared() {
            let _ = self.flush_catalog_fragments();
            return Err(error);
        }
        let limit = self
            .segment_origin
            .map(|_| duration_to_ticks(self.elapsed_at(end), VIDEO_TIMESCALE));
        let mut completed = None;
        if let WriterState::Active(active) = &mut self.state
            && let (Some(limit), Some(last), Some(start)) =
                (limit, active.last_video_dts, active.fragment_start_dts)
        {
            let end_dts = limit.min(last.saturating_add(u64::from(active.last_video_duration)));
            if end_dts <= last {
                let _ = self.flush_catalog_fragments();
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "event deadline does not follow the last video sample",
                ));
            }
            match active
                .writer
                .flush_fragment_before_sample(active.video_track, end_dts)
                .map_err(mp4_err)
            {
                Ok(fragment) => completed = fragment.map(|fragment| (fragment, start, end_dts)),
                Err(error) => {
                    let _ = self.flush_catalog_fragments();
                    return Err(error);
                }
            }
        }
        if let Some((fragment, start, end)) = completed
            && let Err(error) = self.commit_fragment(fragment, start, end)
        {
            let _ = self.flush_catalog_fragments();
            return Err(error);
        }
        self.finalize_with_progress()
    }

    pub const fn bytes_written(&self) -> u64 {
        self.bytes_written
    }

    pub const fn frames_written(&self) -> u64 {
        self.frames_written
    }

    pub(crate) const fn is_named(&self) -> bool {
        self.named_volume
    }

    pub fn active_path(&self) -> &Path {
        &self.path
    }

    pub fn recording_id(&self) -> &str {
        &self.recording_id
    }

    /// Leave room for the final GOP when approaching the bounded recovery scanner's limits.
    pub(super) fn needs_rotation(&self, received_at: Instant, duration: Duration) -> bool {
        if self.recovery_limit_reached || self.segment_age_at(received_at) >= duration {
            return true;
        }
        let WriterState::Active(active) = &self.state else {
            return false;
        };
        let usage = active.writer.metadata_usage();
        super::recording_metadata_rotation_due(usage) || !recording_can_append_sample(usage)
    }

    /// Segment boundaries follow the media receipt timeline, including queued and replayed frames.
    pub(super) fn segment_age_at(&self, received: Instant) -> Duration {
        received.saturating_duration_since(self.started_at)
    }

    /// Wall time since the writer started. Segment rotation uses received media time.
    pub fn elapsed(&self) -> Duration {
        self.started_at.elapsed()
    }
}

/// Reserve the worst cost of one more access unit before changing any pending samples.
/// A keyframe may flush the previous moof/mdat then start a new pair, a track table,
/// and one source event with a UUID header and a fresh discontinuity anchor.
const fn recording_can_append_sample(usage: mp4::FragmentedMetadataUsage) -> bool {
    let next = usage.with_next_sample();
    next.bytes <= super::RECORDING_METADATA_BYTES_MAX
        && next.boxes <= super::RECORDING_BOX_COUNT_MAX as u64
        && next.fragments as usize <= super::RECORDING_FRAGMENT_COUNT_MAX
        && next.pending_moof_bytes <= super::RECORDING_BOX_BYTES_MAX
}

pub(super) fn keyframe_budget_error() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!(
            "pending recording reached the {PENDING_GOP_MIB} MiB keyframe limit between keyframes, skipping frames until the next video keyframe"
        ),
    )
}

pub(super) fn required_video_media_config(video: &VideoFrame) -> std::io::Result<mp4::MediaConfig> {
    video_media_config(video)?.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} keyframe has no decoder parameters", video.codec),
        )
    })
}

fn video_media_config(video: &VideoFrame) -> std::io::Result<Option<mp4::MediaConfig>> {
    match video.codec {
        VideoCodec::H264 => {
            let (sps, pps) = nal::extract_h264_sps_pps(&video.data);
            let (sps, pps) = match (sps, pps) {
                (None, None) => return Ok(None),
                (Some(sps), Some(pps)) => (sps, pps),
                _ => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "H.264 keyframe has incomplete decoder parameters",
                    ));
                }
            };
            let fallback_width = u16::try_from(video.width).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "H.264 width exceeds MP4 range",
                )
            })?;
            let fallback_height = u16::try_from(video.height).map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "H.264 height exceeds MP4 range",
                )
            })?;
            let (width, height) =
                nal::h264_pixel_dimensions(&sps, &pps).unwrap_or((fallback_width, fallback_height));
            Ok(Some(mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
                width,
                height,
                seq_param_set: sps,
                pic_param_set: pps,
            })))
        }
        VideoCodec::H265 => h265_media_config(video),
    }
}

fn h265_media_config(video: &VideoFrame) -> std::io::Result<Option<mp4::MediaConfig>> {
    let (vps, sps, pps) = nal::extract_h265_params(&video.data);
    let (vps, sps, pps) = match (vps, sps, pps) {
        (None, None, None) => return Ok(None),
        (Some(vps), Some(sps), Some(pps)) => (vps, sps, pps),
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "H.265 keyframe has incomplete decoder parameters",
            ));
        }
    };
    if [&vps, &sps, &pps]
        .iter()
        .any(|parameter| u16::try_from(parameter.len()).is_err())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "H.265 parameter set exceeds the 16-bit MP4 wire length",
        ));
    }
    let parameters = retina::codec::h265::parameters_from_vps_sps_pps(
        &vps,
        &sps,
        &pps,
        retina::codec::h26x::Framing::FourByteLength,
    )
    .map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid H.265 parameter sets: {error}"),
        )
    })?;
    let (width, height) = parameters.pixel_dimensions();
    Ok(Some(mp4::MediaConfig::HevcConfig(mp4::HevcConfig {
        width: u16::try_from(width).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "H.265 width exceeds MP4 range",
            )
        })?,
        height: u16::try_from(height).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "H.265 height exceeds MP4 range",
            )
        })?,
        vps,
        sps,
        pps,
        decoder_config: parameters.extra_data().to_vec(),
    })))
}

fn resolve_video_dts(previous_dts: Option<u64>, camera_dts: u64, fallback_duration: u32) -> u64 {
    resolve_video_dts_step(previous_dts, None, camera_dts, fallback_duration).0
}

fn resolve_video_dts_step(
    previous_dts: Option<u64>,
    previous_camera_dts: Option<u64>,
    camera_dts: u64,
    fallback_duration: u32,
) -> (u64, bool) {
    let Some(previous_dts) = previous_dts else {
        return (camera_dts, false);
    };
    if camera_dts > previous_dts {
        return (camera_dts, false);
    }

    // Small duplicate or backward jitter (< 1 s) advances by a fixed 20 ms step so samples remain
    // seekable in MSE while normal timestamps re-sync without compounding stall gaps into drift.
    let step = if previous_dts - camera_dts >= u64::from(VIDEO_TIMESCALE) {
        match previous_camera_dts {
            Some(prev_cam) if camera_dts > prev_cam => camera_dts - prev_cam,
            Some(prev_cam) if prev_cam - camera_dts < u64::from(VIDEO_TIMESCALE) => {
                CLAMPED_DTS_STEP_TICKS
            }
            _ => u64::from(fallback_duration.max(1)),
        }
    } else {
        CLAMPED_DTS_STEP_TICKS
    };
    let clamped = previous_dts.saturating_add(step);
    if tracing::enabled!(tracing::Level::TRACE) {
        tracing::trace!(
            previous_dts,
            camera_dts,
            fallback_duration = step,
            clamped_dts = clamped,
            "clamped non-monotonic video DTS in MP4 muxer"
        );
    }
    (clamped, true)
}

fn resolve_audio_dts(
    timestamp: Option<Duration>,
    origin: Option<Duration>,
    elapsed: Duration,
    timescale: u32,
    next_audio_dts: Option<u64>,
    audio_after_gap: bool,
) -> (Option<u64>, u64) {
    let camera_dts = (timestamp.is_some() || audio_after_gap)
        .then(|| timestamp_ticks_or_fallback(timestamp, origin, elapsed, timescale));
    let dts = match (next_audio_dts, camera_dts) {
        (Some(next), Some(camera)) => next.max(camera),
        (Some(next), None) => next,
        (None, Some(camera)) => camera,
        (None, None) => duration_to_ticks(elapsed, timescale),
    };
    (camera_dts, dts)
}

fn update_active_video_config(
    recording_id: &str,
    active: &mut ActiveWriter,
    video: &VideoFrame,
) -> std::io::Result<()> {
    if video.is_keyframe {
        if active_video_params_match(&active.video_media_config, video) {
            return Ok(());
        }
        if let Some(media_config) = video_media_config(video)? {
            active.video_sample_description_index = active
                .writer
                .add_sample_description(active.video_track, media_config.clone())
                .map_err(mp4_err)?;
            active.video_codec = video.codec;
            active.video_media_config = media_config;
        } else if video.codec != active.video_codec {
            tracing::warn!(
                recording = recording_id,
                frame_codec = ?video.codec,
                active_codec = ?active.video_codec,
                "MP4 muxer video codec changed without decoder parameters"
            );
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "video codec changed without decoder parameters",
            ));
        }
        return Ok(());
    }
    if video.codec != active.video_codec {
        tracing::warn!(
            recording = recording_id,
            frame_codec = ?video.codec,
            active_codec = ?active.video_codec,
            "MP4 muxer video codec changed without keyframe boundary"
        );
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "video codec changed without a keyframe boundary",
        ));
    }
    let has_parameters = match video.codec {
        VideoCodec::H264 => nal::has_h264_parameter_sets(&video.data),
        VideoCodec::H265 => nal::has_h265_parameter_sets(&video.data),
    };
    if has_parameters
        && !active_video_params_match(&active.video_media_config, video)
        && required_video_media_config(video)? != active.video_media_config
    {
        tracing::warn!(
            recording = recording_id,
            codec = ?video.codec,
            "MP4 muxer decoder parameters changed without keyframe boundary"
        );
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "video decoder parameters changed without a keyframe boundary",
        ));
    }
    Ok(())
}

fn active_video_params_match(active_config: &mp4::MediaConfig, video: &VideoFrame) -> bool {
    match (video.codec, active_config) {
        (VideoCodec::H264, mp4::MediaConfig::AvcConfig(cfg)) => {
            let (sps, pps) = nal::extract_h264_sps_pps_slices(&video.data);
            sps == Some(cfg.seq_param_set.as_slice()) && pps == Some(cfg.pic_param_set.as_slice())
        }
        (VideoCodec::H265, mp4::MediaConfig::HevcConfig(cfg)) => {
            let (vps, sps, pps) = nal::extract_h265_param_slices(&video.data);
            vps == Some(cfg.vps.as_slice())
                && sps == Some(cfg.sps.as_slice())
                && pps == Some(cfg.pps.as_slice())
        }
        _ => false,
    }
}

fn log_sample_write_err(
    recording_id: &str,
    kind: &'static str,
    dts: u64,
    duration: u32,
    error: mp4::Error,
) -> std::io::Error {
    let io_err = mp4_err(error);
    tracing::warn!(
        recording = recording_id,
        kind,
        dts,
        duration,
        error = %io_err,
        "MP4 muxer sample write failed"
    );
    io_err
}

fn timestamp_ticks_or_fallback(
    timestamp: Option<Duration>,
    origin: Option<Duration>,
    wall_elapsed: Duration,
    timescale: u32,
) -> u64 {
    let elapsed = timestamp
        .zip(origin)
        .map_or(wall_elapsed, |(timestamp, origin)| {
            timestamp.saturating_sub(origin)
        });
    duration_to_ticks(elapsed, timescale)
}

fn audio_sample_duration(duration: Duration, timescale: u32) -> std::io::Result<u32> {
    u32::try_from(duration_to_ticks(duration, timescale))
        .ok()
        .filter(|duration| *duration > 0)
        .ok_or_else(|| std::io::Error::other("invalid audio frame duration"))
}

fn ticks_to_millis(ticks: u64, timescale: u32) -> u64 {
    let millis = u128::from(ticks).saturating_mul(1_000) / u128::from(timescale);
    u64::try_from(millis).unwrap_or(u64::MAX)
}

fn catalog_err(error: anyhow::Error) -> std::io::Error {
    std::io::Error::other(error.to_string())
}

fn audio_track_config(frames: &[RecordingFrame]) -> Option<RecordingAudioTrack> {
    frames.iter().find_map(|frame| {
        let MediaFrame::Audio(audio) = &frame.frame else {
            return None;
        };
        if audio.codec != AudioCodec::Aac || audio.aac_payload().is_empty() {
            return None;
        }
        if let Some(description) = &audio.raw_aac_config {
            return Some(RecordingAudioTrack {
                timescale: description.freq_index.freq(),
                description: description.clone(),
            });
        }
        let adts = adts::parse_adts(&audio.data);
        let timescale = adts
            .as_ref()
            .map_or(audio.sample_rate, |info| info.sample_rate);
        let chan_conf = adts
            .as_ref()
            .and_then(|info| mp4::ChannelConfig::try_from(info.channels).ok())
            .unwrap_or(mp4::ChannelConfig::Mono);
        Some(RecordingAudioTrack {
            timescale,
            description: mp4::AacConfig {
                bitrate: 64_000,
                profile: mp4::AudioObjectType::AacLowComplexity,
                freq_index: sample_freq_index(timescale),
                chan_conf,
            },
        })
    })
}

fn mp4_err(e: mp4::Error) -> std::io::Error {
    match e {
        mp4::Error::IoError(io_err) => io_err,
        other => std::io::Error::other(other.to_string()),
    }
}

const fn sample_freq_index(rate: u32) -> mp4::SampleFreqIndex {
    match rate {
        96000 => mp4::SampleFreqIndex::Freq96000,
        88200 => mp4::SampleFreqIndex::Freq88200,
        64000 => mp4::SampleFreqIndex::Freq64000,
        48000 => mp4::SampleFreqIndex::Freq48000,
        44100 => mp4::SampleFreqIndex::Freq44100,
        32000 => mp4::SampleFreqIndex::Freq32000,
        24000 => mp4::SampleFreqIndex::Freq24000,
        22050 => mp4::SampleFreqIndex::Freq22050,
        16000 => mp4::SampleFreqIndex::Freq16000,
        12000 => mp4::SampleFreqIndex::Freq12000,
        11025 => mp4::SampleFreqIndex::Freq11025,
        8000 => mp4::SampleFreqIndex::Freq8000,
        7350 => mp4::SampleFreqIndex::Freq7350,
        _ => mp4::SampleFreqIndex::Freq48000,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MediumTermWriter, audio_sample_duration, required_video_media_config, resolve_video_dts,
        resolve_video_dts_step, timestamp_ticks_or_fallback,
    };
    use crate::storage::{
        AudioCodec, AudioFrame, MediaFrame, RecordingCatalog, RecordingFrame, VideoCodec,
        VideoFrame,
    };
    use bytes::Bytes;
    use std::{
        fs::File,
        io::{Read, Seek, SeekFrom},
        time::{Duration, Instant},
    };

    #[test]
    fn raw_rtsp_aac_preserves_the_negotiated_stereo_layout_and_clock() {
        assert_eq!(
            super::sample_freq_index(7_350),
            mp4::SampleFreqIndex::Freq7350
        );
        let frame = RecordingFrame {
            source_rtp: None,
            received_at: Instant::now(),
            timestamp: Some(Duration::ZERO),
            frame: MediaFrame::Audio(AudioFrame {
                codec: AudioCodec::Aac,
                sample_rate: 48_000,
                raw_aac_config: Some(mp4::AacConfig {
                    chan_conf: mp4::ChannelConfig::Stereo,
                    freq_index: mp4::SampleFreqIndex::Freq48000,
                    profile: mp4::AudioObjectType::AacMain,
                    bitrate: 64_000,
                }),
                duration: Duration::from_micros(21_333),
                data: Bytes::from_static(&[0x21, 0x10]),
            }),
        };
        let track = super::audio_track_config(&[frame]).unwrap();
        assert_eq!(track.timescale, 48_000);
        let aac = track.description;
        assert_eq!(aac.profile, mp4::AudioObjectType::AacMain);
        assert_eq!(aac.chan_conf, mp4::ChannelConfig::Stereo);
        assert_eq!(aac.freq_index, mp4::SampleFreqIndex::Freq48000);
    }

    #[test]
    fn raw_rtsp_aac_cannot_change_the_open_sample_description() -> anyhow::Result<()> {
        let dir =
            std::env::temp_dir().join(format!("keeppeek-rtsp-audio-{}", uuid::Uuid::new_v4()));
        let start = Instant::now();
        let mut writer = MediumTermWriter::create(&dir, "camera/main", start, 8192)?;
        let key = |ms| video_frame(start + Duration::from_millis(ms), Duration::from_millis(ms));
        let config = mp4::AacConfig {
            profile: mp4::AudioObjectType::AacMain,
            chan_conf: mp4::ChannelConfig::Stereo,
            freq_index: mp4::SampleFreqIndex::Freq48000,
            bitrate: 64_000,
        };
        let packet = |ms, description, data| RecordingFrame {
            source_rtp: None,
            received_at: start + Duration::from_millis(ms),
            timestamp: Some(Duration::from_millis(ms)),
            frame: MediaFrame::Audio(AudioFrame {
                codec: AudioCodec::Aac,
                sample_rate: 48_000,
                raw_aac_config: Some(description),
                duration: Duration::from_millis(20),
                data: Bytes::from_static(data),
            }),
        };
        // Raw AAC can begin with a sequence that also looks like an ADTS header.
        let first = &[0xff, 0xf1, 0x4c, 0x40, 0, 0, 0, 0xab];
        writer.append_bounded(key(0))?;
        writer.append_bounded(packet(10, config.clone(), first))?;
        writer.append_bounded(key(40))?;
        let mut changed = config.clone();
        changed.chan_conf = mp4::ChannelConfig::Mono;
        assert!(
            !writer
                .append_bounded(packet(50, changed, &[0xaa]))?
                .accepted
        );
        assert!(writer.append_bounded(packet(60, config, &[0xbb]))?.accepted);
        let path = writer.finalize()?;
        let mut file = mp4::read_mp4(File::open(path)?)?;
        let (&id, track) = file
            .tracks()
            .iter()
            .find(|(_, track)| track.track_type().ok() == Some(mp4::TrackType::Audio))
            .unwrap();
        assert_eq!(track.audio_profile()?, mp4::AudioObjectType::AacMain);
        assert_eq!(track.channel_config()?, mp4::ChannelConfig::Stereo);
        assert_eq!(track.sample_count(), 2);
        assert_eq!(file.read_sample(id, 1)?.unwrap().bytes.as_ref(), first);
        assert_eq!(file.read_sample(id, 2)?.unwrap().bytes.as_ref(), [0xbb]);
        drop(file);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn writer_creation_preserves_an_existing_active_path() {
        let root = std::env::temp_dir().join(format!("keeppeek-writer-{}", uuid::Uuid::new_v4()));
        let started_at = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/sub", started_at, 8_192).unwrap();
        std::fs::write(&writer.path, b"unowned interrupted data").unwrap();

        let error = writer
            .init_mp4(&[video_frame(started_at, Duration::ZERO)])
            .err();

        assert!(
            std::fs::read(&writer.path).unwrap() == b"unowned interrupted data",
            "writer creation must preserve all pre-existing bytes"
        );
        assert_eq!(error.unwrap().kind(), std::io::ErrorKind::AlreadyExists);
        assert!(!writer.final_path.exists());
        drop(writer);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_catalog_initialization_leaves_no_legacy_active_segment() -> anyhow::Result<()> {
        let root = std::env::temp_dir().join(format!("keeppeek-writer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&root)?;
        let catalog = RecordingCatalog::open(&root.join("catalog.db"))?;
        let start = Instant::now();
        let mut writer = MediumTermWriter::create_with_catalog(
            &root,
            "camera/main",
            start,
            1,
            catalog.handle(),
        )?;
        catalog.shutdown();
        let path = writer.path.clone();
        assert!(
            writer
                .init_mp4(&[video_frame(start, Duration::ZERO)])
                .is_err()
        );
        assert!(!path.exists());
        assert!(writer.finalize_recording()?.is_none());
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn named_volume_writer_reserves_before_creation_and_publishes_complete_mp4()
    -> anyhow::Result<()> {
        use crate::storage::{
            catalog::locations::{Kind, Object, Reply, Request},
            volumes::{VolumeRole, runtime::tests::fixture},
        };
        let (_root, catalog, manager) = fixture(2 * 1_048_576)?;
        let handle = catalog.handle();
        let id = uuid::Uuid::new_v4().to_string();
        let object = Object {
            kind: Kind::Recording,
            id: id.clone(),
        };
        let reservation = manager
            .reserve(VolumeRole::Active, "camera", &[], object.clone(), 1)?
            .unwrap();
        let path = reservation.path().to_path_buf();
        assert!(!path.exists());
        assert_eq!(
            handle.volume_location(Request::Lookup(object.clone()))?,
            Reply::Location(None)
        );
        let start = Instant::now();
        let mut writer = MediumTermWriter::create_with_reservation(
            reservation,
            id.clone(),
            crate::storage::identity::RecordingStreamIdentity::legacy("camera/main"),
            start,
            8192,
            handle.clone(),
        )?;
        writer.append_one(video_frame(start, Duration::ZERO))?;
        assert!(!path.exists());
        writer.append_one(video_frame(
            start + Duration::from_millis(100),
            Duration::from_millis(100),
        ))?;
        assert_eq!(writer.recording_id(), id);
        let finalized = writer.finalize()?;
        assert_eq!(finalized, path);
        let Reply::Location(Some(location)) = handle.volume_location(Request::Lookup(object))?
        else {
            anyhow::bail!("final recording location missing");
        };
        assert_eq!(location.volume, "primary");
        assert_eq!(location.bytes, std::fs::metadata(&path)?.len());
        let parsed = mp4::read_mp4(File::open(path)?)?;
        assert_eq!(parsed.tracks().len(), 1);
        assert!(parsed.tracks().values().next().unwrap().sample_count() > 0);
        drop(parsed);
        drop(manager);
        catalog.shutdown();
        Ok(())
    }

    pub(super) fn video_frame(received_at: Instant, timestamp: Duration) -> RecordingFrame {
        RecordingFrame {
            source_rtp: None,
            received_at,
            timestamp: Some(timestamp),
            frame: MediaFrame::Video(VideoFrame {
                codec: VideoCodec::H264,
                is_keyframe: true,
                width: 320,
                height: 240,
                data: Bytes::from_static(&[
                    0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68,
                    0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65,
                ]),
            }),
        }
    }

    #[test]
    fn replay_payload_reservations_survive_preparation_and_mp4_sample_storage() {
        use crate::storage::pre_record::PreRecordBuffers;

        let root = std::env::temp_dir().join(format!("keeppeek-replay-{}", uuid::Uuid::new_v4()));
        let start = Instant::now();
        let end = start + Duration::from_millis(100);
        let mut buffers = PreRecordBuffers::new(1024, 1024);
        buffers.configure("camera", "main", Duration::from_secs(2));
        let video_clock = mp4::SourceRtpPacket {
            epoch_id: [5; 16],
            session_id: [9; 16],
            clock_rate: 90_000.try_into().unwrap(),
            timestamp: 4_294_967_313,
        };
        let audio_clock = mp4::SourceRtpPacket {
            clock_rate: 16_000.try_into().unwrap(),
            timestamp: -2,
            ..video_clock
        };
        let mut first = video_frame(start, Duration::ZERO);
        first.source_rtp = Some(crate::storage::segment::RecordingRtpTime::from_packet(
            video_clock,
        ));
        let video_bytes = first.byte_len();
        buffers.push("camera", "main", first, start);
        let audio_data = Bytes::from_static(&[0xff, 0xf1, 0x4c, 0x40, 0, 0, 0, 0xaa]);
        let audio_bytes = audio_data.len();
        buffers.push(
            "camera",
            "main",
            RecordingFrame {
                source_rtp: Some(crate::storage::segment::RecordingRtpTime::from_packet(
                    audio_clock,
                )),
                received_at: start,
                timestamp: Some(Duration::ZERO),
                frame: MediaFrame::Audio(AudioFrame {
                    codec: AudioCodec::Aac,
                    sample_rate: 16000,
                    raw_aac_config: None,
                    duration: Duration::from_millis(20),
                    data: audio_data,
                }),
            },
            start,
        );
        buffers.push(
            "camera",
            "main",
            video_frame(end, Duration::from_millis(100)),
            end,
        );
        let mut replay = buffers.take("camera", "main", end).into_iter();
        let mut writer = MediumTermWriter::create(&root, "camera/main", start, 8192).unwrap();
        writer
            .append_one(replay.next().unwrap().into_frame())
            .unwrap();
        writer
            .append_one(replay.next().unwrap().into_frame())
            .unwrap();
        assert_eq!(buffers.bytes(), video_bytes * 2 + audio_bytes);
        writer.activate_prepared().unwrap();
        assert_eq!(buffers.bytes(), video_bytes * 2 + audio_bytes);
        writer
            .append_one(replay.next().unwrap().into_frame())
            .unwrap();
        assert_eq!(buffers.bytes(), video_bytes);
        let path = writer.finalize().unwrap();
        assert_eq!(buffers.bytes(), 0);
        let parsed = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        assert_eq!(parsed.tracks().len(), 2);
        assert_eq!(
            parsed.source_rtp_time(1, 1).unwrap().unwrap().timestamp,
            video_clock.timestamp
        );
        assert_eq!(parsed.source_rtp_time(1, 2).unwrap(), None);
        assert_eq!(
            parsed.source_rtp_time(2, 1).unwrap().unwrap().timestamp,
            audio_clock.timestamp
        );
        drop(parsed);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn timestamp_free_aac_after_a_gop_gap_preserves_audio_end_and_real_elapsed_time() {
        for (recovered_ms, expected_ms) in [(40, 120), (250, 250)] {
            let root =
                std::env::temp_dir().join(format!("keeppeek-audio-gap-{}", uuid::Uuid::new_v4()));
            let start = Instant::now();
            let mut writer = MediumTermWriter::create(&root, "camera/main", start, 8192).unwrap();
            let audio = |ms| RecordingFrame {
                source_rtp: None,
                received_at: start + Duration::from_millis(ms),
                timestamp: None,
                frame: MediaFrame::Audio(AudioFrame {
                    codec: AudioCodec::Aac,
                    sample_rate: 16000,
                    raw_aac_config: None,
                    duration: Duration::from_millis(110),
                    data: Bytes::from_static(&[0xff, 0xf1, 0x60, 0x40, 0, 0, 0, 0xaa]),
                }),
            };
            writer
                .append_one(video_frame(start, Duration::ZERO))
                .unwrap();
            writer.append_one(audio(10)).unwrap();
            let mut overflow =
                video_frame(start + Duration::from_millis(25), Duration::from_millis(25));
            let MediaFrame::Video(v) = &mut overflow.frame else {
                unreachable!("video fixture")
            };
            v.is_keyframe = false;
            v.data = vec![0; 16 * 1024 * 1024].into();
            assert!(writer.append_one(overflow).is_err());
            writer
                .append_one(video_frame(
                    start + Duration::from_millis(recovered_ms - 1),
                    Duration::ZERO,
                ))
                .unwrap();
            writer.append_one(audio(recovered_ms)).unwrap();
            let path = writer.finalize().unwrap();
            let mut media = mp4::read_mp4(File::open(path).unwrap()).unwrap();
            let (&id, track) = media
                .tracks()
                .iter()
                .find(|(_, t)| t.track_type().unwrap() == mp4::TrackType::Audio)
                .unwrap();
            let scale = u64::from(track.timescale());
            let first = media.read_sample(id, 1).unwrap().unwrap();
            let second = media.read_sample(id, 2).unwrap().unwrap();
            assert!(second.start_time >= first.start_time + u64::from(first.duration));
            assert_eq!(second.start_time * 1000 / scale, expected_ms);
            drop(media);
            std::fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn replay_receive_clock_preserves_audio_gaps_and_independent_track_origins() {
        let root =
            std::env::temp_dir().join(format!("keeppeek-audio-clock-{}", uuid::Uuid::new_v4()));
        let start = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/main", start, 8192).unwrap();
        writer
            .append_received(video_frame(start, Duration::from_secs(10)))
            .unwrap();
        for received_ms in [10, 70] {
            writer
                .append_received(RecordingFrame {
                    source_rtp: None,
                    received_at: start + Duration::from_millis(received_ms),
                    timestamp: Some(Duration::ZERO),
                    frame: MediaFrame::Audio(AudioFrame {
                        codec: AudioCodec::Aac,
                        sample_rate: 16000,
                        raw_aac_config: None,
                        duration: Duration::from_millis(20),
                        data: Bytes::from_static(&[0xff, 0xf1, 0x60, 0x40, 0, 0, 0, 0xaa]),
                    }),
                })
                .unwrap();
        }
        writer
            .append_received(video_frame(
                start + Duration::from_millis(100),
                Duration::from_secs(11),
            ))
            .unwrap();
        let path = writer.finalize().unwrap();
        let mut parsed = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let (&audio_id, track) = parsed
            .tracks()
            .iter()
            .find(|(_, track)| track.track_type().unwrap() == mp4::TrackType::Audio)
            .unwrap();
        let timescale = u64::from(track.timescale());
        let first = parsed.read_sample(audio_id, 1).unwrap().unwrap();
        let second = parsed.read_sample(audio_id, 2).unwrap().unwrap();
        assert_eq!(first.start_time * 1000 / timescale, 10);
        assert_eq!(second.start_time * 1000 / timescale, 70);
        assert_eq!(
            (second.start_time + u64::from(second.duration)) * 1000 / timescale,
            90
        );
        drop(parsed);
        std::fs::remove_dir_all(root).unwrap();
    }

    fn incomplete_video_frame(received_at: Instant, timestamp: Duration) -> RecordingFrame {
        RecordingFrame {
            source_rtp: None,
            received_at,
            timestamp: Some(timestamp),
            frame: MediaFrame::Video(VideoFrame {
                codec: VideoCodec::H264,
                is_keyframe: true,
                width: 320,
                height: 240,
                data: Bytes::from_static(&[0, 0, 0, 1, 0x65]),
            }),
        }
    }

    fn h265_keyframe() -> (Bytes, mp4::Mp4VideoDecoderConfig) {
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata/cc-4k-640x360-h265.mp4");
        let mut input = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
        let (&track_id, track) = input
            .tracks()
            .iter()
            .find(|(_, track)| matches!(track.media_type(), Ok(mp4::MediaType::H265)))
            .unwrap();
        let decoder = track.video_decoder_config().unwrap().unwrap();
        let sample_entry = track
            .trak
            .mdia
            .minf
            .stbl
            .stsd
            .hvc1()
            .or_else(|| track.trak.mdia.minf.stbl.stsd.hev1())
            .unwrap();
        let configuration = sample_entry.hvcc.configuration().unwrap();
        let sample = (1..=track.sample_count())
            .find_map(|sample_id| {
                let sample = input.read_sample(track_id, sample_id).unwrap().unwrap();
                sample.is_sync.then_some(sample.bytes)
            })
            .unwrap();
        let mut frame_data = Vec::new();
        for parameter_set in [
            &configuration.vps[0],
            &configuration.sps[0],
            &configuration.pps[0],
        ] {
            frame_data
                .extend_from_slice(&u32::try_from(parameter_set.len()).unwrap().to_be_bytes());
            frame_data.extend_from_slice(parameter_set);
        }
        frame_data.extend_from_slice(&sample);
        (Bytes::from(frame_data), decoder)
    }

    #[test]
    fn oversized_decoder_parameters_return_an_error_without_panicking() {
        let (keyframe, decoder) = h265_keyframe();
        let length = u32::from_be_bytes(keyframe[..4].try_into().unwrap()) as usize;
        let mut data = 65_536_u32.to_be_bytes().to_vec();
        data.extend_from_slice(&keyframe[4..4 + length]);
        data.resize(4 + 65_536, 0);
        data.extend_from_slice(&keyframe[4 + length..]);
        let video = VideoFrame {
            codec: VideoCodec::H265,
            is_keyframe: true,
            width: u32::from(decoder.width),
            height: u32::from(decoder.height),
            data: data.into(),
        };
        assert_eq!(
            required_video_media_config(&video).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    fn h264_keyframe(name: &str) -> (Bytes, mp4::Mp4VideoDecoderConfig) {
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata")
            .join(name);
        let mut input = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
        let (&track_id, track) = input
            .tracks()
            .iter()
            .find(|(_, track)| matches!(track.media_type(), Ok(mp4::MediaType::H264)))
            .unwrap();
        let decoder = track.video_decoder_config().unwrap().unwrap();
        let config = track.media_config_for_description(1).unwrap();
        let mp4::MediaConfig::AvcConfig(config) = config else {
            panic!("H.264 fixture must expose an AVC configuration");
        };
        let sample = (1..=track.sample_count())
            .find_map(|sample_id| {
                let sample = input.read_sample(track_id, sample_id).unwrap().unwrap();
                sample.is_sync.then_some(sample.bytes)
            })
            .unwrap();
        let mut frame_data = Vec::new();
        for parameter_set in [&config.seq_param_set, &config.pic_param_set] {
            frame_data
                .extend_from_slice(&u32::try_from(parameter_set.len()).unwrap().to_be_bytes());
            frame_data.extend_from_slice(parameter_set);
        }
        frame_data.extend_from_slice(&sample);
        (Bytes::from(frame_data), decoder)
    }

    #[test]
    fn writer_waits_for_complete_decoder_parameters() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-parameters-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/main", started_at, 8 * 1024)
            .expect("create writer");

        writer
            .append_one(incomplete_video_frame(started_at, Duration::ZERO))
            .unwrap();
        let error = writer
            .append_one(video_frame(
                started_at + Duration::from_secs(1),
                Duration::from_secs(1),
            ))
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "h264 keyframe has no decoder parameters");
        assert!(!writer.active_path().exists());

        writer
            .append_one(video_frame(
                started_at + Duration::from_secs(2),
                Duration::from_secs(2),
            ))
            .unwrap();
        writer
            .append_one(video_frame(
                started_at + Duration::from_secs(3),
                Duration::from_secs(3),
            ))
            .unwrap();
        let path = writer.finalize().unwrap();
        assert!(path.is_file());

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_reports_only_committed_video_duration() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-recorded-duration-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/main", started_at, 8 * 1024)
            .expect("create writer");

        assert_eq!(
            writer
                .append_one(video_frame(started_at, Duration::ZERO))
                .unwrap(),
            Duration::ZERO
        );
        let prepared_duration = writer
            .append_one(video_frame(
                started_at + Duration::from_secs(1),
                Duration::from_secs(1),
            ))
            .unwrap();
        assert!(prepared_duration >= Duration::from_secs(1));
        assert!(prepared_duration < Duration::from_millis(1_001));
        assert_eq!(
            writer
                .append_one(video_frame(
                    started_at + Duration::from_secs(2),
                    Duration::from_secs(2),
                ))
                .unwrap(),
            Duration::from_secs(1)
        );

        writer.finalize().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_reuses_active_description_when_a_later_keyframe_omits_parameters() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-repeated-parameters-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/sub", started_at, 8 * 1024)
            .expect("create writer");
        writer
            .append_one(video_frame(started_at, Duration::ZERO))
            .unwrap();
        writer
            .append_one(video_frame(
                started_at + Duration::from_millis(40),
                Duration::from_millis(40),
            ))
            .unwrap();
        writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(80),
                timestamp: Some(Duration::from_millis(80)),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H264,
                    is_keyframe: true,
                    width: 320,
                    height: 240,
                    data: Bytes::from_static(&[0, 0, 0, 1, 0x65]),
                }),
            })
            .unwrap();

        let path = writer.finalize().unwrap();
        let reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let video = reader
            .tracks()
            .values()
            .find(|track| track.track_type().ok() == Some(mp4::TrackType::Video))
            .unwrap();
        assert_eq!(video.sample_description_count(), 1);
        assert_eq!(video.sample_count(), 3);
        assert_eq!(video.sample_description_index(3).unwrap(), 1);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_reuses_active_h265_description_when_a_later_keyframe_omits_parameters() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-repeated-h265-parameters-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let (full_keyframe, decoder) = h265_keyframe();
        let mut position = 0usize;
        for _ in 0..3 {
            let length =
                u32::from_be_bytes(full_keyframe[position..position + 4].try_into().unwrap())
                    as usize;
            position += 4 + length;
        }
        let parameterless_keyframe = full_keyframe.slice(position..);
        let mut writer = MediumTermWriter::create(&root, "camera/main", started_at, 8 * 1024)
            .expect("create writer");
        for offset_ms in [0, 40] {
            writer
                .append_one(RecordingFrame {
                    source_rtp: None,
                    received_at: started_at + Duration::from_millis(offset_ms),
                    timestamp: Some(Duration::from_millis(offset_ms)),
                    frame: MediaFrame::Video(VideoFrame {
                        codec: VideoCodec::H265,
                        is_keyframe: true,
                        width: u32::from(decoder.width),
                        height: u32::from(decoder.height),
                        data: full_keyframe.clone(),
                    }),
                })
                .unwrap();
        }
        writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(80),
                timestamp: Some(Duration::from_millis(80)),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H265,
                    is_keyframe: true,
                    width: u32::from(decoder.width),
                    height: u32::from(decoder.height),
                    data: parameterless_keyframe,
                }),
            })
            .unwrap();

        let path = writer.finalize().unwrap();
        let reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let video = reader
            .tracks()
            .values()
            .find(|track| track.track_type().ok() == Some(mp4::TrackType::Video))
            .unwrap();
        assert_eq!(video.sample_description_count(), 1);
        assert_eq!(video.sample_count(), 3);
        assert_eq!(video.sample_description_index(3).unwrap(), 1);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn append_reports_progress_only_for_frames_it_buffers_or_writes() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("keeppeek-progress-{}", uuid::Uuid::new_v4()));
        let start = Instant::now();
        let mut writer = MediumTermWriter::create(&dir, "camera/main", start, 8192)?;
        let key = |ms| video_frame(start + Duration::from_millis(ms), Duration::from_millis(ms));
        let mut predictive = key(0);
        let MediaFrame::Video(video) = &mut predictive.frame else {
            unreachable!()
        };
        video.is_keyframe = false;
        assert!(!writer.append_bounded(predictive)?.accepted);
        assert!(writer.append_bounded(key(40))?.accepted);
        let audio = |codec, data| RecordingFrame {
            source_rtp: None,
            received_at: start + Duration::from_millis(120),
            timestamp: None,
            frame: MediaFrame::Audio(AudioFrame {
                codec,
                sample_rate: 16_000,
                raw_aac_config: None,
                duration: Duration::from_millis(20),
                data,
            }),
        };
        assert!(
            !writer
                .append_bounded(audio(AudioCodec::G711Alaw, Bytes::from_static(&[1])))?
                .accepted
        );
        assert!(
            !writer
                .append_bounded(audio(AudioCodec::Aac, Bytes::new()))?
                .accepted
        );
        assert!(writer.append_bounded(key(80))?.accepted);
        // The prepared stream had no AAC track. Late audio must not consume its GOP budget.
        let charged = writer.pending_gop_bytes;
        let ignored =
            writer.append_received_bounded(audio(AudioCodec::Aac, Bytes::from_static(&[1])))?;
        assert!(!ignored.accepted && !ignored.keyframe_gap && ignored.recorded_duration.is_zero());
        assert_eq!(writer.pending_gop_bytes, charged);
        let path = writer.finalize()?;
        let reader = mp4::read_mp4(File::open(path)?)?;
        assert_eq!(reader.tracks().values().next().unwrap().sample_count(), 2);
        drop(reader);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn failed_gop_boundary_blocks_predictive_frames_until_a_successful_keyframe()
    -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("keeppeek-boundary-{}", uuid::Uuid::new_v4()));
        let start = Instant::now();
        let mut writer = MediumTermWriter::create(&dir, "camera/main", start, 8192)?;
        let key = |ms| video_frame(start + Duration::from_millis(ms), Duration::from_millis(ms));
        let mut encoded = vec![0; 9 * 1024 * 1024];
        let nalu_size = u32::try_from(encoded.len() - 4)?;
        encoded[..4].copy_from_slice(&nalu_size.to_be_bytes());
        encoded[4] = 0x41;
        let payload = Bytes::from(encoded);
        let predictive = |ms| {
            let mut frame = key(ms);
            let MediaFrame::Video(video) = &mut frame.frame else {
                unreachable!()
            };
            video.is_keyframe = false;
            video.data = payload.clone();
            frame
        };
        writer.append_one(key(0))?;
        writer.append_one(key(40))?;
        writer.append_one(predictive(80))?;
        let accepted = writer.bytes_written();
        for ms in [100, 120] {
            // This gap cannot fit the previous sample's 32-bit MP4 duration. Its 9 MiB
            // predictive frame remains pending after both failed attempts to close the GOP.
            let mut rejected = key(ms);
            rejected.timestamp = Some(Duration::from_secs(100_000));
            assert!(writer.append_one(rejected).is_err());
            assert!(writer.awaiting_recovery_keyframe());
            assert_eq!(writer.append_one(predictive(ms + 1))?, Duration::ZERO);
            assert_eq!(writer.bytes_written(), accepted);
        }
        writer.append_one(key(160))?;
        let path = writer.finalize()?;
        let mut reader = mp4::read_mp4(File::open(path)?)?;
        let (&id, track) = reader.tracks().iter().next().unwrap();
        assert_eq!(track.sample_count(), 4);
        let times = (1..=track.sample_count())
            .map(|sample| reader.read_sample(id, sample).unwrap().unwrap().start_time)
            .collect::<Vec<_>>();
        assert_eq!(times, [0, 3600, 7200, 14400]);
        drop(reader);
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn rejected_boundary_keyframe_keeps_its_preceding_fragment_indexed() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("keeppeek-boundary-{}", uuid::Uuid::new_v4()));
        let catalog = RecordingCatalog::open(&dir.join("recordings.db"))?;
        let handle = catalog.handle();
        let start = Instant::now();
        let mut writer = MediumTermWriter::create_with_catalog(
            &dir,
            "camera/main",
            start,
            8192,
            handle.clone(),
        )?;
        let key = |ms| video_frame(start + Duration::from_millis(ms), Duration::from_millis(ms));
        writer.append_one(key(0))?;
        writer.append_one(key(40))?;
        let mut bad = key(80);
        let MediaFrame::Video(video) = &mut bad.frame else {
            unreachable!()
        };
        video.data = Bytes::from_static(&[0, 0, 0, 8, 0x67, 0x42, 0, 0x1f, 0xe5, 0x88, 0x68, 0x40]);
        assert_eq!(
            writer.append_one(bad).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        writer.append_one(key(120))?;
        let path = writer.finalize()?;
        let fragments = handle.media_fragments_in_range("camera/main", 0, i64::MAX)?;
        assert_eq!(fragments.len(), 3);
        let first = fragments[0].start_ms;
        assert_eq!(
            fragments
                .iter()
                .map(|f| (f.start_ms - first, f.duration_ms))
                .collect::<Vec<_>>(),
            [(0, 40), (40, 40), (120, 80)]
        );
        let reader = mp4::read_mp4(File::open(path)?)?;
        assert_eq!(reader.tracks().values().next().unwrap().sample_count(), 3);
        drop(reader);
        catalog.shutdown();
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn writer_keeps_dts_increasing_across_backward_and_duplicate_camera_timestamps() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-backward-clock-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/sub", started_at, 8 * 1024)
            .expect("create writer");
        for (received_ms, timestamp_ms) in [(0, 0), (40, 40), (80, 20), (120, 20)] {
            writer
                .append_one(video_frame(
                    started_at + Duration::from_millis(received_ms),
                    Duration::from_millis(timestamp_ms),
                ))
                .unwrap();
        }
        let path = writer.finalize().unwrap();
        let mut reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let (&track_id, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.track_type().ok() == Some(mp4::TrackType::Video))
            .unwrap();
        let start_times = (1..=track.sample_count())
            .map(|sample_id| {
                reader
                    .read_sample(track_id, sample_id)
                    .unwrap()
                    .unwrap()
                    .start_time
            })
            .collect::<Vec<_>>();
        assert_eq!(start_times, vec![0, 3_600, 5_400, 7_200]);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_preserves_real_h265_decoder_configuration() {
        let fixture = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata/cc-4k-640x360-h265.mp4");
        let mut input = mp4::read_mp4(File::open(fixture).unwrap()).unwrap();
        let (&track_id, track) = input
            .tracks()
            .iter()
            .find(|(_, track)| matches!(track.media_type(), Ok(mp4::MediaType::H265)))
            .unwrap();
        let expected_decoder = track.video_decoder_config().unwrap().unwrap();
        let sample_entry = track
            .trak
            .mdia
            .minf
            .stbl
            .stsd
            .hev1()
            .or_else(|| track.trak.mdia.minf.stbl.stsd.hvc1())
            .unwrap();
        let configuration = sample_entry.hvcc.configuration().unwrap();
        let sample_count = track.sample_count();
        let mut sample = None;
        for sample_id in 1..=sample_count {
            let candidate = input.read_sample(track_id, sample_id).unwrap().unwrap();
            if candidate.is_sync {
                sample = Some(candidate.bytes);
                break;
            }
        }
        let mut frame_data = Vec::new();
        for parameter_set in [
            &configuration.vps[0],
            &configuration.sps[0],
            &configuration.pps[0],
        ] {
            frame_data
                .extend_from_slice(&u32::try_from(parameter_set.len()).unwrap().to_be_bytes());
            frame_data.extend_from_slice(parameter_set);
        }
        frame_data.extend_from_slice(&sample.unwrap());

        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-h265-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/main", started_at, 8 * 1024)
            .expect("create writer");
        for offset_ms in [0, 1_000] {
            writer
                .append_one(RecordingFrame {
                    source_rtp: None,
                    received_at: started_at + Duration::from_millis(offset_ms),
                    timestamp: Some(Duration::from_millis(offset_ms)),
                    frame: MediaFrame::Video(VideoFrame {
                        codec: VideoCodec::H265,
                        is_keyframe: true,
                        width: expected_decoder.width.into(),
                        height: expected_decoder.height.into(),
                        data: Bytes::from(frame_data.clone()),
                    }),
                })
                .unwrap();
        }
        let output_path = writer.finalize().unwrap();
        let output = mp4::read_mp4(File::open(output_path).unwrap()).unwrap();
        let output_track = output
            .tracks()
            .values()
            .find(|track| matches!(track.media_type(), Ok(mp4::MediaType::H265)))
            .unwrap();
        let decoder = output_track.video_decoder_config().unwrap().unwrap();
        let output_sample_entry = output_track
            .trak
            .mdia
            .minf
            .stbl
            .stsd
            .hev1()
            .or_else(|| output_track.trak.mdia.minf.stbl.stsd.hvc1())
            .unwrap();
        let output_configuration = output_sample_entry.hvcc.configuration().unwrap();
        assert_eq!(
            decoder.codec.strip_prefix("hev1"),
            expected_decoder.codec.strip_prefix("hvc1")
        );
        assert_eq!(decoder.width, expected_decoder.width);
        assert_eq!(decoder.height, expected_decoder.height);
        assert_eq!(decoder.nal_length_size, 4);
        assert_eq!(output_configuration.vps, configuration.vps);
        assert_eq!(output_configuration.sps, configuration.sps);
        assert_eq!(output_configuration.pps, configuration.pps);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_switches_codec_and_resolution_per_gop_without_assuming_frame_rate() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-variable-gop-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let (h265_data, h265_decoder) = h265_keyframe();
        let mut writer = MediumTermWriter::create(&root, "camera/sub", started_at, 8 * 1024)
            .expect("create writer");
        let frames = [
            video_frame(started_at, Duration::ZERO),
            RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(41),
                timestamp: Some(Duration::from_millis(41)),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H265,
                    is_keyframe: true,
                    width: u32::from(h265_decoder.width),
                    height: u32::from(h265_decoder.height),
                    data: h265_data.clone(),
                }),
            },
            RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(97),
                timestamp: Some(Duration::from_millis(97)),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H265,
                    is_keyframe: true,
                    width: u32::from(h265_decoder.width),
                    height: u32::from(h265_decoder.height),
                    data: h265_data,
                }),
            },
            video_frame(
                started_at + Duration::from_millis(130),
                Duration::from_millis(130),
            ),
        ];
        for frame in frames {
            writer.append_one(frame).unwrap();
        }

        let path = writer.finalize().unwrap();
        let mut reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let (&track_id, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| matches!(track.track_type(), Ok(mp4::TrackType::Video)))
            .unwrap();
        assert_eq!(track.sample_description_count(), 2);
        assert_eq!(track.sample_description_index(1).unwrap(), 1);
        assert_eq!(track.sample_description_index(2).unwrap(), 2);
        assert_eq!(track.sample_description_index(3).unwrap(), 2);
        assert_eq!(track.sample_description_index(4).unwrap(), 1);
        assert_eq!(
            track.media_type_for_description(1).unwrap(),
            mp4::MediaType::H264
        );
        assert_eq!(
            track.media_type_for_description(2).unwrap(),
            mp4::MediaType::H265
        );
        assert_eq!(
            track.dimensions_for_description(2).unwrap(),
            (h265_decoder.width, h265_decoder.height)
        );
        assert_eq!(
            reader.read_sample(track_id, 1).unwrap().unwrap().duration,
            3_690
        );
        assert_eq!(
            reader.read_sample(track_id, 2).unwrap().unwrap().duration,
            5_040
        );
        assert_eq!(
            reader.read_sample(track_id, 3).unwrap().unwrap().duration,
            2_970
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_switches_h264_configuration_and_resolution_per_gop() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-h264-reconfiguration-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let (low_data, low_decoder) = h264_keyframe("cc-4k-640x360-h264.mp4");
        let (high_data, high_decoder) = h264_keyframe("cc-4k-3840x2160-h264.mp4");
        let mut writer = MediumTermWriter::create(&root, "camera/sub", started_at, 8 * 1024)
            .expect("create writer");
        for (offset_ms, data, decoder) in [
            (0, low_data.clone(), &low_decoder),
            (40, low_data.clone(), &low_decoder),
            (80, high_data, &high_decoder),
            (120, low_data, &low_decoder),
        ] {
            writer
                .append_one(RecordingFrame {
                    source_rtp: None,
                    received_at: started_at + Duration::from_millis(offset_ms),
                    timestamp: Some(Duration::from_millis(offset_ms)),
                    frame: MediaFrame::Video(VideoFrame {
                        codec: VideoCodec::H264,
                        is_keyframe: true,
                        width: u32::from(decoder.width),
                        height: u32::from(decoder.height),
                        data,
                    }),
                })
                .unwrap();
        }

        let path = writer.finalize().unwrap();
        let reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
        let video = reader
            .tracks()
            .values()
            .find(|track| track.track_type().ok() == Some(mp4::TrackType::Video))
            .unwrap();
        assert_eq!(video.sample_description_count(), 2);
        assert_eq!(video.sample_description_index(1).unwrap(), 1);
        assert_eq!(video.sample_description_index(2).unwrap(), 1);
        assert_eq!(video.sample_description_index(3).unwrap(), 2);
        assert_eq!(video.sample_description_index(4).unwrap(), 1);
        assert_eq!(
            video.dimensions_for_description(1).unwrap(),
            (low_decoder.width, low_decoder.height)
        );
        assert_eq!(
            video.dimensions_for_description(2).unwrap(),
            (high_decoder.width, high_decoder.height)
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_rejects_decoder_parameter_change_on_a_non_keyframe() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-non-keyframe-config-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let (low_data, low_decoder) = h264_keyframe("cc-4k-640x360-h264.mp4");
        let (high_data, high_decoder) = h264_keyframe("cc-4k-3840x2160-h264.mp4");
        let mut writer = MediumTermWriter::create(&root, "camera/sub", started_at, 8 * 1024)
            .expect("create writer");
        for offset_ms in [0, 40] {
            writer
                .append_one(RecordingFrame {
                    source_rtp: None,
                    received_at: started_at + Duration::from_millis(offset_ms),
                    timestamp: Some(Duration::from_millis(offset_ms)),
                    frame: MediaFrame::Video(VideoFrame {
                        codec: VideoCodec::H264,
                        is_keyframe: true,
                        width: u32::from(low_decoder.width),
                        height: u32::from(low_decoder.height),
                        data: low_data.clone(),
                    }),
                })
                .unwrap();
        }
        let error = writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(80),
                timestamp: Some(Duration::from_millis(80)),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H264,
                    is_keyframe: false,
                    width: u32::from(high_decoder.width),
                    height: u32::from(high_decoder.height),
                    data: high_data,
                }),
            })
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "video decoder parameters changed without a keyframe boundary"
        );

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_partial_decoder_parameter_sets() {
        let h264 = VideoFrame {
            codec: VideoCodec::H264,
            is_keyframe: true,
            width: 640,
            height: 360,
            data: Bytes::from_static(&[0, 0, 0, 4, 0x67, 0x42, 0x00, 0x1f]),
        };
        assert_eq!(
            required_video_media_config(&h264).unwrap_err().to_string(),
            "H.264 keyframe has incomplete decoder parameters"
        );
        let h265 = VideoFrame {
            codec: VideoCodec::H265,
            is_keyframe: true,
            width: 1920,
            height: 1080,
            data: Bytes::from_static(&[0, 0, 0, 3, 0x40, 0x01, 0x0c, 0, 0, 0, 3, 0x42, 0x01, 0x01]),
        };
        assert_eq!(
            required_video_media_config(&h265).unwrap_err().to_string(),
            "H.265 keyframe has incomplete decoder parameters"
        );
    }

    #[test]
    fn writer_persists_protocol_audio_timestamp_and_duration() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-audio-{}",
            rand::random::<u64>()
        ));
        let started_at = Instant::now();
        let mut writer = MediumTermWriter::create(&root, "camera/main", started_at, 8 * 1024)
            .expect("create writer");

        writer
            .append_one(video_frame(started_at, Duration::ZERO))
            .unwrap();
        writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(10),
                timestamp: Some(Duration::from_millis(10)),
                frame: MediaFrame::Audio(AudioFrame {
                    codec: AudioCodec::Aac,
                    sample_rate: 48_000,
                    raw_aac_config: None,
                    duration: Duration::from_millis(20),
                    data: vec![0xFF, 0xF1, 0x4C, 0x40, 0, 0, 0, 0xAA].into(),
                }),
            })
            .unwrap();
        writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(80),
                timestamp: None,
                frame: MediaFrame::Audio(AudioFrame {
                    codec: AudioCodec::Aac,
                    sample_rate: 48_000,
                    raw_aac_config: None,
                    duration: Duration::from_millis(20),
                    data: vec![0xFF, 0xF1, 0x4C, 0x40, 0, 0, 0, 0xBB].into(),
                }),
            })
            .unwrap();
        writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(100),
                timestamp: Some(Duration::from_millis(100)),
                frame: MediaFrame::Audio(AudioFrame {
                    codec: AudioCodec::Aac,
                    sample_rate: 48_000,
                    raw_aac_config: None,
                    duration: Duration::from_millis(20),
                    data: vec![0xFF, 0xF1, 0x4C, 0x40, 0, 0, 0, 0xCC].into(),
                }),
            })
            .unwrap();
        writer
            .append_one(video_frame(
                started_at + Duration::from_millis(134),
                Duration::from_millis(134),
            ))
            .unwrap();

        let path = writer.finalize().unwrap();
        let mut reader = mp4::read_mp4(File::open(&path).unwrap()).unwrap();
        let first_audio = reader.read_sample(2, 1).unwrap().unwrap();
        let untimestamped_audio = reader.read_sample(2, 2).unwrap().unwrap();
        let gap_audio = reader.read_sample(2, 3).unwrap().unwrap();

        assert_eq!(first_audio.start_time, 480);
        assert_eq!(first_audio.duration, 960);
        assert_eq!(untimestamped_audio.start_time, 1_440);
        assert_eq!(untimestamped_audio.duration, 3_360);
        assert_eq!(gap_audio.start_time, 4_800);
        assert_eq!(gap_audio.duration, 960);

        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writer_indexes_exact_initialization_and_fragment_ranges() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-medium-term-catalog-{}",
            rand::random::<u64>()
        ));
        let catalog = RecordingCatalog::open(&root.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let started_at = Instant::now();
        let now_ms = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        let mut writer = MediumTermWriter::create_with_catalog(
            &root,
            "camera/main",
            started_at,
            8 * 1024,
            handle.clone(),
        )
        .unwrap();
        for offset_ms in [0, 1_000, 2_000] {
            writer
                .append_one(video_frame(
                    started_at + Duration::from_millis(offset_ms),
                    Duration::from_millis(offset_ms),
                ))
                .unwrap();
        }

        let path = writer.finalize().unwrap();
        let fragments = handle
            .media_fragments_in_range("camera/main", now_ms - 10_000, now_ms + 10_000)
            .unwrap();

        assert_eq!(fragments.len(), 3);
        assert!(
            fragments
                .iter()
                .all(|fragment| fragment.path == path.to_string_lossy())
        );
        assert_eq!(fragments[0].duration_ms, 1_000);
        let mut file = File::open(path).unwrap();
        let mut initialization = vec![0; usize::try_from(fragments[0].init_len).unwrap()];
        file.seek(SeekFrom::Start(fragments[0].init_offset))
            .unwrap();
        file.read_exact(&mut initialization).unwrap();
        assert_eq!(&initialization[4..8], b"ftyp");
        for fragment in &fragments {
            let mut header = [0; 8];
            file.seek(SeekFrom::Start(fragment.byte_offset)).unwrap();
            file.read_exact(&mut header).unwrap();
            assert_eq!(&header[4..8], b"moof");
        }

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn audio_sample_duration_uses_protocol_frame_duration() {
        assert_eq!(
            audio_sample_duration(Duration::from_millis(20), 48_000).unwrap(),
            960
        );
        assert_eq!(
            audio_sample_duration(Duration::from_millis(64), 16_000).unwrap(),
            1_024
        );
    }

    #[test]
    fn non_advancing_camera_clock_uses_the_last_observed_frame_duration() {
        assert_eq!(resolve_video_dts(Some(90_000), 0, 3_000), 93_000);
    }

    #[test]
    fn monotonic_camera_clock_remains_the_segment_clock() {
        assert_eq!(resolve_video_dts(Some(90_000), 93_000, 3_000), 93_000);
    }

    #[test]
    fn missing_camera_timestamp_uses_the_receive_clock() {
        assert_eq!(
            timestamp_ticks_or_fallback(None, None, Duration::from_millis(41), 90_000),
            3_690
        );
    }

    #[test]
    fn timestamp_fallback_saturates_instead_of_overflowing() {
        assert_eq!(resolve_video_dts(Some(u64::MAX - 5), 0, 10), u64::MAX);
    }

    #[test]
    fn network_stall_followed_by_duplicate_dts_self_heals_without_drift() {
        // Reproduce a 200 ms jitter gap followed by duplicate/reordered frames and normal 67 ms frames.
        let mut last_dts = Some(100_000);
        let mut last_camera_dts = Some(100_000);
        let mut last_duration = 6_000u32;

        // 200 ms hiccup arrives (normal monotonic frame, large gap).
        let (dts, clamped) =
            resolve_video_dts_step(last_dts, last_camera_dts, 118_000, last_duration);
        assert!(!clamped);
        assert_eq!(dts, 118_000);
        last_duration = 18_000;
        last_dts = Some(dts);
        last_camera_dts = Some(118_000);

        // Duplicate frame arrives right after the hiccup: must step 20 ms, not +18_000.
        let (dts, clamped) =
            resolve_video_dts_step(last_dts, last_camera_dts, 118_000, last_duration);
        assert!(clamped);
        assert_eq!(dts, 119_800);
        last_dts = Some(dts);

        // Subsequent normal frame immediately re-syncs onto the real camera timestamp.
        let (dts, clamped) =
            resolve_video_dts_step(last_dts, last_camera_dts, 124_000, last_duration);
        assert!(!clamped);
        assert_eq!(dts, 124_000);
    }

    #[test]
    fn camera_clock_reset_advances_at_camera_cadence_without_accelerating() {
        let mut last_dts = Some(500_000);
        let mut last_camera_dts = Some(500_000);
        let fallback_duration = 18_000u32;

        // Camera clock jumps back >= 1s (500_000 -> 0): first frame uses fallback, updates last_camera_dts.
        let (dts, clamped) =
            resolve_video_dts_step(last_dts, last_camera_dts, 0, fallback_duration);
        assert!(clamped);
        assert_eq!(dts, 518_000);
        last_dts = Some(dts);
        last_camera_dts = Some(0);

        // Next reset frames advance by true camera delta (6_000), not inflated fallback (18_000).
        let (dts, clamped) =
            resolve_video_dts_step(last_dts, last_camera_dts, 6_000, fallback_duration);
        assert!(clamped);
        assert_eq!(dts, 524_000);
        last_dts = Some(dts);
        last_camera_dts = Some(6_000);

        let (dts, clamped) =
            resolve_video_dts_step(last_dts, last_camera_dts, 12_000, fallback_duration);
        assert!(clamped);
        assert_eq!(dts, 530_000);
    }

    fn count_insert_spans<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tracing_subscriber::{Layer, layer::Context, prelude::*};

        struct InsertSpans {
            single: Arc<AtomicUsize>,
            batched: Arc<AtomicUsize>,
        }
        impl<S: tracing::Subscriber> Layer<S> for InsertSpans {
            fn on_new_span(
                &self,
                attributes: &tracing::span::Attributes<'_>,
                _: &tracing::span::Id,
                _: Context<'_, S>,
            ) {
                match attributes.metadata().name() {
                    "insert_fragment_with_keyframe" => {
                        self.single.fetch_add(1, Ordering::Relaxed);
                    }
                    "insert_fragments_with_keyframes" => {
                        self.batched.fetch_add(1, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
        }

        let single = Arc::new(AtomicUsize::new(0));
        let batched = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(InsertSpans {
            single: single.clone(),
            batched: batched.clone(),
        });
        let result = tracing::subscriber::with_default(subscriber, f);
        (
            result,
            single.load(Ordering::Relaxed),
            batched.load(Ordering::Relaxed),
        )
    }

    #[test]
    fn append_batch_commits_multi_fragment_batch_in_one_catalog_transaction() -> anyhow::Result<()>
    {
        let dir = std::env::temp_dir().join(format!("keeppeek-batch-ok-{}", uuid::Uuid::new_v4()));
        let catalog = RecordingCatalog::open(&dir.join("recordings.db"))?;
        let handle = catalog.handle();
        let start = Instant::now();
        let mut writer = MediumTermWriter::create_with_catalog(
            &dir,
            "camera/main",
            start,
            8192,
            handle.clone(),
        )?;
        let frames: Vec<_> = [0, 40, 80, 120, 160]
            .into_iter()
            .map(|ms| video_frame(start + Duration::from_millis(ms), Duration::from_millis(ms)))
            .collect();
        let (result, single, batched) = count_insert_spans(|| writer.append_batch(frames));
        result?;
        assert_eq!(single, 0);
        assert_eq!(batched, 1);
        assert_eq!(
            handle
                .media_fragments_in_range("camera/main", 0, i64::MAX)?
                .len(),
            4
        );
        let path = writer.finalize()?;
        assert_eq!(
            handle
                .media_fragments_in_range("camera/main", 0, i64::MAX)?
                .len(),
            5
        );
        assert!(mp4::read_mp4(File::open(path)?).is_ok());
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn append_batch_flushes_preceding_fragments_when_intermediate_frame_fails() -> anyhow::Result<()>
    {
        let dir = std::env::temp_dir().join(format!("keeppeek-batch-err-{}", uuid::Uuid::new_v4()));
        let catalog = RecordingCatalog::open(&dir.join("recordings.db"))?;
        let handle = catalog.handle();
        let start = Instant::now();
        let mut writer = MediumTermWriter::create_with_catalog(
            &dir,
            "camera/main",
            start,
            8192,
            handle.clone(),
        )?;
        let key = |ms| video_frame(start + Duration::from_millis(ms), Duration::from_millis(ms));
        let mut bad = key(120);
        let crate::storage::frame::MediaFrame::Video(video) = &mut bad.frame else {
            unreachable!()
        };
        video.data = Bytes::from_static(&[0, 0, 0, 8, 0x67, 0x42, 0, 0x1f, 0xe5, 0x88, 0x68, 0x40]);
        let frames = vec![key(0), key(40), key(80), bad];
        let (result, single, batched) = count_insert_spans(|| writer.append_batch(frames));
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        assert_eq!(single, 0);
        assert_eq!(batched, 1);
        assert_eq!(
            handle
                .media_fragments_in_range("camera/main", 0, i64::MAX)?
                .len(),
            3
        );
        writer.finalize()?;
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn clamped_video_dts_debug_logging_is_rate_limited() -> anyhow::Result<()> {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use tracing_subscriber::{Layer, layer::Context, prelude::*};

        struct DebugClamps(Arc<AtomicUsize>);
        impl<S: tracing::Subscriber> Layer<S> for DebugClamps {
            fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
                if *event.metadata().level() == tracing::Level::DEBUG {
                    let mut text = String::new();
                    struct Visitor<'a>(&'a mut String);
                    impl tracing::field::Visit for Visitor<'_> {
                        fn record_debug(
                            &mut self,
                            field: &tracing::field::Field,
                            value: &dyn std::fmt::Debug,
                        ) {
                            if field.name() == "message" {
                                self.0.push_str(&format!("{value:?}"));
                            }
                        }
                    }
                    event.record(&mut Visitor(&mut text));
                    if text.contains("clamped non-monotonic video DTS in MP4 muxer") {
                        self.0.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        }

        let dir =
            std::env::temp_dir().join(format!("keeppeek-dts-ratelimit-{}", uuid::Uuid::new_v4()));
        let start = Instant::now();
        let mut writer = MediumTermWriter::create(&dir, "camera/main", start, 8192)?;
        let debug_clamps = Arc::new(AtomicUsize::new(0));
        let subscriber = tracing_subscriber::registry().with(DebugClamps(debug_clamps.clone()));
        tracing::subscriber::with_default(subscriber, || -> std::io::Result<()> {
            writer.append_one(video_frame(start, Duration::from_millis(100)))?;
            for index in 1..20_u64 {
                writer.append_one(video_frame(
                    start + Duration::from_millis(index * 40),
                    Duration::from_millis(100),
                ))?;
            }
            Ok(())
        })?;
        assert_eq!(debug_clamps.load(Ordering::Relaxed), 1);
        writer.finalize()?;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn identical_keyframe_parameters_reuse_sample_description_without_growth() -> anyhow::Result<()>
    {
        let dir =
            std::env::temp_dir().join(format!("keeppeek-sprop-reuse-{}", uuid::Uuid::new_v4()));
        let start = Instant::now();
        let mut writer = MediumTermWriter::create(&dir, "camera/main", start, 8192)?;
        writer.append_one(video_frame(start, Duration::from_millis(0)))?;
        writer.append_one(video_frame(
            start + Duration::from_millis(40),
            Duration::from_millis(40),
        ))?;
        if let super::WriterState::Active(ref active) = writer.state {
            assert_eq!(active.video_sample_description_index, 1);
        } else {
            panic!("writer must be active after keyframes");
        }
        writer.finalize()?;
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
