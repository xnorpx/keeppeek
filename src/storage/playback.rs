use anyhow::{Context, bail};
use std::{
    collections::HashMap,
    fs::File,
    io::{BufRead, BufReader, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::storage::{
    CatalogMediaFragment,
    archive::{VerifiedReader, target::Work},
    catalog::archive_playback::ArchiveRead,
};

#[cfg(test)]
mod audio_decode_tests;
mod audio_timing;
mod envelope;
pub(crate) mod limited_export;
pub(crate) mod recorded;
pub use envelope::ExportMediaBounds;
use envelope::{ExportEnvelope, ObservedBounds};

#[derive(Clone)]
struct PlaybackTrack {
    source_id: u32,
    config: mp4::TrackConfig,
    sample_descriptions: Vec<mp4::MediaConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportArtifact {
    pub aligned_start_ms: i64,
    pub delivered_end_ms: i64,
    pub bytes: u64,
    pub media_bounds: Option<ExportMediaBounds>,
    pub source_bounds: Option<ExportMediaBounds>,
    pub audio_timing: AudioTimingEvidence,
}

#[derive(Clone, Copy)]
pub(crate) struct ExportSources<'a> {
    pub video_fragments: &'a [CatalogMediaFragment],
    pub audio_context: &'a [CatalogMediaFragment],
    pub requested_end_ms: i64,
}

/// Observed container presentation times, without any claim about source-clock or lip synchronization.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioTimingEvidence {
    pub first_video_pts_us: Option<i64>,
    pub first_audio_pts_us: Option<i64>,
    pub audio_present: bool,
    pub clipped_audio_samples: u32,
}

impl AudioTimingEvidence {
    pub fn stored_skew_us(self) -> Option<i64> {
        self.first_audio_pts_us?
            .checked_sub(self.first_video_pts_us?)
    }

    fn observe(
        &mut self,
        sample: &mp4::Mp4Sample,
        track: &PlaybackTrack,
        start: i128,
    ) -> anyhow::Result<()> {
        let pts = (start + i128::from(sample.rendering_offset)) * 1_000_000
            / i128::from(track.config.timescale);
        let pts = i64::try_from(pts).context("container presentation evidence exceeds clock")?;
        let first = if track.config.track_type == mp4::TrackType::Audio {
            self.audio_present = true;
            &mut self.first_audio_pts_us
        } else {
            &mut self.first_video_pts_us
        };
        *first = Some(first.map_or(pts, |previous| previous.min(pts)));
        Ok(())
    }
}

struct ExportRecording {
    recording_started_at_ms: i64,
    path: String,
    archive: Option<ArchiveRead>,
    intervals: Vec<(i64, i64)>,
    audio_intervals: Vec<(i64, i64)>,
    byte_ranges: Vec<(u64, u64)>,
    contextual: bool,
}

struct ExportPlan {
    recordings: Vec<ExportRecording>,
    windows: Vec<(i64, i64)>,
    aligned_start_ms: i64,
    delivered_end_ms: i64,
}

trait ReadSeek: BufRead + Seek {}
impl<T: BufRead + Seek> ReadSeek for T {}

fn open_export_source<'a>(
    recording: &ExportRecording,
    cancelled: &'a impl Fn() -> bool,
) -> anyhow::Result<Box<dyn ReadSeek + 'a>> {
    let Some(archive) = &recording.archive else {
        // ponytail: Buffer MP4 reads so box parsing and read_sample_into avoid per-field syscalls.
        return Ok(Box::new(BufReader::with_capacity(
            mp4::READ_MP4_BUFFER_BYTES,
            File::open(&recording.path)?,
        )));
    };
    let work = Work {
        deadline: Instant::now() + Duration::from_secs(3600),
        cancelled,
    };
    Ok(Box::new(BufReader::with_capacity(
        mp4::READ_MP4_BUFFER_BYTES,
        VerifiedReader::new(archive.clone(), work)?,
    )))
}

fn read_export_mp4<'a>(
    recording: &ExportRecording,
    cancelled: &'a impl Fn() -> bool,
) -> anyhow::Result<mp4::Mp4Reader<Box<dyn ReadSeek + 'a>>> {
    let mut source = open_export_source(recording, cancelled)?;
    let bytes = source.seek(std::io::SeekFrom::End(0))?;
    source.seek(std::io::SeekFrom::Start(0))?;
    Ok(mp4::Mp4Reader::read_header(source, bytes)?)
}

struct ExportSample {
    absolute_ms: i64,
    source_bounds: Option<ExportMediaBounds>,
    track_id: u32,
    track_type: mp4::TrackType,
    timescale: u32,
    description_index: u32,
    sample: mp4::Mp4Sample,
}

struct ExportProgress {
    pending_video: bool,
    last_sample_start: HashMap<u32, u64>,
    bytes_written: u64,
    audio_timing: AudioTimingEvidence,
    pending_audio_end: HashMap<u32, u64>,
    envelope: ExportEnvelope,
    source_bounds: ObservedBounds,
}

impl ExportProgress {
    fn new(aligned_start_ms: i64) -> Self {
        Self {
            pending_video: false,
            last_sample_start: HashMap::new(),
            bytes_written: 0,
            audio_timing: AudioTimingEvidence::default(),
            pending_audio_end: HashMap::new(),
            envelope: ExportEnvelope::new(aligned_start_ms),
            source_bounds: ObservedBounds::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct ExportSelection<'a> {
    maximum_bytes: Option<u64>,
    audio_offset_ms: i32,
    aligned_start_ms: i64,
    windows: &'a [(i64, i64)],
}

struct ExportContext<'a> {
    cancelled: &'a dyn Fn() -> bool,
    report_progress: &'a dyn Fn(u64),
    selection: ExportSelection<'a>,
}

pub fn export_fragment_ranges(
    fragments: &[CatalogMediaFragment],
    requested_end_ms: i64,
    destination: &Path,
    cancelled: impl Fn() -> bool,
) -> anyhow::Result<ExportArtifact> {
    export_fragment_ranges_with_progress(
        fragments,
        requested_end_ms,
        destination,
        cancelled,
        |_| {},
    )
}

pub fn export_fragment_ranges_with_progress(
    fragments: &[CatalogMediaFragment],
    requested_end_ms: i64,
    destination: &Path,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64),
) -> anyhow::Result<ExportArtifact> {
    export_fragment_ranges_with_audio_offset(
        fragments,
        requested_end_ms,
        destination,
        0,
        cancelled,
        progress,
    )
}

pub(crate) fn export_fragment_ranges_with_audio_offset(
    fragments: &[CatalogMediaFragment],
    requested_end_ms: i64,
    destination: &Path,
    audio_offset_ms: i32,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64),
) -> anyhow::Result<ExportArtifact> {
    export_sources_to_file(
        ExportSources {
            video_fragments: fragments,
            audio_context: &[],
            requested_end_ms,
        },
        destination,
        audio_offset_ms,
        cancelled,
        progress,
    )
}

pub(crate) fn export_sources_to_file(
    sources: ExportSources<'_>,
    destination: &Path,
    audio_offset_ms: i32,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64),
) -> anyhow::Result<ExportArtifact> {
    export_sources_to_file_with_limit(
        sources,
        destination,
        audio_offset_ms,
        None,
        cancelled,
        progress,
    )
}

pub(crate) fn export_sources_to_file_with_limit(
    sources: ExportSources<'_>,
    destination: &Path,
    audio_offset_ms: i32,
    maximum: Option<u64>,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64),
) -> anyhow::Result<ExportArtifact> {
    sources
        .video_fragments
        .first()
        .context("export range has no recorded fragments")?;
    let temporary =
        destination.with_extension(format!("mp4.{}.active", uuid::Uuid::new_v4().hyphenated()));
    if let Some(parent) = temporary.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let result = (|| {
        let mut output = BufWriter::new(File::create(&temporary)?);
        let result = limited_export::write(
            sources,
            &mut output,
            audio_offset_ms,
            maximum,
            &cancelled,
            progress,
        );
        // Discard pending buffered bytes on failure instead of retrying writes during drop.
        let (file, _) = output.into_parts();
        drop(file);
        let artifact = result?;
        if cancelled() {
            bail!("export was cancelled");
        }
        std::fs::rename(&temporary, destination)?;
        Ok(artifact)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

pub(crate) fn export_sources_to_writer<W: Write + Seek>(
    sources: ExportSources<'_>,
    output: &mut W,
    audio_offset_ms: i32,
    maximum_bytes: Option<u64>,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64),
) -> anyhow::Result<ExportArtifact> {
    anyhow::ensure!(
        output.stream_position()? == 0,
        "export sink must start at offset zero"
    );
    anyhow::ensure!(
        output.seek(std::io::SeekFrom::End(0))? == 0,
        "export sink must be empty"
    );
    if cancelled() {
        bail!("export was cancelled");
    }
    let plan = export_recordings(sources, audio_offset_ms)?;
    let selection = ExportSelection {
        maximum_bytes,
        aligned_start_ms: plan.aligned_start_ms,
        audio_offset_ms,
        windows: &plan.windows,
    };
    let artifact = write_export_recordings(&plan, selection, output, &cancelled, &progress)?;
    if cancelled() {
        bail!("export was cancelled");
    }
    Ok(artifact)
}

/// Writes to a new empty sink; its owner handles durability, publication, and failed-file cleanup.
#[cfg(test)]
fn export_fragment_ranges_to_writer_with_audio_offset<W: Write + Seek>(
    fragments: &[CatalogMediaFragment],
    requested_end_ms: i64,
    output: &mut W,
    audio_offset_ms: i32,
    cancelled: impl Fn() -> bool,
    progress: impl Fn(u64),
) -> anyhow::Result<ExportArtifact> {
    export_sources_to_writer(
        ExportSources {
            video_fragments: fragments,
            audio_context: &[],
            requested_end_ms,
        },
        output,
        audio_offset_ms,
        None,
        cancelled,
        progress,
    )
}

fn export_recordings(
    sources: ExportSources<'_>,
    audio_offset_ms: i32,
) -> anyhow::Result<ExportPlan> {
    let fragments = sources.video_fragments;
    let requested_end_ms = sources.requested_end_ms;
    let aligned_start_ms = fragments
        .first()
        .context("export range has no recorded fragments")?
        .start_ms;
    let delivered_end_ms = fragments
        .iter()
        .map(|fragment| {
            fragment
                .start_ms
                .saturating_add(i64::try_from(fragment.duration_ms).unwrap_or(i64::MAX))
        })
        .max()
        .unwrap_or(aligned_start_ms)
        .min(requested_end_ms);
    let contextual = audio_offset_ms != 0 && !sources.audio_context.is_empty();
    if contextual {
        validate_contextual_export_periods(sources)?;
    }
    let mut recordings = HashMap::new();
    let mut windows = Vec::new();
    for fragment in fragments {
        let end_ms = fragment
            .start_ms
            .saturating_add(i64::try_from(fragment.duration_ms).unwrap_or(i64::MAX))
            .min(requested_end_ms);
        let recording = export_recording(&mut recordings, fragment, contextual)?;
        recording.intervals.push((fragment.start_ms, end_ms));
        windows.push((fragment.start_ms, end_ms));
        if !contextual {
            recording.audio_intervals.push((fragment.start_ms, end_ms));
        }
    }
    if contextual {
        for fragment in sources.audio_context {
            let end = fragment
                .start_ms
                .checked_add(i64::try_from(fragment.duration_ms)?)
                .context("export audio interval exceeds clock")?;
            export_recording(&mut recordings, fragment, true)?
                .audio_intervals
                .push((fragment.start_ms, end));
        }
    }
    let mut recordings = recordings.into_values().collect::<Vec<_>>();
    sort_export_recordings(&mut recordings, contextual);
    Ok(ExportPlan {
        recordings,
        windows,
        aligned_start_ms,
        delivered_end_ms,
    })
}

fn validate_contextual_export_periods(sources: ExportSources<'_>) -> anyhow::Result<()> {
    anyhow::ensure!(
        sources.video_fragments.len() <= 512 && sources.audio_context.len() <= 512,
        "corrected export exceeds bounded source periods"
    );
    let mut unique = HashMap::new();
    for fragment in sources.video_fragments.iter().chain(sources.audio_context) {
        let key = (fragment.recording_id.as_str(), fragment.sequence);
        if let Some(previous) = unique.get(&key) {
            anyhow::ensure!(
                *previous == fragment,
                "corrected export source period metadata conflicts"
            );
        } else {
            anyhow::ensure!(
                unique.len() < 512,
                "corrected export exceeds bounded unique source periods"
            );
            unique.insert(key, fragment);
        }
    }
    let mut periods = Vec::with_capacity(unique.len());
    for fragment in unique.into_values() {
        anyhow::ensure!(
            fragment.duration_ms > 0,
            "corrected export source period is empty"
        );
        let end = fragment
            .start_ms
            .checked_add(i64::try_from(fragment.duration_ms)?)
            .context("corrected export source period exceeds clock")?;
        periods.push((fragment.start_ms, end));
    }
    periods.sort_unstable();
    // ponytail: Whole-file writes need a packet-level merge to preserve overlapping sources.
    anyhow::ensure!(
        periods.windows(2).all(|pair| pair[0].1 <= pair[1].0),
        "corrected export source periods overlap"
    );
    Ok(())
}

fn export_recording<'a>(
    recordings: &'a mut HashMap<String, ExportRecording>,
    fragment: &CatalogMediaFragment,
    contextual: bool,
) -> anyhow::Result<&'a mut ExportRecording> {
    let recording = recordings
        .entry(fragment.recording_id.clone())
        .or_insert_with(|| ExportRecording {
            recording_started_at_ms: fragment.recording_started_at_ms,
            path: fragment.path.clone(),
            archive: fragment.archive.clone(),
            intervals: Vec::new(),
            audio_intervals: Vec::new(),
            byte_ranges: Vec::new(),
            contextual,
        });
    anyhow::ensure!(
        recording.path == fragment.path
            && recording.archive == fragment.archive
            && recording.recording_started_at_ms == fragment.recording_started_at_ms,
        "export recording location or clock changed"
    );
    let end = fragment
        .byte_offset
        .checked_add(fragment.byte_len)
        .context("export source byte range exceeds file clock")?;
    recording.byte_ranges.push((fragment.byte_offset, end));
    Ok(recording)
}

fn sort_export_recordings(recordings: &mut [ExportRecording], contextual: bool) {
    if contextual {
        recordings.sort_unstable_by(|left, right| {
            let first = |recording: &ExportRecording| {
                recording
                    .intervals
                    .iter()
                    .chain(&recording.audio_intervals)
                    .map(|range| range.0)
                    .min()
            };
            first(left)
                .cmp(&first(right))
                .then(
                    left.recording_started_at_ms
                        .cmp(&right.recording_started_at_ms),
                )
                .then(left.path.cmp(&right.path))
        });
    } else {
        recordings.sort_unstable_by_key(|recording| recording.recording_started_at_ms);
    }
}

fn write_export_recordings<W: Write + Seek>(
    plan: &ExportPlan,
    selection: ExportSelection<'_>,
    output: &mut W,
    cancelled: &impl Fn() -> bool,
    report_progress: &impl Fn(u64),
) -> anyhow::Result<ExportArtifact> {
    let recordings = &plan.recordings;
    let first = recordings
        .iter()
        .find(|recording| !recording.intervals.is_empty())
        .context("export has no video source recordings")?;
    let first_reader = read_export_mp4(first, cancelled)?;
    let reference_tracks = export_tracks(&first_reader)?;
    let selected_track_indexes = selected_export_track_indexes(
        recordings,
        first,
        &first_reader,
        &reference_tracks,
        selection,
        cancelled,
    )?;
    let tracks = selected_track_indexes
        .iter()
        .map(|index| reference_tracks[*index].clone())
        .collect::<Vec<_>>();
    let (config, configs) = export_mp4_configuration(&tracks, selection.audio_offset_ms)?;
    let mut writer =
        mp4::FragmentedMp4Writer::write_start_with_sample_descriptions(output, &config, &configs)?;
    let mut progress = ExportProgress::new(selection.aligned_start_ms);
    let callbacks = ExportContext {
        cancelled,
        report_progress,
        selection,
    };

    let mut first_reader = Some(first_reader);
    for recording in recordings {
        let mut reader = if std::ptr::eq(recording, first) {
            first_reader
                .take()
                .expect("reference source reader has one owner")
        } else {
            read_export_mp4(recording, cancelled)?
        };
        let source_tracks = export_tracks(&reader)?;
        validate_track_layout(&reference_tracks, &source_tracks)?;
        let selected_tracks = selected_track_indexes
            .iter()
            .map(|index| source_tracks[*index].clone())
            .collect::<Vec<_>>();
        write_export_recording_with(
            &mut reader,
            recording,
            &selected_tracks,
            &mut writer,
            &mut progress,
            &callbacks,
            limited_export::read_payload_buffered,
        )?;
    }
    writer.write_end()?;
    progress.envelope.flush();
    let output = writer.into_writer();
    output.flush()?;
    Ok(ExportArtifact {
        aligned_start_ms: plan.aligned_start_ms,
        delivered_end_ms: plan.delivered_end_ms,
        bytes: output.seek(std::io::SeekFrom::End(0))?,
        audio_timing: progress.audio_timing,
        media_bounds: progress.envelope.bounds(),
        source_bounds: progress.source_bounds.bounds(),
    })
}

fn export_mp4_configuration(
    tracks: &[PlaybackTrack],
    audio_offset_ms: i32,
) -> anyhow::Result<(mp4::Mp4Config, Vec<mp4::FragmentedTrackConfig>)> {
    anyhow::ensure!(
        audio_offset_ms == 0
            || tracks
                .iter()
                .any(|track| track.config.track_type == mp4::TrackType::Audio),
        "audio correction requires selected supported audio samples"
    );
    let configs = tracks
        .iter()
        .map(|track| mp4::FragmentedTrackConfig {
            track_type: track.config.track_type,
            timescale: track.config.timescale,
            language: track.config.language.clone(),
            sample_descriptions: track.sample_descriptions.clone(),
        })
        .collect::<Vec<_>>();
    if !configs
        .iter()
        .any(|config| config.track_type == mp4::TrackType::Video)
    {
        bail!("export source has no supported video track");
    }
    let config = mp4::Mp4Config {
        major_brand: "iso6".parse().unwrap(),
        minor_version: 1,
        compatible_brands: vec![
            "iso6".parse().unwrap(),
            "isom".parse().unwrap(),
            "mp41".parse().unwrap(),
        ],
        timescale: 1_000,
    };
    Ok((config, configs))
}

fn selected_export_track_indexes<'a>(
    recordings: &[ExportRecording],
    first: &ExportRecording,
    first_reader: &mp4::Mp4Reader<Box<dyn ReadSeek + 'a>>,
    reference_tracks: &[PlaybackTrack],
    selection: ExportSelection<'_>,
    cancelled: &impl Fn() -> bool,
) -> anyhow::Result<Vec<usize>> {
    let mut selected = vec![false; reference_tracks.len()];
    for recording in recordings {
        let owned_reader;
        let owned_tracks;
        let (reader, tracks) = if std::ptr::eq(recording, first) {
            (first_reader, reference_tracks)
        } else {
            owned_reader = read_export_mp4(recording, cancelled)?;
            owned_tracks = export_tracks(&owned_reader)?;
            validate_track_layout(reference_tracks, &owned_tracks)?;
            (&owned_reader, owned_tracks.as_slice())
        };
        for (index, track) in tracks.iter().enumerate() {
            if !selected[index]
                && track_has_selected_sample(reader, recording, track, selection, cancelled)?
            {
                selected[index] = true;
            }
        }
        if selected.iter().all(|&present| present) {
            break;
        }
    }
    Ok(selected
        .into_iter()
        .enumerate()
        .filter_map(|(index, selected)| selected.then_some(index))
        .collect())
}

fn validate_track_layout(
    reference: &[PlaybackTrack],
    candidate: &[PlaybackTrack],
) -> anyhow::Result<()> {
    if candidate.len() != reference.len()
        || candidate
            .iter()
            .zip(reference)
            .any(|(candidate, reference)| {
                candidate.config.track_type != reference.config.track_type
                    || candidate.config.timescale != reference.config.timescale
                    || candidate.config.language != reference.config.language
            })
    {
        bail!("export crosses an incompatible track layout change");
    }
    Ok(())
}

fn track_has_selected_sample<R: Read + Seek>(
    reader: &mp4::Mp4Reader<R>,
    recording: &ExportRecording,
    track: &PlaybackTrack,
    selection: ExportSelection<'_>,
    cancelled: &impl Fn() -> bool,
) -> anyhow::Result<bool> {
    if export_intervals(recording, track).is_empty() {
        return Ok(false);
    }
    anyhow::ensure!(track.config.timescale > 0, "export track timescale is zero");
    for sample_id in 1..=reader.sample_count(track.source_id)? {
        if cancelled() {
            bail!("export was cancelled");
        }
        let Some(sample) = export_source_header(reader, recording, track, sample_id)? else {
            continue;
        };
        if selected_sample_time(&sample, recording, track)?.is_none() {
            continue;
        }
        if let Some(start) = export_sample_start(
            &sample,
            recording,
            track,
            selection.aligned_start_ms,
            selection.audio_offset_ms,
        )? && export_presentation_selected(&sample, start, track, selection)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn export_tracks<R: Read + Seek>(reader: &mp4::Mp4Reader<R>) -> anyhow::Result<Vec<PlaybackTrack>> {
    let mut tracks = reader
        .tracks()
        .iter()
        .filter_map(|(&source_id, track)| match playback_track(track) {
            Ok(Some(mut playback)) => {
                playback.source_id = source_id;
                Some(Ok(playback))
            }
            Ok(None) => None,
            Err(error) if track.track_type().ok() == Some(mp4::TrackType::Audio) => {
                tracing::warn!(track_id = source_id, %error, "omitting invalid audio track from export");
                None
            }
            Err(error) => Some(Err(error)),
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    tracks.sort_unstable_by_key(|track| track.source_id);
    Ok(tracks)
}

#[cfg(test)]
fn write_export_recording<R: Read + Seek, W: Write + Seek>(
    reader: &mut mp4::Mp4Reader<R>,
    recording: &ExportRecording,
    tracks: &[PlaybackTrack],
    writer: &mut mp4::FragmentedMp4Writer<W>,
    progress: &mut ExportProgress,
    callbacks: &ExportContext<'_>,
) -> anyhow::Result<()> {
    write_export_recording_with(
        reader,
        recording,
        tracks,
        writer,
        progress,
        callbacks,
        limited_export::read_payload,
    )
}

fn write_export_recording_with<R: Read + Seek, W: Write + Seek>(
    reader: &mut mp4::Mp4Reader<R>,
    recording: &ExportRecording,
    tracks: &[PlaybackTrack],
    writer: &mut mp4::FragmentedMp4Writer<W>,
    progress: &mut ExportProgress,
    callbacks: &ExportContext<'_>,
    mut read_sample_payload: impl FnMut(
        &mut mp4::Mp4Reader<R>,
        &mut bytes::BytesMut,
        u32,
        u32,
        Option<u64>,
    ) -> anyhow::Result<bytes::Bytes>,
) -> anyhow::Result<()> {
    let mut samples = Vec::new();
    let mut track_desc_maps: Vec<Vec<Option<u32>>> = tracks
        .iter()
        .map(|track| vec![None; track.sample_descriptions.len()])
        .collect();
    for (index, track) in tracks.iter().enumerate() {
        if export_intervals(recording, track).is_empty() {
            continue;
        }
        let track_id = u32::try_from(index + 1).context("export track index overflowed")?;
        for sample_id in 1..=reader.sample_count(track.source_id)? {
            if (callbacks.cancelled)() {
                bail!("export was cancelled");
            }
            if let Some(sample) = read_export_sample(
                reader, recording, track, sample_id, track_id, progress, callbacks,
            )? {
                samples.push((track.source_id, sample_id, sample));
            }
        }
    }
    samples.sort_unstable_by(|(_, _, left), (_, _, right)| {
        left.absolute_ms.cmp(&right.absolute_ms).then_with(|| {
            let left_rank = u8::from(left.track_type != mp4::TrackType::Video);
            let right_rank = u8::from(right.track_type != mp4::TrackType::Video);
            left_rank.cmp(&right_rank)
        })
    });
    let mut arena = bytes::BytesMut::new();
    for (track_id, sample_id, sample) in samples {
        if (callbacks.cancelled)() {
            bail!("export was cancelled");
        }
        if progress
            .last_sample_start
            .get(&sample.track_id)
            .is_some_and(|previous| sample.sample.start_time <= *previous)
        {
            continue;
        }
        let track_index = usize::try_from(sample.track_id - 1).context("track index underflow")?;
        let source_descriptions = &tracks[track_index].sample_descriptions;
        let desc_map = &mut track_desc_maps[track_index];
        append_export_sample(
            writer,
            sample,
            source_descriptions,
            desc_map,
            progress,
            callbacks,
            |remaining| read_sample_payload(reader, &mut arena, track_id, sample_id, remaining),
        )?;
    }
    Ok(())
}

fn read_export_sample<R: Read + Seek>(
    reader: &mp4::Mp4Reader<R>,
    recording: &ExportRecording,
    track: &PlaybackTrack,
    sample_id: u32,
    track_id: u32,
    progress: &mut ExportProgress,
    context: &ExportContext<'_>,
) -> anyhow::Result<Option<ExportSample>> {
    let Some(mut sample) = export_source_header(reader, recording, track, sample_id)? else {
        return Ok(None);
    };
    let Some(absolute_ms) = selected_sample_time(&sample, recording, track)? else {
        return Ok(None);
    };
    observe_export_sample(progress, &sample, recording, track, context.selection)?;
    let Some(start) = export_sample_start(
        &sample,
        recording,
        track,
        context.selection.aligned_start_ms,
        context.selection.audio_offset_ms,
    )?
    else {
        if track.config.track_type == mp4::TrackType::Audio {
            progress.audio_timing.clipped_audio_samples = progress
                .audio_timing
                .clipped_audio_samples
                .checked_add(1)
                .context("clipped audio sample count overflowed")?;
        }
        return Ok(None);
    };
    if !export_presentation_selected(&sample, start, track, context.selection)? {
        return Ok(None);
    }
    let source_track = reader
        .tracks()
        .get(&track.source_id)
        .context("export source track disappeared")?;
    let description_index = source_track.sample_description_index(sample_id)?;
    let source_bounds = ExportMediaBounds::source_sample(
        recording.recording_started_at_ms,
        source_track.timescale(),
        &sample,
    );
    sample.start_time = start;
    Ok(Some(ExportSample {
        absolute_ms,
        source_bounds,
        track_id,
        track_type: track.config.track_type,
        timescale: track.config.timescale,
        description_index,
        sample,
    }))
}

fn selected_sample_time(
    sample: &mp4::Mp4Sample,
    recording: &ExportRecording,
    track: &PlaybackTrack,
) -> anyhow::Result<Option<i64>> {
    let timescale = i128::from(track.config.timescale);
    anyhow::ensure!(timescale > 0, "export track timescale must be positive");
    let start_ms = i128::from(sample.start_time) * 1_000 / timescale;
    let end_ms = (i128::from(sample.start_time) + i128::from(sample.duration)) * 1_000 / timescale;
    let absolute_ms = i64::try_from(i128::from(recording.recording_started_at_ms) + start_ms)
        .context("export source sample start exceeds the absolute clock")?;
    let absolute_end_ms = i64::try_from(i128::from(recording.recording_started_at_ms) + end_ms)
        .context("export source sample end exceeds the absolute clock")?;
    Ok(export_intervals(recording, track)
        .iter()
        .any(|(start, end)| absolute_ms < *end && absolute_end_ms > *start)
        .then_some(absolute_ms))
}

fn export_intervals<'a>(recording: &'a ExportRecording, track: &PlaybackTrack) -> &'a [(i64, i64)] {
    if track.config.track_type == mp4::TrackType::Audio {
        &recording.audio_intervals
    } else {
        &recording.intervals
    }
}

fn export_source_header<R: Read + Seek>(
    reader: &mp4::Mp4Reader<R>,
    recording: &ExportRecording,
    track: &PlaybackTrack,
    sample_id: u32,
) -> anyhow::Result<Option<mp4::Mp4Sample>> {
    if recording.contextual {
        let location = reader
            .sample_location(track.source_id, sample_id)?
            .context("export sample has no byte location")?;
        let end = location
            .offset
            .checked_add(u64::from(location.size))
            .context("export sample byte extent overflow")?;
        if !recording
            .byte_ranges
            .iter()
            .any(|&(start, limit)| location.offset >= start && end <= limit)
        {
            anyhow::ensure!(
                !recording
                    .byte_ranges
                    .iter()
                    .any(|&(start, limit)| location.offset < limit && end > start),
                "export sample exceeds its indexed fragment"
            );
            return Ok(None);
        }
    }
    let sample = reader
        .tracks()
        .get(&track.source_id)
        .context("export source track disappeared")?
        .sample_header(sample_id)?
        .with_context(|| format!("track {} sample {sample_id} is missing", track.source_id))?;
    anyhow::ensure!(
        !recording.contextual
            || track.config.track_type != mp4::TrackType::Audio
            || sample.rendering_offset == 0,
        "contextual audio correction does not support AAC composition offsets"
    );
    Ok(Some(sample))
}

fn observe_export_sample(
    progress: &mut ExportProgress,
    sample: &mp4::Mp4Sample,
    recording: &ExportRecording,
    track: &PlaybackTrack,
    selection: ExportSelection<'_>,
) -> anyhow::Result<()> {
    let scale = i128::from(track.config.timescale);
    let start = i128::from(recording.recording_started_at_ms)
        + i128::from(sample.start_time) * 1_000 / scale;
    let end = i128::from(recording.recording_started_at_ms)
        + (i128::from(sample.start_time) + i128::from(sample.duration)) * 1_000 / scale;
    if selection
        .windows
        .iter()
        .any(|&(left, right)| start < i128::from(right) && end > i128::from(left))
    {
        progress.audio_timing.observe(
            sample,
            track,
            normalized_sample_start(sample, recording, track, selection.aligned_start_ms),
        )?;
    }
    Ok(())
}

fn export_presentation_selected(
    sample: &mp4::Mp4Sample,
    mapped_start: u64,
    track: &PlaybackTrack,
    selection: ExportSelection<'_>,
) -> anyhow::Result<bool> {
    if track.config.track_type != mp4::TrackType::Audio || selection.audio_offset_ms == 0 {
        return Ok(true);
    }
    let pts = (i128::from(mapped_start) + i128::from(sample.rendering_offset))
        .checked_mul(1_000)
        .context("corrected export PTS overflow")?;
    let scale = i128::from(track.config.timescale);
    Ok(selection.windows.iter().any(|&(start, end)| {
        let left = (i128::from(start) - i128::from(selection.aligned_start_ms)) * scale;
        let right = (i128::from(end) - i128::from(selection.aligned_start_ms)) * scale;
        pts >= left && pts < right
    }))
}

fn export_sample_start(
    sample: &mp4::Mp4Sample,
    recording: &ExportRecording,
    track: &PlaybackTrack,
    aligned_start_ms: i64,
    audio_offset_ms: i32,
) -> anyhow::Result<Option<u64>> {
    let normalized_start = normalized_sample_start(sample, recording, track, aligned_start_ms);
    if track.config.track_type == mp4::TrackType::Audio && audio_offset_ms != 0 {
        let Some(start) = audio_timing::audio_start(
            normalized_start,
            sample.rendering_offset,
            audio_offset_ms,
            track.config.timescale,
        )?
        else {
            return Ok(None);
        };
        start
            .checked_add(u64::from(sample.duration))
            .context("corrected audio decode end exceeds track clock")?;
        u64::try_from(
            i128::from(start) + i128::from(sample.rendering_offset) + i128::from(sample.duration),
        )
        .context("corrected audio presentation end exceeds track clock")?;
        return Ok(Some(start));
    }
    match u64::try_from(normalized_start) {
        Ok(start) => Ok(Some(start)),
        Err(_) if track.config.track_type == mp4::TrackType::Audio => Ok(None),
        Err(_) => bail!("export video sample timestamp precedes aligned start"),
    }
}

fn normalized_sample_start(
    sample: &mp4::Mp4Sample,
    recording: &ExportRecording,
    track: &PlaybackTrack,
    aligned_start_ms: i64,
) -> i128 {
    let origin_ms = i128::from(recording.recording_started_at_ms) - i128::from(aligned_start_ms);
    origin_ms * i128::from(track.config.timescale) / 1_000 + i128::from(sample.start_time)
}

fn append_export_sample<W: Write + Seek>(
    writer: &mut mp4::FragmentedMp4Writer<W>,
    mut sample: ExportSample,
    source_descriptions: &[mp4::MediaConfig],
    desc_map: &mut [Option<u32>],
    progress: &mut ExportProgress,
    callbacks: &ExportContext<'_>,
    read_payload: impl FnOnce(Option<u64>) -> anyhow::Result<bytes::Bytes>,
) -> anyhow::Result<()> {
    if (callbacks.cancelled)() {
        bail!("export was cancelled");
    }
    if sample.track_type == mp4::TrackType::Video && sample.sample.is_sync {
        if progress.pending_video {
            writer.flush_fragment()?;
            progress.pending_audio_end.clear();
            progress.envelope.flush();
        }
        progress.pending_video = true;
    }
    let audio_end =
        corrected_export_audio_end(&sample, progress, callbacks.selection.audio_offset_ms)?;
    if callbacks.selection.audio_offset_ms == 0 {
        progress.source_bounds.include(sample.source_bounds);
    }
    let slot = sample
        .description_index
        .checked_sub(1)
        .and_then(|idx| usize::try_from(idx).ok())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "export sample description index {} out of range",
                sample.description_index
            )
        })?;
    let description_index = match desc_map.get(slot).copied().flatten() {
        Some(mapped) => mapped,
        None => {
            let desc = source_descriptions.get(slot).ok_or_else(|| {
                anyhow::anyhow!(
                    "export sample description index {} out of range",
                    sample.description_index
                )
            })?;
            let mapped = writer.add_sample_description(sample.track_id, desc.clone())?;
            desc_map[slot] = Some(mapped);
            mapped
        }
    };
    let remaining = if let Some(maximum) = callbacks.selection.maximum_bytes {
        let committed =
            writer.projected_end_before_payload(sample.track_id, sample.sample.rendering_offset)?;
        Some(
            maximum
                .checked_sub(committed)
                .context("export exceeds the guest preparation byte limit")?,
        )
    } else {
        None
    };
    sample.sample.bytes = read_payload(remaining)?;
    progress
        .last_sample_start
        .insert(sample.track_id, sample.sample.start_time);
    let sample_bytes = u64::try_from(sample.sample.bytes.len()).unwrap_or(u64::MAX);
    progress
        .envelope
        .sample(sample.track_id, sample.timescale, &sample.sample);
    writer.write_sample_with_description(sample.track_id, description_index, sample.sample)?;
    if let Some(end) = audio_end {
        progress.pending_audio_end.insert(sample.track_id, end);
    }
    progress.bytes_written = progress.bytes_written.saturating_add(sample_bytes);
    (callbacks.report_progress)(progress.bytes_written);
    Ok(())
}

fn corrected_export_audio_end(
    sample: &ExportSample,
    progress: &ExportProgress,
    audio_offset_ms: i32,
) -> anyhow::Result<Option<u64>> {
    if audio_offset_ms == 0 || sample.track_type != mp4::TrackType::Audio {
        return Ok(None);
    }
    anyhow::ensure!(
        progress
            .pending_audio_end
            .get(&sample.track_id)
            .is_none_or(|&end| end == sample.sample.start_time),
        "corrected export audio has a gap or overlap inside a fragment"
    );
    Ok(Some(
        sample
            .sample
            .start_time
            .checked_add(u64::from(sample.sample.duration))
            .context("corrected export audio end overflow")?,
    ))
}

pub fn browser_compatible_recording(source: &Path) -> anyhow::Result<PathBuf> {
    let cached = source.with_extension("mp4.browser");
    if cached.is_file() {
        return Ok(cached);
    }

    let temporary = source.with_extension(format!("mp4.browser.{}.active", rand::random::<u64>()));
    let result = remux_recording(source, &temporary).and_then(|()| {
        if cached.exists() {
            std::fs::remove_file(&temporary)?;
        } else {
            std::fs::rename(&temporary, &cached)?;
        }
        Ok(cached.clone())
    });
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

fn remux_recording(source: &Path, destination: &Path) -> anyhow::Result<()> {
    let mut reader = mp4::read_mp4(File::open(source)?)?;
    let mut tracks = reader
        .tracks()
        .iter()
        .filter_map(|(&source_id, track)| match playback_track(track) {
            Ok(Some(mut playback)) => {
                playback.source_id = source_id;
                Some(Ok(playback))
            }
            Ok(None) => None,
            Err(error) if track.track_type().ok() == Some(mp4::TrackType::Audio) => {
                tracing::warn!(path = %source.display(), track_id = source_id, %error, "omitting invalid audio track from browser compatibility recording");
                None
            }
            Err(error) => Some(Err(error)),
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    tracks.sort_unstable_by_key(|track| track.source_id);
    if !tracks
        .iter()
        .any(|track| track.config.track_type == mp4::TrackType::Video)
    {
        bail!("recording has no supported video track");
    }

    let config = mp4::Mp4Config {
        major_brand: "iso6".parse().unwrap(),
        minor_version: 1,
        compatible_brands: vec![
            "iso6".parse().unwrap(),
            "isom".parse().unwrap(),
            "mp41".parse().unwrap(),
        ],
        timescale: 1_000,
    };
    let output = BufWriter::with_capacity(64 * 1024, File::create(destination)?);
    let track_configs = tracks
        .iter()
        .map(|track| mp4::FragmentedTrackConfig {
            track_type: track.config.track_type,
            timescale: track.config.timescale,
            language: track.config.language.clone(),
            sample_descriptions: track.sample_descriptions.clone(),
        })
        .collect::<Vec<_>>();
    let mut writer = mp4::FragmentedMp4Writer::write_start_with_sample_descriptions(
        output,
        &config,
        &track_configs,
    )?;
    // Sort compact sample headers first, then stream payloads one-by-one so remux memory stays O(1 GOP).
    let schedule = collect_compatibility_schedule(&reader, &tracks)?;
    let mut pending_video = false;
    let mut arena = bytes::BytesMut::new();
    for entry in schedule {
        if entry.track_type == mp4::TrackType::Video && entry.is_sync {
            if pending_video {
                writer.flush_fragment()?;
            }
            pending_video = true;
        }
        let sample = reader
            .read_sample_into(entry.source_track_id, entry.sample_id, &mut arena)?
            .with_context(|| {
                format!(
                    "track {} sample {} is missing",
                    entry.source_track_id, entry.sample_id
                )
            })?;
        writer.write_sample_with_description(
            entry.output_track_id,
            entry.description_index,
            sample,
        )?;
    }
    writer.write_end()?;
    let mut output = writer.into_writer();
    output.flush()?;
    Ok(())
}

struct CompatibilitySampleRef {
    absolute_ms: i64,
    track_type: mp4::TrackType,
    source_track_id: u32,
    output_track_id: u32,
    sample_id: u32,
    description_index: u32,
    is_sync: bool,
}

fn collect_compatibility_schedule<R: Read + Seek>(
    reader: &mp4::Mp4Reader<R>,
    tracks: &[PlaybackTrack],
) -> anyhow::Result<Vec<CompatibilitySampleRef>> {
    let total_samples: usize = tracks
        .iter()
        .map(|track| reader.sample_count(track.source_id).unwrap_or(0) as usize)
        .sum();
    let mut schedule = Vec::with_capacity(total_samples);
    for (output_index, track) in tracks.iter().enumerate() {
        let source_track = reader
            .tracks()
            .get(&track.source_id)
            .context("compatibility source track disappeared")?;
        let output_track_id = u32::try_from(output_index + 1).unwrap_or(u32::MAX);
        let sample_count = source_track.sample_count();
        for sample_id in 1..=sample_count {
            let header = source_track.sample_header(sample_id)?.with_context(|| {
                format!("track {} sample {sample_id} is missing", track.source_id)
            })?;
            let description_index = source_track.sample_description_index(sample_id)?;
            schedule.push(CompatibilitySampleRef {
                absolute_ms: i64::try_from(
                    header.start_time.saturating_mul(1_000) / u64::from(track.config.timescale),
                )
                .unwrap_or(i64::MAX),
                track_type: track.config.track_type,
                source_track_id: track.source_id,
                output_track_id,
                sample_id,
                description_index,
                is_sync: header.is_sync,
            });
        }
    }
    schedule.sort_unstable_by(|left, right| {
        left.absolute_ms.cmp(&right.absolute_ms).then_with(|| {
            let left_rank = u8::from(left.track_type != mp4::TrackType::Video);
            let right_rank = u8::from(right.track_type != mp4::TrackType::Video);
            left_rank.cmp(&right_rank)
        })
    });
    Ok(schedule)
}

fn playback_track_config(track: &mp4::Mp4Track) -> anyhow::Result<Option<mp4::TrackConfig>> {
    let media_conf = match track.media_config_for_description(1)? {
        mp4::MediaConfig::AvcConfig(config) => mp4::MediaConfig::AvcConfig(config),
        mp4::MediaConfig::HevcConfig(config) => mp4::MediaConfig::HevcConfig(config),
        mp4::MediaConfig::AacConfig(mut config) => {
            config.bitrate = config.bitrate.max(64_000);
            return Ok(Some(mp4::TrackConfig {
                track_type: mp4::TrackType::Audio,
                timescale: config.freq_index.freq(),
                language: track.language().to_owned(),
                media_conf: mp4::MediaConfig::AacConfig(config),
            }));
        }
        mp4::MediaConfig::Vp9Config(_) | mp4::MediaConfig::TtxtConfig(_) => return Ok(None),
    };
    Ok(Some(mp4::TrackConfig {
        track_type: mp4::TrackType::Video,
        timescale: track.timescale(),
        language: track.language().to_owned(),
        media_conf,
    }))
}

fn playback_track(track: &mp4::Mp4Track) -> anyhow::Result<Option<PlaybackTrack>> {
    let Some(config) = playback_track_config(track)? else {
        return Ok(None);
    };
    let sample_descriptions = (1..=track.sample_description_count())
        .map(|index| track.media_config_for_description(u32::try_from(index).unwrap_or(u32::MAX)))
        .collect::<mp4::Result<Vec<_>>>()?;
    Ok(Some(PlaybackTrack {
        source_id: track.track_id(),
        config,
        sample_descriptions,
    }))
}

#[cfg(test)]
mod audio_sync_tests;

#[cfg(test)]
mod tests {
    use super::*;

    use crate::storage::{
        AudioCodec, AudioFrame, MediaFrame, RecordingCatalog, RecordingFrame, VideoCodec,
        VideoFrame, medium_term::MediumTermWriter,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn compatibility_remux_repairs_audio_timescale_and_is_cached() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-playback-remux-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("recording.mp4");
        write_malformed_recording(&source);

        let cached = browser_compatible_recording(&source).unwrap();
        let size = cached.metadata().unwrap().len();
        assert_eq!(browser_compatible_recording(&source).unwrap(), cached);
        assert_eq!(cached.metadata().unwrap().len(), size);

        let reader = mp4::read_mp4(File::open(&cached).unwrap()).unwrap();
        let video = reader
            .tracks()
            .values()
            .find(|track| track.track_type().unwrap() == mp4::TrackType::Video)
            .unwrap();
        let audio = reader
            .tracks()
            .values()
            .find(|track| track.track_type().unwrap() == mp4::TrackType::Audio)
            .unwrap();
        assert_eq!(video.duration(), std::time::Duration::from_secs(1));
        assert_eq!(audio.timescale(), 16_000);
        assert_eq!(audio.duration(), std::time::Duration::from_millis(64));
        assert_eq!(reader.duration(), std::time::Duration::from_secs(1));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn export_preserves_timestamp_gap_between_indexed_recordings() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-export-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let now = Instant::now();
        write_export_source(&directory, now - Duration::from_secs(10), handle.clone());
        write_export_source(&directory, now - Duration::from_secs(5), handle.clone());
        let fragments = handle
            .media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)
            .unwrap();
        assert_eq!(fragments.len(), 4);
        let end_ms = fragments
            .last()
            .map(|fragment| {
                fragment
                    .start_ms
                    .saturating_add(i64::try_from(fragment.duration_ms).unwrap())
            })
            .unwrap();
        let destination = directory.join("export.mp4");

        let artifact = export_fragment_ranges(&fragments, end_ms, &destination, || false).unwrap();

        assert_eq!(artifact.aligned_start_ms, fragments[0].start_ms);
        assert_eq!(artifact.delivered_end_ms, end_ms);
        assert_eq!(artifact.bytes, destination.metadata().unwrap().len());
        let mut reader = mp4::read_mp4(File::open(&destination).unwrap()).unwrap();
        let (&track_id, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.track_type().unwrap() == mp4::TrackType::Video)
            .unwrap();
        let timescale = track.timescale();
        let count = reader.sample_count(track_id).unwrap();
        let start_times = (1..=count)
            .map(|sample_id| {
                reader
                    .read_sample(track_id, sample_id)
                    .unwrap()
                    .unwrap()
                    .start_time
                    * 1_000
                    / u64::from(timescale)
            })
            .collect::<Vec<_>>();
        assert_eq!(start_times.len(), 4);
        assert!(start_times[2].saturating_sub(start_times[1]) >= 3_000);

        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn export_to_an_owned_writer_matches_file_output_and_honors_cancellation() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-export-writer-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        write_export_source(&directory, Instant::now(), handle.clone());
        let fragments = handle
            .media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)
            .unwrap();
        let last = fragments.last().unwrap();
        let end_ms = last.start_ms + i64::try_from(last.duration_ms).unwrap();
        let path = directory.join("expected.mp4");
        let expected = export_fragment_ranges(&fragments, end_ms, &path, || false).unwrap();
        let mut output = std::io::Cursor::new(Vec::new());
        let actual = export_fragment_ranges_to_writer_with_audio_offset(
            &fragments,
            end_ms,
            &mut output,
            0,
            || false,
            |_| {},
        )
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(output.get_ref(), &std::fs::read(path).unwrap());
        output.set_position(0);
        let reader = mp4::Mp4Reader::read_header(output, actual.bytes).unwrap();
        assert!(
            reader
                .tracks()
                .values()
                .any(|track| track.sample_count() > 0)
        );
        let mut cancelled = std::io::Cursor::new(Vec::new());
        assert!(
            export_fragment_ranges_to_writer_with_audio_offset(
                &fragments,
                end_ms,
                &mut cancelled,
                0,
                || true,
                |_| {}
            )
            .is_err()
        );
        assert!(cancelled.into_inner().is_empty());
        let mut nonempty = std::io::Cursor::new(vec![1, 2, 3]);
        assert!(
            export_fragment_ranges_to_writer_with_audio_offset(
                &fragments,
                end_ms,
                &mut nonempty,
                0,
                || false,
                |_| {}
            )
            .is_err()
        );
        assert_eq!(nonempty.into_inner(), vec![1, 2, 3]);
        let mut displaced = std::io::Cursor::new(Vec::new());
        displaced.set_position(1);
        assert!(
            export_fragment_ranges_to_writer_with_audio_offset(
                &fragments,
                end_ms,
                &mut displaced,
                0,
                || false,
                |_| {}
            )
            .is_err()
        );
        assert!(displaced.into_inner().is_empty());
        let mut failing = ExportFlushFailure {
            bytes: std::io::Cursor::new(Vec::new()),
            fail_at: expected.bytes,
        };
        assert!(
            export_fragment_ranges_to_writer_with_audio_offset(
                &fragments,
                end_ms,
                &mut failing,
                0,
                || false,
                |_| {}
            )
            .is_err()
        );
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    struct ExportFlushFailure {
        bytes: std::io::Cursor<Vec<u8>>,
        fail_at: u64,
    }

    #[test]
    fn export_to_reserved_file_reserves_growth_and_refuses_capacity_failure() -> anyhow::Result<()>
    {
        use crate::storage::{
            catalog::locations::{Kind, Object, Reply, Request},
            volumes::{VolumeRole, runtime::tests::fixture},
        };
        for capacity in [64, 1_048_576] {
            let (directory, catalog, manager) = fixture(capacity)?;
            let handle = catalog.handle();
            write_export_source(&directory, Instant::now(), handle.clone());
            let fragments =
                handle.media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)?;
            let last = fragments.last().unwrap();
            let end_ms = last.start_ms + i64::try_from(last.duration_ms)?;
            let object = Object {
                kind: Kind::Export,
                id: uuid::Uuid::new_v4().to_string(),
            };
            let reservation = manager
                .reserve(VolumeRole::Export, "front-door", &[], object.clone(), 8)?
                .unwrap();
            let path = reservation.path().to_path_buf();
            let mut writer = reservation.open()?;
            let result = export_fragment_ranges_to_writer_with_audio_offset(
                &fragments,
                end_ms,
                &mut writer,
                0,
                || false,
                |_| {},
            );
            if capacity == 64 {
                assert!(result.is_err());
                assert!(writer.evidence().is_err());
                assert_eq!(
                    handle.volume_location(Request::Lookup(object))?,
                    Reply::Location(None)
                );
            } else {
                let artifact = result?;
                let evidence = writer.evidence()?;
                assert_eq!(evidence.bytes, artifact.bytes);
                writer.publish(evidence)?;
                assert!(matches!(
                    handle.volume_location(Request::Lookup(object))?,
                    Reply::Location(Some(_))
                ));
                let reader = mp4::read_mp4(File::open(&path)?)?;
                assert!(
                    reader
                        .tracks()
                        .values()
                        .any(|track| track.sample_count() > 0)
                );
            }
            drop(writer);
            drop(manager);
            drop(handle);
            catalog.shutdown();
            std::fs::remove_dir_all(directory)?;
        }
        Ok(())
    }

    impl Write for ExportFlushFailure {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.bytes.write(bytes)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            if self.bytes.get_ref().len() as u64 >= self.fail_at {
                return Err(std::io::Error::other("injected final export flush failure"));
            }
            Ok(())
        }
    }

    impl Seek for ExportFlushFailure {
        fn seek(&mut self, position: std::io::SeekFrom) -> std::io::Result<u64> {
            self.bytes.seek(position)
        }
    }

    #[test]
    fn export_preserves_mixed_codec_gop_descriptions() {
        fn fixture(name: &str, media_type: mp4::MediaType) -> (mp4::MediaConfig, mp4::Mp4Sample) {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("crates/test-camera/testdata")
                .join(name);
            let mut reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
            let (&track_id, track) = reader
                .tracks()
                .iter()
                .find(|(_, track)| track.media_type().ok() == Some(media_type))
                .unwrap();
            let config = track.media_config_for_description(1).unwrap();
            let mut sample = (1..=track.sample_count())
                .find_map(|sample_id| {
                    let sample = reader.read_sample(track_id, sample_id).unwrap().unwrap();
                    sample.is_sync.then_some(sample)
                })
                .unwrap();
            sample.start_time = 0;
            sample.duration = 90_000;
            (config, sample)
        }

        let directory = std::env::temp_dir().join(format!(
            "keeppeek-export-mixed-codec-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("source.mp4");
        let (h264, h264_sample) = fixture("cc-4k-640x360-h264.mp4", mp4::MediaType::H264);
        let (h265, mut h265_sample) = fixture("cc-4k-640x360-h265.mp4", mp4::MediaType::H265);
        h265_sample.start_time = 90_000;
        let config = mp4::Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
            timescale: 1_000,
        };
        let track = mp4::FragmentedTrackConfig {
            track_type: mp4::TrackType::Video,
            timescale: 90_000,
            language: "und".to_owned(),
            sample_descriptions: vec![h264, h265],
        };
        let mut writer = mp4::FragmentedMp4Writer::write_start_with_sample_descriptions(
            File::create(&source).unwrap(),
            &config,
            &[track],
        )
        .unwrap();
        let initialization = writer.initialization();
        writer
            .write_sample_with_description(1, 1, h264_sample)
            .unwrap();
        let first = writer.flush_fragment().unwrap().unwrap();
        writer
            .write_sample_with_description(1, 2, h265_sample)
            .unwrap();
        let second = writer.write_end().unwrap().unwrap();
        drop(writer);
        let fragments = [
            CatalogMediaFragment {
                recording_id: "mixed".to_owned(),
                recording_started_at_ms: 0,
                path: source.to_string_lossy().into_owned(),
                init_offset: initialization.offset,
                init_len: initialization.size,
                sequence: 1,
                start_ms: 0,
                duration_ms: 1_000,
                byte_offset: first.range.offset,
                byte_len: first.range.size,
                archive: None,
            },
            CatalogMediaFragment {
                recording_id: "mixed".to_owned(),
                recording_started_at_ms: 0,
                path: source.to_string_lossy().into_owned(),
                init_offset: initialization.offset,
                init_len: initialization.size,
                sequence: 2,
                start_ms: 1_000,
                duration_ms: 1_000,
                byte_offset: second.range.offset,
                byte_len: second.range.size,
                archive: None,
            },
        ];
        let destination = directory.join("export.mp4");
        export_fragment_ranges(&fragments, 2_000, &destination, || false).unwrap();

        let reader = mp4::read_mp4(File::open(destination).unwrap()).unwrap();
        let track = reader
            .tracks()
            .values()
            .find(|track| track.track_type().ok() == Some(mp4::TrackType::Video))
            .unwrap();
        assert_eq!(track.sample_description_count(), 2);
        assert_eq!(track.sample_description_index(1).unwrap(), 1);
        assert_eq!(track.sample_description_index(2).unwrap(), 2);
        assert_eq!(
            track.media_type_for_description(1).unwrap(),
            mp4::MediaType::H264
        );
        assert_eq!(
            track.media_type_for_description(2).unwrap(),
            mp4::MediaType::H265
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn export_registers_codec_changes_across_recording_files() {
        fn fixture(name: &str, media_type: mp4::MediaType) -> (mp4::MediaConfig, mp4::Mp4Sample) {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("crates/test-camera/testdata")
                .join(name);
            let mut reader = mp4::read_mp4(File::open(path).unwrap()).unwrap();
            let (&track_id, track) = reader
                .tracks()
                .iter()
                .find(|(_, track)| track.media_type().ok() == Some(media_type))
                .unwrap();
            let config = track.media_config_for_description(1).unwrap();
            let mut sample = (1..=track.sample_count())
                .find_map(|sample_id| {
                    let sample = reader.read_sample(track_id, sample_id).unwrap().unwrap();
                    sample.is_sync.then_some(sample)
                })
                .unwrap();
            sample.start_time = 0;
            sample.duration = 90_000;
            (config, sample)
        }

        fn write_source(
            path: &Path,
            config: mp4::MediaConfig,
            sample: mp4::Mp4Sample,
        ) -> (mp4::Mp4ByteRange, mp4::Mp4FragmentInfo) {
            let track = mp4::TrackConfig {
                track_type: mp4::TrackType::Video,
                timescale: 90_000,
                language: "und".to_owned(),
                media_conf: config,
            };
            let mut writer = mp4::FragmentedMp4Writer::write_start(
                File::create(path).unwrap(),
                &mp4::Mp4Config {
                    major_brand: "iso6".parse().unwrap(),
                    minor_version: 1,
                    compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
                    timescale: 1_000,
                },
                &[track],
            )
            .unwrap();
            let initialization = writer.initialization();
            writer.write_sample(1, sample).unwrap();
            let fragment = writer.write_end().unwrap().unwrap();
            (initialization, fragment)
        }

        let directory = std::env::temp_dir().join(format!(
            "keeppeek-export-cross-recording-codec-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let h264_path = directory.join("h264.mp4");
        let h265_path = directory.join("h265.mp4");
        let (h264_config, h264_sample) = fixture("cc-4k-640x360-h264.mp4", mp4::MediaType::H264);
        let (h265_config, h265_sample) = fixture("cc-4k-640x360-h265.mp4", mp4::MediaType::H265);
        let (h264_init, h264_fragment) = write_source(&h264_path, h264_config, h264_sample);
        let (h265_init, h265_fragment) = write_source(&h265_path, h265_config, h265_sample);
        let fragments = [
            CatalogMediaFragment {
                recording_id: "h264".to_owned(),
                recording_started_at_ms: 0,
                path: h264_path.to_string_lossy().into_owned(),
                init_offset: h264_init.offset,
                init_len: h264_init.size,
                sequence: 1,
                start_ms: 0,
                duration_ms: 1_000,
                byte_offset: h264_fragment.range.offset,
                byte_len: h264_fragment.range.size,
                archive: None,
            },
            CatalogMediaFragment {
                recording_id: "h265".to_owned(),
                recording_started_at_ms: 1_000,
                path: h265_path.to_string_lossy().into_owned(),
                init_offset: h265_init.offset,
                init_len: h265_init.size,
                sequence: 1,
                start_ms: 1_000,
                duration_ms: 1_000,
                byte_offset: h265_fragment.range.offset,
                byte_len: h265_fragment.range.size,
                archive: None,
            },
        ];
        let destination = directory.join("cross-recording-export.mp4");
        export_fragment_ranges(&fragments, 2_000, &destination, || false).unwrap();
        let reader = mp4::read_mp4(File::open(destination).unwrap()).unwrap();
        let video = reader
            .tracks()
            .values()
            .find(|track| track.track_type().ok() == Some(mp4::TrackType::Video))
            .unwrap();
        assert_eq!(video.sample_description_count(), 2);
        assert_eq!(video.sample_description_index(1).unwrap(), 1);
        assert_eq!(video.sample_description_index(2).unwrap(), 2);
        assert_eq!(
            video.media_type_for_description(1).unwrap(),
            mp4::MediaType::H264
        );
        assert_eq!(
            video.media_type_for_description(2).unwrap(),
            mp4::MediaType::H265
        );

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn cancelled_export_removes_partial_file_and_can_retry() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-export-cancel-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        write_export_source(&directory, Instant::now(), handle.clone());
        let fragments = handle
            .media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)
            .unwrap();
        let end_ms = fragments
            .last()
            .map(|fragment| {
                fragment
                    .start_ms
                    .saturating_add(i64::try_from(fragment.duration_ms).unwrap())
            })
            .unwrap();
        let destination = directory.join("cancelled.mp4");
        let checks = Arc::new(AtomicUsize::new(0));
        let error = export_fragment_ranges(&fragments, end_ms, &destination, move || {
            checks.fetch_add(1, Ordering::Relaxed) >= 1
        })
        .unwrap_err();
        assert_eq!(error.to_string(), "export was cancelled");
        assert!(!destination.exists());
        assert!(std::fs::read_dir(&directory).unwrap().all(|entry| {
            entry
                .unwrap()
                .path()
                .extension()
                .and_then(|extension| extension.to_str())
                != Some("active")
        }));

        let artifact = export_fragment_ranges(&fragments, end_ms, &destination, || false).unwrap();
        assert!(destination.is_file());
        assert_eq!(artifact.bytes, destination.metadata().unwrap().len());

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn export_keeps_aac_timestamps_monotonic_across_recordings() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-export-audio-continuity-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let now = Instant::now();
        write_audio_export_source(&directory, now - Duration::from_secs(2), handle.clone());
        write_audio_export_source(&directory, now, handle.clone());
        let fragments = handle
            .media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)
            .unwrap();
        let end_ms = fragments
            .last()
            .map(|fragment| {
                fragment
                    .start_ms
                    .saturating_add(i64::try_from(fragment.duration_ms).unwrap())
            })
            .unwrap();
        let destination = directory.join("audio-export.mp4");
        export_fragment_ranges(&fragments, end_ms, &destination, || false).unwrap();

        let mut reader = mp4::read_mp4(File::open(destination).unwrap()).unwrap();
        let (&audio_track_id, audio_track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.track_type().ok() == Some(mp4::TrackType::Audio))
            .unwrap();
        let samples = (1..=audio_track.sample_count())
            .map(|sample_id| {
                reader
                    .read_sample(audio_track_id, sample_id)
                    .unwrap()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(samples.len(), 6);
        assert!(samples.windows(2).all(|pair| {
            pair[0]
                .start_time
                .saturating_add(u64::from(pair[0].duration))
                <= pair[1].start_time
        }));

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn export_omits_overlapping_samples_across_recording_boundaries() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-export-overlapping-recordings-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        let started_at = Instant::now();
        write_audio_export_source(&directory, started_at, handle.clone());
        write_audio_export_source(
            &directory,
            started_at + Duration::from_millis(50),
            handle.clone(),
        );
        let fragments = handle
            .media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)
            .unwrap();
        let end_ms = fragments
            .iter()
            .map(|fragment| {
                fragment
                    .start_ms
                    .saturating_add(i64::try_from(fragment.duration_ms).unwrap())
            })
            .max()
            .unwrap();
        let destination = directory.join("overlapping-export.mp4");

        export_fragment_ranges(&fragments, end_ms, &destination, || false).unwrap();

        let mut reader = mp4::read_mp4(File::open(destination).unwrap()).unwrap();
        let track_ids = reader.tracks().keys().copied().collect::<Vec<_>>();
        for track_id in track_ids {
            let sample_count = reader.tracks()[&track_id].sample_count();
            let samples = (1..=sample_count)
                .map(|sample_id| reader.read_sample(track_id, sample_id).unwrap().unwrap())
                .collect::<Vec<_>>();
            assert!(
                samples
                    .windows(2)
                    .all(|pair| pair[0].start_time < pair[1].start_time)
            );
        }

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn export_omits_audio_preroll_before_aligned_video_keyframe() {
        let directory = std::env::temp_dir().join(format!(
            "keeppeek-export-audio-preroll-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        write_audio_export_source(&directory, Instant::now(), handle.clone());
        let fragments = handle
            .media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)
            .unwrap();
        assert_eq!(fragments.len(), 2);
        let selected = &fragments[1..];
        let end_ms = selected[0]
            .start_ms
            .saturating_add(i64::try_from(selected[0].duration_ms).unwrap());
        let destination = directory.join("audio-preroll-export.mp4");

        export_fragment_ranges(selected, end_ms, &destination, || false).unwrap();

        let reader = mp4::read_mp4(File::open(destination).unwrap()).unwrap();
        let video_samples = reader
            .tracks()
            .values()
            .find(|track| track.track_type().unwrap() == mp4::TrackType::Video)
            .unwrap()
            .sample_count();
        let audio_track = reader
            .tracks()
            .values()
            .find(|track| track.track_type().unwrap() == mp4::TrackType::Audio);
        assert_eq!(video_samples, 1);
        assert!(audio_track.is_none());

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn write_export_source(
        directory: &Path,
        started_at: Instant,
        catalog: crate::storage::RecordingCatalogHandle,
    ) {
        let mut writer = MediumTermWriter::create_with_catalog(
            directory,
            "front-door/main",
            started_at,
            8 * 1_024,
            catalog,
        )
        .unwrap();
        let payload = bytes::Bytes::from_static(&[
            0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68, 0xce,
            0x3c, 0x80, 0, 0, 0, 1, 0x65,
        ]);
        for offset_ms in [0, 1_000] {
            writer
                .append_one(RecordingFrame {
                    source_rtp: None,
                    received_at: started_at + Duration::from_millis(offset_ms),
                    timestamp: Some(Duration::from_millis(offset_ms)),
                    frame: MediaFrame::Video(VideoFrame {
                        codec: VideoCodec::H264,
                        is_keyframe: true,
                        width: 640,
                        height: 360,
                        data: payload.clone(),
                    }),
                })
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    fn write_audio_export_source(
        directory: &Path,
        started_at: Instant,
        catalog: crate::storage::RecordingCatalogHandle,
    ) {
        let mut writer = MediumTermWriter::create_with_catalog(
            directory,
            "front-door/main",
            started_at,
            8 * 1_024,
            catalog,
        )
        .unwrap();
        let payload = bytes::Bytes::from_static(&[
            0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68, 0xce,
            0x3c, 0x80, 0, 0, 0, 1, 0x65,
        ]);
        writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at,
                timestamp: Some(Duration::ZERO),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H264,
                    is_keyframe: true,
                    width: 640,
                    height: 360,
                    data: payload.clone(),
                }),
            })
            .unwrap();
        for offset_ms in [10, 30, 90] {
            writer
                .append_one(RecordingFrame {
                    source_rtp: None,
                    received_at: started_at + Duration::from_millis(offset_ms),
                    timestamp: Some(Duration::from_millis(offset_ms)),
                    frame: MediaFrame::Audio(AudioFrame {
                        codec: AudioCodec::Aac,
                        sample_rate: 48_000,
                        raw_aac_config: None,
                        duration: Duration::from_millis(20),
                        data: vec![0xff, 0xf1, 0x4c, 0x40, 0, 0, 0, 0xaa].into(),
                    }),
                })
                .unwrap();
        }
        writer
            .append_one(RecordingFrame {
                source_rtp: None,
                received_at: started_at + Duration::from_millis(100),
                timestamp: Some(Duration::from_millis(100)),
                frame: MediaFrame::Video(VideoFrame {
                    codec: VideoCodec::H264,
                    is_keyframe: true,
                    width: 640,
                    height: 360,
                    data: payload,
                }),
            })
            .unwrap();
        writer.finalize().unwrap();
    }

    fn write_malformed_recording(path: &Path) {
        let config = mp4::Mp4Config {
            major_brand: "iso6".parse().unwrap(),
            minor_version: 1,
            compatible_brands: vec!["iso6".parse().unwrap(), "mp41".parse().unwrap()],
            timescale: 1_000,
        };
        let tracks = [
            mp4::TrackConfig {
                track_type: mp4::TrackType::Video,
                timescale: 90_000,
                language: "und".to_owned(),
                media_conf: mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
                    width: 320,
                    height: 240,
                    seq_param_set: vec![1],
                    pic_param_set: vec![2],
                }),
            },
            mp4::TrackConfig {
                track_type: mp4::TrackType::Audio,
                timescale: 16,
                language: "und".to_owned(),
                media_conf: mp4::MediaConfig::AacConfig(mp4::AacConfig {
                    bitrate: 64_000,
                    profile: mp4::AudioObjectType::AacLowComplexity,
                    freq_index: mp4::SampleFreqIndex::Freq16000,
                    chan_conf: mp4::ChannelConfig::Mono,
                }),
            },
        ];
        let mut writer =
            mp4::FragmentedMp4Writer::write_start(File::create(path).unwrap(), &config, &tracks)
                .unwrap();
        writer
            .write_sample(
                1,
                mp4::Mp4Sample {
                    start_time: 0,
                    duration: 90_000,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: vec![1].into(),
                },
            )
            .unwrap();
        writer
            .write_sample(
                2,
                mp4::Mp4Sample {
                    start_time: 0,
                    duration: 1_024,
                    rendering_offset: 0,
                    is_sync: true,
                    bytes: vec![2].into(),
                },
            )
            .unwrap();
        writer.write_end().unwrap();
    }

    fn seed_export_benchmark_segments(
        directory: &Path,
        handle: &crate::storage::RecordingCatalogHandle,
    ) {
        let base = Instant::now();
        let video_payload = bytes::Bytes::from_static(&[
            0, 0, 0, 8, 0x67, 0x42, 0x00, 0x1f, 0xe5, 0x88, 0x68, 0x40, 0, 0, 0, 4, 0x68, 0xce,
            0x3c, 0x80, 0, 0, 0, 1, 0x65,
        ]);
        let audio_payload = bytes::Bytes::from_static(&[0xff, 0xf1, 0x4c, 0x40, 0, 0, 0, 0xaa]);
        for seg in 0..4_u64 {
            let seg_dir = directory.join(format!("seg-{seg}"));
            std::fs::create_dir_all(&seg_dir).unwrap();
            let seg_start = base + Duration::from_secs(seg * 200);
            let mut writer = MediumTermWriter::create_with_catalog(
                &seg_dir,
                "front-door/main",
                seg_start,
                8 * 1_024,
                handle.clone(),
            )
            .unwrap();
            for frame_idx in 0..150_u64 {
                let offset = Duration::from_millis(frame_idx * 1_000);
                writer
                    .append_one(RecordingFrame {
                        source_rtp: None,
                        received_at: seg_start + offset,
                        timestamp: Some(offset),
                        frame: MediaFrame::Video(VideoFrame {
                            codec: VideoCodec::H264,
                            is_keyframe: frame_idx % 5 == 0,
                            width: 640,
                            height: 360,
                            data: video_payload.clone(),
                        }),
                    })
                    .unwrap();
                writer
                    .append_one(RecordingFrame {
                        source_rtp: None,
                        received_at: seg_start + offset + Duration::from_millis(10),
                        timestamp: Some(offset + Duration::from_millis(10)),
                        frame: MediaFrame::Audio(AudioFrame {
                            codec: AudioCodec::Aac,
                            sample_rate: 48_000,
                            raw_aac_config: None,
                            duration: Duration::from_millis(20),
                            data: audio_payload.clone(),
                        }),
                    })
                    .unwrap();
            }
            writer.finalize().unwrap();
        }
    }

    #[test]
    #[ignore = "performance benchmark; run explicitly"]
    fn export_recordings_throughput_benchmark() {
        let directory =
            std::env::temp_dir().join(format!("keeppeek-qa-perf-export-{}", rand::random::<u64>()));
        std::fs::create_dir_all(&directory).unwrap();
        let catalog = RecordingCatalog::open(&directory.join("recordings.db")).unwrap();
        let handle = catalog.handle();
        seed_export_benchmark_segments(&directory, &handle);
        let fragments = handle
            .media_fragments_in_range("front-door/main", i64::MIN + 1, i64::MAX)
            .unwrap();
        let end_ms = fragments
            .last()
            .unwrap()
            .start_ms
            .saturating_add(i64::try_from(fragments.last().unwrap().duration_ms).unwrap());
        let destination = directory.join("exported.mp4");
        let mut samples_ms = Vec::new();
        for _ in 0..5 {
            let _ = std::fs::remove_file(&destination);
            let t0 = Instant::now();
            export_fragment_ranges(&fragments, end_ms, &destination, || false).unwrap();
            samples_ms.push(t0.elapsed().as_secs_f64() * 1_000.0);
        }
        println!(
            "TIMING export_fragment_ranges (4 segs, {} fragments): {samples_ms:.2?}",
            fragments.len()
        );
        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(directory).unwrap();
    }
}

#[cfg(test)]
#[path = "playback/export_envelope_tests.rs"]
mod export_envelope_tests;
