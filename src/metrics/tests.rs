mod fixtures;

const MODES: [&str; 4] = ["onvif-pullpoint", "rtsp-metadata", "vendor", "unknown"];
const STATES: [&str; 12] = [
    "starting",
    "discovered",
    "discovering",
    "observed",
    "subscribed",
    "reconnecting",
    "stopped",
    "commit_unknown",
    "delivery-stalled",
    "authentication-failed",
    "unsupported",
    "unknown",
];

#[test]
fn renders_camera_event_counters_and_gauges() {
    let health = fixtures::health();
    let reports = [fixtures::report(Some(fixtures::evidence()))];
    let output = super::encode_health_with_events(
        &health,
        super::HealthMetricSnapshots::default(),
        &reports,
    )
    .expect("event health metrics encode");

    for (name, value) in [
        ("pulls", 101),
        ("empty_pulls", 2),
        ("notifications", 103),
        ("parse_errors", 4),
        ("reconnects", 5),
        ("renewals", 106),
        ("renew_failures", 7),
        ("deduplicated", 8),
        ("metadata_bytes", 4096),
        ("metadata_documents", 110),
        ("metadata_loss", 11),
        ("metadata_errors", 12),
        ("queue_drops", 13),
        ("delivery_stalls", 14),
        ("dropped", 15),
        ("snapshots", 116),
        ("snapshot_failures", 17),
    ] {
        assert_metric(&output, name, "counter", &format!("{name}_total"), value);
    }
    for (name, value) in [
        ("pull_advertised", 1),
        ("pull_capable", 0),
        ("unsubscribed", 0),
        ("lease_milliseconds", 12345),
        ("active", 3),
        ("metadata_available", 1),
    ] {
        assert_metric(&output, name, "gauge", name, value);
    }
    assert!(output.contains("keeppeek_server_uptime_seconds 42\n"));
    assert!(!output.contains("untrusted-report-name"));
}

#[test]
fn leaves_absent_event_evidence_untouched() {
    let health = fixtures::health();
    let baseline =
        super::encode_health_metrics(&health, None, None, None, None, None, None).unwrap();
    let mut baseline_lines = baseline.lines().collect::<Vec<_>>();
    baseline_lines.sort_unstable();
    let mut unmatched = fixtures::report(Some(fixtures::evidence()));
    unmatched.ip = "192.0.2.11".parse().unwrap();

    for reports in [Vec::new(), vec![fixtures::report(None)], vec![unmatched]] {
        let output = render(&health, &reports);
        assert!(!output.contains("keeppeek_camera_events_"));
        let mut lines = output.lines().collect::<Vec<_>>();
        lines.sort_unstable();
        assert_eq!(lines, baseline_lines);
    }
}

#[test]
fn keeps_advertised_and_working_pull_evidence_separate() {
    let health = fixtures::health();
    for pull_advertised in [None, Some(false), Some(true)] {
        for pull_capable in [false, true] {
            let reports = [fixtures::report(Some(crate::camera_events::Evidence {
                mode: "onvif-pullpoint",
                state: "discovered",
                pull_advertised,
                pull_capable,
                ..Default::default()
            }))];
            let output = render(&health, &reports);
            assert_metric(
                &output,
                "pull_capable",
                "gauge",
                "pull_capable",
                u64::from(pull_capable),
            );
            if let Some(advertised) = pull_advertised {
                assert_metric(
                    &output,
                    "pull_advertised",
                    "gauge",
                    "pull_advertised",
                    u64::from(advertised),
                );
            } else {
                assert!(!output.contains("keeppeek_camera_events_pull_advertised{"));
            }
        }
    }
}

#[test]
fn renders_fixed_mode_and_state_enumerations() {
    let health = fixtures::health();
    for mode in MODES {
        for state in STATES {
            let reports = [fixtures::report(Some(crate::camera_events::Evidence {
                mode,
                state,
                ..Default::default()
            }))];
            let output = render(&health, &reports);
            assert_enumeration(&output, "mode", &MODES, mode);
            assert_enumeration(&output, "state", &STATES, state);
        }
    }
}

#[test]
fn bounds_event_series_without_exporting_peer_data() {
    let mut health = fixtures::health();
    health.cameras[0].last_error = Some("Authorization: Bearer private-auth".to_owned());
    let mut evidence = fixtures::evidence();
    let baseline = render(&health, &[fixtures::report(Some(evidence.clone()))]);
    assert_eq!(event_samples(&baseline).len(), 39);

    evidence.mode = "http://private-user:private-password@camera.invalid/?token=private-token";
    evidence.state = "<ReferenceParameters>private-reference</ReferenceParameters>";
    evidence.kinds = (0..128)
        .map(|index| format!("private-kind-{index}"))
        .collect();
    evidence.kinds.extend([
        "{secret:private-camera-password}".to_owned(),
        "ANPR private-ABC123".to_owned(),
    ]);
    let output = render(&health, &[fixtures::report(Some(evidence))]);

    assert_eq!(event_samples(&output).len(), 39);
    assert_enumeration(&output, "mode", &MODES, "unknown");
    assert_enumeration(&output, "state", &STATES, "unknown");
    for forbidden in [
        "private-",
        "camera.invalid",
        "ReferenceParameters",
        "Authorization",
        "{secret:",
        "ANPR",
        "kind=",
    ] {
        assert!(!output.contains(forbidden), "exported {forbidden}");
    }
}

#[test]
fn rebuilds_event_metrics_from_each_snapshot() {
    let health = fixtures::health();
    let mut reports = [fixtures::report(Some(fixtures::evidence()))];
    let first = render(&health, &reports);
    let repeated = render(&health, &reports);
    assert_eq!(event_samples(&first), event_samples(&repeated));

    reports[0].events = Some(crate::camera_events::Evidence {
        mode: "vendor",
        state: "observed",
        unsubscribed: true,
        ..Default::default()
    });
    let reset = render(&health, &reports);
    assert_metric(&reset, "pulls", "counter", "pulls_total", 0);
    assert_metric(&reset, "unsubscribed", "gauge", "unsubscribed", 1);
    for name in ["lease_milliseconds", "active", "metadata_available"] {
        assert_metric(&reset, name, "gauge", name, 0);
    }
    assert_enumeration(&reset, "mode", &MODES, "vendor");
    assert_enumeration(&reset, "state", &STATES, "observed");
    assert!(!reset.contains("keeppeek_camera_events_pull_advertised{"));

    reports[0].events = None;
    let absent = render(&health, &reports);
    assert!(!absent.contains("keeppeek_camera_events_"));
}

#[test]
fn matches_event_reports_to_configured_camera_identities() {
    let mut health = fixtures::health();
    health.cameras.extend(fixtures::health().cameras);
    health.cameras[1].id = "back-door".to_owned();
    health.cameras[1].name = "Back Door".to_owned();
    health.cameras[1].ip = "192.0.2.11".to_owned();
    let first = fixtures::report(Some(fixtures::evidence()));
    let mut second = fixtures::report(Some(crate::camera_events::Evidence {
        pulls: 202,
        ..fixtures::evidence()
    }));
    second.ip = "192.0.2.11".parse().unwrap();
    let mut reports = [second, first];

    let output = render(&health, &reports);
    assert_metric(&output, "pulls", "counter", "pulls_total", 101);
    assert!(output.lines().any(|line| {
        line == "keeppeek_camera_events_pulls_total{camera_id=\"back-door\",camera_name=\"Back Door\"} 202"
    }));
    assert_eq!(event_samples(&output).len(), 78);
    assert_eq!(
        output
            .lines()
            .filter(|line| *line == "# TYPE keeppeek_camera_events_pulls counter")
            .count(),
        1
    );
    assert!(!output.contains("untrusted-report-name"));

    reports[0].events = None;
    let partial = render(&health, &reports);
    assert_eq!(event_samples(&partial).len(), 39);
    assert!(
        event_samples(&partial)
            .iter()
            .all(|line| !line.contains("back-door"))
    );
}

#[test]
fn preserves_large_counters_and_saturates_gauges() {
    let health = fixtures::health();
    let reports = [fixtures::report(Some(crate::camera_events::Evidence {
        pulls: u64::MAX,
        lease_ms: u64::MAX,
        ..Default::default()
    }))];
    let output = render(&health, &reports);
    assert_metric(&output, "pulls", "counter", "pulls_total", u64::MAX);
    assert_metric(
        &output,
        "lease_milliseconds",
        "gauge",
        "lease_milliseconds",
        i64::MAX.unsigned_abs(),
    );
}

fn render(
    health: &crate::health::ServerHealthResponse,
    reports: &[crate::stats::CameraHealthReport],
) -> String {
    super::encode_health_with_events(health, super::HealthMetricSnapshots::default(), reports)
        .expect("event health metrics encode")
}

fn event_samples(output: &str) -> Vec<&str> {
    let mut samples = output
        .lines()
        .filter(|line| line.starts_with("keeppeek_camera_events_"))
        .collect::<Vec<_>>();
    samples.sort_unstable();
    samples
}

fn assert_enumeration(output: &str, name: &str, candidates: &[&str], selected: &str) {
    let metadata = format!("# TYPE keeppeek_camera_events_{name} gauge");
    assert!(output.lines().any(|line| line == metadata), "{metadata}");
    let prefix = format!("keeppeek_camera_events_{name}{{");
    assert_eq!(
        output
            .lines()
            .filter(|line| line.starts_with(&prefix))
            .count(),
        candidates.len()
    );
    for candidate in candidates {
        let value = u64::from(*candidate == selected);
        let sample = format!(
            "{prefix}camera_id=\"front-door\",camera_name=\"Front Door\",{name}=\"{candidate}\"}} {value}"
        );
        assert!(output.lines().any(|line| line == sample), "{sample}");
    }
}

fn assert_metric(output: &str, name: &str, kind: &str, sample: &str, value: u64) {
    let metadata = format!("# TYPE keeppeek_camera_events_{name} {kind}");
    assert!(output.lines().any(|line| line == metadata), "{metadata}");
    let sample = format!(
        "keeppeek_camera_events_{sample}{{camera_id=\"front-door\",camera_name=\"Front Door\"}} {value}"
    );
    assert!(output.lines().any(|line| line == sample), "{sample}");
}

#[test]
fn renders_external_analysis_worker_and_source_metrics() {
    let health = fixtures::health();
    let output = super::encode_health_with_events(
        &health,
        super::HealthMetricSnapshots {
            worker_metrics: Some(super::WorkerMetricsSnapshot {
                reports_total: 4,
                keepalives_total: 1,
                workers: vec![super::WorkerReportSnapshot {
                    worker_id: "worker-1".to_owned(),
                    worker_version: Some("1.0.0".to_owned()),
                    keepalive: true,
                    last_seen_timestamp_seconds: 1_700_000_000,
                    uptime_seconds: 300,
                    memory_bytes: 512 * 1024 * 1024,
                    active_sources: 1,
                    compute_backend: "cuda".to_owned(),
                    frames_decoded_total: 240,
                    frames_inferred_total: 120,
                    frames_dropped_total: 3,
                    decode_time_microseconds_total: 500_000,
                    inference_time_microseconds_total: 1_200_000,
                    gpu_handoff_time_microseconds_total: 40_000,
                    motion_time_microseconds_total: 30_000,
                    preprocessing_time_microseconds_total: 60_000,
                    result_readback_time_microseconds_total: 15_000,
                    postprocessing_time_microseconds_total: 80_000,
                    model_request_time_microseconds_total: 1_275_000,
                    jpeg_encode_time_microseconds_total: 9_400,
                    detections_total: 18,
                    events_published_total: 5,
                    events_rejected_total: 1,
                    faces_recognized_total: 6,
                    faces_unknown_total: 2,
                    scene_descriptions_total: 2,
                    scene_descriptions_skipped_known_total: 6,
                    scene_descriptions_failed_total: 0,
                    scene_description_time_microseconds_total: 1_700_000,
                    scene_queue_depth: 1,
                    scene_in_flight: true,
                    last_scene_description_time_microseconds: 834_000,
                    models: vec![super::WorkerModelMetricsSnapshot {
                        model_id: "rtdetrv4".to_owned(),
                        runs_total: 120,
                        items_total: 120,
                        inference_time_microseconds_total: 1_200_000,
                        last_inference_time_microseconds: 9_800,
                    }],
                    sources: vec![super::WorkerSourceMetricsSnapshot {
                        source_id: "cam-front".to_owned(),
                        state: "detecting".to_owned(),
                        variant_id: Some("sub".to_owned()),
                        active_models: vec!["rtdetrv4".to_owned()],
                        active_classes: vec!["person".to_owned()],
                        frames_decoded_total: 240,
                        frames_inferred_total: 120,
                        frames_dropped_total: 3,
                        decode_time_microseconds_total: 500_000,
                        inference_time_microseconds_total: 1_200_000,
                        gpu_handoff_time_microseconds_total: 40_000,
                        motion_time_microseconds_total: 30_000,
                        preprocessing_time_microseconds_total: 60_000,
                        result_readback_time_microseconds_total: 15_000,
                        postprocessing_time_microseconds_total: 80_000,
                        model_request_time_microseconds_total: 1_275_000,
                        jpeg_encode_time_microseconds_total: 9_400,
                        last_decode_time_microseconds: 2_100,
                        last_inference_time_microseconds: 9_800,
                        last_gpu_handoff_time_microseconds: 300,
                        last_motion_time_microseconds: 250,
                        last_preprocessing_time_microseconds: 500,
                        last_result_readback_time_microseconds: 120,
                        last_postprocessing_time_microseconds: 650,
                        last_model_request_time_microseconds: 10_420,
                        last_jpeg_encode_time_microseconds: 880,
                        latency_p50_microseconds: 11_500,
                        latency_p95_microseconds: 16_800,
                        effective_fps: 14.5,
                        detections_total: 18,
                        active_tracks: 2,
                        faces_recognized_total: 6,
                        faces_unknown_total: 2,
                    }],
                }],
            }),
            ..Default::default()
        },
        &[],
    )
    .expect("worker metrics encode");

    assert!(output.contains("keeppeek_external_analysis_worker_reports_total 4\n"));
    assert!(output.contains("keeppeek_external_analysis_worker_keepalives_total 1\n"));
    assert!(output.contains("keeppeek_external_analysis_workers_active 1\n"));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_info{worker_id=\"worker-1\",version=\"1.0.0\",backend=\"cuda\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_keepalive{worker_id=\"worker-1\",backend=\"cuda\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_frames_decoded_total{worker_id=\"worker-1\",backend=\"cuda\"} 240\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_frames_inferred_total{worker_id=\"worker-1\",backend=\"cuda\"} 120\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_scene_descriptions_skipped_known_total{worker_id=\"worker-1\",backend=\"cuda\"} 6\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_scene_queue_depth{worker_id=\"worker-1\",backend=\"cuda\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_scene_in_flight{worker_id=\"worker-1\",backend=\"cuda\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_last_scene_description_time_microseconds{worker_id=\"worker-1\",backend=\"cuda\"} 834000\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_stage_time_microseconds_total{worker_id=\"worker-1\",stage=\"preprocessing\"} 60000\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_stage_time_microseconds_total{worker_id=\"worker-1\",stage=\"scene_description\"} 1700000\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_stage_time_microseconds_total{worker_id=\"worker-1\",stage=\"jpeg_encode\"} 9400\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_model_runs_total{worker_id=\"worker-1\",model_id=\"rtdetrv4\"} 120\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_model_last_inference_time_microseconds{worker_id=\"worker-1\",model_id=\"rtdetrv4\"} 9800\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_info{worker_id=\"worker-1\",source_id=\"cam-front\",variant_id=\"sub\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_state{worker_id=\"worker-1\",source_id=\"cam-front\",state=\"detecting\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_active_model{worker_id=\"worker-1\",source_id=\"cam-front\",model_id=\"rtdetrv4\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_active_class{worker_id=\"worker-1\",source_id=\"cam-front\",class=\"person\"} 1\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_effective_fps{worker_id=\"worker-1\",source_id=\"cam-front\"} 14.5\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_latency_microseconds{worker_id=\"worker-1\",source_id=\"cam-front\",quantile=\"p50\"} 11500\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_latency_microseconds{worker_id=\"worker-1\",source_id=\"cam-front\",quantile=\"p95\"} 16800\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_stage_time_microseconds_total{worker_id=\"worker-1\",source_id=\"cam-front\",stage=\"postprocessing\"} 80000\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_last_stage_time_microseconds{worker_id=\"worker-1\",source_id=\"cam-front\",stage=\"inference\"} 9800\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_stage_time_microseconds_total{worker_id=\"worker-1\",source_id=\"cam-front\",stage=\"jpeg_encode\"} 9400\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_last_stage_time_microseconds{worker_id=\"worker-1\",source_id=\"cam-front\",stage=\"jpeg_encode\"} 880\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_detections_total{worker_id=\"worker-1\",source_id=\"cam-front\"} 18\n"
    ));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_source_active_tracks{worker_id=\"worker-1\",source_id=\"cam-front\"} 2\n"
    ));
}

#[test]
fn handles_worker_metric_defaults_escaping_and_extreme_values() {
    let health = fixtures::health();
    let output = super::encode_health_with_events(
        &health,
        super::HealthMetricSnapshots {
            worker_metrics: Some(super::WorkerMetricsSnapshot {
                reports_total: u64::MAX,
                keepalives_total: 0,
                workers: vec![super::WorkerReportSnapshot {
                    worker_id: "worker-\"a\"\\1".to_owned(),
                    worker_version: None,
                    keepalive: false,
                    uptime_seconds: u64::MAX,
                    memory_bytes: u64::MAX,
                    active_sources: 1,
                    compute_backend: "unknown".to_owned(),
                    frames_decoded_total: u64::MAX,
                    ..Default::default()
                }],
            }),
            ..Default::default()
        },
        &[],
    )
    .expect("worker edge-case metrics encode");

    assert!(output.contains(&format!(
        "keeppeek_external_analysis_worker_reports_total {}\n",
        u64::MAX
    )));
    assert!(output.contains(
        "keeppeek_external_analysis_worker_info{worker_id=\"worker-\\\"a\\\"\\\\1\",version=\"unknown\",backend=\"unknown\"} 1\n"
    ));
    assert!(output.contains(&format!(
        "keeppeek_external_analysis_worker_uptime_seconds{{worker_id=\"worker-\\\"a\\\"\\\\1\",backend=\"unknown\"}} {}\n",
        i64::MAX
    )));
    assert!(output.contains(&format!(
        "keeppeek_external_analysis_worker_frames_decoded_total{{worker_id=\"worker-\\\"a\\\"\\\\1\",backend=\"unknown\"}} {}\n",
        u64::MAX
    )));
}
