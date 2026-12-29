use super::*;
use keeppeek::storage::playback::export_fragment_ranges;

struct Clip {
    id: String,
    path: PathBuf,
    bytes: Vec<u8>,
    start_ms: i64,
}

struct MissingCase {
    codec: VideoCodec,
    kind: Option<&'static str>,
    days: i64,
    source_id: String,
    stream_id: String,
    clips: Vec<Clip>,
}

fn verify_clip(
    handle: &RecordingCatalogHandle,
    stream_id: &str,
    clip: &Clip,
    days: i64,
) -> Result<()> {
    let decision = handle
        .retention_decision(&clip.id)?
        .context("missing decision")?;
    ensure!(
        decision.deadline_ms == Some(clip.start_ms + 2000 + days * 86_400_000),
        "absent producer fabricated or omitted retention evidence"
    );
    ensure!(
        std::fs::read(&clip.path)? == clip.bytes,
        "unavailable source changed neighboring media"
    );
    ensure!(
        media_interval_for_stream(handle, stream_id, &clip.id, clip.bytes.len())?
            == (clip.start_ms, clip.start_ms + 2000),
        "missing source fabricated neighboring coverage"
    );
    Ok(())
}

#[test]
fn missing_source_and_absent_motion_or_object_producers_do_not_fabricate_media_or_evidence()
-> Result<()> {
    let root = std::env::temp_dir().join(format!("retention-missing-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root)?;
    let database = root.join("catalog.db");

    let specs = [
        (VideoCodec::H264, None, 1),
        (VideoCodec::H264, Some("motion"), 7),
        (VideoCodec::H264, Some("person"), 30),
        (VideoCodec::H265, None, 1),
        (VideoCodec::H265, Some("motion"), 7),
        (VideoCodec::H265, Some("person"), 30),
    ];

    let catalog = RecordingCatalog::open(&database)?;
    let handle = catalog.handle();
    let mut cases = Vec::with_capacity(specs.len());
    let mut shifts = Vec::with_capacity(specs.len() * 3);
    for (case_idx, (codec, kind, days)) in specs.into_iter().enumerate() {
        let source_id = format!("front-{case_idx}");
        let stream_id = format!("{source_id}/main");
        let mut clips = Vec::with_capacity(3);
        for clip_idx in 0..3_i64 {
            let clip_dir = root.join(&source_id).join(format!("clip-{clip_idx}"));
            let (id, path) = write_media_for_source(&clip_dir, handle.clone(), codec, &source_id)?;
            let bytes = std::fs::read(&path)?;
            let (start, _) = media_interval_for_stream(&handle, &stream_id, &id, bytes.len())?;
            let target_start = FUTURE_EPOCH_MS + clip_idx * 2000;
            shifts.push((id.clone(), start, target_start));
            clips.push(Clip {
                id,
                path,
                bytes,
                start_ms: target_start,
            });
        }
        cases.push(MissingCase {
            codec,
            kind,
            days,
            source_id,
            stream_id,
            clips,
        });
    }
    drop(handle);
    catalog.shutdown();

    let shift_refs: Vec<_> = shifts
        .iter()
        .map(|(id, orig, target)| (id.as_str(), *orig, *target))
        .collect();
    pin_fixture_epochs(&database, &shift_refs)?;

    let mut catalog = RecordingCatalog::open(&database)?;
    catalog.wait_for_maintenance();
    let initial: Settings = toml::from_str("[default]\ncontinuous_days=1.0")?;
    reconcile_settings(&catalog.handle(), &initial)?;
    catalog.shutdown();

    for case in &cases {
        std::fs::remove_file(&case.clips[1].path)?;
        ensure!(
            !case.clips[1].path.exists(),
            "missing-media fixture still exists"
        );
    }

    let mut catalog = RecordingCatalog::open(&database)?;
    catalog.wait_for_maintenance();
    let handle = catalog.handle();
    let mut events = Vec::new();
    for case in &cases {
        if let Some(kind) = case.kind {
            events.push(event_for_source(
                &case.source_id,
                &format!("{}-{kind}", case.source_id),
                kind,
                case.clips[0].start_ms,
            ));
        }
        events.push(event_for_source(
            &case.source_id,
            &format!("{}-missing-source-person", case.source_id),
            "person",
            case.clips[1].start_ms,
        ));
    }
    handle.insert_events(events)?;
    let settings: Settings = toml::from_str(
        "[default]\ncontinuous_days=1.0\nmotion_days=7.0\n[default.events]\nperson=30.0",
    )?;
    reconcile_settings(&handle, &settings)?;

    let mut decode_targets = Vec::new();
    let mut decoded_payloads: Vec<&[u8]> = Vec::new();
    for case in &cases {
        verify_clip(&handle, &case.stream_id, &case.clips[0], case.days)?;
        verify_clip(&handle, &case.stream_id, &case.clips[2], 1)?;
        for surviving in [&case.clips[0], &case.clips[2]] {
            if !decoded_payloads.contains(&surviving.bytes.as_slice()) {
                decoded_payloads.push(surviving.bytes.as_slice());
                decode_targets.push(surviving.path.as_path());
            }
        }
        let missing = handle.media_fragments_in_range(
            &case.stream_id,
            case.clips[1].start_ms,
            case.clips[1].start_ms + 2000,
        )?;
        ensure!(
            !missing.is_empty()
                && missing
                    .iter()
                    .all(|fragment| fragment.recording_id == case.clips[1].id),
            "missing source replaced the original recording identity"
        );
        let export = export_fragment_ranges(
            &missing,
            case.clips[1].start_ms + 2000,
            &root.join(format!("{}-missing-export.mp4", case.source_id)),
            || false,
        );
        ensure!(
            export.is_err(),
            "missing source produced a successful export"
        );
        ensure!(
            !case.clips[1].path.exists(),
            "late evidence fabricated missing media"
        );
        println!(
            "missing-source codec={} available_producer={:?} surviving_files=2 exact_bytes=true missing_export_rejected=true",
            case.codec, case.kind
        );
    }
    std::thread::scope(|scope| -> Result<()> {
        let jobs: Vec<_> = decode_targets
            .into_iter()
            .map(|path| scope.spawn(move || decode(path)))
            .collect();
        for job in jobs {
            job.join().expect("decode thread panicked")?;
        }
        Ok(())
    })?;
    catalog.shutdown();
    std::fs::remove_dir_all(root)?;
    Ok(())
}
