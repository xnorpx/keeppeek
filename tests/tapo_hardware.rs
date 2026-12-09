use std::collections::{HashMap, VecDeque};
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use keeppeek::cameras::tapo::is_tapo_identity;
use keeppeek::cameras::{Camera, CameraConfig, OnvifPtzInfo, query_cameras};
use keeppeek::config::{config_path, resolve_secret_references};
use onvif::event::{
    Client as EventClient, Endpoint as EventEndpoint, Operation as EventOperation,
    Pull as EventPull, Request as EventRequest, Subscription as EventSubscription,
};
use onvif::soap::client::{AuthType, ClientBuilder as SoapClientBuilder, Credentials as SoapCreds};
use retina::client::Credentials as RtspCredentials;
use retina::client::core::{
    ClientOptions, ClientState, Command, Event, Input, Output, RtspClient, TcpConnectionId, Time,
};
use retina::codec::{CodecItem, ParametersRef, VideoParametersCodec};
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, ProtocolVersion};
use schema::{onvif as onvif_xsd, ptz as onvif_ptz};
use serde_json::json;
use tapo::blocking::{ControlClient, ControlTransport, RequestIdempotency};
use tapo::credentials::CameraCredentials;
use tapo::error::ErrorKind as TapoErrorKind;
use tapo::tls::{TlsPolicy, build_rustls_client_config, leaf_cert_sha256};
use url::Url;
use zeroize::Zeroizing;

const HW_TEST_ENV: &str = "KEEPPEEK_TAPO_HW_TEST";
const HW_USER_ENV: &str = "KEEPPEEK_TAPO_HW_USER";
const HW_TARGETS_ENV: &str = "KEEPPEEK_TAPO_HW_TARGETS";
const DEFAULT_CAMERA_USERNAME: &str = "Admin1";
const ONVIF_PORT: u16 = 2020;
const RTSP_PORT: u16 = 554;
const HTTPS_PORT: u16 = 443;
const MEDIA_PORT: u16 = 8800;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const RTSP_DEADLINE: Duration = Duration::from_secs(12);
const PTZ_MOVE_DURATION: Duration = Duration::from_millis(120);
const CHALLENGE_BYTES_MAX: usize = 8 * 1024;
const RTSP_FRAME_ITERATIONS_MAX: usize = 4_096;

#[derive(Clone)]
struct TapoTarget {
    label: String,
    ip: Ipv4Addr,
    expect_ptz: bool,
}

const DEFAULT_LIVE_TARGETS: [(&str, Ipv4Addr, bool); 3] = [
    ("C121", Ipv4Addr::new(192, 168, 6, 110), false),
    ("C225", Ipv4Addr::new(192, 168, 6, 144), true),
    ("C200", Ipv4Addr::new(192, 168, 6, 164), true),
];

fn camera_username() -> String {
    std::env::var(HW_USER_ENV)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CAMERA_USERNAME.to_owned())
}

fn live_targets() -> Vec<TapoTarget> {
    if let Ok(raw) = std::env::var(HW_TARGETS_ENV) {
        let parsed: Vec<TapoTarget> = raw
            .split(',')
            .filter_map(|item| {
                let item = item.trim();
                if item.is_empty() {
                    return None;
                }
                let (label, rest) = item.split_once('=')?;
                let (ip_str, expect_ptz) = match rest.split_once(':') {
                    Some((ip_part, ptz_flag)) => (ip_part.trim(), ptz_flag.trim() == "ptz"),
                    None => (rest.trim(), false),
                };
                Some(TapoTarget {
                    label: label.trim().to_owned(),
                    ip: ip_str
                        .parse()
                        .expect("valid IPv4 in KEEPPEEK_TAPO_HW_TARGETS"),
                    expect_ptz,
                })
            })
            .collect();
        assert!(
            !parsed.is_empty(),
            "{HW_TARGETS_ENV} must specify at least one label=ip[:ptz] entry"
        );
        return parsed;
    }
    DEFAULT_LIVE_TARGETS
        .iter()
        .map(|&(label, ip, expect_ptz)| TapoTarget {
            label: label.to_owned(),
            ip,
            expect_ptz,
        })
        .collect()
}

fn hw_test_enabled() -> bool {
    std::env::var(HW_TEST_ENV).as_deref() == Ok("1")
}

fn load_camera_password() -> Zeroizing<String> {
    let resolved = resolve_secret_references(&config_path(), "{secret:CAMERA_PASSWORD}")
        .expect("CAMERA_PASSWORD must resolve from %APPDATA%\\keeppeek\\secrets.toml");
    let password = Zeroizing::new(resolved);
    assert!(
        !password.is_empty() && password.as_str() != "{secret:CAMERA_PASSWORD}",
        "CAMERA_PASSWORD must be populated in secrets.toml"
    );
    password
}

fn build_camera_config(target: &TapoTarget, password: &str) -> CameraConfig {
    let toml_text = format!(
        "ip = \"{}\"\nname = \"tapo-hw-{}\"\nonvif_port = {ONVIF_PORT}\n",
        target.ip, target.label
    );
    let mut cfg: CameraConfig = toml::from_str(&toml_text).expect("valid camera config");
    cfg.username = camera_username();
    cfg.password = password.to_owned();
    cfg
}

fn query_live_camera(target: &TapoTarget, password: &str) -> Camera {
    let cfg = build_camera_config(target, password);
    let configs = HashMap::from([("tapo_hw".to_owned(), vec![cfg])]);
    let mut queried = query_cameras(&configs);
    queried
        .remove(&IpAddr::V4(target.ip))
        .unwrap_or_else(|| panic!("ONVIF query failed for {} ({})", target.label, target.ip))
}

fn mask_identifier(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= 4 {
        return "****".to_owned();
    }
    let tail = &trimmed[trimmed.len() - 4..];
    format!("****{tail}")
}

fn rtsp_now() -> Time {
    Time {
        monotonic: Instant::now(),
        wall: SystemTime::now(),
    }
}

struct RtspTrackSummary {
    video_idx: usize,
    audio_idx: usize,
    video_codec: String,
    width: u32,
    height: u32,
    declared_fps: Option<f64>,
    audio_encoding: String,
    audio_rate_hz: u32,
}

struct RtspMediaSummary {
    tracks: RtspTrackSummary,
    video_frames: u32,
    audio_frames: u32,
    keyframe_seen: bool,
}

struct RtspDriver {
    client: RtspClient,
    tcp: Option<(TcpConnectionId, TcpStream)>,
    items: VecDeque<CodecItem>,
    sdp_checked: bool,
    deadline: Option<Instant>,
    op_deadline: Instant,
}

impl RtspDriver {
    fn new(credentials: RtspCredentials, op_deadline: Instant) -> Self {
        Self {
            client: RtspClient::new(ClientOptions {
                credentials: Some(credentials),
                ..ClientOptions::default()
            }),
            tcp: None,
            items: VecDeque::new(),
            sdp_checked: false,
            deadline: None,
            op_deadline,
        }
    }

    fn apply(&mut self, input: Input<'_>) -> anyhow::Result<()> {
        self.client.handle_input(input)?;
        self.drain_outputs()
    }

    fn drain_outputs(&mut self) -> anyhow::Result<()> {
        loop {
            match self.client.poll_output() {
                Output::OpenTcp { connection, target } => {
                    let addr = SocketAddr::new(target.host.parse()?, target.port);
                    let stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
                    stream.set_nodelay(true)?;
                    self.tcp = Some((connection, stream));
                    self.client.handle_input(Input::TcpConnected {
                        time: rtsp_now(),
                        connection,
                    })?;
                }
                Output::TcpTransmit { connection, data } => {
                    if let Some((id, stream)) = self.tcp.as_mut()
                        && *id == connection
                    {
                        stream.write_all(&data)?;
                        stream.flush()?;
                    }
                    self.client.handle_input(Input::TcpWriteCompleted {
                        time: rtsp_now(),
                        connection,
                    })?;
                }
                Output::CloseTcp { connection } => {
                    if self.tcp.as_ref().is_some_and(|(id, _)| *id == connection) {
                        self.tcp = None;
                    }
                }
                Output::Event(event) => self.handle_event(event)?,
                Output::Timeout(deadline) => {
                    self.deadline = deadline;
                    return Ok(());
                }
                _ => anyhow::bail!("unexpected RTSP client output"),
            }
        }
    }

    fn handle_event(&mut self, event: Event) -> anyhow::Result<()> {
        match event {
            Event::DescribeResponse { response, body, .. } => {
                if response.status_code.is_success() {
                    let sdp = std::str::from_utf8(&body)?;
                    assert!(
                        sdp.contains("TP-Link RTSP Server"),
                        "expected mixed-case Tapo SDP banner"
                    );
                    self.sdp_checked = true;
                }
            }
            Event::CodecItem(item) => self.items.push_back(item),
            Event::TcpConnectFailed { error, .. } => {
                anyhow::bail!("RTSP TCP connect failed: {error}");
            }
            Event::TcpClosed { .. } => anyhow::bail!("RTSP TCP connection closed"),
            Event::RequestTimedOut { cseq, .. } => {
                anyhow::bail!("RTSP request CSeq {cseq} timed out");
            }
            _ => {}
        }
        Ok(())
    }

    fn poll_socket(&mut self) -> anyhow::Result<()> {
        if Instant::now() >= self.op_deadline {
            anyhow::bail!("RTSP operation exceeded deadline");
        }
        if self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.client
                .handle_input(Input::Timeout { time: rtsp_now() })?;
            return self.drain_outputs();
        }
        let Some((conn_id, stream)) = self.tcp.as_mut() else {
            return Ok(());
        };
        stream.set_read_timeout(Some(Duration::from_millis(200)))?;
        let mut buf = [0_u8; 64 * 1024];
        match stream.read(&mut buf) {
            Ok(0) => anyhow::bail!("RTSP socket EOF"),
            Ok(n) => {
                let id = *conn_id;
                self.client.handle_input(Input::TcpData {
                    time: rtsp_now(),
                    connection: id,
                    data: &buf[..n],
                })?;
                self.drain_outputs()
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) =>
            {
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }

    fn wait_state(&mut self, expected: ClientState) -> anyhow::Result<()> {
        for _ in 0..RTSP_FRAME_ITERATIONS_MAX {
            match self.client.state() {
                state if state == expected => return Ok(()),
                state @ (ClientState::Failed | ClientState::Closed) => {
                    anyhow::bail!("RTSP entered {state:?} while waiting for {expected:?}");
                }
                _ => self.poll_socket()?,
            }
        }
        anyhow::bail!("RTSP exceeded iteration bound waiting for {expected:?}")
    }

    fn next_item(&mut self) -> anyhow::Result<CodecItem> {
        for _ in 0..RTSP_FRAME_ITERATIONS_MAX {
            if let Some(item) = self.items.pop_front() {
                return Ok(item);
            }
            self.poll_socket()?;
        }
        anyhow::bail!("RTSP exceeded iteration bound waiting for media item")
    }
}

fn describe_video_and_audio(
    streams: &[retina::client::Stream],
) -> anyhow::Result<RtspTrackSummary> {
    let mut video_info = None;
    let mut audio_info = None;
    for (idx, stream) in streams.iter().enumerate() {
        match stream.parameters() {
            Some(ParametersRef::Video(v)) if video_info.is_none() => {
                let codec = match v.codec_params() {
                    VideoParametersCodec::H264 { .. } => "h264",
                    VideoParametersCodec::H265 { .. } => "h265",
                    VideoParametersCodec::Jpeg => "jpeg",
                    _ => "unknown",
                }
                .to_owned();
                let (w, h) = v.pixel_dimensions();
                let fps = v
                    .frame_rate()
                    .filter(|(num, _)| *num > 0)
                    .map(|(num, den)| f64::from(den) / f64::from(num));
                video_info = Some((idx, codec, w, h, fps));
            }
            Some(ParametersRef::Audio(a)) if audio_info.is_none() => {
                audio_info = Some((idx, stream.encoding_name().to_owned(), a.clock_rate()));
            }
            _ => {}
        }
    }
    let (video_idx, video_codec, width, height, declared_fps) =
        video_info.ok_or_else(|| anyhow::anyhow!("RTSP DESCRIBE missing video stream"))?;
    let (audio_idx, audio_encoding, audio_rate_hz) =
        audio_info.ok_or_else(|| anyhow::anyhow!("RTSP DESCRIBE missing audio stream"))?;
    Ok(RtspTrackSummary {
        video_idx,
        audio_idx,
        video_codec,
        width,
        height,
        declared_fps,
        audio_encoding,
        audio_rate_hz,
    })
}

fn open_rtsp_playing(
    target: &TapoTarget,
    path: &str,
    password: &str,
) -> anyhow::Result<(RtspDriver, RtspTrackSummary)> {
    let url = Url::parse(&format!("rtsp://{}:{RTSP_PORT}/{path}", target.ip))?;
    let creds = RtspCredentials {
        username: camera_username(),
        password: password.to_owned(),
    };
    let mut driver = RtspDriver::new(creds, Instant::now() + RTSP_DEADLINE);
    driver.apply(Input::Command {
        time: rtsp_now(),
        command: Command::Describe { url },
    })?;
    driver.wait_state(ClientState::Described)?;
    anyhow::ensure!(
        driver.sdp_checked,
        "missing DescribeResponse SDP validation"
    );
    let streams = driver
        .client
        .streams()
        .ok_or_else(|| anyhow::anyhow!("missing streams after DESCRIBE"))?;
    let tracks = describe_video_and_audio(streams)?;
    driver.apply(Input::Command {
        time: rtsp_now(),
        command: Command::Setup {
            stream: tracks.video_idx,
        },
    })?;
    driver.wait_state(ClientState::Described)?;
    driver.apply(Input::Command {
        time: rtsp_now(),
        command: Command::Setup {
            stream: tracks.audio_idx,
        },
    })?;
    driver.wait_state(ClientState::Described)?;
    driver.apply(Input::Command {
        time: rtsp_now(),
        command: Command::Play,
    })?;
    driver.wait_state(ClientState::Playing)?;
    Ok((driver, tracks))
}

fn verify_rtsp_stream(
    target: &TapoTarget,
    path: &str,
    password: &str,
) -> anyhow::Result<RtspMediaSummary> {
    let (mut driver, tracks) = open_rtsp_playing(target, path, password)?;
    let mut video_frames = 0_u32;
    let mut audio_frames = 0_u32;
    let mut keyframe_seen = false;
    let mut video_bytes = 0_usize;
    let mut audio_bytes = 0_usize;
    for _ in 0..RTSP_FRAME_ITERATIONS_MAX {
        match driver.next_item()? {
            CodecItem::VideoFrame(frame) => {
                video_frames = video_frames.saturating_add(1);
                if frame.is_random_access_point() {
                    keyframe_seen = true;
                }
                video_bytes = video_bytes.saturating_add(frame.into_data().len());
            }
            CodecItem::AudioFrame(frame) => {
                audio_frames = audio_frames.saturating_add(1);
                audio_bytes = audio_bytes.saturating_add(frame.data().len());
            }
            _ => {}
        }
        if video_frames >= 2 && keyframe_seen && audio_frames >= 2 {
            break;
        }
    }
    anyhow::ensure!(
        video_frames >= 2 && keyframe_seen && video_bytes > 0,
        "{} /{path} video failed: frames={video_frames} keyframe={keyframe_seen} bytes={video_bytes}",
        target.label
    );
    anyhow::ensure!(
        audio_frames >= 2 && audio_bytes > 0,
        "{} /{path} audio failed: frames={audio_frames} bytes={audio_bytes}",
        target.label
    );
    Ok(RtspMediaSummary {
        tracks,
        video_frames,
        audio_frames,
        keyframe_seen,
    })
}

fn connect_tls_only(
    ip: Ipv4Addr,
    config: Arc<ClientConfig>,
) -> Result<(Option<ProtocolVersion>, Vec<Vec<u8>>), rustls::Error> {
    let addr = SocketAddr::new(IpAddr::V4(ip), HTTPS_PORT);
    let mut tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)
        .map_err(|err| rustls::Error::General(err.to_string()))?;
    tcp.set_read_timeout(Some(CONNECT_TIMEOUT)).ok();
    tcp.set_write_timeout(Some(CONNECT_TIMEOUT)).ok();
    let server_name = ServerName::try_from(ip.to_string())
        .map_err(|_| rustls::Error::General("invalid IP server name".to_owned()))?;
    let mut conn = ClientConnection::new(config, server_name)?;
    conn.complete_io(&mut tcp).map_err(|err| {
        if let Some(inner) = err
            .get_ref()
            .and_then(|e| e.downcast_ref::<rustls::Error>())
        {
            return inner.clone();
        }
        rustls::Error::General(err.to_string())
    })?;
    let version = conn.protocol_version();
    let certs = conn
        .peer_certificates()
        .map(|slice| slice.iter().map(|c| c.as_ref().to_vec()).collect())
        .unwrap_or_default();
    conn.send_close_notify();
    let _ = conn.complete_io(&mut tcp);
    Ok((version, certs))
}

fn parse_x509_version(cert_der: &[u8]) -> anyhow::Result<u8> {
    let (cert_seq, rest) = read_der_tlv(cert_der, 0x30)?;
    anyhow::ensure!(rest.is_empty(), "trailing bytes after X.509 certificate");
    let (tbs, _) = read_der_tlv(cert_seq, 0x30)?;
    if tbs.first().copied() != Some(0xA0) {
        return Ok(1);
    }
    let (version_tag, _) = read_der_tlv(tbs, 0xA0)?;
    let (version_int, _) = read_der_tlv(version_tag, 0x02)?;
    anyhow::ensure!(version_int.len() == 1, "unexpected X.509 version integer");
    Ok(version_int[0].saturating_add(1))
}

fn read_der_tlv(input: &[u8], expected_tag: u8) -> anyhow::Result<(&[u8], &[u8])> {
    let (&tag, rest) = input
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("empty DER input"))?;
    anyhow::ensure!(
        tag == expected_tag,
        "unexpected DER tag 0x{tag:02x}, expected 0x{expected_tag:02x}"
    );
    let (&len0, after_len0) = rest
        .split_first()
        .ok_or_else(|| anyhow::anyhow!("truncated DER length"))?;
    let (len, body) = if len0 < 0x80 {
        (usize::from(len0), after_len0)
    } else {
        let count = usize::from(len0 & 0x7f);
        anyhow::ensure!((1..=4).contains(&count) && after_len0.len() >= count);
        let (len_bytes, tail) = after_len0.split_at(count);
        let mut acc = 0_usize;
        for &b in len_bytes {
            acc = (acc << 8) | usize::from(b);
        }
        (acc, tail)
    };
    anyhow::ensure!(body.len() >= len, "truncated DER body");
    Ok(body.split_at(len))
}

fn verify_port_8800_digest_challenge(ip: Ipv4Addr) -> anyhow::Result<(String, String, String)> {
    let addr = SocketAddr::new(IpAddr::V4(ip), MEDIA_PORT);
    let mut tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
    tcp.set_read_timeout(Some(CONNECT_TIMEOUT))?;
    tcp.set_write_timeout(Some(CONNECT_TIMEOUT))?;
    let req = format!(
        "POST /stream HTTP/1.0\r\nHost: {ip}:{MEDIA_PORT}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    tcp.write_all(req.as_bytes())?;
    tcp.flush()?;
    let _ = tcp.shutdown(Shutdown::Write);

    let mut head = Vec::with_capacity(1024);
    let mut chunk = [0_u8; 512];
    while head.len() < CHALLENGE_BYTES_MAX {
        let n = tcp.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        let take = n.min(CHALLENGE_BYTES_MAX - head.len());
        head.extend_from_slice(&chunk[..take]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head);
    let status = text.lines().next().unwrap_or_default().trim().to_owned();
    let server = header_value(&text, "server");
    let www_auth = header_value(&text, "www-authenticate");

    anyhow::ensure!(status.starts_with("HTTP/1.0 401"), "status was '{status}'");
    anyhow::ensure!(server.contains("Streamd"), "server was '{server}'");
    anyhow::ensure!(
        www_auth.contains("Digest")
            && www_auth.contains("realm=\"TP-Link IP-Camera\"")
            && www_auth.contains("encrypt_type=\"3\"")
            && www_auth.contains("qop=\"auth\"")
            && www_auth.contains("algorithm=\"MD5\""),
        "unexpected WWW-Authenticate header: {www_auth}"
    );
    Ok((status, server, www_auth))
}

fn header_value(head: &str, name: &str) -> String {
    head.lines()
        .find_map(|line| {
            let (key, val) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| val.trim().to_owned())
        })
        .unwrap_or_default()
}

fn build_ptz_soap_client(
    ptz: &OnvifPtzInfo,
    target_ip: Ipv4Addr,
    password: &str,
) -> onvif::soap::client::Client {
    let url = Url::parse(&ptz.service_url).expect("valid ONVIF PTZ service URL");
    assert_eq!(url.scheme(), "http");
    assert_eq!(url.host_str(), Some(target_ip.to_string().as_str()));
    SoapClientBuilder::new(&url)
        .credentials(Some(SoapCreds {
            username: camera_username(),
            password: password.to_owned(),
        }))
        .auth_type(AuthType::Any)
        .timeout(CONNECT_TIMEOUT)
        .follow_redirects(false)
        .build()
}

#[test]
#[ignore = "requires live Tapo LAN cameras and KEEPPEEK_TAPO_HW_TEST=1"]
fn tapo_hardware_onvif_probe_and_identification() {
    if !hw_test_enabled() {
        return;
    }
    let password = load_camera_password();
    for target in &live_targets() {
        let cam = query_live_camera(target, &password);
        assert!(
            is_tapo_identity(
                cam.device.manufacturer.as_deref(),
                cam.device.model.as_deref(),
                &[],
                Some(&cam.config),
            ),
            "expected Tapo identity for {}",
            target.label
        );
        let model = cam.device.model.as_deref().expect("ONVIF model");
        let firmware = cam.device.firmware_version.as_deref().expect("ONVIF fw");
        let serial = cam.device.serial_number.as_deref().expect("ONVIF serial");
        let mac = cam.mac_address.as_deref().expect("ONVIF MAC");
        assert!(!model.is_empty() && !firmware.is_empty() && !serial.is_empty() && !mac.is_empty());
        assert!(!cam.profiles.is_empty(), "expected ONVIF media profiles");
        for profile in &cam.profiles {
            if let Some(audio) = &profile.audio {
                assert_ne!(audio.sample_rate, Some(16_000_000));
                assert_eq!(audio.sample_rate, Some(16_000));
            }
        }
        let onvif_ptz = cam.ptz.as_ref().and_then(|p| p.onvif.as_ref());
        if target.expect_ptz {
            let ptz = onvif_ptz.expect("PTZ camera must expose OnvifPtzInfo");
            assert!(!ptz.service_url.is_empty() && !ptz.profile_token.is_empty());
        } else {
            assert!(onvif_ptz.is_none(), "C121 must not report OnvifPtzInfo");
        }
        println!(
            "[onvif] {} ({}) model={} fw={} hw={} serial={} mac={} profiles={} ptz={}",
            target.label,
            target.ip,
            model,
            firmware,
            cam.device.hardware_id.as_deref().unwrap_or("?"),
            mask_identifier(serial),
            mask_identifier(mac),
            cam.profiles.len(),
            onvif_ptz.map_or("none", |p| p.profile_token.as_str())
        );
    }
}

#[test]
#[ignore = "requires live Tapo LAN cameras and KEEPPEEK_TAPO_HW_TEST=1"]
fn tapo_hardware_retina_rtsp_streams_1_and_2() {
    if !hw_test_enabled() {
        return;
    }
    let password = load_camera_password();
    for target in &live_targets() {
        for path in ["stream1", "stream2"] {
            let summary = verify_rtsp_stream(target, path, &password)
                .unwrap_or_else(|err| panic!("{} /{path} failed: {err:#}", target.label));
            assert_eq!(summary.tracks.audio_rate_hz, 8_000);
            println!(
                "[rtsp] {} ({}) /{path} video={} {}x{}@{:.1}fps audio={}/{}Hz v_frames={} a_frames={} keyframe={}",
                target.label,
                target.ip,
                summary.tracks.video_codec,
                summary.tracks.width,
                summary.tracks.height,
                summary.tracks.declared_fps.unwrap_or(0.0),
                summary.tracks.audio_encoding,
                summary.tracks.audio_rate_hz,
                summary.video_frames,
                summary.audio_frames,
                summary.keyframe_seen,
            );
        }
    }
}

#[test]
#[ignore = "requires live Tapo LAN cameras and KEEPPEEK_TAPO_HW_TEST=1"]
fn tapo_hardware_rtsp_jpeg_stream8_snapshot() {
    if !hw_test_enabled() {
        return;
    }
    let password = load_camera_password();
    for target in &live_targets() {
        let (mut stream1_drv, _) = open_rtsp_playing(target, "stream1", &password)
            .unwrap_or_else(|err| panic!("{} /stream1 open failed: {err:#}", target.label));
        let url = Url::parse(&format!("rtsp://{}:{RTSP_PORT}/stream8", target.ip))
            .expect("valid stream8 URL");
        let creds = RtspCredentials {
            username: camera_username(),
            password: password.clone().to_string(),
        };
        let mut jpeg_drv = RtspDriver::new(creds, Instant::now() + RTSP_DEADLINE);
        jpeg_drv
            .apply(Input::Command {
                time: rtsp_now(),
                command: Command::Describe { url },
            })
            .expect("DESCRIBE /stream8");
        jpeg_drv
            .wait_state(ClientState::Described)
            .expect("Described /stream8");
        let jpeg_idx = jpeg_drv
            .client
            .streams()
            .expect("streams")
            .iter()
            .position(|s| {
                matches!(s.media(), "video" | "image")
                    && s.encoding_name().eq_ignore_ascii_case("jpeg")
            })
            .unwrap_or_else(|| panic!("{} /stream8 missing JPEG stream", target.label));
        jpeg_drv
            .apply(Input::Command {
                time: rtsp_now(),
                command: Command::Setup { stream: jpeg_idx },
            })
            .expect("SETUP /stream8");
        jpeg_drv
            .wait_state(ClientState::Described)
            .expect("Setup /stream8");
        jpeg_drv
            .apply(Input::Command {
                time: rtsp_now(),
                command: Command::Play,
            })
            .expect("PLAY /stream8");
        jpeg_drv
            .wait_state(ClientState::Playing)
            .expect("Playing /stream8");
        let mut jpeg_bytes = None;
        for _ in 0..16 {
            if let CodecItem::VideoFrame(frame) = jpeg_drv.next_item().expect("/stream8 item") {
                jpeg_bytes = Some(frame.into_data());
                break;
            }
        }
        drop(jpeg_drv);
        let bytes =
            jpeg_bytes.unwrap_or_else(|| panic!("{} /stream8 yielded no JPEG", target.label));
        let (w, h) = assert_valid_scene_jpeg(&bytes, 640, 360, &target.label);

        let mut continued_frames = 0_u32;
        while continued_frames < 3 {
            if let CodecItem::VideoFrame(_) = stream1_drv.next_item().expect("/stream1 continues") {
                continued_frames += 1;
            }
        }
        println!(
            "[stream8] {} ({}) jpeg={}x{} bytes={} stream1_continued_frames={continued_frames}",
            target.label,
            target.ip,
            w,
            h,
            bytes.len()
        );
    }
}

fn assert_valid_scene_jpeg(
    bytes: &[u8],
    expected_width: u32,
    expected_height: u32,
    label: &str,
) -> (u32, u32) {
    let rgb =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Jpeg)
            .decode()
            .unwrap_or_else(|err| panic!("{label} /stream8 failed full JPEG decode: {err}"))
            .to_rgb8();
    assert_eq!(
        (rgb.width(), rgb.height()),
        (expected_width, expected_height),
        "{label} unexpected /stream8 JPEG size"
    );

    let (mut min_luma, mut max_luma) = (u8::MAX, u8::MIN);
    for (_, y, pixel) in rgb.enumerate_pixels() {
        if y < 32 {
            continue;
        }
        let luma = ((u16::from(pixel[0]) * 54
            + u16::from(pixel[1]) * 183
            + u16::from(pixel[2]) * 19)
            >> 8) as u8;
        min_luma = min_luma.min(luma);
        max_luma = max_luma.max(luma);
    }
    assert!(
        max_luma.saturating_sub(min_luma) > 16,
        "{label} /stream8 decoded degenerate flat image below top MCU row (min={min_luma}, max={max_luma})"
    );
    (rgb.width(), rgb.height())
}

fn verify_pullpoint_target(target: &TapoTarget, password: &str) {
    let endpoint = EventEndpoint::new(format!(
        "http://{}:{ONVIF_PORT}/onvif/device_service",
        target.ip
    ))
    .expect("valid ONVIF event endpoint");
    let mut client = EventClient::new(
        endpoint,
        SoapCreds {
            username: camera_username(),
            password: password.to_owned(),
        },
    )
    .expect("valid ONVIF event client");
    let service = client
        .discover(CONNECT_TIMEOUT)
        .expect("ONVIF event discovery")
        .expect("camera exposes ONVIF event service");
    assert!(
        service.pull_supported(),
        "{} must support PullPoint",
        target.label
    );
    assert!(
        !service.topics().is_empty(),
        "{} must report topics",
        target.label
    );
    let create_req = EventRequest::create(service.endpoint(), Duration::from_secs(60))
        .expect("valid CreatePullPointSubscription request");
    let created = client
        .execute(&create_req, CONNECT_TIMEOUT)
        .expect("CreatePullPointSubscription succeeds");
    let subscription = EventSubscription::parse(service.endpoint(), &created)
        .expect("valid CreatePullPointSubscriptionResponse");
    let pull_req = subscription
        .request(EventOperation::Pull {
            timeout: Duration::from_secs(1),
            limit: 16,
        })
        .expect("valid PullMessages request");
    let pulled = client
        .execute(&pull_req, CONNECT_TIMEOUT)
        .expect("PullMessages succeeds");
    let parsed = EventPull::parse(&pulled).expect("PullMessagesResponse parses cleanly");
    assert_eq!(parsed.invalid_messages, 0);
    assert!(parsed.lease.remaining() > Duration::ZERO);
    if let Ok(unsub) = subscription.request(EventOperation::Unsubscribe) {
        let _ = client.execute(&unsub, CONNECT_TIMEOUT);
    }
    let kinds: Vec<String> = service.kinds().iter().map(ToString::to_string).collect();
    println!(
        "[pullpoint] {} ({}) max_pull_points={:?} topics={} kinds={:?} notifications={} lease_s={:.1}",
        target.label,
        target.ip,
        service.max_pull_points(),
        service.topics().len(),
        kinds,
        parsed.notifications.len(),
        parsed.lease.remaining().as_secs_f64()
    );
}

#[test]
#[ignore = "requires live Tapo LAN cameras and KEEPPEEK_TAPO_HW_TEST=1"]
fn tapo_hardware_onvif_pullpoint_events() {
    if !hw_test_enabled() {
        return;
    }
    let password = load_camera_password();
    for target in &live_targets() {
        verify_pullpoint_target(target, &password);
    }
}

#[test]
#[ignore = "requires live Tapo LAN cameras and KEEPPEEK_TAPO_HW_TEST=1"]
fn tapo_hardware_onvif_ptz_c225_and_c200() {
    if !hw_test_enabled() {
        return;
    }
    let password = load_camera_password();
    for target in live_targets().into_iter().filter(|t| t.expect_ptz) {
        let cam = query_live_camera(&target, &password);
        let ptz = cam
            .ptz
            .as_ref()
            .and_then(|p| p.onvif.as_ref())
            .unwrap_or_else(|| panic!("{} missing OnvifPtzInfo", target.label));
        let client = build_ptz_soap_client(ptz, target.ip, &password);
        let tok = || onvif_xsd::ReferenceToken(ptz.profile_token.clone());

        let presets = onvif_ptz::get_presets(
            &client,
            &onvif_ptz::GetPresets {
                profile_token: tok(),
            },
        )
        .unwrap_or_else(|err| panic!("{} GetPresets failed: {err:?}", target.label));
        let status = onvif_ptz::get_status(
            &client,
            &onvif_ptz::GetStatus {
                profile_token: tok(),
            },
        )
        .unwrap_or_else(|err| panic!("{} GetStatus failed: {err:?}", target.label));

        onvif_ptz::continuous_move(
            &client,
            &onvif_ptz::ContinuousMove {
                profile_token: tok(),
                velocity: onvif_xsd::Ptzspeed {
                    pan_tilt: Some(onvif_xsd::Vector2D {
                        x: 0.1,
                        y: 0.0,
                        space: None,
                    }),
                    zoom: None,
                },
                timeout: None,
            },
        )
        .unwrap_or_else(|err| panic!("{} ContinuousMove failed: {err:?}", target.label));
        thread::sleep(PTZ_MOVE_DURATION);
        onvif_ptz::stop(
            &client,
            &onvif_ptz::Stop {
                profile_token: tok(),
                pan_tilt: Some(true),
                zoom: Some(true),
            },
        )
        .unwrap_or_else(|err| panic!("{} Stop failed: {err:?}", target.label));

        println!(
            "[ptz] {} ({}) profile={} node={} presets={} has_position={} move_ms={} stop=ok",
            target.label,
            target.ip,
            ptz.profile_token,
            ptz.node_token.as_deref().unwrap_or("none"),
            presets.preset.len(),
            status.ptz_status.position.is_some(),
            PTZ_MOVE_DURATION.as_millis()
        );
    }
}

#[test]
#[ignore = "requires live Tapo LAN cameras and KEEPPEEK_TAPO_HW_TEST=1"]
fn tapo_hardware_tls_pinning_and_tcp_8800_challenge() {
    if !hw_test_enabled() {
        return;
    }
    for target in &live_targets() {
        let local_cfg = build_rustls_client_config(TlsPolicy::InsecureLocal)
            .expect("InsecureLocal rustls config");
        let (tls_ver, certs) = connect_tls_only(target.ip, local_cfg)
            .unwrap_or_else(|err| panic!("{} TLS inspect failed: {err:?}", target.label));
        assert!(!certs.is_empty(), "{} missing peer leaf cert", target.label);
        let pin = leaf_cert_sha256(&certs[0]);
        let x509_ver = parse_x509_version(&certs[0])
            .unwrap_or_else(|err| panic!("{} X.509 parse failed: {err}", target.label));
        if target.label == "C225" {
            assert_eq!(tls_ver, Some(ProtocolVersion::TLSv1_2));
            assert_eq!(x509_ver, 1);
        }

        // Verify matching PinnedSha256 via TLS handshake only (no login JSON sent).
        let pinned_cfg = build_rustls_client_config(TlsPolicy::PinnedSha256(pin))
            .expect("PinnedSha256 rustls config");
        let (pinned_ver, _) = connect_tls_only(target.ip, pinned_cfg)
            .unwrap_or_else(|err| panic!("{} PinnedSha256 failed: {err:?}", target.label));
        assert_eq!(pinned_ver, tls_ver);

        // Verify wrong pin fails during TLS handshake with TlsMismatch (zero HTTP bytes sent).
        let mut wrong_pin = pin;
        wrong_pin[0] ^= 0xFF;
        let dummy = CameraCredentials::new("unused", "unused").expect("valid dummy creds");
        let bad_client = ControlClient::builder(
            format!("https://{}:{HTTPS_PORT}", target.ip),
            ControlTransport::LegacyHttps(dummy),
        )
        .tls_policy(TlsPolicy::PinnedSha256(wrong_pin))
        .request_timeout(CONNECT_TIMEOUT)
        .build()
        .expect("ControlClient builds");
        let err = bad_client
            .execute_json(
                json!({"method": "getDeviceInfo"}),
                RequestIdempotency::IdempotentRead,
            )
            .expect_err("wrong SHA-256 pin must fail");
        assert_eq!(err.kind(), TapoErrorKind::TlsMismatch);
        bad_client.close();

        let (status, server, _www_auth) = verify_port_8800_digest_challenge(target.ip)
            .unwrap_or_else(|err| panic!("{} TCP 8800 failed: {err:#}", target.label));
        println!(
            "[tls+8800] {} ({}) tls={:?} x509=v{} pin_ok=true wrong_pin=TlsMismatch tcp8800=\"{}\" server=\"{}\"",
            target.label, target.ip, tls_ver, x509_ver, status, server
        );
    }
}

#[test]
#[ignore = "requires live Tapo LAN cameras and KEEPPEEK_TAPO_HW_TEST=1"]
fn tapo_hardware_onvif_topics_and_monotonic_rtp_timestamps() {
    if !hw_test_enabled() {
        return;
    }
    let password = load_camera_password();
    for target in &live_targets() {
        let ev_ep = EventEndpoint::new(format!(
            "http://{}:{ONVIF_PORT}/onvif/device_service",
            target.ip
        ))
        .expect("valid ONVIF event endpoint");
        let mut ev_client = EventClient::new(
            ev_ep,
            SoapCreds {
                username: camera_username(),
                password: password.clone().to_string(),
            },
        )
        .expect("valid ONVIF event client");
        let svc = ev_client
            .discover(CONNECT_TIMEOUT)
            .expect("ONVIF event discovery")
            .expect("Tapo event service");
        let kinds: Vec<String> = svc.kinds().iter().map(ToString::to_string).collect();
        for expected in ["motion", "person", "line_crossing", "tamper"] {
            assert!(
                kinds.iter().any(|k| k == expected),
                "{} missing expected normalized ONVIF topic kind {expected}; got {kinds:?}",
                target.label
            );
        }
        if target.label == "C200" {
            assert!(
                kinds.iter().any(|k| k == "intrusion"),
                "C200 must normalize Intrusion topic; got {kinds:?}"
            );
        }

        for path in ["stream1", "stream2"] {
            let (mut drv, _) = open_rtsp_playing(target, path, &password)
                .unwrap_or_else(|e| panic!("{} /{path} failed: {e:#}", target.label));
            let mut prev: Option<u64> = None;
            let mut frames = 0_u32;
            while frames < 25 {
                if let CodecItem::VideoFrame(vf) = drv.next_item().expect("RTSP item") {
                    if let Some(elapsed) = vf.timestamp().elapsed_duration() {
                        let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
                        if let Some(p) = prev {
                            assert!(
                                us > p,
                                "{} /{path} non-monotonic RTP timestamp",
                                target.label
                            );
                        }
                        prev = Some(us);
                    }
                    frames += 1;
                }
            }
        }
    }
}
