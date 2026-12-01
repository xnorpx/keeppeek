use std::io::Cursor;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;

use dahua::blocking::Client;
use dahua::{Channel, Credentials};
use keeppeek::cameras::CameraConfig;
use keeppeek::cameras::dahua::is_dahua_identity;

fn selected_camera() -> anyhow::Result<Option<CameraConfig>> {
    let hw_ip = std::env::var("KEEPPEEK_DAHUA_HW_IP")
        .ok()
        .map(|raw| raw.trim().parse::<IpAddr>())
        .transpose()?;
    let (_cfg, path) = keeppeek::config::load()?;
    let cameras = keeppeek::config::load_cameras(&path)?;
    for camera in cameras.into_values().flatten() {
        if camera.username.is_empty() {
            continue;
        }
        if let Some(target_ip) = hw_ip {
            if camera.ip == target_ip {
                return Ok(Some(camera));
            }
            continue;
        }
        let is_dahua = camera
            .manufacturer_override()
            .is_some_and(is_dahua_identity)
            || [
                camera.main_rtsp_url.as_deref(),
                camera.sub_rtsp_url.as_deref(),
            ]
            .into_iter()
            .flatten()
            .any(|uri| ::dahua::parse_rtsp_channel(uri).is_some());
        if is_dahua {
            return Ok(Some(camera));
        }
    }
    Ok(None)
}

#[test]
#[ignore = "opt-in read-only hardware test; set KEEPPEEK_DAHUA_HW_TEST=1"]
fn read_only_hardware_probe_verifies_dahua_cgi_endpoints() {
    if std::env::var("KEEPPEEK_DAHUA_HW_TEST").as_deref() != Ok("1") {
        return;
    }

    let camera = selected_camera()
        .expect("loading camera configuration must succeed")
        .expect("a configured Dahua camera or KEEPPEEK_DAHUA_HW_IP match is required");
    let port = camera.http_port.unwrap_or(80);
    let origin = format!("http://{}", SocketAddr::new(camera.ip, port));
    let channel = [
        camera.main_rtsp_url.as_deref(),
        camera.sub_rtsp_url.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find_map(::dahua::parse_rtsp_channel)
    .unwrap_or_else(|| Channel::new(1).expect("channel 1 is nonzero"));

    let mut client = Client::builder(
        &origin,
        Credentials::new(camera.username.clone(), camera.password.clone()),
    )
    .build()
    .expect("Dahua hardware client must build");

    let system_info = client
        .system_info()
        .expect("system_info probe must succeed");
    let encode_config = client
        .encode_config()
        .expect("encode_config probe must succeed");
    let encode_caps = client.encode_caps(Some(channel)).ok();
    let audio_output = client.audio_output_caps().ok();
    let motion_detect = client.motion_detect_config().ok();
    let video_color = client.video_color_config().ok();
    let ptz_caps = client.ptz_capabilities(channel).ok();

    let snapshot = client.snapshot(channel).expect("snapshot must succeed");
    let decoded = image::ImageReader::with_format(Cursor::new(&snapshot), image::ImageFormat::Jpeg)
        .decode()
        .expect("hardware snapshot must be a valid JPEG");
    assert!(decoded.width() > 0 && decoded.height() > 0);

    let mut stream = client
        .event_stream_with_lifetime(Duration::from_secs(5))
        .expect("event stream attach must succeed");
    let mut part_count = 0usize;
    while let Ok(Some(_part)) = stream.next_part() {
        part_count = part_count.saturating_add(1);
    }

    eprintln!(
        "dahua_hardware summary: ip={} model={:?} firmware={:?} channels={} encode_caps={} audio_output_supported={:?} motion_channels={} video_color_channels={} ptz_supported={:?} snapshot={}x{} event_parts={}",
        camera.ip,
        system_info.device_type,
        system_info.software_version,
        encode_config.channels.len(),
        encode_caps.is_some(),
        audio_output.as_ref().map(|caps| caps.supported),
        motion_detect.as_ref().map_or(0, |cfg| cfg.channels.len()),
        video_color.as_ref().map_or(0, |cfg| cfg.channels.len()),
        ptz_caps.as_ref().map(|caps| caps.supported),
        decoded.width(),
        decoded.height(),
        part_count,
    );
}
