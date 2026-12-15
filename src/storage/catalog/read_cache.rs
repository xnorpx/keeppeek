use super::{CatalogRecording, CatalogStats, DAY_MS};
use crate::operational_events::OperationalEvent;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{
        Mutex, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

pub(super) const READ_CACHE_MAX_STREAMS: usize = 256;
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

/// Captures the pre-write fragment stats generation fence for a fragment write transaction.
#[derive(Clone, Copy)]
pub(super) struct FragmentStatsFence {
    previous_generation: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FileCatalogStats {
    pub(super) recording_files: u64,
    pub(super) finalized_files: u64,
    pub(super) active_files: u64,
    pub(super) protected_files: u64,
    pub(super) recording_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FragmentCatalogStats {
    pub(super) fragments: u64,
    pub(super) fragment_bytes: u64,
    pub(super) oldest_recording_at_ms: Option<i64>,
    pub(super) newest_recording_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct EventCatalogStats {
    pub(super) events: u64,
    pub(super) open_events: u64,
    pub(super) event_thumbnails: u64,
}

#[derive(Default)]
struct TimelineCacheState {
    streams: HashMap<String, CachedStreamTimeline>,
    stream_epochs: HashMap<String, u64>,
}

/// Bounded in-memory read cache for catalog timelines, day availability, stats, and open alerts.
/// All SQL queries run outside cache locks, and mutations bump generation counters monotonically.
pub(super) struct CatalogReadCache {
    closed: AtomicBool,
    file_stats_generation: AtomicU64,
    file_stats: Mutex<Option<(u64, FileCatalogStats)>>,
    fragment_stats_generation: AtomicU64,
    fragment_stats: Mutex<Option<(u64, FragmentCatalogStats)>>,
    event_stats_generation: AtomicU64,
    event_stats: Mutex<Option<(u64, EventCatalogStats)>>,
    operational_events_generation: AtomicU64,
    open_operational_events: Mutex<Option<(u64, Vec<OperationalEvent>)>>,
    timeline_clear_epoch: AtomicU64,
    timelines: RwLock<TimelineCacheState>,
}

impl Default for CatalogReadCache {
    fn default() -> Self {
        Self::new()
    }
}

impl CatalogReadCache {
    pub(super) fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            file_stats_generation: AtomicU64::new(1),
            file_stats: Mutex::new(None),
            fragment_stats_generation: AtomicU64::new(1),
            fragment_stats: Mutex::new(None),
            event_stats_generation: AtomicU64::new(1),
            event_stats: Mutex::new(None),
            operational_events_generation: AtomicU64::new(1),
            open_operational_events: Mutex::new(None),
            timeline_clear_epoch: AtomicU64::new(1),
            timelines: RwLock::new(TimelineCacheState::default()),
        }
    }

    pub(super) fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
        self.invalidate_all();
        self.invalidate_open_operational_events();
    }

    pub(super) fn file_stats_generation(&self) -> u64 {
        self.file_stats_generation.load(Ordering::Acquire)
    }

    pub(super) fn fragment_stats_generation(&self) -> u64 {
        self.fragment_stats_generation.load(Ordering::Acquire)
    }

    pub(super) fn event_stats_generation(&self) -> u64 {
        self.event_stats_generation.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(super) fn stats_generation(&self) -> (u64, u64, u64) {
        (
            self.file_stats_generation(),
            self.fragment_stats_generation(),
            self.event_stats_generation(),
        )
    }

    pub(super) fn cached_file_stats(&self) -> Option<FileCatalogStats> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let generation = self.file_stats_generation.load(Ordering::Acquire);
        let guard = self
            .file_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|(cached_generation, _)| *cached_generation == generation)
            .map(|(_, stats)| stats.clone())
    }

    pub(super) fn cached_fragment_stats(&self) -> Option<FragmentCatalogStats> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let generation = self.fragment_stats_generation.load(Ordering::Acquire);
        let guard = self
            .fragment_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|(cached_generation, _)| *cached_generation == generation)
            .map(|(_, stats)| stats.clone())
    }

    pub(super) fn cached_event_stats(&self) -> Option<EventCatalogStats> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        let generation = self.event_stats_generation.load(Ordering::Acquire);
        let guard = self
            .event_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .as_ref()
            .filter(|(cached_generation, _)| *cached_generation == generation)
            .map(|(_, stats)| stats.clone())
    }

    pub(super) fn cached_stats(&self) -> Option<CatalogStats> {
        let files = self.cached_file_stats()?;
        let fragments = self.cached_fragment_stats()?;
        let events = self.cached_event_stats()?;
        Some(assemble_catalog_stats(&files, &fragments, &events))
    }

    pub(super) fn store_file_stats(&self, expected_generation: u64, value: FileCatalogStats) {
        let mut guard = self
            .file_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.file_stats_generation.load(Ordering::Acquire) == expected_generation {
            *guard = Some((expected_generation, value));
        }
    }

    pub(super) fn store_fragment_stats(
        &self,
        expected_generation: u64,
        value: FragmentCatalogStats,
    ) {
        let mut guard = self
            .fragment_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.fragment_stats_generation.load(Ordering::Acquire) == expected_generation {
            *guard = Some((expected_generation, value));
        }
    }

    pub(super) fn store_event_stats(&self, expected_generation: u64, value: EventCatalogStats) {
        let mut guard = self
            .event_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.event_stats_generation.load(Ordering::Acquire) == expected_generation {
            *guard = Some((expected_generation, value));
        }
    }

    #[cfg(test)]
    pub(super) fn store_stats(&self, expected_generation: (u64, u64, u64), value: CatalogStats) {
        self.store_file_stats(
            expected_generation.0,
            FileCatalogStats {
                recording_files: value.recording_files,
                finalized_files: value.finalized_files,
                active_files: value.active_files,
                protected_files: value.protected_files,
                recording_bytes: value.recording_bytes,
            },
        );
        self.store_fragment_stats(
            expected_generation.1,
            FragmentCatalogStats {
                fragments: value.fragments,
                fragment_bytes: value.fragment_bytes,
                oldest_recording_at_ms: value.oldest_recording_at_ms,
                newest_recording_at_ms: value.newest_recording_at_ms,
            },
        );
        self.store_event_stats(
            expected_generation.2,
            EventCatalogStats {
                events: value.events,
                open_events: value.open_events,
                event_thumbnails: value.event_thumbnails,
            },
        );
    }

    /// Fences `fragment_stats_generation` before committing a fragment write so a concurrent SQL
    /// stats scan that observes the committed row can never be double-counted on commit.
    pub(super) fn begin_fragment_stats_write(&self) -> FragmentStatsFence {
        let previous_generation = self
            .fragment_stats_generation
            .fetch_add(1, Ordering::AcqRel);
        FragmentStatsFence {
            previous_generation,
        }
    }

    pub(super) fn abort_fragment_stats_write(&self) {
        self.invalidate_fragment_stats();
    }

    pub(super) fn invalidate_file_stats(&self) {
        self.file_stats_generation.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .file_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    pub(super) fn invalidate_fragment_stats(&self) {
        self.fragment_stats_generation
            .fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .fragment_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    pub(super) fn invalidate_event_stats(&self) {
        self.event_stats_generation.fetch_add(1, Ordering::AcqRel);
        let mut guard = self
            .event_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    pub(super) fn invalidate_stats(&self) {
        self.invalidate_file_stats();
        self.invalidate_fragment_stats();
        self.invalidate_event_stats();
    }

    pub(super) fn operational_events_generation(&self) -> u64 {
        self.operational_events_generation.load(Ordering::Acquire)
    }

    pub(super) fn cached_open_operational_events(&self) -> Option<Vec<OperationalEvent>> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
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

    pub(super) fn timeline_warm_epoch(&self) -> (u64, HashMap<String, u64>) {
        let clear_epoch = self.timeline_clear_epoch.load(Ordering::Acquire);
        let guard = self
            .timelines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (clear_epoch, guard.stream_epochs.clone())
    }

    pub(super) fn timeline_stream_epoch(&self, stream_id: &str) -> (u64, u64) {
        let clear_epoch = self.timeline_clear_epoch.load(Ordering::Acquire);
        let guard = self
            .timelines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream_epoch = guard.stream_epochs.get(stream_id).copied().unwrap_or(0);
        (clear_epoch, stream_epoch)
    }

    pub(super) fn can_cache_stream(&self, stream_id: &str) -> bool {
        let guard = self
            .timelines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.streams.contains_key(stream_id) || guard.streams.len() < READ_CACHE_MAX_STREAMS
    }

    pub(super) fn timeline_ranges(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Option<Vec<(i64, i64)>> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        if start_ms >= end_ms {
            return Some(Vec::new());
        }
        let guard = self
            .timelines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = guard.streams.get(stream_id)?;
        Some(slice_ranges(&stream.ranges, start_ms, end_ms))
    }

    pub(super) fn day_availability_ranges(
        &self,
        stream_id: &str,
        start_ms: i64,
        end_ms: i64,
    ) -> Option<Vec<(i64, i64)>> {
        if self.closed.load(Ordering::Acquire) {
            return None;
        }
        if start_ms >= end_ms {
            return Some(Vec::new());
        }
        let guard = self
            .timelines
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = guard.streams.get(stream_id)?;
        if !stream.day_buckets_ready {
            return None;
        }
        Some(day_availability_from_timeline(stream, start_ms, end_ms))
    }

    pub(super) fn store_warm_timelines(
        &self,
        expected_warm_epoch: &(u64, HashMap<String, u64>),
        streams: HashMap<String, CachedStreamTimeline>,
    ) {
        if streams.len() > READ_CACHE_MAX_STREAMS {
            return;
        }
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.timeline_clear_epoch.load(Ordering::Acquire) != expected_warm_epoch.0 {
            return;
        }
        for (stream_id, timeline) in streams {
            let before_epoch = expected_warm_epoch.1.get(&stream_id).copied().unwrap_or(0);
            let current_epoch = guard.stream_epochs.get(&stream_id).copied().unwrap_or(0);
            if current_epoch == before_epoch
                && stream_within_bounds(&timeline)
                && (guard.streams.contains_key(&stream_id)
                    || guard.streams.len() < READ_CACHE_MAX_STREAMS)
            {
                guard.streams.insert(stream_id, timeline);
            }
        }
    }

    pub(super) fn store_stream_timeline(
        &self,
        expected_epoch: (u64, u64),
        stream_id: String,
        timeline: CachedStreamTimeline,
    ) -> bool {
        if !stream_within_bounds(&timeline) {
            return true;
        }
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.timeline_clear_epoch.load(Ordering::Acquire) != expected_epoch.0 {
            return false;
        }
        if guard.stream_epochs.get(&stream_id).copied().unwrap_or(0) != expected_epoch.1 {
            return false;
        }
        if guard.streams.contains_key(&stream_id) || guard.streams.len() < READ_CACHE_MAX_STREAMS {
            guard.streams.insert(stream_id, timeline);
        }
        true
    }

    pub(super) fn record_fragments(
        &self,
        fence: FragmentStatsFence,
        stream_id: Option<&str>,
        fragments: &[(i64, i64, u64)],
        force_invalidate_stream: bool,
    ) {
        if fragments.is_empty() {
            self.commit_fragment_stats(fence, fragments);
            return;
        }
        self.commit_fragment_stats(fence, fragments);
        if force_invalidate_stream {
            if let Some(stream_id) = stream_id {
                let mut guard = self
                    .timelines
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let epoch = guard.stream_epochs.entry(stream_id.to_owned()).or_insert(0);
                *epoch = epoch.wrapping_add(1);
                guard.streams.remove(stream_id);
            } else {
                self.timeline_clear_epoch.fetch_add(1, Ordering::AcqRel);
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
        let epoch = guard.stream_epochs.entry(stream_id.to_owned()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
        let Some(stream) = guard.streams.get_mut(stream_id) else {
            return;
        };
        for &(start_ms, end_ms, _) in fragments {
            if end_ms > start_ms {
                insert_coalesced_range(&mut stream.ranges, start_ms, end_ms);
            }
        }
        if stream.ranges.len() > READ_CACHE_MAX_RANGES_PER_STREAM {
            guard.streams.remove(stream_id);
        }
    }

    pub(super) fn on_upsert_recording(&self, recording: &CatalogRecording) {
        if recording.finalized {
            // Upsert uses ON CONFLICT DO UPDATE. Finalized upserts are rare (backfill/tests) and
            // can alter bounds or stream assignment, so invalidate cleanly.
            self.invalidate_all();
            return;
        }
        self.invalidate_file_stats();
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let epoch = guard
            .stream_epochs
            .entry(recording.stream_id.clone())
            .or_insert(0);
        *epoch = epoch.wrapping_add(1);
        let Some(stream) = guard.streams.get_mut(&recording.stream_id) else {
            return;
        };
        stream.open_file_spans.insert(
            recording.id.clone(),
            (recording.started_at_ms, recording.ended_at_ms),
        );
        if stream.open_file_spans.len() > READ_CACHE_MAX_OPEN_SPANS_PER_STREAM {
            guard.streams.remove(&recording.stream_id);
        }
    }

    pub(super) fn on_finalize_recording(
        &self,
        stream_id: &str,
        recording_id: &str,
        started_at_ms: i64,
        ended_at_ms: Option<i64>,
    ) {
        self.invalidate_file_stats();
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let epoch = guard.stream_epochs.entry(stream_id.to_owned()).or_insert(0);
        *epoch = epoch.wrapping_add(1);
        let Some(stream) = guard.streams.get_mut(stream_id) else {
            return;
        };
        stream.open_file_spans.remove(recording_id);
        if let Some(ended) = ended_at_ms {
            if stream.day_buckets_ready {
                insert_day_bucket(&mut stream.finalized_day_buckets, started_at_ms, ended);
                if stream.finalized_day_buckets.len() > READ_CACHE_MAX_DAY_BUCKETS_PER_STREAM {
                    guard.streams.remove(stream_id);
                }
            }
        } else {
            stream
                .open_file_spans
                .insert(recording_id.to_owned(), (started_at_ms, None));
            if stream.open_file_spans.len() > READ_CACHE_MAX_OPEN_SPANS_PER_STREAM {
                guard.streams.remove(stream_id);
            }
        }
    }

    pub(super) fn invalidate_all(&self) {
        self.invalidate_stats();
        self.timeline_clear_epoch.fetch_add(1, Ordering::AcqRel);
        self.clear_timelines();
    }

    fn clear_timelines(&self) {
        let mut guard = self
            .timelines
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.streams.clear();
    }

    fn commit_fragment_stats(&self, fence: FragmentStatsFence, fragments: &[(i64, i64, u64)]) {
        let commit_generation = self
            .fragment_stats_generation
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        let mut guard = self
            .fragment_stats
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fragments.is_empty() {
            if let Some((cached_generation, _)) = guard.as_mut() {
                if *cached_generation == fence.previous_generation {
                    *cached_generation = commit_generation;
                } else {
                    *guard = None;
                }
            }
            return;
        }
        let Some((cached_generation, cached)) = guard.as_mut() else {
            return;
        };
        // Only apply in-place deltas onto a snapshot captured strictly before begin_fragment_stats_write.
        if *cached_generation != fence.previous_generation {
            *guard = None;
            return;
        }
        let mut min_start = i64::MAX;
        let mut max_end = i64::MIN;
        let mut total_bytes = 0u64;
        for &(start_ms, end_ms, byte_len) in fragments {
            min_start = min_start.min(start_ms);
            max_end = max_end.max(end_ms);
            total_bytes = total_bytes.saturating_add(byte_len);
        }
        let count = u64::try_from(fragments.len()).unwrap_or(u64::MAX);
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
        *cached_generation = commit_generation;
    }
}

pub(super) const fn assemble_catalog_stats(
    files: &FileCatalogStats,
    fragments: &FragmentCatalogStats,
    events: &EventCatalogStats,
) -> CatalogStats {
    CatalogStats {
        recording_files: files.recording_files,
        finalized_files: files.finalized_files,
        active_files: files.active_files,
        protected_files: files.protected_files,
        recording_bytes: files.recording_bytes,
        fragments: fragments.fragments,
        fragment_bytes: fragments.fragment_bytes,
        events: events.events,
        open_events: events.open_events,
        event_thumbnails: events.event_thumbnails,
        oldest_recording_at_ms: fragments.oldest_recording_at_ms,
        newest_recording_at_ms: fragments.newest_recording_at_ms,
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

pub(super) fn compute_day_buckets(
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

pub(super) fn day_availability_from_timeline(
    stream: &CachedStreamTimeline,
    start_ms: i64,
    end_ms: i64,
) -> Vec<(i64, i64)> {
    let is_day_aligned = start_ms.rem_euclid(DAY_MS) == 0 && end_ms.rem_euclid(DAY_MS) == 0;
    if is_day_aligned {
        compute_day_buckets(
            &stream.finalized_day_buckets,
            &stream.open_file_spans,
            start_ms,
            end_ms,
        )
    } else {
        let mut sliced = slice_ranges(&stream.ranges, start_ms, end_ms);
        for &(span_start, span_end) in stream.open_file_spans.values() {
            let effective_end = span_end.unwrap_or(end_ms);
            if span_start < end_ms && effective_end > start_ms {
                insert_coalesced_range(
                    &mut sliced,
                    span_start.max(start_ms),
                    effective_end.min(end_ms),
                );
            }
        }
        bucketize_ranges(&sliced, start_ms, end_ms, DAY_MS)
    }
}

fn sql_bucket_floor(value: i64, bucket: i64) -> i64 {
    assert!(bucket > 0, "bucket size must be positive");
    let bucket_i128 = i128::from(bucket);
    let bucketed = i128::from(value).div_euclid(bucket_i128) * bucket_i128;
    i64::try_from(bucketed).unwrap_or(i64::MIN)
}

fn sql_bucket_ceil(value: i64, bucket: i64) -> i64 {
    assert!(bucket > 0, "bucket size must be positive");
    let bucket_i128 = i128::from(bucket);
    let adjusted = i128::from(value) + bucket_i128 - 1;
    let bucketed = adjusted.div_euclid(bucket_i128) * bucket_i128;
    i64::try_from(bucketed).unwrap_or(i64::MAX)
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

pub(super) fn record_warm_range(
    streams: &mut HashMap<String, CachedStreamTimeline>,
    oversized: &mut HashSet<String>,
    stream_id: String,
    start_ms: i64,
    end_ms: i64,
) -> bool {
    if oversized.contains(&stream_id) {
        return true;
    }
    if !streams.contains_key(&stream_id) && streams.len() >= READ_CACHE_MAX_STREAMS {
        oversized.insert(stream_id);
        return true;
    }
    let entry = streams.entry(stream_id.clone()).or_default();
    insert_coalesced_range(&mut entry.ranges, start_ms, end_ms);
    if entry.ranges.len() > READ_CACHE_MAX_RANGES_PER_STREAM {
        streams.remove(&stream_id);
        oversized.insert(stream_id);
    }
    true
}

pub(super) fn record_file_span(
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
    fn fragment_stats_fence_prevents_double_count_on_concurrent_stats_read() {
        let cache = CatalogReadCache::new();
        let initial = CatalogStats {
            recording_files: 1,
            finalized_files: 0,
            active_files: 1,
            protected_files: 0,
            recording_bytes: 0,
            fragments: 10,
            fragment_bytes: 1_000,
            events: 0,
            open_events: 0,
            event_thumbnails: 0,
            oldest_recording_at_ms: Some(1_000),
            newest_recording_at_ms: Some(2_000),
        };
        cache.store_stats(cache.stats_generation(), initial);

        // Normal path: no concurrent stats reader during the write updates in place cleanly.
        let fence = cache.begin_fragment_stats_write();
        assert!(cache.cached_stats().is_none());
        cache.record_fragments(fence, Some("cam/main"), &[(2_000, 3_000, 500)], false);
        let updated = cache.cached_stats().expect("in-place stats update");
        assert_eq!(updated.fragments, 11);
        assert_eq!(updated.fragment_bytes, 1_500);
        assert_eq!(updated.newest_recording_at_ms, Some(3_000));

        // Concurrent path: a search reader scans Turso between begin and commit and stores N+1.
        let concurrent_fence = cache.begin_fragment_stats_write();
        let mid_gen = cache.stats_generation();
        let post_commit_scan = CatalogStats {
            fragments: 12,
            fragment_bytes: 2_000,
            ..updated
        };
        cache.store_stats(mid_gen, post_commit_scan);
        cache.record_fragments(
            concurrent_fence,
            Some("cam/main"),
            &[(3_000, 4_000, 500)],
            false,
        );
        // Must clear rather than applying +1 on top of the post-commit scan (12 -> 13).
        assert!(cache.cached_stats().is_none());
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

        // Finalized upsert with missing ended_at_ms must stay consistent with SQL COALESCE(ended_at_ms, end_ms).
        handle
            .upsert_recording(CatalogRecording {
                id: "rec-1".into(),
                stream_id: "cam/main".into(),
                source_id: Some("cam".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: day0,
                ended_at_ms: None,
                path: file.to_string_lossy().into_owned(),
                init_offset: 0,
                init_len: 8,
                finalized: true,
            })
            .unwrap();
        assert_eq!(
            handle
                .availability_ranges_in_range(
                    "cam/main",
                    0,
                    day0 + 2 * DAY_MS,
                    u64::try_from(DAY_MS).unwrap(),
                )
                .unwrap(),
            vec![(day0, day0 + 2 * DAY_MS)]
        );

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
        assert!(handle.open_operational_events().is_err());
        assert!(handle.stats().is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn oversized_streams_fall_back_to_ranged_sql_without_caching() {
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
        cache.store_stream_timeline(
            cache.timeline_stream_epoch("cam/main"),
            "cam/main".into(),
            oversized,
        );
        assert!(cache.timeline_ranges("cam/main", 0, 10).is_none());

        // Fill all READ_CACHE_MAX_STREAMS slots so an extra stream uses ranged SQL fallback.
        let root = std::env::temp_dir().join(format!("read-cache-full-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("overflow.mp4");
        std::fs::write(&file, b"ftypmoovmdat").unwrap();
        let db_path = root.join("catalog.db");
        let catalog = RecordingCatalog::open(&db_path).unwrap();
        let handle = catalog.handle();
        let day0 = 1_700_000_000_000i64 - (1_700_000_000_000i64 % DAY_MS);
        handle
            .upsert_recording(CatalogRecording {
                id: "overflow-rec".into(),
                stream_id: "overflow/main".into(),
                source_id: Some("overflow".into()),
                logical_stream_id: Some("main".into()),
                started_at_ms: day0 + 5_000,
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
                    recording_id: "overflow-rec".into(),
                    sequence: 0,
                    start_ms: day0 + 5_000,
                    duration_ms: 2_000,
                    byte_offset: 8,
                    byte_len: 4,
                    random_access: true,
                },
                CatalogKeyframe {
                    recording_id: "overflow-rec".into(),
                    fragment_sequence: 0,
                    byte_offset: 8,
                    byte_len: 4,
                },
            )
            .unwrap();
        for index in 0..READ_CACHE_MAX_STREAMS {
            let stream_id = format!("filler-{index}/main");
            handle.read_cache.store_stream_timeline(
                handle.read_cache.timeline_stream_epoch(&stream_id),
                stream_id,
                CachedStreamTimeline {
                    day_buckets_ready: true,
                    ..Default::default()
                },
            );
        }
        assert!(!handle.read_cache.can_cache_stream("overflow/main"));
        assert_eq!(
            handle
                .timeline_ranges_in_range("overflow/main", day0 + 4_000, day0 + 9_000)
                .unwrap(),
            vec![(day0 + 5_000, day0 + 7_000)]
        );
        assert_eq!(
            handle
                .availability_ranges_in_range(
                    "overflow/main",
                    0,
                    day0 + DAY_MS,
                    u64::try_from(DAY_MS).unwrap(),
                )
                .unwrap(),
            vec![(day0, day0 + DAY_MS)]
        );
        // Overflow stream must not evict or bypass READ_CACHE_MAX_STREAMS.
        assert!(
            handle
                .read_cache
                .timeline_ranges("overflow/main", day0, day0 + DAY_MS)
                .is_none()
        );

        catalog.shutdown();
        assert!(handle.open_operational_events().is_err());
        assert!(handle.stats().is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn per_stream_timeline_epoch_isolates_concurrent_stream_writes() {
        let cache = CatalogReadCache::new();
        let epoch_a = cache.timeline_stream_epoch("cam-a/main");
        let epoch_b = cache.timeline_stream_epoch("cam-b/main");

        let fence = cache.begin_fragment_stats_write();
        cache.record_fragments(fence, Some("cam-b/main"), &[(1_000, 2_000, 128)], false);
        cache.on_upsert_recording(&CatalogRecording {
            id: "rec-b".into(),
            stream_id: "cam-b/main".into(),
            source_id: Some("cam-b".into()),
            logical_stream_id: Some("main".into()),
            started_at_ms: 1_000,
            ended_at_ms: None,
            path: "b.mp4".into(),
            init_offset: 0,
            init_len: 8,
            finalized: false,
        });

        let timeline_a = CachedStreamTimeline {
            ranges: vec![(100, 900)],
            day_buckets_ready: true,
            ..Default::default()
        };
        let stale_b = CachedStreamTimeline {
            ranges: vec![(0, 500)],
            day_buckets_ready: true,
            ..Default::default()
        };
        cache.store_stream_timeline(epoch_a, "cam-a/main".into(), timeline_a);
        cache.store_stream_timeline(epoch_b, "cam-b/main".into(), stale_b);

        assert_eq!(
            cache.timeline_ranges("cam-a/main", 0, 1_000),
            Some(vec![(100, 900)])
        );
        assert_eq!(cache.timeline_ranges("cam-b/main", 0, 1_000), None);
    }

    #[test]
    fn sub_caches_isolate_event_and_file_mutations_from_fragment_stats() {
        let cache = CatalogReadCache::new();
        cache.store_stats(
            cache.stats_generation(),
            CatalogStats {
                recording_files: 2,
                finalized_files: 1,
                active_files: 1,
                protected_files: 0,
                recording_bytes: 200,
                fragments: 10,
                fragment_bytes: 1_000,
                events: 3,
                open_events: 1,
                event_thumbnails: 2,
                oldest_recording_at_ms: Some(1_000),
                newest_recording_at_ms: Some(5_000),
            },
        );
        assert!(cache.cached_stats().is_some());

        cache.invalidate_event_stats();
        assert!(cache.cached_stats().is_none());
        assert!(cache.cached_file_stats().is_some());
        assert!(cache.cached_fragment_stats().is_some());
        assert!(cache.cached_event_stats().is_none());

        cache.invalidate_file_stats();
        assert!(cache.cached_file_stats().is_none());
        assert!(cache.cached_fragment_stats().is_some());
    }

    #[test]
    fn sub_day_availability_and_negative_euclidean_bucketing() {
        assert_eq!(sql_bucket_floor(-500, 1_000), -1_000);
        assert_eq!(sql_bucket_floor(-1_000, 1_000), -1_000);
        assert_eq!(sql_bucket_ceil(-1_500, 1_000), -1_000);
        assert_eq!(sql_bucket_ceil(-500, 1_000), 0);

        let day0 = 1_700_006_400_000_i64; // midnight UTC
        assert_eq!(day0.rem_euclid(DAY_MS), 0);
        let hour = 3_600_000_i64;
        let mut timeline = CachedStreamTimeline {
            ranges: vec![(day0 + 18 * hour, day0 + 19 * hour)],
            day_buckets_ready: true,
            ..Default::default()
        };
        insert_day_bucket(
            &mut timeline.finalized_day_buckets,
            day0 + 18 * hour,
            day0 + 19 * hour,
        );

        let cache = CatalogReadCache::new();
        assert!(cache.store_stream_timeline(
            cache.timeline_stream_epoch("cam/main"),
            "cam/main".into(),
            timeline,
        ));

        // Sub-day query before the recording must return empty, not a phantom day bucket.
        assert_eq!(
            cache.day_availability_ranges("cam/main", day0, day0 + 6 * hour),
            Some(Vec::new())
        );
        // Sub-day query overlapping the recording returns the clipped window.
        assert_eq!(
            cache.day_availability_ranges("cam/main", day0 + 16 * hour, day0 + 20 * hour),
            Some(vec![(day0 + 16 * hour, day0 + 20 * hour)])
        );
        // Full day-aligned query still returns the full day bucket.
        assert_eq!(
            cache.day_availability_ranges("cam/main", day0, day0 + DAY_MS),
            Some(vec![(day0, day0 + DAY_MS)])
        );
    }
}
