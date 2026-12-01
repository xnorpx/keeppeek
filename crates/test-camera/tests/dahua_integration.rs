use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpStream};
use std::path::Path;

use test_camera::dahua::{DeviceProfile, FakeDahua};
use test_camera::{ConnectionInfo, TestCameraBuilder};

fn fixture_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("testdata")
        .join("cc-4k-640x360-h265.mp4")
}

fn onvif_get_device_info(connection: &ConnectionInfo) -> String {
    let address = SocketAddr::new(IpAddr::V4(connection.ip()), connection.onvif_port());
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

#[test]
fn rtsp_camera_with_dahua_http_exposes_cgi_and_profile_onvif_identity() {
    let mp4 = fixture_path();
    let camera = TestCameraBuilder::rtsp(&mp4, &mp4)
        .credentials("admin", "pass123")
        .dahua_http(DeviceProfile::ipc_t54ir_ze_s3())
        .start()
        .unwrap();

    let conn = camera.connection();
    let http_port = conn.http_port().expect("dahua_http sets http_port");
    let dahua = camera
        .dahua_http()
        .expect("dahua_http accessor returns FakeDahua");
    assert_eq!(dahua.address().port(), http_port);
    assert!(
        conn.toml_entry("empiretech")
            .contains(&format!("http_port = {http_port}"))
    );

    let onvif_info = onvif_get_device_info(conn);
    assert!(onvif_info.contains("<tds:Manufacturer>General</tds:Manufacturer>"));
    assert!(onvif_info.contains("<tds:Model>IPC-T54IR-ZE-S3</tds:Model>"));
    assert!(onvif_info.contains("<tds:FirmwareVersion>3.142.15OG001.0.R</tds:FirmwareVersion>"));

    // Verify the attached FakeDahua enforces the configured credentials.
    let mut tcp = TcpStream::connect(dahua.address()).unwrap();
    tcp.write_all(b"GET /cgi-bin/magicBox.cgi?action=getSystemInfo HTTP/1.1\r\nHost: dahua\r\nConnection: close\r\n\r\n").unwrap();
    let mut resp = String::new();
    tcp.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 401 Unauthorized"));
    assert_eq!(dahua.requests().len(), 1);
}

#[test]
fn explicit_onvif_identity_overrides_default_and_dahua_builder_works() {
    let mp4 = fixture_path();
    let camera = TestCameraBuilder::rtsp(&mp4, &mp4)
        .dahua_http(
            FakeDahua::builder()
                .profile(DeviceProfile::ptz())
                .digest(false),
        )
        .onvif_identity("EmpireTech", "IPC-Custom", "9.9.9", "SER-999")
        .start()
        .unwrap();

    let onvif_info = onvif_get_device_info(camera.connection());
    assert!(onvif_info.contains("<tds:Manufacturer>EmpireTech</tds:Manufacturer>"));
    assert!(onvif_info.contains("<tds:Model>IPC-Custom</tds:Model>"));
    assert!(onvif_info.contains("<tds:FirmwareVersion>9.9.9</tds:FirmwareVersion>"));
    assert!(onvif_info.contains("<tds:SerialNumber>SER-999</tds:SerialNumber>"));

    let dahua = camera.dahua_http().unwrap();
    let mut tcp = TcpStream::connect(dahua.address()).unwrap();
    tcp.write_all(b"GET /cgi-bin/ptz.cgi?action=getPresets&channel=1 HTTP/1.1\r\nHost: dahua\r\nConnection: close\r\n\r\n").unwrap();
    let mut resp = String::new();
    tcp.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 200 OK"));
    assert!(resp.contains("presets[0].Name=Home"));
}

#[test]
fn reo_proto_rejects_dahua_http() {
    let mp4 = fixture_path();
    let err = TestCameraBuilder::reo_proto(&mp4, &mp4)
        .isolated_reo_ports()
        .dahua_http(DeviceProfile::ipc())
        .start()
        .err()
        .expect("reo_proto must reject dahua_http");
    assert!(err.to_string().contains("RTSP"));
}
