use crate::storage::safety::{StorageSafetyHealthRegistry, StorageSafetyHealthSnapshot};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Instant,
};

const MAX_ERROR_CHARS: usize = 240;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordingHealthSnapshot {
    pub streams: Vec<RecordingStreamHealthSnapshot>,
    pub storage: StorageSafetyHealthSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecordingStreamHealthSnapshot {
    pub stream_id: String,
    pub last_attempt_at_ms: Option<u64>,
    pub attempt_age_ms: Option<u64>,
    pub last_progress_at_ms: Option<u64>,
    pub progress_age_ms: Option<u64>,
    pub last_failure_at_ms: Option<u64>,
    pub failure_age_ms: Option<u64>,
    pub last_error: Option<String>,
    pub recorded_duration_ms: u64,
}

#[derive(Clone, Default)]
pub struct RecordingHealthRegistry {
    inner: Arc<Mutex<HashMap<String, RecordingStreamHealth>>>,
    storage: StorageSafetyHealthRegistry,
    pre_recording: Arc<Mutex<HashMap<String, super::event_recording::PreRecordStatus>>>,
    short_term_pressure_flushes: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(feature = "event-preroll-benchmark-current")]
    benchmark_failures: Arc<std::sync::atomic::AtomicU64>,
    #[cfg(feature = "event-preroll-benchmark-current")]
    benchmark_first_failure: Arc<Mutex<Option<String>>>,
}

#[derive(Default)]
struct RecordingStreamHealth {
    last_attempt: Option<Observation>,
    pending_since: Option<Observation>,
    last_progress: Option<Observation>,
    last_failure: Option<Observation>,
    last_error: Option<String>,
    recorded_duration: std::time::Duration,
    relocation_failed: Option<Observation>,
}

#[derive(Clone, Copy)]
struct Observation {
    at: Instant,
    at_ms: u64,
}

impl RecordingStreamHealth {
    const fn credit_duration(
        &mut self,
        recorded_duration: std::time::Duration,
        observation: Observation,
    ) {
        self.recorded_duration = self.recorded_duration.saturating_add(recorded_duration);
        if self.last_failure.is_none() {
            self.last_attempt = Some(observation);
            self.pending_since = None;
            self.last_progress = Some(observation);
        }
    }
}

impl RecordingHealthRegistry {
    #[cfg(feature = "event-preroll-benchmark-current")]
    pub(crate) fn benchmark_failure_count(&self) -> u64 {
        self.benchmark_failures
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(feature = "event-preroll-benchmark-current")]
    pub(crate) fn benchmark_first_failure(&self) -> Option<String> {
        self.benchmark_first_failure
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn note_pre_recording(
        &self,
        source: &str,
        status: super::event_recording::PreRecordStatus,
    ) {
        let mut statuses = self
            .pre_recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if statuses.contains_key(source) || statuses.len() < 127 {
            statuses.insert(source.to_owned(), status);
        }
    }

    pub(crate) fn pre_recording(
        &self,
        source: &str,
    ) -> Option<super::event_recording::PreRecordStatus> {
        self.pre_recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(source)
            .cloned()
    }

    pub(crate) fn clear_pre_recording(&self, source: &str) {
        self.pre_recording
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(source);
    }
    pub(crate) fn note_short_term_pressure_flush(&self) {
        self.short_term_pressure_flushes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn short_term_pressure_flushes(&self) -> u64 {
        self.short_term_pressure_flushes
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(crate) fn note_attempt(&self, stream_id: &str) {
        self.note_attempt_at(stream_id, Instant::now(), unix_time_ms());
    }

    pub(crate) fn note_progress(&self, stream_id: &str, recorded_duration: std::time::Duration) {
        self.note_progress_at(stream_id, recorded_duration, Instant::now(), unix_time_ms());
    }

    pub(super) fn discard_provisional_progress(
        &self,
        stream_id: &str,
        duration: std::time::Duration,
    ) {
        if !duration.is_zero()
            && let Some(stream) = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_mut(stream_id)
        {
            stream.recorded_duration = stream.recorded_duration.saturating_sub(duration);
        }
    }

    /// Finalization can publish bytes from before the last rejected append.
    pub(crate) fn credit_finalized_progress(
        &self,
        stream_id: &str,
        recorded_duration: std::time::Duration,
    ) {
        if recorded_duration.is_zero() {
            return;
        }
        let mut streams = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        streams
            .entry(stream_id.to_owned())
            .or_default()
            .credit_duration(
                recorded_duration,
                Observation {
                    at: Instant::now(),
                    at_ms: unix_time_ms(),
                },
            );
    }

    pub(crate) fn note_failure(&self, stream_id: &str, error: &str) {
        self.note_failure_at(stream_id, error, Instant::now(), unix_time_ms());
    }

    pub(super) fn relocation_failed(&self, stream_id: &str) {
        let mut streams = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        streams
            .entry(stream_id.to_owned())
            .or_default()
            .relocation_failed
            .get_or_insert_with(|| Observation {
                at: Instant::now(),
                at_ms: unix_time_ms(),
            });
    }

    pub(super) fn finish_relocation_scan(&self, failing: &std::collections::HashSet<String>) {
        let mut streams = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (id, stream) in streams.iter_mut() {
            if !failing.contains(id) {
                stream.relocation_failed = None;
            }
        }
    }

    pub(crate) fn snapshot(&self) -> RecordingHealthSnapshot {
        self.snapshot_at(Instant::now())
    }

    pub(crate) fn storage(&self) -> StorageSafetyHealthRegistry {
        self.storage.clone()
    }

    fn note_attempt_at(&self, stream_id: &str, at: Instant, at_ms: u64) {
        let mut streams = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = streams.entry(stream_id.to_owned()).or_default();
        let observation = Observation { at, at_ms };
        stream.last_attempt = Some(observation);
        stream.pending_since.get_or_insert(observation);
    }

    fn note_progress_at(
        &self,
        stream_id: &str,
        recorded_duration: std::time::Duration,
        at: Instant,
        at_ms: u64,
    ) {
        let mut streams = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = streams.entry(stream_id.to_owned()).or_default();
        stream.last_failure = None;
        stream.last_error = None;
        stream.credit_duration(recorded_duration, Observation { at, at_ms });
    }

    fn note_failure_at(&self, stream_id: &str, error: &str, at: Instant, at_ms: u64) {
        #[cfg(feature = "event-preroll-benchmark-current")]
        {
            self.benchmark_first_failure
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get_or_insert_with(|| error.chars().take(MAX_ERROR_CHARS).collect());
            self.benchmark_failures
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let mut streams = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let stream = streams.entry(stream_id.to_owned()).or_default();
        let observation = Observation { at, at_ms };
        stream.last_attempt = Some(observation);
        stream.pending_since.get_or_insert(observation);
        stream.last_failure = Some(observation);
        stream.last_error = Some(error.chars().take(MAX_ERROR_CHARS).collect());
    }

    fn snapshot_at(&self, now: Instant) -> RecordingHealthSnapshot {
        let streams = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut snapshots = streams
            .iter()
            .map(|(stream_id, stream)| RecordingStreamHealthSnapshot {
                stream_id: stream_id.clone(),
                last_attempt_at_ms: stream.last_attempt.map(|observation| observation.at_ms),
                attempt_age_ms: observation_age_ms(stream.pending_since, now),
                last_progress_at_ms: stream.last_progress.map(|observation| observation.at_ms),
                progress_age_ms: observation_age_ms(stream.last_progress, now),
                last_failure_at_ms: stream.last_failure.or(stream.relocation_failed).map(|observation| observation.at_ms),
                failure_age_ms: observation_age_ms(stream.last_failure.or(stream.relocation_failed), now),
                last_error: stream.last_error.clone().or_else(|| stream.relocation_failed.map(|_| "Finalized recording is retained locally while long-term storage is retried.".to_owned())),
                recorded_duration_ms: stream
                    .recorded_duration
                    .as_millis()
                    .try_into()
                    .unwrap_or(u64::MAX),
            })
            .collect::<Vec<_>>();
        snapshots.sort_unstable_by(|left, right| left.stream_id.cmp(&right.stream_id));
        RecordingHealthSnapshot {
            streams: snapshots,
            storage: self.storage.snapshot(),
        }
    }
}

fn observation_age_ms(observation: Option<Observation>, now: Instant) -> Option<u64> {
    observation.map(|observation| {
        now.saturating_duration_since(observation.at)
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    })
}

fn unix_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[cfg(feature = "event-preroll-benchmark-current")]
    #[test]
    fn benchmark_failure_count_survives_recovery_and_registry_clones() {
        let health = RecordingHealthRegistry::default();
        let observer = health.clone();
        assert_eq!(observer.benchmark_failure_count(), 0);
        health.note_failure("camera/main", "test writer failure");
        health.note_progress("camera/main", Duration::from_secs(1));
        assert!(observer.snapshot().streams[0].last_error.is_none());
        assert_eq!(observer.benchmark_failure_count(), 1);
        health.note_failure("other/sub", "test queue failure");
        assert_eq!(observer.benchmark_failure_count(), 2);
        assert_eq!(
            observer.benchmark_first_failure().as_deref(),
            Some("test writer failure")
        );
        let bounded = RecordingHealthRegistry::default();
        bounded.note_failure("camera/main", &"x".repeat(MAX_ERROR_CHARS + 10));
        assert_eq!(
            bounded.benchmark_first_failure().unwrap().chars().count(),
            MAX_ERROR_CHARS
        );
    }

    #[test]
    fn new_progress_clears_obsolete_writer_failure() {
        let health = RecordingHealthRegistry::default();
        let started_at = Instant::now();
        health.note_attempt_at("front/sub", started_at, 1_000);
        health.note_progress_at(
            "front/sub",
            Duration::from_millis(1_200),
            started_at + Duration::from_secs(1),
            2_000,
        );
        health.note_failure_at(
            "front/sub",
            &"disk full ".repeat(40),
            started_at + Duration::from_secs(2),
            3_000,
        );

        let failed = health.snapshot_at(started_at + Duration::from_secs(3));
        assert_eq!(failed.streams[0].attempt_age_ms, Some(1_000));
        assert_eq!(failed.streams[0].progress_age_ms, Some(2_000));
        assert_eq!(failed.streams[0].failure_age_ms, Some(1_000));
        assert_eq!(
            failed.streams[0]
                .last_error
                .as_ref()
                .map(|error| error.chars().count()),
            Some(MAX_ERROR_CHARS)
        );

        health.note_progress_at(
            "front/sub",
            Duration::from_millis(800),
            started_at + Duration::from_secs(4),
            5_000,
        );
        let recovered = health.snapshot_at(started_at + Duration::from_secs(5));
        assert_eq!(recovered.streams[0].progress_age_ms, Some(1_000));
        assert_eq!(recovered.streams[0].attempt_age_ms, None);
        assert_eq!(recovered.streams[0].last_failure_at_ms, None);
        assert_eq!(recovered.streams[0].last_error, None);
        assert_eq!(recovered.streams[0].recorded_duration_ms, 2_000);
    }

    #[test]
    fn repeated_attempts_do_not_postpone_stall_detection() {
        let health = RecordingHealthRegistry::default();
        let started_at = Instant::now();
        health.note_attempt_at("front/sub", started_at, 1_000);
        health.note_attempt_at("front/sub", started_at + Duration::from_secs(20), 21_000);

        let snapshot = health.snapshot_at(started_at + Duration::from_secs(30));
        assert_eq!(snapshot.streams[0].last_attempt_at_ms, Some(21_000));
        assert_eq!(snapshot.streams[0].attempt_age_ms, Some(30_000));
        assert_eq!(snapshot.streams[0].last_progress_at_ms, None);
    }
}
