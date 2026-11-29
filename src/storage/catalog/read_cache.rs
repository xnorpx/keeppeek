use super::{CatalogRecording, CatalogStats, DAY_MS};
use crate::operational_events::OperationalEvent;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicU64, Ordering},
    },
};

const READ_CACHE_MAX_STREAMS: usize = 256;
pub(super) const READ_CACHE_MAX_RANGES_PER_STREAM: usize = 131_072;
const READ_CACHE_MAX_DAY_BUCKETS_PER_STREAM: usize = 4_096;
const READ_CACHE_MAX_OPEN_SPANS_PER_STREAM: usize = 64;

#[derive(Clone, Default)]
pub(super) struct CachedStreamTimeline {
    pub(super) ranges: Vec<(i64, i64)>,
    pub(super) day_buckets_ready: bool,
    pub(super) finalized_day_buckets: BTreeMap<i64, i64>,
    pub(super) open_file_spans: BTreeMap<String, (i64, Option<i64>)>,
}

/// Bounded in-memory read cache for catalog timelines, day availability, stats, and open alerts.
/// All SQL queries run outside cache locks; mutations bump generation counters monotonically.
pub(super) struct CatalogReadCache {
    stats_generation: AtomicU64,
    stats: Mutex<Option<(u64, CatalogStats)>>,
    operational_events_generation: AtomicU64,
    open_operational_events: Mutex<Option<(u64, Vec<OperationalEvent>)>>,
    timeline_epoch: AtomicU64,
    timelines: RwLock<HashMap<String, CachedStreamTimeline>>,
}

impl Default for CatalogReadCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CatalogReadCache {
    pub(super) fn new() -> Self {
        Self {
            stats_generation: AtomicU64::new(1),
            stats: Mutex::new(None),
            operational_events_generation: AtomicU64::new(1),
            open_operational_events: Mutex::new(None),
            timeline_epoch: AtomicU64::new(1),
            timelines: RwLock::new(HashMap::new()),
        }
    }

    pub(super) fn stats_generation(&self) -> u64 {
        self.stats_generation.load(Ordering::Acquire)
    }

    pub(super) fn cached_stats(&self) -> Option<CatalogStats> {
        let generation = self.stats_generation.load(Ordering::Acquire);
        let guard = self
            .stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|(cached_generation, _)| *cached_generation == generation)
            .map(|(_, stats)| stats.clone())
    }

    pub(super) fn store_stats(&self, expected_generation: u64, value: CatalogStats) {
        let mut guard = self
            .stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.stats_generation.load(Ordering::Acquire) == expected_generation {
            *guard = Some((expected_generation, value));
        }
    }

    pub(super) fn invalidate_stats(&self) {
        self.stats_generation.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    pub(super) fn operational_events_generation(&self) -> u64 {
        self.operational_events_generation.load(Ordering::Acquire)
    }

    pub(super) fn cached_open_operational_events(&self) -> Option<Vec<OperationalEvent>> {
        let generation = self.operational_events_generation.load(Ordering::Acquire);
        let guard = self
            .open_operational_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|(cached_generation, _)| *cached_generation == generation)
            .map(|(_, events)| events.clone())
    }

    pub(super) fn store_open_operational_events(
        &self,
        expected_generation: u64,
        events: Vec<OperationalEvent>,
    ) {
        let mut guard = self
            .open_operational_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.operational_events_generation.load(Ordering::Acquire) == expected_generation {
            *guard = Some((expected_generation, events));
        }
    }

    pub(super) fn invalidate_open_operational_events(&self) {
        self.operational_events_generation
            .fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .open_operational_events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    pub(super) fn timeline_epoch(&self) -> u64 {
        self.timeline_epoch.load(Ordering::Acquire)
    }

    pub(super) fn timeline_ranges(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Option<Vec<(i64, i64)>> {
        if start_ms >= end_ms {
            return Some(Vec::new());
        }
        let timelines = self
            .timelines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = timelines.get(stream_id)?;
        Some(slice_ranges(&stream.ranges, start_ms, end_ms))
    }

    pub(super) fn day_availability_ranges(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Option<Vec<(i64, i64)>> {
        if start_ms >= end_ms {
            return Some(Vec::new());
        }
        let timelines = self
            .timelines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = timelines.get(stream_id)?;
        if !stream.day_buckets_ready {
            return None;
        }
        Some(compute_day_buckets(
            &stream.finalized_day_buckets,
            &stream.open_file_spans,
            start_ms,
            end_ms,
        ))
    }

    pub(super) fn store_warm_timelines(
        &self,
        expected_epoch: u64,
        streams: HashMap<String, CachedStreamTimeline>,
    ) {
        if streams.len() > READ_CACHE_MAX_STREAMS {
            return;
        }
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.timeline_epoch.load(Ordering::Acquire) != expected_epoch {
            return;
        }
        for (stream_id, timeline) in streams {
            if stream_within_bounds(&timeline) && guard.len() < READ_CACHE_MAX_STREAMS {
                guard.insert(stream_id, timeline);
            }
        }
    }

    pub(super) fn store_stream_timeline(
        &self,
        expected_epoch: u64,
        stream_id: String,
        timeline: CachedStreamTimeline,
    ) {
        if !stream_within_bounds(&timeline) {
            return;
        }
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.timeline_epoch.load(Ordering::Acquire) != expected_epoch {
            return;
        }
        if guard.contains_key(&stream_id) || guard.len() < READ_CACHE_MAX_STREAMS {
            guard.insert(stream_id, timeline);
        }
    }

    pub(super) fn record_fragments(
        &self,
        stream_id: Option<&str>,
        fragments: &[(i64, i64, u64)],
        force_invalidate_stream: bool,
    ) {
        if fragments.is_empty() {
            return;
        }
        // Keep CatalogStats fresh in place when fragment inserts do not alter file rows.
        self.record_fragment_stats(fragments);
        if force_invalidate_stream {
            self.timeline_epoch.fetch_add(1, Ordering::AcqRel);
            if let Some(stream_id) = stream_id {
                let mut guard = self
                    .timelines
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.remove(stream_id);
            } else {
                self.clear_timelines();
            }
            return;
        }
        let Some(stream_id) = stream_id else {
            return;
        };
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.timeline_epoch.fetch_add(1, Ordering::AcqRel);
        let Some(stream) = guard.get_mut(stream_id) else {
            return;
        };
        for &(start_ms, end_ms, _) in fragments {
            if end_ms > start_ms {
                insert_coalesced_range(&mut stream.ranges, start_ms, end_ms);
            }
        }
        if stream.ranges.len() > READ_CACHE_MAX_RANGES_PER_STREAM {
            guard.remove(stream_id);
        }
    }

    pub(super) fn on_upsert_recording(&self, recording: &CatalogRecording) {
        self.invalidate_stats();
        self.timeline_epoch.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stream) = guard.get_mut(&recording.stream_id) else {
            return;
        };
        if recording.finalized {
            stream.open_file_spans.remove(&recording.id);
            if stream.day_buckets_ready {
                let ended = recording.ended_at_ms.unwrap_or(recording.started_at_ms);
                insert_day_bucket(
                    &mut stream.finalized_day_buckets,
                    recording.started_at_ms,
                    ended,
                );
                if stream.finalized_day_buckets.len() > READ_CACHE_MAX_DAY_BUCKETS_PER_STREAM {
                    guard.remove(&recording.stream_id);
                }
            }
            return;
        }
        stream.open_file_spans.insert(
            recording.id.clone(),
            (recording.started_at_ms, recording.ended_at_ms),
        );
        if stream.open_file_spans.len() > READ_CACHE_MAX_OPEN_SPANS_PER_STREAM {
            guard.remove(&recording.stream_id);
        }
    }

    pub(super) fn on_finalize_recording(
        &self,
        stream_id: &str,
        recording_id: &str,
        started_at_ms: i64,
        ended_at_ms: Option<i64>,
    ) {
        self.invalidate_stats();
        self.timeline_epoch.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(stream) = guard.get_mut(stream_id) else {
            return;
        };
        stream.open_file_spans.remove(recording_id);
        if let Some(ended) = ended_at_ms
            && stream.day_buckets_ready
        {
            insert_day_bucket(&mut stream.finalized_day_buckets, started_at_ms, ended);
            if stream.finalized_day_buckets.len() > READ_CACHE_MAX_DAY_BUCKETS_PER_STREAM {
                guard.remove(stream_id);
            }
        } else if ended_at_ms.is_none() {
            stream.day_buckets_ready = false;
            stream.finalized_day_buckets.clear();
        }
    }

    pub(super) fn invalidate_all(&self) {
        self.invalidate_stats();
        self.timeline_epoch.fetch_add(1, Ordering::AcqRel);
        self.clear_timelines();
    }

    fn clear_timelines(&self) {
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }

    fn record_fragment_stats(&self, fragments: &[(i64, i64, u64)]) {
        let mut min_start = i64::MAX;
        let mut max_end = i64::MIN;
        let mut total_bytes = 0u64;
        for &(start_ms, end_ms, byte_len) in fragments {
            min_start = min_start.min(start_ms);
            max_end = max_end.max(end_ms);
            total_bytes = total_bytes.saturating_add(byte_len);
        }
        let count = u64::try_from(fragments.len()).unwrap_or(u64::MAX);
        let generation = self.stats_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let mut guard = self
            .stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_generation, cached)) = guard.as_mut() {
            if *cached_generation + 1 == generation {
                cached.fragments = cached.fragments.saturating_add(count);
                cached.fragment_bytes = cached.fragment_bytes.saturating_add(total_bytes);
                cached.oldest_recording_at_ms = Some(
                    cached
                        .oldest_recording_at_ms
                        .map_or(min_start, |prev| prev.min(min_start)),
                );
                cached.newest_recording_at_ms = Some(
                    cached
                        .newest_recording_at_ms
                        .map_or(max_end, |prev| prev.max(max_end)),
                );
                *cached_generation = generation;
            } else {
                *guard = None;
            }
        }
    }
}

pub(super) fn stream_within_bounds(timeline: &CachedStreamTimeline) -> bool {
    timeline.ranges.len() <= READ_CACHE_MAX_RANGES_PER_STREAM
        && timeline.finalized_day_buckets.len() <= READ_CACHE_MAX_DAY_BUCKETS_PER_STREAM
        && timeline.open_file_spans.len() <= READ_CACHE_MAX_OPEN_SPANS_PER_STREAM
}

pub(super) fn slice_ranges(ranges: &[(i64, i64)], start_ms: i64, end_ms: i64) -> Vec<(i64, i64)> {
    if start_ms >= end_ms || ranges.is_empty() {
        return Vec::new();
    }
    let first = ranges.partition_point(|&(_, range_end)| range_end <= start_ms);
    let mut output = Vec::new();
    for &(range_start, range_end) in &ranges[first..] {
        if range_start >= end_ms {
            break;
        }
        let clamped_start = range_start.max(start_ms);
        let clamped_end = range_end.min(end_ms);
        if clamped_end > clamped_start {
            output.push((clamped_start, clamped_end));
        }
    }
    output
}

pub(super) fn insert_coalesced_range(ranges: &mut Vec<(i64, i64)>, start_ms: i64, end_ms: i64) {
    if end_ms <= start_ms {
        return;
    }
    // Fast path: live fragments arrive monotonically at the tail.
    if let Some(last) = ranges.last_mut()
        && start_ms >= last.0
    {
        if start_ms <= last.1 {
            last.1 = last.1.max(end_ms);
        } else {
            ranges.push((start_ms, end_ms));
        }
        return;
    }
    let insert_at = ranges.partition_point(|&(existing_start, _)| existing_start < start_ms);
    let mut merged_start = start_ms;
    let mut merged_end = end_ms;
    let mut erase_start = insert_at;
    if insert_at > 0 && ranges[insert_at - 1].1 >= merged_start {
        erase_start = insert_at - 1;
        merged_start = merged_start.min(ranges[erase_start].0);
        merged_end = merged_end.max(ranges[erase_start].1);
    }
    let mut erase_end = insert_at;
    while erase_end < ranges.len() && ranges[erase_end].0 <= merged_end {
        merged_end = merged_end.max(ranges[erase_end].1);
        erase_end += 1;
    }
    ranges.splice(erase_start..erase_end, [(merged_start, merged_end)]);
}

pub(super) fn insert_day_bucket(
    buckets: &mut BTreeMap<i64, i64>,
    started_at_ms: i64,
    ended_at_ms: i64,
) {
    let bucket_start = sql_bucket_floor(started_at_ms, DAY_MS);
    let bucket_end = sql_bucket_ceil(ended_at_ms, DAY_MS);
    buckets
        .entry(bucket_start)
        .and_modify(|existing| *existing = (*existing).max(bucket_end))
        .or_insert(bucket_end);
}

fn compute_day_buckets(
    finalized: &BTreeMap<i64, i64>,
    open_spans: &BTreeMap<String, (i64, Option<i64>)>,
    start_ms: i64,
    end_ms: i64,
) -> Vec<(i64, i64)> {
    let mut result: BTreeMap<i64, i64> = BTreeMap::new();
    for (&raw_bucket_start, &raw_bucket_end) in finalized {
        if raw_bucket_start < end_ms && raw_bucket_end > start_ms {
            let bucket_start = raw_bucket_start.max(start_ms);
            let bucket_end = raw_bucket_end.min(end_ms);
            result
                .entry(bucket_start)
                .and_modify(|existing| *existing = (*existing).max(bucket_end))
                .or_insert(bucket_end);
        }
    }
    for &(span_start, span_end) in open_spans.values() {
        let effective_end = span_end.unwrap_or(end_ms);
        if span_start < end_ms && effective_end > start_ms {
            let bucket_start = sql_bucket_floor(span_start, DAY_MS).max(start_ms);
            let bucket_end = sql_bucket_ceil(effective_end, DAY_MS).min(end_ms);
            result
                .entry(bucket_start)
                .and_modify(|existing| *existing = (*existing).max(bucket_end))
                .or_insert(bucket_end);
        }
    }
    result.into_iter().collect()
}

const fn sql_bucket_floor(value: i64, bucket: i64) -> i64 {
    (value / bucket).saturating_mul(bucket)
}

fn sql_bucket_ceil(value: i64, bucket: i64) -> i64 {
    let adjusted = i128::from(value) + i128::from(bucket) - 1;
    let bucketed = (adjusted / i128::from(bucket)) * i128::from(bucket);
    i64::try_from(bucketed).unwrap_or(i64::MAX)
}

pub(super) async fn warm_read_cache(connection: &turso::Connection, cache: &CatalogReadCache) {
    let timeline_epoch = cache.timeline_epoch();
    if let Ok(Some(streams)) = load_all_stream_timelines(connection).await {
        cache.store_warm_timelines(timeline_epoch, streams);
    }
    let stats_gen = cache.stats_generation();
    if let Ok(stats) = super::catalog_stats(connection).await {
        cache.store_stats(stats_gen, stats);
    }
    let op_gen = cache.operational_events_generation();
    if let Ok(events) = super::open_operational_events(connection).await {
        cache.store_open_operational_events(op_gen, events);
    }
}

pub(super) async fn load_or_query_stream_timeline(
    connection: &turso::Connection,
    cache: &CatalogReadCache,
    stream_id: &str,
) -> anyhow::Result<CachedStreamTimeline> {
    let epoch_before = cache.timeline_epoch();
    let (timeline, oversized) = load_stream_timeline(connection, stream_id).await?;
    if !oversized {
        cache.store_stream_timeline(epoch_before, stream_id.to_owned(), timeline.clone());
    }
    Ok(timeline)
}

pub(super) async fn timeline_ranges_with_cache(
    connection: &turso::Connection,
    cache: &CatalogReadCache,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    if let Some(cached) = cache.timeline_ranges(stream_id, start_ms, end_ms) {
        return Ok(cached);
    }
    let timeline = load_or_query_stream_timeline(connection, cache, stream_id).await?;
    Ok(slice_ranges(&timeline.ranges, start_ms, end_ms))
}

pub(super) async fn day_availability_with_cache(
    connection: &turso::Connection,
    cache: &CatalogReadCache,
    stream_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> anyhow::Result<Vec<(i64, i64)>> {
    if let Some(cached) = cache.day_availability_ranges(stream_id, start_ms, end_ms) {
        return Ok(cached);
    }
    let timeline = load_or_query_stream_timeline(connection, cache, stream_id).await?;
    Ok(compute_day_buckets(
        &timeline.finalized_day_buckets,
        &timeline.open_file_spans,
        start_ms,
        end_ms,
    ))
}

pub(super) fn bucketize_ranges(
    ranges: &[(i64, i64)],
    start_ms: i64,
    end_ms: i64,
    bucket_ms: i64,
) -> Vec<(i64, i64)> {
    let mut bucketed: Vec<(i64, i64)> = Vec::new();
    for &(range_start, range_end) in ranges {
        let clamped_start = range_start.max(start_ms);
        let clamped_end = range_end.min(end_ms);
        if clamped_end <= clamped_start {
            continue;
        }
        let b_start = sql_bucket_floor(clamped_start, bucket_ms).max(start_ms);
        let b_end = sql_bucket_ceil(clamped_end, bucket_ms).min(end_ms);
        insert_coalesced_range(&mut bucketed, b_start, b_end);
    }
    bucketed
}

async fn load_all_stream_timelines(
    connection: &turso::Connection,
) -> anyhow::Result<Option<HashMap<String, CachedStreamTimeline>>> {
    let mut streams: HashMap<String, CachedStreamTimeline> = HashMap::new();
    let mut oversized = std::collections::HashSet::new();

    let mut coverage_rows = connection
        .query(
            "SELECT r.stream_id, c.start_ms, c.end_ms
             FROM recording_coverage_ranges AS c
             JOIN recording_files AS r ON r.id = c.recording_id
             WHERE r.finalized = 1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY r.stream_id, c.start_ms, c.end_ms",
            (),
        )
        .await?;
    while let Some(row) = coverage_rows.next().await? {
        let stream_id: String = row.get(0)?;
        if oversized.contains(&stream_id) {
            continue;
        }
        if !streams.contains_key(&stream_id) && streams.len() >= READ_CACHE_MAX_STREAMS {
            return Ok(None);
        }
        let entry = streams.entry(stream_id.clone()).or_default();
        insert_coalesced_range(&mut entry.ranges, row.get(1)?, row.get(2)?);
        if entry.ranges.len() > READ_CACHE_MAX_RANGES_PER_STREAM {
            streams.remove(&stream_id);
            oversized.insert(stream_id);
        }
    }
    drop(coverage_rows);

    let mut pending_rows = connection
        .query(
            "SELECT r.stream_id, f.start_ms, f.start_ms + f.duration_ms
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             LEFT JOIN recording_coverage_files AS cf ON cf.recording_id = r.id
             WHERE (r.finalized = 0 OR cf.recording_id IS NULL OR cf.fragment_count = 0)
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY r.stream_id, f.start_ms, f.sequence",
            (),
        )
        .await?;
    while let Some(row) = pending_rows.next().await? {
        let stream_id: String = row.get(0)?;
        if oversized.contains(&stream_id) {
            continue;
        }
        if !streams.contains_key(&stream_id) && streams.len() >= READ_CACHE_MAX_STREAMS {
            return Ok(None);
        }
        let entry = streams.entry(stream_id.clone()).or_default();
        insert_coalesced_range(&mut entry.ranges, row.get(1)?, row.get(2)?);
        if entry.ranges.len() > READ_CACHE_MAX_RANGES_PER_STREAM {
            streams.remove(&stream_id);
            oversized.insert(stream_id);
        }
    }
    drop(pending_rows);

    let mut file_rows = connection
        .query(
            "SELECT r.stream_id, r.id, r.finalized, r.started_at_ms, r.ended_at_ms
             FROM recording_files AS r
             WHERE NOT EXISTS (
                 SELECT 1 FROM recording_maintenance_claims
                 WHERE recording_id = r.id AND active = 1
             )",
            (),
        )
        .await?;
    while let Some(row) = file_rows.next().await? {
        let stream_id: String = row.get(0)?;
        if oversized.contains(&stream_id) {
            continue;
        }
        if !streams.contains_key(&stream_id) && streams.len() >= READ_CACHE_MAX_STREAMS {
            return Ok(None);
        }
        let entry = streams.entry(stream_id.clone()).or_default();
        let rec_id: String = row.get(1)?;
        let finalized = row.get::<i64>(2)? != 0;
        let started_at_ms: i64 = row.get(3)?;
        let ended_at_ms: Option<i64> = row.get(4)?;
        record_file_span(entry, rec_id, finalized, started_at_ms, ended_at_ms);
        if !stream_within_bounds(entry) {
            streams.remove(&stream_id);
            oversized.insert(stream_id);
        }
    }
    drop(file_rows);
    for entry in streams.values_mut() {
        entry.day_buckets_ready = true;
    }
    Ok(Some(streams))
}

async fn load_stream_timeline(
    connection: &turso::Connection,
    stream_id: &str,
) -> anyhow::Result<(CachedStreamTimeline, bool)> {
    let mut entry = CachedStreamTimeline::default();
    let mut oversized = false;

    let mut coverage_rows = connection
        .query(
            "SELECT c.start_ms, c.end_ms
             FROM recording_coverage_ranges AS c
             JOIN recording_files AS r ON r.id = c.recording_id
             WHERE r.stream_id = ?1
               AND r.finalized = 1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY c.start_ms, c.end_ms",
            [stream_id],
        )
        .await?;
    while let Some(row) = coverage_rows.next().await? {
        insert_coalesced_range(&mut entry.ranges, row.get(0)?, row.get(1)?);
        if entry.ranges.len() > READ_CACHE_MAX_RANGES_PER_STREAM {
            oversized = true;
        }
    }
    drop(coverage_rows);

    let mut pending_rows = connection
        .query(
            "SELECT f.start_ms, f.start_ms + f.duration_ms
             FROM recording_fragments AS f
             JOIN recording_files AS r ON r.id = f.recording_id
             LEFT JOIN recording_coverage_files AS cf ON cf.recording_id = r.id
             WHERE r.stream_id = ?1
               AND (r.finalized = 0 OR cf.recording_id IS NULL OR cf.fragment_count = 0)
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )
             ORDER BY f.start_ms, f.sequence",
            [stream_id],
        )
        .await?;
    while let Some(row) = pending_rows.next().await? {
        insert_coalesced_range(&mut entry.ranges, row.get(0)?, row.get(1)?);
        if entry.ranges.len() > READ_CACHE_MAX_RANGES_PER_STREAM {
            oversized = true;
        }
    }
    drop(pending_rows);

    let mut file_rows = connection
        .query(
            "SELECT r.id, r.finalized, r.started_at_ms, r.ended_at_ms
             FROM recording_files AS r
             WHERE r.stream_id = ?1
               AND NOT EXISTS (
                   SELECT 1 FROM recording_maintenance_claims
                   WHERE recording_id = r.id AND active = 1
               )",
            [stream_id],
        )
        .await?;
    while let Some(row) = file_rows.next().await? {
        record_file_span(
            &mut entry,
            row.get(0)?,
            row.get::<i64>(1)? != 0,
            row.get(2)?,
            row.get(3)?,
        );
        if !stream_within_bounds(&entry) {
            oversized = true;
        }
    }
    drop(file_rows);
    entry.day_buckets_ready = !oversized;
    Ok((entry, oversized))
}

fn record_file_span(
    entry: &mut CachedStreamTimeline,
    recording_id: String,
    finalized: bool,
    started_at_ms: i64,
    ended_at_ms: Option<i64>,
) {
    if finalized {
        if let Some(ended_at_ms) = ended_at_ms {
            insert_day_bucket(&mut entry.finalized_day_buckets, started_at_ms, ended_at_ms);
        } else {
            entry
                .open_file_spans
                .insert(recording_id, (started_at_ms, None));
        }
    } else {
        entry
            .open_file_spans
            .insert(recording_id, (started_at_ms, ended_at_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CatalogFragment, CatalogKeyframe, RecordingCatalog};
    use super::*;
    use crate::operational_events::{
        OperationalEventKey, OperationalEventKind, OperationalEvidence, OperationalSeverity,
    };

    #[test]
    fn coalesces_out_of_order_slices_and_buckets_ranges() {
        let mut ranges = Vec::new();
        insert_coalesced_range(&mut ranges, 2_000, 3_000);
        insert_coalesced_range(&mut ranges, 0, 1_000);
        insert_coalesced_range(&mut ranges, 1_000, 2_000);
        insert_coalesced_range(&mut ranges, 5_000, 6_500);
        assert_eq!(ranges, vec![(0, 3_000), (5_000, 6_500)]);

        assert_eq!(
            slice_ranges(&ranges, 500, 5_500),
            vec![(500, 3_000), (5_000, 5_500)]
        );
        assert_eq!(
            bucketize_ranges(&ranges, 0, 7_000, 1_000),
            vec![(0, 3_000), (5_000, 7_000)]
        );
    }

    #[test]
    fn read_cache_tracks_live_fragments_day_buckets_stats_and_alerts() {
        let root = std::env::temp_dir().join(format!("read-cache-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("segment.mp4");
        std::fs::write(&file, b"ftypmoovmdat").unwrap();
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();

        // Warm empty state first, then verify live incremental writes update cache without stale hits.
        assert_eq!(
            handle
                .timeline_ranges_in_range("cam/main", 0, 10_000)
                .unwrap(),
            Vec::new()
        );
        assert_eq!(handle.open_operational_events().unwrap(), Vec::new());

        let day0 = 1_700_000_000_000i64 - (1_700_000_000_000i64 % DAY_MS);
        handle
            .upsert_recording(CatalogRecording {
                id: "rec-1".into(),
                stream_id: "cam/main".into(),
                source_id: Some("cam".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: day0 + 1_000,
                ended_at_ms: None,
                path: file.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: false,
            })
            .unwrap();
        handle
            .insert_fragment_with_keyframe(
                CatalogFragment {
                    recording_id: "rec-1".into(),
                    sequence: 0,
                    start_ms: day0 + 1_000,
                    duration_ms: 2_000,
                    byte_offset: 8,
                    byte_len: 4,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "rec-1".into(),
                    fragment_sequence: 0,
                    byte_offset: 8,
                    byte_len: 4,
                },
            )
            .unwrap();

        assert_eq!(
            handle
                .timeline_ranges_in_range("cam/main", day0, day0 + 10_000)
                .unwrap(),
            vec![(day0 + 1_000, day0 + 3_000)]
        );
        assert_eq!(
            handle
                .bucketed_timeline_ranges_in_range("cam/main", day0, day0 + 10_000, 5_000)
                .unwrap(),
            vec![(day0, day0 + 5_000)]
        );
        assert_eq!(
            handle
                .availability_ranges_in_range(
                    "cam/main",
                    0,
                    day0 + DAY_MS,
                    u64::try_from(DAY_MS).unwrap(),
                )
                .unwrap(),
            vec![(day0, day0 + DAY_MS)]
        );
        let stats = handle.stats().unwrap();
        assert_eq!(stats.recording_files, 1);
        assert_eq!(stats.fragments, 1);
        assert_eq!(stats.fragment_bytes, 4);

        handle
            .upsert_operational_event(OperationalEvent {
                id: "op-1".into(),
                key: OperationalEventKey {
                    camera_id: "cam".into(),
                    stream_id: Some("main".into()),
                    kind: OperationalEventKind::CameraOffline,
                },
                evidence: OperationalEvidence {
                    cause: "timeout".into(),
                    explanation: "camera timed out".into(),
                    affected_streams: vec!["main".into()],
                    recording_interrupted: true,
                    source: "probe".into(),
                },
                severity: OperationalSeverity::Warning,
                revision: 1,
                start_time_ms: day0 + 1_500,
                end_time_ms: None,
                duration_ms: None,
            })
            .unwrap();
        assert_eq!(handle.open_operational_events().unwrap().len(), 1);

        handle.delete_recording("rec-1").unwrap();
        assert_eq!(
            handle
                .timeline_ranges_in_range("cam/main", day0, day0 + 10_000)
                .unwrap(),
            Vec::new()
        );
        assert_eq!(handle.stats().unwrap().recording_files, 0);

        catalog.shutdown();
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn oversized_streams_stay_unbounded_via_sql_fallback() {
        let cache = CatalogReadCache::new();
        let oversized = CachedStreamTimeline {
            ranges: (0..=READ_CACHE_MAX_RANGES_PER_STREAM)
                .map(|i| {
                    let s = i64::try_from(i).unwrap() * 2;
                    (s, s + 1)
                })
                .collect(),
            day_buckets_ready: true,
            ..Default::default()
        };
        cache.store_stream_timeline(cache.timeline_epoch(), "cam/main".into(), oversized);
        assert!(cache.timeline_ranges("cam/main", 0, 10).is_none());
    }
}
