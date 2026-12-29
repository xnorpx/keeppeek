use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{SystemTime, UNIX_EPOCH};

use keeppeek::cameras::tapo::TapoControlPool;
use keeppeek::cameras::{Camera, CameraConfig, configured_cameras};
use keeppeek::shutdown::Shutdown;
use keeppeek::tapo::recordings::{
    SDVOD_DURATION_SECS_MAX, SdvodRequest, download_sdvod_with_pool, search_recordings_with_pool,
};
use test_tapo::{DeviceProfile, FakeTapo};

fn build_tapo_recording_camera(
    ip: Ipv4Addr,
    control_port: u16,
    media_port: u16,
    sha256: &str,
) -> Camera {
    let toml_text = format!(
        "ip = \"{ip}\"\n\
         name = \"tapo-rec-{ip}\"\n\
         manufacturer = \"TP-Link\"\n\
         username = \"admin\"\n\
         password = \"secret123\"\n\
         main_rtsp_url = \"rtsp://{ip}:554/stream1\"\n\
         [tapo]\n\
         protocol = \"legacy_https\"\n\
         control_port = {control_port}\n\
         media_port = {media_port}\n\
         tls_mode = \"pinned_sha256\"\n\
         tls_sha256 = \"{sha256}\"\n"
    );
    let config: CameraConfig = toml::from_str(&toml_text).expect("valid Tapo recording TOML");
    let mut map = HashMap::new();
    map.insert("tapo".to_owned(), vec![config]);
    configured_cameras(&map)
        .remove(&IpAddr::V4(ip))
        .expect("configured Tapo camera")
}

#[test]
fn tapo_sdvod_downloads_bounded_ts_refreshes_user_id_and_preserves_control_pool() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::direct_fixed().with_timezone_offset_secs(0))
        .credentials("admin", "secret123")
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    fake.trigger_expired_vod_user_id(1);

    let cam = build_tapo_recording_camera(
        Ipv4Addr::LOCALHOST,
        fake.legacy_address().port(),
        fake.media_address().port(),
        &fake.tls_cert().sha256_hex,
    );
    let pool = TapoControlPool::global();
    let now_secs = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap();
    let clips = search_recordings_with_pool(&cam, pool, 0, now_secs - 300, now_secs).unwrap();
    assert!(!clips.is_empty(), "FakeTapo exposes seeded SD recordings");
    assert_eq!(clips[0].end_time_secs - clips[0].start_time_secs, 60);

    let req = SdvodRequest::new(1_700_000_000, 1_700_000_060, 2 * 1024 * 1024).unwrap();
    let shutdown = Shutdown::new();
    let download = download_sdvod_with_pool(&cam, pool, &req, &shutdown).unwrap();

    assert!(download.user_id_refreshed);
    assert_eq!(download.duration_secs, 60);
    assert!(!download.ts_bytes.is_empty());
    assert_eq!(
        download.ts_bytes.first().copied(),
        Some(0x47),
        "downloaded sdvod payload must start with MPEG-TS sync byte"
    );

    // Subsequent control query on the same pool must still succeed with monotonic seq.
    let clips_after = search_recordings_with_pool(&cam, pool, 0, now_secs - 300, now_secs).unwrap();
    assert_eq!(clips_after.len(), clips.len());
}

#[test]
fn tapo_sdvod_enforces_duration_range_and_byte_caps() {
    let over_duration = i64::try_from(SDVOD_DURATION_SECS_MAX).unwrap() + 1;
    assert!(SdvodRequest::new(1_700_000_000, 1_700_000_000 + over_duration, 65_536).is_err());
    assert!(SdvodRequest::new(1_700_000_100, 1_700_000_000, 65_536).is_err());
    assert!(SdvodRequest::new(1_700_000_000, 1_700_000_060, 0).is_err());

    let fake = FakeTapo::builder()
        .profile(DeviceProfile::direct_fixed().with_timezone_offset_secs(0))
        .credentials("admin", "secret123")
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    let cam = build_tapo_recording_camera(
        Ipv4Addr::LOCALHOST,
        fake.legacy_address().port(),
        fake.media_address().port(),
        &fake.tls_cert().sha256_hex,
    );
    let pool = TapoControlPool::global();
    let tiny_cap = SdvodRequest::new(1_700_000_000, 1_700_000_060, 16).unwrap();
    let err = download_sdvod_with_pool(&cam, pool, &tiny_cap, &Shutdown::new())
        .expect_err("download exceeding max_bytes cap must fail");
    let tapo_err = err
        .downcast_ref::<tapo::error::Error>()
        .expect("tiny cap must surface tapo::error::Error");
    assert_eq!(
        tapo_err.kind(),
        tapo::error::ErrorKind::LimitExceeded,
        "unexpected error for tiny byte cap: {err}"
    );
}
