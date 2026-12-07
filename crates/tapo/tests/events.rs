//! Integration tests for Tapo detection-history reconciliation, clock skew, and dedup.

use serde_json::json;

use tapo::error::ErrorKind;
use tapo::events::{
    ClockCalibration, DetectionWatermark, EventKind, build_search_detection_list,
    normalize_event_kind, reconcile_detection_list,
};

#[test]
fn normalizes_known_and_unknown_event_kinds() {
    assert_eq!(normalize_event_kind("2"), EventKind::Motion);
    assert_eq!(normalize_event_kind("6"), EventKind::Person);
    assert_eq!(normalize_event_kind("32"), EventKind::Vehicle);
    assert_eq!(normalize_event_kind("31"), EventKind::Pet);
    assert_eq!(normalize_event_kind("33"), EventKind::Package);
    assert_eq!(normalize_event_kind("7"), EventKind::LineCrossing);
    assert_eq!(normalize_event_kind("8"), EventKind::Tamper);
    assert_eq!(normalize_event_kind("10"), EventKind::BabyCry);
    assert_eq!(normalize_event_kind("34"), EventKind::Bark);
    assert_eq!(normalize_event_kind("35"), EventKind::Meow);
    assert_eq!(normalize_event_kind("36"), EventKind::GlassBreak);
    assert_eq!(normalize_event_kind("ring"), EventKind::DoorbellRing);
    assert_eq!(
        normalize_event_kind("future_sensor"),
        EventKind::Unknown("future_sensor".to_owned())
    );
}

#[test]
fn watermark_overlap_deduplication_and_clock_skew_plausibility() {
    let calibration = ClockCalibration {
        camera_now_secs: 1_700_000_000 - 3600,
        local_now_secs: 1_700_000_000,
        timezone_offset_secs: Some(-3600),
    };
    let mut watermark = DetectionWatermark::new(60).unwrap();

    let (w_start, w_end) = watermark.next_device_window(1_700_000_000, &calibration);
    assert!(w_start < w_end);
    let req = build_search_detection_list(0, w_start, w_end, 0, 100).unwrap();
    assert_eq!(req.method, "searchDetectionList");

    let resp = json!({
        "playback": {
            "search_detection_list": [
                {"start_time": 1_700_000_000 - 3700, "end_time": 1_700_000_000 - 3680, "alarm_type": "6"},
                {"start_time": 1_700_000_000 - 3700, "end_time": 1_700_000_000 - 3680, "alarm_type": "6"}
            ]
        }
    });
    let first = reconcile_detection_list(
        "cam-1",
        Some("child-a"),
        0,
        &resp,
        &calibration,
        &mut watermark,
        1_700_000_000,
    )
    .unwrap();
    assert_eq!(first.len(), 1);
    assert!(first[0].camera_clock_plausible);
    assert_eq!(first[0].key.kind, EventKind::Person);
    assert_eq!(first[0].key.start_ms, (1_700_000_000 - 100) * 1000);
    assert_eq!(watermark.last_timestamp_secs(), Some(1_700_000_000 - 80));

    // Replayed overlap returns zero duplicates.
    let second = reconcile_detection_list(
        "cam-1",
        Some("child-a"),
        0,
        &resp,
        &calibration,
        &mut watermark,
        1_700_000_010,
    )
    .unwrap();
    assert!(second.is_empty());

    // Implausible far-future camera event falls back to receipt time and preserves diagnostic flag.
    let future_resp = json!({
        "playback": {
            "search_detection_list": [
                {"start_time": 1_700_000_000 + 50_000, "end_time": 1_700_000_000 + 50_010, "alarm_type": "2"}
            ]
        }
    });
    let skewed = reconcile_detection_list(
        "cam-1",
        None,
        0,
        &future_resp,
        &calibration,
        &mut watermark,
        1_700_000_020,
    )
    .unwrap();
    assert_eq!(skewed.len(), 1);
    assert!(!skewed[0].camera_clock_plausible);
    assert_eq!(skewed[0].key.start_ms, 1_700_000_020 * 1000);
}

#[test]
fn rejects_invalid_detection_ranges() {
    assert_eq!(
        build_search_detection_list(0, 200, 100, 0, 10)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        build_search_detection_list(0, 100, 200, 0, 5000)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
}
