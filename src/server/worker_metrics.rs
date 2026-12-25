//! Bounded in-memory registry for cumulative metrics reported by external analysis workers.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use super::ControlCommandError;
use crate::api::proto;
use crate::metrics::{
    WorkerMetricsSnapshot, WorkerModelMetricsSnapshot, WorkerReportSnapshot,
    WorkerSourceMetricsSnapshot,
};
use crate::webrtc::SessionId;

const MAX_WORKERS: usize = 32;
const MAX_SOURCES_PER_WORKER: usize = 64;
const MAX_MODELS_PER_WORKER: usize = 32;
const MAX_ACTIVE_MODELS_PER_SOURCE: usize = 16;
const MAX_ACTIVE_CLASSES_PER_SOURCE: usize = 16;
const MAX_ID_BYTES: usize = 128;
const MAX_LABEL_BYTES: usize = 64;
pub(super) const WORKER_STALE_TTL_MS: u64 = 180_000;

const ALLOWED_SOURCE_STATES: &[&str] = &[
    "off",
    "starting",
    "detecting",
    "behind",
    "paused",
    "reconnecting",
    "failed",
    "unknown",
];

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
    /// Records or replaces a worker's full cumulative metrics snapshot.
    ///
    /// Reconnecting workers transfer ownership of `worker_id` to the new session.
    /// `keepalive = true` reports replace the stored snapshot just like active reports,
    /// so callers must continue sending current cumulative totals on keepalives.
    pub(super) fn record(
        &self,
        session_id: SessionId,
        report: proto::ReportWorkerMetrics,
        now_ms: u64,
    ) -> Result<(), ControlCommandError> {
        let worker_id = validate_token("worker_id", &report.worker_id, MAX_ID_BYTES)?;
        let worker_version = validate_optional_token(
            "worker_version",
            report.worker_version.as_deref(),
            MAX_LABEL_BYTES,
        )?;
        let compute_backend = validate_optional_token(
            "compute_backend",
            report.compute_backend.as_deref(),
            MAX_LABEL_BYTES,
        )?;
        if report.sources.len() > MAX_SOURCES_PER_WORKER {
            return Err(invalid("too many source entries in worker metrics report"));
        }
        if report.models.len() > MAX_MODELS_PER_WORKER {
            return Err(invalid("too many model entries in worker metrics report"));
        }

        let mut sources = Vec::with_capacity(report.sources.len());
        let mut seen_sources = BTreeSet::new();
        for source in report.sources {
            let source_id = validate_token("source_id", &source.source_id, MAX_ID_BYTES)?;
            if !seen_sources.insert(source_id.clone()) {
                return Err(invalid("duplicate source_id in worker metrics report"));
            }
            let state = validate_source_state(&source.state)?;
            let variant_id = validate_optional_token(
                "variant_id",
                source.variant_id.as_deref(),
                MAX_LABEL_BYTES,
            )?;
            let active_models = validate_unique_tokens(
                "active_models",
                source.active_models,
                MAX_ACTIVE_MODELS_PER_SOURCE,
                MAX_ID_BYTES,
            )?;
            let active_classes = validate_unique_tokens(
                "active_classes",
                source.active_classes,
                MAX_ACTIVE_CLASSES_PER_SOURCE,
                MAX_LABEL_BYTES,
            )?;
            if !source.effective_fps.is_finite() || source.effective_fps < 0.0 {
                return Err(invalid(
                    "effective_fps must be finite and non-negative in worker metrics report",
                ));
            }
            sources.push(WorkerSourceMetricsSnapshot {
                source_id,
                state,
                variant_id,
                active_models,
                active_classes,
                frames_decoded_total: source.frames_decoded_total,
                frames_inferred_total: source.frames_inferred_total,
                frames_dropped_total: source.frames_dropped_total,
                decode_time_microseconds_total: source.decode_time_microseconds_total,
                inference_time_microseconds_total: source.inference_time_microseconds_total,
                gpu_handoff_time_microseconds_total: source.gpu_handoff_time_microseconds_total,
                motion_time_microseconds_total: source.motion_time_microseconds_total,
                preprocessing_time_microseconds_total: source.preprocessing_time_microseconds_total,
                result_readback_time_microseconds_total: source
                    .result_readback_time_microseconds_total,
                postprocessing_time_microseconds_total: source
                    .postprocessing_time_microseconds_total,
                model_request_time_microseconds_total: source.model_request_time_microseconds_total,
                jpeg_encode_time_microseconds_total: source.jpeg_encode_time_microseconds_total,
                last_decode_time_microseconds: source.last_decode_time_microseconds,
                last_inference_time_microseconds: source.last_inference_time_microseconds,
                last_gpu_handoff_time_microseconds: source.last_gpu_handoff_time_microseconds,
                last_motion_time_microseconds: source.last_motion_time_microseconds,
                last_preprocessing_time_microseconds: source.last_preprocessing_time_microseconds,
                last_result_readback_time_microseconds: source
                    .last_result_readback_time_microseconds,
                last_postprocessing_time_microseconds: source.last_postprocessing_time_microseconds,
                last_model_request_time_microseconds: source.last_model_request_time_microseconds,
                last_jpeg_encode_time_microseconds: source.last_jpeg_encode_time_microseconds,
                latency_p50_microseconds: source.latency_p50_microseconds,
                latency_p95_microseconds: source.latency_p95_microseconds,
                effective_fps: if source.effective_fps == 0.0 {
                    0.0
                } else {
                    f64::from(source.effective_fps)
                },
                detections_total: source.detections_total,
                active_tracks: u64::from(source.active_tracks),
                faces_recognized_total: source.faces_recognized_total,
                faces_unknown_total: source.faces_unknown_total,
            });
        }

        let mut models = Vec::with_capacity(report.models.len());
        let mut seen_models = BTreeSet::new();
        for model in report.models {
            let model_id = validate_token("model_id", &model.model_id, MAX_ID_BYTES)?;
            if !seen_models.insert(model_id.clone()) {
                return Err(invalid("duplicate model_id in worker metrics report"));
            }
            models.push(WorkerModelMetricsSnapshot {
                model_id,
                runs_total: model.runs_total,
                items_total: model.items_total,
                inference_time_microseconds_total: model.inference_time_microseconds_total,
                last_inference_time_microseconds: model.last_inference_time_microseconds,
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
            gpu_handoff_time_microseconds_total: report.gpu_handoff_time_microseconds_total,
            motion_time_microseconds_total: report.motion_time_microseconds_total,
            preprocessing_time_microseconds_total: report.preprocessing_time_microseconds_total,
            result_readback_time_microseconds_total: report.result_readback_time_microseconds_total,
            postprocessing_time_microseconds_total: report.postprocessing_time_microseconds_total,
            model_request_time_microseconds_total: report.model_request_time_microseconds_total,
            jpeg_encode_time_microseconds_total: report.jpeg_encode_time_microseconds_total,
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
            scene_queue_depth: u64::from(report.scene_queue_depth),
            scene_in_flight: report.scene_in_flight,
            last_scene_description_time_microseconds: report
                .last_scene_description_time_microseconds,
            models,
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

fn validate_source_state(value: &str) -> Result<String, ControlCommandError> {
    if value.len() > MAX_LABEL_BYTES {
        return Err(invalid("state exceeds maximum length"));
    }
    if value.trim().is_empty() {
        return Ok("unknown".to_owned());
    }
    let normalized = validate_token("state", value, MAX_LABEL_BYTES)?;
    if !ALLOWED_SOURCE_STATES.contains(&normalized.as_str()) {
        return Err(invalid("unsupported source state in worker metrics report"));
    }
    Ok(normalized)
}

fn validate_optional_token(
    field: &str,
    value: Option<&str>,
    max_bytes: usize,
) -> Result<Option<String>, ControlCommandError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    if raw.len() > max_bytes {
        return Err(invalid(&format!("{field} exceeds maximum length")));
    }
    if raw.trim().is_empty() {
        return Ok(None);
    }
    validate_token(field, raw, max_bytes).map(Some)
}

fn validate_unique_tokens(
    field: &str,
    values: Vec<String>,
    max_items: usize,
    max_bytes: usize,
) -> Result<Vec<String>, ControlCommandError> {
    if values.len() > max_items {
        return Err(invalid(&format!(
            "too many {field} entries in worker metrics report"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        let token = validate_token(field, &value, max_bytes)?;
        if !seen.insert(token.clone()) {
            return Err(invalid(&format!(
                "duplicate {field} entry in worker metrics report"
            )));
        }
        out.push(token);
    }
    Ok(out)
}

fn validate_token(
    field: &str,
    value: &str,
    max_bytes: usize,
) -> Result<String, ControlCommandError> {
    if value.len() > max_bytes {
        return Err(invalid(&format!("{field} exceeds maximum length")));
    }
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid(&format!("{field} must not be empty")));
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
            gpu_handoff_time_microseconds_total: 20_000,
            motion_time_microseconds_total: 15_000,
            preprocessing_time_microseconds_total: 25_000,
            result_readback_time_microseconds_total: 5_000,
            postprocessing_time_microseconds_total: 30_000,
            model_request_time_microseconds_total: 430_000,
            jpeg_encode_time_microseconds_total: 4_200,
            detections_total: 12,
            events_published_total: 3,
            events_rejected_total: 1,
            faces_recognized_total: 4,
            faces_unknown_total: 2,
            scene_descriptions_total: 1,
            scene_descriptions_skipped_known_total: 3,
            scene_descriptions_failed_total: 0,
            scene_description_time_microseconds_total: 850_000,
            scene_queue_depth: 2,
            scene_in_flight: true,
            last_scene_description_time_microseconds: 834_000,
            models: vec![proto::WorkerModelMetrics {
                model_id: "rtdetrv4".to_owned(),
                runs_total: 50,
                items_total: 50,
                inference_time_microseconds_total: 400_000,
                last_inference_time_microseconds: 8_100,
            }],
            sources: vec![proto::WorkerSourceMetrics {
                source_id: "cam-front".to_owned(),
                state: "detecting".to_owned(),
                variant_id: Some("sub".to_owned()),
                active_models: vec!["rtdetrv4".to_owned()],
                active_classes: vec!["person".to_owned()],
                frames_decoded_total: 100,
                frames_inferred_total: 50,
                frames_dropped_total: 2,
                decode_time_microseconds_total: 150_000,
                inference_time_microseconds_total: 400_000,
                gpu_handoff_time_microseconds_total: 20_000,
                motion_time_microseconds_total: 15_000,
                preprocessing_time_microseconds_total: 25_000,
                result_readback_time_microseconds_total: 5_000,
                postprocessing_time_microseconds_total: 30_000,
                model_request_time_microseconds_total: 430_000,
                jpeg_encode_time_microseconds_total: 4_200,
                last_decode_time_microseconds: 1_500,
                last_inference_time_microseconds: 8_100,
                last_gpu_handoff_time_microseconds: 250,
                last_motion_time_microseconds: 300,
                last_preprocessing_time_microseconds: 400,
                last_result_readback_time_microseconds: 120,
                last_postprocessing_time_microseconds: 600,
                last_model_request_time_microseconds: 8_620,
                last_jpeg_encode_time_microseconds: 750,
                latency_p50_microseconds: 9_600,
                latency_p95_microseconds: 14_200,
                effective_fps: 12.5,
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
        assert!(snap.workers[0].scene_in_flight);
        assert_eq!(snap.workers[0].scene_queue_depth, 2);
        assert_eq!(snap.workers[0].models.len(), 1);
        assert_eq!(snap.workers[0].sources.len(), 1);
        assert_eq!(snap.workers[0].sources[0].state, "detecting");
        assert_eq!(snap.workers[0].sources[0].active_classes, vec!["person"]);
        assert_eq!(snap.workers[0].sources[0].latency_p95_microseconds, 14_200);
        assert_eq!(snap.workers[0].jpeg_encode_time_microseconds_total, 4_200);
        assert_eq!(
            snap.workers[0].sources[0].last_jpeg_encode_time_microseconds,
            750
        );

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
    fn rejects_invalid_identifiers_states_fps_and_oversized_collections() {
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

        let mut bad_state = sample_report("worker-state", false);
        bad_state.sources[0].state = "exploding".to_owned();
        assert_eq!(
            registry.record(session, bad_state, 1_000).unwrap_err().code,
            proto::ErrorCode::InvalidRequest
        );

        for invalid_fps in [f32::NAN, f32::INFINITY, -1.0] {
            let mut bad_fps = sample_report("worker-fps", false);
            bad_fps.sources[0].effective_fps = invalid_fps;
            assert_eq!(
                registry.record(session, bad_fps, 1_000).unwrap_err().code,
                proto::ErrorCode::InvalidRequest
            );
        }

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

        let mut dup_model = sample_report("worker-dm", false);
        dup_model.models.push(dup_model.models[0].clone());
        assert_eq!(
            registry.record(session, dup_model, 1_000).unwrap_err().code,
            proto::ErrorCode::InvalidRequest
        );

        let mut too_many_models = sample_report("worker-mm", false);
        too_many_models.models = (0..=MAX_MODELS_PER_WORKER)
            .map(|idx| proto::WorkerModelMetrics {
                model_id: format!("model-{idx}"),
                ..Default::default()
            })
            .collect();
        assert_eq!(
            registry
                .record(session, too_many_models, 1_000)
                .unwrap_err()
                .code,
            proto::ErrorCode::InvalidRequest
        );

        let mut too_many_classes = sample_report("worker-mc", false);
        too_many_classes.sources[0].active_classes = (0..=MAX_ACTIVE_CLASSES_PER_SOURCE)
            .map(|idx| format!("cls-{idx}"))
            .collect();
        assert_eq!(
            registry
                .record(session, too_many_classes, 1_000)
                .unwrap_err()
                .code,
            proto::ErrorCode::InvalidRequest
        );

        let mut dup_active_model = sample_report("worker-am", false);
        dup_active_model.sources[0]
            .active_models
            .push("rtdetrv4".to_owned());
        assert_eq!(
            registry
                .record(session, dup_active_model, 1_000)
                .unwrap_err()
                .code,
            proto::ErrorCode::InvalidRequest
        );

        // Whitespace-only optional metadata normalizes to absent/"unknown".
        let mut blank_optionals = sample_report("worker-blank", true);
        blank_optionals.worker_version = Some("   ".to_owned());
        blank_optionals.compute_backend = Some("   ".to_owned());
        blank_optionals.sources[0].state = "   ".to_owned();
        blank_optionals.sources[0].variant_id = Some("   ".to_owned());
        registry.record(session, blank_optionals, 1_000).unwrap();
        let snap = registry.snapshot(2_000);
        let worker = snap
            .workers
            .iter()
            .find(|entry| entry.worker_id == "worker-blank")
            .unwrap();
        assert_eq!(worker.worker_version, None);
        assert_eq!(worker.compute_backend, "unknown");
        assert_eq!(worker.sources[0].state, "unknown");
        assert_eq!(worker.sources[0].variant_id, None);

        // 128-byte model ID is accepted consistently in both models and active_models.
        let long_model_id = "m".repeat(MAX_ID_BYTES);
        let mut long_model = sample_report("worker-long-model", true);
        long_model.models[0].model_id.clone_from(&long_model_id);
        long_model.sources[0].active_models = vec![long_model_id];
        registry.record(session, long_model, 1_500).unwrap();

        // Oversized whitespace-only optional field is rejected.
        let mut huge_blank = sample_report("worker-huge-blank", true);
        huge_blank.worker_version = Some(" ".repeat(MAX_LABEL_BYTES + 1));
        assert_eq!(
            registry
                .record(session, huge_blank, 1_500)
                .unwrap_err()
                .code,
            proto::ErrorCode::InvalidRequest
        );

        // Leading/trailing whitespace padding beyond max_bytes is rejected.
        let mut padded_id = sample_report(&format!("{}x", " ".repeat(MAX_ID_BYTES)), true);
        padded_id.sources.clear();
        assert_eq!(
            registry.record(session, padded_id, 2_000).unwrap_err().code,
            proto::ErrorCode::InvalidRequest
        );
    }
}
