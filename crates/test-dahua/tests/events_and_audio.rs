use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use test_dahua::{DeviceProfile, EventPart, EventScript, FakeDahua};

fn read_http_stream(addr: std::net::SocketAddr, target: &str) -> String {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let req = format!("GET {target} HTTP/1.1\r\nHost: dahua\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn event_stream_supports_quoted_boundary_fragmentation_and_quirks() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::ipc())
        .digest(false)
        .start()
        .unwrap();

    let script = EventScript::new()
        .boundary("quirk_boundary", true)
        .part(EventPart::video_motion(0, true))
        .inject_http_10_ok()
        .part(EventPart::smart_motion_human(0, true).omit_header_blank_line(true))
        .inject_http_11_ok()
        .part(EventPart::new(
            "VendorCustomEvent",
            "Pulse",
            0,
            Some("{\"Extra\":1}".to_owned()),
        ))
        .close_with_boundary(true)
        .fragmented(3)
        .unwrap();

    fake.push_event_script(script).unwrap();

    let raw = read_http_stream(
        fake.address(),
        "/cgi-bin/eventManager.cgi?action=attach&codes=[All]",
    );
    assert!(raw.contains("Content-Type: multipart/x-mixed-replace; boundary=\"quirk_boundary\""));
    assert!(raw.contains("--quirk_boundary\r\n"));
    assert!(raw.contains("Code=VideoMotion;action=Start;index=0"));
    assert!(raw.contains("HTTP/1.0 200 OK\r\n"));
    assert!(raw.contains("HTTP/1.1 200 OK\r\n"));
    // Missing blank line between Content-Length and Code=.
    assert!(raw.contains("Code=SmartMotionHuman;action=Start;index=0"));
    assert!(!raw.contains("\r\n\r\nCode=SmartMotionHuman;action=Start;index=0"));
    assert!(raw.contains("Code=VendorCustomEvent;action=Pulse;index=0"));
    assert!(raw.contains("--quirk_boundary--\r\n"));
}

#[test]
fn nvr_and_vto_default_event_streams_emit_expected_events_until_drop() {
    let nvr = FakeDahua::builder()
        .profile(DeviceProfile::nvr(2))
        .digest(false)
        .start()
        .unwrap();
    let mut stream = TcpStream::connect(nvr.address()).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream
        .write_all(b"GET /cgi-bin/eventManager.cgi?action=attach&codes=[All] HTTP/1.1\r\nHost: nvr\r\n\r\n")
        .unwrap();
    let mut buf = Vec::new();
    let mut chunk = [0_u8; 512];
    while !String::from_utf8_lossy(&buf).contains("index=1") {
        let n = stream.read(&mut chunk).unwrap();
        assert!(n > 0);
        buf.extend_from_slice(&chunk[..n]);
    }
    let text = String::from_utf8(buf).unwrap();
    assert!(text.contains("Code=VideoMotion;action=Start;index=0"));
    assert!(text.contains("Code=VideoMotion;action=Start;index=1"));
    drop(nvr);

    let vto = FakeDahua::builder()
        .profile(DeviceProfile::vto())
        .digest(false)
        .start()
        .unwrap();
    let mut vto_stream = TcpStream::connect(vto.address()).unwrap();
    vto_stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    vto_stream
        .write_all(b"GET /cgi-bin/eventManager.cgi?action=attach&codes=[All] HTTP/1.1\r\nHost: vto\r\n\r\n")
        .unwrap();
    let mut vto_buf = Vec::new();
    while !String::from_utf8_lossy(&vto_buf).contains("Code=Hangup") {
        let n = vto_stream.read(&mut chunk).unwrap();
        assert!(n > 0);
        vto_buf.extend_from_slice(&chunk[..n]);
    }
    let vto_text = String::from_utf8(vto_buf).unwrap();
    assert!(vto_text.contains("Code=Invite"));
    assert!(vto_text.contains("Code=AccessControl"));
    assert!(vto_text.contains("Code=Hangup"));
    drop(vto);
}

fn wait_for_audio_uploads(fake: &FakeDahua, expected: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let count = fake.audio_uploads().len();
        if count >= expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {expected} audio upload(s), got {count}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn send_clean_audio_post(address: std::net::SocketAddr, request: &[u8]) {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    stream.write_all(request).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 200 OK"));
}

#[test]
fn audio_post_captures_chunked_and_content_length_and_tracks_clean_closure() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::vto())
        .digest(false)
        .start()
        .unwrap();

    // 1. Chunked upload with clean 0\r\n\r\n terminator and socket close.
    send_clean_audio_post(
        fake.address(),
        b"POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=1&codec=G.711A&rate=8000 HTTP/1.1\r\nHost: dahua\r\nContent-Type: Audio/G.711A\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nABCD\r\n3\r\nEFG\r\n0\r\n\r\n",
    );
    wait_for_audio_uploads(&fake, 1);

    // 2. Truncated chunked upload dropped before 0\r\n\r\n (must NOT count as cleanly closed).
    {
        let mut stream = TcpStream::connect(fake.address()).unwrap();
        stream
            .write_all(
                b"POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=1 HTTP/1.1\r\nHost: dahua\r\nContent-Type: Audio/G.711Mu\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nXYZ\r\n",
            )
            .unwrap();
        drop(stream);
    }
    wait_for_audio_uploads(&fake, 2);

    // 3. Explicit Content-Length upload with clean close.
    send_clean_audio_post(
        fake.address(),
        b"POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=1 HTTP/1.1\r\nHost: dahua\r\nContent-Type: Audio/G.711A\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345",
    );
    wait_for_audio_uploads(&fake, 3);

    let uploads = fake.audio_uploads();
    assert_eq!(uploads.len(), 3);
    assert_eq!(fake.audio_upload_closed_count(), 2);

    assert_eq!(uploads[0].channel, 1);
    assert_eq!(uploads[0].codec.as_deref(), Some("G.711A"));
    assert_eq!(uploads[0].rate, Some(8000));
    assert_eq!(uploads[0].bytes, b"ABCDEFG");
    assert!(uploads[0].cleanly_closed);

    assert_eq!(uploads[1].bytes, b"XYZ");
    assert!(!uploads[1].cleanly_closed);

    assert_eq!(uploads[2].bytes, b"12345");
    assert!(uploads[2].cleanly_closed);
}
