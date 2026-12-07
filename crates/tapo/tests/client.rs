use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde_json::json;
use tapo::blocking::{ControlClient, ControlTransport, RequestIdempotency};
use tapo::control::{probe_audio_config, probe_device_info};
use tapo::credentials::{CameraCredentials, KlapCredentials, MediaCredentials, MediaSecret};
use tapo::error::ErrorKind;
use tapo::legacy::wrap_control_child;
use tapo::media::{MediaClient, MediaClientConfig, MediaStreamParams};
use tapo::recordings::{
    build_get_user_id_request, build_sdvod_stream_params, download_sdvod_bounded, parse_user_id,
};
use tapo::tls::TlsPolicy;
use tapo::ts::{AudioCodec, SampleCodec, VideoCodec};
use test_tapo::{
    AudioCodecFixture, BatchAnomaly, ControlTransport as FakeTransport, DeviceProfile, FakeTapo,
    LegacyHashAlg, LegacyLoginMode, MultipartBoundaryMode, VideoCodecFixture,
};
use zeroize::Zeroizing;

fn sha256_bytes_from_hex(hex: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (idx, byte) in out.iter_mut().enumerate() {
        let slice = &hex[idx * 2..idx * 2 + 2];
        *byte = u8::from_str_radix(slice, 16).unwrap();
    }
    out
}

fn legacy_client(fake: &FakeTapo, policy: TlsPolicy) -> ControlClient {
    let creds = CameraCredentials::new("test", "test").unwrap();
    ControlClient::builder(fake.legacy_origin(), ControlTransport::LegacyHttps(creds))
        .tls_policy(policy)
        .request_timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

#[test]
fn legacy_tls_policies_and_login_variants_work_against_fake() {
    for mode in [
        LegacyLoginMode::OldHashed,
        LegacyLoginMode::SecureEncryptType3 {
            hash: LegacyHashAlg::Md5,
        },
        LegacyLoginMode::SecureEncryptType3 {
            hash: LegacyHashAlg::Sha256,
        },
    ] {
        let profile = DeviceProfile::ptz().with_legacy_login(mode);
        let fake = FakeTapo::builder().profile(profile).start().unwrap();
        let pin = sha256_bytes_from_hex(&fake.tls_cert().sha256_hex);

        let strict = legacy_client(&fake, TlsPolicy::Strict);
        let strict_err = strict.device_info(false).unwrap_err();
        assert_eq!(strict_err.kind(), ErrorKind::TlsMismatch);

        let wrong_pin = legacy_client(&fake, TlsPolicy::PinnedSha256([0xAA; 32]));
        assert_eq!(
            wrong_pin.device_info(false).unwrap_err().kind(),
            ErrorKind::TlsMismatch
        );

        let pinned = legacy_client(&fake, TlsPolicy::PinnedSha256(pin));
        let info = pinned.device_info(false).unwrap();
        assert_eq!(info.model.as_deref(), Some("Tapo C520WS"));
        assert!(!pinned.presets().unwrap().is_empty());

        let local = legacy_client(&fake, TlsPolicy::InsecureLocal);
        assert_eq!(
            local.device_info(false).unwrap().model.as_deref(),
            Some("Tapo C520WS")
        );
    }
}

#[test]
fn concurrent_callers_stay_serialized_and_only_reads_retry_once() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::ptz())
        .start()
        .unwrap();
    let pin = sha256_bytes_from_hex(&fake.tls_cert().sha256_hex);
    let client = Arc::new(legacy_client(&fake, TlsPolicy::PinnedSha256(pin)));

    // Warm up session then issue concurrent requests; FakeTapo returns 401 on any overlap/bad seq.
    assert!(client.device_info(false).is_ok());
    let mut handles = Vec::new();
    for _ in 0..8 {
        let c = Arc::clone(&client);
        handles.push(thread::spawn(move || c.device_info(false)));
    }
    for handle in handles {
        assert!(handle.join().unwrap().is_ok());
    }

    // Expired STOK: idempotent read re-authenticates and succeeds once; non-idempotent write does not replay.
    fake.expire_stok();
    assert!(client.device_info(false).is_ok());

    fake.expire_stok();
    let write_err = client.motor_move_step(90).unwrap_err();
    assert_eq!(write_err.kind(), ErrorKind::SessionExpired);
    assert!(fake.mutations().is_empty());

    // Poisoned connection recovery on idempotent read.
    assert!(client.device_info(false).is_ok());
    fake.poison_next_legacy_connection();
    assert!(client.device_info(false).is_ok());

    // Temporary lockout surfaces retry_after without spinning.
    fake.set_lockout_retry_after(Some(42));
    fake.expire_stok();
    let locked = client.device_info(false).unwrap_err();
    assert_eq!(
        locked.kind(),
        ErrorKind::Suspended {
            retry_after_secs: 42
        }
    );
}

#[test]
fn hub_child_batch_split_and_klap_modes_work_against_fake() {
    let hub = FakeTapo::builder()
        .profile(DeviceProfile::h200_hub())
        .batch_anomaly(BatchAnomaly::EncryptedHubMalformedAudioConfig)
        .start()
        .unwrap();
    let pin = sha256_bytes_from_hex(&hub.tls_cert().sha256_hex);
    let client = legacy_client(&hub, TlsPolicy::PinnedSha256(pin));

    let batch = client
        .execute_batch(
            &[probe_device_info(), probe_audio_config()],
            RequestIdempotency::IdempotentRead,
        )
        .unwrap();
    assert!(batch[0].is_some());

    let children = client.child_devices(0).unwrap();
    assert!(!children.is_empty());
    let child_id = children[0].device_id.clone();
    let resp = client
        .execute_child(
            &child_id,
            json!({ "method": "getDeviceInfo" }),
            RequestIdempotency::IdempotentRead,
        )
        .unwrap();
    assert!(resp.is_object());
    let wrapped = wrap_control_child(&child_id, json!({ "method": "getDeviceInfo" })).unwrap();
    assert_eq!(wrapped["method"], "controlChild");

    for mode in [
        FakeTransport::KlapV1,
        FakeTransport::KlapV2,
        FakeTransport::KlapV1RejectToV2,
    ] {
        let klap = FakeTapo::builder()
            .profile(DeviceProfile::klap_chime().with_control_transport(mode))
            .klap_credentials("user@example.com", "klap-pass")
            .start()
            .unwrap();
        let kc = ControlClient::builder(
            klap.klap_origin(),
            ControlTransport::KlapAuto(
                KlapCredentials::new("user@example.com", "klap-pass").unwrap(),
            ),
        )
        .build()
        .unwrap();
        let info = kc.device_info(true).unwrap();
        assert_eq!(info.model.as_deref(), Some("Tapo D100C"));
    }

    let decoy = FakeTapo::builder()
        .profile(
            DeviceProfile::klap_chime()
                .with_control_transport(FakeTransport::KlapFalsePositiveText),
        )
        .klap_credentials("user@example.com", "klap-pass")
        .start()
        .unwrap();
    let decoy_client = ControlClient::builder(
        decoy.klap_origin(),
        ControlTransport::KlapAuto(KlapCredentials::new("user@example.com", "klap-pass").unwrap()),
    )
    .build()
    .unwrap();
    assert!(decoy_client.device_info(true).is_err());
}

#[test]
fn port_8800_preview_talkback_and_sdvod_work_against_fake() {
    let battery = FakeTapo::builder()
        .profile(
            DeviceProfile::battery()
                .with_video_codec(VideoCodecFixture::H265)
                .with_audio_codec(AudioCodecFixture::Pcmu16k)
                .with_boundary_mode(MultipartBoundaryMode::LegacyUnadvertised),
        )
        .media_credentials("media-user", "media-pass")
        .start()
        .unwrap();

    let creds = MediaCredentials::new(
        "media-user",
        MediaSecret::Raw(Zeroizing::new("media-pass".to_owned())),
    )
    .unwrap();
    let mut cfg = MediaClientConfig::new(battery.media_address(), creds.clone());
    cfg.params = MediaStreamParams {
        player_id: Some("player-1".to_owned()),
        stream_type: Some("video".to_owned()),
        ..Default::default()
    };
    let mut media = MediaClient::connect(cfg, "cnonce-1").unwrap();
    let sid = media.start_preview(0, "HD", "default", true).unwrap();
    let mut saw_video = false;
    let mut saw_audio = false;
    while let Ok(Some(sample)) = media.next_demuxed_sample(sid) {
        match sample.codec {
            SampleCodec::Video(VideoCodec::H265) => saw_video = true,
            SampleCodec::Audio(AudioCodec::Pcmu16k) => saw_audio = true,
            _ => {}
        }
        if saw_video && saw_audio {
            break;
        }
    }
    assert!(saw_video && saw_audio);
    media.close();

    // Talkback-only session without opening preview.
    let talk_cfg = MediaClientConfig::new(battery.media_address(), creds.clone());
    let talk_client = MediaClient::connect(talk_cfg, "cnonce-2").unwrap();
    let mut talk = talk_client.into_talkback(AudioCodec::Pcma8k, true).unwrap();
    assert!(battery.is_talk_active());
    talk.send_audio_frame(Some(9000), &[0xD5; 160]).unwrap();
    talk.close();
    thread::sleep(Duration::from_millis(50));
    assert!(!battery.is_talk_active());
    assert!(!battery.talk_uploads().is_empty());

    // sdvod download with expired user_id single refresh and window ACKs.
    let pin = sha256_bytes_from_hex(&battery.tls_cert().sha256_hex);
    let ctrl = legacy_client(&battery, TlsPolicy::PinnedSha256(pin));
    let mut uid_batch = ctrl
        .execute_batch(
            &[build_get_user_id_request()],
            RequestIdempotency::IdempotentRead,
        )
        .unwrap();
    let initial_uid = parse_user_id(&uid_batch.pop().flatten().unwrap().result.unwrap()).unwrap();
    battery.trigger_expired_vod_user_id(1);

    let mut vod_cfg = MediaClientConfig::new(battery.media_address(), creds);
    vod_cfg.params = build_sdvod_stream_params(None, "player-vod", 1_700_000_000).unwrap();
    vod_cfg.window_size = Some(1);
    let mut vod_media = MediaClient::connect(vod_cfg, "cnonce-3").unwrap();
    let ts = download_sdvod_bounded(
        &mut vod_media,
        &initial_uid,
        &[0],
        1_700_000_000,
        1_700_000_060,
        1024 * 1024,
        || {
            let mut b = ctrl.execute_batch(
                &[build_get_user_id_request()],
                RequestIdempotency::IdempotentRead,
            )?;
            let item = b.pop().flatten().unwrap();
            parse_user_id(&item.result.unwrap())
        },
    )
    .unwrap();
    assert!(!ts.is_empty());
}
