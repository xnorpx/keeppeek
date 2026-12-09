use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use keeppeek::cameras::{Camera, CameraConfig, VideoEncoding, configured_cameras};
use keeppeek::keeppeek::{KeepPeekEvent, StreamKind, VideoMeta};
use keeppeek::shutdown::Shutdown;
use keeppeek::stats::HealthRegistry;
use keeppeek::tapo::media::{TapoMediaLoop, TapoMediaSinks, downsample_pcmu_16k_to_8k};
use keeppeek::tapo::talkback::{TapoTalkbackRoute, TapoTalkbackSession, is_talkback_busy};
use keeppeek::tapo::uses_tapo_8800_media;
use keeppeek::webrtc::WebRtc;
use tapo::credentials::{MediaCredentials, MediaSecret};
use tapo::ts::{HUB_CHILD_TALKBACK_GROUP_BYTES, TS_PACKET_LEN};
use test_tapo::{AudioCodecFixture, DeviceProfile, FakeTapo, VideoCodecFixture};

fn build_tapo_media_camera(
    ip: Ipv4Addr,
    control_port: u16,
    media_port: u16,
    sha256: &str,
    with_rtsp: bool,
    backend_override: Option<&str>,
) -> Camera {
    let rtsp_block = if with_rtsp {
        format!(
            "main_rtsp_url = \"rtsp://{ip}:554/stream1\"\n\
             sub_rtsp_url = \"rtsp://{ip}:554/stream2\"\n"
        )
    } else {
        String::new()
    };
    let backend_line =
        backend_override.map_or_else(String::new, |v| format!("media_backend = \"{v}\"\n"));
    let toml_text = format!(
        "ip = \"{ip}\"\n\
         name = \"tapo-media-{ip}\"\n\
         manufacturer = \"TP-Link\"\n\
         username = \"admin\"\n\
         password = \"secret123\"\n\
         {rtsp_block}\
         [tapo]\n\
         protocol = \"legacy_https\"\n\
         control_port = {control_port}\n\
         media_port = {media_port}\n\
         tls_mode = \"pinned_sha256\"\n\
         tls_sha256 = \"{sha256}\"\n\
         {backend_line}"
    );
    let config: CameraConfig = toml::from_str(&toml_text).expect("valid Tapo media config TOML");
    let mut map = HashMap::new();
    map.insert("tapo".to_owned(), vec![config]);
    configured_cameras(&map)
        .remove(&IpAddr::V4(ip))
        .expect("configured Tapo camera")
}

#[test]
fn tapo_talkback_uploads_pcma_and_closes_cleanly() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::doorbell())
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    let route = TapoTalkbackRoute {
        media_port: fake.media_address().port(),
        child_device_id: None,
        credentials: MediaCredentials::new("admin", MediaSecret::raw("secret123").unwrap())
            .unwrap(),
    };
    let shutdown = Shutdown::new();
    let mut session =
        TapoTalkbackSession::open(IpAddr::V4(Ipv4Addr::LOCALHOST), &route, &shutdown).unwrap();
    assert!(session.session_id().is_some());
    assert!(fake.is_talk_active());

    let pcm = vec![0x12_u8; 320];
    session.send_pcm_s16le_8k(&pcm).unwrap();
    session.send_pcm_s16le_8k(&pcm).unwrap();
    session.close();

    let deadline = Instant::now() + Duration::from_secs(2);
    while (fake.is_talk_active() || fake.talk_uploads().is_empty()) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let uploads = fake.talk_uploads();
    assert_eq!(uploads.len(), 1);
    assert!(!uploads[0].frames.is_empty());
    assert!(!fake.is_talk_active());
}

#[test]
fn tapo_talkback_reports_busy_when_slot_occupied_and_recovers_after_drop() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::doorbell())
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    let route = TapoTalkbackRoute {
        media_port: fake.media_address().port(),
        child_device_id: None,
        credentials: MediaCredentials::new("admin", MediaSecret::raw("secret123").unwrap())
            .unwrap(),
    };
    let shutdown = Shutdown::new();

    fake.set_preview_audio_active(true);
    let busy_err =
        TapoTalkbackSession::open(IpAddr::V4(Ipv4Addr::LOCALHOST), &route, &shutdown).unwrap_err();
    assert!(
        is_talkback_busy(&busy_err),
        "expected TalkbackBusy when preview audio active, got {busy_err}"
    );
    fake.set_preview_audio_active(false);

    let first =
        TapoTalkbackSession::open(IpAddr::V4(Ipv4Addr::LOCALHOST), &route, &shutdown).unwrap();
    let second_err =
        TapoTalkbackSession::open(IpAddr::V4(Ipv4Addr::LOCALHOST), &route, &shutdown).unwrap_err();
    assert!(is_talkback_busy(&second_err));
    drop(first);

    let deadline = Instant::now() + Duration::from_secs(2);
    while fake.is_talk_active() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let recovered =
        TapoTalkbackSession::open(IpAddr::V4(Ipv4Addr::LOCALHOST), &route, &shutdown).unwrap();
    assert!(recovered.session_id().is_some());
    recovered.close();
}

#[test]
fn tapo_8800_backend_selection_preserves_rtsp_default_and_ingests_encrypted_h265_and_opus() {
    let rtsp_default_cam = build_tapo_media_camera(
        Ipv4Addr::LOCALHOST,
        443,
        8800,
        "0000000000000000000000000000000000000000000000000000000000000000",
        true,
        None,
    );
    assert!(
        !uses_tapo_8800_media(&rtsp_default_cam),
        "RTSP-capable Tapo camera must preserve Retina RTSP default"
    );

    let explicit_8800_cam = build_tapo_media_camera(
        Ipv4Addr::LOCALHOST,
        443,
        8800,
        "0000000000000000000000000000000000000000000000000000000000000000",
        true,
        Some("tapo-8800"),
    );
    assert!(uses_tapo_8800_media(&explicit_8800_cam));

    let fake_battery = FakeTapo::builder()
        .profile(
            DeviceProfile::battery()
                .with_encrypt_video(true)
                .with_video_codec(VideoCodecFixture::H265)
                .with_audio_codec(AudioCodecFixture::Pcmu16k),
        )
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    let battery_cam = build_tapo_media_camera(
        Ipv4Addr::LOCALHOST,
        fake_battery.legacy_address().port(),
        fake_battery.media_address().port(),
        &fake_battery.tls_cert().sha256_hex,
        false,
        None,
    );
    assert!(uses_tapo_8800_media(&battery_cam));

    let webrtc = WebRtc::new();
    let health = HealthRegistry::default();
    let (tx, rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let media_loop = TapoMediaLoop::from_camera(
        &battery_cam,
        StreamKind::Main,
        VideoMeta {
            encoding: VideoEncoding::H265,
            width: 0,
            height: 0,
            framerate: 0.0,
        },
        TapoMediaSinks {
            storage: None,
            live: Some(webrtc.live()),
            health,
            tx,
            shutdown: shutdown.clone(),
        },
    )
    .unwrap();
    let worker = std::thread::spawn(move || media_loop.run());

    let connected = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("StreamConnected event from Tapo 8800 H265/AAC");
    assert!(matches!(
        connected,
        KeepPeekEvent::StreamConnected {
            stream: StreamKind::Main,
            ..
        }
    ));
    shutdown.cancel();
    worker.join().unwrap();

    // Doorbell with Opus audio also ingests video cleanly over explicit tapo-8800.
    let fake_doorbell = FakeTapo::builder()
        .profile(
            DeviceProfile::doorbell()
                .with_video_codec(VideoCodecFixture::H264)
                .with_audio_codec(AudioCodecFixture::Opus),
        )
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    let doorbell_cam = build_tapo_media_camera(
        Ipv4Addr::LOCALHOST,
        fake_doorbell.legacy_address().port(),
        fake_doorbell.media_address().port(),
        &fake_doorbell.tls_cert().sha256_hex,
        true,
        Some("tapo-8800"),
    );
    let (tx2, rx2) = mpsc::sync_channel(16);
    let shutdown2 = Shutdown::new();
    let media_loop2 = TapoMediaLoop::from_camera(
        &doorbell_cam,
        StreamKind::Sub,
        VideoMeta {
            encoding: VideoEncoding::H264,
            width: 0,
            height: 0,
            framerate: 0.0,
        },
        TapoMediaSinks {
            storage: None,
            live: Some(webrtc.live()),
            health: HealthRegistry::default(),
            tx: tx2,
            shutdown: shutdown2.clone(),
        },
    )
    .unwrap();
    let worker2 = std::thread::spawn(move || media_loop2.run());
    let connected2 = rx2
        .recv_timeout(Duration::from_secs(5))
        .expect("StreamConnected event from Tapo 8800 H264/Opus");
    assert!(matches!(
        connected2,
        KeepPeekEvent::StreamConnected {
            stream: StreamKind::Sub,
            ..
        }
    ));
    shutdown2.cancel();
    worker2.join().unwrap();
}

#[test]
fn tapo_talkback_routes_hub_child_and_chunks_direct_20ms_frames() {
    // Direct camera: 640 bytes PCM (40ms -> 320B PCMA) splits into two 160B (20ms) TS uploads.
    let direct_fake = FakeTapo::builder()
        .profile(DeviceProfile::direct_fixed())
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    let direct_route = TapoTalkbackRoute {
        media_port: direct_fake.media_address().port(),
        child_device_id: None,
        credentials: MediaCredentials::admin(MediaSecret::raw("secret123").unwrap()),
    };
    let shutdown = Shutdown::new();
    let mut direct_session =
        TapoTalkbackSession::open(IpAddr::V4(Ipv4Addr::LOCALHOST), &direct_route, &shutdown)
            .unwrap();
    direct_session
        .send_pcm_s16le_8k(&vec![0x12_u8; 640])
        .unwrap();
    direct_session.close();

    let deadline = Instant::now() + Duration::from_secs(2);
    while direct_fake.talk_uploads().is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let direct_uploads = direct_fake.talk_uploads();
    assert_eq!(direct_uploads.len(), 1);
    // init PAT+PMT (376B) + two 160B (20ms) 1-packet (188B) frames.
    assert_eq!(direct_uploads[0].frames.len(), 3);
    assert_eq!(direct_uploads[0].frames[1].len(), TS_PACKET_LEN);
    assert_eq!(direct_uploads[0].frames[2].len(), TS_PACKET_LEN);

    // Hub child (#2013): type=talk&mode=aec + AES-encrypted 1504-byte groups.
    let hub_fake = FakeTapo::builder()
        .profile(DeviceProfile::h200_hub())
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();
    let child_id = hub_fake.profile().children()[0].device_id.clone();
    let hub_route = TapoTalkbackRoute {
        media_port: hub_fake.media_address().port(),
        child_device_id: Some(child_id),
        credentials: MediaCredentials::admin(MediaSecret::raw("secret123").unwrap()),
    };
    let mut hub_session =
        TapoTalkbackSession::open(IpAddr::V4(Ipv4Addr::LOCALHOST), &hub_route, &shutdown).unwrap();
    hub_session.send_pcma_8k(&[0x2A; 960]).unwrap();
    hub_session.close();

    let hub_deadline = Instant::now() + Duration::from_secs(2);
    while hub_fake.talk_uploads().is_empty() && Instant::now() < hub_deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let hub_uploads = hub_fake.talk_uploads();
    assert_eq!(hub_uploads.len(), 1);
    assert_eq!(hub_uploads[0].frames.len(), 1);
    assert_eq!(
        hub_uploads[0].frames[0].len(),
        HUB_CHILD_TALKBACK_GROUP_BYTES
    );
}

#[test]
fn tapo_8800_recovers_inband_h264_dimensions_downsamples_pcmu16k_and_uses_media_channel() {
    // Reproduces go2rtc #2529 / #2202 / #2125 / #1954 / #2463.
    let downsampled = downsample_pcmu_16k_to_8k(&vec![0x7F_u8; 320]).unwrap();
    assert_eq!(downsampled.len(), 160);

    let fake = FakeTapo::builder()
        .profile(
            DeviceProfile::dual_lens()
                .with_video_codec(VideoCodecFixture::H264MissingInitialSpsPps)
                .with_audio_codec(AudioCodecFixture::AacAdts),
        )
        .media_credentials("admin", "secret123")
        .start()
        .unwrap();

    let toml_text = format!(
        "ip = \"127.0.0.1\"\n\
         name = \"tapo-dual-8800\"\n\
         manufacturer = \"TP-Link\"\n\
         username = \"admin\"\n\
         password = \"secret123\"\n\
         [tapo]\n\
         protocol = \"legacy_https\"\n\
         control_port = {}\n\
         media_port = {}\n\
         media_backend = \"tapo-8800\"\n\
         media_channel = 1\n\
         tls_mode = \"pinned_sha256\"\n\
         tls_sha256 = \"{}\"\n",
        fake.legacy_address().port(),
        fake.media_address().port(),
        fake.tls_cert().sha256_hex
    );
    let config: CameraConfig = toml::from_str(&toml_text).unwrap();
    let cam = configured_cameras(&HashMap::from([("tapo".to_owned(), vec![config])]))
        .remove(&IpAddr::V4(Ipv4Addr::LOCALHOST))
        .unwrap();

    let webrtc = WebRtc::new();
    let (tx, rx) = mpsc::sync_channel(16);
    let shutdown = Shutdown::new();
    let media_loop = TapoMediaLoop::from_camera(
        &cam,
        StreamKind::Main,
        VideoMeta {
            encoding: VideoEncoding::H264,
            width: 0,
            height: 0,
            framerate: 0.0,
        },
        TapoMediaSinks {
            storage: None,
            live: Some(webrtc.live()),
            health: HealthRegistry::default(),
            tx,
            shutdown: shutdown.clone(),
        },
    )
    .unwrap();
    assert_eq!(media_loop.channel, 1);
    let worker = std::thread::spawn(move || media_loop.run());
    let connected = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(matches!(connected, KeepPeekEvent::StreamConnected { .. }));

    let deadline = Instant::now() + Duration::from_secs(3);
    while !fake.preview_channels().contains(&1) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(fake.preview_channels().contains(&1));

    shutdown.cancel();
    worker.join().unwrap();
}
