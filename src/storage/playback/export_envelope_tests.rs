use super::*;
use std::io::Cursor;

fn video() -> mp4::TrackConfig {
    mp4::TrackConfig {
        track_type: mp4::TrackType::Video,
        timescale: 90_000,
        language: "und".into(),
        media_conf: mp4::MediaConfig::AvcConfig(mp4::AvcConfig {
            width: 640,
            height: 360,
            seq_param_set: vec![0x67, 0x42, 0, 0x1f],
            pic_param_set: vec![0x68, 0xce, 0x3c, 0x80],
        }),
    }
}

fn audio() -> mp4::TrackConfig {
    mp4::TrackConfig {
        track_type: mp4::TrackType::Audio,
        timescale: 48_000,
        language: "und".into(),
        media_conf: mp4::MediaConfig::AacConfig(mp4::AacConfig {
            bitrate: 64_000,
            profile: mp4::AudioObjectType::AacLowComplexity,
            freq_index: mp4::SampleFreqIndex::Freq48000,
            chan_conf: mp4::ChannelConfig::Mono,
        }),
    }
}

fn sample(start_time: u64, duration: u32, rendering_offset: i64) -> mp4::Mp4Sample {
    mp4::Mp4Sample {
        start_time,
        duration,
        rendering_offset,
        is_sync: true,
        bytes: bytes::Bytes::from_static(&[0, 0, 0, 1, 0x65]),
    }
}

fn source(tracks: &[mp4::TrackConfig], samples: Vec<(u32, mp4::Mp4Sample)>) -> PathBuf {
    let path = std::env::temp_dir().join(format!("export-envelope-{}.mp4", uuid::Uuid::new_v4()));
    let config = mp4::Mp4Config {
        major_brand: "iso6".parse().unwrap(),
        minor_version: 1,
        compatible_brands: vec!["iso6".parse().unwrap()],
        timescale: 1_000,
    };
    let mut writer =
        mp4::FragmentedMp4Writer::write_start(File::create(&path).unwrap(), &config, tracks)
            .unwrap();
    for (track, sample) in samples {
        writer.write_sample(track, sample).unwrap();
    }
    writer.write_end().unwrap();
    path
}

fn fragment(path: &Path, id: &str, start_ms: i64) -> CatalogMediaFragment {
    CatalogMediaFragment {
        recording_id: id.into(),
        recording_started_at_ms: start_ms,
        path: path.to_string_lossy().into_owned(),
        init_offset: 0,
        init_len: 0,
        sequence: 1,
        start_ms,
        duration_ms: 10_000,
        byte_offset: 0,
        byte_len: 1,
        archive: None,
    }
}

fn export(fragments: &[CatalogMediaFragment], end_ms: i64) -> (ExportArtifact, Cursor<Vec<u8>>) {
    let mut output = Cursor::new(Vec::new());
    let artifact = export_fragment_ranges_to_writer_with_audio_offset(
        fragments,
        end_ms,
        &mut output,
        0,
        || false,
        |_| {},
    )
    .unwrap();
    output.set_position(0);
    (artifact, output)
}

#[test]
fn two_minute_output_preserves_separate_fractional_audio_source_bounds() {
    let mut aac = audio();
    aac.timescale = 44_100;
    let mp4::MediaConfig::AacConfig(config) = &mut aac.media_conf else {
        unreachable!()
    };
    config.freq_index = mp4::SampleFreqIndex::Freq44100;
    let input = source(
        &[video(), aac],
        vec![
            (1, sample(18_810, 10_800_000, 0)),
            (2, sample(9_216, 1_024, 0)),
        ],
    );
    let mut retained = fragment(&input, "source-clock", 1_000_000);
    retained.start_ms = 1_000_209;
    retained.duration_ms = 120_000;
    let (artifact, output) = export(&[retained], 1_120_209);
    let mut reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    assert_eq!(reader.read_sample(2, 1).unwrap().unwrap().start_time, 0);
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 1_000_209,
            end_ms: 1_120_209
        })
    );
    assert_eq!(
        artifact.source_bounds,
        Some(ExportMediaBounds {
            start_ms: 1_000_208,
            end_ms: 1_120_209
        })
    );
    std::fs::remove_file(input).unwrap();
}

#[test]
fn audio_source_bounds_use_the_media_clock_independent_of_its_codec_frequency() {
    let mut aac = audio();
    aac.timescale = 32_000;
    let input = source(
        &[video(), aac],
        vec![(1, sample(0, 9_000, 0)), (2, sample(16_000, 3_200, 0))],
    );
    let retained = fragment(&input, "source-clock", 1_000_000);
    let (artifact, _) = export(&[retained], 1_001_000);
    assert_eq!(
        artifact.source_bounds,
        Some(ExportMediaBounds {
            start_ms: 1_000_000,
            end_ms: 1_000_600
        })
    );
    std::fs::remove_file(input).unwrap();
}

struct MeteredSource<'a> {
    data: Cursor<&'a [u8]>,
    watched: mp4::Mp4SampleLocation,
    payload_reads: &'a std::cell::Cell<usize>,
}

impl Read for MeteredSource<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let start = self.data.position();
        let count = self.data.read(buffer)?;
        if start < self.watched.offset + u64::from(self.watched.size)
            && start + count as u64 > self.watched.offset
        {
            self.payload_reads.set(self.payload_reads.get() + 1);
        }
        Ok(count)
    }
}

impl Seek for MeteredSource<'_> {
    fn seek(&mut self, offset: std::io::SeekFrom) -> std::io::Result<u64> {
        self.data.seek(offset)
    }
}

fn check_payload_reads(plan: &ExportPlan, input: &[u8], sample_id: u32, maximum: u64, fits: bool) {
    let size = input.len() as u64;
    let metadata = mp4::Mp4Reader::read_header(Cursor::new(input), size).unwrap();
    let watched = metadata.sample_location(1, sample_id).unwrap().unwrap();
    let payload_reads = std::cell::Cell::new(0);
    let metered = MeteredSource {
        data: Cursor::new(input),
        watched,
        payload_reads: &payload_reads,
    };
    let mut reader = mp4::Mp4Reader::read_header(metered, size).unwrap();
    let tracks = export_tracks(&reader).unwrap();
    let (config, descriptions) = export_mp4_configuration(&tracks, 0).unwrap();
    let mut writer = mp4::FragmentedMp4Writer::write_start_with_sample_descriptions(
        Cursor::new(Vec::new()),
        &config,
        &descriptions,
    )
    .unwrap();
    let callbacks = ExportContext {
        cancelled: &|| false,
        report_progress: &|_| {},
        selection: ExportSelection {
            maximum_bytes: Some(maximum),
            audio_offset_ms: 0,
            aligned_start_ms: plan.aligned_start_ms,
            windows: &plan.windows,
        },
    };
    payload_reads.set(0);
    let result = write_export_recording(
        &mut reader,
        &plan.recordings[0],
        &tracks,
        &mut writer,
        &mut ExportProgress::new(plan.aligned_start_ms),
        &callbacks,
    );
    if fits {
        result.unwrap();
        writer.write_end().unwrap();
        assert_eq!(writer.into_writer().into_inner().len() as u64, maximum);
        assert!(payload_reads.get() > 0);
    } else {
        assert_eq!(
            result.unwrap_err().to_string(),
            crate::test_support::guest_range_recovery_messages()["byteLimit"]
        );
        assert_eq!(payload_reads.get(), 0);
    }
}

#[test]
fn insufficient_container_budget_refuses_payload_before_reading_it() {
    let mut next = sample(90_000, 90_000, 900);
    next.is_sync = false;
    for samples in [
        vec![(1, sample(0, 90_000, 0))],
        vec![(1, sample(0, 90_000, 0)), (1, next.clone())],
        vec![
            (1, sample(0, 90_000, 0)),
            (1, next),
            (1, sample(180_000, 90_000, 0)),
        ],
    ] {
        let count = samples.len() as u32;
        let path = source(&[video()], samples);
        let fragments = [fragment(&path, "container-budget", 1000)];
        let end = 1000 + i64::from(count) * 1000 + 50;
        let (artifact, _) = export(&fragments, end);
        let sources = ExportSources {
            video_fragments: &fragments,
            audio_context: &[],
            requested_end_ms: end,
        };
        let plan = export_recordings(sources, 0).unwrap();
        let data = std::fs::read(&path).unwrap();
        check_payload_reads(&plan, &data, count, artifact.bytes - 1, false);
        check_payload_reads(&plan, &data, count, artifact.bytes, true);
        std::fs::remove_file(path).unwrap();
    }
}

#[test]
fn encoded_samples_are_read_only_within_the_remaining_preparation_budget() {
    let input = source(&[video()], vec![(1, sample(0, 90_000, 0))]);
    let f = File::open(&input).unwrap();
    let size = f.metadata().unwrap().len();
    let mut reader = mp4::Mp4Reader::read_header(f, size).unwrap();
    let track = &reader.tracks()[&1];
    assert!(track.sample_header(0).unwrap().is_none());
    assert!(
        track
            .sample_header(track.sample_count() + 1)
            .unwrap()
            .is_none()
    );
    let header = track.sample_header(1).unwrap().unwrap();
    assert!(header.bytes.is_empty());
    let mut arena = bytes::BytesMut::new();
    assert!(limited_export::read_payload(&mut reader, &mut arena, 1, 1, Some(4)).is_err());
    assert_eq!(
        limited_export::read_payload(&mut reader, &mut arena, 1, 1, Some(5))
            .unwrap()
            .len(),
        5
    );
    drop(reader);
    std::fs::remove_file(input).unwrap();
}

#[test]
fn bounded_export_removes_an_incomplete_file_and_publishes_at_the_exact_budget() {
    let input = source(&[video()], vec![(1, sample(0, 90_000, 0))]);
    let file = std::fs::File::open(&input).unwrap();
    let size = file.metadata().unwrap().len();
    let mut reader = mp4::Mp4Reader::read_header(file, size).unwrap();
    let mut arena = bytes::BytesMut::new();
    let payload_error =
        limited_export::read_payload(&mut reader, &mut arena, 1, 1, Some(4)).unwrap_err();
    assert_eq!(
        payload_error.to_string(),
        crate::test_support::guest_range_recovery_messages()["byteLimit"]
    );
    drop(reader);
    let fragments = [fragment(&input, "guest-budget", 1000)];
    let (artifact, _) = export(&fragments, 2000);
    let sources = ExportSources {
        video_fragments: &fragments,
        audio_context: &[],
        requested_end_ms: 2000,
    };
    let directory =
        std::env::temp_dir().join(format!("guest-export-budget-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    let destination = directory.join("guest.mp4");
    let rejected = export_sources_to_file_with_limit(
        sources,
        &destination,
        0,
        Some(artifact.bytes - 1),
        || false,
        |_| {},
    );
    assert_eq!(
        rejected.expect_err("short budget must fail").to_string(),
        crate::test_support::guest_range_recovery_messages()["byteLimit"]
    );
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
    let completed = export_sources_to_file_with_limit(
        sources,
        &destination,
        0,
        Some(artifact.bytes),
        || false,
        |_| {},
    )
    .unwrap();
    assert_eq!(
        std::fs::metadata(&destination).unwrap().len(),
        completed.bytes
    );
    assert_eq!(completed.bytes, artifact.bytes);
    std::fs::remove_file(destination).unwrap();
    std::fs::remove_dir(directory).unwrap();
    std::fs::remove_file(input).unwrap();
}

#[test]
fn corrected_export_bounds_follow_the_final_aac_samples() {
    let path = source(
        &[video(), audio()],
        vec![(1, sample(0, 90_000, 0)), (2, sample(47_520, 1_024, 0))],
    );
    let source_bytes = std::fs::read(&path).unwrap();
    let mut output = Cursor::new(Vec::new());
    let artifact = export_fragment_ranges_to_writer_with_audio_offset(
        &[fragment(&path, "corrected", 10_000)],
        12_000,
        &mut output,
        200,
        || false,
        |_| {},
    )
    .unwrap();
    output.set_position(0);
    let mut reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    let written = reader.read_sample(2, 1).unwrap().unwrap();
    assert_eq!((written.start_time, written.duration), (57_120, 1_024));
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 10_000,
            end_ms: 11_212,
        })
    );
    assert_eq!(std::fs::read(&path).unwrap(), source_bytes);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn export_envelope_includes_crossing_end_video_and_fractional_aac() {
    let path = source(
        &[video(), audio()],
        vec![(1, sample(0, 90_000, 0)), (2, sample(47_520, 1_024, 0))],
    );
    let (artifact, output) = export(&[fragment(&path, "one", 10_000)], 10_995);
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 10_000,
            end_ms: 11_012
        })
    );
    let mut reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    let last = reader.read_sample(2, 1).unwrap().unwrap();
    assert_eq!(last.start_time, 47_520);
    assert_eq!(last.duration, 1_024);
    assert!(artifact.media_bounds.unwrap().end_ms > artifact.delivered_end_ms);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn export_envelope_includes_signed_composition_offsets_and_preroll() {
    let path = source(
        &[video()],
        vec![(1, sample(0, 3_600, -1)), (1, sample(3_600, 3_600, 4_501))],
    );
    let (artifact, output) = export(&[fragment(&path, "one", 10_000)], 10_060);
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 9_999,
            end_ms: 10_131
        })
    );
    let mut reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    assert_eq!(
        reader.read_sample(1, 1).unwrap().unwrap().rendering_offset,
        -1
    );
    assert_eq!(
        reader.read_sample(1, 2).unwrap().unwrap().rendering_offset,
        4_501
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn export_envelope_ignores_duplicate_samples_that_are_not_emitted() {
    let first = source(&[video()], vec![(1, sample(900, 3_600, 0))]);
    let duplicate = source(&[video()], vec![(1, sample(0, 3_600, 90_000))]);
    let (artifact, output) = export(
        &[
            fragment(&first, "one", 9_990),
            fragment(&duplicate, "two", 10_000),
        ],
        10_040,
    );
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 10_000,
            end_ms: 10_040
        })
    );
    let reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    assert_eq!(reader.sample_count(1).unwrap(), 1);
    std::fs::remove_file(first).unwrap();
    std::fs::remove_file(duplicate).unwrap();
}

#[test]
fn bounded_export_skips_overlapping_payloads_that_will_not_be_emitted() {
    let first = source(&[video()], vec![(1, sample(900, 3_600, 0))]);
    let fragments = [fragment(&first, "one", 9_990)];
    let (expected, expected_output) = export(&fragments, 10_040);
    let mut overlap = sample(0, 3_600, 0);
    overlap.bytes = vec![0; usize::try_from(expected.bytes + 1).unwrap()].into();
    let duplicate = source(&[video()], vec![(1, overlap)]);
    let fragments = [fragments[0].clone(), fragment(&duplicate, "two", 10_000)];
    let mut output = Cursor::new(Vec::new());
    let artifact = export_sources_to_writer(
        ExportSources {
            video_fragments: &fragments,
            audio_context: &[],
            requested_end_ms: 10_040,
        },
        &mut output,
        0,
        Some(expected.bytes),
        || false,
        |_| {},
    )
    .unwrap();
    assert_eq!(artifact.bytes, expected.bytes);
    assert_eq!(artifact.media_bounds, expected.media_bounds);
    assert_eq!(output.into_inner(), expected_output.into_inner());
    std::fs::remove_file(first).unwrap();
    std::fs::remove_file(duplicate).unwrap();
}

#[test]
fn export_envelope_tracks_writer_rewritten_audio_duration_and_preserves_gaps() {
    let path = source(
        &[video(), audio()],
        vec![
            (1, sample(0, 90_000, 0)),
            (2, sample(0, 480, 48_000)),
            (2, sample(96_000, 480, 0)),
        ],
    );
    let later = source(&[video(), audio()], vec![(1, sample(0, 90_000, 0))]);
    let (artifact, output) = export(
        &[
            fragment(&path, "one", 10_000),
            fragment(&later, "two", 15_000),
        ],
        16_000,
    );
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 10_000,
            end_ms: 16_000
        })
    );
    let mut reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    assert_eq!(reader.read_sample(2, 1).unwrap().unwrap().duration, 96_000);
    assert_eq!(
        reader.read_sample(1, 2).unwrap().unwrap().start_time,
        450_000
    );
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(later).unwrap();
}

#[test]
fn export_envelope_rejects_invalid_timing_permanently_and_empty_output() {
    let mut envelope = ExportEnvelope::new(10_000);
    assert_eq!(envelope.bounds(), None);
    envelope.sample(1, 1_000, &sample(0, 1, 0));
    envelope.flush();
    assert!(envelope.bounds().is_some());
    envelope.sample(1, 0, &sample(0, 1, 0));
    envelope.flush();
    envelope.sample(1, 1_000, &sample(1, 1, 0));
    envelope.flush();
    assert_eq!(envelope.bounds(), None);
    let mut overflow = ExportEnvelope::new(i64::MAX);
    overflow.sample(1, 1, &sample(u64::MAX, 1, i64::from(i32::MAX)));
    overflow.flush();
    assert_eq!(overflow.bounds(), None);
}

#[test]
fn export_envelope_observes_duration_rewriting_before_composition_offset() {
    let path = source(
        &[video(), audio()],
        vec![
            (1, sample(0, 90_000, 0)),
            (2, sample(0, 480, 48_000)),
            (2, sample(48_000, 480, 0)),
            (2, sample(96_000, 480, 0)),
        ],
    );
    let mut first = fragment(&path, "one", 10_000);
    first.duration_ms = 10;
    let mut last = fragment(&path, "one", 12_000);
    last.recording_started_at_ms = 10_000;
    last.duration_ms = 10;
    let (artifact, output) = export(&[first, last], 12_010);
    let mut reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    let first = reader.read_sample(2, 1).unwrap().unwrap();
    assert_eq!(first.duration, 96_000);
    assert_eq!(first.rendering_offset, 48_000);
    assert_eq!(reader.sample_count(2).unwrap(), 2);
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 10_000,
            end_ms: 13_000
        })
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn export_envelope_can_exceed_two_minutes_despite_bounded_request() {
    let path = source(&[video()], vec![(1, sample(0, 10_800_090, 0))]);
    let (artifact, output) = export(&[fragment(&path, "one", 10_000)], 130_000);
    let mut reader = mp4::Mp4Reader::read_header(output, artifact.bytes).unwrap();
    assert_eq!(
        reader.read_sample(1, 1).unwrap().unwrap().duration,
        10_800_090
    );
    assert_eq!(
        artifact.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 10_000,
            end_ms: 130_001
        })
    );
    std::fs::remove_file(path).unwrap();
}

fn archived_source(bytes: &[u8]) -> anyhow::Result<ArchiveRead> {
    use crate::storage::{
        archive::{
            filesystem::FilesystemArchiveTarget,
            target::{ArchiveTarget, ObjectId},
        },
        long_term::inspection::removal::create_private_directory,
        volumes::root::Root,
    };
    use sha2::{Digest, Sha256};
    let base = std::env::temp_dir();
    #[cfg(unix)]
    let base = std::fs::canonicalize(base)?;
    let parent = cap_std::fs::Dir::open_ambient_dir(&base, cap_std::ambient_authority())?;
    let name = format!("export-envelope-archive-{}", uuid::Uuid::new_v4());
    drop(create_private_directory(
        &parent,
        std::ffi::OsStr::new(&name),
    )?);
    let root = base.join(name);
    let identity = Root::open(&root)?.identity().clone();
    let target = FilesystemArchiveTarget::open(&root, &identity)?;
    let cancelled = || false;
    let work = Work {
        deadline: Instant::now() + Duration::from_secs(30),
        cancelled: &cancelled,
    };
    let object = ObjectId::random();
    let version = target.publish(
        object,
        &mut Cursor::new(bytes),
        u64::try_from(bytes.len())?,
        None,
        &mut |_| Ok(()),
        &work,
    )?;
    assert!(u64::try_from(bytes.len())? <= crate::storage::archive::CHUNK_BYTES);
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    Ok(ArchiveRead {
        target_id: "envelope-fixture".into(),
        root,
        filesystem: identity.filesystem,
        root_identity: identity.directory,
        object_id: object.to_string(),
        version: version.token,
        bytes: version.bytes,
        digest,
        chunk_hashes: digest.to_vec().into(),
    })
}

#[test]
fn archive_export_envelope_matches_local_after_primary_is_removed() -> anyhow::Result<()> {
    let path = source(
        &[video(), audio()],
        vec![(1, sample(0, 90_000, -1)), (2, sample(47_520, 1_024, 0))],
    );
    let mut selected = fragment(&path, "one", 10_000);
    let (local, local_output) = export(&[selected.clone()], 10_995);
    let archive = archived_source(&std::fs::read(&path)?)?;
    selected.archive = Some(archive.clone());
    std::fs::remove_file(&path)?;
    assert!(!path.exists());
    let (archived, archived_output) = export(&[selected], 10_995);
    assert_eq!(archived.media_bounds, local.media_bounds);
    assert_eq!(
        archived.media_bounds,
        Some(ExportMediaBounds {
            start_ms: 9_999,
            end_ms: 11_012
        })
    );
    assert_eq!(archived_output.get_ref(), local_output.get_ref());
    let mut reader = mp4::Mp4Reader::read_header(archived_output, archived.bytes)?;
    assert_eq!(reader.read_sample(1, 1)?.unwrap().rendering_offset, -1);
    assert_eq!(reader.read_sample(2, 1)?.unwrap().duration, 1_024);
    std::fs::remove_dir_all(archive.root)?;
    Ok(())
}
