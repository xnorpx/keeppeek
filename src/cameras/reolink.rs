use super::{
    AudioConfig, AudioEncoding, BAICHUAN_PORT, Camera, CameraBrand, CameraCapabilities,
    CameraConfig, CameraPorts, DeviceInfo, DiscoveredCamera, DoorbellCapabilities, ImagingSettings,
    IrCutMode, MediaProfile, PtzInfo, PtzPreset, TalkbackDuplexMode, VideoConfig, VideoEncoding,
};
mod doorbell;
pub(crate) use doorbell::{
    AUTO_REPLY_TIMEOUT_MAX_SECS, CHIME_EVENT_KIND_BYTES_MAX, CHIME_EVENT_RULES_MAX,
    CHIME_SILENT_MAX_SECS, CHIME_VOLUME_MAX, DOORBELL_VOLUME_MAX, ReolinkAutoReply,
    ReolinkChimeEventRule, ReolinkChimeSettings, ReolinkChimeUpdate, ReolinkDoorbellSettings,
    ReolinkHardwiredChimeType, parse_id_value,
};
use reo_proto::{
    EncryptionMode, LoginParams,
    alarm::{AlarmCommand, AlertEvent, MotionDetectConfig},
    session::{
        BcSession, BcSessionConfig, Command, Event as BcEvent, Input as BcInput, Output as BcOutput,
    },
};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    io::{Read as _, Write as _},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use ureq::{
    Agent,
    tls::{RootCerts, TlsConfig, TlsProvider},
};
use url::Url;

const HTTP_TIMEOUT: Duration = Duration::from_secs(2);
const CGI_RESPONSE_BYTES_MAX: u64 = 8 * 1024 * 1024;
const DOORBELL_ASSET_COUNT_MAX: usize = 128;
const DOORBELL_ASSET_TEXT_BYTES_MAX: usize = 256;
const MAX_CONCURRENT_PROBES: usize = 200;
const BAICHUAN_LISTEN_TIMEOUT: Duration = Duration::from_secs(5);
const GET_ENC_ATTEMPTS: usize = 3;
const GET_ENC_RETRY_DELAY: Duration = Duration::from_millis(100);
/// Baichuan protocol magic (little-endian 0x0abcdef0)
const BAICHUAN_MAGIC: [u8; 4] = [0xf0, 0xde, 0xbc, 0x0a];
const ONVIF_PORT: u16 = 8000;

const ONVIF_GET_DEVICE_INFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope"
            xmlns:tds="http://www.onvif.org/ver10/device/wsdl">
  <s:Body>
    <tds:GetDeviceInformation/>
  </s:Body>
</s:Envelope>"#;

pub struct Reolink;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ReolinkDoorbellCapabilities {
    pub visitor_events: bool,
    pub audio: bool,
    pub talkback: bool,
    pub quick_replies: bool,
    pub auto_reply: bool,
    pub chime: bool,
    pub doorbell_led: bool,
    pub chime_settings: bool,
    pub hardwired_chime: bool,
    pub visitor_volume: Option<u8>,
    pub talk_and_reply_volume: Option<u8>,
    pub visitor_loudspeaker: Option<bool>,
    pub quick_reply_assets: Vec<(String, String)>,
    pub chime_assets: Vec<(String, String)>,
}

impl ReolinkDoorbellCapabilities {
    pub(crate) const fn doorbell_flags(&self) -> DoorbellCapabilities {
        DoorbellCapabilities {
            auto_reply: self.auto_reply,
            doorbell_volumes: self.visitor_volume.is_some() || self.talk_and_reply_volume.is_some(),
            button_sound: self.visitor_loudspeaker.is_some(),
            doorbell_led: self.doorbell_led,
            chime_settings: self.chime_settings,
            hardwired_chime: self.hardwired_chime,
        }
    }

    pub(crate) fn apply_audio_assets(self, capabilities: &mut CameraCapabilities) {
        capabilities.doorbell = self.doorbell_flags();
        let asset = |(asset_id, display_name)| super::CameraAudioAsset {
            asset_id,
            display_name,
        };
        capabilities.quick_replies = self.quick_reply_assets.into_iter().map(asset).collect();
        capabilities.chimes = self.chime_assets.into_iter().map(asset).collect();
    }
}

impl CameraBrand for Reolink {
    fn name(&self) -> &'static str {
        "reolink"
    }

    fn claims_device(&self, name: &str, hardware: &str) -> bool {
        let n = name.to_ascii_lowercase();
        let h = hardware.to_ascii_lowercase();
        n.contains("reolink") || h.contains("reolink")
    }

    fn discover_extra(
        &self,
        _already_claimed: &[IpAddr],
        networks: &[super::network::LocalNetwork],
        cancelled: &AtomicBool,
    ) -> anyhow::Result<Vec<DiscoveredCamera>> {
        let (http_res, baichuan_res, onvif_res) = thread::scope(|scope| {
            let http = scope.spawn(|| discover_http(networks, cancelled));
            let baichuan = scope.spawn(|| discover_baichuan(networks, cancelled));
            let onvif = scope.spawn(|| discover_onvif_direct(networks, cancelled));
            (
                http.join().expect("Reolink HTTP discovery must not panic"),
                baichuan
                    .join()
                    .expect("Reolink Baichuan discovery must not panic"),
                onvif
                    .join()
                    .expect("Reolink ONVIF discovery must not panic"),
            )
        });

        let mut by_ip: HashMap<IpAddr, DiscoveredCamera> = HashMap::new();

        if let Ok(probes) = http_res {
            for probe in probes {
                let entry = by_ip.entry(probe.ip).or_insert_with(|| DiscoveredCamera {
                    ip: probe.ip,
                    brand: "reolink",
                    name: None,
                    model: None,
                    onvif_urls: vec![],
                    sources: vec![],
                });
                entry.name = entry.name.take().or(probe.name);
                entry.model = entry.model.take().or(probe.model);
                if !entry.sources.contains(&"http") {
                    entry.sources.push("http");
                }
            }
        }

        if let Ok(hits) = baichuan_res {
            for hit in hits {
                let entry = by_ip.entry(hit.ip).or_insert_with(|| DiscoveredCamera {
                    ip: hit.ip,
                    brand: "reolink",
                    name: None,
                    model: None,
                    onvif_urls: vec![],
                    sources: vec![],
                });
                entry.model = entry.model.take().or(hit.model);
                if !entry.sources.contains(&"baichuan") {
                    entry.sources.push("baichuan");
                }
            }
        }

        if let Ok(probes) = onvif_res {
            for probe in probes {
                let entry = by_ip.entry(probe.ip).or_insert_with(|| DiscoveredCamera {
                    ip: probe.ip,
                    brand: "reolink",
                    name: None,
                    model: None,
                    onvif_urls: vec![],
                    sources: vec![],
                });
                entry.name = entry.name.take().or(probe.name);
                entry.model = entry.model.take().or(probe.model);
                if !entry.onvif_urls.contains(&probe.onvif_url) {
                    entry.onvif_urls.push(probe.onvif_url);
                }
                if !entry.sources.contains(&"onvif") {
                    entry.sources.push("onvif");
                }
            }
        }

        Ok(by_ip.into_values().collect())
    }
}

struct HttpProbeResult {
    ip: IpAddr,
    name: Option<String>,
    model: Option<String>,
}

#[derive(Deserialize)]
struct DevInfoValue {
    #[serde(alias = "name")]
    name: Option<String>,
    #[serde(alias = "model")]
    model: Option<String>,
}

#[derive(Deserialize)]
struct ApiResponse {
    #[serde(alias = "value")]
    value: Option<DevInfoValue>,
}

fn http_agent_with_tls(timeout: Duration, allow_self_signed_tls: bool) -> Agent {
    Agent::config_builder()
        .proxy(None)
        .http_status_as_error(false)
        .timeout_global(Some(timeout))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .disable_verification(allow_self_signed_tls)
                .build(),
        )
        .build()
        .into()
}

fn http_agent(timeout: Duration) -> Agent {
    http_agent_with_tls(timeout, false)
}

fn discover_http(
    networks: &[super::network::LocalNetwork],
    cancelled: &AtomicBool,
) -> anyhow::Result<Vec<HttpProbeResult>> {
    let ips = super::network::scan_targets(networks);
    tracing::debug!(
        "HTTP probe: scanning {} IPs across {} subnet(s)",
        ips.len(),
        networks.len()
    );
    let agent = http_agent(HTTP_TIMEOUT);

    Ok(super::parallel_filter_map(
        ips,
        MAX_CONCURRENT_PROBES,
        cancelled,
        |ip| probe_ip(&agent, ip),
    ))
}

pub fn probe_reolink_http(ip: Ipv4Addr) -> bool {
    probe_ip(&http_agent(HTTP_TIMEOUT), ip).is_some()
}

fn probe_ip(agent: &Agent, ip: Ipv4Addr) -> Option<HttpProbeResult> {
    let url = format!("http://{ip}:80/cgi-bin/api.cgi?cmd=GetDevInfo&token=null");

    let response = agent.get(&url).call().ok()?;
    let mut body = response.into_body();
    let body = body.read_to_string().ok()?;

    if !body.contains("rspCode") && !body.contains("DevInfo") && !body.contains("Reolink") {
        return None;
    }

    tracing::debug!("Reolink HTTP probe hit at {}", ip);

    let (name, model) = parse_dev_info(&body);

    Some(HttpProbeResult {
        ip: IpAddr::V4(ip),
        name,
        model,
    })
}

fn parse_dev_info(body: &str) -> (Option<String>, Option<String>) {
    if let Ok(responses) = serde_json::from_str::<Vec<ApiResponse>>(body)
        && let Some(resp) = responses.first()
        && let Some(val) = &resp.value
    {
        return (val.name.clone(), val.model.clone());
    }
    (None, None)
}

fn classify_ureq_error(error: &ureq::Error) -> &'static str {
    match error {
        ureq::Error::Timeout(_) => "timeout",
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => "connection_failed",
        ureq::Error::Tls(_) | ureq::Error::NativeTls(_) | ureq::Error::TlsRequired => "tls",
        ureq::Error::StatusCode(_) => "http_status",
        ureq::Error::RedirectFailed | ureq::Error::TooManyRedirects => "redirect",
        ureq::Error::Protocol(_) => "protocol",
        ureq::Error::Io(io_err) if io_err.kind() == std::io::ErrorKind::TimedOut => "timeout",
        ureq::Error::Io(io_err) => {
            let msg = io_err.to_string().to_ascii_lowercase();
            if msg.contains("tls")
                || msg.contains("ssl")
                || msg.contains("certificate")
                || msg.contains("handshake")
                || msg.contains("schannel")
                || msg.contains("sec_e_")
                || msg.contains("token supplied to the function is invalid")
                || msg.contains("wrong version number")
                || msg.contains("record layer")
                || msg.contains("unknown protocol")
                || msg.contains("bad record")
            {
                "tls"
            } else {
                "transport"
            }
        }
        _ => "transport",
    }
}

/// Build a minimal 20-byte Baichuan header as a discovery probe.
/// Layout: 4 bytes magic + 4 bytes msg_id + 4 bytes body_len + 4 bytes enc_offset + 4 bytes reserved
fn baichuan_discovery_packet() -> [u8; 20] {
    let mut pkt = [0u8; 20];
    pkt[0..4].copy_from_slice(&BAICHUAN_MAGIC);
    pkt[4..8].copy_from_slice(&1u32.to_le_bytes());
    pkt
}

struct BaichuanHit {
    ip: IpAddr,
    model: Option<String>,
}

fn discover_baichuan(
    networks: &[super::network::LocalNetwork],
    cancelled: &AtomicBool,
) -> anyhow::Result<Vec<BaichuanHit>> {
    tracing::debug!(
        "Baichuan broadcast: sending discovery to {} requested subnet(s) on port {}",
        networks.len(),
        BAICHUAN_PORT,
    );

    let socket = UdpSocket::bind("0.0.0.0:0")?;
    socket.set_broadcast(true)?;

    let probe = baichuan_discovery_packet();

    for network in networks {
        let _ = socket.send_to(
            &probe,
            SocketAddr::new(IpAddr::V4(network.broadcast), BAICHUAN_PORT),
        );
    }

    let mut hits: Vec<BaichuanHit> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut buf = [0u8; 4096];
    let deadline = Instant::now() + BAICHUAN_LISTEN_TIMEOUT;

    loop {
        if cancelled.load(Ordering::Acquire) {
            break;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(remaining.min(Duration::from_millis(100))))?;

        match socket.recv_from(&mut buf) {
            Ok((len, addr)) => {
                let ip = addr.ip();
                if seen.contains(&ip) {
                    continue;
                }

                if len >= 4 && buf[0..4] == BAICHUAN_MAGIC {
                    tracing::debug!("Baichuan UDP response from {} ({} bytes)", ip, len);
                    seen.insert(ip);

                    let model = if len > 20 {
                        parse_baichuan_model(&buf[20..len])
                    } else {
                        None
                    };

                    hits.push(BaichuanHit { ip, model });
                }
            }
            Err(e) => {
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) {
                    continue;
                }
                return Err(e.into());
            }
        }
    }

    tracing::debug!("Baichuan broadcast: found {} cameras", hits.len());
    Ok(hits)
}

fn parse_baichuan_model(payload: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(payload);
    extract_xml_value(&text, "model").or_else(|| extract_xml_value(&text, "type"))
}

fn extract_xml_value(text: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    if let Some(start) = text.find(&open) {
        let value_start = start + open.len();
        if let Some(end) = text[value_start..].find(&close) {
            let val = text[value_start..value_start + end].trim().to_string();
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

struct OnvifDirectResult {
    ip: IpAddr,
    name: Option<String>,
    model: Option<String>,
    onvif_url: Url,
}

fn discover_onvif_direct(
    networks: &[super::network::LocalNetwork],
    cancelled: &AtomicBool,
) -> anyhow::Result<Vec<OnvifDirectResult>> {
    let ips = super::network::scan_targets(networks);
    tracing::debug!(
        "ONVIF direct probe: scanning {} IPs on port {}",
        ips.len(),
        ONVIF_PORT
    );
    let agent = http_agent(HTTP_TIMEOUT);
    let found = super::parallel_filter_map(ips, MAX_CONCURRENT_PROBES, cancelled, |ip| {
        probe_onvif(&agent, ip)
    });

    tracing::debug!("ONVIF direct probe: found {} Reolink cameras", found.len());
    Ok(found)
}

fn probe_onvif(agent: &Agent, ip: Ipv4Addr) -> Option<OnvifDirectResult> {
    let url_str = format!("http://{ip}:{ONVIF_PORT}/onvif/device_service");

    let response = agent
        .post(&url_str)
        .header("Content-Type", "application/soap+xml; charset=utf-8")
        .send(ONVIF_GET_DEVICE_INFO)
        .ok()?;
    let mut body = response.into_body();
    let body = body.read_to_string().ok()?;

    if !body.contains("GetDeviceInformationResponse") {
        return None;
    }

    let manufacturer = find_xml_element(&body, "Manufacturer")?;
    if !manufacturer.to_ascii_lowercase().contains("reolink") {
        return None;
    }

    let model = find_xml_element(&body, "Model");
    tracing::debug!(
        "ONVIF direct probe hit at {} (manufacturer: {}, model: {:?})",
        ip,
        manufacturer,
        model
    );

    let onvif_url = Url::parse(&url_str).ok()?;

    Some(OnvifDirectResult {
        ip: IpAddr::V4(ip),
        name: None,
        model,
        onvif_url,
    })
}

fn find_xml_element(text: &str, local_name: &str) -> Option<String> {
    let needle = format!("{local_name}>");
    let pos = text.find(&needle)?;
    let value_start = pos + needle.len();
    let end = text[value_start..].find('<')?;
    let val = text[value_start..value_start + end].trim().to_string();
    if val.is_empty() { None } else { Some(val) }
}

/// PTZ operation for the `PtzCtrl` command.
#[derive(Debug, Clone, Copy)]
pub enum PtzOp {
    Left,
    Right,
    Up,
    Down,
    LeftUp,
    LeftDown,
    RightUp,
    RightDown,
    ZoomIn,
    ZoomOut,
    FocusNear,
    FocusFar,
    Stop,
    /// Go to preset position (requires `id` in param).
    ToPos,
    /// Start a patrol/cruise route (requires `id` in param).
    StartPatrol,
    /// Stop a patrol/cruise route (requires `id` in param).
    StopPatrol,
    /// Auto-scan left-right.
    Auto,
}

impl PtzOp {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Up => "Up",
            Self::Down => "Down",
            Self::LeftUp => "LeftUp",
            Self::LeftDown => "LeftDown",
            Self::RightUp => "RightUp",
            Self::RightDown => "RightDown",
            Self::ZoomIn => "ZoomInc",
            Self::ZoomOut => "ZoomDec",
            Self::FocusNear => "FocusInc",
            Self::FocusFar => "FocusDec",
            Self::Stop => "Stop",
            Self::ToPos => "ToPos",
            Self::StartPatrol => "StartPatrol",
            Self::StopPatrol => "StopPatrol",
            Self::Auto => "Auto",
        }
    }
}

enum ReolinkHttpError {
    Transport(anyhow::Error),
    Api(anyhow::Error),
}

impl ReolinkHttpError {
    fn into_anyhow(self) -> anyhow::Error {
        match self {
            Self::Transport(err) | Self::Api(err) => err,
        }
    }
}

#[derive(Deserialize)]
struct ApiRsp {
    cmd: Option<String>,
    code: Option<i32>,
    value: Option<Value>,
    range: Option<Value>,
    error: Option<RspError>,
}

/// Advertised inclusive GOP range (seconds) for one Reolink stream profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReolinkGopRange {
    pub min: u32,
    pub max: u32,
}

/// Raw Reolink `GetEnc` payload and per-stream GOP capability bounds.
#[derive(Clone, Debug)]
pub struct ReolinkEncState {
    pub raw_enc: Value,
    pub main_gop_range: Option<ReolinkGopRange>,
    pub sub_gop_range: Option<ReolinkGopRange>,
}

/// Classifies `ReolinkClient::login_classified` failures without leaking secrets.
#[derive(Debug)]
pub enum ReolinkLoginError {
    Transport(anyhow::Error),
    Rejected(anyhow::Error),
}

impl std::fmt::Display for ReolinkLoginError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transport(err) | Self::Rejected(err) => err.fmt(formatter),
        }
    }
}

impl std::error::Error for ReolinkLoginError {}

#[derive(Deserialize)]
struct RspError {
    #[serde(alias = "rspCode")]
    rsp_code: Option<i32>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RspDevInfo {
    #[expect(dead_code)]
    name: Option<String>,
    model: Option<String>,
    #[serde(alias = "firmVer")]
    firm_ver: Option<String>,
    serial: Option<String>,
    #[serde(alias = "hardVer")]
    hard_ver: Option<String>,
    #[expect(dead_code)]
    channel_num: Option<u32>,
    #[expect(dead_code)]
    audio_num: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RspNetPort {
    http_port: Option<u16>,
    https_port: Option<u16>,
    rtsp_port: Option<u16>,
    onvif_port: Option<u16>,
}

#[derive(Deserialize, Default)]
struct RspLocalLink {
    mac: Option<String>,
}

#[derive(Deserialize, Default)]
struct RspP2p {
    uid: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RspStreamEnc {
    bit_rate: Option<u32>,
    frame_rate: Option<u32>,
    gop: Option<u32>,
    height: Option<u32>,
    width: Option<u32>,
    profile: Option<String>,
    size: Option<String>,
    #[serde(rename = "vType", alias = "videoType")]
    video_type: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RspEnc {
    audio: Option<u32>,
    #[expect(dead_code)]
    channel: Option<u32>,
    main_stream: Option<RspStreamEnc>,
    sub_stream: Option<RspStreamEnc>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RspOsdChannel {
    name: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct RspOsd {
    osd_channel: Option<RspOsdChannel>,
}

#[derive(Deserialize, Default)]
struct RspImage {
    bright: Option<u32>,
    contrast: Option<u32>,
    saturation: Option<u32>,
    sharpen: Option<u32>,
}

#[derive(Deserialize, Default)]
struct RspIrLights {
    state: Option<String>,
}

#[derive(Deserialize, Default)]
struct RspPtzPreset {
    enable: Option<u32>,
    id: Option<u32>,
    name: Option<String>,
}

#[derive(Deserialize, Default)]
struct RspMdState {
    state: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct RspPtzCurPos {
    #[serde(alias = "Ppos")]
    ppos: Option<f64>,
    #[serde(alias = "Tpos")]
    tpos: Option<f64>,
}

pub struct ReolinkClient {
    client: Agent,
    ip: IpAddr,
    base_url: String,
    token: Option<String>,
    credentials: Option<(String, String)>,
    baichuan_port: u16,
    baichuan_port_configured: bool,
    deadline: Option<Instant>,
}

impl ReolinkClient {
    pub fn new(ip: IpAddr) -> Self {
        Self::new_with_http_port(ip, None)
    }

    pub fn new_with_http_port(ip: IpAddr, port: Option<u16>) -> Self {
        Self::new_with_http_port_and_timeout(ip, port, Duration::from_secs(10))
    }

    pub fn new_with_http_port_and_timeout(
        ip: IpAddr,
        port: Option<u16>,
        timeout: Duration,
    ) -> Self {
        Self::build_client(ip, "http", 80, port, timeout, false)
    }

    /// Creates a Reolink API client targeting `https` (eliding `:443` by default).
    pub fn new_https_with_timeout(
        ip: IpAddr,
        port: Option<u16>,
        timeout: Duration,
        allow_self_signed_tls: bool,
    ) -> Self {
        Self::build_client(ip, "https", 443, port, timeout, allow_self_signed_tls)
    }

    fn build_client(
        ip: IpAddr,
        scheme: &'static str,
        default_port: u16,
        port: Option<u16>,
        timeout: Duration,
        allow_self_signed_tls: bool,
    ) -> Self {
        let client = http_agent_with_tls(timeout, allow_self_signed_tls);
        let host = match ip {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        let authority = if let Some(port) = port.filter(|port| *port != default_port) {
            format!("{host}:{port}")
        } else {
            host
        };
        let base_url = format!("{scheme}://{authority}/cgi-bin/api.cgi");
        Self {
            client,
            ip,
            base_url,
            token: None,
            credentials: None,
            baichuan_port: BAICHUAN_PORT,
            baichuan_port_configured: false,
            deadline: None,
        }
    }

    /// Returns `"https"` or `"http"` for the configured client transport scheme.
    #[cfg(test)]
    pub fn scheme(&self) -> &'static str {
        if self.base_url.starts_with("https://") {
            "https"
        } else {
            "http"
        }
    }

    #[cfg(test)]
    const fn with_baichuan_port(mut self, port: u16) -> Self {
        self.baichuan_port = port;
        self.baichuan_port_configured = true;
        self
    }

    /// Bounds every subsequent HTTP API call to the remaining budget until `deadline`.
    pub const fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    fn api_call(&self, cmd: &str, param: Option<Value>) -> anyhow::Result<Value> {
        let rsp = self
            .api_call_action(cmd, 0, param)
            .map_err(ReolinkHttpError::into_anyhow)?;
        rsp.value
            .ok_or_else(|| anyhow::anyhow!("no value in {cmd} response"))
    }

    fn api_call_action(
        &self,
        cmd: &str,
        action: u8,
        param: Option<Value>,
    ) -> Result<ApiRsp, ReolinkHttpError> {
        let mut url = Url::parse(&self.base_url).map_err(|_| {
            ReolinkHttpError::Api(anyhow::anyhow!("{cmd} camera address is invalid"))
        })?;
        url.query_pairs_mut().append_pair("cmd", cmd);
        if let Some(token) = &self.token {
            url.query_pairs_mut().append_pair("token", token);
        }
        let body = serde_json::json!([{
            "cmd": cmd,
            "action": action,
            "param": param.unwrap_or_else(|| Value::Object(Default::default())),
        }]);
        let bytes = self.execute_api_http_classified(cmd, &url, &body)?;
        self.decode_api_response(cmd, &bytes)
            .map_err(ReolinkHttpError::Api)
    }

    fn execute_api_http_classified(
        &self,
        cmd: &str,
        url: &Url,
        body: &Value,
    ) -> Result<Vec<u8>, ReolinkHttpError> {
        let mut config = self.client.post(url.as_str()).config().max_redirects(0);
        if let Some(deadline) = self.deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ReolinkHttpError::Transport(anyhow::anyhow!(
                    "{cmd} camera request exceeded deadline"
                )));
            }
            config = config.timeout_global(Some(remaining));
        }
        if tracing::enabled!(tracing::Level::TRACE) {
            tracing::trace!(
                ip = %self.ip,
                cmd,
                has_session = self.token.is_some(),
                "Reolink HTTP API request"
            );
        }
        let response = config
            .build()
            .header("Content-Type", "application/json")
            .send(body.to_string())
            .map_err(|error| {
                let reason = classify_ureq_error(&error);
                tracing::debug!(
                    ip = %self.ip,
                    cmd,
                    reason,
                    "Reolink HTTP API transport failed"
                );
                ReolinkHttpError::Transport(anyhow::anyhow!(
                    "{cmd} camera request failed: {reason}"
                ))
            })?;
        let status = response.status();
        if !status.is_success() {
            tracing::debug!(ip = %self.ip, cmd, status = status.as_u16(), "Reolink HTTP API error status");
            // Receiving an HTTP status line proves TLS/HTTP transport succeeded.
            return Err(ReolinkHttpError::Api(anyhow::anyhow!(
                "{cmd} camera HTTP status {}",
                status.as_u16()
            )));
        }
        let bytes = response
            .into_body()
            .into_with_config()
            .limit(CGI_RESPONSE_BYTES_MAX)
            .read_to_vec()
            .map_err(|_| {
                ReolinkHttpError::Transport(anyhow::anyhow!(
                    "{cmd} camera response is unavailable or too large"
                ))
            })?;
        if tracing::enabled!(tracing::Level::TRACE) {
            tracing::trace!(ip = %self.ip, cmd, bytes = bytes.len(), "Reolink HTTP API response");
        }
        Ok(bytes)
    }

    fn decode_api_response(&self, cmd: &str, bytes: &[u8]) -> anyhow::Result<ApiRsp> {
        let [rsp]: [ApiRsp; 1] = serde_json::from_slice(bytes).map_err(|error| {
            anyhow::anyhow!(
                "{cmd} camera response is invalid at line {} column {}",
                error.line(),
                error.column()
            )
        })?;
        anyhow::ensure!(
            rsp.cmd.as_deref() == Some(cmd),
            "{cmd} camera response does not name the requested command"
        );
        if let Some(code) = rsp.error.as_ref().and_then(|error| error.rsp_code)
            && code != 0
        {
            tracing::debug!(ip = %self.ip, cmd, rsp_code = code, "Reolink HTTP API camera error");
            anyhow::bail!("{cmd} camera reported error code {code}");
        }
        if let Some(code) = rsp.code
            && code != 0
        {
            tracing::debug!(ip = %self.ip, cmd, code, "Reolink HTTP API non-zero code");
            anyhow::bail!("{cmd} failed with code {code}");
        }
        Ok(rsp)
    }

    pub fn login(&mut self, username: &str, password: &str) -> anyhow::Result<()> {
        self.login_classified(username, password)
            .map_err(|err| match err {
                ReolinkLoginError::Transport(e) | ReolinkLoginError::Rejected(e) => e,
            })
    }

    /// Authenticates against the Reolink CGI API while distinguishing transport failures from auth rejections.
    pub fn login_classified(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<(), ReolinkLoginError> {
        let param = serde_json::json!({
            "User": {
                "userName": username,
                "password": password,
            }
        });
        let rsp = self
            .api_call_action("Login", 0, Some(param))
            .map_err(|err| match err {
                ReolinkHttpError::Transport(e) => ReolinkLoginError::Transport(e),
                ReolinkHttpError::Api(e) => ReolinkLoginError::Rejected(e),
            })?;
        let value = rsp.value.ok_or_else(|| {
            ReolinkLoginError::Rejected(anyhow::anyhow!("no value in Login response"))
        })?;
        let token = value
            .get("Token")
            .and_then(|t| t.get("name"))
            .and_then(|n| n.as_str())
            .map(str::to_owned);
        self.token = token;
        if self.token.is_none() {
            return Err(ReolinkLoginError::Rejected(anyhow::anyhow!(
                "Login succeeded but no token returned"
            )));
        }
        self.credentials = Some((username.to_owned(), password.to_owned()));
        tracing::debug!("Reolink login OK for {}", self.ip);
        Ok(())
    }

    pub fn logout(&mut self) -> anyhow::Result<()> {
        if self.token.is_some() {
            let _ = self.api_call("Logout", None);
            self.token = None;
        }
        self.credentials = None;
        Ok(())
    }

    pub fn get_dev_info(&self) -> anyhow::Result<DeviceInfo> {
        let value = self.api_call("GetDevInfo", None)?;
        let info: RspDevInfo =
            serde_json::from_value(value.get("DevInfo").cloned().unwrap_or_default())?;
        Ok(DeviceInfo {
            manufacturer: Some("Reolink".to_string()),
            model: info.model,
            firmware_version: info.firm_ver,
            serial_number: info.serial,
            hardware_id: info.hard_ver,
            p2p_uid: None,
        })
    }

    pub fn get_p2p_uid(&self) -> anyhow::Result<String> {
        let value = self.api_call("GetP2p", None)?;
        let p2p: RspP2p = serde_json::from_value(value.get("P2p").cloned().unwrap_or(value))?;
        p2p.uid
            .filter(|uid| !uid.is_empty())
            .ok_or_else(|| anyhow::anyhow!("no UID in GetP2p"))
    }

    pub fn get_net_port(&self) -> anyhow::Result<CameraPorts> {
        let value = self.api_call("GetNetPort", None)?;
        let p: RspNetPort =
            serde_json::from_value(value.get("NetPort").cloned().unwrap_or_default())?;
        Ok(CameraPorts {
            http: p.http_port,
            https: p.https_port,
            rtsp: p.rtsp_port,
            onvif: p.onvif_port,
            media: None,
        })
    }

    pub fn get_local_link(&self) -> anyhow::Result<String> {
        let value = self.api_call("GetLocalLink", None)?;
        let link: RspLocalLink =
            serde_json::from_value(value.get("LocalLink").cloned().unwrap_or_default())?;
        link.mac
            .ok_or_else(|| anyhow::anyhow!("no MAC in GetLocalLink"))
    }

    /// Returns configured media profiles without changing encoder settings.
    pub fn get_enc(&self, channel: u32) -> anyhow::Result<Vec<MediaProfile>> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetEnc", Some(param))?;
        Self::profiles_from_enc(channel, value.get("Enc").unwrap_or(&Value::Null))
    }

    /// Parses media profiles from a Reolink `Enc` JSON object.
    pub fn profiles_from_enc(channel: u32, enc_value: &Value) -> anyhow::Result<Vec<MediaProfile>> {
        let enc: RspEnc = serde_json::from_value(enc_value.clone())?;
        let has_audio = enc.audio.unwrap_or(0) > 0;
        let mut profiles = Vec::new();
        for (suffix, name, stream, with_audio) in [
            ("main", "mainStream", enc.main_stream, has_audio),
            ("sub", "subStream", enc.sub_stream, false),
        ] {
            let Some(stream) = stream else { continue };
            let (w, h) = parse_resolution(&stream);
            let encoding = parse_video_encoding(stream.video_type.as_deref());
            profiles.push(MediaProfile {
                token: format!("{channel}_{suffix}"),
                name: name.to_owned(),
                stream_uri: None,
                snapshot_uri: None,
                video: Some(VideoConfig {
                    encoding,
                    width: w,
                    height: h,
                    framerate: stream.frame_rate.unwrap_or(0) as f64,
                    bitrate_kbps: stream.bit_rate,
                    quality: None,
                    gov_length: stream.gop,
                    h264_profile: stream.profile,
                }),
                audio: with_audio.then_some(AudioConfig {
                    encoding: AudioEncoding::AAC,
                    sample_rate: None,
                    bitrate_kbps: None,
                }),
            });
        }
        Ok(profiles)
    }

    /// Reads the raw Reolink `Enc` configuration and advertised per-stream GOP bounds.
    pub fn get_enc_state(&self, channel: u32) -> anyhow::Result<ReolinkEncState> {
        let param = serde_json::json!({ "channel": channel });
        let rsp = match self.api_call_action("GetEnc", 1, Some(param.clone())) {
            Ok(rsp)
                if rsp
                    .value
                    .as_ref()
                    .and_then(|v| v.get("Enc"))
                    .is_some_and(Value::is_object) =>
            {
                rsp
            }
            Err(err @ ReolinkHttpError::Transport(_)) => return Err(err.into_anyhow()),
            _ => self
                .api_call_action("GetEnc", 0, Some(param))
                .map_err(ReolinkHttpError::into_anyhow)?,
        };
        let raw_enc = rsp
            .value
            .as_ref()
            .and_then(|v| v.get("Enc"))
            .filter(|v| v.is_object())
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("no Enc object in GetEnc response"))?;
        let ranges = rsp.range.as_ref().and_then(|r| r.get("Enc"));
        let main_gop_range = find_reolink_gop_range(ranges, &raw_enc, "mainStream");
        let sub_gop_range = find_reolink_gop_range(ranges, &raw_enc, "subStream");
        Ok(ReolinkEncState {
            raw_enc,
            main_gop_range,
            sub_gop_range,
        })
    }

    /// Writes a full Reolink `Enc` payload via `SetEnc`.
    pub fn set_enc_raw(&self, enc: Value) -> anyhow::Result<()> {
        anyhow::ensure!(enc.is_object(), "Reolink SetEnc payload must be an object");
        self.api_call("SetEnc", Some(serde_json::json!({ "Enc": enc })))?;
        Ok(())
    }

    fn get_enc_with_retry(&self, channel: u32) -> anyhow::Result<Vec<MediaProfile>> {
        let mut last_error = None;

        for attempt in 1..=GET_ENC_ATTEMPTS {
            match self.get_enc(channel) {
                Ok(profiles) if profiles.iter().any(|profile| profile.name == "mainStream") => {
                    return Ok(profiles);
                }
                Ok(_) => {
                    tracing::debug!(
                        ip = %self.ip,
                        channel,
                        attempt,
                        "Reolink GetEnc missing mainStream; retrying"
                    );
                    last_error = Some(anyhow::anyhow!(
                        "GetEnc returned no main stream profile on attempt {attempt}"
                    ));
                }
                Err(error) => {
                    tracing::debug!(
                        ip = %self.ip,
                        channel,
                        attempt,
                        %error,
                        "Reolink GetEnc attempt failed"
                    );
                    last_error = Some(error.context(format!("GetEnc attempt {attempt}")));
                }
            }

            if attempt < GET_ENC_ATTEMPTS {
                std::thread::sleep(GET_ENC_RETRY_DELAY);
            }
        }

        Err(last_error.expect("GetEnc retry loop always makes at least one attempt"))
    }

    pub fn get_osd(&self, channel: u32) -> anyhow::Result<String> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetOsd", Some(param))?;
        let osd: RspOsd = serde_json::from_value(value.get("Osd").cloned().unwrap_or_default())?;
        osd.osd_channel
            .and_then(|c| c.name)
            .ok_or_else(|| anyhow::anyhow!("no name in GetOsd"))
    }

    pub fn get_audio_cfg(&self, channel: u32) -> anyhow::Result<AudioConfig> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetAudioCfg", Some(param))?;
        let cfg = value.get("AudioCfg").cloned().unwrap_or_default();

        let encoding_str = cfg.get("audioType").and_then(|v| v.as_str()).unwrap_or("");
        let encoding = match encoding_str.to_ascii_lowercase().as_str() {
            "aac" => AudioEncoding::AAC,
            "g711a" | "g711u" | "g.711" => AudioEncoding::G711,
            "g726" => AudioEncoding::G726,
            other if !other.is_empty() => AudioEncoding::Unknown(other.to_string()),
            _ => AudioEncoding::AAC,
        };

        Ok(AudioConfig {
            encoding,
            sample_rate: cfg
                .get("sampleRate")
                .and_then(|v| v.as_u64())
                .and_then(normalize_reolink_sample_rate),
            bitrate_kbps: cfg
                .get("bitRate")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32),
        })
    }

    #[cfg(test)]
    pub(crate) fn get_doorbell_capabilities(
        &self,
        channel: u32,
        username: &str,
    ) -> anyhow::Result<ReolinkDoorbellCapabilities> {
        let ability = self.get_ability_for_channel(username, channel)?;
        Ok(self.get_doorbell_capabilities_with_ability(channel, Some(ability)))
    }

    fn get_doorbell_capabilities_with_ability(
        &self,
        channel: u32,
        ability: Option<CameraCapabilities>,
    ) -> ReolinkDoorbellCapabilities {
        let events = self
            .api_call("GetEvents", Some(serde_json::json!({ "channel": channel })))
            .ok();
        let visitor_events = events.as_ref().is_some_and(|events| {
            let data = events.get("Events").unwrap_or(events);
            reply_channel_matches(events, channel)
                && reply_channel_matches(data, channel)
                && data
                    .get("visitor")
                    .filter(|visitor| reply_channel_matches(visitor, channel))
                    .and_then(|value| value.get("support"))
                    .and_then(Value::as_u64)
                    .is_some_and(|permit| permit != 0)
        });
        let audio_reply = self
            .api_call(
                "GetAudioCfg",
                Some(serde_json::json!({ "channel": channel })),
            )
            .ok();
        let audio_config = audio_reply.as_ref().and_then(|reply| {
            reply.get("AudioCfg").filter(|cfg| {
                reply_channel_matches(reply, channel) && reply_channel_matches(cfg, channel)
            })
        });
        let volume = |name: &str| {
            audio_config
                .and_then(|cfg| cfg.get(name))
                .and_then(Value::as_u64)
                .and_then(|value| u8::try_from(value).ok())
        };
        let visitor_volume = volume("visitorVolume");
        let talk_and_reply_volume = volume("talkAndReplyVolume");
        let visitor_loudspeaker = audio_config
            .and_then(|cfg| cfg.get("visitorLoudspeaker"))
            .and_then(Value::as_u64)
            .map(|value| value != 0);
        let auto_reply = self
            .api_call(
                "GetAutoReply",
                Some(serde_json::json!({ "channel": channel })),
            )
            .ok()
            .is_some_and(|reply| {
                reply_channel_matches(&reply, channel)
                    && reply.get("AutoReply").is_some_and(|config| {
                        config.is_object() && reply_channel_matches(config, channel)
                    })
            });
        let assets = self.get_audio_assets(channel);
        let hardwired_chime = self.hardwired_chime_supported(channel);
        let has_doorbell_evidence = visitor_events
            || auto_reply
            || visitor_volume.is_some()
            || talk_and_reply_volume.is_some()
            || visitor_loudspeaker.is_some()
            || assets.chime
            || assets.quick_replies
            || hardwired_chime;
        let doorbell_led = has_doorbell_evidence && self.doorbell_led_supported(channel);
        ReolinkDoorbellCapabilities {
            visitor_events,
            auto_reply,
            doorbell_led,
            chime_settings: assets.chime,
            hardwired_chime,
            visitor_volume,
            talk_and_reply_volume,
            visitor_loudspeaker,
            audio: ability.as_ref().is_some_and(|a| a.audio) || self.enc_reports_audio(channel),
            talkback: ability.is_some_and(|a| a.two_way_audio),
            ..assets
        }
    }

    pub(crate) fn get_audio_output_capabilities(
        &self,
        channel: u32,
        username: &str,
    ) -> ReolinkDoorbellCapabilities {
        let ability = self.get_ability_for_channel(username, channel).ok();
        self.get_doorbell_capabilities_with_ability(channel, ability)
    }

    fn enc_reports_audio(&self, channel: u32) -> bool {
        self.api_call("GetEnc", Some(serde_json::json!({ "channel": channel })))
            .ok()
            .and_then(|value| value.get("Enc").cloned())
            .and_then(|enc| serde_json::from_value::<RspEnc>(enc).ok())
            .is_some_and(|enc| enc.audio.unwrap_or(0) > 0)
    }

    fn get_audio_assets(&self, channel: u32) -> ReolinkDoorbellCapabilities {
        let files = self
            .api_call(
                "GetAudioFileList",
                Some(serde_json::json!({ "channel": channel })),
            )
            .ok();
        let files = files
            .as_ref()
            .and_then(|value| channel_inventory(value, "AudioFileList", channel));
        let quick_replies = files
            .and_then(|value| value.get("supportAudioPlay"))
            .and_then(Value::as_u64)
            .is_some_and(|permit| permit != 0);
        let quick_reply_assets = if quick_replies {
            doorbell_assets(
                files.and_then(|value| value.get("audioFile")),
                true,
                channel,
            )
        } else {
            Vec::new()
        };
        let chimes = self
            .api_call(
                "GetDingDongList",
                Some(serde_json::json!({ "channel": channel })),
            )
            .ok();
        let chime_assets = doorbell_assets(
            chimes
                .as_ref()
                .and_then(|value| channel_inventory(value, "DingDongList", channel))
                .and_then(|list| list.get("dingDong")),
            false,
            channel,
        );
        let chime = !chime_assets.is_empty();

        ReolinkDoorbellCapabilities {
            quick_replies,
            quick_reply_assets,
            chime,
            chime_assets,
            ..ReolinkDoorbellCapabilities::default()
        }
    }

    pub fn get_image(&self, channel: u32) -> anyhow::Result<ImagingSettings> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetImage", Some(param))?;
        let img: RspImage =
            serde_json::from_value(value.get("Image").cloned().unwrap_or_default())?;
        Ok(ImagingSettings {
            brightness: img.bright.map(|v| v as f64),
            contrast: img.contrast.map(|v| v as f64),
            saturation: img.saturation.map(|v| v as f64),
            sharpness: img.sharpen.map(|v| v as f64),
            ir_cut_filter: None,
            backlight_compensation: None,
            wide_dynamic_range: None,
            image_stabilization: None,
        })
    }

    pub fn get_ir_lights(&self, channel: u32) -> anyhow::Result<IrCutMode> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetIrLights", Some(param))?;
        let ir: RspIrLights =
            serde_json::from_value(value.get("IrLights").cloned().unwrap_or_default())?;
        Ok(match ir.state.as_deref() {
            Some("Auto") | Some("auto") => IrCutMode::Auto,
            Some("On") | Some("on") => IrCutMode::On,
            Some("Off") | Some("off") => IrCutMode::Off,
            _ => IrCutMode::Auto,
        })
    }

    pub fn get_ptz_presets(&self, channel: u32) -> anyhow::Result<Vec<PtzPreset>> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetPtzPreset", Some(param))?;

        let arr = value
            .get("PtzPreset")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut presets = Vec::new();
        for item in arr {
            let p: RspPtzPreset = serde_json::from_value(item)?;
            if p.enable.unwrap_or(0) > 0 {
                presets.push(PtzPreset {
                    token: p.id.unwrap_or(0).to_string(),
                    name: p.name,
                });
            }
        }
        Ok(presets)
    }

    pub fn get_ability(&self, username: &str) -> anyhow::Result<CameraCapabilities> {
        self.get_ability_for_channel(username, 0)
    }

    fn get_ability_for_channel(
        &self,
        username: &str,
        channel: u32,
    ) -> anyhow::Result<CameraCapabilities> {
        let param = serde_json::json!({
            "User": { "userName": username }
        });
        let value = self.api_call("GetAbility", Some(param))?;
        let ability = value.get("Ability").cloned().unwrap_or_default();

        let has = |key: &str| -> bool {
            ability
                .get(key)
                .and_then(|v| v.get("permit"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                > 0
        };

        let channel_ability = ability
            .get("abilityChn")
            .and_then(Value::as_array)
            .and_then(|entries| {
                let channel_is_labeled = |entry: &Value| {
                    entry.get("channel").is_some() || entry.get("channelId").is_some()
                };
                entries
                    .iter()
                    .find(|entry| {
                        channel_is_labeled(entry) && reply_channel_matches(entry, channel)
                    })
                    .or_else(|| {
                        entries
                            .get(channel as usize)
                            .filter(|entry| !channel_is_labeled(entry))
                    })
            });
        let chn_has = |key: &str| -> bool {
            channel_ability
                .and_then(|ch| ch.get(key))
                .and_then(|v| v.get("permit"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
                > 0
        };

        let two_way_audio = talk_ability_enabled(&ability, channel_ability, channel);

        Ok(CameraCapabilities {
            ptz: has("ptz") || chn_has("ptz"),
            audio: chn_has("audioCfg") || has("audioCfg") || chn_has("audio"),
            events: has("alarm") || chn_has("alarm"),
            recording: has("record") || chn_has("recCfg"),
            analytics: chn_has("aiTrack") || chn_has("ai"),
            imaging: chn_has("image"),
            two_way_audio,
            quick_replies: Vec::new(),
            chimes: Vec::new(),
            talkback_duplex: TalkbackDuplexMode::Unknown,
            doorbell: DoorbellCapabilities::default(),
            talkback: super::TalkbackCapability::default(),
        })
    }

    pub fn get_ai_state(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetAiState", Some(param))
    }

    pub fn get_md_state(&self, channel: u32) -> anyhow::Result<bool> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetMdState", Some(param))?;
        let st: RspMdState = serde_json::from_value(value)?;
        Ok(st.state.unwrap_or(0) != 0)
    }

    pub fn get_isp(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetIsp", Some(param))?;
        Ok(value.get("Isp").cloned().unwrap_or_default())
    }

    pub fn set_isp(
        &self,
        channel: u32,
        day_night: Option<&str>,
        hdr: Option<u32>,
        exposure: Option<&str>,
        back_light: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut isp = serde_json::json!({ "channel": channel });
        if let Some(v) = day_night {
            isp["dayNight"] = Value::String(v.to_string());
        }
        if let Some(v) = hdr {
            isp["hdr"] = Value::from(v);
        }
        if let Some(v) = exposure {
            isp["exposure"] = Value::String(v.to_string());
        }
        if let Some(v) = back_light {
            isp["backLight"] = Value::String(v.to_string());
        }
        let param = serde_json::json!({ "Isp": isp });
        self.api_call("SetIsp", Some(param))?;
        Ok(())
    }

    pub fn set_image(
        &self,
        channel: u32,
        brightness: Option<u32>,
        contrast: Option<u32>,
        saturation: Option<u32>,
        sharpness: Option<u32>,
    ) -> anyhow::Result<()> {
        let mut img = serde_json::json!({ "channel": channel });
        if let Some(v) = brightness {
            img["bright"] = Value::from(v);
        }
        if let Some(v) = contrast {
            img["contrast"] = Value::from(v);
        }
        if let Some(v) = saturation {
            img["saturation"] = Value::from(v);
        }
        if let Some(v) = sharpness {
            img["sharpen"] = Value::from(v);
        }
        let param = serde_json::json!({ "Image": img });
        self.api_call("SetImage", Some(param))?;
        Ok(())
    }

    pub fn set_ir_lights(&self, channel: u32, mode: IrCutMode) -> anyhow::Result<()> {
        let state = match mode {
            IrCutMode::Auto => "Auto",
            IrCutMode::On => "On",
            IrCutMode::Off => "Off",
        };
        let param = serde_json::json!({
            "IrLights": { "channel": channel, "state": state }
        });
        self.api_call("SetIrLights", Some(param))?;
        Ok(())
    }

    pub fn set_osd(&self, channel: u32, name: &str) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "Osd": {
                "channel": channel,
                "osdChannel": { "enable": 1, "name": name }
            }
        });
        self.api_call("SetOsd", Some(param))?;
        Ok(())
    }

    pub fn get_rtsp_url(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetRtspUrl", Some(param))
    }

    pub fn get_white_led(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetWhiteLed", Some(param))?;
        Ok(value.get("WhiteLed").cloned().unwrap_or_default())
    }

    pub fn set_white_led(
        &self,
        channel: u32,
        state: u32,
        bright: Option<u32>,
        mode: Option<u32>,
    ) -> anyhow::Result<()> {
        let mut led = serde_json::json!({
            "channel": channel,
            "state": state,
        });
        if let Some(v) = bright {
            led["bright"] = Value::from(v);
        }
        if let Some(v) = mode {
            led["mode"] = Value::from(v);
        }
        let param = serde_json::json!({ "WhiteLed": led });
        self.api_call("SetWhiteLed", Some(param))?;
        Ok(())
    }

    pub fn get_power_led(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetPowerLed", Some(param))?;
        Ok(value.get("PowerLed").cloned().unwrap_or_default())
    }

    pub fn set_power_led(&self, channel: u32, state: &str) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "PowerLed": { "channel": channel, "state": state }
        });
        self.api_call("SetPowerLed", Some(param))?;
        Ok(())
    }

    pub fn get_state_light(&self) -> anyhow::Result<Value> {
        let value = self.api_call("GetStateLight", None)?;
        Ok(value.get("stateLight").cloned().unwrap_or_default())
    }

    pub fn set_state_light(&self, enable: bool) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "stateLight": { "enable": if enable { 1 } else { 0 } }
        });
        self.api_call("SetStateLight", Some(param))?;
        Ok(())
    }

    pub fn get_auto_focus(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetAutoFocus", Some(param))?;
        Ok(value.get("AutoFocus").cloned().unwrap_or_default())
    }

    /// `disable=true` turns auto-focus off.
    pub fn set_auto_focus(&self, channel: u32, disable: bool) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "AutoFocus": { "channel": channel, "disable": if disable { 1 } else { 0 } }
        });
        self.api_call("SetAutoFocus", Some(param))?;
        Ok(())
    }

    pub fn get_zoom_focus(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetZoomFocus", Some(param))?;
        Ok(value.get("ZoomFocus").cloned().unwrap_or_default())
    }

    /// `op` should be `"ZoomPos"` or `"FocusPos"`.
    pub fn start_zoom_focus(&self, channel: u32, op: &str, pos: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "ZoomFocus": { "channel": channel, "op": op, "pos": pos }
        });
        self.api_call("StartZoomFocus", Some(param))?;
        Ok(())
    }

    fn get_alarm_raw(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({
            "Alarm": { "channel": channel, "type": "md" }
        });
        let value = self.api_call("GetAlarm", Some(param))?;
        Ok(value.get("Alarm").cloned().unwrap_or_default())
    }

    pub fn get_alarm(&self, channel: u32) -> anyhow::Result<Value> {
        let mut alarm = self.get_alarm_raw(channel)?;
        compact_motion_alarm(&mut alarm);
        Ok(alarm)
    }

    pub fn set_alarm(&self, channel: u32, enable: bool) -> anyhow::Result<()> {
        match self.set_alarm_http(channel, enable) {
            Ok(()) => Ok(()),
            Err(http_error) => {
                if let Ok(channel_u8) = u8::try_from(channel)
                    && self.baichuan_fallback_available()
                {
                    let sensitivity = self
                        .md_alarm_default_sensitivity(channel)
                        .or_else(|| {
                            self.baichuan_motion_detect(channel_u8)
                                .ok()
                                .flatten()
                                .map(|cfg| cfg.sensitivity)
                        })
                        .unwrap_or(50);
                    if self
                        .baichuan_set_motion_detect(channel_u8, enable, sensitivity)
                        .is_ok()
                    {
                        return Ok(());
                    }
                }
                Err(http_error)
            }
        }
    }

    fn set_alarm_http(&self, channel: u32, enable: bool) -> anyhow::Result<()> {
        let mut alarm = self.get_alarm_raw(channel)?;
        let settings = alarm
            .as_object_mut()
            .ok_or_else(|| anyhow::anyhow!("camera did not return motion alarm configuration"))?;
        settings.insert("channel".to_owned(), channel.into());
        settings.insert("type".to_owned(), "md".into());
        settings.insert("enable".to_owned(), u32::from(enable).into());
        let param = serde_json::json!({ "Alarm": alarm });
        self.api_call("SetAlarm", Some(param))?;
        Ok(())
    }

    /// Returns detector enablement rather than current motion activity.
    ///
    /// Returns `Ok(None)` when the camera responds cleanly to `GetMdAlarm`
    /// without exposing a top-level boolean enable toggle.
    pub fn motion_enable_state(&self, channel: u32) -> anyhow::Result<Option<bool>> {
        let alarm = self.get_alarm_raw(channel);
        if let Ok(ref value) = alarm
            && let Some(enabled) = parse_enable_flag(value)
        {
            return Ok(Some(enabled));
        }
        let md_alarm = self.get_md_alarm_raw(channel);
        if let Ok(ref value) = md_alarm
            && let Some(enabled) = parse_enable_flag(value)
        {
            return Ok(Some(enabled));
        }
        if let Ok(channel_u8) = u8::try_from(channel)
            && self.baichuan_fallback_available()
        {
            match self.baichuan_motion_detect(channel_u8) {
                Ok(Some(cfg)) => return Ok(Some(cfg.enabled)),
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(
                        ip = %self.ip,
                        channel,
                        alarm = ?alarm.as_ref().map(|v| serde_json::to_string(v).unwrap_or_default()).map_err(|e| e.to_string()),
                        md_alarm = ?md_alarm.as_ref().map(|v| {
                            let mut copy = v.clone();
                            compact_motion_alarm(&mut copy);
                            serde_json::to_string(&copy).unwrap_or_default()
                        }).map_err(|e| e.to_string()),
                        %error,
                        "Reolink Baichuan motion_detect fallback failed",
                    );
                }
            }
        }
        if md_alarm.is_ok() {
            return Ok(None);
        }
        anyhow::bail!("camera did not report a valid motion enable state")
    }

    /// Returns detector enablement rather than the current motion activity.
    pub fn motion_enabled(&self, channel: u32) -> anyhow::Result<bool> {
        self.motion_enable_state(channel)?
            .ok_or_else(|| anyhow::anyhow!("camera does not expose a boolean motion enable toggle"))
    }

    fn get_md_alarm_raw(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetMdAlarm", Some(param))?;
        Ok(value.get("MdAlarm").cloned().unwrap_or_default())
    }

    pub fn get_md_alarm(&self, channel: u32) -> anyhow::Result<Value> {
        let mut md_alarm = self.get_md_alarm_raw(channel)?;
        compact_motion_alarm(&mut md_alarm);
        Ok(md_alarm)
    }

    fn md_alarm_default_sensitivity(&self, channel: u32) -> Option<u32> {
        let md_alarm = self.get_md_alarm_raw(channel).ok()?;
        md_alarm
            .get("newSens")
            .and_then(|sens| sens.get("sensDef"))
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
    }

    const fn baichuan_fallback_available(&self) -> bool {
        self.credentials.is_some() && (!self.ip.is_loopback() || self.baichuan_port_configured)
    }

    fn baichuan_motion_detect(&self, channel: u8) -> anyhow::Result<Option<MotionDetectConfig>> {
        self.baichuan_motion_command(AlarmCommand::GetMotionDetect { channel }, true)
    }

    fn baichuan_set_motion_detect(
        &self,
        channel: u8,
        enabled: bool,
        sensitivity: u32,
    ) -> anyhow::Result<()> {
        self.baichuan_motion_command(
            AlarmCommand::SetMotionDetect(MotionDetectConfig {
                channel,
                enabled,
                sensitivity,
            }),
            false,
        )
        .map(|_| ())
    }

    fn baichuan_motion_command(
        &self,
        command: AlarmCommand,
        expect_read: bool,
    ) -> anyhow::Result<Option<MotionDetectConfig>> {
        const BAICHUAN_MOTION_TIMEOUT: Duration = Duration::from_millis(2_000);
        // Match reo-proto's default receive capacity because 4K models include >16 KiB motion grids.
        const BAICHUAN_MOTION_READ_CHUNK_BYTES: usize = 64 * 1024;
        const BAICHUAN_MOTION_MAX_BYTES: usize = reo_proto::TCP_RECV_BUF_SIZE;

        let Some((username, password)) = self.credentials.as_ref() else {
            anyhow::bail!("Reolink credentials are unavailable");
        };
        if username.len() > reo_proto::USERNAME_CAP || password.len() > reo_proto::PASSWORD_CAP {
            anyhow::bail!("Reolink credentials exceed Baichuan limit");
        }
        let now = Instant::now();
        let deadline = self.deadline.map_or_else(
            || now + BAICHUAN_MOTION_TIMEOUT,
            |limit| limit.min(now + BAICHUAN_MOTION_TIMEOUT),
        );
        let remaining = deadline.saturating_duration_since(now);
        anyhow::ensure!(
            !remaining.is_zero(),
            "Reolink Baichuan motion request expired"
        );
        let addr = SocketAddr::new(self.ip, self.baichuan_port);
        let mut socket = TcpStream::connect_timeout(&addr, remaining)?;
        let mut session = BcSession::new(
            BcSessionConfig {
                keepalive_channel: 0,
                ..BcSessionConfig::default_client()
            },
            now,
        );
        session.handle_input(BcInput::Command(Command::Login(LoginParams::new(
            username,
            password,
            EncryptionMode::BcEncrypt,
        ))))?;
        exchange_baichuan_motion(
            &mut socket,
            &mut session,
            command,
            expect_read,
            deadline,
            BAICHUAN_MOTION_READ_CHUNK_BYTES,
            BAICHUAN_MOTION_MAX_BYTES,
        )
    }

    pub fn set_md_alarm(&self, channel: u32, sensitivity: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "MdAlarm": {
                "channel": channel,
                "useNewSens": 1,
                "newSens": { "sensDef": sensitivity }
            }
        });
        self.api_call("SetMdAlarm", Some(param))?;
        Ok(())
    }

    pub fn get_ai_alarm(&self, channel: u32, ai_type: &str) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel, "ai_type": ai_type });
        let value = self.api_call("GetAiAlarm", Some(param))?;
        Ok(value.get("AiAlarm").cloned().unwrap_or_default())
    }

    pub fn set_ai_alarm(
        &self,
        channel: u32,
        ai_type: &str,
        sensitivity: u32,
    ) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "AiAlarm": {
                "channel": channel,
                "ai_type": ai_type,
                "sensitivity": sensitivity,
            }
        });
        self.api_call("SetAiAlarm", Some(param))?;
        Ok(())
    }

    pub fn get_audio_alarm(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetAudioAlarmV20", Some(param))?;
        Ok(value)
    }

    pub fn set_audio_alarm(&self, channel: u32, enable: bool) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "Audio": {
                "enable": if enable { 1 } else { 0 },
                "schedule": { "channel": channel }
            }
        });
        self.api_call("SetAudioAlarmV20", Some(param))?;
        Ok(())
    }

    pub fn get_ai_cfg(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetAiCfg", Some(param))?;
        Ok(value)
    }

    pub fn set_ai_cfg(
        &self,
        channel: u32,
        ai_track: bool,
        smart_track: bool,
    ) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "channel": channel,
            "aiTrack": if ai_track { 1 } else { 0 },
            "bSmartTrack": if smart_track { 1 } else { 0 },
        });
        self.api_call("SetAiCfg", Some(param))?;
        Ok(())
    }

    pub fn get_ptz_patrol(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetPtzPatrol", Some(param))?;
        Ok(value.get("PtzPatrol").cloned().unwrap_or_default())
    }

    pub fn start_patrol(&self, channel: u32, id: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "channel": channel,
            "op": "StartPatrol",
            "id": id,
            "speed": 32,
        });
        self.api_call("PtzCtrl", Some(param))?;
        Ok(())
    }

    pub fn stop_patrol(&self, channel: u32, id: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "channel": channel,
            "op": "StopPatrol",
            "id": id,
            "speed": 32,
        });
        self.api_call("PtzCtrl", Some(param))?;
        Ok(())
    }

    pub fn get_ptz_guard(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetPtzGuard", Some(param))?;
        Ok(value.get("PtzGuard").cloned().unwrap_or_default())
    }

    pub fn set_ptz_guard(
        &self,
        channel: u32,
        enable: bool,
        preset_cmd: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut guard = serde_json::json!({
            "channel": channel,
            "benable": if enable { 1 } else { 0 },
        });
        if let Some(cmd) = preset_cmd {
            guard["cmdStr"] = Value::String(cmd.to_string());
        }
        let param = serde_json::json!({ "PtzGuard": guard });
        self.api_call("SetPtzGuard", Some(param))?;
        Ok(())
    }

    pub fn get_ptz_cur_pos(&self, channel: u32) -> anyhow::Result<(f64, f64)> {
        let param = serde_json::json!({
            "PtzCurPos": { "channel": channel }
        });
        let value = self.api_call("GetPtzCurPos", Some(param))?;
        let pos: RspPtzCurPos =
            serde_json::from_value(value.get("PtzCurPos").cloned().unwrap_or_default())?;
        Ok((pos.ppos.unwrap_or(0.0), pos.tpos.unwrap_or(0.0)))
    }

    pub fn goto_preset(&self, channel: u32, preset_id: u32, speed: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "channel": channel,
            "op": "ToPos",
            "id": preset_id,
            "speed": speed,
        });
        self.api_call("PtzCtrl", Some(param))?;
        Ok(())
    }

    pub fn audio_alarm_play(&self, channel: u32, duration: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "alarm_mode": "times",
            "channel": channel,
            "times": duration,
        });
        self.api_call("AudioAlarmPlay", Some(param))?;
        Ok(())
    }

    pub fn audio_alarm_stop(&self, channel: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "alarm_mode": "manul",
            "channel": channel,
            "manual_switch": 0,
        });
        self.api_call("AudioAlarmPlay", Some(param))?;
        Ok(())
    }

    pub fn quick_reply_play(&self, channel: u32, file_id: &str) -> anyhow::Result<()> {
        let id = file_id
            .parse::<u64>()
            .map_or_else(|_| Value::String(file_id.to_owned()), Value::from);
        let param = serde_json::json!({
            "channel": channel,
            "id": id,
        });
        self.api_call("QuickReplyPlay", Some(param))?;
        Ok(())
    }

    pub fn ding_dong_play(&self, channel: u32, chime_id: &str) -> anyhow::Result<()> {
        let id = chime_id
            .parse::<u64>()
            .map_or_else(|_| Value::String(chime_id.to_owned()), Value::from);
        let param = serde_json::json!({
            "channel": channel,
            "id": id,
            "option": 4,
            "musicId": 0,
        });
        self.api_call("DingDongOpt", Some(param))?;
        Ok(())
    }

    pub fn get_hdd_info(&self) -> anyhow::Result<Value> {
        self.api_call("GetHddInfo", None)
    }

    pub fn get_manual_rec(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetManualRec", Some(param))
    }

    pub fn set_manual_rec(&self, channel: u32, enable: bool) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "Rec": {
                "channel": channel,
                "enable": if enable { 1 } else { 0 },
            }
        });
        self.api_call("SetManualRec", Some(param))?;
        Ok(())
    }

    /// Times are in Reolink format: `{"year":2024,"mon":1,"day":15,"hour":0,"min":0,"sec":0}`.
    pub fn search(
        &self,
        channel: u32,
        start_time: Value,
        end_time: Value,
    ) -> anyhow::Result<Value> {
        let param = serde_json::json!({
            "Search": {
                "channel": channel,
                "onlyStatus": 0,
                "streamType": "main",
                "StartTime": start_time,
                "EndTime": end_time,
            }
        });
        self.api_call("Search", Some(param))
    }

    pub fn get_push(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetPushV20", Some(param))
    }

    pub fn set_push(&self, channel: u32, enable: bool) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "Push": {
                "enable": if enable { 1 } else { 0 },
                "schedule": { "channel": channel }
            }
        });
        self.api_call("SetPushV20", Some(param))?;
        Ok(())
    }

    pub fn get_email(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetEmailV20", Some(param))
    }

    pub fn get_ftp(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetFtpV20", Some(param))
    }

    pub fn get_rec(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetRecV20", Some(param))
    }

    pub fn get_webhook(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("GetWebHook", Some(param))
    }

    pub fn set_webhook(
        &self,
        channel: u32,
        index: u32,
        url: &str,
        enable: bool,
    ) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "WebHook": {
                "channel": channel,
                "index": index,
                "hookUrl": url,
                "indexEnable": if enable { 1 } else { 0 },
            }
        });
        self.api_call("SetWebHook", Some(param))?;
        Ok(())
    }

    pub fn test_webhook(&self, channel: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({ "channel": channel });
        self.api_call("TestWebHook", Some(param))?;
        Ok(())
    }

    pub fn get_mask(&self, channel: u32) -> anyhow::Result<Value> {
        let param = serde_json::json!({ "channel": channel });
        let value = self.api_call("GetMask", Some(param))?;
        Ok(value.get("Mask").cloned().unwrap_or_default())
    }

    pub fn set_mask(&self, channel: u32, enable: bool) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "Mask": { "channel": channel, "enable": if enable { 1 } else { 0 } }
        });
        self.api_call("SetMask", Some(param))?;
        Ok(())
    }

    pub fn get_channel_status(&self) -> anyhow::Result<Value> {
        self.api_call("GetChannelstatus", None)
    }

    pub fn get_time(&self) -> anyhow::Result<Value> {
        self.api_call("GetTime", None)
    }

    pub fn get_ntp(&self) -> anyhow::Result<Value> {
        self.api_call("GetNtp", None)
    }

    pub fn set_ntp(&self, server: &str, port: u16) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "Ntp": {
                "enable": 1,
                "server": server,
                "port": port,
            }
        });
        self.api_call("SetNtp", Some(param))?;
        Ok(())
    }

    pub fn reboot(&self) -> anyhow::Result<()> {
        self.api_call("Reboot", None)?;
        Ok(())
    }

    /// Returns JPEG bytes.
    pub fn snap(&self, channel: u32) -> anyhow::Result<Vec<u8>> {
        let mut url = format!("{}?cmd=Snap&channel={}", self.base_url, channel);
        if let Some(token) = &self.token {
            url.push_str("&token=");
            url.push_str(token);
        }
        let response = self.client.get(&url).call().map_err(|error| {
            tracing::debug!(
                ip = %self.ip,
                channel,
                reason = classify_ureq_error(&error),
                "Reolink snapshot HTTP request failed"
            );
            anyhow::anyhow!("Snap failed: {}", classify_ureq_error(&error))
        })?;
        if !response.status().is_success() {
            anyhow::bail!("Snap failed: HTTP {}", response.status());
        }
        let mut body = response.into_body();
        body.read_to_vec().map_err(|error| {
            anyhow::anyhow!("Snap body read failed: {}", classify_ureq_error(&error))
        })
    }

    pub fn ptz_ctrl(&self, channel: u32, op: PtzOp, speed: u32) -> anyhow::Result<()> {
        let param = serde_json::json!({
            "channel": channel,
            "op": op.as_str(),
            "speed": speed,
        });
        self.api_call("PtzCtrl", Some(param))?;
        Ok(())
    }

    pub fn connect(config: &CameraConfig) -> anyhow::Result<(Self, Camera)> {
        let mut client = Self::new_with_http_port(config.ip, config.http_port);
        client.login(&config.username, &config.password)?;

        let mut dev_info = client.get_dev_info().unwrap_or_default();
        dev_info.p2p_uid = client.get_p2p_uid().ok();
        let ports = client.get_net_port().unwrap_or_default();
        let mac = client.get_local_link().ok();
        let mut profiles = client.get_enc_with_retry(0)?;
        let hostname = client.get_osd(0).ok();
        let image_settings = client.get_image(0).ok();
        let ir_mode = client.get_ir_lights(0).ok();
        let presets = client.get_ptz_presets(0).unwrap_or_default();
        let mut capabilities = client.get_ability(&config.username).unwrap_or_default();
        let doorbell = client.get_doorbell_capabilities_with_ability(0, Some(capabilities.clone()));
        tracing::debug!(
            visitor_events = doorbell.visitor_events,
            talkback = doorbell.talkback,
            quick_replies = doorbell.quick_replies,
            auto_reply = doorbell.auto_reply,
            chime = doorbell.chime,
            "Reolink doorbell capabilities"
        );
        doorbell.apply_audio_assets(&mut capabilities);

        if profiles
            .first()
            .is_some_and(|profile| profile.audio.is_some())
            && let Ok(audio) = client.get_audio_cfg(0)
            && let Some(main) = profiles.first_mut()
        {
            main.audio = Some(audio);
        }

        for profile in &profiles {
            if let Some(ref v) = profile.video {
                tracing::debug!(
                    ip = %config.ip,
                    stream = %profile.name,
                    encoding = ?v.encoding,
                    resolution = format_args!("{}x{}", v.width, v.height),
                    framerate = v.framerate,
                    bitrate_kbps = ?v.bitrate_kbps,
                    gop = ?v.gov_length,
                    "Reolink GetEnc profile",
                );
            }
        }

        let imaging = match (image_settings, ir_mode) {
            (Some(mut img), ir) => {
                img.ir_cut_filter = ir;
                Some(img)
            }
            (None, Some(ir)) => Some(ImagingSettings {
                brightness: None,
                contrast: None,
                saturation: None,
                sharpness: None,
                ir_cut_filter: Some(ir),
                backlight_compensation: None,
                wide_dynamic_range: None,
                image_stabilization: None,
            }),
            (None, None) => None,
        };

        let ptz = if capabilities.ptz || !presets.is_empty() {
            Some(PtzInfo {
                continuous_move: true,
                absolute_move: false,
                relative_move: false,
                home_support: false,
                e_flip: false,
                reverse: false,
                presets,
                preset_tours: false,
                onvif: None,
            })
        } else {
            None
        };

        let camera = Camera {
            config: config.clone(),
            reported_manufacturer: dev_info.manufacturer.clone(),
            device: dev_info,
            hostname,
            mac_address: mac,
            ports,
            capabilities,
            event_service: None,
            profiles,
            is_reolink: true,
            ptz,
            imaging,
        };

        Ok((client, camera))
    }
}

fn exchange_baichuan_motion(
    socket: &mut TcpStream,
    session: &mut BcSession,
    command: AlarmCommand,
    expect_read: bool,
    deadline: Instant,
    chunk_bytes: usize,
    max_bytes: usize,
) -> anyhow::Result<Option<MotionDetectConfig>> {
    let mut buffer = vec![0; chunk_bytes];
    let mut received = 0;
    let mut requested = false;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        anyhow::ensure!(
            !remaining.is_zero(),
            "Reolink Baichuan motion request timed out"
        );
        match session.poll_output(&mut buffer)? {
            BcOutput::TcpSend { data } => {
                socket.set_write_timeout(Some(remaining))?;
                socket.write_all(data)?;
            }
            BcOutput::Event(BcEvent::LoggedIn(_)) if !requested => {
                session.handle_input(BcInput::Command(Command::Alarm(command)))?;
                requested = true;
            }
            BcOutput::Event(BcEvent::Alarm(AlertEvent::MotionDetect(cfg))) if expect_read => {
                return Ok(Some(cfg));
            }
            BcOutput::Event(BcEvent::Alarm(AlertEvent::MotionDetectAck)) if !expect_read => {
                return Ok(None);
            }
            BcOutput::Event(BcEvent::LoginFailed(status)) => {
                anyhow::bail!("Reolink Baichuan motion login failed (status={status:#x})")
            }
            BcOutput::Event(BcEvent::CommandFailed {
                msg_id,
                msg_num,
                status,
            }) => {
                anyhow::bail!(
                    "Reolink Baichuan motion command failed (msg_id={msg_id}, msg_num={msg_num}, status={status:#x})"
                )
            }
            BcOutput::Event(BcEvent::SessionTimeout) => {
                anyhow::bail!("Reolink Baichuan motion request timed out in session")
            }
            BcOutput::Event(_) => {}
            BcOutput::Timeout(_) => {
                anyhow::ensure!(
                    received < max_bytes,
                    "Reolink Baichuan motion response exceeded buffer bound"
                );
                let limit = chunk_bytes.min(max_bytes - received);
                socket.set_read_timeout(Some(remaining))?;
                let size = match socket.read(&mut buffer[..limit]) {
                    Ok(size) => size,
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error.into()),
                };
                anyhow::ensure!(size > 0, "Reolink Baichuan motion connection closed");
                received += size;
                session.handle_input(BcInput::TcpData(Instant::now(), &buffer[..size]))?;
            }
        }
    }
}

fn normalize_reolink_sample_rate(rate: u64) -> Option<u32> {
    let rate = u32::try_from(rate).ok()?;
    match rate {
        8 => Some(8_000),
        11 => Some(11_025),
        12 => Some(12_000),
        16 => Some(16_000),
        22 => Some(22_050),
        24 => Some(24_000),
        32 => Some(32_000),
        44 => Some(44_100),
        48 => Some(48_000),
        64 => Some(64_000),
        88 => Some(88_200),
        96 => Some(96_000),
        1_000.. => Some(rate),
        _ => None,
    }
}

fn parse_resolution(stream: &RspStreamEnc) -> (u32, u32) {
    if let (Some(w), Some(h)) = (stream.width, stream.height)
        && w > 0
        && h > 0
    {
        return (w, h);
    }
    if let Some(size) = &stream.size
        && let Some((w_str, h_str)) = size.split_once('*')
        && let (Ok(w), Ok(h)) = (w_str.trim().parse(), h_str.trim().parse())
    {
        return (w, h);
    }
    (0, stream.height.unwrap_or(0))
}

fn parse_video_encoding(codec: Option<&str>) -> VideoEncoding {
    match codec.map(str::trim) {
        Some(codec)
            if codec.eq_ignore_ascii_case("h264")
                || codec.eq_ignore_ascii_case("h.264")
                || codec.eq_ignore_ascii_case("avc") =>
        {
            VideoEncoding::H264
        }
        Some(codec)
            if codec.eq_ignore_ascii_case("h265")
                || codec.eq_ignore_ascii_case("h.265")
                || codec.eq_ignore_ascii_case("hevc") =>
        {
            VideoEncoding::H265
        }
        Some("") | None => VideoEncoding::H264,
        Some(codec) => VideoEncoding::Unknown(codec.to_string()),
    }
}

fn channel_inventory<'a>(value: &'a Value, key: &str, channel: u32) -> Option<&'a Value> {
    value.get(key).filter(|list| {
        reply_channel_matches(value, channel) && reply_channel_matches(list, channel)
    })
}

fn doorbell_assets(
    list: Option<&Value>,
    allow_numeric_ids: bool,
    channel: u32,
) -> Vec<(String, String)> {
    let Some(items) = list.and_then(Value::as_array) else {
        return Vec::new();
    };
    if items.len() > DOORBELL_ASSET_COUNT_MAX {
        return Vec::new();
    }
    let mut by_id = BTreeMap::new();
    for item in items {
        if !reply_channel_matches(item, channel) {
            continue;
        }
        let Some(raw_id) = item.get("id") else {
            continue;
        };
        let id = raw_id.as_str().map(str::to_owned).or_else(|| {
            allow_numeric_ids
                .then_some(raw_id)
                .and_then(Value::as_u64)
                .map(|number| number.to_string())
        });
        let Some(id) =
            id.filter(|id| !id.trim().is_empty() && id.len() <= DOORBELL_ASSET_TEXT_BYTES_MAX)
        else {
            continue;
        };
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.trim().is_empty() && name.len() <= DOORBELL_ASSET_TEXT_BYTES_MAX);
        // A repeated ID cannot safely identify an individual device or reply.
        by_id
            .entry(id)
            .and_modify(|entry| *entry = None)
            .or_insert(name);
    }
    by_id
        .into_iter()
        .filter_map(|(id, name)| Some((id, name?.to_owned())))
        .collect()
}

fn talk_ability_enabled(ability: &Value, channel_ability: Option<&Value>, channel: u32) -> bool {
    let channel_count = ability
        .get("abilityChn")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let channel_defines_talk =
        channel_ability.is_some_and(|ch| ch.get("talkCfg").is_some() || ch.get("talk").is_some());
    if channel_defines_talk {
        return talk_ability_permitted(channel_ability, "talkCfg")
            || talk_ability_permitted(channel_ability, "talk");
    }
    // Standalone single-channel cameras report talk capability at top level with ver > 0.
    channel == 0
        && channel_count <= 1
        && (talk_ability_permitted(Some(ability), "talkCfg")
            || talk_ability_permitted(Some(ability), "talk"))
}

fn talk_ability_permitted(entry: Option<&Value>, key: &str) -> bool {
    let Some(item) = entry.and_then(|value| value.get(key)) else {
        return false;
    };
    let permit = item.get("permit").and_then(Value::as_u64).unwrap_or(0) > 0;
    let version = item
        .get("ver")
        .and_then(Value::as_u64)
        .is_none_or(|ver| ver > 0);
    permit && version
}

fn reply_channel_matches(value: &Value, channel: u32) -> bool {
    ["channel", "channelId"].into_iter().all(|name| {
        value
            .get(name)
            .is_none_or(|label| label.as_u64() == Some(u64::from(channel)))
    })
}

fn parse_enable_flag(value: &Value) -> Option<bool> {
    match value.get("enable") {
        Some(Value::Bool(enabled)) => Some(*enabled),
        Some(Value::Number(enabled)) if enabled.as_u64() == Some(0) => Some(false),
        Some(Value::Number(enabled)) if enabled.as_u64() == Some(1) => Some(true),
        Some(Value::String(enabled)) => {
            let trimmed = enabled.trim();
            if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") {
                Some(true)
            } else if trimmed == "0" || trimmed.eq_ignore_ascii_case("false") {
                Some(false)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn compact_motion_alarm(value: &mut Value) {
    const MOTION_SCOPE_COMPACT_THRESHOLD: usize = 256;

    let Some(root) = value.as_object_mut() else {
        return;
    };
    let Some(scope) = root.get_mut("scope").and_then(Value::as_object_mut) else {
        return;
    };
    for key in ["area", "table"] {
        let Some(entry) = scope.get_mut(key) else {
            continue;
        };
        let Some(raw) = entry.as_str() else {
            continue;
        };
        if raw.len() < MOTION_SCOPE_COMPACT_THRESHOLD {
            continue;
        }
        if raw
            .bytes()
            .all(|byte| matches!(byte, b'0' | b'1' | b' ' | b'\n' | b'\r' | b'\t'))
        {
            let mut total = 0usize;
            let mut ones = 0usize;
            for byte in raw.bytes() {
                if byte == b'1' {
                    ones += 1;
                    total += 1;
                } else if byte == b'0' {
                    total += 1;
                }
            }
            let summary = if ones == total {
                "all_active"
            } else if ones == 0 {
                "none_active"
            } else {
                "partial"
            };
            *entry = serde_json::json!({
                "summary": summary,
                "length": total,
                "active_cells": ones,
                "inactive_cells": total - ones,
            });
        } else {
            *entry = serde_json::json!({
                "summary": "omitted",
                "length": raw.len(),
            });
        }
    }
}

fn find_reolink_gop_range(
    ranges: Option<&Value>,
    raw_enc: &Value,
    stream_key: &str,
) -> Option<ReolinkGopRange> {
    let entries = ranges?.as_array()?;
    let other_key = match stream_key {
        "mainStream" => "subStream",
        _ => "mainStream",
    };
    let mut best: Option<(u8, ReolinkGopRange)> = None;
    for entry in entries {
        let Some(range) = entry.get(stream_key).and_then(parse_reolink_gop_range) else {
            continue;
        };
        let target_score = stream_match_score(entry.get(stream_key), raw_enc.get(stream_key));
        if target_score == 0 {
            continue;
        }
        let other_score = stream_match_score(entry.get(other_key), raw_enc.get(other_key));
        let paired_score = target_score * 4 + other_score;
        if best.is_none_or(|(best_score, _)| paired_score > best_score) {
            best = Some((paired_score, range));
        }
    }
    best.map(|(_, range)| range)
}

fn stream_match_score(candidate: Option<&Value>, current: Option<&Value>) -> u8 {
    let (Some(cand), Some(curr)) = (candidate, current) else {
        return 0;
    };
    let size_matches = cand.get("size").and_then(Value::as_str).is_some()
        && cand.get("size").and_then(Value::as_str) == curr.get("size").and_then(Value::as_str);
    if !size_matches {
        return 0;
    }
    let cand_codec = cand
        .get("vType")
        .or_else(|| cand.get("videoType"))
        .and_then(Value::as_str);
    let curr_codec = curr
        .get("vType")
        .or_else(|| curr.get("videoType"))
        .and_then(Value::as_str);
    match (cand_codec, curr_codec) {
        (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => 2,
        (Some(_), Some(_)) => 0,
        _ => 1,
    }
}

fn parse_reolink_gop_range(stream: &Value) -> Option<ReolinkGopRange> {
    let gop = stream.get("gop")?;
    let min = u32::try_from(gop.get("min")?.as_u64()?).ok()?;
    let max = u32::try_from(gop.get("max")?.as_u64()?).ok()?;
    (min >= 1 && min <= max).then_some(ReolinkGopRange { min, max })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_audio_outputs_are_independent_of_selected_channel_talk_permission() {
        let server = rouille::Server::new("127.0.0.1:0", |request| {
            let command = request.get_param("cmd").unwrap();
            let value = match command.as_str() {
                "GetAbility" => serde_json::json!({"Ability": {"abilityChn": [
                    {"channel": 1, "talkCfg": {"permit": 1}},
                    {"channel": 0, "talkCfg": {"permit": 0}}
                ]}}),
                "GetAudioFileList" => serde_json::json!({"channel": 0, "AudioFileList": {
                    "supportAudioPlay": 1, "audioFile": [{"id": 2, "name": "Delivery"}]
                }}),
                "GetDingDongList" => serde_json::json!({"DingDongList": {"dingDong": [
                    {"id": "hall", "name": "Hallway", "channelId": 0},
                    {"id": "side", "name": "Side", "channelId": 1}
                ]}}),
                _ => return rouille::Response::empty_404(),
            };
            rouille::Response::json(
                &serde_json::json!([{"cmd": command, "code": 0, "value": value}]),
            )
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let client = ReolinkClient::new_with_http_port(Ipv4Addr::LOCALHOST.into(), Some(port));
        let [first, second] =
            [0, 1].map(|channel| client.get_audio_output_capabilities(channel, "operator"));
        stop.send(()).unwrap();
        worker.join().unwrap();
        assert!(!first.talkback);
        assert_eq!(first.quick_reply_assets, [("2".into(), "Delivery".into())]);
        assert_eq!(first.chime_assets, [("hall".into(), "Hallway".into())]);
        assert!(second.talkback);
        assert!(second.quick_reply_assets.is_empty());
        assert_eq!(second.chime_assets, [("side".into(), "Side".into())]);
    }

    #[test]
    fn motion_enablement_is_not_live_motion_and_toggle_preserves_alarm_fields() {
        use std::io::Read;
        use std::sync::{Arc, Mutex};
        let settings = Arc::new(Mutex::new(serde_json::json!({
            "channel": 0, "type": "md", "enable": 1,
            "sens": [{"id": 0, "sensitivity": 37}], "scope": {"area": "retained"}
        })));
        let captured = Arc::clone(&settings);
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            let command = request.get_param("cmd").unwrap_or_default();
            let mut body = String::new();
            request.data().unwrap().read_to_string(&mut body).unwrap();
            let body: serde_json::Value = serde_json::from_str(&body).unwrap();
            let value = match command.as_str() {
                "Login" => serde_json::json!({"Token": {"name": "fixture-token"}}),
                "GetMdState" => serde_json::json!({"state": 0}),
                "GetAlarm" => serde_json::json!({"Alarm": captured.lock().unwrap().clone()}),
                "SetAlarm" => {
                    *captured.lock().unwrap() = body[0]["param"]["Alarm"].clone();
                    serde_json::json!({})
                }
                _ => serde_json::json!({}),
            };
            rouille::Response::json(
                &serde_json::json!([{"cmd": command, "code": 0, "value": value}]),
            )
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let mut client =
            ReolinkClient::new_with_http_port("127.0.0.1".parse().unwrap(), Some(port));
        client.login("test", "test").unwrap();
        assert!(!client.get_md_state(0).unwrap());
        assert!(client.motion_enabled(0).unwrap());
        client.set_alarm(0, false).unwrap();
        let actual = client.motion_enabled(0).unwrap();
        let stored = settings.lock().unwrap().clone();
        stop.send(()).unwrap();
        worker.join().unwrap();
        assert!(!actual);
        assert_eq!(stored["sens"][0]["sensitivity"], 37);
        assert_eq!(stored["scope"]["area"], "retained");
    }

    #[test]
    fn cgi_rejects_oversize_redirect_and_unrelated_responses_without_echoing_private_data() {
        use std::sync::{Arc, atomic::AtomicUsize};

        const CANARY: &str = "fixture-credential+cgi&marker";
        let redirects = Arc::new(AtomicUsize::new(0));
        let queried_redirects = Arc::clone(&redirects);
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            if request.url() == "/redirected" {
                queried_redirects.fetch_add(1, Ordering::Relaxed);
                return rouille::Response::empty_404();
            }
            assert_eq!(request.get_param("token").as_deref(), Some(CANARY));
            let command = request.get_param("cmd").unwrap();
            match command.as_str() {
                "InvalidJson" => rouille::Response::text(format!("{CANARY}{}", "ä".repeat(130))),
                "WrongCommand" => rouille::Response::json(&serde_json::json!([
                    {"cmd": "OtherCommand", "code": 0, "value": {"token": CANARY}}
                ])),
                "MissingCommand" => rouille::Response::json(&serde_json::json!([
                    {"code": 0, "value": {"token": CANARY}}
                ])),
                "NullCommand" => rouille::Response::json(&serde_json::json!([
                    {"cmd": null, "code": 0, "value": {"token": CANARY}}
                ])),
                "PrivateError" => rouille::Response::json(&serde_json::json!([
                    {"cmd": command, "code": 1, "error": {"rspCode": 3, "detail": CANARY}}
                ])),
                "LargeResponse" => rouille::Response::from_data(
                    "application/json",
                    vec![b'x'; usize::try_from(CGI_RESPONSE_BYTES_MAX + 1).unwrap()],
                ),
                "Unavailable" => rouille::Response::text(CANARY).with_status_code(503),
                "Redirect" => rouille::Response::text(CANARY)
                    .with_status_code(307)
                    .with_unique_header("Location", "/redirected"),
                _ => rouille::Response::json(&serde_json::json!([
                    {"cmd": command, "code": 0, "value": {"verified": true}}
                ])),
            }
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let mut client =
            ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(port));
        client.token = Some(CANARY.to_owned());

        let errors = [
            "InvalidJson",
            "WrongCommand",
            "MissingCommand",
            "NullCommand",
            "PrivateError",
            "LargeResponse",
            "Redirect",
            "Unavailable",
        ]
        .map(|command| client.api_call(command, None).unwrap_err().to_string());
        let valid = client.api_call("ValidResponse", None).unwrap();
        stop.send(()).unwrap();
        worker.join().unwrap();
        assert!(errors[0].contains("invalid at line"));
        assert!(
            errors[1..4]
                .iter()
                .all(|error| error.contains("does not name the requested command"))
        );
        assert!(errors[4].contains("error code 3"));
        assert!(errors[5].contains("unavailable or too large"));
        assert!(errors[6].contains("status 307"));
        assert!(errors[7].contains("HTTP status 503"));
        assert!(errors.iter().all(|error| !error.contains(CANARY)));
        assert_eq!(redirects.load(Ordering::Relaxed), 0);
        assert_eq!(valid["verified"], true);
    }

    #[test]
    fn doorbell_probe_keeps_channel_specific_abilities_and_rejects_mismatched_evidence() {
        use std::io::Read;

        let server = rouille::Server::new("127.0.0.1:0", |request| {
            let command = request.get_param("cmd").unwrap();
            let mut body = String::new();
            request.data().unwrap().read_to_string(&mut body).unwrap();
            let body: Value = serde_json::from_str(&body).unwrap();
            let channel = body[0]["param"]["channel"].as_u64().unwrap_or_default();
            if command == "GetAudioFileList" || (channel == 3 && command == "GetEvents") {
                return rouille::Response::json(&serde_json::json!([{"cmd": command, "code": 1}]));
            }
            let value = match command.as_str() {
                "GetEvents" if channel == 0 => serde_json::json!({
                    "Events": {"visitor": {"channel": 0, "support": 1}},
                }),
                "GetEvents" if channel == 1 => serde_json::json!({
                    "channel": 1, "visitor": {"channel": 0, "support": 1},
                }),
                "GetEvents" => serde_json::json!({
                    "channel": 2, "visitor": {"support": 1},
                }),
                "GetAudioCfg" => serde_json::json!({
                    "AudioCfg": {"channelId": 0, "visitorVolume": 83, "visitorLoudspeaker": 1},
                }),
                "GetDingDongList" => serde_json::json!({
                    "DingDongList": {"dingDong": [
                        {"id": "front", "name": "Front Chime"},
                        {"id": "ambiguous", "name": "First Chime"},
                        {"id": "back", "name": "Back Chime"},
                        {"id": "ambiguous", "name": "Second Chime"},
                        {"name": "Missing ID"},
                        {"id": "name-missing"},
                    ]}
                }),
                "GetAbility" => serde_json::json!({
                    "Ability": {"abilityChn": [
                        {"channel": 1, "talkCfg": {"permit": 1}},
                        {"channelId": 0, "talkCfg": {"permit": 0}},
                        {"channel": 99, "talkCfg": {"permit": 1}},
                        {"talkCfg": {"permit": 1}}
                    ]},
                }),
                _ => serde_json::json!({}),
            };
            rouille::Response::json(
                &serde_json::json!([{"cmd": command, "code": 0, "value": value}]),
            )
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let client = ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(port));
        let result =
            [0, 1, 2, 3].map(|channel| client.get_doorbell_capabilities(channel, "test").unwrap());
        stop.send(()).unwrap();
        worker.join().unwrap();
        assert!(result[0].visitor_events);
        assert_eq!(result[0].visitor_volume, Some(83));
        assert!(!result[0].talkback);
        assert!(!result[1].visitor_events);
        assert_eq!(result[1].visitor_volume, None);
        assert_eq!(result[1].visitor_loudspeaker, None);
        assert!(result[1].talkback);
        assert!(result[2].visitor_events);
        assert!(!result[2].talkback);
        assert!(result[3].talkback);
        assert!(!result[3].visitor_events);
        assert!(result.iter().all(|capabilities| capabilities.chime));
        assert!(
            result
                .iter()
                .all(|capabilities| !capabilities.quick_replies)
        );
        assert_eq!(
            result[1].chime_assets,
            vec![
                ("back".into(), "Back Chime".into()),
                ("front".into(), "Front Chime".into()),
            ],
        );
    }

    #[test]
    fn doorbell_assets_are_bounded_and_stable_when_the_camera_reorders_entries() {
        let mut assets = serde_json::json!([
            {"id": 2, "name": "Numeric Reply"},
            {"id": "4", "name": "First Assignment"},
            {"id": "1", "name": "Text Reply"},
            {"id": 4, "name": "Same ID From Firmware"},
            {"id": " ", "name": "Missing ID"},
            {"id": "too-long", "name": "x".repeat(DOORBELL_ASSET_TEXT_BYTES_MAX + 1)},
        ]);
        let expected = vec![
            ("1".into(), "Text Reply".into()),
            ("2".into(), "Numeric Reply".into()),
        ];
        assert_eq!(doorbell_assets(Some(&assets), true, 0), expected);
        assets.as_array_mut().unwrap().reverse();
        assert_eq!(doorbell_assets(Some(&assets), true, 0), expected);
        let oversized = Value::Array(vec![Value::Null; DOORBELL_ASSET_COUNT_MAX + 1]);
        assert!(doorbell_assets(Some(&oversized), true, 0).is_empty());
    }

    #[test]
    fn parses_mixed_get_enc_profile_codecs() {
        let response: RspEnc = serde_json::from_value(serde_json::json!({
            "mainStream": { "vType": "h265" },
            "subStream": { "videoType": "H264" }
        }))
        .unwrap();

        let main = response.main_stream.unwrap();
        let sub = response.sub_stream.unwrap();
        assert_eq!(
            parse_video_encoding(main.video_type.as_deref()),
            VideoEncoding::H265
        );
        assert_eq!(
            parse_video_encoding(sub.video_type.as_deref()),
            VideoEncoding::H264
        );
        assert_eq!(parse_video_encoding(None), VideoEncoding::H264);
    }

    #[test]
    fn normalizes_reolink_audio_sample_rates_to_hertz() {
        assert_eq!(normalize_reolink_sample_rate(16), Some(16_000));
        assert_eq!(normalize_reolink_sample_rate(44), Some(44_100));
        assert_eq!(normalize_reolink_sample_rate(48_000), Some(48_000));
        assert_eq!(normalize_reolink_sample_rate(0), None);
    }

    #[test]
    fn snap_error_does_not_leak_session_token() {
        let mut client =
            ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(1));
        client.base_url = "not-a-valid-scheme://127.0.0.1/cgi-bin/api.cgi".to_string();
        client.token = Some("CANARY_REOLINK_SNAP_TOKEN".to_string());
        let err = client.snap(0).unwrap_err();
        let text = err.to_string();
        assert!(!text.contains("CANARY_REOLINK_SNAP_TOKEN"), "{text}");
    }

    #[test]
    fn get_audio_output_capabilities_propagates_audio_from_ability_and_get_enc() {
        use std::io::Read;

        for (audio_permit, enc_audio, expected_audio) in [(1, 0, true), (0, 1, true), (0, 0, false)]
        {
            let server = rouille::Server::new("127.0.0.1:0", move |request| {
                let command = request.get_param("cmd").unwrap_or_default();
                let mut body = String::new();
                request.data().unwrap().read_to_string(&mut body).unwrap();
                let value = match command.as_str() {
                    "Login" => serde_json::json!({"Token": {"name": "tok"}}),
                    "GetAbility" => serde_json::json!({
                        "Ability": {
                            "abilityChn": [{
                                "audioCfg": { "permit": audio_permit },
                                "talkCfg": { "permit": 0 }
                            }]
                        }
                    }),
                    "GetEnc" => serde_json::json!({
                        "Enc": { "channel": 0, "audio": enc_audio }
                    }),
                    _ => serde_json::json!({}),
                };
                rouille::Response::json(
                    &serde_json::json!([{"cmd": command, "code": 0, "value": value}]),
                )
            })
            .unwrap();
            let port = server.server_addr().port();
            let (worker, stop) = server.stoppable();
            let mut client =
                ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(port));
            client.login("admin", "pw").unwrap();
            let caps = client.get_audio_output_capabilities(0, "admin");
            stop.send(()).unwrap();
            worker.join().unwrap();
            assert_eq!(caps.audio, expected_audio);
            assert!(!caps.talkback);
        }
    }

    #[test]
    fn motion_enabled_falls_back_to_baichuan_and_get_md_alarm_compacts_bitmask() {
        use reo_proto::{
            COMMAND_LOGIN, COMMAND_MOTION_DETECT_READ, COMMAND_MOTION_DETECT_WRITE, CameraIdentity,
            PacketHeader,
            alarm::{AlarmCommand, AlertEvent, MotionDetectConfig},
            auth, encryption,
            magic::{
                BC_CLASS_LEGACY, BC_CLASS_MODERN_EXT, HEADER_LEN_EXTENDED, HEADER_LEN_SHORT,
                make_status,
            },
        };
        use std::io::Read;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let bc_port = listener.local_addr().unwrap().port();
        let md_enabled = Arc::new(Mutex::new(true));
        let bc_enabled = Arc::clone(&md_enabled);
        let bc_thread = std::thread::spawn(move || {
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().unwrap();
                let take = |sock: &mut std::net::TcpStream| {
                    let mut wire = [0_u8; HEADER_LEN_EXTENDED];
                    sock.read_exact(&mut wire[..HEADER_LEN_SHORT]).unwrap();
                    let (_, len) = PacketHeader::parse(&wire).unwrap();
                    sock.read_exact(&mut wire[HEADER_LEN_SHORT..len]).unwrap();
                    let (header, _) = PacketHeader::parse(&wire).unwrap();
                    let mut body = vec![0_u8; header.body_len as usize];
                    sock.read_exact(&mut body).unwrap();
                    (header, body)
                };
                let send =
                    |sock: &mut std::net::TcpStream, header: PacketHeader, body: &mut [u8]| {
                        encryption::bc_xor(body, header.channel_id());
                        let mut wire = [0_u8; HEADER_LEN_EXTENDED];
                        let hlen = header.serialize(&mut wire);
                        sock.write_all(&wire[..hlen]).unwrap();
                        sock.write_all(body).unwrap();
                    };
                let (login, _) = take(&mut sock);
                assert_eq!(login.msg_id, COMMAND_LOGIN);
                let mut xml = [0_u8; reo_proto::MAX_XML_BODY];
                let nlen = auth::build_nonce_response("nonce", EncryptionMode::BcEncrypt, &mut xml)
                    .unwrap();
                send(
                    &mut sock,
                    PacketHeader {
                        body_len: nlen as u32,
                        encryption_offset: 0,
                        status_class: make_status(BC_CLASS_LEGACY, 0xdd01),
                        extension: None,
                        ..login
                    },
                    &mut xml[..nlen],
                );
                let (login2, _) = take(&mut sock);
                assert_eq!(login2.msg_id, COMMAND_LOGIN);
                let clen = auth::build_login_confirmation(1, &CameraIdentity::default(), &mut xml)
                    .unwrap();
                send(
                    &mut sock,
                    PacketHeader {
                        body_len: clen as u32,
                        status_class: make_status(BC_CLASS_MODERN_EXT, 0),
                        ..login2
                    },
                    &mut xml[..clen],
                );
                let (cmd, mut body) = take(&mut sock);
                encryption::bc_xor(&mut body, cmd.channel_id());
                match cmd.msg_id {
                    COMMAND_MOTION_DETECT_READ => {
                        let flag = u8::from(*bc_enabled.lock().unwrap());
                        let grid = "1".repeat(25_600);
                        let mut reply = format!(
                            "<body><MotionDetect version=\"1.1\"><channelId>0</channelId><enable>{flag}</enable><sensitivity>42</sensitivity><scope><cols>160</cols><rows>160</rows><table>{grid}</table></scope></MotionDetect></body>"
                        )
                        .into_bytes();
                        send(
                            &mut sock,
                            PacketHeader {
                                body_len: reply.len() as u32,
                                status_class: make_status(BC_CLASS_MODERN_EXT, 0),
                                ..cmd
                            },
                            &mut reply,
                        );
                    }
                    COMMAND_MOTION_DETECT_WRITE => {
                        let text = std::str::from_utf8(&body).unwrap();
                        assert!(
                            text.contains("<sensitivity>42</sensitivity>"),
                            "expected preserved sensitivity in {text}"
                        );
                        *bc_enabled.lock().unwrap() = text.contains("<enable>1</enable>");
                        let mut reply = b"<body/>".to_vec();
                        send(
                            &mut sock,
                            PacketHeader {
                                body_len: reply.len() as u32,
                                status_class: make_status(BC_CLASS_MODERN_EXT, 0),
                                ..cmd
                            },
                            &mut reply,
                        );
                    }
                    other => panic!("unexpected cmd {other}"),
                }
            }
        });

        let area = "1".repeat(25_600);
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            let command = request.get_param("cmd").unwrap_or_default();
            let mut body = String::new();
            request.data().unwrap().read_to_string(&mut body).unwrap();
            match command.as_str() {
                "Login" => rouille::Response::json(&serde_json::json!([
                    {"cmd": "Login", "code": 0, "value": {"Token": {"name": "tok"}}}
                ])),
                "GetAlarm" => rouille::Response::json(&serde_json::json!([
                    {"cmd": "GetAlarm", "code": 1, "error": {"detail": "not support", "rspCode": -9}}
                ])),
                "GetMdAlarm" => rouille::Response::json(&serde_json::json!([
                    {"cmd": "GetMdAlarm", "code": 0, "value": {
                        "MdAlarm": {
                            "channel": 0,
                            "newSens": {"sensDef": 42},
                            "scope": {"cols": 160, "rows": 160, "area": area}
                        }
                    }}
                ])),
                _ => rouille::Response::json(&serde_json::json!([{"cmd": command, "code": 0, "value": {}}])),
            }
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let mut client =
            ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(port))
                .with_baichuan_port(bc_port);
        client.login("admin", "pw").unwrap();

        let md_alarm = client.get_md_alarm(0).unwrap();
        let compacted = serde_json::to_string(&md_alarm).unwrap();
        assert!(
            compacted.len() < 300,
            "expected compacted md_alarm, got len={}",
            compacted.len()
        );
        assert_eq!(md_alarm["scope"]["area"]["length"], 25_600);
        assert_eq!(md_alarm["scope"]["area"]["active_cells"], 25_600);

        assert!(client.motion_enabled(0).unwrap());
        client.set_alarm(0, false).unwrap();
        assert!(!client.motion_enabled(0).unwrap());

        stop.send(()).unwrap();
        worker.join().unwrap();
        bc_thread.join().unwrap();
        let _ = (
            AlarmCommand::GetMotionDetect { channel: 0 },
            AlertEvent::MotionDetectAck,
            MotionDetectConfig {
                channel: 0,
                enabled: true,
                sensitivity: 0,
            },
        );
    }

    #[test]
    fn motion_enable_state_distinguishes_schedule_only_cameras_from_failures() {
        use reo_proto::{
            COMMAND_LOGIN, COMMAND_MOTION_DETECT_READ, CameraIdentity, PacketHeader, auth,
            encryption,
            magic::{
                BC_CLASS_LEGACY, BC_CLASS_MODERN_EXT, HEADER_LEN_EXTENDED, HEADER_LEN_SHORT,
                make_status,
            },
        };
        use std::io::Read as _;
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        let bc_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let bc_port = bc_listener.local_addr().unwrap().port();
        let stop_bc = Arc::new(AtomicBool::new(false));
        let stop_bc_thread = Arc::clone(&stop_bc);
        let bc_thread = std::thread::spawn(move || {
            let take = |stream: &mut std::net::TcpStream| -> (PacketHeader, Vec<u8>) {
                let mut hdr = [0_u8; HEADER_LEN_EXTENDED];
                stream.read_exact(&mut hdr[..HEADER_LEN_SHORT]).unwrap();
                let (_, len) = PacketHeader::parse(&hdr).unwrap();
                stream.read_exact(&mut hdr[HEADER_LEN_SHORT..len]).unwrap();
                let (header, _) = PacketHeader::parse(&hdr).unwrap();
                let mut body = vec![0_u8; header.body_len as usize];
                stream.read_exact(&mut body).unwrap();
                (header, body)
            };
            let send = |stream: &mut std::net::TcpStream, header: PacketHeader, body: &mut [u8]| {
                encryption::bc_xor(body, header.channel_id());
                let mut out = [0_u8; HEADER_LEN_EXTENDED];
                let hlen = header.serialize(&mut out);
                stream.write_all(&out[..hlen]).unwrap();
                stream.write_all(body).unwrap();
            };

            while !stop_bc_thread.load(Ordering::Acquire) {
                let Ok((mut sock, _)) = bc_listener.accept() else {
                    break;
                };
                if stop_bc_thread.load(Ordering::Acquire) {
                    break;
                }
                sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let (login1, _) = take(&mut sock);
                assert_eq!(login1.msg_id, COMMAND_LOGIN);
                let mut xml = [0_u8; reo_proto::MAX_XML_BODY];
                let nlen = auth::build_nonce_response("nonce", EncryptionMode::BcEncrypt, &mut xml)
                    .unwrap();
                send(
                    &mut sock,
                    PacketHeader {
                        body_len: nlen as u32,
                        encryption_offset: 0,
                        status_class: make_status(BC_CLASS_LEGACY, 0xdd01),
                        extension: None,
                        ..login1
                    },
                    &mut xml[..nlen],
                );
                let (login2, _) = take(&mut sock);
                assert_eq!(login2.msg_id, COMMAND_LOGIN);
                let clen = auth::build_login_confirmation(1, &CameraIdentity::default(), &mut xml)
                    .unwrap();
                send(
                    &mut sock,
                    PacketHeader {
                        body_len: clen as u32,
                        status_class: make_status(BC_CLASS_MODERN_EXT, 0),
                        ..login2
                    },
                    &mut xml[..clen],
                );
                let (cmd, _) = take(&mut sock);
                assert_eq!(cmd.msg_id, COMMAND_MOTION_DETECT_READ);
                send(
                    &mut sock,
                    PacketHeader {
                        body_len: 0,
                        status_class: make_status(BC_CLASS_MODERN_EXT, 0x190),
                        ..cmd
                    },
                    &mut [],
                );
            }
        });

        let md_supported = Arc::new(AtomicBool::new(true));
        let md_supported_srv = Arc::clone(&md_supported);
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            let command = request.get_param("cmd").unwrap_or_default();
            match command.as_str() {
                "Login" => rouille::Response::json(&serde_json::json!([
                    {"cmd": "Login", "code": 0, "value": {"Token": {"name": "tok"}}}
                ])),
                "GetAlarm" => rouille::Response::json(&serde_json::json!([
                    {"cmd": "GetAlarm", "code": 1, "error": {"detail": "not support", "rspCode": -9}}
                ])),
                "GetMdAlarm" => {
                    if md_supported_srv.load(Ordering::Acquire) {
                        rouille::Response::json(&serde_json::json!([
                            {"cmd": "GetMdAlarm", "code": 0, "value": {
                                "MdAlarm": {"channel": 0, "useNewSens": 1, "newSens": {"sensDef": 1}}
                            }}
                        ]))
                    } else {
                        rouille::Response::json(&serde_json::json!([
                            {"cmd": "GetMdAlarm", "code": 1, "error": {"detail": "not support", "rspCode": -9}}
                        ]))
                    }
                }
                _ => rouille::Response::json(&serde_json::json!([{"cmd": command, "code": 0, "value": {}}])),
            }
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let mut client =
            ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(port))
                .with_baichuan_port(bc_port);
        client.login("admin", "pw").unwrap();

        assert_eq!(client.motion_enable_state(0).unwrap(), None);
        assert!(client.motion_enabled(0).is_err());

        md_supported.store(false, Ordering::Release);
        assert!(client.motion_enable_state(0).is_err());

        stop_bc.store(true, Ordering::Release);
        let _ = std::net::TcpStream::connect(("127.0.0.1", bc_port));
        stop.send(()).unwrap();
        worker.join().unwrap();
        bc_thread.join().unwrap();
    }

    #[test]
    fn enc_state_matches_range_falls_back_to_action_zero_and_writes_set_enc() {
        use std::sync::{Arc, Mutex};
        let enc_state = Arc::new(Mutex::new(serde_json::json!({
            "audio": 1,
            "channel": 0,
            "mainStream": {
                "bitRate": 6144, "frameRate": 25, "gop": 2,
                "height": 2160, "profile": "High", "size": "3840*2160", "vType": "h265", "width": 3840
            },
            "subStream": {
                "bitRate": 256, "frameRate": 10, "gop": 4,
                "height": 360, "profile": "High", "size": "640*360", "vType": "h264", "width": 640
            }
        })));
        let enc_srv = Arc::clone(&enc_state);
        let action_one_ok = Arc::new(AtomicBool::new(true));
        let action_one_srv = Arc::clone(&action_one_ok);
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            let mut body = String::new();
            request.data().unwrap().read_to_string(&mut body).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
            let cmd = parsed[0]["cmd"].as_str().unwrap_or("");
            let action = parsed[0]["action"].as_u64().unwrap_or(0);
            match cmd {
                "Login" => rouille::Response::json(&serde_json::json!([
                    {"cmd": "Login", "code": 0, "value": {"Token": {"name": "tok"}}}
                ])),
                "GetEnc" if action == 1 && action_one_srv.load(Ordering::Acquire) => {
                    rouille::Response::json(&serde_json::json!([{
                        "cmd": "GetEnc",
                        "code": 0,
                        "value": { "Enc": enc_srv.lock().unwrap().clone() },
                        "range": {
                            "Enc": [
                                {
                                    "mainStream": { "size": "2560*1440", "vType": "h264", "gop": { "min": 2, "max": 8 } },
                                    "subStream": { "size": "640*360", "vType": "h264", "gop": { "min": 2, "max": 8 } }
                                },
                                {
                                    "mainStream": { "size": "3840*2160", "vType": "h265", "gop": { "min": 1, "max": 2 } },
                                    "subStream": { "size": "640*360", "vType": "h264", "gop": { "min": 1, "max": 4 } }
                                }
                            ]
                        }
                    }]))
                }
                "GetEnc" if action == 1 => rouille::Response::json(&serde_json::json!([
                    {"cmd": "GetEnc", "code": 1, "error": {"rspCode": -9}}
                ])),
                "GetEnc" => rouille::Response::json(&serde_json::json!([{
                    "cmd": "GetEnc", "code": 0, "value": { "Enc": enc_srv.lock().unwrap().clone() }
                }])),
                "SetEnc" => {
                    *enc_srv.lock().unwrap() = parsed[0]["param"]["Enc"].clone();
                    rouille::Response::json(&serde_json::json!([{"cmd": "SetEnc", "code": 0, "value": {"rspCode": 200}}]))
                }
                _ => rouille::Response::json(&serde_json::json!([{"cmd": cmd, "code": 0, "value": {}}])),
            }
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let mut client = ReolinkClient::new_with_http_port(Ipv4Addr::LOCALHOST.into(), Some(port));
        assert_eq!(client.scheme(), "http");
        client.login("admin", "pw").unwrap();

        let state = client.get_enc_state(0).unwrap();
        assert_eq!(
            state.main_gop_range,
            Some(ReolinkGopRange { min: 1, max: 2 })
        );
        assert_eq!(
            state.sub_gop_range,
            Some(ReolinkGopRange { min: 1, max: 4 })
        );

        let mut updated = state.raw_enc;
        updated["mainStream"]["gop"] = serde_json::json!(1);
        updated["subStream"]["gop"] = serde_json::json!(1);
        client.set_enc_raw(updated).unwrap();

        // Fallback to action=0 when firmware rejects action=1.
        action_one_ok.store(false, Ordering::Release);
        let fallback = client.get_enc_state(0).unwrap();
        assert_eq!(fallback.raw_enc["mainStream"]["gop"], 1);
        assert_eq!(fallback.raw_enc["subStream"]["gop"], 1);
        assert_eq!(fallback.main_gop_range, None);

        stop.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn login_classified_distinguishes_transport_from_auth_rejection() {
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_port = dead.local_addr().unwrap().port();
        drop(dead);
        let mut https_client = ReolinkClient::new_https_with_timeout(
            Ipv4Addr::LOCALHOST.into(),
            Some(dead_port),
            Duration::from_secs(1),
            true,
        );
        assert_eq!(https_client.scheme(), "https");
        assert!(matches!(
            https_client.login_classified("admin", "pw"),
            Err(ReolinkLoginError::Transport(_))
        ));

        let server = rouille::Server::new("127.0.0.1:0", |_| {
            rouille::Response::json(&serde_json::json!([{
                "cmd": "Login",
                "code": 1,
                "error": {"rspCode": -4}
            }]))
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let mut http_client =
            ReolinkClient::new_with_http_port(Ipv4Addr::LOCALHOST.into(), Some(port));
        assert!(matches!(
            http_client.login_classified("admin", "wrong"),
            Err(ReolinkLoginError::Rejected(_))
        ));
        stop.send(()).unwrap();
        worker.join().unwrap();

        // Verified TLS mode (allow_self_signed_tls = false) must initialize NativeTls without panicking.
        let tls_socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let tls_port = tls_socket.local_addr().unwrap().port();
        let tls_thread = std::thread::spawn(move || {
            let _ = tls_socket.accept();
        });
        let mut verified_client = ReolinkClient::new_https_with_timeout(
            Ipv4Addr::LOCALHOST.into(),
            Some(tls_port),
            Duration::from_secs(1),
            false,
        );
        assert!(matches!(
            verified_client.login_classified("admin", "pw"),
            Err(ReolinkLoginError::Transport(_))
        ));
        tls_thread.join().unwrap();

        // Non-2xx HTTP status codes (redirects, throttling, server errors) must classify as Rejected, never Transport.
        for status_code in [302u16, 401, 403, 429, 500] {
            let srv = rouille::Server::new("127.0.0.1:0", move |_| {
                rouille::Response::text("err").with_status_code(status_code)
            })
            .unwrap();
            let p = srv.server_addr().port();
            let (w, s) = srv.stoppable();
            let mut cli = ReolinkClient::new_with_http_port(Ipv4Addr::LOCALHOST.into(), Some(p));
            assert!(
                matches!(
                    cli.login_classified("admin", "pw"),
                    Err(ReolinkLoginError::Rejected(_))
                ),
                "HTTP status {status_code} must be Rejected, not Transport"
            );
            s.send(()).unwrap();
            w.join().unwrap();
        }
    }

    #[test]
    fn find_reolink_gop_range_requires_target_match_and_ignores_case() {
        let raw_enc = serde_json::json!({
            "mainStream": { "size": "3840*2160", "vType": "H265" },
            "subStream": { "size": "640*360", "vType": "H264" }
        });
        let ranges = serde_json::json!([
            {
                "mainStream": { "size": "3840*2160", "vType": "h265", "gop": { "min": 1, "max": 8 } },
                "subStream": { "size": "896*512", "vType": "h264", "gop": { "min": 9, "max": 9 } }
            },
            {
                "mainStream": { "size": "2560*1440", "vType": "h264", "gop": { "min": 5, "max": 5 } },
                "subStream": { "size": "640*360", "vType": "h264", "gop": { "min": 1, "max": 4 } }
            }
        ]);
        // subStream must require subStream to match rather than letting mainStream override it.
        assert_eq!(
            find_reolink_gop_range(Some(&ranges), &raw_enc, "subStream"),
            Some(ReolinkGopRange { min: 1, max: 4 })
        );
        // Mixed-case codec matching works cleanly on mainStream.
        assert_eq!(
            find_reolink_gop_range(Some(&ranges), &raw_enc, "mainStream"),
            Some(ReolinkGopRange { min: 1, max: 8 })
        );
        // Completely unmatched target profile must return None instead of entry 0's range.
        let unmatched = serde_json::json!({
            "mainStream": { "size": "1920*1080", "vType": "h264" },
            "subStream": { "size": "320*180", "vType": "h264" }
        });
        assert_eq!(
            find_reolink_gop_range(Some(&ranges), &unmatched, "mainStream"),
            None
        );
        assert_eq!(
            find_reolink_gop_range(Some(&ranges), &unmatched, "subStream"),
            None
        );
    }

    #[test]
    fn ability_requires_positive_talk_version_and_prevents_nvr_bleed() {
        use std::io::Read;

        let server = rouille::Server::new("127.0.0.1:0", |request| {
            let mut body = String::new();
            request.data().unwrap().read_to_string(&mut body).unwrap();
            let payload: Value = serde_json::from_str(&body).unwrap();
            let user = payload[0]["param"]["User"]["userName"]
                .as_str()
                .unwrap_or("");
            let ability = match user {
                "rlc811a" => serde_json::json!({
                    "Ability": {
                        "talk": { "permit": 4, "ver": 1 },
                        "abilityChn": [{ "live": { "permit": 1 } }]
                    }
                }),
                "rlc820a" => serde_json::json!({
                    "Ability": {
                        "talk": { "permit": 4, "ver": 0 },
                        "abilityChn": [{ "live": { "permit": 1 } }]
                    }
                }),
                "rlc410" => serde_json::json!({
                    "Ability": {
                        "talk": { "permit": 0, "ver": 0 },
                        "abilityChn": [{ "live": { "permit": 1 } }]
                    }
                }),
                _ => serde_json::json!({
                    "Ability": {
                        "talk": { "permit": 4, "ver": 1 },
                        "abilityChn": [
                            { "channel": 0, "live": { "permit": 1 } },
                            { "channel": 1, "talk": { "permit": 4, "ver": 1 } }
                        ]
                    }
                }),
            };
            rouille::Response::json(&serde_json::json!([
                { "cmd": "GetAbility", "code": 0, "value": ability }
            ]))
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let client = ReolinkClient::new_with_http_port(Ipv4Addr::LOCALHOST.into(), Some(port));

        assert!(
            client
                .get_ability_for_channel("rlc811a", 0)
                .unwrap()
                .two_way_audio
        );
        assert!(
            !client
                .get_ability_for_channel("rlc820a", 0)
                .unwrap()
                .two_way_audio
        );
        assert!(
            !client
                .get_ability_for_channel("rlc410", 0)
                .unwrap()
                .two_way_audio
        );
        assert!(
            !client
                .get_ability_for_channel("nvr", 0)
                .unwrap()
                .two_way_audio
        );
        assert!(
            client
                .get_ability_for_channel("nvr", 1)
                .unwrap()
                .two_way_audio
        );

        stop.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn connect_never_embeds_session_token_in_serialized_camera() {
        const CANARY: &str = "CANARY_REOLINK_CONNECT_TOKEN";
        let server = rouille::Server::new("127.0.0.1:0", |request| {
            let command = request.get_param("cmd").unwrap_or_default();
            let value = match command.as_str() {
                "Login" => serde_json::json!({ "Token": { "name": CANARY } }),
                "GetDevInfo" => serde_json::json!({ "DevInfo": { "model": "RLC-811A" } }),
                "GetEnc" => serde_json::json!({
                    "Enc": {
                        "channel": 0,
                        "audio": 1,
                        "mainStream": { "size": "3840*2160", "frameRate": 25, "vType": "h265" },
                        "subStream": { "size": "640*360", "frameRate": 15, "vType": "h264" }
                    }
                }),
                "GetAbility" => serde_json::json!({
                    "Ability": { "talk": { "permit": 4, "ver": 1 }, "abilityChn": [{}] }
                }),
                _ => serde_json::json!({}),
            };
            rouille::Response::json(&serde_json::json!([
                { "cmd": command, "code": 0, "value": value }
            ]))
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let config: crate::cameras::CameraConfig = toml::from_str(&format!(
            "ip = '127.0.0.1'\nusername = 'admin'\npassword = 'pw'\nhttp_port = {port}\n"
        ))
        .unwrap();

        let (mut client, camera) = ReolinkClient::connect(&config).unwrap();
        let _ = client.logout();
        stop.send(()).unwrap();
        worker.join().unwrap();

        assert!(camera.capabilities.two_way_audio);
        assert!(camera.profiles.iter().all(|p| p.snapshot_uri.is_none()));
        let debug = format!("{camera:?}");
        assert!(!debug.contains(CANARY), "{debug}");
    }

    #[test]
    fn quick_reply_and_chime_commands_send_channel_and_numeric_id() {
        use std::io::Read;
        use std::sync::{Arc, Mutex};

        let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
        let seen_clone = Arc::clone(&seen);
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            let command = request.get_param("cmd").unwrap_or_default();
            let mut body = String::new();
            request.data().unwrap().read_to_string(&mut body).unwrap();
            let json_body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            seen_clone
                .lock()
                .unwrap()
                .push((command.clone(), json_body));
            rouille::Response::json(&serde_json::json!([
                { "cmd": command, "code": 0, "value": {} }
            ]))
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let client = ReolinkClient::new_with_http_port(Ipv4Addr::LOCALHOST.into(), Some(port));

        client.quick_reply_play(2, "3").unwrap();
        client.ding_dong_play(2, "1").unwrap();
        stop.send(()).unwrap();
        worker.join().unwrap();

        let calls = seen.lock().unwrap();
        assert_eq!(calls[0].0, "QuickReplyPlay");
        assert_eq!(
            calls[0].1[0]["param"],
            serde_json::json!({ "channel": 2, "id": 3 })
        );
        assert_eq!(calls[1].0, "DingDongOpt");
        assert_eq!(
            calls[1].1[0]["param"],
            serde_json::json!({ "channel": 2, "id": 1, "option": 4, "musicId": 0 })
        );
    }
}
