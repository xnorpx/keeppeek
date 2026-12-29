use anyhow::{Context, Result, ensure};
use keeppeek::storage::{
    RecordingCatalog, RecordingCatalogHandle, RecordingStreamIdentity, StorageConfig,
    StorageEngine, VideoCodec,
    medium_term::MediumTermWriter,
    metadata::{EventSource, TimelineEvent},
    retention::settings::Settings,
};
use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// Use a future UTC epoch so the production clock separates matching lifetimes from disabled rules.
const FUTURE_EPOCH_MS: i64 = 3_000_000_000_000;

use crate::recording_frame::{frame, parameter_sets};

mod missing;

fn write_media(
    root: &Path,
    handle: RecordingCatalogHandle,
    codec: VideoCodec,
) -> Result<(String, PathBuf)> {
    write_media_for_source(root, handle, codec, "front")
}

fn write_media_for_source(
    root: &Path,
    handle: RecordingCatalogHandle,
    codec: VideoCodec,
    source_id: &str,
) -> Result<(String, PathBuf)> {
    let name = format!("cc-4k-640x360-{codec}.mp4");
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata")
        .join(name);
    let mut reader = mp4::read_mp4(File::open(source)?)?;
    let track = reader
        .tracks()
        .values()
        .find(|track| {
            matches!(
                track.media_type(),
                Ok(mp4::MediaType::H264 | mp4::MediaType::H265)
            )
        })
        .context("missing video track")?;
    let (id, scale, width, height) = (
        track.track_id(),
        track.timescale(),
        u32::from(track.width()),
        u32::from(track.height()),
    );
    let parameters = parameter_sets(track, codec)?;
    let count = reader.sample_count(id)?;
    let start = Instant::now();
    let mut writer = MediumTermWriter::create_with_catalog_identity(
        root,
        RecordingStreamIdentity::new(source_id, "main", source_id),
        start,
        8192,
        handle,
    )?;
    let recording_id = writer.recording_id().to_owned();
    for repeat in 0..2 {
        for index in 1..=count {
            let sample = reader
                .read_sample(id, index)?
                .context("missing fixture sample")?;
            let timestamp = Duration::from_secs(repeat)
                + Duration::from_secs_f64(sample.start_time as f64 / f64::from(scale));
            writer.append_one(frame(
                codec,
                (width, height),
                sample,
                &parameters,
                start + timestamp,
                timestamp,
            ))?;
        }
    }
    Ok((recording_id, writer.finalize()?))
}

fn event_for_source(source_id: &str, id: &str, kind: &str, start: i64) -> TimelineEvent {
    TimelineEvent {
        id: id.into(),
        revision: 1,
        camera_id: source_id.into(),
        stream: Some("main".into()),
        source: EventSource::KeepPeek,
        kind: kind.into(),
        start_time_ms: start + 100,
        end_time_ms: Some(start + 200),
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text: None,
        payload: None,
        attachments: vec![],
        canonical_attachment_id: None,
        icon_key: "event".into(),
        rejected_icon_key: None,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    }
}

fn event(kind: &str, start: i64) -> TimelineEvent {
    event_for_source("front", kind, kind, start)
}

fn media_interval_for_stream(
    handle: &RecordingCatalogHandle,
    stream_id: &str,
    id: &str,
    bytes: usize,
) -> Result<(i64, i64)> {
    let fragments = handle
        .media_fragments_in_range(stream_id, i64::MIN, i64::MAX)?
        .into_iter()
        .filter(|fragment| fragment.recording_id == id)
        .collect::<Vec<_>>();
    ensure!(!fragments.is_empty(), "writer omitted catalog fragments");
    let start = fragments
        .iter()
        .map(|fragment| fragment.start_ms)
        .min()
        .unwrap();
    let end = fragments
        .iter()
        .map(|fragment| fragment.start_ms + i64::try_from(fragment.duration_ms).unwrap())
        .max()
        .unwrap();
    ensure!(
        end - start == 2000,
        "fixture retained an unexpected interval: {} ms",
        end - start
    );
    for fragment in &fragments {
        ensure!(fragment.recording_id == id, "unexpected recording identity");
        ensure!(
            fragment.byte_offset + fragment.byte_len <= bytes as u64,
            "fragment exceeds retained bytes"
        );
    }
    Ok((start, end))
}

fn media_interval(handle: &RecordingCatalogHandle, id: &str, bytes: usize) -> Result<(i64, i64)> {
    media_interval_for_stream(handle, "front/main", id, bytes)
}

fn pin_fixture_epochs(path: &Path, shifts: &[(&str, i64, i64)]) -> Result<()> {
    let database = pollster::block_on(
        turso::Builder::new_local(path.to_str().context("fixture path is not UTF8")?).build(),
    )?;
    let connection = database.connect()?;
    connection.busy_timeout(Duration::from_secs(5))?;
    // Map the writer's relative media timeline to a fixed UTC epoch after its catalog owner stops.
    pollster::block_on(async {
        connection.execute_batch("BEGIN IMMEDIATE").await?;
        for &(id, original_start, epoch) in shifts {
            let shift = epoch - original_start;
            connection
                .execute(
                    "UPDATE recording_files SET started_at_ms=started_at_ms+?1,ended_at_ms=ended_at_ms+?1 WHERE id=?2",
                    turso::params![shift, id],
                )
                .await?;
            connection
                .execute(
                    "UPDATE recording_fragments SET start_ms=start_ms+?1 WHERE recording_id=?2",
                    turso::params![shift, id],
                )
                .await?;
            connection
                .execute(
                    "DELETE FROM recording_coverage_files WHERE recording_id=?1",
                    [id],
                )
                .await?;
        }
        connection.execute_batch("COMMIT").await?;
        anyhow::Ok(())
    })
}

fn decode(path: &Path) -> Result<()> {
    let decoded = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-xerror", "-i"])
        .arg(path)
        .args(["-f", "framehash", "-"])
        .output()?;
    ensure!(
        decoded.status.success(),
        "retained media failed decoding: {}",
        String::from_utf8_lossy(&decoded.stderr)
    );
    let frames = std::str::from_utf8(&decoded.stdout)?
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .count();
    ensure!(
        frames == 30,
        "retained media decoded {frames} frames instead of 30"
    );
    Ok(())
}

#[test]
fn retention_examples_preserve_exact_whole_file_bytes_and_decodable_intervals() -> Result<()> {
    let cases: [(VideoCodec, &[&str], i64); 6] = [
        (VideoCodec::H264, &[], 1),
        (VideoCodec::H264, &["motion"], 7),
        (VideoCodec::H264, &["motion", "person"], 30),
        (VideoCodec::H265, &[], 1),
        (VideoCodec::H265, &["motion"], 7),
        (VideoCodec::H265, &["motion", "person"], 30),
    ];
    let root = std::env::temp_dir().join(format!("retention-decoded-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let db_path = root.join("catalog.db");
    let catalog = RecordingCatalog::open(&db_path)?;
    let handle = catalog.handle();

    struct Entry {
        codec: VideoCodec,
        kinds: &'static [&'static str],
        days: i64,
        source_id: String,
        stream_id: String,
        id: String,
        path: PathBuf,
        before: Vec<u8>,
        original_start: i64,
    }

    let mut entries = Vec::with_capacity(cases.len());
    for (index, (codec, kinds, days)) in cases.into_iter().enumerate() {
        let source_id = format!("front-{index}");
        let stream_id = format!("{source_id}/main");
        let (id, path) =
            write_media_for_source(&root.join(&source_id), handle.clone(), codec, &source_id)?;
        let before = std::fs::read(&path)?;
        let (original_start, _) =
            media_interval_for_stream(&handle, &stream_id, &id, before.len())?;
        entries.push(Entry {
            codec,
            kinds,
            days,
            source_id,
            stream_id,
            id,
            path,
            before,
            original_start,
        });
    }
    drop(handle);
    catalog.shutdown();

    let shifts: Vec<_> = entries
        .iter()
        .map(|entry| {
            (
                entry.id.as_str(),
                entry.original_start,
                1_700_000_000_000_i64,
            )
        })
        .collect();
    pin_fixture_epochs(&db_path, &shifts)?;

    let catalog = RecordingCatalog::open(&db_path)?;
    let handle = catalog.handle();
    let mut events = Vec::new();
    for entry in &entries {
        let (start, _) =
            media_interval_for_stream(&handle, &entry.stream_id, &entry.id, entry.before.len())?;
        ensure!(start == 1_700_000_000_000, "fixture UTC epoch changed");
        for kind in entry.kinds {
            events.push(event_for_source(
                &entry.source_id,
                &format!("{}-{kind}", entry.source_id),
                kind,
                start,
            ));
        }
    }
    handle.insert_events(events)?;
    let settings: Settings = toml::from_str(
        "[default]\ncontinuous_days=1.0\nmotion_days=7.0\n[default.events]\nperson=30.0",
    )?;
    reconcile_settings(&handle, &settings)?;

    let mut revised_events = Vec::new();
    let mut revised_entries = Vec::new();
    for entry in &entries {
        let (start, end) =
            media_interval_for_stream(&handle, &entry.stream_id, &entry.id, entry.before.len())?;
        let decision = handle
            .retention_decision(&entry.id)?
            .context("retention decision missing")?;
        ensure!(
            decision.deadline_ms == Some(end + entry.days * 86_400_000),
            "incorrect deadline: {:?}",
            decision.deadline_ms
        );
        ensure!(
            std::fs::read(&entry.path)? == entry.before,
            "retention modified encoded media"
        );
        println!(
            "codec={} classes={:?} retained_utc=[{start},{end}) retained_bytes={} deadline_ms={:?}",
            entry.codec,
            entry.kinds,
            entry.before.len(),
            decision.deadline_ms
        );
        if entry.kinds.contains(&"person") {
            let mut revised = event_for_source(
                &entry.source_id,
                &format!("{}-person", entry.source_id),
                "motion",
                start,
            );
            revised.revision = 2;
            revised_events.push(revised);
            revised_entries.push((entry, decision, start));
        }
    }
    std::thread::scope(|scope| -> Result<()> {
        let jobs: Vec<_> = entries
            .iter()
            .map(|entry| scope.spawn(|| decode(&entry.path)))
            .collect();
        for job in jobs {
            job.join().expect("decode thread panicked")?;
        }
        Ok(())
    })?;

    handle.insert_events(revised_events)?;
    reconcile_settings(&handle, &settings)?;
    for (entry, before, start) in &revised_entries {
        let after = handle
            .retention_decision(&entry.id)?
            .context("revised decision missing")?;
        ensure!(
            after.event_revision > before.event_revision,
            "event revision did not reevaluate media"
        );
        ensure!(
            after.deadline_ms == before.deadline_ms,
            "event revision shortened committed media"
        );
        ensure!(
            std::fs::read(&entry.path)? == entry.before,
            "event revision changed encoded bytes"
        );
        let fragments = handle.media_fragments_in_range(&entry.stream_id, i64::MIN, i64::MAX)?;
        ensure!(
            !fragments.is_empty()
                && fragments
                    .iter()
                    .all(|fragment| fragment.recording_id == entry.id),
            "event revision duplicated media"
        );
        ensure!(
            media_interval_for_stream(&handle, &entry.stream_id, &entry.id, entry.before.len())?
                == (*start, *start + 2000),
            "event revision changed retained coverage"
        );
        decode(&entry.path)?;
    }
    catalog.shutdown();
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn reconcile_settings(handle: &RecordingCatalogHandle, settings: &Settings) -> Result<()> {
    ensure!(
        handle.request_retention_settings(Some(settings))?,
        "fixture transition rejected"
    );
    for _ in 0..128 {
        if !handle.reconcile_retention_runtime(4)?.pending {
            return Ok(());
        }
    }
    anyhow::bail!("fixture retention activation did not finish")
}

fn fixture_config(root: &Path, settings: Settings) -> StorageConfig {
    StorageConfig {
        retention: Some(settings),
        medium_term_path: root.into(),
        long_term_path: root.into(),
        recording_catalog_path: root.join("catalog.db"),
        event_thumbnail_path: root.join("images"),
        long_term_max_bytes: 0,
        minimum_free_bytes: 0,
        maximum_used_percent: None,
        warning_free_bytes: 0,
        critical_free_bytes: 0,
        cleanup_hysteresis_bytes: 0,
        ..StorageConfig::default()
    }
}

fn qualify_selection(
    codec: VideoCodec,
    policy: &str,
    kind: Option<&str>,
    remove_unmatched: bool,
    verified_bytes: &mut Option<Vec<u8>>,
) -> Result<()> {
    let root = std::env::temp_dir().join(format!("retention-selection-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let database = root.join("catalog.db");
    let catalog = RecordingCatalog::open(&database)?;
    let handle = catalog.handle();
    let (selected, selected_path) = write_media(&root.join("selected"), handle.clone(), codec)?;
    let (other, other_path) = write_media(&root.join("other"), handle.clone(), codec)?;
    ensure!(selected != other, "writer duplicated a recording identity");
    let bytes = std::fs::read(&selected_path)?;
    let other_bytes = std::fs::read(&other_path)?;
    match verified_bytes {
        Some(expected) if *expected == bytes => {}
        _ => {
            decode(&selected_path)?;
            *verified_bytes = Some(bytes.clone());
        }
    }
    if other_bytes != bytes {
        decode(&other_path)?;
    }
    let (selected_start, _) = media_interval(&handle, &selected, bytes.len())?;
    let (other_start, _) = media_interval(&handle, &other, other_bytes.len())?;
    drop(handle);
    catalog.shutdown();
    let epoch = FUTURE_EPOCH_MS;
    pin_fixture_epochs(
        &database,
        &[
            (selected.as_str(), selected_start, epoch),
            (other.as_str(), other_start, epoch + 3000),
        ],
    )?;
    let catalog = RecordingCatalog::open(&database)?;
    let handle = catalog.handle();
    if let Some(kind) = kind {
        handle.insert_event(event(kind, epoch))?;
    }
    let settings: Settings = toml::from_str(policy)?;
    reconcile_settings(&handle, &settings)?;
    let engine = StorageEngine::start_with_catalog(fixture_config(&root, settings), handle.clone());
    let deadline = Instant::now() + Duration::from_secs(8);
    while remove_unmatched && other_path.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    engine.shutdown();
    ensure!(
        other_path.exists() != remove_unmatched,
        "incorrect unmatched-media expiry"
    );
    ensure!(
        std::fs::read(&selected_path)? == bytes,
        "selected encoded media changed"
    );
    let (start, end) = media_interval(&handle, &selected, bytes.len())?;
    ensure!(
        (start, end) == (epoch, epoch + 2000),
        "selected interval changed"
    );
    let fragments = handle.media_fragments_in_range("front/main", i64::MIN, i64::MAX)?;
    let ids = fragments
        .iter()
        .map(|fragment| &fragment.recording_id)
        .collect::<std::collections::BTreeSet<_>>();
    ensure!(
        ids.len() == if remove_unmatched { 1 } else { 2 },
        "catalog retained duplicate or expired media"
    );
    println!(
        "codec={codec} selected_kind={kind:?} retained_utc=[{start},{end}) retained_bytes={} unmatched_removed={remove_unmatched}",
        bytes.len()
    );
    catalog.shutdown();
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn retention_examples_expire_only_unmatched_decodable_media_without_pressure() -> Result<()> {
    let conservative =
        "[default]\ncontinuous_days=1.0\nmotion_days=7.0\n[default.events]\nperson=30.0";
    let reduced = "[default]\ncontinuous_days=0.0\nmotion_days=7.0\n[default.events]\nperson=30.0";
    let alerts = "[default]\ncontinuous_days=0.0\nmotion_days=0.0\n[default.events]\nperson=30.0";
    std::thread::scope(|scope| -> Result<()> {
        let jobs: Vec<_> = [VideoCodec::H264, VideoCodec::H265]
            .into_iter()
            .map(|codec| {
                scope.spawn(move || -> Result<()> {
                    let mut verified = None;
                    qualify_selection(codec, conservative, None, false, &mut verified)?;
                    qualify_selection(codec, reduced, Some("motion"), true, &mut verified)?;
                    qualify_selection(codec, alerts, Some("person"), true, &mut verified)?;
                    Ok(())
                })
            })
            .collect();
        for job in jobs {
            job.join().expect("retention selection thread panicked")?;
        }
        Ok(())
    })
}
