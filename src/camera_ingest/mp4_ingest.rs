//! Sync MP4 clip demuxer forwarding uploaded camera clips into StorageEngine.

use super::auth::CameraIngestTarget;
use crate::storage::{
    AudioCodec, AudioFrame, MediaFrame, RecordingFrame, RecordingStreamIdentity, StorageHandle,
    VideoCodec, VideoFrame, nal,
};
use anyhow::Context;
use bytes::Bytes;
use std::{
    io::Cursor,
    time::{Duration, Instant},
};

const MAX_MP4_INGEST_SAMPLES: usize = 36_000;
pub(super) const MAX_CLIP_INGEST_BYTES: usize = 64 * 1024 * 1024;
const MIN_CLIP_DURATION_MS: u64 = 1_000;
const MAX_CLIP_DURATION_MS: u64 = 3_600_000;

#[derive(Debug)]
struct ClipIngestLimitExceeded;

impl std::fmt::Display for ClipIngestLimitExceeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("MP4 clip decoded payload exceeds ingest byte limit")
    }
}

impl std::error::Error for ClipIngestLimitExceeded {}

pub(super) enum Mp4ClipParse {
    Demuxed(Vec<RecordingFrame>, IngestedClip),
    TooLargeForClipStorage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IngestedClip {
    pub duration_ms: i64,
    pub video_duration_ms: i64,
    pub started_at_ms: i64,
    pub video_frames: usize,
    pub audio_frames: usize,
}

struct VideoTrackSpec {
    track_id: u32,
    codec: VideoCodec,
    width: u32,
    height: u32,
    timescale: u32,
    nal_length_size: u8,
    parameter_sets: Vec<u8>,
}

struct AudioTrackSpec {
    track_id: u32,
    aac_config: mp4::AacConfig,
    timescale: u32,
}

struct TimedFrame {
    pts: Duration,
    is_video: bool,
    media: MediaFrame,
}

struct RawTimedFrame {
    raw_pts: Duration,
    dur: Duration,
    is_video: bool,
    media: MediaFrame,
}

pub(super) fn demux_mp4_clip_for_ingest(bytes: &[u8]) -> anyhow::Result<Mp4ClipParse> {
    if bytes.len() > MAX_CLIP_INGEST_BYTES {
        return Ok(Mp4ClipParse::TooLargeForClipStorage);
    }
    match demux_mp4_clip(bytes) {
        Ok((frames, clip)) => Ok(Mp4ClipParse::Demuxed(frames, clip)),
        Err(error) if error.downcast_ref::<ClipIngestLimitExceeded>().is_some() => {
            Ok(Mp4ClipParse::TooLargeForClipStorage)
        }
        Err(error) => Err(error),
    }
}

pub fn demux_mp4_clip(bytes: &[u8]) -> anyhow::Result<(Vec<RecordingFrame>, IngestedClip)> {
    anyhow::ensure!(
        bytes.len() <= MAX_CLIP_INGEST_BYTES,
        ClipIngestLimitExceeded
    );
    let size = u64::try_from(bytes.len()).context("MP4 clip length overflows u64")?;
    let mut reader =
        mp4::Mp4Reader::read_header(Cursor::new(bytes), size).context("invalid MP4 container")?;
    let video = find_video_track(&reader)?;
    let audio = find_audio_track(&reader)?;

    let mut total_samples = reader.sample_count(video.track_id)? as usize;
    if let Some(audio_spec) = &audio {
        total_samples =
            total_samples.saturating_add(reader.sample_count(audio_spec.track_id)? as usize);
    }
    anyhow::ensure!(
        total_samples > 0 && total_samples <= MAX_MP4_INGEST_SAMPLES,
        "MP4 clip sample count {total_samples} exceeds safe ingest bounds"
    );

    let mut raw_collected = Vec::with_capacity(total_samples);
    let mut buffered_bytes = 0usize;
    let video_frames =
        collect_video_frames(&mut reader, &video, &mut raw_collected, &mut buffered_bytes)?;
    let audio_frames = if let Some(audio_spec) = &audio {
        collect_audio_frames(
            &mut reader,
            audio_spec,
            &mut raw_collected,
            &mut buffered_bytes,
        )?
    } else {
        0
    };
    anyhow::ensure!(video_frames > 0, "MP4 clip has no decodable video frames");

    let (collected, max_video_span, max_audio_span) = rebase_and_validate_frames(raw_collected)?;
    let sample_span = max_video_span.max(max_audio_span);
    let clip_span = compute_bounded_clip_span(&reader, sample_span, &collected);
    let duration_ms =
        i64::try_from(clip_span.as_millis()).context("MP4 clip duration overflows i64")?;
    let video_duration_ms =
        i64::try_from(max_video_span.as_millis()).context("MP4 video duration overflows i64")?;
    let (frames, started_at_ms) = build_recording_frames(collected, clip_span, duration_ms)?;

    Ok((
        frames,
        IngestedClip {
            duration_ms,
            video_duration_ms,
            started_at_ms,
            video_frames,
            audio_frames,
        },
    ))
}

fn build_recording_frames(
    mut collected: Vec<TimedFrame>,
    clip_span: Duration,
    duration_ms: i64,
) -> anyhow::Result<(Vec<RecordingFrame>, i64)> {
    let now = Instant::now();
    let now_unix_ms = super::events::current_unix_ms();
    let (origin, started_at_ms) = resolve_clip_anchor(now, now_unix_ms, clip_span, duration_ms);
    collected.sort_by(|left, right| {
        left.pts
            .cmp(&right.pts)
            .then_with(|| right.is_video.cmp(&left.is_video))
    });
    let mut frames = Vec::with_capacity(collected.len());
    for item in collected {
        let received_at = origin
            .checked_add(item.pts)
            .context("MP4 frame timestamp overflows Instant")?
            .min(now);
        frames.push(RecordingFrame {
            source_rtp: None,
            received_at,
            timestamp: Some(item.pts),
            frame: item.media,
        });
    }
    Ok((frames, started_at_ms))
}

fn rebase_and_validate_frames(
    raw_collected: Vec<RawTimedFrame>,
) -> anyhow::Result<(Vec<TimedFrame>, Duration, Duration)> {
    let origin = raw_collected
        .iter()
        .find(|item| item.is_video && matches!(&item.media, MediaFrame::Video(v) if v.is_keyframe))
        .or_else(|| raw_collected.iter().find(|item| item.is_video))
        .map_or(Duration::ZERO, |item| item.raw_pts);
    let max_allowed = Duration::from_millis(MAX_CLIP_DURATION_MS);
    let mut max_video_span = Duration::ZERO;
    let mut max_audio_span = Duration::ZERO;
    let mut rebased = Vec::with_capacity(raw_collected.len());
    for item in raw_collected {
        let pts = item.raw_pts.saturating_sub(origin);
        let end = pts
            .checked_add(item.dur)
            .context("MP4 sample timestamp overflow")?;
        anyhow::ensure!(
            end <= max_allowed,
            "MP4 {} sample timestamp exceeds clip limit",
            if item.is_video { "video" } else { "audio" }
        );
        if item.is_video {
            max_video_span = max_video_span.max(end);
        } else {
            max_audio_span = max_audio_span.max(end);
        }
        rebased.push(TimedFrame {
            pts,
            is_video: item.is_video,
            media: item.media,
        });
    }
    Ok((rebased, max_video_span, max_audio_span))
}

fn compute_bounded_clip_span(
    reader: &mp4::Mp4Reader<Cursor<&[u8]>>,
    sample_span: Duration,
    collected: &[TimedFrame],
) -> Duration {
    let max_pts = collected
        .iter()
        .map(|item| item.pts)
        .max()
        .unwrap_or(Duration::ZERO);
    let raw_mvhd_duration = reader.moov.mvhd.duration;
    let is_sentinel = raw_mvhd_duration == u64::from(u32::MAX) || raw_mvhd_duration == u64::MAX;
    let max_allowed = Duration::from_millis(MAX_CLIP_DURATION_MS);
    let plausible_header = if is_sentinel {
        Duration::ZERO
    } else {
        let header_dur = reader.duration();
        let divergence_cap = sample_span
            .saturating_mul(4)
            .saturating_add(Duration::from_secs(10));
        if header_dur <= max_allowed && (sample_span.is_zero() || header_dur <= divergence_cap) {
            header_dur
        } else {
            Duration::ZERO
        }
    };
    plausible_header
        .max(sample_span)
        .max(max_pts)
        .max(Duration::from_millis(MIN_CLIP_DURATION_MS))
        .min(max_allowed)
}

fn resolve_clip_anchor(
    now: Instant,
    now_unix_ms: i64,
    clip_span: Duration,
    duration_ms: i64,
) -> (Instant, i64) {
    // If system uptime is shorter than clip_span, anchor both origin and started_at_ms at
    // the same zero-span bound so received_at never exceeds `now`.
    now.checked_sub(clip_span)
        .map_or((now, now_unix_ms), |origin| {
            (origin, now_unix_ms.saturating_sub(duration_ms))
        })
}

pub fn try_ingest_mp4_frames(
    storage: &StorageHandle,
    target: &CameraIngestTarget,
    stream_name: &str,
    frames: Vec<RecordingFrame>,
) -> bool {
    let accepted = storage.ingest_clip_frames(
        RecordingStreamIdentity::new(target.camera_id.clone(), stream_name, &target.storage_label),
        frames,
    );
    if accepted {
        storage.note_camera_event(&target.camera_id);
        // ponytail: FlushSource shares the FIFO storage command channel with IngestClip, ensuring
        // the uploaded clip segment is committed to the catalog before the live event reaches browsers.
        let _ = storage.flush_source_sync(&target.camera_id, Duration::from_secs(5));
    }
    accepted
}

#[cfg(test)]
pub fn ingest_mp4_clip(
    storage: &StorageHandle,
    target: &CameraIngestTarget,
    stream_name: &str,
    bytes: &[u8],
) -> anyhow::Result<IngestedClip> {
    let (frames, summary) = demux_mp4_clip(bytes)?;
    let accepted = try_ingest_mp4_frames(storage, target, stream_name, frames);
    anyhow::ensure!(
        accepted,
        "storage refused clip ingest for camera {} (recording off, private, or oversized)",
        target.camera_id
    );
    Ok(summary)
}

fn find_video_track(reader: &mp4::Mp4Reader<Cursor<&[u8]>>) -> anyhow::Result<VideoTrackSpec> {
    let (&track_id, track) = reader
        .tracks()
        .iter()
        .find(|(_, track)| track.track_type().ok() == Some(mp4::TrackType::Video))
        .context("MP4 clip does not contain a video track")?;
    let decoder = track
        .video_decoder_config()?
        .context("MP4 video track is missing decoder configuration")?;
    let media_config = track.media_config_for_description(1)?;
    let (codec, raw_params) = match media_config {
        mp4::MediaConfig::AvcConfig(avc) => {
            (VideoCodec::H264, vec![avc.seq_param_set, avc.pic_param_set])
        }
        mp4::MediaConfig::HevcConfig(hevc) => {
            (VideoCodec::H265, vec![hevc.vps, hevc.sps, hevc.pps])
        }
        _ => anyhow::bail!("MP4 clip video codec must be H.264 or H.265"),
    };
    let mut parameter_sets = Vec::new();
    for nalu in raw_params {
        if nalu.is_empty() {
            continue;
        }
        let len = u32::try_from(nalu.len()).context("codec parameter NALU size overflow")?;
        parameter_sets.extend_from_slice(&len.to_be_bytes());
        parameter_sets.extend_from_slice(&nalu);
    }
    let timescale = track.timescale();
    anyhow::ensure!(timescale > 0, "MP4 video track timescale must be positive");
    Ok(VideoTrackSpec {
        track_id,
        codec,
        width: u32::from(decoder.width),
        height: u32::from(decoder.height),
        timescale,
        nal_length_size: decoder.nal_length_size,
        parameter_sets,
    })
}

fn find_audio_track(
    reader: &mp4::Mp4Reader<Cursor<&[u8]>>,
) -> anyhow::Result<Option<AudioTrackSpec>> {
    for (&track_id, track) in reader.tracks() {
        if track.track_type().ok() != Some(mp4::TrackType::Audio) {
            continue;
        }
        if let Ok(mp4::MediaConfig::AacConfig(aac_config)) = track.media_config_for_description(1) {
            let timescale = track.timescale();
            if timescale > 0 {
                return Ok(Some(AudioTrackSpec {
                    track_id,
                    aac_config,
                    timescale,
                }));
            }
        }
    }
    Ok(None)
}

fn reserve_clip_bytes(buffered_bytes: &mut usize, add: usize) -> anyhow::Result<()> {
    let next = buffered_bytes
        .checked_add(add)
        .filter(|&total| total <= MAX_CLIP_INGEST_BYTES)
        .ok_or(ClipIngestLimitExceeded)?;
    *buffered_bytes = next;
    Ok(())
}

fn collect_video_frames(
    reader: &mut mp4::Mp4Reader<Cursor<&[u8]>>,
    spec: &VideoTrackSpec,
    out: &mut Vec<RawTimedFrame>,
    buffered_bytes: &mut usize,
) -> anyhow::Result<usize> {
    let count = reader.sample_count(spec.track_id)?;
    let mut written = 0usize;
    for sample_id in 1..=count {
        let Some(sample) = reader.read_sample(spec.track_id, sample_id)? else {
            continue;
        };
        let raw_pts = ticks_to_duration(sample.start_time, spec.timescale)?;
        let dur = ticks_to_duration(u64::from(sample.duration), spec.timescale)?;
        anyhow::ensure!(
            buffered_bytes.saturating_add(sample.bytes.len()) <= MAX_CLIP_INGEST_BYTES,
            ClipIngestLimitExceeded
        );
        let mut avcc = normalize_avcc_sample(&sample.bytes, spec.nal_length_size)?;
        if sample.is_sync && !has_parameter_sets(spec.codec, &avcc) {
            let mut prefixed = Vec::with_capacity(spec.parameter_sets.len() + avcc.len());
            prefixed.extend_from_slice(&spec.parameter_sets);
            prefixed.extend_from_slice(&avcc);
            avcc = prefixed;
        }
        reserve_clip_bytes(buffered_bytes, avcc.len())?;
        out.push(RawTimedFrame {
            raw_pts,
            dur,
            is_video: true,
            media: MediaFrame::Video(VideoFrame {
                codec: spec.codec,
                is_keyframe: sample.is_sync,
                width: spec.width,
                height: spec.height,
                data: Bytes::from(avcc),
            }),
        });
        written += 1;
    }
    Ok(written)
}

fn collect_audio_frames(
    reader: &mut mp4::Mp4Reader<Cursor<&[u8]>>,
    spec: &AudioTrackSpec,
    out: &mut Vec<RawTimedFrame>,
    buffered_bytes: &mut usize,
) -> anyhow::Result<usize> {
    let count = reader.sample_count(spec.track_id)?;
    let mut written = 0usize;
    let sample_rate = spec.aac_config.freq_index.freq();
    for sample_id in 1..=count {
        let Some(sample) = reader.read_sample(spec.track_id, sample_id)? else {
            continue;
        };
        let raw_pts = ticks_to_duration(sample.start_time, spec.timescale)?;
        let duration = ticks_to_duration(u64::from(sample.duration), spec.timescale)?
            .max(Duration::from_millis(1));
        reserve_clip_bytes(buffered_bytes, sample.bytes.len())?;
        out.push(RawTimedFrame {
            raw_pts,
            dur: duration,
            is_video: false,
            media: MediaFrame::Audio(AudioFrame {
                codec: AudioCodec::Aac,
                sample_rate,
                raw_aac_config: Some(spec.aac_config.clone()),
                duration,
                data: sample.bytes,
            }),
        });
        written += 1;
    }
    Ok(written)
}

fn has_parameter_sets(codec: VideoCodec, avcc: &[u8]) -> bool {
    match codec {
        VideoCodec::H264 => nal::has_h264_parameter_sets(avcc),
        VideoCodec::H265 => nal::has_h265_parameter_sets(avcc),
    }
}

fn normalize_avcc_sample(sample: &[u8], nal_length_size: u8) -> anyhow::Result<Vec<u8>> {
    let width = usize::from(nal_length_size);
    anyhow::ensure!(
        matches!(width, 1 | 2 | 4),
        "unsupported NALU length size {width}"
    );
    let mut out = if width == 4 {
        Vec::new()
    } else {
        Vec::with_capacity(sample.len() + 16)
    };
    let mut cursor = 0usize;
    while cursor + width <= sample.len() {
        let nalu_len = match width {
            1 => usize::from(sample[cursor]),
            2 => usize::from(u16::from_be_bytes([sample[cursor], sample[cursor + 1]])),
            4 => usize::try_from(u32::from_be_bytes([
                sample[cursor],
                sample[cursor + 1],
                sample[cursor + 2],
                sample[cursor + 3],
            ]))
            .context("NALU size overflow")?,
            _ => unreachable!(),
        };
        anyhow::ensure!(nalu_len > 0, "zero-length AVCC NALU in MP4 sample");
        cursor += width;
        anyhow::ensure!(
            cursor
                .checked_add(nalu_len)
                .is_some_and(|end| end <= sample.len()),
            "truncated AVCC NALU in MP4 sample"
        );
        if width != 4 {
            let len_u32 = u32::try_from(nalu_len).context("NALU size overflow")?;
            out.extend_from_slice(&len_u32.to_be_bytes());
            out.extend_from_slice(&sample[cursor..cursor + nalu_len]);
        }
        cursor += nalu_len;
    }
    anyhow::ensure!(cursor == sample.len(), "trailing bytes in MP4 video sample");
    anyhow::ensure!(cursor > 0, "empty MP4 video sample");
    if width == 4 {
        Ok(sample.to_vec())
    } else {
        Ok(out)
    }
}

fn ticks_to_duration(ticks: u64, timescale: u32) -> anyhow::Result<Duration> {
    let nanos = (u128::from(ticks) * 1_000_000_000) / u128::from(timescale);
    let secs = u64::try_from(nanos / 1_000_000_000)
        .context("MP4 sample timestamp exceeds Duration seconds")?;
    let subsec_nanos = (nanos % 1_000_000_000) as u32;
    Ok(Duration::new(secs, subsec_nanos))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_avcc_sample_validates_4_byte_nalu_bounds() {
        let valid = [0, 0, 0, 2, 0x65, 0x88, 0, 0, 0, 1, 0x41];
        assert_eq!(normalize_avcc_sample(&valid, 4).unwrap(), valid);

        let truncated = [0, 0, 0, 5, 0x65, 0x88];
        assert!(normalize_avcc_sample(&truncated, 4).is_err());

        let trailing = [0, 0, 0, 1, 0x65, 0xAA];
        assert!(normalize_avcc_sample(&trailing, 4).is_err());

        let zero_len = [0, 0, 0, 0];
        assert!(normalize_avcc_sample(&zero_len, 4).is_err());
    }

    #[test]
    fn reserve_clip_bytes_enforces_cumulative_limit() {
        let mut total = MAX_CLIP_INGEST_BYTES - 10;
        assert!(reserve_clip_bytes(&mut total, 10).is_ok());
        assert_eq!(total, MAX_CLIP_INGEST_BYTES);
        assert!(reserve_clip_bytes(&mut total, 1).is_err());
    }

    #[test]
    fn ticks_to_duration_and_checked_add_prevent_overflow_panics() {
        let huge = ticks_to_duration(u64::MAX, 1).unwrap();
        assert_eq!(huge, Duration::from_secs(u64::MAX));
        assert!(huge.checked_add(Duration::from_secs(1)).is_none());
        assert!(Instant::now().checked_add(huge).is_none());
        assert_eq!(
            ticks_to_duration(90_000, 90_000).unwrap(),
            Duration::from_secs(1)
        );
    }

    #[test]
    fn demux_mp4_clip_rebases_fragmented_tfdt_exceeding_one_hour() {
        let mut cursor = Cursor::new(Vec::new());
        let mp4_cfg = mp4::Mp4Config {
            major_brand: str::parse("iso5").unwrap(),
            minor_version: 512,
            compatible_brands: vec![str::parse("iso5").unwrap(), str::parse("iso6").unwrap()],
            timescale: 1000,
        };
        let video_cfg = mp4::TrackConfig {
            track_type: mp4::TrackType::Video,
            timescale: 90_000,
            language: "und".to_owned(),
            media_conf: mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
                width: 640,
                height: 360,
                seq_param_set: vec![0x67, 0x42, 0xE0, 0x1E],
                pic_param_set: vec![0x68, 0xCE, 0x3C, 0x80],
            }),
        };
        let audio_cfg = mp4::TrackConfig {
            track_type: mp4::TrackType::Audio,
            timescale: 48_000,
            language: "und".to_owned(),
            media_conf: mp4::MediaConfig::AacConfig(mp4::AacConfig {
                bitrate: 64_000,
                profile: mp4::AudioObjectType::AacLowComplexity,
                freq_index: mp4::SampleFreqIndex::Freq48000,
                chan_conf: mp4::ChannelConfig::Mono,
            }),
        };
        let mut writer =
            mp4::FragmentedMp4Writer::write_start(&mut cursor, &mp4_cfg, &[video_cfg, audio_cfg])
                .unwrap();

        let uptime_secs = 7_200_u64;
        let v_base = uptime_secs * 90_000;
        let a_base = uptime_secs * 48_000;
        let keyframe = Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]);
        let pframe = Bytes::from_static(&[0, 0, 0, 2, 0x41, 0x9A]);
        let audio_sample = Bytes::from_static(&[0x21, 0x10, 0x05]);

        for (idx, offset_ticks) in [0_u64, 45_000, 90_000].into_iter().enumerate() {
            writer
                .write_sample(
                    1,
                    mp4::Mp4Sample {
                        start_time: v_base + offset_ticks,
                        duration: 45_000,
                        rendering_offset: 0,
                        is_sync: idx == 0,
                        bytes: if idx == 0 {
                            keyframe.clone()
                        } else {
                            pframe.clone()
                        },
                    },
                )
                .unwrap();
        }
        for offset_ticks in [0_u64, 24_000] {
            writer
                .write_sample(
                    2,
                    mp4::Mp4Sample {
                        start_time: a_base + offset_ticks,
                        duration: 24_000,
                        rendering_offset: 0,
                        is_sync: true,
                        bytes: audio_sample.clone(),
                    },
                )
                .unwrap();
        }
        writer.flush_fragment().unwrap();
        let bytes = cursor.into_inner();

        let (frames, clip) = demux_mp4_clip(&bytes).expect("tfdt > 1h clip must demux");
        assert_eq!(clip.video_frames, 3);
        assert_eq!(clip.audio_frames, 2);
        assert!(
            clip.duration_ms >= 1_000 && clip.duration_ms <= 2_000,
            "rebased clip duration must reflect 1.5s clip, got {}ms",
            clip.duration_ms
        );
        assert_eq!(frames[0].timestamp, Some(Duration::ZERO));
        assert!(
            frames
                .iter()
                .all(|frame| frame.timestamp.unwrap() <= Duration::from_secs(2))
        );
    }

    #[test]
    fn demux_mp4_clip_for_ingest_marks_oversized_payload_without_error() {
        let mut oversized = vec![0u8; MAX_CLIP_INGEST_BYTES + 16];
        oversized[4..8].copy_from_slice(b"ftyp");
        assert!(demux_mp4_clip(&oversized).is_err());
        assert!(matches!(
            demux_mp4_clip_for_ingest(&oversized),
            Ok(Mp4ClipParse::TooLargeForClipStorage)
        ));
    }
}
