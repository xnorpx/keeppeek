use super::*;
use crate::{
    cameras::{
        Camera, CameraBackend, CameraCapabilities, CameraConfig, CameraPorts, CameraRecordingMode,
        CameraTransport, DeviceInfo,
    },
    config::{
        Secrets, StorageToml, config_from_table_for_test, is_reserved_section, load_config,
        remove_camera, write_private_file,
    },
    keeppeek::KeepPeekEvent,
    privacy::PrivacyRegistry,
    reolink::ReolinkLoop,
    shutdown::Shutdown,
    stats::HealthRegistry,
    storage::{EventStore, RecordingCatalog, RecordingDemand, StorageConfig, StorageEngine},
};
use base64::Engine;
use image::{ImageFormat, Rgb, RgbImage};
use std::{
    collections::{HashMap, hash_map::RandomState},
    hash::BuildHasher,
    io::{BufRead, BufReader, Cursor, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU16, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

struct TempDirGuard(PathBuf);

fn test_storage_config(dir: &Path) -> StorageConfig {
    // Disable free-space safety pauses so temporary CI/dev drives below 20 GiB do not stall clip tests.
    StorageConfig::from_toml(&StorageToml {
        medium_term_path: Some(dir.join("recordings").to_string_lossy().into_owned()),
        long_term_path: Some(dir.join("recordings").to_string_lossy().into_owned()),
        recording_catalog_path: Some(dir.join("recordings.db").to_string_lossy().into_owned()),
        event_thumbnail_path: Some(dir.join("thumbs").to_string_lossy().into_owned()),
        minimum_free_gb: 0,
        warning_free_gb: 0,
        critical_free_gb: 0,
        cleanup_hysteresis_gb: 0,
        ..StorageToml::default()
    })
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn synthetic_jpeg_bytes() -> Vec<u8> {
    let mut img = RgbImage::new(8, 8);
    for px in img.pixels_mut() {
        *px = Rgb([200, 120, 40]);
    }
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)
        .unwrap();
    out
}

fn test_camera(ip: IpAddr, name: &str) -> Camera {
    let config = CameraConfig {
        ip,
        name: Some(name.to_owned()),
        display_name: Some(name.to_owned()),
        manufacturer: Some("Reolink".to_owned()),
        username: "admin".to_owned(),
        password: "cam-password".to_owned(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: Some("95270001TESTUID1".to_owned()),
        backend: CameraBackend::ReoProto,
        transport: CameraTransport::Udp,
        events: Default::default(),
        record_generic_motion_events: true,
        recording_mode: CameraRecordingMode::EventOnly,
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    Camera {
        config,
        reported_manufacturer: Some("Reolink".to_owned()),
        hostname: None,
        mac_address: None,
        is_reolink: true,
        profiles: Vec::new(),
        ptz: None,
        imaging: None,
        device: DeviceInfo::default(),
        event_service: None,
        ports: CameraPorts::default(),
        capabilities: CameraCapabilities::default(),
    }
}

fn find_free_port_range(count: u16) -> (u16, u16) {
    // Stay below Windows dynamic ephemeral ports (49152..=65535) to avoid collisions.
    const RANGE_START: u16 = 20_000;
    const RANGE_END: u16 = 48_000;
    const RANGE_LEN: u16 = RANGE_END - RANGE_START + 1;
    static NEXT_PORT: OnceLock<AtomicU16> = OnceLock::new();

    assert!(count > 0 && count <= RANGE_LEN, "port range count must fit");
    let max_offset = RANGE_LEN - count;
    let next_port = NEXT_PORT.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let seed = RandomState::new().hash_one((std::process::id(), nanos));
        let start = RANGE_START + (seed % u64::from(max_offset + 1)) as u16;
        AtomicU16::new(start)
    });
    let start_offset = next_port.fetch_add(count, Ordering::Relaxed) % (max_offset + 1);
    for step in 0..=max_offset {
        let candidate = RANGE_START + ((start_offset + step) % (max_offset + 1));
        let mut bound = Vec::with_capacity(usize::from(count));
        for offset in 0..count {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, candidate + offset)) {
                Ok(listener) => bound.push(listener),
                Err(_) => break,
            }
        }
        if bound.len() == usize::from(count) {
            let next = RANGE_START + (((candidate - RANGE_START) + count) % (max_offset + 1));
            next_port.store(next, Ordering::Relaxed);
            drop(bound);
            return (candidate, candidate + count - 1);
        }
    }
    panic!("unable to find {count} contiguous free TCP ports on 127.0.0.1");
}

fn base_ingest_config(username: &str, password: &str) -> Config {
    let (passive_port_min, passive_port_max) = find_free_port_range(51);
    Config {
        ftp: FtpConfig {
            enabled: true,
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            public_ip: Some(Ipv4Addr::LOCALHOST),
            passive_port_min,
            passive_port_max,
            max_connections: 4,
            max_file_bytes: 16 * 1024 * 1024,
            idle_timeout_secs: 5,
        },
        smtp: SmtpConfig {
            enabled: true,
            bind: SocketAddr::from(([127, 0, 0, 1], 0)),
            max_connections: 4,
            max_message_bytes: 4 * 1024 * 1024,
            idle_timeout_secs: 5,
        },
        trusted_proxy: None,
        sources: vec![SourceConfig {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            username: username.to_owned(),
            password: password.to_owned(),
            protocols: vec![IngestProtocol::Ftp, IngestProtocol::Smtp],
            sleep_when_idle: true,
            smtp_wake_snapshot: false,
            smtp_wake_record_secs: 0,
        }],
    }
}

fn commit_events_from_rx(
    rx: &mpsc::Receiver<KeepPeekEvent>,
    event_store: &EventStore,
) -> Vec<String> {
    let mut committed_ids = Vec::new();
    while let Ok(event) = rx.try_recv() {
        match event {
            KeepPeekEvent::TimelineEventImages { event, images } => {
                let stored = event_store.commit_native_images(*event, &images).unwrap();
                committed_ids.push(stored.id);
            }
            KeepPeekEvent::TimelineEventStarted { event } => {
                let id = event.id.clone();
                event_store.insert(*event).unwrap();
                committed_ids.push(id);
            }
            KeepPeekEvent::TimelineEventEnded { id, end_time_ms } => {
                let _ = event_store.close_native_event(&id, end_time_ms).unwrap();
            }
            KeepPeekEvent::TimelineEventThumbnail {
                camera_id,
                event_id,
                jpeg,
            } => {
                event_store
                    .save_thumbnail(&camera_id, &event_id, &jpeg)
                    .unwrap();
            }
            _ => {}
        }
    }
    committed_ids
}

fn read_line(reader: &mut BufReader<TcpStream>) -> String {
    let mut line = String::new();
    let read = reader.read_line(&mut line).unwrap();
    assert!(read > 0, "unexpected EOF waiting for line");
    line
}

fn send_line(writer: &mut TcpStream, line: &str) {
    writer.write_all(line.as_bytes()).unwrap();
    writer.write_all(b"\r\n").unwrap();
    writer.flush().unwrap();
}

// Wait briefly for the prior handler thread to drop its connection permit after sending 221.
fn connect_smtp_ready(smtp_addr: SocketAddr) -> (TcpStream, BufReader<TcpStream>) {
    let mut attempt = 0;
    loop {
        let conn = TcpStream::connect(smtp_addr).unwrap();
        let mut reader = BufReader::new(conn.try_clone().unwrap());
        let greeting = read_line(&mut reader);
        if greeting.starts_with("220 ") {
            return (conn, reader);
        }
        assert!(
            greeting.starts_with("421 ") && attempt < 50,
            "unexpected SMTP greeting after reconnect: {greeting:?}"
        );
        attempt += 1;
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn parse_pasv_addr(line: &str) -> SocketAddr {
    let start = line
        .find('(')
        .unwrap_or_else(|| panic!("expected '(' in PASV reply: {line:?}"))
        + 1;
    let end = line
        .find(')')
        .unwrap_or_else(|| panic!("expected ')' in PASV reply: {line:?}"));
    let nums: Vec<u16> = line[start..end]
        .split(',')
        .map(|s| {
            s.parse()
                .unwrap_or_else(|err| panic!("invalid PASV octet/port {s:?} in {line:?}: {err}"))
        })
        .collect();
    assert_eq!(nums.len(), 6, "unexpected PASV reply format: {line:?}");
    let ip = Ipv4Addr::new(nums[0] as u8, nums[1] as u8, nums[2] as u8, nums[3] as u8);
    let port = (nums[4] << 8) | nums[5];
    SocketAddr::new(IpAddr::V4(ip), port)
}

fn parse_epsv_port(line: &str) -> u16 {
    let start = line
        .find("|||")
        .unwrap_or_else(|| panic!("expected '|||' in EPSV reply: {line:?}"))
        + 3;
    let end = line[start..]
        .find('|')
        .unwrap_or_else(|| panic!("expected closing '|' in EPSV reply: {line:?}"))
        + start;
    line[start..end]
        .parse()
        .unwrap_or_else(|err| panic!("invalid EPSV port in {line:?}: {err}"))
}

#[test]
fn config_validation_and_secret_references() {
    assert!(is_reserved_section("camera_ingest"));

    let bad_toml: toml::Table = toml::from_str(
        r#"
[cameras.argus]
ip = "192.0.2.10"
[camera_ingest.ftp]
enabled = true
[[camera_ingest.sources]]
ip = "192.0.2.10"
username = "cam1"
password = "inline-plaintext-password"
"#,
    )
    .unwrap();
    assert!(
        config_from_table_for_test(&bad_toml)
            .err()
            .unwrap()
            .to_string()
            .contains("secret references")
    );

    let dir = TempDirGuard::new("camera-ingest-cfg");
    let config_path = dir.path().join("config.toml");
    let secrets_path = dir.path().join("secrets.toml");
    write_private_file(
        &secrets_path,
        b"INGEST_PW = \"super-secret-value\"\nCAM_PW = \"cam-secret\"\n",
    )
    .unwrap();
    write_private_file(
        &config_path,
        br#"
[cameras.argus]
ip = "192.0.2.10"
username = "admin"
password = "{secret:CAM_PW}"

[camera_ingest.ftp]
enabled = true
bind = "0.0.0.0:2121"
passive_port_min = 2122
passive_port_max = 2150

[camera_ingest.smtp]
enabled = true
bind = "0.0.0.0:2525"

[[camera_ingest.sources]]
ip = "192.0.2.10"
username = "argus_push"
password = "{secret:INGEST_PW}"
"#,
    )
    .unwrap();
    let cfg = load_config(&config_path).unwrap();
    let ingest = cfg.camera_ingest.as_ref().unwrap();
    assert_eq!(ingest.sources[0].password, "super-secret-value");
    assert_eq!(
        ingest.sources[0].protocols,
        vec![IngestProtocol::Ftp, IngestProtocol::Smtp]
    );
    assert!(ingest.sources[0].sleep_when_idle);

    remove_camera(&config_path, "192.0.2.10".parse().unwrap()).unwrap();
    let after = std::fs::read_to_string(&config_path).unwrap();
    let after_tbl: toml::Table = toml::from_str(&after).unwrap();
    assert!(!after_tbl.contains_key("camera_ingest"));

    let mut invalid = base_ingest_config("u", "p");
    invalid.ftp.bind = SocketAddr::from(([0, 0, 0, 0], 2122));
    invalid.ftp.passive_port_min = 2122;
    invalid.ftp.passive_port_max = 2130;
    assert!(invalid.validate().is_err());

    let mut collision = base_ingest_config("u", "p");
    collision.ftp.bind = SocketAddr::from(([0, 0, 0, 0], 2525));
    collision.smtp.bind = SocketAddr::from(([127, 0, 0, 1], 2525));
    assert!(collision.validate().is_err());

    let mut proto_mismatch = base_ingest_config("u", "p");
    proto_mismatch.smtp.enabled = false;
    proto_mismatch.sources[0].protocols = vec![IngestProtocol::Smtp];
    assert!(proto_mismatch.validate().is_err());

    // Keep Secrets unused import satisfied if needed in test compilation.
    let _ = Secrets::default();
}

#[test]
fn ftp_ingest_handles_jpeg_mp4_test_probe_and_security_guards() {
    let dir = TempDirGuard::new("camera-ingest-ftp");
    let storage_cfg = test_storage_config(dir.path());
    std::fs::create_dir_all(&storage_cfg.long_term_path).unwrap();
    std::fs::create_dir_all(&storage_cfg.event_thumbnail_path).unwrap();
    let catalog = RecordingCatalog::open(&storage_cfg.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let storage_engine =
        StorageEngine::start_with_catalog(storage_cfg.clone(), catalog_handle.clone());
    let storage_handle = storage_engine.handle();
    storage_handle.configure_camera_recording(
        "127.0.0.1",
        CameraRecordingMode::EventOnly,
        Duration::from_secs(30),
    );
    let event_store = EventStore::new(
        catalog_handle.clone(),
        &storage_cfg.event_thumbnail_path,
        storage_cfg.event_thumbnail_max_bytes,
    )
    .unwrap();

    let mut cameras = HashMap::new();
    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_solar"));

    let mut cfg = base_ingest_config("argus_ftp", "ftp-secret-pass");
    cfg.ftp.max_connections = 1;
    cfg.ftp.max_file_bytes = 2 * 1024 * 1024;
    cfg.smtp.enabled = false;

    let (tx, rx) = mpsc::sync_channel(64);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(
        &cfg,
        &cameras,
        tx,
        Some(storage_handle),
        None,
        None,
        shutdown.clone(),
    )
    .unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();

    {
        let mut s1 = TcpStream::connect(ftp_addr).unwrap();
        let mut r1 = BufReader::new(s1.try_clone().unwrap());
        assert!(read_line(&mut r1).starts_with("220 "));

        // Second concurrent connection hits max_connections = 1 -> 421.
        let s2 = TcpStream::connect(ftp_addr).unwrap();
        let mut r2 = BufReader::new(s2);
        assert!(read_line(&mut r2).starts_with("421 "));

        send_line(&mut s1, "USER argus_ftp");
        assert!(read_line(&mut r1).starts_with("331 "));
        send_line(&mut s1, "PASS wrong-password");
        assert!(read_line(&mut r1).starts_with("530 "));

        send_line(&mut s1, "USER argus_ftp");
        assert!(read_line(&mut r1).starts_with("331 "));
        send_line(&mut s1, "PASS ftp-secret-pass");
        assert!(read_line(&mut r1).starts_with("230 "));

        send_line(&mut s1, "SYST");
        assert!(read_line(&mut r1).starts_with("215 "));
        send_line(&mut s1, "FEAT");
        loop {
            let feat_line = read_line(&mut r1);
            if feat_line.starts_with("211 ") {
                break;
            }
        }
        send_line(&mut s1, "OPTS UTF8 ON");
        assert!(read_line(&mut r1).starts_with("200 "));
        send_line(&mut s1, "TYPE I");
        assert!(read_line(&mut r1).starts_with("200 "));
        send_line(&mut s1, "PORT 127,0,0,1,40,10");
        assert!(read_line(&mut r1).starts_with("502 "));
        send_line(&mut s1, "CWD /../escape");
        assert!(read_line(&mut r1).starts_with("550 "));

        // Valid JPEG upload under person folder.
        send_line(&mut s1, "MKD /argus_solar");
        assert!(read_line(&mut r1).starts_with("257 "));
        send_line(&mut s1, "CWD /argus_solar");
        assert!(read_line(&mut r1).starts_with("250 "));
        send_line(&mut s1, "PWD");
        assert!(read_line(&mut r1).starts_with("257 \"/argus_solar\""));

        send_line(&mut s1, "PASV");
        let pasv_line = read_line(&mut r1);
        assert!(pasv_line.starts_with("227 "));
        let data_addr = parse_pasv_addr(&pasv_line);
        let mut data_sock = TcpStream::connect(data_addr).unwrap();
        send_line(&mut s1, "STOR person_20261205_01.jpg");
        assert!(read_line(&mut r1).starts_with("150 "));
        data_sock.write_all(&synthetic_jpeg_bytes()).unwrap();
        drop(data_sock);
        assert!(read_line(&mut r1).starts_with("226 "));

        // Zero-byte / test file ignored cleanly.
        send_line(&mut s1, "EPSV");
        let epsv_line = read_line(&mut r1);
        assert!(epsv_line.starts_with("229 "));
        let data_port = parse_epsv_port(&epsv_line);
        let mut data_sock = TcpStream::connect(SocketAddr::new(cam_ip, data_port)).unwrap();
        send_line(&mut s1, "STOR test.txt");
        assert!(read_line(&mut r1).starts_with("150 "));
        data_sock.write_all(b"Reolink FTP test").unwrap();
        drop(data_sock);
        assert!(read_line(&mut r1).starts_with("226 "));

        // Valid H.264 MP4 clip via EPSV -> StorageEngine finalized segment + TimelineEvent.
        let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
        let mp4_bytes = std::fs::read(&mp4_path).unwrap();
        send_line(&mut s1, "EPSV");
        let epsv_line = read_line(&mut r1);
        let data_port = parse_epsv_port(&epsv_line);
        let mut data_sock = TcpStream::connect(SocketAddr::new(cam_ip, data_port)).unwrap();
        send_line(&mut s1, "STOR vehicle_clip.mp4");
        assert!(read_line(&mut r1).starts_with("150 "));
        data_sock.write_all(&mp4_bytes).unwrap();
        drop(data_sock);
        assert!(read_line(&mut r1).starts_with("226 "));

        send_line(&mut s1, "QUIT");
        assert!(read_line(&mut r1).starts_with("221 "));
    }

    // Also test clean shutdown while an idle client holds a connection open.
    let _idle_conn = TcpStream::connect(ftp_addr).unwrap();
    let started_shutdown = Instant::now();
    shutdown.cancel();
    runtime.join();
    assert!(started_shutdown.elapsed() < Duration::from_secs(3));

    storage_engine.shutdown();

    let committed = commit_events_from_rx(&rx, &event_store);
    assert_eq!(
        committed.len(),
        2,
        "expected JPEG event + MP4 clip event (not test.txt)"
    );
    let stored_events = event_store
        .events_in_range("127.0.0.1", 0, i64::MAX)
        .unwrap();
    let person_ev = stored_events
        .iter()
        .find(|ev| ev.kind == "person")
        .expect("JPEG person event");
    assert!(person_ev.canonical_image_available());
    let vehicle_ev = stored_events
        .iter()
        .find(|ev| ev.kind == "vehicle")
        .expect("MP4 vehicle event");
    assert!(vehicle_ev.canonical_image_available());
    assert!(vehicle_ev.start_time_ms < vehicle_ev.end_time_ms.unwrap_or(0));

    let stats = catalog_handle.stats().unwrap();
    assert!(
        stats.finalized_files >= 1,
        "expected FTP MP4 clip to finalize in catalog, stats={stats:?}"
    );
    catalog.shutdown();
}

#[test]
fn ftp_mode_command_and_clip_inherits_recent_snapshot_with_past_anchored_span() {
    use crate::storage::{EventImageFilter, EventMetadataQuery};

    let dir = TempDirGuard::new("camera-ingest-ftp-mode-span");
    let storage_cfg = test_storage_config(dir.path());
    std::fs::create_dir_all(&storage_cfg.long_term_path).unwrap();
    std::fs::create_dir_all(&storage_cfg.event_thumbnail_path).unwrap();
    let catalog = RecordingCatalog::open(&storage_cfg.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let storage_engine =
        StorageEngine::start_with_catalog(storage_cfg.clone(), catalog_handle.clone());
    let storage_handle = storage_engine.handle();
    storage_handle.configure_camera_recording(
        "127.0.0.1",
        CameraRecordingMode::EventOnly,
        Duration::from_secs(30),
    );
    let event_store = EventStore::new(
        catalog_handle.clone(),
        &storage_cfg.event_thumbnail_path,
        storage_cfg.event_thumbnail_max_bytes,
    )
    .unwrap();

    let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mp4_bytes = std::fs::read(&mp4_path).unwrap();
    let (demuxed_frames, summary) = super::mp4_ingest::demux_mp4_clip(&mp4_bytes).unwrap();
    assert!(summary.duration_ms >= 1000 && demuxed_frames.len() >= 2);
    let first_age = demuxed_frames[0].received_at.elapsed();
    assert!(
        first_age >= Duration::from_millis((summary.duration_ms as u64).saturating_sub(500)),
        "expected clip frames anchored in the past by clip duration, first_age={first_age:?}, duration_ms={}",
        summary.duration_ms
    );

    let mut cameras = HashMap::new();
    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_solar"));
    let mut cfg = base_ingest_config("argus_ftp", "ftp-secret-pass");
    cfg.smtp.enabled = false;

    let (tx, rx) = mpsc::sync_channel(64);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(
        &cfg,
        &cameras,
        tx,
        Some(storage_handle),
        None,
        None,
        shutdown.clone(),
    )
    .unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();

    let before_upload_ms = super::events::current_unix_ms();
    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_ftp");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS ftp-secret-pass");
        assert!(read_line(&mut r).starts_with("230 "));

        send_line(&mut s, "MODE S");
        assert!(read_line(&mut r).starts_with("200 "));
        send_line(&mut s, "MODE B");
        assert!(read_line(&mut r).starts_with("504 "));

        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR motion_01.jpg");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&synthetic_jpeg_bytes()).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));

        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_clip.mp4");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&mp4_bytes).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));

        send_line(&mut s, "QUIT");
        assert!(read_line(&mut r).starts_with("221 "));
    }
    let after_upload_ms = super::events::current_unix_ms();

    shutdown.cancel();
    runtime.join();
    storage_engine.shutdown();

    let committed = commit_events_from_rx(&rx, &event_store);
    assert_eq!(committed.len(), 2);

    let page = catalog_handle
        .search_event_metadata(EventMetadataQuery {
            event_ids: Vec::new(),
            source_ids: vec!["127.0.0.1".to_owned()],
            event_types: vec!["person".to_owned()],
            origins: Vec::new(),
            zones: Vec::new(),
            include_missing_zone: false,
            minimum_confidence: None,
            confidence_bands: Vec::new(),
            image: EventImageFilter::Any,
            text: None,
            stream_id: "sub".to_owned(),
            start_time_ms: 0,
            end_time_ms: after_upload_ms + 60_000,
            preview_before_ms: 0,
            preview_after_ms: 0,
            page_size: 10,
            page_token: None,
            include_preview_keyframes: false,
            workflow: None,
        })
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    let clip_hit = &page.hits[0];
    assert!(clip_hit.has_image_attachment);
    assert!(clip_hit.image_available);
    assert!(clip_hit.start_time_ms < clip_hit.end_time_ms.unwrap_or(0));
    assert!(clip_hit.end_time_ms.unwrap_or(0) - clip_hit.start_time_ms >= 1000);
    assert!(clip_hit.end_time_ms.unwrap_or(0) <= after_upload_ms + 1000);
    assert!(clip_hit.start_time_ms <= before_upload_ms);

    let main_kf_page = catalog_handle
        .search_event_metadata(EventMetadataQuery {
            event_ids: vec![clip_hit.event_id.clone()],
            source_ids: vec!["127.0.0.1".to_owned()],
            event_types: Vec::new(),
            origins: Vec::new(),
            zones: Vec::new(),
            include_missing_zone: false,
            minimum_confidence: None,
            confidence_bands: Vec::new(),
            image: EventImageFilter::Any,
            text: None,
            stream_id: "main".to_owned(),
            start_time_ms: 0,
            end_time_ms: after_upload_ms + 60_000,
            preview_before_ms: 0,
            preview_after_ms: 0,
            page_size: 10,
            page_token: None,
            include_preview_keyframes: true,
            workflow: None,
        })
        .unwrap();
    assert_eq!(main_kf_page.hits.len(), 1);
    assert!(
        !main_kf_page.hits[0].keyframes.is_empty(),
        "expected FTP MP4 clip event to link at least one keyframe without 1ms drift"
    );

    let stats = catalog_handle.stats().unwrap();
    assert!(stats.finalized_files >= 1);
    assert!(stats.fragments >= 1);
    catalog.shutdown();
}

#[test]
fn smtp_ingest_handles_multipart_jpeg_text_wake_test_email_and_limits() {
    let dir = TempDirGuard::new("camera-ingest-smtp");
    let catalog = RecordingCatalog::open(&dir.path().join("recordings.db")).unwrap();
    let catalog_handle = catalog.handle();
    let thumb_dir = dir.path().join("thumbs");
    let event_store = EventStore::new(catalog_handle, &thumb_dir, 16 * 1024 * 1024).unwrap();

    let mut cameras = HashMap::new();
    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_smtp_cam"));

    let mut cfg = base_ingest_config("argus_smtp", "smtp-secret-pass");
    cfg.ftp.enabled = false;
    cfg.smtp.max_connections = 1;
    cfg.smtp.max_message_bytes = 200 * 1024;
    cfg.sources[0].smtp_wake_record_secs = 15;

    let (tx, rx) = mpsc::sync_channel(64);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(&cfg, &cameras, tx, None, None, None, shutdown.clone()).unwrap();
    let smtp_addr = runtime.smtp_addr().unwrap();
    let wake_registry = runtime.wake_registry();

    {
        let mut s1 = TcpStream::connect(smtp_addr).unwrap();
        let mut r1 = BufReader::new(s1.try_clone().unwrap());
        assert!(read_line(&mut r1).starts_with("220 "));

        // Max connections = 1 -> 421 on second client.
        let s2 = TcpStream::connect(smtp_addr).unwrap();
        let mut r2 = BufReader::new(s2);
        assert!(read_line(&mut r2).starts_with("421 "));

        send_line(&mut s1, "EHLO cam.local");
        loop {
            let line = read_line(&mut r1);
            if line.starts_with("250 ") {
                break;
            }
        }
        send_line(&mut s1, "STARTTLS");
        assert!(read_line(&mut r1).starts_with("454 "));
        send_line(&mut s1, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r1).starts_with("530 "));

        let bad_plain = base64::engine::general_purpose::STANDARD.encode(b"\0argus_smtp\0bad");
        send_line(&mut s1, &format!("AUTH PLAIN {bad_plain}"));
        assert!(read_line(&mut r1).starts_with("535 "));

        let good_plain =
            base64::engine::general_purpose::STANDARD.encode(b"\0argus_smtp\0smtp-secret-pass");
        send_line(&mut s1, &format!("AUTH PLAIN {good_plain}"));
        assert!(read_line(&mut r1).starts_with("235 "));

        send_line(&mut s1, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r1).starts_with("250 "));
        send_line(&mut s1, "RCPT TO:<keeppeek@local>");
        assert!(read_line(&mut r1).starts_with("250 "));
        send_line(&mut s1, "DATA");
        assert!(read_line(&mut r1).starts_with("354 "));

        let jpeg_b64 = base64::engine::general_purpose::STANDARD.encode(synthetic_jpeg_bytes());
        let mime_body = format!(
            "From: cam@local\r\n\
Subject: Vehicle Detected at Driveway\r\n\
Content-Type: multipart/mixed; boundary=\"BOUND123\"\r\n\r\n\
--BOUND123\r\n\
Content-Type: text/plain; charset=utf-8\r\n\r\n\
..dot-unstuffed line on vehicle\r\n\
--BOUND123\r\n\
Content-Type: image/jpeg; name=\"snap.jpg\"\r\n\
Content-Transfer-Encoding: base64\r\n\r\n\
{jpeg_b64}\r\n\
--BOUND123--\r\n\
."
        );
        send_line(&mut s1, &mime_body);
        assert!(read_line(&mut r1).starts_with("250 "));

        send_line(&mut s1, "QUIT");
        assert!(read_line(&mut r1).starts_with("221 "));
    }

    assert!(wake_registry.is_wake_active(cam_ip));

    {
        let (mut s, mut r) = connect_smtp_ready(smtp_addr);
        send_line(&mut s, "HELO cam.local");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "AUTH LOGIN");
        assert!(read_line(&mut r).starts_with("334 "));
        send_line(
            &mut s,
            &base64::engine::general_purpose::STANDARD.encode("argus_smtp"),
        );
        assert!(read_line(&mut r).starts_with("334 "));
        send_line(
            &mut s,
            &base64::engine::general_purpose::STANDARD.encode("smtp-secret-pass"),
        );
        assert!(read_line(&mut r).starts_with("235 "));

        // Text-only person alert.
        send_line(&mut s, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "RCPT TO:<keeppeek@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "DATA");
        assert!(read_line(&mut r).starts_with("354 "));
        send_line(
            &mut s,
            "Subject: Person Alert\r\n\r\nPerson spotted near gate\r\n.",
        );
        assert!(read_line(&mut r).starts_with("250 "));

        // Reolink test email -> 250 without emitting event.
        send_line(&mut s, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "RCPT TO:<keeppeek@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "DATA");
        assert!(read_line(&mut r).starts_with("354 "));
        send_line(
            &mut s,
            "Subject: Reolink Test Email\r\n\r\nThis is a test email.\r\n.",
        );
        assert!(read_line(&mut r).starts_with("250 "));

        // Oversized DATA -> 552.
        send_line(&mut s, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "RCPT TO:<keeppeek@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "DATA");
        assert!(read_line(&mut r).starts_with("354 "));
        let big_line = "X".repeat(2048);
        for _ in 0..120 {
            send_line(&mut s, &big_line);
        }
        send_line(&mut s, ".");
        assert!(read_line(&mut r).starts_with("552 "));

        send_line(&mut s, "QUIT");
        assert!(read_line(&mut r).starts_with("221 "));
    }

    // Idle connection held open across shutdown still exits promptly.
    let _idle_conn = TcpStream::connect(smtp_addr).unwrap();
    let started_shutdown = Instant::now();
    shutdown.cancel();
    runtime.join();
    assert!(started_shutdown.elapsed() < Duration::from_secs(3));

    let committed = commit_events_from_rx(&rx, &event_store);
    assert_eq!(committed.len(), 2);
    let stored_events = event_store
        .events_in_range("127.0.0.1", 0, i64::MAX)
        .unwrap();
    let vehicle = stored_events
        .iter()
        .find(|ev| ev.kind == "vehicle")
        .expect("vehicle email event");
    assert!(vehicle.canonical_image_available());
    assert!(
        vehicle
            .text
            .as_deref()
            .unwrap_or("")
            .contains(".dot-unstuffed")
    );
    assert!(stored_events.iter().any(|ev| ev.kind == "person"));

    catalog.shutdown();
}

#[test]
fn storage_clip_ingest_respects_recording_off_and_privacy() {
    let dir = TempDirGuard::new("camera-ingest-policy");
    let storage_cfg = test_storage_config(dir.path());
    std::fs::create_dir_all(&storage_cfg.long_term_path).unwrap();
    let catalog = RecordingCatalog::open(&storage_cfg.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let storage_engine = StorageEngine::start_with_catalog(storage_cfg, catalog_handle.clone());
    let privacy = std::sync::Arc::new(PrivacyRegistry::new(Default::default()).unwrap());
    storage_engine.set_privacy_registry(privacy.clone());
    let storage_handle = storage_engine.handle();

    let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mp4_bytes = std::fs::read(&mp4_path).unwrap();
    let (frames, summary) = super::mp4_ingest::demux_mp4_clip(&mp4_bytes).unwrap();
    assert!(summary.video_frames > 0 && !frames.is_empty());

    let cam_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 44));
    let mut cam = test_camera(cam_ip, "argus_policy");
    cam.config.recording_mode = CameraRecordingMode::Off;
    let target = auth::CameraIngestTarget::from_config(
        &SourceConfig {
            ip: cam_ip,
            username: "u".to_owned(),
            password: "p".to_owned(),
            protocols: vec![IngestProtocol::Ftp],
            sleep_when_idle: true,
            smtp_wake_snapshot: true,
            smtp_wake_record_secs: 0,
        },
        &cam,
    )
    .unwrap();

    storage_handle.configure_camera_recording(
        &target.camera_id,
        CameraRecordingMode::Off,
        Duration::from_secs(30),
    );
    assert!(
        super::mp4_ingest::ingest_mp4_clip(&storage_handle, &target, "main", &mp4_bytes).is_err()
    );

    storage_handle.configure_camera_recording(
        &target.camera_id,
        CameraRecordingMode::EventOnly,
        Duration::from_secs(30),
    );
    privacy
        .replace_profile_overrides(std::iter::once((target.camera_id.clone(), true)).collect())
        .unwrap();
    assert!(
        super::mp4_ingest::ingest_mp4_clip(&storage_handle, &target, "main", &mp4_bytes).is_err()
    );

    privacy
        .replace_profile_overrides(std::iter::once((target.camera_id.clone(), false)).collect())
        .unwrap();
    assert!(
        super::mp4_ingest::ingest_mp4_clip(&storage_handle, &target, "main", &mp4_bytes).is_ok()
    );

    storage_engine.shutdown();
    assert!(catalog_handle.stats().unwrap().finalized_files >= 1);
    catalog.shutdown();
}

#[test]
fn reolink_loop_sleep_when_idle_defers_connections_until_demand_or_wake() {
    let (tx, rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let demand = RecordingDemand::new(Duration::ZERO);
    let wake_registry = WakeRegistry::default();
    let cam_ip: IpAddr = "192.0.2.55".parse().unwrap();

    let camera_loop = ReolinkLoop {
        camera_ip: cam_ip,
        baichuan_port: crate::cameras::BAICHUAN_PORT,
        camera_name: Some("argus_sleep".to_owned()),
        camera_brand: Some("Reolink".to_owned()),
        camera_uid: Some("95270001TESTUID1".to_owned()),
        username: "admin".to_owned(),
        password: "secret".to_owned(),
        transport: CameraTransport::Tcp,
        channel: 0,
        enable_main: true,
        enable_sub: true,
        main_expected_width: 2880,
        main_expected_height: 1616,
        main_expected_fps: 15.0,
        sub_expected_width: 896,
        sub_expected_height: 512,
        sub_expected_fps: 15.0,
        record_generic_motion_events: false,
        storage: None,
        live: None,
        health: HealthRegistry::default(),
        tx,
        shutdown: shutdown.clone(),
        battery_wake: None,
        sleep_when_idle: true,
        recording_demand: Some(demand.clone()),
        wake_registry: Some(wake_registry.clone()),
    };

    assert!(!camera_loop.has_live_demand("argus_sleep"));
    let guard = demand.acquire("argus_sleep/sub");
    assert!(camera_loop.has_live_demand("argus_sleep"));
    drop(guard);
    assert!(!camera_loop.has_live_demand("argus_sleep"));

    wake_registry.request_wake(cam_ip, Duration::from_secs(5));
    assert!(camera_loop.has_live_demand("argus_sleep"));

    // Run a fresh loop with an idle wake registry for 350 ms.
    // The sleeping loop must stay dormant with zero StreamError emissions and stop.
    let idle_loop = ReolinkLoop {
        wake_registry: Some(WakeRegistry::default()),
        ..camera_loop
    };
    let worker = std::thread::spawn(move || idle_loop.run());
    std::thread::sleep(Duration::from_millis(350));
    shutdown.cancel();
    worker.join().unwrap();
    assert!(
        rx.try_recv().is_err(),
        "sleeping battery loop must not emit connection errors while idle"
    );
}

#[test]
fn auth_directory_reports_specific_rejection_reasons() {
    use super::auth::{AuthDirectory, AuthFailureReason, CameraIngestTarget};

    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let other_ip: IpAddr = "192.0.2.99".parse().unwrap();
    let cam = test_camera(cam_ip, "argus_solar");
    let source = SourceConfig {
        ip: cam_ip,
        username: "argus_push".to_owned(),
        password: "good-password".to_owned(),
        protocols: vec![IngestProtocol::Ftp],
        sleep_when_idle: true,
        smtp_wake_snapshot: true,
        smtp_wake_record_secs: 0,
    };
    let target = CameraIngestTarget::from_config(&source, &cam).unwrap();
    let auth = AuthDirectory::new(vec![target], None).unwrap();

    assert!(
        auth.authenticate_detailed(IngestProtocol::Ftp, cam_ip, "argus_push", "good-password")
            .is_ok()
    );
    assert_eq!(
        auth.authenticate_detailed(IngestProtocol::Ftp, cam_ip, "nobody", "good-password")
            .unwrap_err(),
        AuthFailureReason::UnknownUser
    );
    assert_eq!(
        auth.authenticate_detailed(IngestProtocol::Smtp, cam_ip, "argus_push", "good-password")
            .unwrap_err(),
        AuthFailureReason::ProtocolNotAllowed
    );
    assert_eq!(
        auth.authenticate_detailed(IngestProtocol::Ftp, other_ip, "argus_push", "good-password")
            .unwrap_err(),
        AuthFailureReason::PeerIpMismatch
    );
    assert_eq!(
        auth.authenticate_detailed(IngestProtocol::Ftp, cam_ip, "argus_push", "bad-password")
            .unwrap_err(),
        AuthFailureReason::InvalidPassword
    );
}

#[test]
fn smtp_decodes_rfc2047_subjects_for_test_and_person_alerts() {
    let test_raw = b"Subject: =?UTF-8?B?VGVzdCBlLW1haWw=?=\r\n\r\nOK\r\n";
    let parsed_test = super::smtp::parse_email_message(test_raw);
    assert_eq!(parsed_test.subject, "Test e-mail");
    assert!(super::events::is_smtp_test_message(
        &parsed_test.subject,
        &parsed_test.body_text,
        parsed_test.images.len(),
    ));

    let alert_raw =
        b"Subject: =?UTF-8?B?UmVvbGluayBBbGVydDogUGVyc29uIGRldGVjdGVk?=\r\n\r\nMotion\r\n";
    let parsed_alert = super::smtp::parse_email_message(alert_raw);
    assert_eq!(parsed_alert.subject, "Reolink Alert: Person detected");
    assert_eq!(
        super::events::classify_event_kind(&parsed_alert.subject),
        "person"
    );

    let q_raw = b"Subject: =?utf-8?Q?Test_e-mail?= =?utf-8?Q?_from_cam?=\r\n\r\nBody\r\n";
    let parsed_q = super::smtp::parse_email_message(q_raw);
    assert_eq!(parsed_q.subject, "Test e-mail from cam");
}

#[test]
fn ftp_mp4_ingest_writes_playable_segment_and_streamless_searchable_event() {
    use crate::storage::{EventImageFilter, EventMetadataQuery, EventStore};

    let dir = TempDirGuard::new("camera-ingest-e2e-mp4");
    let storage_cfg = test_storage_config(dir.path());
    std::fs::create_dir_all(&storage_cfg.long_term_path).unwrap();
    let catalog = RecordingCatalog::open(&storage_cfg.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let event_store =
        EventStore::new(catalog_handle.clone(), &storage_cfg.event_thumbnail_path, 0).unwrap();
    let storage_engine = StorageEngine::start_with_catalog(storage_cfg, catalog_handle.clone());
    let storage_handle = storage_engine.handle();

    let cam_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 77));
    let cam = test_camera(cam_ip, "argus_solar");
    let target = auth::CameraIngestTarget::from_config(
        &SourceConfig {
            ip: cam_ip,
            username: "argus_push".to_owned(),
            password: "pw".to_owned(),
            protocols: vec![IngestProtocol::Ftp, IngestProtocol::Smtp],
            sleep_when_idle: true,
            smtp_wake_snapshot: true,
            smtp_wake_record_secs: 0,
        },
        &cam,
    )
    .unwrap();
    storage_handle.configure_camera_recording(
        &target.camera_id,
        CameraRecordingMode::EventOnly,
        Duration::from_secs(30),
    );

    let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mp4_bytes = std::fs::read(&mp4_path).unwrap();
    let clip =
        super::mp4_ingest::ingest_mp4_clip(&storage_handle, &target, "main", &mp4_bytes).unwrap();
    assert!(clip.duration_ms > 0 && clip.video_frames > 0);

    let (tx, rx) = mpsc::sync_channel(8);
    let event_id = super::events::emit_text_or_clip_event(
        &tx,
        &target,
        "person",
        "ftp",
        10_000,
        10_000 + clip.duration_ms,
        Some("FTP upload: person.mp4".to_owned()),
    )
    .unwrap();

    let mut started_count = 0usize;
    while let Ok(ev) = rx.try_recv() {
        match ev {
            KeepPeekEvent::TimelineEventStarted { event } => {
                started_count += 1;
                assert_eq!(event.stream, None);
                assert!(
                    event.end_time_ms.is_some(),
                    "emit_text_or_clip_event must emit a single already-closed event"
                );
                event_store.insert(*event).unwrap();
            }
            KeepPeekEvent::TimelineEventEnded { .. } => {
                panic!("emit_text_or_clip_event must not emit redundant TimelineEventEnded");
            }
            _ => {}
        }
    }
    assert_eq!(started_count, 1);

    for stream_id in ["main", "sub"] {
        let page = catalog_handle
            .search_event_metadata(EventMetadataQuery {
                event_ids: vec![event_id.clone()],
                source_ids: vec![target.camera_id.clone()],
                event_types: Vec::new(),
                origins: Vec::new(),
                zones: Vec::new(),
                include_missing_zone: false,
                minimum_confidence: None,
                confidence_bands: Vec::new(),
                image: EventImageFilter::Any,
                text: None,
                stream_id: stream_id.to_owned(),
                start_time_ms: 0,
                end_time_ms: 60_000,
                preview_before_ms: 0,
                preview_after_ms: 0,
                page_size: 10,
                page_token: None,
                include_preview_keyframes: false,
                workflow: None,
            })
            .unwrap();
        assert_eq!(page.hits.len(), 1, "event missing on {stream_id}");
        assert_eq!(page.hits[0].event_type, "person");
    }

    storage_engine.shutdown();
    let stats = catalog_handle.stats().unwrap();
    assert!(stats.finalized_files >= 1);
    assert!(stats.fragments >= 1);
    catalog.shutdown();
}

#[test]
fn ftp_contiguous_mp4_clips_reuse_cached_jpeg_and_suppress_duplicate_jpg_bursts() {
    let dir = TempDirGuard::new("camera-ingest-ftp-dedup");
    let storage_cfg = test_storage_config(dir.path());
    std::fs::create_dir_all(&storage_cfg.long_term_path).unwrap();
    std::fs::create_dir_all(&storage_cfg.event_thumbnail_path).unwrap();
    let catalog = RecordingCatalog::open(&storage_cfg.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let storage_engine =
        StorageEngine::start_with_catalog(storage_cfg.clone(), catalog_handle.clone());
    let storage_handle = storage_engine.handle();
    storage_handle.configure_camera_recording(
        "127.0.0.1",
        CameraRecordingMode::EventOnly,
        Duration::from_secs(30),
    );
    let event_store = EventStore::new(
        catalog_handle,
        &storage_cfg.event_thumbnail_path,
        storage_cfg.event_thumbnail_max_bytes,
    )
    .unwrap();

    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_burst"));
    let mut cfg = base_ingest_config("argus_ftp", "ftp-secret-pass");
    cfg.smtp.enabled = false;

    let (tx, rx) = mpsc::sync_channel(64);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(
        &cfg,
        &cameras,
        tx,
        Some(storage_handle),
        None,
        None,
        shutdown.clone(),
    )
    .unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();

    let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mp4_bytes = std::fs::read(&mp4_path).unwrap();

    let upload = |s: &mut TcpStream, r: &mut BufReader<TcpStream>, name: &str, bytes: &[u8]| {
        send_line(s, "EPSV");
        let port = parse_epsv_port(&read_line(r));
        let mut data = TcpStream::connect(SocketAddr::new(
            std::net::IpAddr::V4(Ipv4Addr::LOCALHOST),
            port,
        ))
        .unwrap();
        send_line(s, &format!("STOR {name}"));
        assert!(read_line(r).starts_with("150 "));
        data.write_all(bytes).unwrap();
        drop(data);
        assert!(read_line(r).starts_with("226 "));
    };

    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_ftp");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS ftp-secret-pass");
        assert!(read_line(&mut r).starts_with("230 "));

        // Initial JPEG emits a standalone event and caches a thumbnail.
        upload(
            &mut s,
            &mut r,
            "person_20261205_212103.jpg",
            &synthetic_jpeg_bytes(),
        );
        // First MP4 clip peeks the cached JPEG without removing it.
        upload(&mut s, &mut r, "person_20261205_212103.mp4", &mp4_bytes);
        // Duplicate burst JPEG after MP4 updates the cache and suppresses a redundant event.
        upload(
            &mut s,
            &mut r,
            "person_20261205_212104.jpg",
            &synthetic_jpeg_bytes(),
        );
        // Contiguous follow-up MP4 clip still receives a thumbnail.
        upload(&mut s, &mut r, "person_20261205_212113.mp4", &mp4_bytes);

        send_line(&mut s, "QUIT");
        assert!(read_line(&mut r).starts_with("221 "));
    }

    shutdown.cancel();
    runtime.join();
    storage_engine.shutdown();

    let committed = commit_events_from_rx(&rx, &event_store);
    assert_eq!(
        committed.len(),
        3,
        "expected initial JPEG + 2 MP4 clips, with duplicate post-MP4 JPEG suppressed"
    );
    let stored = event_store
        .events_in_range("127.0.0.1", 0, i64::MAX)
        .unwrap();
    assert_eq!(stored.len(), 3);
    assert!(
        stored.iter().all(|ev| ev.canonical_image_available()),
        "both contiguous MP4 clips and initial JPEG should have thumbnails"
    );
    catalog.shutdown();
}

#[test]
fn smtp_text_normalizes_newlines_strips_reolink_boilerplate_and_handles_html() {
    let raw = concat!(
        "Subject: Reolink Alert: Person detected\r\n",
        "Content-Type: multipart/alternative; boundary=\"ALT1\"\r\n\r\n",
        "--ALT1\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n\r\n",
        "Alarm Event: Person\r\n",
        "Alarm Device: Argus Solar\r\n",
        "Please check the attached picture.\r\n",
        "This is an automatically generated e-mail, please do not reply.\r\n",
        "--ALT1\r\n",
        "Content-Type: text/html; charset=utf-8\r\n\r\n",
        "<html><body><p>Alarm Event: Person</p><p>HTML duplicate</p></body></html>\r\n",
        "--ALT1--\r\n"
    );
    let parsed = super::smtp::parse_email_message(raw.as_bytes());
    let formatted = super::smtp::format_smtp_event_text(&parsed.subject, &parsed.body_text)
        .expect("formatted SMTP text");
    assert!(!formatted.contains('\r'));
    assert!(!formatted.contains('\n'));
    assert!(!formatted.contains("attached picture"));
    assert!(!formatted.contains("automatically generated"));
    assert!(!formatted.contains("HTML duplicate"));
    assert!(formatted.contains("Reolink Alert: Person detected"));
    assert!(formatted.contains("Alarm Event: Person"));
    assert!(formatted.contains("Alarm Device: Argus Solar"));

    let html_only = concat!(
        "Subject: Animal Alert\r\n",
        "Content-Type: text/html; charset=utf-8\r\n\r\n",
        "<html><body><p>Animal&nbsp;detected</p><div>Driveway</div></body></html>\r\n"
    );
    let parsed_html = super::smtp::parse_email_message(html_only.as_bytes());
    let formatted_html =
        super::smtp::format_smtp_event_text(&parsed_html.subject, &parsed_html.body_text)
            .expect("formatted HTML-only text");
    assert_eq!(formatted_html, "Animal Alert - Animal detected Driveway");

    assert_eq!(super::events::bound_event_text("  \r\n\t  "), None);
    assert_eq!(
        super::events::bound_event_text("line1\r\n  line2\n\tline3").as_deref(),
        Some("line1 line2 line3")
    );
}

#[test]
fn ftp_mp4_before_jpg_attaches_thumbnail_and_recording_off_still_emits_event() {
    let dir = TempDirGuard::new("camera-ingest-mp4-first");
    let storage_cfg = test_storage_config(dir.path());
    std::fs::create_dir_all(&storage_cfg.long_term_path).unwrap();
    std::fs::create_dir_all(&storage_cfg.event_thumbnail_path).unwrap();
    let catalog = RecordingCatalog::open(&storage_cfg.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let storage_engine =
        StorageEngine::start_with_catalog(storage_cfg.clone(), catalog_handle.clone());
    let storage_handle = storage_engine.handle();
    storage_handle.configure_camera_recording(
        "127.0.0.1",
        CameraRecordingMode::Off,
        Duration::from_secs(30),
    );
    let event_store = EventStore::new(
        catalog_handle.clone(),
        &storage_cfg.event_thumbnail_path,
        storage_cfg.event_thumbnail_max_bytes,
    )
    .unwrap();

    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cam = test_camera(cam_ip, "argus_off");
    cam.config.recording_mode = CameraRecordingMode::Off;
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, cam);
    let mut cfg = base_ingest_config("argus_ftp", "ftp-secret-pass");
    cfg.smtp.enabled = false;

    let (tx, rx) = mpsc::sync_channel(64);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(
        &cfg,
        &cameras,
        tx,
        Some(storage_handle),
        None,
        None,
        shutdown.clone(),
    )
    .unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();

    let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mp4_bytes = std::fs::read(&mp4_path).unwrap();

    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_ftp");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS ftp-secret-pass");
        assert!(read_line(&mut r).starts_with("230 "));

        // Upload .mp4 first, then trailing .jpg within dedup window.
        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_20261206_010203.mp4");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&mp4_bytes).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));

        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_20261206_010203.jpg");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&synthetic_jpeg_bytes()).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));

        send_line(&mut s, "QUIT");
        assert!(read_line(&mut r).starts_with("221 "));
    }

    shutdown.cancel();
    runtime.join();
    storage_engine.shutdown();

    let committed = commit_events_from_rx(&rx, &event_store);
    assert_eq!(committed.len(), 1, "trailing JPEG should enrich MP4 event");
    let stored = event_store
        .events_in_range("127.0.0.1", 0, i64::MAX)
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert!(
        stored[0].canonical_image_available(),
        "trailing JPEG must attach thumbnail to preceding MP4 event"
    );
    assert_eq!(catalog_handle.stats().unwrap().finalized_files, 0);
    catalog.shutdown();
}

#[test]
fn ingest_privacy_blocks_ftp_and_smtp_and_ipv4_mapped_auth_and_smtp_overlong_line() {
    let dir = TempDirGuard::new("camera-ingest-privacy");
    let catalog = RecordingCatalog::open(&dir.path().join("recordings.db")).unwrap();
    let catalog_handle = catalog.handle();
    let event_store =
        EventStore::new(catalog_handle, &dir.path().join("thumbs"), 16 * 1024 * 1024).unwrap();
    let privacy = std::sync::Arc::new(PrivacyRegistry::new(Default::default()).unwrap());

    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_priv"));
    privacy
        .replace_profile_overrides(std::iter::once((cam_ip.to_string(), true)).collect())
        .unwrap();

    let mut cfg = base_ingest_config("argus_u", "secret-pw");
    cfg.sources[0].smtp_wake_record_secs = 15;
    let (tx, rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(
        &cfg,
        &cameras,
        tx,
        None,
        None,
        Some(privacy),
        shutdown.clone(),
    )
    .unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();
    let smtp_addr = runtime.smtp_addr().unwrap();
    let wake_registry = runtime.wake_registry();

    // FTP JPEG under active privacy must emit nothing.
    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_u");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS secret-pw");
        assert!(read_line(&mut r).starts_with("230 "));
        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_priv.jpg");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&synthetic_jpeg_bytes()).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));
        send_line(&mut s, "QUIT");
        assert!(read_line(&mut r).starts_with("221 "));
    }

    // Active privacy suppresses SMTP alerts and wake requests. Overlong DATA lines return 500.
    {
        let (mut s, mut r) = connect_smtp_ready(smtp_addr);
        send_line(&mut s, "HELO cam.local");
        assert!(read_line(&mut r).starts_with("250 "));
        let plain = base64::engine::general_purpose::STANDARD.encode(b"\0argus_u\0secret-pw");
        send_line(&mut s, &format!("AUTH PLAIN {plain}"));
        assert!(read_line(&mut r).starts_with("235 "));
        send_line(&mut s, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "RCPT TO:<keeppeek@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "DATA");
        assert!(read_line(&mut r).starts_with("354 "));
        send_line(&mut s, "Subject: Person Alert\r\n\r\nPerson at gate\r\n.");
        assert!(read_line(&mut r).starts_with("250 "));

        send_line(&mut s, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "RCPT TO:<keeppeek@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "DATA");
        assert!(read_line(&mut r).starts_with("354 "));
        let too_long_line = "A".repeat(5000);
        send_line(&mut s, &too_long_line);
        assert!(read_line(&mut r).starts_with("500 "));
    }

    assert!(!wake_registry.is_wake_active(cam_ip));
    shutdown.cancel();
    runtime.join();
    assert!(commit_events_from_rx(&rx, &event_store).is_empty());

    // IPv4-mapped IPv6 peer matches IPv4 target.
    let auth = auth::AuthDirectory::new(
        vec![auth::CameraIngestTarget::from_config(&cfg.sources[0], &cameras[&cam_ip]).unwrap()],
        None,
    )
    .unwrap();
    let mapped_v6: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
    assert!(
        auth.authenticate_detailed(IngestProtocol::Ftp, mapped_v6, "argus_u", "secret-pw")
            .is_ok()
    );

    // LF-only header boundary followed by CRLF-CRLF later in body must split at LF-LF.
    let lf_header_email = b"Subject: Person Alert\nContent-Type: text/plain\n\nBody text\r\n\r\nExtra: fake-header\r\n";
    let parsed = super::smtp::parse_email_message(lf_header_email);
    assert_eq!(parsed.subject, "Person Alert");
    assert!(parsed.body_text.contains("Body text"));

    catalog.shutdown();
}

#[test]
fn camera_ingest_target_and_auth_and_runtime_redact_secrets_in_debug() {
    let cam_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 11));
    let mut cam = test_camera(cam_ip, "argus_redact");
    cam.config.password = "super-camera-secret-99".to_owned();
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, cam.clone());

    let mut cfg = base_ingest_config("argus_user", "super-ingest-secret-42");
    cfg.ftp.enabled = false;
    cfg.smtp.enabled = false;
    cfg.sources[0].ip = cam_ip;

    let target = auth::CameraIngestTarget::from_config(&cfg.sources[0], &cam).unwrap();
    let target_dbg = format!("{target:?}");
    assert!(!target_dbg.contains("super-ingest-secret-42"));
    assert!(!target_dbg.contains("super-camera-secret-99"));
    assert!(target_dbg.contains("password_configured: true"));
    assert!(target_dbg.contains("camera_password_configured: true"));

    let directory = auth::AuthDirectory::new(vec![target], None).unwrap();
    let dir_dbg = format!("{directory:?}");
    assert!(!dir_dbg.contains("super-ingest-secret-42"));
    assert!(!dir_dbg.contains("super-camera-secret-99"));

    let (tx, _rx) = mpsc::sync_channel(4);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(&cfg, &cameras, tx, None, None, None, shutdown.clone()).unwrap();
    let runtime_dbg = format!("{runtime:?}");
    let wake_dbg = format!("{:?}", runtime.wake_registry());
    assert!(!runtime_dbg.contains("super-ingest-secret-42"));
    assert!(!runtime_dbg.contains("super-camera-secret-99"));
    assert!(runtime_dbg.contains("Runtime"));
    assert!(wake_dbg.contains("WakeRegistry"));
    shutdown.cancel();
    runtime.join();
}

#[test]
fn classify_event_kind_requires_token_boundaries() {
    for generic in [
        "Notification",
        "Location update",
        "Camera monitoring active",
        "Event during night",
        "Triggering alert",
        "SD card ready",
        "/Motion/20261206/Notification_01.jpg",
    ] {
        assert_eq!(
            events::classify_event_kind(generic),
            "motion",
            "expected generic motion for {generic:?}"
        );
    }
    assert_eq!(
        events::classify_event_kind("person_20261205_01.jpg"),
        "person"
    );
    assert_eq!(events::classify_event_kind("Face detected"), "person");
    assert_eq!(events::classify_event_kind("Driveway car"), "vehicle");
    assert_eq!(events::classify_event_kind("Backyard cat"), "animal");
    assert_eq!(events::classify_event_kind("Pet at porch"), "animal");
    assert_eq!(
        events::classify_event_kind("Front doorbell ring"),
        "doorbell"
    );
    assert_eq!(events::classify_event_kind("Parcel delivered"), "package");
}

#[test]
fn smtp_decodes_quoted_printable_prefers_plain_over_html_and_strips_style_script() {
    let raw = concat!(
        "Subject: Alert Notice\r\n",
        "Content-Type: multipart/alternative; boundary=\"ALT2\"\r\n\r\n",
        "--ALT2\r\n",
        "Content-Type: text/html; charset=utf-8\r\n\r\n",
        "<html><head><STYLE type=\"text/css\">.car { color: red; }</STYLE>",
        "<script>var cat = \"ring\";</script></head>",
        "<body><p>HTML fallback duplicate</p></body></html>\r\n",
        "--ALT2\r\n",
        "Content-Type: text/plain; charset=utf-8\r\n",
        "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
        "Person=20detected=\r\n_at=3Dgate\r\n",
        "--ALT2--\r\n"
    );
    let parsed = smtp::parse_email_message(raw.as_bytes());
    assert_eq!(parsed.body_text, "Person detected_at=gate");
    assert!(!parsed.body_text.contains("HTML fallback duplicate"));
    assert!(!parsed.body_text.contains("color: red"));
    assert!(!parsed.body_text.contains("var cat"));
    assert_eq!(events::classify_event_kind(&parsed.body_text), "person");

    let html_only = concat!(
        "Subject: Motion Alert\r\n",
        "Content-Type: text/html; charset=utf-8\r\n",
        "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
        "<style>.vehicle { display: none; }</style>",
        "<script>const dog = 'ring';</script>",
        "<p>Animal&nbsp;detected=20at=3Dporch</p>\r\n"
    );
    let parsed_html = smtp::parse_email_message(html_only.as_bytes());
    assert_eq!(parsed_html.body_text, "Animal detected at=porch");
    assert_eq!(
        events::classify_event_kind(&parsed_html.body_text),
        "animal"
    );
}

#[test]
fn ftp_and_smtp_fence_privacy_epoch_across_inflight_transfers_and_evict_recent_jpegs() {
    let dir = TempDirGuard::new("camera-ingest-privacy-epoch");
    let catalog = RecordingCatalog::open(&dir.path().join("recordings.db")).unwrap();
    let catalog_handle = catalog.handle();
    let event_store =
        EventStore::new(catalog_handle, &dir.path().join("thumbs"), 16 * 1024 * 1024).unwrap();
    let privacy = std::sync::Arc::new(PrivacyRegistry::new(Default::default()).unwrap());

    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_epoch"));
    let mut cfg = base_ingest_config("argus_u", "secret-pw");
    cfg.sources[0].smtp_wake_record_secs = 15;

    let (tx, rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(
        &cfg,
        &cameras,
        tx,
        None,
        None,
        Some(privacy.clone()),
        shutdown.clone(),
    )
    .unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();
    let smtp_addr = runtime.smtp_addr().unwrap();
    let wake_registry = runtime.wake_registry();

    // Seed recent_jpegs while privacy is off.
    let mut ftp_s = TcpStream::connect(ftp_addr).unwrap();
    let mut ftp_r = BufReader::new(ftp_s.try_clone().unwrap());
    assert!(read_line(&mut ftp_r).starts_with("220 "));
    send_line(&mut ftp_s, "USER argus_u");
    assert!(read_line(&mut ftp_r).starts_with("331 "));
    send_line(&mut ftp_s, "PASS secret-pw");
    assert!(read_line(&mut ftp_r).starts_with("230 "));

    send_line(&mut ftp_s, "EPSV");
    let port = parse_epsv_port(&read_line(&mut ftp_r));
    let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
    send_line(&mut ftp_s, "STOR person_seed.jpg");
    assert!(read_line(&mut ftp_r).starts_with("150 "));
    data.write_all(&synthetic_jpeg_bytes()).unwrap();
    drop(data);
    assert!(read_line(&mut ftp_r).starts_with("226 "));
    assert_eq!(commit_events_from_rx(&rx, &event_store).len(), 1);

    // Toggle privacy on and off during STOR so the epoch advances.
    // Delivery fails closed and evicts recent_jpegs.
    send_line(&mut ftp_s, "EPSV");
    let port = parse_epsv_port(&read_line(&mut ftp_r));
    let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
    send_line(&mut ftp_s, "STOR person_epoch.jpg");
    assert!(read_line(&mut ftp_r).starts_with("150 "));
    privacy
        .replace_profile_overrides(std::iter::once((cam_ip.to_string(), true)).collect())
        .unwrap();
    privacy
        .replace_profile_overrides(std::iter::once((cam_ip.to_string(), false)).collect())
        .unwrap();
    data.write_all(&synthetic_jpeg_bytes()).unwrap();
    drop(data);
    assert!(read_line(&mut ftp_r).starts_with("226 "));
    assert!(commit_events_from_rx(&rx, &event_store).is_empty());

    // Uploading a follow-up MP4 after the rejected upload must NOT reuse the evicted seed JPEG.
    let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mp4_bytes = std::fs::read(&mp4_path).unwrap();
    send_line(&mut ftp_s, "EPSV");
    let port = parse_epsv_port(&read_line(&mut ftp_r));
    let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
    send_line(&mut ftp_s, "STOR person_after_evict.mp4");
    assert!(read_line(&mut ftp_r).starts_with("150 "));
    data.write_all(&mp4_bytes).unwrap();
    drop(data);
    assert!(read_line(&mut ftp_r).starts_with("226 "));
    let committed_after = commit_events_from_rx(&rx, &event_store);
    assert_eq!(committed_after.len(), 1);
    let stored = event_store
        .event_by_id(&committed_after[0])
        .unwrap()
        .unwrap();
    assert!(
        !stored.canonical_image_available(),
        "recent_jpegs must have been evicted when privacy rejected delivery"
    );
    send_line(&mut ftp_s, "QUIT");
    assert!(read_line(&mut ftp_r).starts_with("221 "));

    // Toggle privacy on and off during SMTP DATA so the epoch advances.
    let mut smtp_s = TcpStream::connect(smtp_addr).unwrap();
    let mut smtp_r = BufReader::new(smtp_s.try_clone().unwrap());
    assert!(read_line(&mut smtp_r).starts_with("220 "));
    let plain = base64::engine::general_purpose::STANDARD.encode(b"\0argus_u\0secret-pw");
    send_line(&mut smtp_s, &format!("AUTH PLAIN {plain}"));
    assert!(read_line(&mut smtp_r).starts_with("235 "));
    send_line(&mut smtp_s, "MAIL FROM:<cam@local>");
    assert!(read_line(&mut smtp_r).starts_with("250 "));
    send_line(&mut smtp_s, "RCPT TO:<keeppeek@local>");
    assert!(read_line(&mut smtp_r).starts_with("250 "));
    send_line(&mut smtp_s, "DATA");
    assert!(read_line(&mut smtp_r).starts_with("354 "));
    privacy
        .replace_profile_overrides(std::iter::once((cam_ip.to_string(), true)).collect())
        .unwrap();
    privacy
        .replace_profile_overrides(std::iter::once((cam_ip.to_string(), false)).collect())
        .unwrap();
    send_line(
        &mut smtp_s,
        "Subject: Person Alert\r\n\r\nPerson at gate\r\n.",
    );
    assert!(read_line(&mut smtp_r).starts_with("250 "));
    assert!(!wake_registry.is_wake_active(cam_ip));
    assert!(commit_events_from_rx(&rx, &event_store).is_empty());

    shutdown.cancel();
    runtime.join();
    catalog.shutdown();
}

#[test]
fn runtime_deactivates_and_fences_inactive_or_restarted_cameras() {
    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut disabled_cam = test_camera(cam_ip, "argus_disabled");
    disabled_cam.config.events.mode = crate::cameras::events::EventMode::Disabled;
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, disabled_cam.clone());

    let cfg = base_ingest_config("argus_u", "secret-pw");
    let (tx, rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(&cfg, &cameras, tx, None, None, None, shutdown.clone()).unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();
    let smtp_addr = runtime.smtp_addr().unwrap();

    // Camera with EventMode::Disabled starts inactive and rejects auth.
    assert!(!runtime.is_camera_active(cam_ip));
    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_u");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS secret-pw");
        assert!(read_line(&mut r).starts_with("530 "));
    }
    {
        let (mut s, mut r) = connect_smtp_ready(smtp_addr);
        let plain = base64::engine::general_purpose::STANDARD.encode(b"\0argus_u\0secret-pw");
        send_line(&mut s, &format!("AUTH PLAIN {plain}"));
        assert!(read_line(&mut r).starts_with("535 "));
    }

    // Activate camera, open an FTP STOR transfer, then deactivate mid-transfer -> delivery fenced.
    let mut active_cam = disabled_cam;
    active_cam.config.events.mode = crate::cameras::events::EventMode::Auto;
    runtime.activate_camera(&active_cam, CameraRecordingMode::EventOnly);
    assert!(runtime.is_camera_active(cam_ip));

    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_u");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS secret-pw");
        assert!(read_line(&mut r).starts_with("230 "));
        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_fenced.jpg");
        assert!(read_line(&mut r).starts_with("150 "));

        runtime.deactivate(cam_ip);
        assert!(!runtime.is_camera_active(cam_ip));
        data.write_all(&synthetic_jpeg_bytes()).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));

        // Subsequent STOR on already-authenticated session is immediately rejected with 530.
        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let _data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_blocked.jpg");
        assert!(read_line(&mut r).starts_with("530 "));
    }

    assert!(rx.try_recv().is_err());
    shutdown.cancel();
    runtime.join();
}

#[test]
fn ftp_mp4_uses_configured_sub_clip_stream_for_event_only_sub_and_mode_sub() {
    let dir = TempDirGuard::new("camera-ingest-sub-stream");
    let storage_cfg = test_storage_config(dir.path());
    std::fs::create_dir_all(&storage_cfg.long_term_path).unwrap();
    std::fs::create_dir_all(&storage_cfg.event_thumbnail_path).unwrap();
    let catalog = RecordingCatalog::open(&storage_cfg.recording_catalog_path).unwrap();
    let catalog_handle = catalog.handle();
    let storage_engine = StorageEngine::start_with_catalog(storage_cfg, catalog_handle.clone());
    let storage_handle = storage_engine.handle();
    storage_handle
        .configure_camera_event_recording(
            "127.0.0.1",
            CameraRecordingMode::EventOnly,
            crate::cameras::EventRecordingStream::Sub,
            Duration::ZERO,
            Duration::from_secs(30),
        )
        .unwrap();

    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cam = test_camera(cam_ip, "argus_sub");
    cam.config.recording_mode = CameraRecordingMode::EventOnly;
    cam.config.event_recording_stream = crate::cameras::EventRecordingStream::Sub;
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, cam.clone());

    let mut cfg = base_ingest_config("argus_ftp", "ftp-secret-pass");
    cfg.smtp.enabled = false;
    let target = auth::CameraIngestTarget::from_config(&cfg.sources[0], &cam).unwrap();
    assert_eq!(target.clip_stream, "sub");
    let mut mode_sub_cam = cam;
    mode_sub_cam.config.recording_mode = CameraRecordingMode::Sub;
    mode_sub_cam.config.event_recording_stream = crate::cameras::EventRecordingStream::Main;
    assert_eq!(
        auth::CameraIngestTarget::from_config(&cfg.sources[0], &mode_sub_cam)
            .unwrap()
            .clip_stream,
        "sub"
    );

    let (tx, _rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(
        &cfg,
        &cameras,
        tx,
        Some(storage_handle),
        None,
        None,
        shutdown.clone(),
    )
    .unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();
    let mp4_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mp4_bytes = std::fs::read(&mp4_path).unwrap();

    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_ftp");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS ftp-secret-pass");
        assert!(read_line(&mut r).starts_with("230 "));
        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_sub.mp4");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&mp4_bytes).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));
    }

    shutdown.cancel();
    runtime.join();
    storage_engine.shutdown();
    assert!(
        catalog_handle.stats().unwrap().finalized_files >= 1,
        "EventOnly+Sub clip must be accepted on stream 'sub' and finalized"
    );
    catalog.shutdown();
}

#[test]
fn recent_jpeg_ttl_and_refresh_support_long_uploads() {
    let cache = ftp::RecentJpegCache::default();
    let stale_60s = Instant::now() - Duration::from_secs(60);
    {
        let mut guard = cache.lock().unwrap();
        guard.insert(
            "127.0.0.1".to_owned(),
            ftp::RecentJpeg {
                at: stale_60s,
                stem: "person_001".to_owned(),
                bytes: vec![1, 2, 3],
            },
        );
    }
    let reused = ftp::peek_recent_jpeg(&cache, "127.0.0.1", "person_002");
    assert_eq!(reused, Some(vec![1, 2, 3]));
    let refreshed_at = cache.lock().unwrap().get("127.0.0.1").unwrap().at;
    assert!(
        refreshed_at > stale_60s,
        "peek_recent_jpeg must refresh entry.at for contiguous clips"
    );
}

#[test]
fn runtime_shares_global_ingress_counter_and_caps_ftp_file_bytes() {
    let mut over_cap = base_ingest_config("u", "p");
    over_cap.ftp.max_file_bytes = auth::MAX_GLOBAL_INGRESS_BYTES + 1;
    assert!(over_cap.validate().is_err());

    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_budget"));
    let cfg = base_ingest_config("argus_u", "secret-pw");
    let (tx, _rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(&cfg, &cameras, tx, None, None, None, shutdown.clone()).unwrap();

    // Exhaust shared budget except 8 bytes so both FTP and SMTP hit 552 against the same counter.
    runtime.global_ingress_counter().store(
        auth::MAX_GLOBAL_INGRESS_BYTES - 8,
        std::sync::atomic::Ordering::Release,
    );

    {
        let mut s = TcpStream::connect(runtime.ftp_addr().unwrap()).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_u");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS secret-pw");
        assert!(read_line(&mut r).starts_with("230 "));
        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR over_budget.jpg");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&[0xFF; 64]).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("552 "));
    }

    {
        let mut s = TcpStream::connect(runtime.smtp_addr().unwrap()).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        let plain = base64::engine::general_purpose::STANDARD.encode(b"\0argus_u\0secret-pw");
        send_line(&mut s, &format!("AUTH PLAIN {plain}"));
        assert!(read_line(&mut r).starts_with("235 "));
        send_line(&mut s, "MAIL FROM:<cam@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "RCPT TO:<keeppeek@local>");
        assert!(read_line(&mut r).starts_with("250 "));
        send_line(&mut s, "DATA");
        assert!(read_line(&mut r).starts_with("354 "));
        send_line(
            &mut s,
            "Subject: Over Budget\r\n\r\nBody exceeding 8 bytes\r\n.",
        );
        assert!(read_line(&mut r).starts_with("552 "));
    }

    shutdown.cancel();
    runtime.join();
}

#[test]
fn ftp_oversized_mp4_skips_clip_storage_but_still_emits_alert_event() {
    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_big_mp4"));
    let mut cfg = base_ingest_config("argus_ftp", "ftp-secret-pass");
    cfg.ftp.max_file_bytes = 70 * 1024 * 1024;
    cfg.smtp.enabled = false;

    let (tx, rx) = mpsc::sync_channel(8);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(&cfg, &cameras, tx, None, None, None, shutdown.clone()).unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();

    let mut payload = vec![0u8; mp4_ingest::MAX_CLIP_INGEST_BYTES + 1024];
    payload[4..8].copy_from_slice(b"ftyp");
    payload[8..12].copy_from_slice(b"isom");

    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_ftp");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS ftp-secret-pass");
        assert!(read_line(&mut r).starts_with("230 "));
        send_line(&mut s, "EPSV");
        let port = parse_epsv_port(&read_line(&mut r));
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_oversized.mp4");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&payload).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));
    }

    shutdown.cancel();
    runtime.join();

    match rx
        .try_recv()
        .expect("oversized MP4 must still emit alert event")
    {
        KeepPeekEvent::TimelineEventStarted { event } => {
            assert_eq!(event.kind, "person");
            assert!(event.end_time_ms.is_some());
        }
        _ => panic!("expected TimelineEventStarted for oversized MP4"),
    }
    assert!(rx.try_recv().is_err());
}

#[test]
fn snapshot_trigger_fails_closed_when_privacy_active_and_evicts_recent_jpegs() {
    let cam_ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 33));
    let cam = test_camera(cam_ip, "argus_snap_priv");
    let source = SourceConfig {
        ip: cam_ip,
        username: "u".to_owned(),
        password: "p".to_owned(),
        protocols: vec![IngestProtocol::Smtp],
        sleep_when_idle: true,
        smtp_wake_snapshot: true,
        smtp_wake_record_secs: 0,
    };
    let target = auth::CameraIngestTarget::from_config(&source, &cam).unwrap();
    let dir = auth::AuthDirectory::new(vec![target.clone()], None).unwrap();
    let (_, fence) = dir
        .authenticate_fenced(IngestProtocol::Smtp, cam_ip, "u", "p")
        .unwrap();

    let privacy = std::sync::Arc::new(PrivacyRegistry::new(Default::default()).unwrap());
    privacy
        .replace_profile_overrides(std::iter::once((target.camera_id.clone(), true)).collect())
        .unwrap();

    let recent_jpegs = ftp::RecentJpegCache::default();
    recent_jpegs.lock().unwrap().insert(
        target.camera_id.clone(),
        ftp::RecentJpeg {
            at: Instant::now(),
            stem: "seed".to_owned(),
            bytes: vec![1, 2, 3],
        },
    );
    let (tx, rx) = mpsc::sync_channel(4);
    let shutdown = Shutdown::new();
    let trigger = snapshot::SnapshotTrigger::new(
        tx,
        None,
        Some(privacy),
        std::sync::Arc::clone(&recent_jpegs),
        shutdown.clone(),
    );
    trigger.trigger(&target, &fence, "ev-1".to_owned());
    trigger.join_all();
    assert!(!recent_jpegs.lock().unwrap().contains_key(&target.camera_id));
    assert!(rx.try_recv().is_err());
    shutdown.cancel();
}

#[test]
fn ftp_repeated_pasv_epsv_on_4_port_pool_drops_previous_listener_and_accepts_target_ip() {
    let cam_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut cameras = HashMap::new();
    cameras.insert(cam_ip, test_camera(cam_ip, "argus_pasv_pool"));
    let mut cfg = base_ingest_config("argus_ftp", "ftp-secret-pass");
    let (passive_port_min, passive_port_max) = find_free_port_range(4);
    cfg.ftp.passive_port_min = passive_port_min;
    cfg.ftp.passive_port_max = passive_port_max;
    cfg.smtp.enabled = false;

    let (tx, rx) = mpsc::sync_channel(8);
    let shutdown = Shutdown::new();
    let runtime = Runtime::start(&cfg, &cameras, tx, None, None, None, shutdown.clone()).unwrap();
    let ftp_addr = runtime.ftp_addr().unwrap();

    {
        let mut s = TcpStream::connect(ftp_addr).unwrap();
        let mut r = BufReader::new(s.try_clone().unwrap());
        assert!(read_line(&mut r).starts_with("220 "));
        send_line(&mut s, "USER argus_ftp");
        assert!(read_line(&mut r).starts_with("331 "));
        send_line(&mut s, "PASS ftp-secret-pass");
        assert!(read_line(&mut r).starts_with("230 "));

        for _ in 0..5 {
            send_line(&mut s, "EPSV");
            assert!(read_line(&mut r).starts_with("229 "));
            send_line(&mut s, "PASV");
            assert!(read_line(&mut r).starts_with("227 "));
        }

        send_line(&mut s, "EPSV");
        let epsv_line = read_line(&mut r);
        assert!(epsv_line.starts_with("229 "));
        let port = parse_epsv_port(&epsv_line);
        let mut data = TcpStream::connect(SocketAddr::new(cam_ip, port)).unwrap();
        send_line(&mut s, "STOR person_pool.jpg");
        assert!(read_line(&mut r).starts_with("150 "));
        data.write_all(&synthetic_jpeg_bytes()).unwrap();
        drop(data);
        assert!(read_line(&mut r).starts_with("226 "));
    }

    shutdown.cancel();
    runtime.join();
    assert!(rx.try_recv().is_ok());

    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let client = std::thread::spawn(move || TcpStream::connect(addr).unwrap());
    let proxy_ip: IpAddr = "192.0.2.254".parse().unwrap();
    let accept_shutdown = Shutdown::new();
    let stream = ftp::accept_passive_stream(
        &listener,
        proxy_ip,
        Some(cam_ip),
        Duration::from_secs(2),
        &accept_shutdown,
    );
    assert!(stream.is_ok());
    let _ = client.join().unwrap();
}
