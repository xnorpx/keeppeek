use crate::storage::catalog::{
    backfill_recording_coverage, catalog_coverage, initialize_schema, media_fragments_in_range,
};
use serde::Serialize;
use std::path::{Path, PathBuf};
use turso::transaction::TransactionBehavior;

const DAY_MS: i64 = 86_400_000;
const STREAMS: [&str; 2] = ["main", "sub"];
pub const BENCHMARK_FRAGMENTS_PER_RECORDING: u32 = 128;
const FRAGMENT_DURATION_MS: i64 = DAY_MS / BENCHMARK_FRAGMENTS_PER_RECORDING as i64;

#[derive(Debug, Clone)]
pub struct BenchmarkRecordingSeed {
    pub recording_id: String,
    pub stream_key: String,
    pub source_id: String,
    pub stream_id: String,
    pub path: PathBuf,
    pub started_at_ms: i64,
    pub file_len: u64,
    pub keyframe_offset: u64,
    pub keyframe_len: u64,
}

#[derive(Debug, Clone)]
pub struct EventKeyframeCorpusConfig {
    pub catalog_path: PathBuf,
    pub recordings: Vec<BenchmarkRecordingSeed>,
    pub target_bytes: u64,
    pub camera_count: u32,
    pub day_count: u32,
    pub start_time_ms: i64,
    pub batch_events: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct EventKeyframeCorpusSummary {
    pub logical_database_bytes: u64,
    pub recording_count: u64,
    pub fragment_count: u64,
    pub keyframe_count: u64,
    pub event_count: u64,
    pub event_keyframe_link_count: u64,
}

#[derive(Debug, Clone)]
pub struct RecordingCoverageCorpusConfig {
    pub catalog_path: PathBuf,
    pub camera_count: u32,
    pub day_count: u32,
    pub start_time_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordingCoverageBenchmarkReport {
    pub camera_count: u32,
    pub stream_count: usize,
    pub day_count: u32,
    pub fragment_count: u64,
    pub samples: usize,
    pub baseline_median_ms: f64,
    pub baseline_p95_ms: f64,
    pub snapshot_median_ms: f64,
    pub snapshot_p95_ms: f64,
    pub median_delta_percent: f64,
    pub retained_ranges: usize,
    pub retained_range_limit: usize,
    pub snapshot_owned_bytes: usize,
}

pub fn build_recording_coverage_corpus(
    config: &RecordingCoverageCorpusConfig,
) -> anyhow::Result<u64> {
    if config.camera_count == 0 || config.day_count == 0 {
        anyhow::bail!("recording coverage corpus requires at least one camera and day");
    }
    let mut recordings = Vec::with_capacity(
        usize::try_from(config.camera_count)?
            .saturating_mul(usize::try_from(config.day_count)?)
            .saturating_mul(STREAMS.len()),
    );
    for camera_index in 0..config.camera_count {
        for day_index in 0..config.day_count {
            for stream_id in STREAMS {
                let recording_id = benchmark_recording_id(camera_index, day_index, stream_id);
                recordings.push(BenchmarkRecordingSeed {
                    path: config
                        .catalog_path
                        .with_file_name(format!("{recording_id}.mp4")),
                    recording_id,
                    stream_key: format!("{}/{stream_id}", benchmark_camera_id(camera_index)),
                    source_id: benchmark_camera_id(camera_index),
                    stream_id: stream_id.to_owned(),
                    started_at_ms: config
                        .start_time_ms
                        .saturating_add(i64::from(day_index).saturating_mul(DAY_MS)),
                    file_len: 16 * 1_048_576,
                    keyframe_offset: 1_024,
                    keyframe_len: 32 * 1_024,
                });
            }
        }
    }
    if let Some(parent) = config.catalog_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if config.catalog_path.exists() {
        anyhow::bail!(
            "benchmark catalog already exists at {}",
            config.catalog_path.display()
        );
    }
    pollster::block_on(async {
        let path = path_text(&config.catalog_path)?;
        let database = turso::Builder::new_local(&path).build().await?;
        let mut connection = database.connect()?;
        initialize_schema(&connection).await?;
        connection
            .execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")
            .await?;
        insert_recordings(&mut connection, &recordings).await?;
        backfill_recording_coverage(&connection).await
    })?;
    Ok(u64::try_from(recordings.len())?
        .saturating_mul(u64::from(BENCHMARK_FRAGMENTS_PER_RECORDING)))
}

pub fn measure_recording_coverage(
    config: &RecordingCoverageCorpusConfig,
    samples: usize,
) -> anyhow::Result<RecordingCoverageBenchmarkReport> {
    if samples == 0 {
        anyhow::bail!("recording coverage benchmark requires at least one sample");
    }
    let end_ms = config
        .start_time_ms
        .saturating_add(i64::from(config.day_count).saturating_mul(DAY_MS));
    let window = config.start_time_ms..end_ms;
    pollster::block_on(async {
        let path = path_text(&config.catalog_path)?;
        let database = turso::Builder::new_local(&path).build().await?;
        let connection = database.connect()?;
        let _ = catalog_coverage(&connection, window.clone()).await?;
        let _ = materialized_coverage(&connection, config.camera_count, window.clone()).await?;
        let mut snapshot_samples = Vec::with_capacity(samples);
        let mut baseline_samples = Vec::with_capacity(samples);
        let mut retained_ranges = 0;
        let mut stream_count = 0;
        let mut fragment_count = 0;
        let mut snapshot_owned_bytes = 0;
        for _ in 0..samples {
            let started = std::time::Instant::now();
            let snapshot = catalog_coverage(&connection, window.clone()).await?;
            snapshot_samples.push(started.elapsed().as_nanos());
            retained_ranges = snapshot
                .streams
                .iter()
                .map(|stream| stream.ranges.len())
                .sum();
            stream_count = snapshot.streams.len();
            snapshot_owned_bytes = coverage_snapshot_owned_bytes(&snapshot);

            let started = std::time::Instant::now();
            fragment_count =
                materialized_coverage(&connection, config.camera_count, window.clone()).await?;
            baseline_samples.push(started.elapsed().as_nanos());
        }
        snapshot_samples.sort_unstable();
        baseline_samples.sort_unstable();
        let snapshot_median = percentile(&snapshot_samples, 50);
        let baseline_median = percentile(&baseline_samples, 50);
        Ok(RecordingCoverageBenchmarkReport {
            camera_count: config.camera_count,
            stream_count,
            day_count: config.day_count,
            fragment_count,
            samples,
            baseline_median_ms: nanos_ms(baseline_median),
            baseline_p95_ms: nanos_ms(percentile(&baseline_samples, 95)),
            snapshot_median_ms: nanos_ms(snapshot_median),
            snapshot_p95_ms: nanos_ms(percentile(&snapshot_samples, 95)),
            median_delta_percent: if baseline_median == 0 {
                0.0
            } else {
                (snapshot_median as f64 - baseline_median as f64) * 100.0 / baseline_median as f64
            },
            retained_ranges,
            retained_range_limit: usize::try_from(config.camera_count)?
                .saturating_mul(STREAMS.len())
                .saturating_mul(256),
            snapshot_owned_bytes,
        })
    })
}

fn coverage_snapshot_owned_bytes(
    snapshot: &crate::storage::catalog::CatalogCoverageSnapshot,
) -> usize {
    std::mem::size_of_val(snapshot)
        .saturating_add(
            snapshot
                .streams
                .capacity()
                .saturating_mul(std::mem::size_of::<
                    crate::storage::catalog::CatalogStreamCoverage,
                >()),
        )
        .saturating_add(snapshot.streams.iter().fold(0usize, |total, stream| {
            total
                .saturating_add(stream.stream_id.capacity())
                .saturating_add(stream.source_id.as_ref().map_or(0, String::capacity))
                .saturating_add(
                    stream
                        .logical_stream_id
                        .as_ref()
                        .map_or(0, String::capacity),
                )
                .saturating_add(
                    stream
                        .ranges
                        .capacity()
                        .saturating_mul(std::mem::size_of::<(i64, i64)>()),
                )
                .saturating_add(
                    stream
                        .buckets
                        .capacity()
                        .saturating_mul(std::mem::size_of::<
                            crate::storage::catalog::CatalogCoverageBucket,
                        >()),
                )
                .saturating_add(
                    stream
                        .deletions
                        .capacity()
                        .saturating_mul(std::mem::size_of::<
                            crate::storage::catalog::CatalogDeletionRange,
                        >()),
                )
        }))
}

async fn materialized_coverage(
    connection: &turso::Connection,
    camera_count: u32,
    window: std::ops::Range<i64>,
) -> anyhow::Result<u64> {
    let mut fragments = 0u64;
    for camera_index in 0..camera_count {
        for stream_id in STREAMS {
            let stream_key = format!("{}/{stream_id}", benchmark_camera_id(camera_index));
            fragments = fragments.saturating_add(u64::try_from(
                media_fragments_in_range(connection, &stream_key, window.start, window.end)
                    .await?
                    .len(),
            )?);
        }
    }
    Ok(fragments)
}

const fn percentile(sorted: &[u128], percentile: usize) -> u128 {
    let rank = sorted.len().saturating_mul(percentile).div_ceil(100);
    sorted[rank.saturating_sub(1)]
}

fn nanos_ms(value: u128) -> f64 {
    value as f64 / 1_000_000.0
}

pub fn build_event_keyframe_corpus(
    config: &EventKeyframeCorpusConfig,
) -> anyhow::Result<EventKeyframeCorpusSummary> {
    pollster::block_on(build_event_keyframe_corpus_async(config))
}

pub fn benchmark_event_id(index: u64) -> String {
    format!("event-{index:016x}")
}

async fn build_event_keyframe_corpus_async(
    config: &EventKeyframeCorpusConfig,
) -> anyhow::Result<EventKeyframeCorpusSummary> {
    validate_config(config)?;
    if let Some(parent) = config.catalog_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if config.catalog_path.exists() {
        anyhow::bail!(
            "benchmark catalog already exists at {}",
            config.catalog_path.display()
        );
    }

    let path = path_text(&config.catalog_path)?;
    let database = turso::Builder::new_local(&path).build().await?;
    let mut connection = database.connect()?;
    initialize_schema(&connection).await?;
    connection
        .execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")
        .await?;

    insert_recordings(&mut connection, &config.recordings).await?;

    let mut event_count = 0u64;
    let target_bytes = config.target_bytes.max(1);
    loop {
        insert_event_batch(&mut connection, config, event_count, config.batch_events).await?;
        event_count = event_count.saturating_add(config.batch_events);
        let logical_bytes = logical_database_bytes(&connection).await?;
        if event_count.is_multiple_of(config.batch_events.saturating_mul(10))
            || logical_bytes >= target_bytes
        {
            eprintln!(
                "seeded {event_count} events ({:.1} MiB logical database)",
                logical_bytes as f64 / 1_048_576.0
            );
        }
        if logical_bytes >= target_bytes {
            quick_check(&connection).await?;
            return Ok(EventKeyframeCorpusSummary {
                logical_database_bytes: logical_bytes,
                recording_count: config.recordings.len() as u64,
                fragment_count: (config.recordings.len() as u64)
                    .saturating_mul(u64::from(BENCHMARK_FRAGMENTS_PER_RECORDING)),
                keyframe_count: (config.recordings.len() as u64)
                    .saturating_mul(u64::from(BENCHMARK_FRAGMENTS_PER_RECORDING)),
                event_count,
                event_keyframe_link_count: event_count.saturating_mul(STREAMS.len() as u64),
            });
        }
    }
}

fn validate_config(config: &EventKeyframeCorpusConfig) -> anyhow::Result<()> {
    if config.camera_count == 0 || config.day_count == 0 {
        anyhow::bail!("benchmark corpus requires at least one camera and day");
    }
    if config.batch_events == 0 {
        anyhow::bail!("benchmark corpus event batch size must be positive");
    }
    let expected_recordings = usize::try_from(config.camera_count)?
        .checked_mul(usize::try_from(config.day_count)?)
        .and_then(|count| count.checked_mul(STREAMS.len()))
        .ok_or_else(|| anyhow::anyhow!("benchmark recording count overflows"))?;
    if config.recordings.len() != expected_recordings {
        anyhow::bail!(
            "benchmark corpus expected {expected_recordings} recordings, got {}",
            config.recordings.len()
        );
    }
    Ok(())
}

async fn insert_recordings(
    connection: &mut turso::Connection,
    recordings: &[BenchmarkRecordingSeed],
) -> anyhow::Result<()> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .await?;
    let mut recording_statement = transaction
        .prepare(
            "INSERT INTO recording_files (
                 id, stream_id, source_id, logical_stream_id,
                 started_at_ms, ended_at_ms, path,
                 init_offset, init_len, finalized, finalized_at_ms, file_bytes
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, 0, 1, ?6, ?8)",
        )
        .await?;
    let mut fragment_statement = transaction
        .prepare(
            "INSERT INTO recording_fragments (
                 recording_id, sequence, start_ms, duration_ms,
                 byte_offset, byte_len, random_access
             ) VALUES (?1, ?2, ?3, ?4, 0, ?5, 1)",
        )
        .await?;
    let mut keyframe_statement = transaction
        .prepare(
            "INSERT INTO recording_keyframes (
                 recording_id, fragment_sequence, byte_offset, byte_len
             ) VALUES (?1, ?2, ?3, ?4)",
        )
        .await?;
    for recording in recordings {
        let end_ms = recording.started_at_ms.saturating_add(DAY_MS);
        recording_statement
            .execute(turso::params![
                recording.recording_id.clone(),
                recording.stream_key.clone(),
                recording.source_id.clone(),
                recording.stream_id.clone(),
                recording.started_at_ms,
                end_ms,
                path_text(&recording.path)?,
                to_i64(recording.file_len, "benchmark recording length")?,
            ])
            .await?;
        for sequence in 1..=BENCHMARK_FRAGMENTS_PER_RECORDING {
            let fragment_start_ms = recording.started_at_ms.saturating_add(
                i64::from(sequence.saturating_sub(1)).saturating_mul(FRAGMENT_DURATION_MS),
            );
            fragment_statement
                .execute(turso::params![
                    recording.recording_id.clone(),
                    i64::from(sequence),
                    fragment_start_ms,
                    FRAGMENT_DURATION_MS,
                    to_i64(recording.file_len, "benchmark recording length")?,
                ])
                .await?;
            keyframe_statement
                .execute(turso::params![
                    recording.recording_id.clone(),
                    i64::from(sequence),
                    to_i64(recording.keyframe_offset, "benchmark keyframe offset")?,
                    to_i64(recording.keyframe_len, "benchmark keyframe length")?,
                ])
                .await?;
        }
    }
    drop(recording_statement);
    drop(fragment_statement);
    drop(keyframe_statement);
    transaction.commit().await?;
    Ok(())
}

async fn insert_event_batch(
    connection: &mut turso::Connection,
    config: &EventKeyframeCorpusConfig,
    first_event: u64,
    event_count: u64,
) -> anyhow::Result<()> {
    let transaction = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .await?;
    let mut event_statement = transaction
        .prepare(
            "INSERT INTO recording_events (
                 id, camera_id, stream, source, kind, start_time_ms,
                 end_time_ms, confidence, bbox_json, zone, thumbnail_filename
             ) VALUES (?1, ?2, NULL, 'camera', ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )
        .await?;
    let mut link_statement = transaction
        .prepare(
            "INSERT INTO recording_event_keyframes (
                 event_id, stream_id, recording_id, fragment_sequence
             ) VALUES (?1, ?2, ?3, ?4)",
        )
        .await?;
    let bucket_count = u64::from(config.camera_count) * u64::from(config.day_count);
    for index in first_event..first_event.saturating_add(event_count) {
        let bucket = index % bucket_count;
        let camera_index = u32::try_from(bucket % u64::from(config.camera_count))?;
        let day_index = u32::try_from(bucket / u64::from(config.camera_count))?;
        let event_id = benchmark_event_id(index);
        let camera_id = benchmark_camera_id(camera_index);
        let day_start_ms = config
            .start_time_ms
            .saturating_add(i64::from(day_index).saturating_mul(DAY_MS));
        let offset_ms = i64::try_from(splitmix64(index) % u64::try_from(DAY_MS - 60_000)?)?;
        let start_ms = day_start_ms.saturating_add(offset_ms);
        let end_ms = start_ms.saturating_add(30_000 + i64::try_from(index % 30_000)?);
        let event_type = match index % 5 {
            0 => "person",
            1 => "vehicle",
            _ => "motion",
        };
        let zone = benchmark_zone(index, camera_index, day_index);
        let thumbnail = format!("{event_id}.jpg");
        event_statement
            .execute(turso::params![
                event_id.clone(),
                camera_id,
                event_type,
                start_ms,
                end_ms,
                (index % 1_000) as f64 / 1_000.0,
                "[0.125,0.25,0.5,0.5]",
                zone,
                thumbnail,
            ])
            .await?;
        for stream_id in STREAMS {
            let fragment_sequence = offset_ms
                .checked_div(FRAGMENT_DURATION_MS)
                .and_then(|index| index.checked_add(1))
                .ok_or_else(|| anyhow::anyhow!("benchmark fragment sequence overflowed"))?;
            link_statement
                .execute(turso::params![
                    event_id.clone(),
                    stream_id,
                    benchmark_recording_id(camera_index, day_index, stream_id),
                    fragment_sequence,
                ])
                .await?;
        }
    }
    drop(event_statement);
    drop(link_statement);
    transaction.commit().await?;
    Ok(())
}

pub fn benchmark_recording_id(camera_index: u32, day_index: u32, stream_id: &str) -> String {
    format!("recording-{camera_index:03}-{day_index:02}-{stream_id}")
}

pub fn benchmark_camera_id(camera_index: u32) -> String {
    format!("camera-{camera_index:03}")
}

fn benchmark_zone(index: u64, camera_index: u32, day_index: u32) -> String {
    format!(
        "zone-{camera_index:03}-{day_index:02}-{index:016x}-{:016x}-{:016x}-{:016x}",
        splitmix64(index),
        splitmix64(index.wrapping_add(1)),
        splitmix64(index.wrapping_add(2)),
    )
}

const fn splitmix64(mut value: u64) -> u64 {
    value = value.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

async fn logical_database_bytes(connection: &turso::Connection) -> anyhow::Result<u64> {
    let page_count = pragma_u64(connection, "PRAGMA page_count").await?;
    let page_size = pragma_u64(connection, "PRAGMA page_size").await?;
    page_count
        .checked_mul(page_size)
        .ok_or_else(|| anyhow::anyhow!("benchmark database size overflows"))
}

async fn pragma_u64(connection: &turso::Connection, sql: &str) -> anyhow::Result<u64> {
    let mut rows = connection.query(sql, ()).await?;
    let row = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("{sql} returned no row"))?;
    let value = row.get::<i64>(0)?;
    u64::try_from(value).map_err(|_| anyhow::anyhow!("{sql} returned a negative value"))
}

async fn quick_check(connection: &turso::Connection) -> anyhow::Result<()> {
    let mut rows = connection.query("PRAGMA quick_check", ()).await?;
    let result = rows
        .next()
        .await?
        .ok_or_else(|| anyhow::anyhow!("database quick check returned no row"))?
        .get::<String>(0)?;
    if result != "ok" {
        anyhow::bail!("database quick check failed: {result}");
    }
    Ok(())
}

fn path_text(path: &Path) -> anyhow::Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("benchmark path is not valid UTF-8: {}", path.display()))
}

fn to_i64(value: u64, name: &str) -> anyhow::Result<i64> {
    i64::try_from(value).map_err(|_| anyhow::anyhow!("{name} exceeds Turso INTEGER range"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{
        CatalogFragment, CatalogKeyframe, CatalogRecording, EventKeyframeLookup, RecordingCatalog,
        RecordingCatalogHandle,
        catalog::{
            authority,
            locations::{
                Allocation, Capacity, Growth, Kind, Materialization, Object, Publication, Reply,
                Request, moves::Page,
            },
        },
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    use std::time::{Duration, Instant};

    #[test]
    fn builds_a_small_production_schema_corpus() {
        let root = std::env::temp_dir().join(format!(
            "keeppeek-event-keyframe-corpus-{}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let recordings = ["main", "sub"]
            .into_iter()
            .map(|stream_id| {
                let path = root.join(format!("{stream_id}.mp4"));
                std::fs::write(&path, b"header-encoded-keyframe-trailer").unwrap();
                BenchmarkRecordingSeed {
                    recording_id: benchmark_recording_id(0, 0, stream_id),
                    stream_key: format!("camera-000/{stream_id}"),
                    source_id: "camera-000".to_owned(),
                    stream_id: stream_id.to_owned(),
                    path,
                    started_at_ms: 1_000,
                    file_len: 31,
                    keyframe_offset: 7,
                    keyframe_len: 16,
                }
            })
            .collect();
        let catalog_path = root.join("catalog.db");
        let summary = build_event_keyframe_corpus(&EventKeyframeCorpusConfig {
            catalog_path: catalog_path.clone(),
            recordings,
            target_bytes: 1,
            camera_count: 1,
            day_count: 1,
            start_time_ms: 1_000,
            batch_events: 10,
        })
        .unwrap();
        assert!(summary.logical_database_bytes > 0);
        assert_eq!(summary.recording_count, 2);
        assert_eq!(summary.fragment_count, 256);
        assert_eq!(summary.keyframe_count, 256);
        assert_eq!(summary.event_count, 10);
        assert_eq!(summary.event_keyframe_link_count, 20);

        let catalog = RecordingCatalog::open(&catalog_path).unwrap();
        let lookup = EventKeyframeLookup::new(catalog.handle());
        let keyframe = lookup
            .read(&benchmark_event_id(0), "main")
            .unwrap()
            .unwrap();
        assert_eq!(keyframe.bytes, b"encoded-keyframe");
        drop(lookup);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }

    async fn seed_workload_allocations_and_files(
        conn: &turso::Connection,
        vol_root_str: &str,
        policy: &str,
    ) {
        let mut s_alloc = conn
            .prepare(
                "INSERT INTO storage_volume_allocations(operation,kind,object_id,volume_id,generation,relative_key,destination_path,bytes,intent_bytes,state,file_identity,digest,location_revision)
                 VALUES (?1,'recording',?2,'v1',1,?3,?4,1024,1024,'published','fid',?5,1)",
            )
            .await
            .unwrap();
        let mut s_arch = conn
            .prepare(
                "INSERT INTO storage_volume_archives(id,operation,policy,done) VALUES (?1,?2,?3,1)",
            )
            .await
            .unwrap();
        let mut s_rec = conn
            .prepare(
                "INSERT INTO recording_files(id,stream_id,source_id,logical_stream_id,started_at_ms,ended_at_ms,path,init_offset,init_len,finalized,finalized_at_ms,file_bytes)
                 VALUES (?1,'cam-0/main','cam-0','main',?2,?3,?4,0,100,1,?3,1024)",
            )
            .await
            .unwrap();
        let digest = vec![7_u8; 32];
        for i in 0..2_000_i64 {
            let (op, rec, rel) = (
                format!("seed-op-{i:05}"),
                format!("seed-rec-{i:05}"),
                format!("f{i:05}.mp4"),
            );
            let dest = format!("{vol_root_str}/{rel}");
            let (start, end) = (i * 10_000, i * 10_000 + 10_000);
            s_alloc
                .execute(turso::params![
                    op.as_str(),
                    rec.as_str(),
                    rel.as_str(),
                    dest.as_str(),
                    digest.clone()
                ])
                .await
                .unwrap();
            s_arch
                .execute([format!("arch-{i:05}").as_str(), op.as_str(), policy])
                .await
                .unwrap();
            s_rec
                .execute(turso::params![rec.as_str(), start, end, dest.as_str()])
                .await
                .unwrap();
        }
    }

    async fn seed_workload_coverage_and_recovery(conn: &turso::Connection) {
        let mut s_cov_f = conn
            .prepare("INSERT INTO recording_coverage_files(recording_id,stream_id,source_id,logical_stream_id,fragment_count,fragment_bytes,coverage_ms,committed_at_ms) VALUES (?1,'cam-0/main','cam-0','main',10,1024,10000,?2)")
            .await
            .unwrap();
        let mut s_cov_r = conn
            .prepare("INSERT INTO recording_coverage_ranges(recording_id,start_ms,end_ms) VALUES (?1,?2,?3)")
            .await
            .unwrap();
        let mut s_recov = conn
            .prepare("INSERT INTO storage_recording_recovery(operation,recording_id,mode,original_bytes,retained_bytes,last_sequence,file_identity,digest,complete,acknowledged) VALUES (?1,?2,'seal',1024,1024,1,'fid',?3,1,1)")
            .await
            .unwrap();
        let digest = vec![7_u8; 32];
        for i in 0..2_000_i64 {
            let (op, rec) = (format!("seed-op-{i:05}"), format!("seed-rec-{i:05}"));
            let (start, end) = (i * 10_000, i * 10_000 + 10_000);
            s_cov_f
                .execute(turso::params![rec.as_str(), end])
                .await
                .unwrap();
            s_cov_r
                .execute(turso::params![rec.as_str(), start, end])
                .await
                .unwrap();
            if i < 100 {
                s_recov
                    .execute(turso::params![op.as_str(), rec.as_str(), digest.clone()])
                    .await
                    .unwrap();
            }
        }
    }

    async fn seed_workload_fragments_and_events(conn: &turso::Connection) {
        let mut s_frag = conn
            .prepare("INSERT INTO recording_fragments(recording_id,sequence,start_ms,duration_ms,byte_offset,byte_len,random_access) VALUES (?1,?2,?3,1000,?4,100,1)")
            .await
            .unwrap();
        let mut s_kf = conn
            .prepare("INSERT INTO recording_keyframes(recording_id,fragment_sequence,byte_offset,byte_len) VALUES (?1,?2,?3,64)")
            .await
            .unwrap();
        let mut s_evt = conn
            .prepare("INSERT INTO recording_events(id,camera_id,stream,source,kind,start_time_ms,end_time_ms,payload_json) VALUES (?1,'cam-0','cam-0/main','motion','person',?2,?3,'{}')")
            .await
            .unwrap();
        for i in 0..2_000_i64 {
            let rec = format!("seed-rec-{i:05}");
            let start = i * 10_000;
            for seq in 0..10_i64 {
                s_frag
                    .execute(turso::params![
                        rec.as_str(),
                        seq,
                        start + seq * 1000,
                        100 + seq * 100
                    ])
                    .await
                    .unwrap();
                s_kf.execute(turso::params![rec.as_str(), seq, 100 + seq * 100])
                    .await
                    .unwrap();
            }
        }
        for e in 0..200_i64 {
            s_evt
                .execute(turso::params![
                    format!("evt-{e:04}"),
                    e * 100_000,
                    e * 100_000 + 5_000
                ])
                .await
                .unwrap();
        }
    }

    fn seed_workload_corpus(db_path: &Path, vol_root: &Path) {
        let mut lease = authority::Lease::acquire(db_path).unwrap();
        let conn = lease.connect().unwrap();
        let vol_root_str = vol_root.to_string_lossy().replace('\\', "/");
        let policy = "{\"tier\":\"default\",\"rule\":\"standard\",\"padding\":\"".to_owned()
            + &"x".repeat(400)
            + "\"}";
        pollster::block_on(async {
            conn.execute_batch("BEGIN IMMEDIATE").await.unwrap();
            conn.execute(
                "INSERT INTO storage_volume_bindings(id,generation,root,filesystem,root_identity,writable,minimum_free_bytes)
                 VALUES ('v1',1,?1,'ntfs','vol-1',1,0)",
                [vol_root_str.as_str()],
            )
            .await
            .unwrap();
            seed_workload_allocations_and_files(&conn, &vol_root_str, &policy).await;
            seed_workload_coverage_and_recovery(&conn).await;
            seed_workload_fragments_and_events(&conn).await;
            conn.execute_batch("COMMIT").await.unwrap();
        });
    }

    fn report_percentiles(name: &str, samples: &mut [Duration]) {
        samples.sort_unstable();
        let total: Duration = samples.iter().sum();
        let p50 = samples[samples.len() / 2];
        let p95 = samples[(samples.len() * 95) / 100];
        eprintln!(
            "  {name:24}: count={:4} total={total:?} p50={p50:?} p95={p95:?}",
            samples.len()
        );
    }

    fn bench_capacity(handle: &RecordingCatalogHandle) -> Capacity {
        Capacity {
            ledger_revision: match handle.volume_location(Request::Revision).unwrap() {
                Reply::Revision(rev) => rev,
                _ => unreachable!(),
            },
            observed_at: Instant::now(),
            available_bytes: 100_000_000_000,
            filesystem: "ntfs".into(),
            root_identity: "vol-1".into(),
        }
    }

    fn insert_benchmark_fragments(
        handle: &RecordingCatalogHandle,
        rec: &str,
        index: u64,
        batch_t: &mut Vec<Duration>,
    ) {
        for b in 0..10_u64 {
            let items = (0..2_u64)
                .map(|k| {
                    let seq = b * 2 + k;
                    let start = 50_000_000
                        + i64::try_from(index).unwrap() * 20_000
                        + i64::try_from(seq).unwrap() * 1000;
                    (
                        CatalogFragment {
                            recording_id: rec.to_owned(),
                            sequence: seq,
                            start_ms: start,
                            duration_ms: 1000,
                            byte_offset: 100 + seq * 100,
                            byte_len: 100,
                            random_access: true,
                        },
                        CatalogKeyframe {
                            recording_id: rec.to_owned(),
                            fragment_sequence: seq,
                            byte_offset: 100 + seq * 100,
                            byte_len: 64,
                        },
                    )
                })
                .collect();
            let t = Instant::now();
            handle.insert_fragments_with_keyframes(items).unwrap();
            batch_t.push(t.elapsed());
        }
    }

    #[derive(Default)]
    struct LifecycleSamples {
        wall: Duration,
        reserve: Vec<Duration>,
        upsert: Vec<Duration>,
        grow: Vec<Duration>,
        materialize: Vec<Duration>,
        batch: Vec<Duration>,
        finalize: Vec<Duration>,
        usage: Vec<Duration>,
        legacy: Vec<Duration>,
    }

    fn bench_prepare_recording(
        handle: &RecordingCatalogHandle,
        vol_root: &Path,
        index: u64,
        op: &str,
        rec: &str,
        samples: &mut LifecycleSamples,
    ) {
        let rel = format!("bench-{index:04}.mp4");
        let t = Instant::now();
        handle
            .volume_location(Request::Reserve(Allocation {
                operation: op.to_owned(),
                object: Object {
                    kind: Kind::Recording,
                    id: rec.to_owned(),
                },
                volume: "v1".into(),
                generation: 1,
                relative_key: rel.clone(),
                bytes: 512,
                capacity: bench_capacity(handle),
            }))
            .unwrap();
        samples.reserve.push(t.elapsed());
        let t = Instant::now();
        handle
            .upsert_recording(CatalogRecording {
                id: rec.to_owned(),
                stream_id: "cam-0/main".into(),
                source_id: Some("cam-0".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: 50_000_000 + i64::try_from(index).unwrap() * 20_000,
                ended_at_ms: None,
                path: vol_root.join(&rel).to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 100,
                finalized: false,
            })
            .unwrap();
        samples.upsert.push(t.elapsed());
    }

    fn run_single_lifecycle_iteration(
        handle: &RecordingCatalogHandle,
        vol_root: &Path,
        index: u64,
        samples: &mut LifecycleSamples,
    ) {
        let (op, rec) = (
            format!("bench-op-{index:04}"),
            format!("bench-rec-{index:04}"),
        );
        bench_prepare_recording(handle, vol_root, index, &op, &rec, samples);
        let t = Instant::now();
        handle
            .volume_location(Request::Grow(Growth {
                operation: op.clone(),
                bytes: 4096,
                capacity: bench_capacity(handle),
            }))
            .unwrap();
        samples.grow.push(t.elapsed());
        let t = Instant::now();
        handle
            .volume_location(Request::Materialize(Materialization {
                operation: op.clone(),
                bytes: 2048,
                file_identity: format!("fid-{index}"),
            }))
            .unwrap();
        samples.materialize.push(t.elapsed());
        insert_benchmark_fragments(handle, &rec, index, &mut samples.batch);
        let t = Instant::now();
        handle
            .volume_location(Request::Finalize(Publication {
                operation: op,
                bytes: 2048,
                file_identity: format!("fid-{index}"),
                digest: [9_u8; 32],
            }))
            .unwrap();
        samples.finalize.push(t.elapsed());
        let t = Instant::now();
        handle
            .volume_location_read_only_retried(Request::Usage, None)
            .unwrap();
        samples.usage.push(t.elapsed());
        let t = Instant::now();
        assert_eq!(handle.legacy_recording_bytes().unwrap(), 0);
        samples.legacy.push(t.elapsed());
    }

    fn run_lifecycle_benchmark(
        handle: &RecordingCatalogHandle,
        vol_root: &Path,
    ) -> LifecycleSamples {
        let mut samples = LifecycleSamples::default();
        let started = Instant::now();
        for i in 0..50_u64 {
            run_single_lifecycle_iteration(handle, vol_root, i, &mut samples);
        }
        samples.wall = started.elapsed();
        samples
    }

    fn run_read_benchmark(handle: &RecordingCatalogHandle) {
        let (mut pending_t, mut stats_t, mut lookup_t) = (Vec::new(), Vec::new(), Vec::new());
        for _ in 0..20 {
            let t = Instant::now();
            handle
                .volume_location_read_only_retried(
                    Request::PendingMoves(Page {
                        after: None,
                        limit: 64,
                        include_terminal: false,
                    }),
                    None,
                )
                .unwrap();
            pending_t.push(t.elapsed());
            let t = Instant::now();
            handle.stats().unwrap();
            stats_t.push(t.elapsed());
        }
        for i in 0..100 {
            let t = Instant::now();
            handle
                .volume_location_read_only_retried(
                    Request::Lookup(Object {
                        kind: Kind::Recording,
                        id: format!("seed-rec-{:05}", i % 100),
                    }),
                    None,
                )
                .unwrap();
            lookup_t.push(t.elapsed());
        }
        report_percentiles("PendingMoves(64)", &mut pending_t);
        report_percentiles("Stats", &mut stats_t);
        report_percentiles("Lookup", &mut lookup_t);
    }

    fn run_concurrent_read_mix(handle: &RecordingCatalogHandle) {
        let reader_handle = handle.clone();
        let stop_reader = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_reader);
        let reader_join = std::thread::spawn(move || {
            let mut ops = 0_u64;
            while !stop_clone.load(Ordering::Relaxed) {
                let _ = reader_handle.volume_location_read_only_retried(
                    Request::PendingMoves(Page {
                        after: None,
                        limit: 64,
                        include_terminal: false,
                    }),
                    None,
                );
                let _ = reader_handle.volume_location_read_only_retried(Request::Usage, None);
                let _ = reader_handle.volume_location_read_only_retried(
                    Request::Lookup(Object {
                        kind: Kind::Recording,
                        id: "seed-rec-00001".into(),
                    }),
                    None,
                );
                ops += 3;
            }
            ops
        });
        let started = Instant::now();
        let mut concurrent_batch_t = Vec::new();
        for b in 0..200_u64 {
            let items = (0..2_u64)
                .map(|k| {
                    let seq = 100 + b * 2 + k;
                    let start = 90_000_000 + i64::try_from(b * 2 + k).unwrap() * 1000;
                    (
                        CatalogFragment {
                            recording_id: "bench-rec-0000".into(),
                            sequence: seq,
                            start_ms: start,
                            duration_ms: 1000,
                            byte_offset: 100 + k * 100,
                            byte_len: 100,
                            random_access: true,
                        },
                        CatalogKeyframe {
                            recording_id: "bench-rec-0000".into(),
                            fragment_sequence: seq,
                            byte_offset: 100 + k * 100,
                            byte_len: 64,
                        },
                    )
                })
                .collect();
            let t = Instant::now();
            handle.insert_fragments_with_keyframes(items).unwrap();
            concurrent_batch_t.push(t.elapsed());
        }
        let wall = started.elapsed();
        stop_reader.store(true, Ordering::Relaxed);
        let reader_ops = reader_join.join().unwrap();
        eprintln!("  concurrent_200_batches: wall={wall:?}, concurrent_reader_ops={reader_ops}");
        report_percentiles("ConcurrentFragBatch(2)", &mut concurrent_batch_t);
    }

    #[test]
    #[ignore = "profiling benchmark; run explicitly in --release with --ignored --nocapture"]
    fn turso_workload_profile_benchmark() {
        let root =
            std::env::temp_dir().join(format!("turso-workload-bench-{}", rand::random::<u64>()));
        let db_path = root.join("catalog.db");
        let vol_root = root.join("media");
        std::fs::create_dir_all(&vol_root).unwrap();
        RecordingCatalog::open(&db_path).unwrap().shutdown();
        seed_workload_corpus(&db_path, &vol_root);

        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        let mut samples = run_lifecycle_benchmark(&handle, &vol_root);
        eprintln!("=== WORKLOAD PROFILE REPORT (2000 seed recs, 20000 frags, 2000 archives) ===");
        eprintln!("  lifecycle_wall (50 recs): {:?}", samples.wall);
        report_percentiles("Reserve", &mut samples.reserve);
        report_percentiles("UpsertRecording", &mut samples.upsert);
        report_percentiles("Grow", &mut samples.grow);
        report_percentiles("Materialize", &mut samples.materialize);
        report_percentiles("InsertFragBatch(2)", &mut samples.batch);
        report_percentiles("Finalize", &mut samples.finalize);
        report_percentiles("Usage", &mut samples.usage);
        report_percentiles("LegacyRecordingBytes", &mut samples.legacy);
        run_read_benchmark(&handle);
        run_concurrent_read_mix(&handle);

        drop(handle);
        catalog.shutdown();
        std::fs::remove_dir_all(root).unwrap();
    }
}
