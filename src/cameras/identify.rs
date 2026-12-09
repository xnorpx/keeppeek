use std::{
    collections::HashSet,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use base64::Engine as _;
use serde_json::Value;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use url::Url;

use super::{
    CameraBackend, CameraConfig, CameraPorts, DeviceInfo, MediaProfile, ProbedOnvifCamera, PtzInfo,
    clean_identity_text, common_onvif_probe_ports, probe_onvif_camera_with_deadline,
    probe_onvif_device_at_url, reolink, validate_pinned_onvif_endpoint,
};

const IDENTIFY_BUDGET: Duration = Duration::from_secs(7);
const ONVIF_STAGE_BUDGET: Duration = Duration::from_secs(3);
const ONVIF_FALLBACK_BUDGET: Duration = Duration::from_millis(1_500);
const UDP_PROBE_TIMEOUT: Duration = Duration::from_millis(400);
const TCP_PROBE_TIMEOUT: Duration = Duration::from_millis(600);
const ARP_TIMEOUT: Duration = Duration::from_millis(500);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_millis(1_500);
const HTTP_REQUEST_TIMEOUT: Duration = Duration::from_millis(2_000);
const HTTP_BODY_BYTES_MAX: usize = 32 * 1024;
const RTSP_RESPONSE_BYTES_MAX: usize = 32 * 1024;
const CLUES_MAX: usize = 32;
const ORIGINS_MAX: usize = 5;
const DAHUA_DISCOVERY_PORT: u16 = 37_810;
const WS_DISCOVERY_PORT: u16 = 3702;

const _: () = {
    assert!(IDENTIFY_BUDGET.as_secs() >= ONVIF_STAGE_BUDGET.as_secs());
    assert!(HTTP_BODY_BYTES_MAX > 0 && HTTP_BODY_BYTES_MAX <= 256 * 1024);
    assert!(RTSP_RESPONSE_BYTES_MAX > 0 && RTSP_RESPONSE_BYTES_MAX <= 256 * 1024);
    assert!(CLUES_MAX > 0 && ORIGINS_MAX > 0);
};

#[derive(Debug, Clone, Default)]
pub struct IdentifiedCamera {
    pub device: DeviceInfo,
    pub hostname: Option<String>,
    pub mac_address: Option<String>,
    pub ports: CameraPorts,
    pub profiles: Vec<MediaProfile>,
    pub ptz: Option<PtzInfo>,
    pub event_service: Option<onvif::event::Service>,
    pub clues: Vec<String>,
    pub onvif_answered: bool,
}

impl IdentifiedCamera {
    /// Reports whether this identified camera matches a TP-Link Tapo camera/hub.
    #[must_use]
    pub fn is_tapo(&self, config: Option<&CameraConfig>) -> bool {
        is_tapo_camera_identity(
            self.device.manufacturer.as_deref(),
            self.device.model.as_deref(),
            &self.clues,
            config,
        )
    }

    #[cfg(test)]
    pub fn from_onvif_probe(probe: &ProbedOnvifCamera) -> Self {
        let mut out = Self::default();
        out.merge_onvif_probe(probe);
        out
    }

    fn merge_onvif_probe(&mut self, probe: &ProbedOnvifCamera) {
        self.onvif_answered = true;
        merge_manufacturer(
            &mut self.device.manufacturer,
            probe.device.manufacturer.as_deref(),
        );
        merge_text(&mut self.device.model, probe.device.model.as_deref());
        merge_text(
            &mut self.device.firmware_version,
            probe.device.firmware_version.as_deref(),
        );
        merge_text(
            &mut self.device.serial_number,
            probe.device.serial_number.as_deref(),
        );
        merge_text(
            &mut self.device.hardware_id,
            probe.device.hardware_id.as_deref(),
        );
        merge_text(&mut self.device.p2p_uid, probe.device.p2p_uid.as_deref());
        merge_text(&mut self.hostname, probe.hostname.as_deref());
        merge_mac(&mut self.mac_address, probe.mac_address.as_deref());
        merge_ports(&mut self.ports, &probe.ports);
        self.ports.onvif.get_or_insert(probe.onvif_port);
        if self.profiles.is_empty() && !probe.profiles.is_empty() {
            self.profiles.clone_from(&probe.profiles);
        }
        if self.ptz.is_none() {
            self.ptz.clone_from(&probe.ptz);
        }
        if self.event_service.is_none() {
            self.event_service.clone_from(&probe.event_service);
        }
        for scope in &probe.scopes {
            push_clue(&mut self.clues, scope);
        }
    }
}

pub fn identify_camera(
    config: &CameraConfig,
    current_manufacturer: Option<&str>,
    allow_active_probes: bool,
) -> IdentifiedCamera {
    let deadline = Instant::now() + IDENTIFY_BUDGET;
    let mut out = IdentifiedCamera::default();
    out.ports.http = config.http_port;
    out.ports.onvif = config.onvif_port;
    merge_manufacturer(&mut out.device.manufacturer, current_manufacturer);
    if let Some(name) = config.display_name() {
        push_clue(&mut out.clues, name);
    }
    if let Some(name) = config.name.as_deref() {
        push_clue(&mut out.clues, name);
    }

    if allow_active_probes {
        let stage_deadline = deadline.min(Instant::now() + ONVIF_STAGE_BUDGET);
        if let Ok(probe) = probe_onvif_camera_with_deadline(config, Some(stage_deadline)) {
            out.merge_onvif_probe(&probe);
        }
        if is_incomplete(&out) && Instant::now() < deadline {
            probe_lan_unicast(config, &mut out, deadline);
        }
        let open_origins = if (is_incomplete(&out)
            || out.device.model.is_none()
            || out.device.manufacturer.is_none())
            && Instant::now() < deadline
        {
            open_http_origins(config, &out.ports)
        } else {
            Vec::new()
        };
        if is_incomplete(&out) && !config.username.is_empty() && Instant::now() < deadline {
            probe_vendor_http_apis(config, &open_origins, &mut out, deadline);
        }
        if (out.device.model.is_none() || out.device.manufacturer.is_none())
            && Instant::now() < deadline
        {
            probe_generic_http_and_rtsp(config, &open_origins, &mut out, deadline);
        }
    }
    if out.mac_address.is_none()
        && Instant::now() < deadline
        && let IpAddr::V4(ip4) = config.ip
    {
        merge_mac(&mut out.mac_address, read_arp_mac(ip4, deadline).as_deref());
    }
    fill_oui_manufacturer(&mut out);
    out
}

const fn is_incomplete(cam: &IdentifiedCamera) -> bool {
    cam.device.model.is_none()
        || cam.device.manufacturer.is_none()
        || cam.device.firmware_version.is_none()
        || cam.device.serial_number.is_none()
        || cam.device.hardware_id.is_none()
        || cam.hostname.is_none()
        || cam.mac_address.is_none()
}

fn probe_lan_unicast(config: &CameraConfig, out: &mut IdentifiedCamera, deadline: Instant) {
    if let IpAddr::V4(ip4) = config.ip {
        let (ws, sadp, dh) = std::thread::scope(|scope| {
            let ws_handle = scope.spawn(|| probe_ws_discovery_unicast(ip4, UDP_PROBE_TIMEOUT));
            let sadp_handle =
                scope.spawn(|| super::hikvision::probe_unicast(ip4, UDP_PROBE_TIMEOUT));
            let dh_handle = scope.spawn(|| probe_dahua_dhdiscover(ip4, UDP_PROBE_TIMEOUT));
            (
                ws_handle.join().ok().flatten(),
                sadp_handle.join().ok().flatten(),
                dh_handle.join().ok().flatten(),
            )
        });
        if let Some(ws) = ws {
            apply_ws_discovery_result(config, out, ws, deadline);
        }
        if let Some(sadp) = sadp {
            apply_sadp_result(out, &sadp);
        }
        if let Some(dh) = dh {
            apply_dahua_discover(out, &dh);
        }
    }
    if !out.onvif_answered
        && config.onvif_port.is_some()
        && out.device.model.is_none()
        && Instant::now() < deadline
    {
        probe_fallback_onvif_ports(config, out, deadline);
    }
}

fn apply_ws_discovery_result(
    config: &CameraConfig,
    out: &mut IdentifiedCamera,
    ws: WsDiscoveryHit,
    deadline: Instant,
) {
    for scope in &ws.scopes {
        push_clue(&mut out.clues, scope);
    }
    if let Some(model) = onvif_scope_value(&ws.scopes, "hardware/") {
        merge_text(&mut out.device.model, Some(&model));
    }
    if let Some(name) = onvif_scope_value(&ws.scopes, "name/") {
        merge_text(&mut out.hostname, Some(&name));
    }
    if let Some(mac) = onvif_scope_value(&ws.scopes, "MAC/") {
        merge_mac(&mut out.mac_address, Some(&mac));
    }
    for xaddr in ws.xaddrs.into_iter().take(3) {
        if Instant::now() >= deadline {
            break;
        }
        let Ok(parsed) = validate_pinned_onvif_endpoint(&xaddr, config.ip) else {
            continue;
        };
        let port = parsed.port_or_known_default().unwrap_or(80);
        if out.onvif_answered && out.device.model.is_some() && out.ports.onvif == Some(port) {
            continue;
        }
        let sub_deadline = deadline.min(Instant::now() + ONVIF_FALLBACK_BUDGET);
        if let Ok(probe) = probe_onvif_device_at_url(config, parsed.as_str(), Some(sub_deadline)) {
            out.merge_onvif_probe(&probe);
            break;
        }
    }
}

fn apply_sadp_result(out: &mut IdentifiedCamera, sadp: &super::hikvision::SadpDevice) {
    merge_text(&mut out.device.model, sadp.device_type.as_deref());
    merge_text(&mut out.device.serial_number, sadp.serial_number.as_deref());
    merge_text(
        &mut out.device.firmware_version,
        sadp.software_version.as_deref(),
    );
    merge_mac(&mut out.mac_address, sadp.mac.as_deref());
    if let Some(desc) = sadp.description.as_deref() {
        merge_text(&mut out.hostname, Some(desc));
        push_clue(&mut out.clues, desc);
    }
    if let Some(port) = sadp.http_port {
        out.ports.http.get_or_insert(port);
    }
    if out.device.manufacturer.is_none()
        && let Some(model) = sadp.device_type.as_deref()
        && let Some(brand) = infer_brand_from_text(model)
    {
        merge_manufacturer(&mut out.device.manufacturer, Some(brand));
    }
}

fn probe_fallback_onvif_ports(
    config: &CameraConfig,
    out: &mut IdentifiedCamera,
    deadline: Instant,
) {
    let candidate_ports: Vec<u16> = common_onvif_probe_ports()
        .iter()
        .copied()
        .filter(|port| Some(*port) != config.onvif_port)
        .collect();
    let open_ports = open_tcp_ports(config.ip, &candidate_ports);
    if open_ports.is_empty() {
        return;
    }
    let sub_deadline = deadline.min(Instant::now() + ONVIF_FALLBACK_BUDGET);
    let mut fallback_config = config.clone();
    for port in open_ports {
        if Instant::now() >= sub_deadline {
            break;
        }
        fallback_config.onvif_port = Some(port);
        if let Ok(probe) = probe_onvif_camera_with_deadline(&fallback_config, Some(sub_deadline)) {
            out.merge_onvif_probe(&probe);
            return;
        }
    }
}

fn open_tcp_ports(ip: IpAddr, ports: &[u16]) -> Vec<u16> {
    let mut unique = Vec::new();
    for &port in ports {
        if port != 0 && !unique.contains(&port) {
            unique.push(port);
        }
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = unique
            .into_iter()
            .map(|port| {
                scope.spawn(move || {
                    TcpStream::connect_timeout(&SocketAddr::new(ip, port), TCP_PROBE_TIMEOUT)
                        .is_ok()
                        .then_some(port)
                })
            })
            .collect();
        let mut open = Vec::with_capacity(handles.len());
        for handle in handles {
            if let Some(port) = handle.join().ok().flatten() {
                open.push(port);
            }
        }
        open
    })
}

#[derive(Debug, Default)]
struct WsDiscoveryHit {
    xaddrs: Vec<String>,
    scopes: Vec<String>,
}

fn probe_ws_discovery_unicast(ip: Ipv4Addr, timeout: Duration) -> Option<WsDiscoveryHit> {
    let bind_addr = if ip.is_loopback() {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)
    } else {
        SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)
    };
    let socket = UdpSocket::bind(bind_addr).ok()?;
    let target = SocketAddrV4::new(ip, WS_DISCOVERY_PORT);
    let uuid = format!("{:032x}", rand::random::<u128>());
    let probe = format!(
        concat!(
            r#"<?xml version="1.0" encoding="utf-8"?>"#,
            r#"<e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope" "#,
            r#"xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing" "#,
            r#"xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" "#,
            r#"xmlns:dn="http://www.onvif.org/ver10/network/wsdl">"#,
            r#"<e:Header><w:MessageID>uuid:{}</w:MessageID>"#,
            r#"<w:To>urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To>"#,
            r#"<w:Action>http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action>"#,
            r#"</e:Header><e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body></e:Envelope>"#,
        ),
        uuid
    );
    let _ = socket.send_to(probe.as_bytes(), target);
    recv_matching_udp(&socket, ip, timeout, |bytes| {
        let xml = std::str::from_utf8(bytes).ok()?;
        parse_ws_discovery_response(xml)
    })
}

fn recv_matching_udp<T>(
    socket: &UdpSocket,
    expected_ip: Ipv4Addr,
    timeout: Duration,
    mut parse: impl FnMut(&[u8]) -> Option<T>,
) -> Option<T> {
    const PACKETS_MAX: usize = 8;
    let deadline = Instant::now() + timeout;
    let mut buf = vec![0u8; HTTP_BODY_BYTES_MAX];
    for _ in 0..PACKETS_MAX {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || socket.set_read_timeout(Some(remaining)).is_err() {
            break;
        }
        let Ok((len, remote)) = socket.recv_from(&mut buf) else {
            break;
        };
        if remote.ip() != IpAddr::V4(expected_ip) {
            continue;
        }
        if let Some(parsed) = parse(&buf[..len]) {
            return Some(parsed);
        }
    }
    None
}

fn parse_ws_discovery_response(xml: &str) -> Option<WsDiscoveryHit> {
    let xaddrs: Vec<String> = extract_xml_tag_text(xml, "XAddrs")
        .map(|raw| raw.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    let scopes: Vec<String> = extract_xml_tag_text(xml, "Scopes")
        .map(|raw| raw.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    if xaddrs.is_empty() && scopes.is_empty() {
        return None;
    }
    Some(WsDiscoveryHit { xaddrs, scopes })
}

#[derive(Debug, Default)]
struct DahuaDiscoverHit {
    model: Option<String>,
    serial: Option<String>,
    mac: Option<String>,
    firmware: Option<String>,
    vendor: Option<String>,
    name: Option<String>,
    http_port: Option<u16>,
}

fn probe_dahua_dhdiscover(ip: Ipv4Addr, timeout: Duration) -> Option<DahuaDiscoverHit> {
    probe_dahua_dhdiscover_on_port(ip, DAHUA_DISCOVERY_PORT, timeout)
}

fn probe_dahua_dhdiscover_on_port(
    ip: Ipv4Addr,
    port: u16,
    timeout: Duration,
) -> Option<DahuaDiscoverHit> {
    let bind_addr = if ip.is_loopback() {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)
    } else {
        SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)
    };
    let socket = UdpSocket::bind(bind_addr).ok()?;
    let packet = build_dhdiscover_packet();
    let _ = socket.send_to(&packet, SocketAddrV4::new(ip, port));
    recv_matching_udp(&socket, ip, timeout, parse_dhdiscover_response)
}

fn build_dhdiscover_packet() -> Vec<u8> {
    const BODY: &[u8] = br#"{"method":"DHDiscover.search","params":{"mac":"","uni":1}}"#;
    let body_len = u32::try_from(BODY.len()).expect("static body fits u32");
    let mut header = [0u8; 32];
    header[0] = 0x20;
    header[4..8].copy_from_slice(b"DHIP");
    header[16..20].copy_from_slice(&body_len.to_le_bytes());
    header[24..28].copy_from_slice(&body_len.to_le_bytes());
    let mut packet = Vec::with_capacity(header.len() + BODY.len());
    packet.extend_from_slice(&header);
    packet.extend_from_slice(BODY);
    packet
}

fn parse_dhdiscover_response(bytes: &[u8]) -> Option<DahuaDiscoverHit> {
    let json_start = bytes.iter().position(|b| *b == b'{')?;
    let value: Value = serde_json::from_slice(&bytes[json_start..]).ok()?;
    let info = value.pointer("/params/deviceInfo")?;
    let json_str = |key: &str| {
        info.get(key)
            .and_then(Value::as_str)
            .and_then(clean_identity_text)
    };
    let http_port = info
        .get("HttpPort")
        .and_then(Value::as_u64)
        .and_then(|port| u16::try_from(port).ok())
        .filter(|port| *port > 0);
    Some(DahuaDiscoverHit {
        model: json_str("DeviceType").or_else(|| json_str("DetailType")),
        serial: json_str("SerialNo"),
        mac: json_str("Mac"),
        firmware: json_str("Version"),
        vendor: json_str("Vendor"),
        name: json_str("MachineName").or_else(|| json_str("Name")),
        http_port,
    })
}

fn apply_dahua_discover(out: &mut IdentifiedCamera, hit: &DahuaDiscoverHit) {
    merge_text(&mut out.device.model, hit.model.as_deref());
    merge_text(&mut out.device.serial_number, hit.serial.as_deref());
    merge_text(&mut out.device.firmware_version, hit.firmware.as_deref());
    merge_mac(&mut out.mac_address, hit.mac.as_deref());
    merge_text(&mut out.hostname, hit.name.as_deref());
    merge_manufacturer(&mut out.device.manufacturer, hit.vendor.as_deref());
    if let Some(port) = hit.http_port {
        out.ports.http.get_or_insert(port);
    }
}

fn probe_vendor_http_apis(
    config: &CameraConfig,
    origins: &[(String, bool, u16)],
    out: &mut IdentifiedCamera,
    deadline: Instant,
) {
    let hint_brand = out
        .device
        .manufacturer
        .as_deref()
        .or_else(|| config.manufacturer_override())
        .unwrap_or("")
        .to_ascii_lowercase();
    let rtsp_hint = [
        config.main_rtsp_url.as_deref(),
        config.sub_rtsp_url.as_deref(),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
    .to_ascii_lowercase();

    if is_tapo_camera_identity(
        out.device.manufacturer.as_deref(),
        out.device.model.as_deref(),
        &out.clues,
        Some(config),
    ) {
        return;
    }

    let port_80_open = origins
        .iter()
        .any(|(_, is_https, port)| !*is_https && *port == 80);
    let try_reolink = config.backend == CameraBackend::ReoProto
        || hint_brand.contains("reolink")
        || (port_80_open
            && out.device.model.is_none()
            && matches!(config.ip, IpAddr::V4(ip4) if reolink::probe_reolink_http(ip4)));
    if try_reolink && Instant::now() < deadline {
        probe_reolink_api(config, out);
    }
    if origins.is_empty() {
        return;
    }

    let try_isapi = out.device.model.is_none()
        || is_hikvision_family(&hint_brand)
        || rtsp_hint.contains("streaming/channels/");
    if try_isapi && is_incomplete(out) && Instant::now() < deadline {
        probe_isapi_origins(config, origins, out, deadline);
    }

    let try_dahua = out.device.model.is_none()
        || is_dahua_family(&hint_brand)
        || rtsp_hint.contains("cam/realmonitor");
    if try_dahua && is_incomplete(out) && Instant::now() < deadline {
        probe_dahua_origins(config, origins, out, deadline);
    }

    if out.device.model.is_none()
        && (hint_brand.is_empty() || hint_brand.contains("axis"))
        && Instant::now() < deadline
    {
        probe_axis_vapix(config, origins, out, deadline);
    }
}

fn open_http_origins(config: &CameraConfig, ports: &CameraPorts) -> Vec<(String, bool, u16)> {
    let candidates = candidate_http_origins(config, ports);
    let candidate_ports: Vec<u16> = candidates.iter().map(|(_, _, port)| *port).collect();
    let open_ports = open_tcp_ports(config.ip, &candidate_ports);
    candidates
        .into_iter()
        .filter(|(_, _, port)| open_ports.contains(port))
        .collect()
}

fn candidate_http_origins(config: &CameraConfig, ports: &CameraPorts) -> Vec<(String, bool, u16)> {
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |https: bool, port: u16| {
        if port == 0 || candidates.len() >= ORIGINS_MAX || !seen.insert((https, port)) {
            return;
        }
        let scheme = if https { "https" } else { "http" };
        let origin = format!("{scheme}://{}", SocketAddr::new(config.ip, port));
        candidates.push((origin, https, port));
    };

    if let Some(port) = ports.https {
        push(true, port);
    }
    if let Some(port) = config.http_port
        && matches!(port, 443 | 8443)
    {
        push(true, port);
    }
    push(true, 443);
    if let Some(port) = config.http_port
        && !matches!(port, 443 | 8443)
    {
        push(false, port);
    }
    if let Some(port) = ports.http {
        push(false, port);
    }
    push(false, 80);
    push(false, 8080);
    candidates
}

fn probe_reolink_api(config: &CameraConfig, out: &mut IdentifiedCamera) {
    let Ok((mut client, reolink_cam)) = reolink::ReolinkClient::connect(config) else {
        return;
    };
    merge_manufacturer(&mut out.device.manufacturer, Some("Reolink"));
    merge_text(&mut out.device.model, reolink_cam.device.model.as_deref());
    merge_text(
        &mut out.device.firmware_version,
        reolink_cam.device.firmware_version.as_deref(),
    );
    merge_text(
        &mut out.device.serial_number,
        reolink_cam.device.serial_number.as_deref(),
    );
    merge_text(
        &mut out.device.hardware_id,
        reolink_cam.device.hardware_id.as_deref(),
    );
    merge_text(
        &mut out.device.p2p_uid,
        reolink_cam.device.p2p_uid.as_deref(),
    );
    merge_mac(&mut out.mac_address, reolink_cam.mac_address.as_deref());
    merge_ports(&mut out.ports, &reolink_cam.ports);
    let _ = client.logout();
}

fn probe_isapi_origins(
    config: &CameraConfig,
    origins: &[(String, bool, u16)],
    out: &mut IdentifiedCamera,
    deadline: Instant,
) {
    let Ok(query) = ::isapi::management::DeviceInfo::query() else {
        return;
    };
    for (origin, is_https, port) in origins {
        if Instant::now() >= deadline {
            break;
        }
        let creds = ::isapi::Credentials::new(config.username.clone(), config.password.clone());
        let Ok(mut client) = ::isapi::blocking::Client::builder(origin, creds)
            .allow_self_signed_tls(true)
            .build()
        else {
            continue;
        };
        let call_deadline = deadline.min(Instant::now() + HTTP_REQUEST_TIMEOUT);
        let Ok(info) = client.query_until(&query, call_deadline) else {
            continue;
        };
        record_http_port(&mut out.ports, *is_https, *port);
        merge_text(&mut out.device.model, Some(info.model()));
        merge_text(&mut out.device.serial_number, info.serial());
        merge_text(&mut out.device.firmware_version, info.firmware());
        merge_text(&mut out.device.hardware_id, info.hardware_version());
        merge_mac(&mut out.mac_address, info.mac_address());
        merge_text(&mut out.hostname, info.name());
        merge_manufacturer(
            &mut out.device.manufacturer,
            info.manufacturer()
                .or_else(|| infer_brand_from_text(info.model())),
        );
        return;
    }
}

fn probe_dahua_origins(
    config: &CameraConfig,
    origins: &[(String, bool, u16)],
    out: &mut IdentifiedCamera,
    deadline: Instant,
) {
    for (origin, is_https, port) in origins {
        if Instant::now() >= deadline {
            break;
        }
        let creds = ::dahua::Credentials::new(config.username.clone(), config.password.clone());
        let Ok(mut client) = ::dahua::blocking::Client::builder(origin, creds)
            .allow_self_signed_tls(true)
            .allow_basic_auth(*is_https)
            .cancelled(move || Instant::now() >= deadline)
            .build()
        else {
            continue;
        };
        let Ok(info) = client.system_info() else {
            continue;
        };
        record_http_port(&mut out.ports, *is_https, *port);
        merge_text(&mut out.device.model, info.device_type.as_deref());
        merge_text(&mut out.device.serial_number, info.serial_number.as_deref());
        merge_text(
            &mut out.device.firmware_version,
            info.software_version.as_deref(),
        );
        merge_text(
            &mut out.device.hardware_id,
            info.hardware_version
                .as_deref()
                .or(info.processor.as_deref()),
        );
        merge_manufacturer(
            &mut out.device.manufacturer,
            info.manufacturer.as_deref().or(Some("Dahua")),
        );
        probe_dahua_network_meta(&mut client, out, deadline);
        return;
    }
}

fn probe_dahua_network_meta(
    client: &mut ::dahua::blocking::Client,
    out: &mut IdentifiedCamera,
    deadline: Instant,
) {
    if out.hostname.is_none()
        && Instant::now() < deadline
        && let Ok(req) = ::dahua::Request::get("/cgi-bin/magicBox.cgi?action=getMachineName")
        && let Ok(record) = client.query_record(&req)
    {
        merge_text(&mut out.hostname, record.get("name"));
    }
    if (out.mac_address.is_none() || out.hostname.is_none())
        && Instant::now() < deadline
        && let Ok(req) =
            ::dahua::Request::get("/cgi-bin/configManager.cgi?action=getConfig&name=Network")
        && let Ok(record) = client.query_record(&req)
    {
        for (key, value) in record.iter() {
            let tail = key.rsplit('.').next().unwrap_or(key);
            if tail.eq_ignore_ascii_case("PhysicalAddress") {
                merge_mac(&mut out.mac_address, Some(value));
            } else if tail.eq_ignore_ascii_case("HostName") {
                merge_text(&mut out.hostname, Some(value));
            }
        }
    }
}

fn probe_axis_vapix(
    config: &CameraConfig,
    origins: &[(String, bool, u16)],
    out: &mut IdentifiedCamera,
    deadline: Instant,
) {
    const PATH: &str = "/axis-cgi/param.cgi?action=list&group=Brand,Properties.Firmware,Properties.System.SerialNumber,Network.eth0.MACAddress";
    let agent = build_generic_http_agent();
    for (origin, is_https, port) in origins {
        if Instant::now() >= deadline {
            break;
        }
        let url = format!("{origin}{PATH}");
        let Ok(resp) =
            http_get_with_auth(&agent, &url, &config.username, &config.password, *is_https)
        else {
            continue;
        };
        if resp.status != 200 || !resp.body.contains("Brand.") {
            continue;
        }
        record_http_port(&mut out.ports, *is_https, *port);
        for line in resp.body.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key.trim() {
                "Brand.ProdNbr" => merge_text(&mut out.device.model, Some(value)),
                "Brand.Brand" => merge_manufacturer(&mut out.device.manufacturer, Some(value)),
                "Properties.Firmware.Version" => {
                    merge_text(&mut out.device.firmware_version, Some(value));
                }
                "Properties.System.SerialNumber" => {
                    merge_text(&mut out.device.serial_number, Some(value));
                }
                "Network.eth0.MACAddress" => merge_mac(&mut out.mac_address, Some(value)),
                _ => {}
            }
        }
        return;
    }
}

fn probe_generic_http_and_rtsp(
    config: &CameraConfig,
    origins: &[(String, bool, u16)],
    out: &mut IdentifiedCamera,
    deadline: Instant,
) {
    if !origins.is_empty() {
        let agent = build_generic_http_agent();
        for (origin, is_https, port) in origins {
            if Instant::now() >= deadline {
                break;
            }
            if probe_http_xml_endpoints(&agent, origin, *is_https, *port, out) {
                break;
            }
        }
        if (out.device.model.is_none() || out.device.manufacturer.is_none())
            && Instant::now() < deadline
        {
            for (origin, is_https, port) in origins {
                if Instant::now() >= deadline {
                    break;
                }
                if probe_http_root_banner(&agent, origin, *is_https, *port, out) {
                    break;
                }
            }
        }
    }
    if out.device.model.is_none() && Instant::now() < deadline {
        probe_rtsp_banner(config, out);
    }
    if out.ports.media.is_none() && out.is_tapo(Some(config)) && Instant::now() < deadline {
        probe_tapo_media_port(config, out);
    }
}

fn probe_tapo_media_port(config: &CameraConfig, out: &mut IdentifiedCamera) {
    let media_port = config
        .tapo
        .as_ref()
        .map_or(8800, super::tapo::TapoCameraConfig::effective_media_port);
    let addr = SocketAddr::new(config.ip, media_port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, TCP_PROBE_TIMEOUT) else {
        return;
    };
    let _ = stream.set_read_timeout(Some(TCP_PROBE_TIMEOUT));
    let _ = stream.set_write_timeout(Some(TCP_PROBE_TIMEOUT));
    let req = format!("POST /stream HTTP/1.0\r\nHost: {addr}\r\nContent-Length: 0\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return;
    }
    let mut buf = [0_u8; 1024];
    let Ok(n) = stream.read(&mut buf) else {
        return;
    };
    let reply = String::from_utf8_lossy(&buf[..n]);
    let lower = reply.to_ascii_lowercase();
    if lower.contains("tp-link ip-camera") || lower.contains("server: streamd") {
        out.ports.media.get_or_insert(media_port);
        push_clue(&mut out.clues, "TP-Link IP-Camera");
    }
}

fn probe_http_xml_endpoints(
    agent: &ureq::Agent,
    origin: &str,
    is_https: bool,
    port: u16,
    out: &mut IdentifiedCamera,
) -> bool {
    let mut hit = false;
    if let Ok(resp) = http_get_once(agent, &format!("{origin}/doc/xml/version.xml"), None)
        && resp.status == 200
    {
        hit = true;
        record_http_port(&mut out.ports, is_https, port);
        parse_version_xml(&resp.body, out);
    }
    for path in ["/upnp/desc.xml", "/description.xml"] {
        if let Ok(resp) = http_get_once(agent, &format!("{origin}{path}"), None)
            && resp.status == 200
            && resp.body.contains('<')
        {
            hit = true;
            record_http_port(&mut out.ports, is_https, port);
            parse_upnp_desc_xml(&resp.body, out);
            break;
        }
    }
    hit
}

fn probe_http_root_banner(
    agent: &ureq::Agent,
    origin: &str,
    is_https: bool,
    port: u16,
    out: &mut IdentifiedCamera,
) -> bool {
    let Ok(resp) = http_get_once(agent, &format!("{origin}/"), None) else {
        return false;
    };
    if resp.status == 0 {
        return false;
    }
    record_http_port(&mut out.ports, is_https, port);
    for text in [
        resp.server.as_deref(),
        resp.auth_realm.as_deref(),
        extract_html_title(&resp.body).as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        push_clue(&mut out.clues, text);
        if out.device.manufacturer.is_none()
            && let Some(brand) = infer_brand_from_text(text)
        {
            merge_manufacturer(&mut out.device.manufacturer, Some(brand));
        }
    }
    true
}

fn parse_version_xml(xml: &str, out: &mut IdentifiedCamera) {
    for tag in ["model", "deviceType", "devType"] {
        if let Some(val) = extract_xml_tag_text(xml, tag) {
            merge_text(&mut out.device.model, Some(&val));
            push_clue(&mut out.clues, &val);
        }
    }
    for tag in [
        "version",
        "firmwareVersion",
        "softwareVersion",
        "webVersion",
    ] {
        if let Some(val) = extract_xml_tag_text(xml, tag) {
            merge_text(&mut out.device.firmware_version, Some(&val));
        }
    }
    if let Some(brand) = infer_brand_from_text(xml) {
        merge_manufacturer(&mut out.device.manufacturer, Some(brand));
    }
}

fn parse_upnp_desc_xml(xml: &str, out: &mut IdentifiedCamera) {
    if let Some(brand) = extract_xml_tag_text(xml, "manufacturer") {
        merge_manufacturer(&mut out.device.manufacturer, Some(&brand));
    }
    for tag in ["modelName", "modelNumber"] {
        if let Some(val) = extract_xml_tag_text(xml, tag) {
            merge_text(&mut out.device.model, Some(&val));
            push_clue(&mut out.clues, &val);
        }
    }
    if let Some(serial) = extract_xml_tag_text(xml, "serialNumber") {
        merge_text(&mut out.device.serial_number, Some(&serial));
    }
    if let Some(name) = extract_xml_tag_text(xml, "friendlyName") {
        merge_text(&mut out.hostname, Some(&name));
        push_clue(&mut out.clues, &name);
    }
}

fn probe_rtsp_banner(config: &CameraConfig, out: &mut IdentifiedCamera) {
    let rtsp_port = out.ports.rtsp.unwrap_or(554);
    let url = config
        .main_rtsp_url
        .as_deref()
        .or(config.sub_rtsp_url.as_deref())
        .and_then(|raw| Url::parse(raw).ok())
        .filter(|parsed| parsed.scheme().eq_ignore_ascii_case("rtsp"));
    let (port, uri) = url.map_or_else(
        || (rtsp_port, format!("rtsp://{}:{rtsp_port}/", config.ip)),
        |parsed| {
            let port = parsed.port().unwrap_or(rtsp_port);
            let path = parsed.path();
            let path = if path.is_empty() { "/" } else { path };
            (port, format!("rtsp://{}:{port}{path}", config.ip))
        },
    );
    let addr = SocketAddr::new(config.ip, port);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, TCP_PROBE_TIMEOUT) else {
        return;
    };
    let _ = stream.set_read_timeout(Some(HTTP_REQUEST_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HTTP_REQUEST_TIMEOUT));

    let options_req = format!("OPTIONS {uri} RTSP/1.0\r\nCSeq: 1\r\nUser-Agent: KeepPeek\r\n\r\n");
    if stream.write_all(options_req.as_bytes()).is_err() {
        return;
    }
    if let Some(resp) = read_rtsp_message(&mut stream) {
        out.ports.rtsp.get_or_insert(port);
        extract_rtsp_clues(&resp, out);
    }

    let describe_req = format!(
        "DESCRIBE {uri} RTSP/1.0\r\nCSeq: 2\r\nAccept: application/sdp\r\nUser-Agent: KeepPeek\r\n\r\n"
    );
    if stream.write_all(describe_req.as_bytes()).is_err() {
        return;
    }
    let Some(first) = read_rtsp_message(&mut stream) else {
        return;
    };
    extract_rtsp_clues(&first, out);
    if first.starts_with("RTSP/1.0 401")
        && !config.username.is_empty()
        && let Some(auth) = build_rtsp_auth_header(&first, &uri, &config.username, &config.password)
    {
        let retry = format!(
            "DESCRIBE {uri} RTSP/1.0\r\nCSeq: 3\r\nAccept: application/sdp\r\nAuthorization: {auth}\r\nUser-Agent: KeepPeek\r\n\r\n"
        );
        if stream.write_all(retry.as_bytes()).is_ok()
            && let Some(second) = read_rtsp_message(&mut stream)
        {
            extract_rtsp_clues(&second, out);
        }
    }
}

pub(super) fn read_rtsp_message(stream: &mut TcpStream) -> Option<String> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 1024];
    let mut expected_total: Option<usize> = None;
    while buf.len() < RTSP_RESPONSE_BYTES_MAX {
        let Ok(n) = stream.read(&mut chunk) else {
            break;
        };
        if n == 0 {
            break;
        }
        let take = n.min(RTSP_RESPONSE_BYTES_MAX - buf.len());
        buf.extend_from_slice(&chunk[..take]);
        if expected_total.is_none()
            && let Some(hdr_end) = find_subslice(&buf, b"\r\n\r\n")
        {
            let headers = String::from_utf8_lossy(&buf[..hdr_end]);
            let content_len = headers
                .lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| val.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0)
                .min(RTSP_RESPONSE_BYTES_MAX);
            expected_total = Some(hdr_end + 4 + content_len);
        }
        if let Some(total) = expected_total
            && buf.len() >= total
        {
            break;
        }
    }
    (!buf.is_empty()).then(|| String::from_utf8_lossy(&buf).into_owned())
}

fn extract_rtsp_clues(message: &str, out: &mut IdentifiedCamera) {
    for line in message.lines() {
        let line = line.trim();
        if let Some((name, val)) = line.split_once(':')
            && (name.trim().eq_ignore_ascii_case("server")
                || name.trim().eq_ignore_ascii_case("www-authenticate"))
        {
            push_clue(&mut out.clues, val.trim());
            if out.device.manufacturer.is_none()
                && let Some(brand) = infer_brand_from_text(val)
            {
                merge_manufacturer(&mut out.device.manufacturer, Some(brand));
            }
        } else if let Some(val) = line
            .strip_prefix("s=")
            .or_else(|| line.strip_prefix("i="))
            .or_else(|| line.strip_prefix("o="))
            .or_else(|| line.strip_prefix("a=tool:"))
        {
            push_clue(&mut out.clues, val.trim());
            if out.device.manufacturer.is_none()
                && let Some(brand) = infer_brand_from_text(val)
            {
                merge_manufacturer(&mut out.device.manufacturer, Some(brand));
            }
        }
    }
}

pub(super) fn build_rtsp_auth_header(
    response: &str,
    uri: &str,
    username: &str,
    password: &str,
) -> Option<String> {
    let challenges: Vec<&str> = response
        .lines()
        .filter_map(|line| {
            let (name, val) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("www-authenticate")
                .then_some(val.trim())
        })
        .collect();
    if let Some(digest) = challenges
        .iter()
        .find(|value| value.to_ascii_lowercase().starts_with("digest "))
    {
        let mut prompt = digest_auth::parse(digest).ok()?;
        let ctx = digest_auth::AuthContext::new_with_method(
            username,
            password,
            uri,
            Option::<&'static [u8]>::None,
            digest_auth::HttpMethod::from("DESCRIBE"),
        );
        return Some(prompt.respond(&ctx).ok()?.to_header_string());
    }
    if challenges
        .iter()
        .any(|value| value.to_ascii_lowercase().starts_with("basic"))
    {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
        return Some(format!("Basic {encoded}"));
    }
    None
}

struct HttpReply {
    status: u16,
    server: Option<String>,
    auth_realm: Option<String>,
    www_authenticate: Vec<String>,
    body: String,
}

fn build_generic_http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(HTTP_CONNECT_TIMEOUT))
        .timeout_global(Some(HTTP_REQUEST_TIMEOUT))
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .disable_verification(true)
                .build(),
        )
        .build();
    ureq::Agent::new_with_config(config)
}

fn http_get_once(
    agent: &ureq::Agent,
    url: &str,
    auth_header: Option<&str>,
) -> Result<HttpReply, ureq::Error> {
    let req = agent.get(url).header("accept-encoding", "identity");
    let req = match auth_header {
        Some(auth) => req.header("authorization", auth),
        None => req,
    };
    let response = req.call()?;
    let status = response.status().as_u16();
    let server = response
        .headers()
        .get("server")
        .and_then(|v| v.to_str().ok())
        .and_then(clean_identity_text);
    let www_authenticate: Vec<String> = response
        .headers()
        .get_all("www-authenticate")
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_owned))
        .collect();
    let auth_realm = www_authenticate.iter().find_map(|hdr| extract_realm(hdr));
    let mut bytes = Vec::new();
    let _ = response
        .into_body()
        .into_reader()
        .take(HTTP_BODY_BYTES_MAX as u64)
        .read_to_end(&mut bytes);
    Ok(HttpReply {
        status,
        server,
        auth_realm,
        www_authenticate,
        body: String::from_utf8_lossy(&bytes).into_owned(),
    })
}

fn http_get_with_auth(
    agent: &ureq::Agent,
    url: &str,
    username: &str,
    password: &str,
    allow_basic: bool,
) -> Result<HttpReply, ureq::Error> {
    let first = http_get_once(agent, url, None)?;
    if first.status != 401 || username.is_empty() {
        return Ok(first);
    }
    let parsed = Url::parse(url).ok();
    let uri = parsed.as_ref().map_or("/", |u| {
        u.as_str()
            .strip_prefix(&u.origin().ascii_serialization())
            .unwrap_or("/")
    });
    if let Some(digest) = first
        .www_authenticate
        .iter()
        .find(|hdr| hdr.to_ascii_lowercase().starts_with("digest "))
        && let Ok(mut prompt) = digest_auth::parse(digest)
    {
        let ctx = digest_auth::AuthContext::new(username, password, uri);
        if let Ok(answer) = prompt.respond(&ctx) {
            return http_get_once(agent, url, Some(&answer.to_header_string()));
        }
    }
    if allow_basic
        && first
            .www_authenticate
            .iter()
            .any(|hdr| hdr.to_ascii_lowercase().starts_with("basic"))
    {
        let encoded =
            base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
        return http_get_once(agent, url, Some(&format!("Basic {encoded}")));
    }
    Ok(first)
}

fn fill_oui_manufacturer(out: &mut IdentifiedCamera) {
    if out.device.manufacturer.is_none()
        && let Some(mac) = out.mac_address.as_deref()
        && let Some(brand) = lookup_oui_brand(mac)
    {
        merge_manufacturer(&mut out.device.manufacturer, Some(brand));
    }
}

fn read_arp_mac(ip: Ipv4Addr, deadline: Instant) -> Option<String> {
    #[cfg(target_os = "linux")]
    if let Ok(proc_arp) = std::fs::read_to_string("/proc/net/arp")
        && let Some(mac) = parse_proc_net_arp(&proc_arp, ip)
    {
        return Some(mac);
    }
    let ip_str = ip.to_string();
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut command = Command::new("arp");
        command.args(["-a", &ip_str]);
        command
    };
    #[cfg(not(target_os = "windows"))]
    let mut cmd = {
        let mut command = Command::new("arp");
        command.args(["-n", &ip_str]);
        command
    };
    let mut child = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let arp_deadline = deadline.min(Instant::now() + ARP_TIMEOUT);
    while child.try_wait().ok()?.is_none() {
        if Instant::now() >= arp_deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut bytes = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let _ = stdout
            .take(HTTP_BODY_BYTES_MAX as u64)
            .read_to_end(&mut bytes);
    }
    let text = String::from_utf8_lossy(&bytes);
    parse_arp_command_output(&text, ip)
}

#[cfg(any(target_os = "linux", test))]
fn parse_proc_net_arp(text: &str, ip: Ipv4Addr) -> Option<String> {
    let target = ip.to_string();
    for line in text.lines().skip(1) {
        let mut cols = line.split_whitespace();
        let addr = cols.next()?;
        let _hw_type = cols.next()?;
        let _flags = cols.next()?;
        let hw_addr = cols.next()?;
        if addr == target
            && let Some(mac) = normalize_mac(hw_addr)
        {
            return Some(mac);
        }
    }
    None
}

fn parse_arp_command_output(text: &str, ip: Ipv4Addr) -> Option<String> {
    let target = ip.to_string();
    for line in text.lines() {
        let tokens: Vec<&str> = line
            .split(|ch: char| ch.is_whitespace() || matches!(ch, '(' | ')'))
            .filter(|part| !part.is_empty())
            .collect();
        if !tokens.iter().any(|token| *token == target) {
            continue;
        }
        for token in tokens {
            if let Some(mac) = normalize_mac(token) {
                return Some(mac);
            }
        }
    }
    None
}

fn lookup_oui_brand(mac: &str) -> Option<&'static str> {
    const OUI_TABLE: &[(&str, &str)] = &[
        ("EC:71:DB", "Reolink"),
        ("9C:8E:CD", "Amcrest"),
        ("3C:EF:8C", "Dahua"),
        ("4C:11:BF", "Dahua"),
        ("90:02:A9", "Dahua"),
        ("A0:BD:1D", "Dahua"),
        ("BC:32:5F", "Dahua"),
        ("E0:50:8B", "Dahua"),
        ("00:12:12", "Dahua"),
        ("14:A7:8B", "Dahua"),
        ("28:57:BE", "Hikvision"),
        ("44:19:B6", "Hikvision"),
        ("4C:BD:8F", "Hikvision"),
        ("54:C4:15", "Hikvision"),
        ("68:6D:BC", "Hikvision"),
        ("80:7C:62", "Hikvision"),
        ("A4:14:37", "Hikvision"),
        ("BC:AD:28", "Hikvision"),
        ("C0:56:E3", "Hikvision"),
        ("E0:BA:AD", "Hikvision"),
        ("00:40:8C", "Axis"),
        ("AC:CC:8E", "Axis"),
        ("B8:A4:4F", "Axis"),
        ("E8:27:25", "Axis"),
        ("00:1A:07", "Vivotek"),
        ("00:02:D1", "Vivotek"),
        ("48:EA:63", "Uniview"),
        ("6C:F1:7E", "Uniview"),
        ("00:0F:7C", "Hanwha"),
        ("00:16:6C", "Hanwha"),
        ("E4:30:22", "Hanwha"),
        ("74:DA:88", "TP-Link"),
        ("B0:95:75", "TP-Link"),
        ("18:E8:29", "Ubiquiti"),
        ("74:83:C2", "Ubiquiti"),
        ("F0:9F:C2", "Ubiquiti"),
        ("00:62:6E", "Foscam"),
        ("C0:56:27", "Foscam"),
        ("E8:AB:FA", "Foscam"),
        ("00:1F:54", "Lorex"),
        ("2C:AA:8E", "Wyze"),
        ("D0:3F:27", "Wyze"),
    ];
    let prefix = mac.get(..8)?;
    OUI_TABLE
        .iter()
        .find(|(oui, _)| oui.eq_ignore_ascii_case(prefix))
        .map(|(_, brand)| *brand)
}

fn infer_brand_from_text(text: &str) -> Option<&'static str> {
    let lower = text.to_ascii_lowercase();
    for (needle, brand) in [
        ("reolink", "Reolink"),
        ("hikvision", "Hikvision"),
        ("annke", "Annke"),
        ("hiwatch", "HiWatch"),
        ("dahua", "Dahua"),
        ("empiretech", "Dahua"),
        ("amcrest", "Amcrest"),
        ("lorex", "Lorex"),
        ("axis", "Axis"),
        ("vapix", "Axis"),
        ("vivotek", "Vivotek"),
        ("uniview", "Uniview"),
        ("hanwha", "Hanwha"),
        ("foscam", "Foscam"),
        ("tp-link", "TP-Link"),
        ("tapo", "TP-Link"),
        ("ubiquiti", "Ubiquiti"),
        ("unifi", "Ubiquiti"),
    ] {
        if lower.contains(needle) {
            return Some(brand);
        }
    }
    None
}

fn is_hikvision_family(brand_lower: &str) -> bool {
    ["hikvision", "annke", "hiwatch"]
        .iter()
        .any(|brand| brand_lower.contains(brand))
        || brand_lower
            .split(|ch: char| !ch.is_ascii_alphanumeric())
            .any(|token| token == "lts")
}

fn is_dahua_family(brand_lower: &str) -> bool {
    super::dahua::is_dahua_identity(brand_lower)
        || brand_lower.contains("amcrest")
        || brand_lower.contains("lorex")
}

fn is_tplink_manufacturer(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    lower == "tp-link" || lower.starts_with("tp-link ") || lower == "tplink" || lower == "tapo"
}

fn is_non_tplink_brand(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    !lower.is_empty() && !is_generic_manufacturer(&lower) && !is_tplink_manufacturer(&lower)
}

pub fn is_tapo_camera_identity(
    manufacturer: Option<&str>,
    model: Option<&str>,
    clues: &[String],
    config: Option<&CameraConfig>,
) -> bool {
    if config.is_some_and(|cfg| cfg.tapo.is_some()) {
        return true;
    }
    if config
        .and_then(CameraConfig::manufacturer_override)
        .is_some_and(|mfr| mfr.eq_ignore_ascii_case("tapo"))
    {
        return true;
    }
    if clues
        .iter()
        .any(|clue| super::tapo::is_tapo_rtsp_banner(clue))
    {
        return true;
    }
    let explicit_other_brand = manufacturer.is_some_and(is_non_tplink_brand);
    if explicit_other_brand {
        return false;
    }
    let Some(model_str) = model.map(str::trim).filter(|m| !m.is_empty()) else {
        return false;
    };
    let lower_model = model_str.to_ascii_lowercase();
    if lower_model == "tapo"
        || lower_model.starts_with("tapo ")
        || lower_model.starts_with("tapo-")
        || lower_model.starts_with("tapo_")
    {
        return true;
    }
    manufacturer.is_some_and(is_tplink_manufacturer) && super::tapo::is_tapo_model(model_str)
}

fn onvif_scope_value(scopes: &[String], prefix: &str) -> Option<String> {
    const BASE: &str = "onvif://www.onvif.org/";
    for scope in scopes {
        let Some(rest) = scope.strip_prefix(BASE) else {
            continue;
        };
        if rest.len() <= prefix.len() || !rest[..prefix.len()].eq_ignore_ascii_case(prefix) {
            continue;
        }
        let decoded = rest[prefix.len()..].replace("%20", " ");
        if let Some(clean) = clean_identity_text(&decoded) {
            return Some(clean);
        }
    }
    None
}

fn merge_text(slot: &mut Option<String>, candidate: Option<&str>) {
    let Some(clean) = candidate.and_then(clean_identity_text) else {
        return;
    };
    let should_replace = slot
        .as_deref()
        .is_none_or(|existing| clean_identity_text(existing).is_none());
    if should_replace {
        *slot = Some(clean);
    }
}

fn merge_manufacturer(slot: &mut Option<String>, candidate: Option<&str>) {
    let Some(clean) = candidate.and_then(clean_identity_text) else {
        return;
    };
    if is_generic_manufacturer(&clean) {
        return;
    }
    let should_replace = slot.as_deref().is_none_or(is_generic_manufacturer);
    if should_replace {
        *slot = Some(clean);
    }
}

fn merge_mac(slot: &mut Option<String>, candidate: Option<&str>) {
    if slot.is_some() {
        return;
    }
    if let Some(mac) = candidate.and_then(normalize_mac) {
        *slot = Some(mac);
    }
}

fn merge_ports(dst: &mut CameraPorts, src: &CameraPorts) {
    dst.http = dst.http.or(src.http);
    dst.https = dst.https.or(src.https);
    dst.rtsp = dst.rtsp.or(src.rtsp);
    dst.onvif = dst.onvif.or(src.onvif);
    dst.media = dst.media.or(src.media);
}

fn record_http_port(ports: &mut CameraPorts, is_https: bool, port: u16) {
    if is_https {
        ports.https.get_or_insert(port);
    } else {
        ports.http.get_or_insert(port);
    }
}

fn is_generic_manufacturer(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "" | "unknown" | "manufacturer" | "onvif" | "ipcam" | "ipc" | "generic" | "camera" | "n/a"
    )
}

fn normalize_mac(value: &str) -> Option<String> {
    let hex: String = value
        .trim()
        .chars()
        .filter(|ch| ch.is_ascii_hexdigit())
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    if hex.len() != 12 || hex == "000000000000" || hex == "FFFFFFFFFFFF" {
        return None;
    }
    Some(format!(
        "{}:{}:{}:{}:{}:{}",
        &hex[0..2],
        &hex[2..4],
        &hex[4..6],
        &hex[6..8],
        &hex[8..10],
        &hex[10..12]
    ))
}

fn push_clue(clues: &mut Vec<String>, text: &str) {
    if clues.len() >= CLUES_MAX {
        return;
    }
    let Some(clean) = clean_identity_text(text) else {
        return;
    };
    if !clues.iter().any(|existing| existing == &clean) {
        clues.push(clean);
    }
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        let after_lt = &rest[lt + 1..];
        let Some((qname_len, after_name)) = match_xml_local_tag(after_lt, tag) else {
            rest = after_lt;
            continue;
        };
        let Some(tag_end) = after_name.find('>') else {
            break;
        };
        if after_name[..tag_end].trim_end().ends_with('/') {
            rest = &after_name[tag_end + 1..];
            continue;
        }
        let qname = &after_lt[..qname_len];
        let content_start = &after_name[tag_end + 1..];
        let close = format!("</{qname}");
        let Some(close_idx) = content_start.find(&close) else {
            rest = content_start;
            continue;
        };
        let after_close = &content_start[close_idx + close.len()..];
        let trimmed_close = after_close.trim_start();
        if let Some(after_tag) = trimmed_close.strip_prefix('>') {
            let inner = content_start[..close_idx].trim();
            if !inner.is_empty() && !inner.contains('<') {
                return Some(inner.to_owned());
            }
            rest = after_tag;
        } else {
            rest = content_start;
        }
    }
    None
}

fn match_xml_local_tag<'a>(after_lt: &'a str, tag: &str) -> Option<(usize, &'a str)> {
    let (prefix_colon_len, local_rest) = if let Some(rest) = after_lt.strip_prefix(tag) {
        (0, rest)
    } else {
        let colon = after_lt.find(':')?;
        let prefix = &after_lt[..colon];
        if prefix.is_empty()
            || !prefix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return None;
        }
        let rest = after_lt[colon + 1..].strip_prefix(tag)?;
        (colon + 1, rest)
    };
    let first = local_rest.chars().next()?;
    matches!(first, '>' | ' ' | '\t' | '\r' | '\n' | '/')
        .then_some((prefix_colon_len + tag.len(), local_rest))
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let after_gt = html[start..].find('>')? + start + 1;
    let end = lower[after_gt..].find("</title>")? + after_gt;
    clean_identity_text(&html[after_gt..end])
}

fn extract_realm(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let idx = lower.find("realm=\"")? + "realm=\"".len();
    let end = header[idx..].find('"')? + idx;
    clean_identity_text(&header[idx..end])
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn parses_ws_discovery_and_dahua_discover_payloads() {
        let ws = parse_ws_discovery_response(
            r#"<Envelope><ProbeMatches><ProbeMatch><Scopes>onvif://www.onvif.org/hardware/I91ET onvif://www.onvif.org/name/Driveway onvif://www.onvif.org/MAC/aa-bb-cc-dd-ee-ff</Scopes><XAddrs>http://192.0.2.10:80/onvif/device_service</XAddrs></ProbeMatch></ProbeMatches></Envelope>"#,
        )
        .unwrap();
        assert_eq!(ws.xaddrs, vec!["http://192.0.2.10:80/onvif/device_service"]);
        assert_eq!(
            onvif_scope_value(&ws.scopes, "hardware/").as_deref(),
            Some("I91ET")
        );
        assert_eq!(
            onvif_scope_value(&ws.scopes, "name/").as_deref(),
            Some("Driveway")
        );

        let namespaced_ws = parse_ws_discovery_response(
            r#"<soap:Envelope><soap:Body><wsdd:ProbeMatches><wsdd:ProbeMatch><d:Scopes>onvif://www.onvif.org/hardware/RLC-820A</d:Scopes><wsdd:XAddrs>http://192.0.2.11:80/onvif/device_service</wsdd:XAddrs></wsdd:ProbeMatch></wsdd:ProbeMatches></soap:Body></soap:Envelope>"#,
        )
        .unwrap();
        assert_eq!(
            namespaced_ws.xaddrs,
            vec!["http://192.0.2.11:80/onvif/device_service"]
        );
        assert_eq!(
            onvif_scope_value(&namespaced_ws.scopes, "hardware/").as_deref(),
            Some("RLC-820A")
        );

        let packet = build_dhdiscover_packet();
        assert_eq!(&packet[4..8], b"DHIP");
        let mut reply = [0u8; 32].to_vec();
        reply.extend_from_slice(
            br#"{"method":"client.notifyDevInfo","params":{"deviceInfo":{"DeviceType":"IPC-HDW5442T-ZE","SerialNo":"SN5442","Mac":"3c:ef:8c:11:22:33","Version":"V2.820","Vendor":"Dahua","HttpPort":80,"MachineName":"FrontGate"}}}"#,
        );
        let parsed = parse_dhdiscover_response(&reply).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("IPC-HDW5442T-ZE"));
        assert_eq!(parsed.serial.as_deref(), Some("SN5442"));
        assert_eq!(parsed.vendor.as_deref(), Some("Dahua"));
        assert_eq!(parsed.http_port, Some(80));
    }

    #[test]
    fn parses_upnp_version_xml_rtsp_and_arp_with_oui_lookup() {
        let mut out = IdentifiedCamera::default();
        parse_version_xml(
            "<Version><model>DS-2CD2387G2-LU</model><firmwareVersion>V5.7.12</firmwareVersion></Version>",
            &mut out,
        );
        assert_eq!(out.device.model.as_deref(), Some("DS-2CD2387G2-LU"));
        assert_eq!(out.device.firmware_version.as_deref(), Some("V5.7.12"));

        let mut upnp_out = IdentifiedCamera::default();
        parse_upnp_desc_xml(
            "<root><device><manufacturer>Amcrest</manufacturer><modelName>IP8M-T2499EW</modelName><serialNumber>AMC123</serialNumber><friendlyName>Porch</friendlyName></device></root>",
            &mut upnp_out,
        );
        assert_eq!(upnp_out.device.manufacturer.as_deref(), Some("Amcrest"));
        assert_eq!(upnp_out.device.model.as_deref(), Some("IP8M-T2499EW"));
        assert_eq!(upnp_out.device.serial_number.as_deref(), Some("AMC123"));
        assert_eq!(upnp_out.hostname.as_deref(), Some("Porch"));

        extract_rtsp_clues(
            "RTSP/1.0 200 OK\r\nServer: Dahua Rtsp Server\r\n\r\nv=0\r\ns=IPC-T54IR-ZE-S3\r\n",
            &mut out,
        );
        assert!(out.clues.iter().any(|c| c == "IPC-T54IR-ZE-S3"));

        let proc_arp = "IP address       HW type     Flags       HW address            Mask     Device\n192.0.2.55       0x1         0x2         ec:71:db:01:02:03     *        eth0\n";
        let mac = parse_proc_net_arp(proc_arp, "192.0.2.55".parse().unwrap()).unwrap();
        assert_eq!(mac, "EC:71:DB:01:02:03");
        assert_eq!(lookup_oui_brand(&mac), Some("Reolink"));

        let win_arp = "Interface: 192.0.2.1 --- 0x5\r\n  Internet Address      Physical Address      Type\r\n  192.0.2.55            44-19-b6-aa-bb-cc     dynamic\r\n";
        let win_mac = parse_arp_command_output(win_arp, "192.0.2.55".parse().unwrap()).unwrap();
        assert_eq!(win_mac, "44:19:B6:AA:BB:CC");
        assert_eq!(lookup_oui_brand(&win_mac), Some("Hikvision"));
        assert!(normalize_mac("00:00:00:00:00:00").is_none());
    }

    #[test]
    fn merges_without_overwriting_clean_fields_and_replaces_placeholders() {
        let mut out = IdentifiedCamera::default();
        merge_manufacturer(&mut out.device.manufacturer, Some("Manufacturer"));
        assert!(out.device.manufacturer.is_none());
        merge_manufacturer(&mut out.device.manufacturer, Some("Annke"));
        merge_manufacturer(&mut out.device.manufacturer, Some("Hikvision"));
        assert_eq!(out.device.manufacturer.as_deref(), Some("Annke"));

        merge_text(&mut out.device.model, Some("Unknown"));
        assert!(out.device.model.is_none());
        merge_text(&mut out.device.model, Some("I91BM"));
        merge_text(&mut out.device.model, Some("OtherModel"));
        assert_eq!(out.device.model.as_deref(), Some("I91BM"));
    }

    #[test]
    fn identifies_camera_over_loopback_isapi_and_rtsp() {
        let fake = test_hikvision::FakeHikvision::builder()
            .digest(false)
            .replies([test_hikvision::Reply::http(
                200,
                "application/xml",
                "<DeviceInfo><deviceName>Backyard</deviceName><model>I91BM</model><serialNumber>SN91</serialNumber><firmwareVersion>V5.7.1</firmwareVersion><hardwareVersion>0x0</hardwareVersion><macAddress>44-19-b6-11-22-33</macAddress><manufacturer>ANNKE</manufacturer></DeviceInfo>",
            )])
            .start()
            .unwrap();
        let port = fake.address().port();
        let config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nusername='admin'\npassword='secret'\nhttp_port={port}\n",
        ))
        .unwrap();

        let mut identified = IdentifiedCamera::default();
        let origins = vec![(format!("http://127.0.0.1:{port}"), false, port)];
        probe_isapi_origins(
            &config,
            &origins,
            &mut identified,
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(identified.device.model.as_deref(), Some("I91BM"));
        assert_eq!(identified.device.manufacturer.as_deref(), Some("ANNKE"));
        assert_eq!(identified.device.serial_number.as_deref(), Some("SN91"));
        assert_eq!(
            identified.device.firmware_version.as_deref(),
            Some("V5.7.1")
        );
        assert_eq!(identified.device.hardware_id.as_deref(), Some("0x0"));
        assert_eq!(identified.hostname.as_deref(), Some("Backyard"));
        assert_eq!(identified.mac_address.as_deref(), Some("44:19:B6:11:22:33"));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let rtsp_port = listener.local_addr().unwrap().port();
        let rtsp_handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            for _ in 0..2 {
                while reader.read_line(&mut line).unwrap() > 0 {
                    if line == "\r\n" {
                        line.clear();
                        break;
                    }
                    line.clear();
                }
                let inner = reader.get_mut();
                let body = "v=0\r\ns=IPC-T54IR-ZE-S3\r\n";
                let resp = format!(
                    "RTSP/1.0 200 OK\r\nCSeq: 1\r\nServer: Dahua\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = inner.write_all(resp.as_bytes());
            }
        });

        let mut rtsp_out = IdentifiedCamera::default();
        let rtsp_config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nusername='admin'\npassword='secret'\nmain_rtsp_url='rtsp://127.0.0.1:{rtsp_port}/cam/realmonitor'\n"
        ))
        .unwrap();
        probe_rtsp_banner(&rtsp_config, &mut rtsp_out);
        rtsp_handle.join().unwrap();
        assert_eq!(rtsp_out.device.manufacturer.as_deref(), Some("Dahua"));
        assert!(rtsp_out.clues.iter().any(|c| c == "IPC-T54IR-ZE-S3"));

        let mut oui_out = IdentifiedCamera {
            mac_address: Some("EC:71:DB:01:02:03".to_owned()),
            ..IdentifiedCamera::default()
        };
        fill_oui_manufacturer(&mut oui_out);
        assert_eq!(oui_out.device.manufacturer.as_deref(), Some("Reolink"));

        let origins = candidate_http_origins(&config, &CameraPorts::default());
        assert!(origins.first().is_some_and(|(_, is_https, _)| *is_https));
    }

    #[test]
    fn tapo_identification_is_conservative_and_never_probes_unconfigured_443() {
        let mut out = IdentifiedCamera::default();
        out.device.manufacturer = Some("TP-Link".to_owned());
        out.device.model = Some("Archer AX73".to_owned());
        assert!(!out.is_tapo(None));

        out.device.model = Some("TL-SG108E".to_owned());
        assert!(!out.is_tapo(None));

        out.device.model = Some("Tapo C121".to_owned());
        assert!(out.is_tapo(None));

        out.device.model = Some("D235".to_owned());
        assert!(out.is_tapo(None));

        let mut rtsp_only = IdentifiedCamera::default();
        extract_rtsp_clues(
            "RTSP/1.0 200 OK\r\nServer: TP-Link RTSP Server\r\n\r\nv=0\r\ns=Session streamed by \"TP-Link RTSP Server\"\r\n",
            &mut rtsp_only,
        );
        assert!(rtsp_only.is_tapo(None));

        let fake_tapo = test_tapo::FakeTapo::builder().start().unwrap();
        let cfg: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nusername='Admin1'\npassword='secret'\nhttp_port={}\n",
            fake_tapo.legacy_address().port()
        ))
        .unwrap();
        let _ = identify_camera(&cfg, None, true);
        assert!(
            fake_tapo.requests().is_empty(),
            "unconfigured identify_camera must never hammer Tapo TLS login"
        );
    }
}
