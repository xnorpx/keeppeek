use dahua::audio::G711Codec;
use dahua::{Channel, Credentials, Kind, PtzCode, Request, Session, parse_rtsp_channel};

#[test]
fn channel_and_rtsp_channel_parsing_handle_valid_and_invalid_inputs() {
    assert_eq!(Channel::new(0).unwrap_err().kind(), Kind::InvalidInput);
    assert_eq!(
        Channel::from_zero_based(u32::MAX).unwrap_err().kind(),
        Kind::InvalidInput
    );
    let ch = Channel::from_zero_based(0).unwrap();
    assert_eq!(ch.one_based(), 1);
    assert_eq!(ch.zero_based_index(), 0);

    assert_eq!(
        parse_rtsp_channel("rtsp://192.168.1.50:554/cam/realmonitor?channel=2&subtype=1"),
        Some(Channel::new(2).unwrap())
    );
    assert_eq!(
        parse_rtsp_channel("/cam/realmonitor?subtype=0&channel=3"),
        Some(Channel::new(3).unwrap())
    );
    assert_eq!(
        parse_rtsp_channel("rtsp://192.168.1.50/cam/realmonitor?channel=0&subtype=0"),
        None
    );
    assert_eq!(
        parse_rtsp_channel("rtsp://192.168.1.50/cam/realmonitor?channel=1&channel=2"),
        None
    );
    assert_eq!(
        parse_rtsp_channel("rtsp://192.168.1.50/ISAPI/Streaming/channels/101"),
        None
    );
}

#[test]
fn request_validation_and_typed_builders_enforce_cgi_bin_boundaries() {
    assert_eq!(
        Request::get("/ISAPI/System/deviceInfo").unwrap_err().kind(),
        Kind::InvalidInput
    );
    assert_eq!(
        Request::get("/cgi-bin/../etc/passwd").unwrap_err().kind(),
        Kind::InvalidInput
    );
    assert_eq!(
        Request::get("/cgi-bin/magicBox.cgi?action=getSystemInfo#frag")
            .unwrap_err()
            .kind(),
        Kind::InvalidInput
    );
    assert_eq!(
        Request::get(format!("/cgi-bin/{}", "a".repeat(4100)))
            .unwrap_err()
            .kind(),
        Kind::ResponseTooLarge
    );

    let ch = Channel::new(1).unwrap();
    assert_eq!(
        Request::get_system_info().unwrap().resource(),
        "/cgi-bin/magicBox.cgi?action=getSystemInfo"
    );
    assert_eq!(
        Request::get_software_version().unwrap().resource(),
        "/cgi-bin/magicBox.cgi?action=getSoftwareVersion"
    );
    assert_eq!(
        Request::get_encode_config().unwrap().resource(),
        "/cgi-bin/configManager.cgi?action=getConfig&name=Encode"
    );
    assert_eq!(
        Request::get_encode_caps(Some(ch)).unwrap().resource(),
        "/cgi-bin/encode.cgi?action=getConfigCaps&channel=0"
    );
    assert_eq!(
        Request::set_motion_detect_enable(ch, true)
            .unwrap()
            .resource(),
        "/cgi-bin/configManager.cgi?action=setConfig&MotionDetect[0].Enable=true"
    );
    assert_eq!(
        Request::snapshot(ch).unwrap().resource(),
        "/cgi-bin/snapshot.cgi?channel=1"
    );
    assert_eq!(
        Request::event_attach().unwrap().resource(),
        "/cgi-bin/eventManager.cgi?action=attach&codes=[All]"
    );
    assert_eq!(
        Request::ptz_start(ch, PtzCode::Up, 0, 4, 0)
            .unwrap()
            .resource(),
        "/cgi-bin/ptz.cgi?action=start&channel=1&code=Up&arg1=0&arg2=4&arg3=0"
    );
    assert_eq!(
        Request::ptz_stop(ch, PtzCode::Up).unwrap().resource(),
        "/cgi-bin/ptz.cgi?action=stop&channel=1&code=Up&arg1=0&arg2=0&arg3=0"
    );
    assert_eq!(
        Request::ptz_goto_preset(ch, 3).unwrap().resource(),
        "/cgi-bin/ptz.cgi?action=start&channel=1&code=GotoPreset&arg1=0&arg2=3&arg3=0"
    );
    assert_eq!(
        Request::ptz_goto_preset(ch, 0).unwrap_err().kind(),
        Kind::InvalidInput
    );
    assert_eq!(
        Request::post_audio(ch, G711Codec::Pcmu, 8000)
            .unwrap()
            .resource(),
        "/cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=1"
    );
    assert_eq!(
        Request::vto_open_door(ch).unwrap().resource(),
        "/cgi-bin/accessControl.cgi?action=openDoor&channel=1"
    );
}

#[test]
fn auth_session_redacts_secrets_and_enforces_basic_policy() {
    let creds = Credentials::new("admin", "supersecret");
    assert!(!format!("{creds:?}").contains("supersecret"));
    assert!(!format!("{creds:?}").contains("admin"));

    let mut session = Session::new(creds).unwrap();
    assert_eq!(
        session
            .handle_challenge("Basic realm=\"Dahua\"")
            .unwrap_err()
            .kind(),
        Kind::Authentication
    );
    let stale = session
        .handle_challenge("Digest realm=\"Login to camera\", qop=\"auth\", nonce=\"abc\", opaque=\"op\", stale=true")
        .expect("digest challenge");
    assert!(stale);
    let req = Request::get_system_info().unwrap();
    let auth = session
        .authorization(&req, "0011223344556677")
        .unwrap()
        .expect("signed");
    assert!(auth.as_str().starts_with("Digest "));
    assert!(!format!("{auth:?}").contains("abc"));
    assert!(!format!("{session:?}").contains("supersecret"));

    let mut basic_session =
        Session::with_basic_auth(Credentials::new("admin", "pw"), true).unwrap();
    assert!(
        !basic_session
            .handle_challenge("Basic realm=\"Dahua\"")
            .unwrap()
    );
    let basic_auth = basic_session
        .authorization(&req, "cnonce")
        .unwrap()
        .unwrap();
    assert_eq!(basic_auth.as_str(), "Basic YWRtaW46cHc=");
}

#[cfg(feature = "ureq")]
#[test]
fn blocking_client_handles_redirects_auth_errors_snapshots_and_cancellation() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;

    use dahua::blocking::Client;
    use dahua::events::EventCode;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        for stream in listener.incoming().take(5) {
            let mut stream = stream.unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]);
            if req.contains("eventManager.cgi") {
                let body = b"--myboundary\r\nContent-Type: text/plain\r\nContent-Length: 39\r\nCode=VideoMotion;action=Start;index=0\r\n\r\n--myboundary--\r\n";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary=\"myboundary\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            } else if req.contains("snapshot.cgi") {
                let mut jpeg = vec![0xff, 0xd8, 0xff, 0xe0];
                jpeg.extend_from_slice(b"JFIF");
                jpeg.extend_from_slice(&[0xff, 0xd9]);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    jpeg.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&jpeg).unwrap();
            } else if req.contains("getSystemInfo") {
                stream
                    .write_all(
                        b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .unwrap();
            } else if req.contains("getPresets") {
                let body = b"Error\r\nUnsupported!\r\n";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            } else {
                stream
                    .write_all(b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .unwrap();
            }
        }
    });

    let origin = format!("http://{addr}");
    let mut client = Client::new(&origin, Credentials::new("admin", "pass")).unwrap();

    let snap = client.snapshot(Channel::new(1).unwrap()).unwrap();
    assert!(snap.starts_with(&[0xff, 0xd8]) && snap.ends_with(&[0xff, 0xd9]));

    let mut events = client.event_stream().unwrap();
    let first = events.next_event().unwrap().expect("one event");
    assert_eq!(first.code, EventCode::VideoMotion);
    assert!(events.next_event().unwrap().is_none());

    assert_eq!(client.system_info().unwrap_err().kind(), Kind::Protocol);
    let caps = client.ptz_capabilities(Channel::new(1).unwrap()).unwrap();
    assert!(!caps.supported);
    assert_eq!(client.reboot().unwrap_err().kind(), Kind::RateLimited);

    let cancelled = Arc::new(AtomicBool::new(true));
    let flag = Arc::clone(&cancelled);
    let mut cancelled_client = Client::builder(&origin, Credentials::new("admin", "pass"))
        .cancelled(move || flag.load(Ordering::Acquire))
        .build()
        .unwrap();
    assert_eq!(
        cancelled_client.reboot().unwrap_err().kind(),
        Kind::Cancelled
    );

    handle.join().unwrap();
}
