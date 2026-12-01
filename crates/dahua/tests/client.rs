use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use dahua::audio::{G711Codec, negotiate_talkback};
use dahua::blocking::Client;
use dahua::events::EventCode;
use dahua::{Channel, Credentials, Kind, PtzCode};
use test_dahua::{AuthMode, DeviceProfile, EventPart, EventScript, FakeDahua, Reply};

fn creds() -> Credentials {
    Credentials::new("operator", "test-only-secret")
}

fn ch1() -> Channel {
    Channel::new(1).unwrap()
}

fn client(fake: &FakeDahua) -> Client {
    Client::new(fake.origin(), creds()).expect("valid test client")
}

#[test]
fn digest_stale_nonce_and_read_only_probe_record_zero_writes() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::ipc_t54ir_ze_s3())
        .credentials("operator", "test-only-secret")
        .stale_nonces(1)
        .start()
        .unwrap();

    let mut c = client(&fake);
    let info = c.system_info().unwrap();
    assert_eq!(info.device_type.as_deref(), Some("IPC-T54IR-ZE-S3"));
    assert_eq!(info.software_version.as_deref(), Some("3.142.15OG001.0.R"));

    let encode = c.encode_config().unwrap();
    let ch1_enc = encode.channel(ch1()).expect("channel 1");
    assert_eq!(ch1_enc.main_formats[&0].video.width, Some(2688));
    assert_eq!(ch1_enc.main_formats[&0].video.height, Some(1520));
    assert_eq!(ch1_enc.extra_formats[&0].video.width, Some(704));

    let jpeg = c.snapshot(ch1()).unwrap();
    assert!(jpeg.starts_with(&[0xff, 0xd8]));
    assert!(jpeg.ends_with(&[0xff, 0xd9]));

    assert!(fake.config_writes().is_empty());
    assert!(fake.ptz_commands().is_empty());
    assert_eq!(fake.reboot_count(), 0);
}

#[test]
fn basic_auth_requires_explicit_opt_in_and_bad_creds_redact_secrets() {
    let secret = "super-secret-canary-98765";
    let fake = FakeDahua::builder()
        .auth_mode(AuthMode::Basic)
        .credentials("operator", secret)
        .start()
        .unwrap();

    let mut strict = Client::new(fake.origin(), Credentials::new("operator", secret)).unwrap();
    let err = strict.system_info().unwrap_err();
    assert_eq!(err.kind(), Kind::Authentication);
    assert!(!err.to_string().contains(secret));
    assert!(!format!("{err:?}").contains(secret));

    let mut opted_in = Client::builder(fake.origin(), Credentials::new("operator", secret))
        .allow_basic_auth(true)
        .build()
        .unwrap();
    let info = opted_in.system_info().unwrap();
    assert!(info.device_type.is_some());

    let mut bad = Client::builder(fake.origin(), Credentials::new("operator", "wrong-pass"))
        .allow_basic_auth(true)
        .build()
        .unwrap();
    let bad_err = bad.system_info().unwrap_err();
    assert_eq!(bad_err.kind(), Kind::Authentication);
    assert!(!bad_err.to_string().contains("wrong-pass"));
}

#[test]
fn rejects_hostile_redirect_lockout_and_http_200_vendor_errors() {
    let redirected = FakeDahua::builder()
        .redirect_to("http://127.0.0.1:9/steal")
        .start()
        .unwrap();
    let mut c = Client::new(redirected.origin(), Credentials::new("test", "test")).unwrap();
    let err = c.system_info().unwrap_err();
    assert_eq!(err.kind(), Kind::Protocol);
    assert_eq!(err.http_status(), Some(302));

    let locked = FakeDahua::builder()
        .credentials("operator", "good")
        .lockout_after(2)
        .start()
        .unwrap();
    let mut wrong = Client::new(locked.origin(), Credentials::new("operator", "bad")).unwrap();
    assert_eq!(
        wrong.system_info().unwrap_err().kind(),
        Kind::Authentication
    );
    assert_eq!(wrong.system_info().unwrap_err().kind(), Kind::RateLimited);
    let mut right = Client::new(locked.origin(), Credentials::new("operator", "good")).unwrap();
    let err = right.system_info().unwrap_err();
    assert_eq!(err.kind(), Kind::RateLimited);
    assert_eq!(err.http_status(), Some(429));

    let vendor_err = FakeDahua::builder()
        .credentials("operator", "test-only-secret")
        .endpoint_reply("/cgi-bin/encode.cgi", Reply::vendor_error("Bad Request!"))
        .start()
        .unwrap();
    let mut vc = client(&vendor_err);
    let err = vc.encode_caps(Some(ch1())).unwrap_err();
    assert_eq!(err.kind(), Kind::InvalidInput);
}

#[test]
fn ptz_nvr_channels_and_capability_degradation() {
    let ptz_fake = FakeDahua::builder()
        .profile(DeviceProfile::ptz())
        .credentials("operator", "test-only-secret")
        .start()
        .unwrap();
    let mut c = client(&ptz_fake);
    let caps = c.ptz_capabilities(ch1()).unwrap();
    assert!(caps.supports_presets);
    let presets = c.ptz_presets(ch1()).unwrap();
    assert_eq!(presets.len(), 2);
    c.ptz_start(ch1(), PtzCode::Right, 0, 5, 0).unwrap();
    c.ptz_stop(ch1(), PtzCode::Right).unwrap();
    c.ptz_goto_preset(ch1(), 2).unwrap();
    let cmds = ptz_fake.ptz_commands();
    assert_eq!(cmds.len(), 3);
    assert_eq!(cmds[0].action, "start");
    assert_eq!(cmds[1].action, "stop");
    assert_eq!(cmds[2].code, "GotoPreset");

    let nvr_fake = FakeDahua::builder()
        .profile(DeviceProfile::nvr(4))
        .credentials("operator", "test-only-secret")
        .endpoint_reply(
            "/cgi-bin/devAudioOutput.cgi",
            Reply::http(404, "text/plain", "Not Found"),
        )
        .start()
        .unwrap();
    let mut nc = client(&nvr_fake);
    let encode = nc.encode_config().unwrap();
    assert!(encode.channel(Channel::new(2).unwrap()).is_some());
    assert_eq!(nc.audio_output_caps().unwrap_err().kind(), Kind::NotFound);
    assert!(
        !nc.ptz_capabilities(Channel::new(2).unwrap())
            .unwrap()
            .supports_presets
    );
}

#[test]
fn event_stream_handles_dahua_multipart_quirks_and_cancellation() {
    let script = EventScript::new()
        .boundary("dahua_boundary", true)
        .part(EventPart::video_motion(1, true).omit_header_blank_line(true))
        .inject_http_11_ok()
        .part(EventPart::smart_motion_human(1, true))
        .part(EventPart::new("CustomVendorCode", "Pulse", 1, None))
        .fragmented(3)
        .unwrap()
        .hold_open(true);

    let cancelled = Arc::new(AtomicBool::new(false));
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::nvr(2))
        .credentials("operator", "test-only-secret")
        .event_scripts([script])
        .start()
        .unwrap();

    let mut c = Client::builder(fake.origin(), creds())
        .idle_timeout(Duration::from_secs(3))
        .cancelled({
            let flag = Arc::clone(&cancelled);
            move || flag.load(Ordering::Acquire)
        })
        .build()
        .unwrap();

    let mut stream = c.event_stream().unwrap();
    let ev1 = stream.next_event().unwrap().unwrap();
    assert_eq!(ev1.code, EventCode::VideoMotion);
    assert_eq!(ev1.channel(), Some(Channel::new(2).unwrap()));

    let ev2 = stream.next_event().unwrap().unwrap();
    assert_eq!(ev2.code, EventCode::SmartMotionHuman);

    let ev3 = stream.next_event().unwrap().unwrap();
    assert_eq!(ev3.code, EventCode::Other("CustomVendorCode".to_owned()));

    cancelled.store(true, Ordering::Release);
    let err = stream.next_event().unwrap_err();
    assert_eq!(err.kind(), Kind::Cancelled);
}

#[test]
fn talkback_speaker_streams_g711_and_closes_cleanly_and_vto_opens_door() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::vto())
        .credentials("operator", "test-only-secret")
        .start()
        .unwrap();

    let mut c = client(&fake);
    let audio_caps = c.audio_output_caps().unwrap();
    let encode = c.encode_config().unwrap();
    let selection = negotiate_talkback(&audio_caps, Some(&encode), ch1()).unwrap();
    assert_eq!(selection.codec, G711Codec::Pcma);
    assert_eq!(selection.sample_rate_hz, 8_000);

    let mut speaker = c.open_speaker(selection, Duration::from_secs(5)).unwrap();
    let frame = [0x55_u8; 160];
    speaker.send(&frame).unwrap();
    speaker.close().unwrap();

    for _ in 0..50 {
        if fake.audio_upload_closed_count() > 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(fake.audio_upload_closed_count(), 1);
    let uploads = fake.audio_uploads();
    assert_eq!(uploads.len(), 1);
    assert_eq!(uploads[0].bytes, frame);
    assert!(uploads[0].cleanly_closed);

    c.vto_open_door(ch1()).unwrap();
    assert_eq!(fake.door_open_count(), 1);
}

#[test]
fn open_speaker_handles_long_digest_headers_and_finish_stream_succeeds_after_cancellation() {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let long_nonce = "n".repeat(900);
    let long_opaque = "o".repeat(900);
    let www_auth = format!(
        "Digest realm=\"Login to IPC\", qop=\"auth\", nonce=\"{long_nonce}\", opaque=\"{long_opaque}\""
    );

    let server = std::thread::spawn(move || {
        // 1. Probe: 401 Digest challenge with long nonce + opaque
        let (mut s1, _) = listener.accept().unwrap();
        let mut buf = [0_u8; 4096];
        let _ = s1.read(&mut buf).unwrap();
        write!(
            s1,
            "HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: {www_auth}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        drop(s1);

        // 2. Authenticated probe retry: 200 OK getCollect
        let (mut s2, _) = listener.accept().unwrap();
        let _ = s2.read(&mut buf).unwrap();
        let body = "collect=1\r\ntable.AudioOutput[0].Support=true\r\ntable.AudioOutput[0].Compression=G.711A\r\ntable.AudioOutput[0].Frequency=8000\r\n";
        write!(
            s2,
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .unwrap();
        drop(s2);

        // 3. Long postAudio request head + chunked frame + close terminator under cancellation
        let (mut s3, _) = listener.accept().unwrap();
        s3.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut captured = Vec::new();
        let mut tmp = [0_u8; 4096];
        while !captured.ends_with(b"0\r\n\r\n") {
            match s3.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => captured.extend_from_slice(&tmp[..n]),
                Err(err) => panic!("expected clean chunked close terminator, got {err}"),
            }
        }
        s3.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nOK\r\n")
            .unwrap();
        String::from_utf8(captured).unwrap()
    });

    let cancelled = Arc::new(AtomicBool::new(false));
    let mut c = Client::builder(format!("http://{addr}"), creds())
        .cancelled({
            let flag = Arc::clone(&cancelled);
            move || flag.load(Ordering::Acquire)
        })
        .build()
        .unwrap();
    let audio_caps = c.audio_output_caps().unwrap();
    let selection = negotiate_talkback(&audio_caps, None, ch1()).unwrap();
    let mut speaker = c.open_speaker(selection, Duration::from_secs(10)).unwrap();
    speaker.send(&[0x55_u8; 160]).unwrap();
    cancelled.store(true, Ordering::Release);
    speaker.close().unwrap();

    let captured = server.join().unwrap();
    let header_end = captured.find("\r\n\r\n").unwrap() + 4;
    assert!(
        header_end > 1664,
        "expected Authorization header test to exceed old 1664-byte assert, got {header_end}"
    );
    assert!(captured.ends_with("0\r\n\r\n"));
}
