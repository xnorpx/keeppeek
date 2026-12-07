use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};

use test_camera::TestCameraBuilder;
use test_camera::tapo::{DeviceProfile, TapoCamera};

fn fixture_mp4() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join("cc-4k-640x360-h265.mp4")
}

fn onvif_get_device_info(ip: IpAddr, port: u16) -> String {
    let address = SocketAddr::new(ip, port);
    let mut stream = TcpStream::connect(address).unwrap();
    let body = "<s:Envelope xmlns:s=\"http://www.w3.org/2003/05/soap-envelope\"><s:Body><tds:GetDeviceInformation xmlns:tds=\"http://www.onvif.org/ver10/device/wsdl\"/></s:Body></s:Envelope>";
    let request = format!(
        "POST /onvif/device_service HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Type: application/soap+xml\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

fn rtsp_probe_stream(rtsp_url: &str) -> String {
    let without_scheme = rtsp_url.strip_prefix("rtsp://").unwrap();
    let (addr, path) = without_scheme.split_once('/').unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let describe = format!(
        "DESCRIBE rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    );
    stream.write_all(describe.as_bytes()).unwrap();
    let desc_resp = read_rtsp_head(&mut stream);
    assert!(desc_resp.starts_with("RTSP/1.0 200 OK"), "{desc_resp}");

    let setup = format!(
        "SETUP rtsp://{addr}/{path}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    );
    stream.write_all(setup.as_bytes()).unwrap();
    let setup_resp = read_rtsp_head(&mut stream);
    assert!(setup_resp.starts_with("RTSP/1.0 200 OK"), "{setup_resp}");
    let session = setup_resp
        .lines()
        .find_map(|l| l.strip_prefix("Session: "))
        .unwrap_or("fake-session")
        .split(';')
        .next()
        .unwrap()
        .trim();

    let play =
        format!("PLAY rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 3\r\nSession: {session}\r\n\r\n");
    stream.write_all(play.as_bytes()).unwrap();
    read_rtsp_head(&mut stream)
}

fn read_rtsp_head(stream: &mut TcpStream) -> String {
    read_rtsp_head_and_body(stream).0
}

fn read_rtsp_head_and_body(stream: &mut TcpStream) -> (String, String) {
    let mut buf = Vec::new();
    let mut byte = [0_u8; 1];
    while !buf.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).unwrap();
        buf.push(byte[0]);
    }
    let head = String::from_utf8_lossy(&buf).into_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    let mut body_bytes = vec![0_u8; content_len];
    if content_len > 0 {
        stream.read_exact(&mut body_bytes).unwrap();
    }
    (head, String::from_utf8_lossy(&body_bytes).into_owned())
}

#[test]
fn tapo_dual_lens_facade_exposes_onvif_and_rtsp_streams_1_2_6_7() {
    let mp4 = fixture_mp4();
    let cam = TapoCamera::with_rtsp(DeviceProfile::dual_lens(), &mp4, &mp4)
        .credentials("Admin1", "tapo-dual-pass")
        .start()
        .unwrap();

    let onvif_port = cam.onvif_port().expect("dual-lens facade exposes ONVIF");
    let info = onvif_get_device_info(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), onvif_port);
    assert!(info.contains("<tds:Manufacturer>TP-Link</tds:Manufacturer>"));
    assert!(info.contains("<tds:Model>Tapo C246D</tds:Model>"));

    for path in ["stream1", "stream2", "stream6", "stream7"] {
        let url = cam.rtsp_url(path).expect("stream path must exist");
        let play = rtsp_probe_stream(&url);
        assert!(
            play.starts_with("RTSP/1.0 200 OK"),
            "failed on {path}: {play}"
        );
    }
    assert!(cam.rtsp_url("stream3").is_none());
    assert_eq!(cam.fake().tls_cert().sha256_hex.len(), 64);
}

#[test]
fn tapo_battery_facade_has_no_rtsp_or_onvif() {
    let cam = TapoCamera::builder(DeviceProfile::battery())
        .credentials("Admin1", "bat-pass")
        .start()
        .unwrap();
    assert!(cam.onvif_port().is_none());
    assert!(cam.rtsp_url("stream1").is_none());
    assert!(cam.fake().media_address().port() > 0);
}

#[test]
fn test_camera_builder_attaches_tapo_server_and_onvif_identity() {
    let mp4 = fixture_mp4();
    let cam = TestCameraBuilder::rtsp(&mp4, &mp4)
        .credentials("Admin1", "tapo-pass")
        .tapo(DeviceProfile::ptz())
        .start()
        .unwrap();

    let conn = cam.connection();
    let tapo = cam.tapo().expect("attached FakeTapo server");
    assert_eq!(conn.http_port(), Some(tapo.control_address().port()));
    let info = onvif_get_device_info(IpAddr::V4(conn.ip()), conn.onvif_port());
    assert!(info.contains("<tds:Manufacturer>TP-Link</tds:Manufacturer>"));
    assert!(info.contains("<tds:Model>Tapo C520WS</tds:Model>"));
}

#[test]
fn tapo_facade_supports_quirky_tplink_mixed_case_sdp_opt_in() {
    let mp4 = fixture_mp4();
    let cam = TapoCamera::with_rtsp(DeviceProfile::direct_fixed(), &mp4, &mp4)
        .quirky_tplink_sdp(true)
        .start()
        .unwrap();
    let rtsp_url = cam.rtsp_url("stream1").unwrap();
    let without_scheme = rtsp_url.strip_prefix("rtsp://").unwrap();
    let (addr, path) = without_scheme.split_once('/').unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(2)))
        .unwrap();
    let describe = format!(
        "DESCRIBE rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
    );
    stream.write_all(describe.as_bytes()).unwrap();
    let (head, sdp_body) = read_rtsp_head_and_body(&mut stream);
    assert!(head.starts_with("RTSP/1.0 200 OK"));
    assert!(sdp_body.contains("o=- 14665860 31787219 1 IN IP4 127.0.0.1"));
    assert!(sdp_body.contains("s=Session streamed by \"TP-Link RTSP Server\""));
    let setup = format!(
        "SETUP rtsp://{addr}/{path}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
    );
    stream.write_all(setup.as_bytes()).unwrap();
    let setup_resp = read_rtsp_head(&mut stream);
    assert!(setup_resp.starts_with("RTSP/1.0 200 OK"));
    let play =
        format!("PLAY rtsp://{addr}/{path} RTSP/1.0\r\nCSeq: 3\r\nSession: fake-session\r\n\r\n");
    stream.write_all(play.as_bytes()).unwrap();
    assert!(read_rtsp_head(&mut stream).starts_with("RTSP/1.0 200 OK"));
}
