//! Bounded in-memory registry for cumulative metrics reported by external analysis workers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use super::ControlCommandError;
use crate::api::proto;
use crate::metrics::{WorkerMetricsSnapshot, WorkerReportSnapshot, WorkerSourceMetricsSnapshot};
use crate::webrtc::SessionId;

const MAX_WORKERS: usize = 32;
const MAX_SOURCES_PER_WORKER: usize = 64;
const MAX_ID_BYTES: usize = 128;
const MAX_LABEL_BYTES: usize = 64;
pub(super) const WORKER_STALE_TTL_MS: u64 = 180_000;

#[derive(Debug, Default)]
pub(super) struct Registry {
    inner: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    workers: BTreeMap<String, WorkerEntry>,
    reports_total: u64,
    keepalives_total: u64,
}

#[derive(Clone, Debug)]
struct WorkerEntry {
    owner_session_id: SessionId,
    last_seen_ms: u64,
    report: WorkerReportSnapshot,
}

impl Registry {
    pub(super) fn record(
        &self,
        session_id: SessionId,
        report: proto::ReportWorkerMetrics,
        now_ms: u64,
    ) -> Result<(), ControlCommandError> {
        let worker_id = validate_token("worker_id", &report.worker_id, MAX_ID_BYTES)?;
        let worker_version = report
            .worker_version
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| validate_token("worker_version", value, MAX_LABEL_BYTES))
            .transpose()?;
        let compute_backend = report
            .compute_backend
            .as_deref()
            .filter(|value| !value.is_empty())
            .map(|value| validate_token("compute_backend", value, MAX_LABEL_BYTES))
            .transpose()?;
        if report.sources.len() > MAX_SOURCES_PER_WORKER {
            return Err(invalid("too many source entries in worker metrics report"));
        }

        let mut sources = Vec::with_capacity(report.sources.len());
        let mut seen_sources = BTreeSet::new();
        for source in report.sources {
            let source_id = validate_token("source_id", &source.source_id, MAX_ID_BYTES)?;
            if !seen_sources.insert(source_id.clone()) {
                return Err(invalid("duplicate source_id in worker metrics report"));
            }
            sources.push(WorkerSourceMetricsSnapshot {
                source_id,
                frames_decoded_total: source.frames_decoded_total,
                frames_inferred_total: source.frames_inferred_total,
                frames_dropped_total: source.frames_dropped_total,
                decode_time_microseconds_total: source.decode_time_microseconds_total,
                inference_time_microseconds_total: source.inference_time_microseconds_total,
                detections_total: source.detections_total,
                active_tracks: u64::from(source.active_tracks),
                faces_recognized_total: source.faces_recognized_total,
                faces_unknown_total: source.faces_unknown_total,
            });
        }

        let snapshot = WorkerReportSnapshot {
            worker_id: worker_id.clone(),
            worker_version,
            keepalive: report.keepalive,
            last_seen_timestamp_seconds: now_ms / 1_000,
            uptime_seconds: report.uptime_seconds,
            memory_bytes: report.memory_bytes,
            active_sources: u64::from(report.active_sources),
            compute_backend: compute_backend.unwrap_or_else(|| "unknown".to_owned()),
            frames_decoded_total: report.frames_decoded_total,
            frames_inferred_total: report.frames_inferred_total,
            frames_dropped_total: report.frames_dropped_total,
            decode_time_microseconds_total: report.decode_time_microseconds_total,
            inference_time_microseconds_total: report.inference_time_microseconds_total,
            detections_total: report.detections_total,
            events_published_total: report.events_published_total,
            events_rejected_total: report.events_rejected_total,
            faces_recognized_total: report.faces_recognized_total,
            faces_unknown_total: report.faces_unknown_total,
            scene_descriptions_total: report.scene_descriptions_total,
            scene_descriptions_skipped_known_total: report.scene_descriptions_skipped_known_total,
            scene_descriptions_failed_total: report.scene_descriptions_failed_total,
            scene_description_time_microseconds_total: report
                .scene_description_time_microseconds_total,
            sources,
        };

        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_stale(&mut guard, now_ms);
        if !guard.workers.contains_key(&worker_id) && guard.workers.len() >= MAX_WORKERS {
            return Err(ControlCommandError::new(
                proto::ErrorCode::Rejected,
                429,
                "too many active external analysis workers reporting metrics",
            ));
        }
        let is_keepalive = snapshot.keepalive;
        guard.workers.insert(
            worker_id,
            WorkerEntry {
                owner_session_id: session_id,
                last_seen_ms: now_ms,
                report: snapshot,
            },
        );
        guard.reports_total = guard.reports_total.saturating_add(1);
        if is_keepalive {
            guard.keepalives_total = guard.keepalives_total.saturating_add(1);
        }
        Ok(())
    }

    pub(super) fn close_session(&self, session_id: SessionId) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .workers
            .retain(|_, entry| entry.owner_session_id != session_id);
    }

    pub(super) fn snapshot(&self, now_ms: u64) -> WorkerMetricsSnapshot {
        let guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let workers = guard
            .workers
            .values()
            .filter(|entry| now_ms.saturating_sub(entry.last_seen_ms) <= WORKER_STALE_TTL_MS)
            .map(|entry| entry.report.clone())
            .collect();
        WorkerMetricsSnapshot {
            reports_total: guard.reports_total,
            keepalives_total: guard.keepalives_total,
            workers,
        }
    }
}

fn prune_stale(state: &mut State, now_ms: u64) {
    state
        .workers
        .retain(|_, entry| now_ms.saturating_sub(entry.last_seen_ms) <= WORKER_STALE_TTL_MS);
}

fn validate_token(
    field: &str,
    value: &str,
    max_bytes: usize,
) -> Result<String, ControlCommandError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid(&format!("{field} must not be empty")));
    }
    if trimmed.len() > max_bytes {
        return Err(invalid(&format!("{field} exceeds maximum length")));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(invalid(&format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn invalid(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_report(worker_id: &str, keepalive: bool) -> proto::ReportWorkerMetrics {
        proto::ReportWorkerMetrics {
            worker_id: worker_id.to_owned(),
            worker_version: Some("1.2.3".to_owned()),
            keepalive,
            uptime_seconds: 120,
            memory_bytes: 256 * 1024 * 1024,
            active_sources: 1,
            compute_backend: Some("cuda".to_owned()),
            frames_decoded_total: 100,
            frames_inferred_total: 50,
            frames_dropped_total: 2,
            decode_time_microseconds_total: 150_000,
            inference_time_microseconds_total: 400_000,
            detections_total: 12,
            events_published_total: 3,
            events_rejected_total: 1,
            faces_recognized_total: 4,
            faces_unknown_total: 2,
            scene_descriptions_total: 1,
            scene_descriptions_skipped_known_total: 3,
            scene_descriptions_failed_total: 0,
            scene_description_time_microseconds_total: 850_000,
            sources: vec![proto::WorkerSourceMetrics {
                source_id: "cam-front".to_owned(),
                frames_decoded_total: 100,
                frames_inferred_total: 50,
                frames_dropped_total: 2,
                decode_time_microseconds_total: 150_000,
                inference_time_microseconds_total: 400_000,
                detections_total: 12,
                active_tracks: 1,
                faces_recognized_total: 4,
                faces_unknown_total: 2,
            }],
        }
    }

    #[test]
    fn records_active_and_keepalive_reports_and_cleans_up_session() {
        let registry = Registry::default();
        let session = SessionId::from_u64(7);
        registry
            .record(session, sample_report("worker-a", false), 10_000)
            .unwrap();
        let snap = registry.snapshot(20_000);
        assert_eq!(snap.reports_total, 1);
        assert_eq!(snap.keepalives_total, 0);
        assert_eq!(snap.workers.len(), 1);
        assert!(!snap.workers[0].keepalive);
        assert_eq!(snap.workers[0].sources.len(), 1);

        registry
            .record(session, sample_report("worker-a", true), 70_000)
            .unwrap();
        let snap = registry.snapshot(80_000);
        assert_eq!(snap.reports_total, 2);
        assert_eq!(snap.keepalives_total, 1);
        assert_eq!(snap.workers.len(), 1);
        assert!(snap.workers[0].keepalive);

        // Stale workers are omitted from snapshot after TTL.
        let stale = registry.snapshot(70_000 + WORKER_STALE_TTL_MS + 1);
        assert!(stale.workers.is_empty());

        // Session close removes all entries owned by that session.
        registry.close_session(session);
        let closed = registry.snapshot(80_000);
        assert!(closed.workers.is_empty());
        assert_eq!(closed.reports_total, 2);
    }

    #[test]
    fn reconnect_transfers_worker_ownership_without_duplicate_entries() {
        let registry = Registry::default();
        let session_a = SessionId::from_u64(1);
        let session_b = SessionId::from_u64(2);

        registry
            .record(session_a, sample_report("worker-a", false), 10_000)
            .unwrap();
        let mut reconnected = sample_report("worker-a", true);
        reconnected.frames_decoded_total = 250;
        registry.record(session_b, reconnected, 20_000).unwrap();

        let overlap = registry.snapshot(25_000);
        assert_eq!(overlap.workers.len(), 1);
        assert_eq!(overlap.workers[0].frames_decoded_total, 250);

        // Closing the superseded session preserves the active replacement entry.
        registry.close_session(session_a);
        let after_old_close = registry.snapshot(25_000);
        assert_eq!(after_old_close.workers.len(), 1);
        assert_eq!(after_old_close.workers[0].frames_decoded_total, 250);

        // Closing the current owner removes the entry.
        registry.close_session(session_b);
        assert!(registry.snapshot(25_000).workers.is_empty());
    }

    #[test]
    fn enforces_max_workers_capacity_after_pruning_stale() {
        let registry = Registry::default();
        let session = SessionId::from_u64(10);
        for idx in 0..MAX_WORKERS {
            registry
                .record(
                    session,
                    sample_report(&format!("worker-{idx}"), true),
                    1_000,
                )
                .unwrap();
        }
        let err = registry
            .record(session, sample_report("worker-overflow", true), 2_000)
            .unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::Rejected);

        // Updating an existing worker still succeeds at capacity.
        registry
            .record(session, sample_report("worker-0", false), 3_000)
            .unwrap();

        // After TTL expires, stale entries are pruned and a new worker is admitted.
        registry
            .record(
                session,
                sample_report("worker-overflow", true),
                3_000 + WORKER_STALE_TTL_MS + 1,
            )
            .unwrap();
        assert_eq!(
            registry
                .snapshot(3_000 + WORKER_STALE_TTL_MS + 1)
                .workers
                .len(),
            1
        );
    }

    #[test]
    fn rejects_invalid_identifiers_and_oversized_sources() {
        let registry = Registry::default();
        let session = SessionId::from_u64(9);

        let mut empty_id = sample_report("", true);
        assert_eq!(
            registry
                .record(session, empty_id.clone(), 1_000)
                .unwrap_err()
                .code,
            proto::ErrorCode::InvalidRequest
        );
        empty_id.worker_id = "bad\nid".to_owned();
        assert_eq!(
            registry.record(session, empty_id, 1_000).unwrap_err().code,
            proto::ErrorCode::InvalidRequest
        );

        let mut too_many = sample_report("worker-b", false);
        too_many.sources = (0..=MAX_SOURCES_PER_WORKER)
            .map(|idx| proto::WorkerSourceMetrics {
                source_id: format!("cam-{idx}"),
                ..Default::default()
            })
            .collect();
        assert_eq!(
            registry.record(session, too_many, 1_000).unwrap_err().code,
            proto::ErrorCode::InvalidRequest
        );

        let mut duplicate = sample_report("worker-c", false);
        duplicate.sources.push(duplicate.sources[0].clone());
        assert_eq!(
            registry.record(session, duplicate, 1_000).unwrap_err().code,
            proto::ErrorCode::InvalidRequest
        );
    }
}
