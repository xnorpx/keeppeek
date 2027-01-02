//! Automatic router UDP port mapping for the shared WebRTC port.
//!
//! Attempts PCP (RFC 6887), then NAT-PMP (RFC 6886), then UPnP IGD (v2 and v1) in one
//! background thread. Renews the mapping before expiry and deletes it on shutdown.

use std::{
    collections::HashSet,
    io::{ErrorKind, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket},
    sync::{Arc, Condvar, Mutex, RwLock},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const PCP_NAT_PMP_PORT: u16 = 5351;
const SSDP_MULTICAST_IP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_MULTICAST_PORT: u16 = 1900;

const DEFAULT_LEASE_SECS: u32 = 3_600;
const MIN_LEASE_SECS: u32 = 60;
const MAX_LEASE_SECS: u32 = 86_400;
const MIN_RENEW_WAIT: Duration = Duration::from_secs(30);
const MAX_RENEW_WAIT: Duration = Duration::from_secs(1_800);
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(600);

const PCP_IO_TIMEOUT: Duration = Duration::from_millis(800);
const SSDP_DISCOVERY_TIMEOUT: Duration = Duration::from_millis(1_500);
const UPNP_IO_TIMEOUT: Duration = Duration::from_secs(2);
const SHUTDOWN_DELETE_TIMEOUT: Duration = Duration::from_millis(600);

const MAX_SSDP_RESPONSES: usize = 8;
const MAX_UPNP_DESCRIPTION_BYTES: usize = 64 * 1024;
const MAX_UPNP_SOAP_RESPONSE_BYTES: usize = 16 * 1024;

const PCP_VERSION: u8 = 2;
const PCP_OPCODE_MAP: u8 = 1;
const PCP_OPCODE_RESPONSE_BIT: u8 = 0x80;
const PCP_RESULT_SUCCESS: u8 = 0;
const PCP_RESULT_UNSUPP_VERSION: u8 = 1;
const PCP_PROTOCOL_UDP: u8 = 17;
const PCP_MAP_LEN: usize = 60;

const NAT_PMP_VERSION: u8 = 0;
const NAT_PMP_OPCODE_EXTERNAL_IP: u8 = 0;
const NAT_PMP_OPCODE_MAP_UDP: u8 = 1;
const NAT_PMP_RESPONSE_BIT: u8 = 0x80;

const SSDP_SEARCH_TARGETS: [&str; 4] = [
    "urn:schemas-upnp-org:device:InternetGatewayDevice:2",
    "urn:schemas-upnp-org:device:InternetGatewayDevice:1",
    "urn:schemas-upnp-org:service:WANIPConnection:2",
    "urn:schemas-upnp-org:service:WANIPConnection:1",
];

const UPNP_PORT_DESCRIPTION: &str = "KeepPeek WebRTC";

#[derive(Clone, Debug, PartialEq, Eq)]
enum ActiveProtocol {
    Pcp {
        gateway: SocketAddr,
        local_ip: Ipv4Addr,
        nonce: [u8; 12],
    },
    NatPmp {
        gateway: SocketAddr,
    },
    UpnpIgd {
        endpoint: UpnpControlEndpoint,
        local_ip: Ipv4Addr,
    },
}

impl ActiveProtocol {
    const fn label(&self) -> &'static str {
        match self {
            Self::Pcp { .. } => "PCP",
            Self::NatPmp { .. } => "NAT-PMP",
            Self::UpnpIgd { .. } => "UPnP IGD",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ActiveMapping {
    protocol: ActiveProtocol,
    internal_port: u16,
    external_addr: SocketAddr,
    lease_secs: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct UpnpControlEndpoint {
    addr: SocketAddrV4,
    path: String,
    service_type: String,
}

#[derive(Debug, PartialEq, Eq)]
enum PcpError {
    UnsupportedVersion,
    Rejected(u8),
    InvalidResponse,
    Io,
}

#[derive(Debug)]
struct PcpMapReply {
    external_ip: Ipv4Addr,
    external_port: u16,
    lease_secs: u32,
}

/// Background service maintaining one UDP port mapping on the LAN gateway router.
pub struct NatMappingService {
    shutdown: Arc<(Mutex<bool>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl NatMappingService {
    /// Starts the background NAT mapping thread for `internal_port`.
    pub fn start(
        internal_port: u16,
        shared_external: Arc<RwLock<Option<SocketAddr>>>,
    ) -> std::io::Result<Self> {
        assert!(
            internal_port != 0,
            "NAT mapping internal port must be nonzero"
        );
        let shutdown = Arc::new((Mutex::new(false), Condvar::new()));
        let thread_shutdown = Arc::clone(&shutdown);
        let handle = std::thread::Builder::new()
            .name(format!("webrtc-nat-map-{internal_port}"))
            .spawn(move || run_nat_mapping_loop(internal_port, shared_external, thread_shutdown))?;
        Ok(Self {
            shutdown,
            thread: Mutex::new(Some(handle)),
        })
    }

    /// Signals the background thread to delete the active port mapping and exit.
    pub fn shutdown(&self) {
        let (lock, condvar) = &*self.shutdown;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        condvar.notify_all();
        let handle = self
            .thread
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl Drop for NatMappingService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_nat_mapping_loop(
    internal_port: u16,
    shared_external: Arc<RwLock<Option<SocketAddr>>>,
    shutdown: Arc<(Mutex<bool>, Condvar)>,
) {
    let mut active: Option<ActiveMapping> = None;
    let mut last_logged_addr: Option<SocketAddr> = None;
    let mut logged_unavailable = false;
    let mut retry_backoff = INITIAL_RETRY_BACKOFF;

    loop {
        if is_shutdown(&shutdown) {
            break;
        }
        let next = active.take().map_or_else(
            || acquire_mapping(internal_port, &shutdown),
            |existing| renew_or_acquire(existing, internal_port, &shutdown),
        );
        if is_shutdown(&shutdown) {
            active = next;
            break;
        }
        let wait_duration = match next {
            Some(mapping) => {
                logged_unavailable = false;
                retry_backoff = INITIAL_RETRY_BACKOFF;
                publish_mapping_result(&shared_external, &mapping, &mut last_logged_addr);
                let wait = renew_interval(mapping.lease_secs);
                active = Some(mapping);
                wait
            }
            None => {
                *shared_external
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                if !logged_unavailable {
                    tracing::info!(
                        internal_port,
                        "automatic router UDP port mapping is unavailable. Using STUN and TURN fallback."
                    );
                    logged_unavailable = true;
                }
                let wait = retry_backoff;
                retry_backoff = retry_backoff.saturating_mul(2).min(MAX_RETRY_BACKOFF);
                wait
            }
        };
        if wait_for_shutdown(&shutdown, wait_duration) {
            break;
        }
    }

    *shared_external
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    if let Some(mapping) = active {
        delete_mapping(&mapping);
    }
}

fn publish_mapping_result(
    shared_external: &RwLock<Option<SocketAddr>>,
    mapping: &ActiveMapping,
    last_logged_addr: &mut Option<SocketAddr>,
) {
    let advertisable = is_advertisable_external_addr(mapping.external_addr);
    *shared_external
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        advertisable.then_some(mapping.external_addr);
    if *last_logged_addr == Some(mapping.external_addr) {
        return;
    }
    *last_logged_addr = Some(mapping.external_addr);
    if advertisable {
        tracing::info!(
            protocol = mapping.protocol.label(),
            internal_port = mapping.internal_port,
            external_addr = %mapping.external_addr,
            lease_secs = mapping.lease_secs,
            "mapped WebRTC UDP port on gateway router"
        );
    } else {
        tracing::info!(
            protocol = mapping.protocol.label(),
            internal_port = mapping.internal_port,
            external_addr = %mapping.external_addr,
            "gateway router reports a non-public WAN address (double NAT or CGNAT). Skipping direct external candidate."
        );
    }
}

fn renew_interval(lease_secs: u32) -> Duration {
    if lease_secs == 0 {
        return MAX_RENEW_WAIT;
    }
    let half = u64::from(lease_secs.clamp(MIN_LEASE_SECS, MAX_LEASE_SECS)) / 2;
    Duration::from_secs(half).clamp(MIN_RENEW_WAIT, MAX_RENEW_WAIT)
}

fn is_shutdown(shutdown: &(Mutex<bool>, Condvar)) -> bool {
    *shutdown
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn wait_for_shutdown(shutdown: &(Mutex<bool>, Condvar), duration: Duration) -> bool {
    let mut flag = shutdown
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if *flag {
        return true;
    }
    let (guard, _) = shutdown
        .1
        .wait_timeout(flag, duration)
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    flag = guard;
    *flag
}

fn renew_or_acquire(
    existing: ActiveMapping,
    internal_port: u16,
    shutdown: &(Mutex<bool>, Condvar),
) -> Option<ActiveMapping> {
    if is_shutdown(shutdown) {
        return None;
    }
    let renewed = match &existing.protocol {
        ActiveProtocol::Pcp {
            gateway,
            local_ip,
            nonce,
        } => {
            let suggested_ip = match existing.external_addr.ip() {
                IpAddr::V4(ip) => ip,
                IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
            };
            request_pcp_mapping(
                *gateway,
                *local_ip,
                *nonce,
                internal_port,
                existing.external_addr.port(),
                suggested_ip,
                DEFAULT_LEASE_SECS,
                PCP_IO_TIMEOUT,
            )
            .ok()
            .map(|reply| ActiveMapping {
                protocol: existing.protocol.clone(),
                internal_port,
                external_addr: SocketAddr::new(IpAddr::V4(reply.external_ip), reply.external_port),
                lease_secs: reply.lease_secs,
            })
        }
        ActiveProtocol::NatPmp { gateway } => request_nat_pmp_mapping(
            *gateway,
            internal_port,
            existing.external_addr.port(),
            DEFAULT_LEASE_SECS,
            PCP_IO_TIMEOUT,
        )
        .map(|(ip, port, lease_secs)| ActiveMapping {
            protocol: existing.protocol.clone(),
            internal_port,
            external_addr: SocketAddr::new(IpAddr::V4(ip), port),
            lease_secs,
        }),
        ActiveProtocol::UpnpIgd { endpoint, local_ip } => {
            let renew_lease = if existing.lease_secs == 0 {
                0
            } else {
                DEFAULT_LEASE_SECS
            };
            request_upnp_mapping(
                endpoint,
                *local_ip,
                internal_port,
                existing.external_addr.port(),
                renew_lease,
                UPNP_IO_TIMEOUT,
            )
            .map(|(ip, port, lease_secs)| ActiveMapping {
                protocol: existing.protocol.clone(),
                internal_port,
                external_addr: SocketAddr::new(IpAddr::V4(ip), port),
                lease_secs,
            })
        }
    };
    if renewed.is_some() || is_shutdown(shutdown) {
        return renewed;
    }
    acquire_mapping(internal_port, shutdown)
}

fn acquire_mapping(internal_port: u16, shutdown: &(Mutex<bool>, Condvar)) -> Option<ActiveMapping> {
    if is_shutdown(shutdown) {
        return None;
    }
    let gateway_ip = detect_default_gateway_ipv4();
    if let Some(gw) = gateway_ip
        && let Some(mapping) = try_pcp_or_nat_pmp(gw, internal_port, shutdown)
    {
        return Some(mapping);
    }
    if is_shutdown(shutdown) {
        return None;
    }
    let default_local_ip = detect_local_ipv4()?;
    let ssdp_addr = SocketAddr::new(IpAddr::V4(SSDP_MULTICAST_IP), SSDP_MULTICAST_PORT);
    let endpoints =
        discover_upnp_igd_services(default_local_ip, gateway_ip, ssdp_addr, false, shutdown);
    for endpoint in endpoints {
        if is_shutdown(shutdown) {
            return None;
        }
        let target_local_ip =
            local_ipv4_for_target(SocketAddr::V4(endpoint.addr)).unwrap_or(default_local_ip);
        if let Some((ip, port, lease_secs)) = request_upnp_mapping(
            &endpoint,
            target_local_ip,
            internal_port,
            internal_port,
            DEFAULT_LEASE_SECS,
            UPNP_IO_TIMEOUT,
        ) {
            return Some(ActiveMapping {
                protocol: ActiveProtocol::UpnpIgd {
                    endpoint,
                    local_ip: target_local_ip,
                },
                internal_port,
                external_addr: SocketAddr::new(IpAddr::V4(ip), port),
                lease_secs,
            });
        }
    }
    None
}

fn try_pcp_or_nat_pmp(
    gateway_ip: Ipv4Addr,
    internal_port: u16,
    shutdown: &(Mutex<bool>, Condvar),
) -> Option<ActiveMapping> {
    let gw_addr = SocketAddr::new(IpAddr::V4(gateway_ip), PCP_NAT_PMP_PORT);
    let local_ip = local_ipv4_for_target(gw_addr)?;
    let mut nonce = [0u8; 12];
    rand::fill(&mut nonce);
    if let Ok(reply) = request_pcp_mapping(
        gw_addr,
        local_ip,
        nonce,
        internal_port,
        internal_port,
        Ipv4Addr::UNSPECIFIED,
        DEFAULT_LEASE_SECS,
        PCP_IO_TIMEOUT,
    ) {
        return Some(ActiveMapping {
            protocol: ActiveProtocol::Pcp {
                gateway: gw_addr,
                local_ip,
                nonce,
            },
            internal_port,
            external_addr: SocketAddr::new(IpAddr::V4(reply.external_ip), reply.external_port),
            lease_secs: reply.lease_secs,
        });
    }
    if is_shutdown(shutdown) {
        return None;
    }
    request_nat_pmp_mapping(
        gw_addr,
        internal_port,
        internal_port,
        DEFAULT_LEASE_SECS,
        PCP_IO_TIMEOUT,
    )
    .map(|(ip, port, lease_secs)| ActiveMapping {
        protocol: ActiveProtocol::NatPmp { gateway: gw_addr },
        internal_port,
        external_addr: SocketAddr::new(IpAddr::V4(ip), port),
        lease_secs,
    })
}

fn delete_mapping(mapping: &ActiveMapping) {
    match &mapping.protocol {
        ActiveProtocol::Pcp {
            gateway,
            local_ip,
            nonce,
        } => {
            let _ = request_pcp_mapping(
                *gateway,
                *local_ip,
                *nonce,
                mapping.internal_port,
                0,
                Ipv4Addr::UNSPECIFIED,
                0,
                SHUTDOWN_DELETE_TIMEOUT,
            );
        }
        ActiveProtocol::NatPmp { gateway } => {
            let _ = send_nat_pmp_udp_map(
                *gateway,
                mapping.internal_port,
                0,
                0,
                SHUTDOWN_DELETE_TIMEOUT,
            );
        }
        ActiveProtocol::UpnpIgd { endpoint, .. } => {
            let _ = upnp_delete_port_mapping(
                endpoint,
                mapping.external_addr.port(),
                SHUTDOWN_DELETE_TIMEOUT,
            );
        }
    }
}

const fn is_advertisable_external_addr(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip() {
        IpAddr::V4(ip) => is_public_routable_ipv4(ip),
        IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !ip.is_unicast_link_local()
                && !ip.is_unique_local()
        }
    }
}

const fn is_public_routable_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    let is_cgnat = o[0] == 100 && (o[1] & 0xC0) == 64;
    let is_benchmark = o[0] == 198 && (o[1] & 0xFE) == 18;
    !ip.is_unspecified()
        && !ip.is_loopback()
        && !ip.is_private()
        && !ip.is_link_local()
        && !ip.is_multicast()
        && !ip.is_broadcast()
        && !is_cgnat
        && !is_benchmark
        && o[0] < 240
}

const fn is_allowed_upnp_host(ip: Ipv4Addr, allow_loopback_for_tests: bool) -> bool {
    if allow_loopback_for_tests && ip.is_loopback() {
        return true;
    }
    ip.is_private() && !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified()
}

pub fn detect_local_ipv4() -> Option<Ipv4Addr> {
    local_ipv4_for_target(SocketAddr::V4(SocketAddrV4::new(
        Ipv4Addr::new(192, 0, 2, 1),
        80,
    )))
}

fn local_ipv4_for_target(target: SocketAddr) -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // UDP connect queries the kernel route table without transmitting packets.
    sock.connect(target).ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn detect_default_gateway_ipv4() -> Option<Ipv4Addr> {
    let raw = std::fs::read("/proc/net/route").ok()?;
    if raw.len() > 64 * 1024 {
        return None;
    }
    let text = std::str::from_utf8(&raw).ok()?;
    parse_linux_proc_net_route_gateway(text)
}

#[cfg(any(target_os = "linux", test))]
fn parse_linux_proc_net_route_gateway(text: &str) -> Option<Ipv4Addr> {
    let mut best: Option<(u32, Ipv4Addr)> = None;
    for line in text.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(_iface) = fields.next() else {
            continue;
        };
        let Some(dest) = fields.next() else {
            continue;
        };
        let Some(gateway_hex) = fields.next() else {
            continue;
        };
        let Some(flags_hex) = fields.next() else {
            continue;
        };
        let _refcnt = fields.next();
        let _use_cnt = fields.next();
        let Some(metric_str) = fields.next() else {
            continue;
        };
        let Some(mask) = fields.next() else {
            continue;
        };
        if dest != "00000000" || mask != "00000000" {
            continue;
        }
        let Ok(flags) = u32::from_str_radix(flags_hex, 16) else {
            continue;
        };
        if (flags & 0x0002) == 0 {
            continue;
        }
        let Ok(raw_ip) = u32::from_str_radix(gateway_hex, 16) else {
            continue;
        };
        let ip = Ipv4Addr::from(raw_ip.to_ne_bytes());
        if ip.is_unspecified() {
            continue;
        }
        let metric = metric_str.parse::<u32>().unwrap_or(u32::MAX);
        if best.is_none_or(|(best_metric, _)| metric < best_metric) {
            best = Some((metric, ip));
        }
    }
    best.map(|(_, ip)| ip)
}

#[cfg(target_os = "windows")]
fn detect_default_gateway_ipv4() -> Option<Ipv4Addr> {
    const MIB_IPROUTE_TYPE_INDIRECT: u32 = 4;

    #[repr(C)]
    #[derive(Default)]
    struct MibIpForwardRow {
        dw_forward_dest: u32,
        dw_forward_mask: u32,
        dw_forward_policy: u32,
        dw_forward_next_hop: u32,
        dw_forward_if_index: u32,
        dw_forward_type: u32,
        dw_forward_proto: u32,
        dw_forward_age: u32,
        dw_forward_next_hop_as: u32,
        dw_forward_metric1: u32,
        dw_forward_metric2: u32,
        dw_forward_metric3: u32,
        dw_forward_metric4: u32,
        dw_forward_metric5: u32,
    }

    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetBestRoute(
            dw_dest_addr: u32,
            dw_source_addr: u32,
            p_best_route: *mut MibIpForwardRow,
        ) -> u32;
    }

    let mut row = MibIpForwardRow::default();
    let dest = u32::from_ne_bytes([192, 0, 2, 1]);
    // SAFETY: `row` is a valid aligned `MIB_IPFORWARDROW` out-parameter for `GetBestRoute`.
    let status = unsafe { GetBestRoute(dest, 0, &raw mut row) };
    if status != 0 || row.dw_forward_type != MIB_IPROUTE_TYPE_INDIRECT {
        return None;
    }
    let ip = Ipv4Addr::from(row.dw_forward_next_hop.to_ne_bytes());
    (ip.is_private() || ip.is_link_local()).then_some(ip)
}

#[cfg(target_os = "macos")]
fn detect_default_gateway_ipv4() -> Option<Ipv4Addr> {
    // ponytail: Runs once at startup or retry. SSDP multicast still discovers UPnP if route fails.
    let output = std::process::Command::new("/sbin/route")
        .args(["-n", "get", "default"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&output.stdout).ok()?;
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("gateway:")
            && let Ok(ip) = rest.trim().parse::<Ipv4Addr>()
            && (ip.is_private() || ip.is_link_local())
        {
            return Some(ip);
        }
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
const fn detect_default_gateway_ipv4() -> Option<Ipv4Addr> {
    None
}

fn build_pcp_map_request(
    local_ip: Ipv4Addr,
    nonce: [u8; 12],
    internal_port: u16,
    suggested_external_port: u16,
    suggested_external_ip: Ipv4Addr,
    lifetime_secs: u32,
) -> [u8; PCP_MAP_LEN] {
    let mut pkt = [0u8; PCP_MAP_LEN];
    pkt[0] = PCP_VERSION;
    pkt[1] = PCP_OPCODE_MAP;
    pkt[4..8].copy_from_slice(&lifetime_secs.to_be_bytes());
    pkt[18] = 0xFF;
    pkt[19] = 0xFF;
    pkt[20..24].copy_from_slice(&local_ip.octets());
    pkt[24..36].copy_from_slice(&nonce);
    pkt[36] = PCP_PROTOCOL_UDP;
    pkt[40..42].copy_from_slice(&internal_port.to_be_bytes());
    pkt[42..44].copy_from_slice(&suggested_external_port.to_be_bytes());
    pkt[54] = 0xFF;
    pkt[55] = 0xFF;
    pkt[56..60].copy_from_slice(&suggested_external_ip.octets());
    pkt
}

fn parse_pcp_map_response(
    buf: &[u8],
    expected_nonce: [u8; 12],
    expected_internal_port: u16,
    requested_lifetime_secs: u32,
) -> Result<PcpMapReply, PcpError> {
    if buf.len() < 4 {
        return Err(PcpError::InvalidResponse);
    }
    if buf[0] == NAT_PMP_VERSION {
        return Err(PcpError::UnsupportedVersion);
    }
    if buf[0] != PCP_VERSION || buf[1] != (PCP_OPCODE_RESPONSE_BIT | PCP_OPCODE_MAP) {
        return Err(PcpError::InvalidResponse);
    }
    let result_code = buf[3];
    if result_code == PCP_RESULT_UNSUPP_VERSION {
        return Err(PcpError::UnsupportedVersion);
    }
    if result_code != PCP_RESULT_SUCCESS {
        return Err(PcpError::Rejected(result_code));
    }
    if buf.len() < PCP_MAP_LEN
        || buf[24..36] != expected_nonce
        || buf[36] != PCP_PROTOCOL_UDP
        || u16::from_be_bytes([buf[40], buf[41]]) != expected_internal_port
    {
        return Err(PcpError::InvalidResponse);
    }
    let lease_secs = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let external_port = u16::from_be_bytes([buf[42], buf[43]]);
    if buf[44..54] != [0u8; 10] || buf[54] != 0xFF || buf[55] != 0xFF {
        return Err(PcpError::InvalidResponse);
    }
    let external_ip = Ipv4Addr::new(buf[56], buf[57], buf[58], buf[59]);
    if requested_lifetime_secs > 0
        && (external_ip.is_unspecified() || external_port == 0 || lease_secs == 0)
    {
        return Err(PcpError::InvalidResponse);
    }
    Ok(PcpMapReply {
        external_ip,
        external_port,
        lease_secs,
    })
}

#[allow(clippy::too_many_arguments)]
fn request_pcp_mapping(
    gateway: SocketAddr,
    local_ip: Ipv4Addr,
    nonce: [u8; 12],
    internal_port: u16,
    suggested_external_port: u16,
    suggested_external_ip: Ipv4Addr,
    lifetime_secs: u32,
    timeout: Duration,
) -> Result<PcpMapReply, PcpError> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).map_err(|_| PcpError::Io)?;
    sock.set_read_timeout(Some(timeout))
        .map_err(|_| PcpError::Io)?;
    sock.set_write_timeout(Some(timeout))
        .map_err(|_| PcpError::Io)?;
    let req = build_pcp_map_request(
        local_ip,
        nonce,
        internal_port,
        suggested_external_port,
        suggested_external_ip,
        lifetime_secs,
    );
    sock.send_to(&req, gateway).map_err(|_| PcpError::Io)?;
    let mut buf = [0u8; 128];
    let (len, from) = sock.recv_from(&mut buf).map_err(|_| PcpError::Io)?;
    if from.ip() != gateway.ip() {
        return Err(PcpError::InvalidResponse);
    }
    parse_pcp_map_response(&buf[..len], nonce, internal_port, lifetime_secs)
}

fn request_nat_pmp_mapping(
    gateway: SocketAddr,
    internal_port: u16,
    external_port: u16,
    lifetime_secs: u32,
    timeout: Duration,
) -> Option<(Ipv4Addr, u16, u32)> {
    let external_ip = query_nat_pmp_external_ip(gateway, timeout)?;
    let (mapped_port, granted_lease) = send_nat_pmp_udp_map(
        gateway,
        internal_port,
        external_port,
        lifetime_secs,
        timeout,
    )?;
    if lifetime_secs > 0 && (mapped_port == 0 || granted_lease == 0) {
        return None;
    }
    Some((external_ip, mapped_port, granted_lease))
}

fn query_nat_pmp_external_ip(gateway: SocketAddr, timeout: Duration) -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.set_read_timeout(Some(timeout)).ok()?;
    sock.set_write_timeout(Some(timeout)).ok()?;
    sock.send_to(&[NAT_PMP_VERSION, NAT_PMP_OPCODE_EXTERNAL_IP], gateway)
        .ok()?;
    let mut buf = [0u8; 32];
    let (len, from) = sock.recv_from(&mut buf).ok()?;
    if from.ip() != gateway.ip() || len < 12 {
        return None;
    }
    if buf[0] != NAT_PMP_VERSION
        || buf[1] != (NAT_PMP_RESPONSE_BIT | NAT_PMP_OPCODE_EXTERNAL_IP)
        || u16::from_be_bytes([buf[2], buf[3]]) != 0
    {
        return None;
    }
    let ip = Ipv4Addr::new(buf[8], buf[9], buf[10], buf[11]);
    (!ip.is_unspecified()).then_some(ip)
}

fn send_nat_pmp_udp_map(
    gateway: SocketAddr,
    internal_port: u16,
    external_port: u16,
    lifetime_secs: u32,
    timeout: Duration,
) -> Option<(u16, u32)> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.set_read_timeout(Some(timeout)).ok()?;
    sock.set_write_timeout(Some(timeout)).ok()?;
    let mut req = [0u8; 12];
    req[0] = NAT_PMP_VERSION;
    req[1] = NAT_PMP_OPCODE_MAP_UDP;
    req[4..6].copy_from_slice(&internal_port.to_be_bytes());
    req[6..8].copy_from_slice(&external_port.to_be_bytes());
    req[8..12].copy_from_slice(&lifetime_secs.to_be_bytes());
    sock.send_to(&req, gateway).ok()?;

    let mut buf = [0u8; 32];
    let (len, from) = sock.recv_from(&mut buf).ok()?;
    if from.ip() != gateway.ip() || len < 16 {
        return None;
    }
    if buf[0] != NAT_PMP_VERSION
        || buf[1] != (NAT_PMP_RESPONSE_BIT | NAT_PMP_OPCODE_MAP_UDP)
        || u16::from_be_bytes([buf[2], buf[3]]) != 0
    {
        return None;
    }
    if u16::from_be_bytes([buf[8], buf[9]]) != internal_port {
        return None;
    }
    let mapped_external = u16::from_be_bytes([buf[10], buf[11]]);
    let granted_lease = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
    Some((mapped_external, granted_lease))
}

fn ssdp_discover_locations(
    local_ip: Ipv4Addr,
    ssdp_target: SocketAddr,
    allow_loopback_for_tests: bool,
    shutdown: &(Mutex<bool>, Condvar),
) -> Vec<(Ipv4Addr, String)> {
    let bind_ip = if allow_loopback_for_tests {
        Ipv4Addr::LOCALHOST
    } else {
        local_ip
    };
    let Ok(sock) = UdpSocket::bind((bind_ip, 0)) else {
        return Vec::new();
    };
    if !allow_loopback_for_tests {
        // Pin SSDP multicast to the routed LAN interface so multi-homed Windows/Linux hosts
        // do not transmit M-SEARCH out WSL, Docker, or Hyper-V virtual adapters.
        let _ = socket2::SockRef::from(&sock).set_multicast_if_v4(&local_ip);
        let _ = sock.set_multicast_ttl_v4(2);
    }
    let _ = sock.set_read_timeout(Some(Duration::from_millis(250)));
    for st in SSDP_SEARCH_TARGETS {
        let req = format!(
            "M-SEARCH * HTTP/1.1\r\nHOST: {SSDP_MULTICAST_IP}:{SSDP_MULTICAST_PORT}\r\nMAN: \"ssdp:discover\"\r\nMX: 1\r\nST: {st}\r\n\r\n"
        );
        let _ = sock.send_to(req.as_bytes(), ssdp_target);
    }

    let mut locations = Vec::new();
    let mut seen = HashSet::new();
    let deadline = Instant::now() + SSDP_DISCOVERY_TIMEOUT;
    let mut buf = vec![0u8; 2_048];
    while Instant::now() < deadline
        && locations.len() < MAX_SSDP_RESPONSES
        && !is_shutdown(shutdown)
    {
        match sock.recv_from(&mut buf) {
            Ok((len, SocketAddr::V4(from))) => {
                if let Ok(text) = std::str::from_utf8(&buf[..len])
                    && let Some(loc) = parse_ssdp_location(text)
                    && seen.insert(loc.clone())
                {
                    locations.push((*from.ip(), loc));
                }
            }
            Ok((_, SocketAddr::V6(_))) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    locations
}

fn discover_upnp_igd_services(
    local_ip: Ipv4Addr,
    gateway_ip: Option<Ipv4Addr>,
    ssdp_target: SocketAddr,
    allow_loopback_for_tests: bool,
    shutdown: &(Mutex<bool>, Condvar),
) -> Vec<UpnpControlEndpoint> {
    let locations =
        ssdp_discover_locations(local_ip, ssdp_target, allow_loopback_for_tests, shutdown);
    let mut endpoints = Vec::new();
    for (sender_ip, loc) in locations {
        if is_shutdown(shutdown) {
            break;
        }
        let Some((addr, path)) = parse_validated_http_url(&loc, allow_loopback_for_tests) else {
            continue;
        };
        if *addr.ip() != sender_ip {
            continue;
        }
        if !allow_loopback_for_tests && *addr.ip() == local_ip {
            continue;
        }
        let is_gateway = gateway_ip.is_some_and(|gw| *addr.ip() == gw);
        if let Some(xml) = http_get_bounded(addr, &path, UPNP_IO_TIMEOUT) {
            for ep in extract_upnp_control_endpoints(addr, &path, &xml, allow_loopback_for_tests) {
                if is_gateway {
                    endpoints.insert(0, ep);
                } else {
                    endpoints.push(ep);
                }
            }
        }
    }
    endpoints
}

fn parse_ssdp_location(response: &str) -> Option<String> {
    response.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("location") {
            let loc = value.trim();
            (!loc.is_empty()).then(|| loc.to_owned())
        } else {
            None
        }
    })
}

fn parse_validated_http_url(
    raw: &str,
    allow_loopback_for_tests: bool,
) -> Option<(SocketAddrV4, String)> {
    let rest = raw.trim().strip_prefix("http://")?;
    let (authority, path) = rest
        .find('/')
        .map_or((rest, "/"), |idx| (&rest[..idx], &rest[idx..]));
    if authority.contains('@') || authority.is_empty() {
        return None;
    }
    let (host_str, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        (h, p.parse::<u16>().ok()?)
    } else {
        (authority, 80)
    };
    let ip: Ipv4Addr = host_str.parse().ok()?;
    if !is_allowed_upnp_host(ip, allow_loopback_for_tests) {
        return None;
    }
    if path.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return None;
    }
    Some((SocketAddrV4::new(ip, port), path.to_owned()))
}

fn resolve_relative_control_path(base_path: &str, control_url: &str) -> Option<String> {
    let resolved =
        if control_url.starts_with('/') {
            control_url.to_owned()
        } else {
            let dir = base_path.rsplit_once('/').map_or("/", |(prefix, _)| {
                if prefix.is_empty() { "/" } else { prefix }
            });
            if dir == "/" {
                format!("/{control_url}")
            } else {
                format!("{dir}/{control_url}")
            }
        };
    if resolved.bytes().any(|b| b <= 0x20 || b == 0x7F) {
        return None;
    }
    Some(resolved)
}

fn extract_upnp_control_endpoints(
    base_addr: SocketAddrV4,
    base_path: &str,
    xml: &str,
    allow_loopback_for_tests: bool,
) -> Vec<UpnpControlEndpoint> {
    const WANTED_SERVICES: [&str; 3] = [
        "urn:schemas-upnp-org:service:WANIPConnection:2",
        "urn:schemas-upnp-org:service:WANIPConnection:1",
        "urn:schemas-upnp-org:service:WANPPPConnection:1",
    ];
    let mut found = Vec::new();
    let mut cursor = xml;
    while let Some((block, rest)) = next_xml_element(cursor, "service") {
        cursor = rest;
        let Some(service_type) = extract_xml_tag(block, "serviceType") else {
            continue;
        };
        if !WANTED_SERVICES.contains(&service_type) {
            continue;
        }
        let Some(control_url) = extract_xml_tag(block, "controlURL") else {
            continue;
        };
        let endpoint = if control_url.starts_with("http://") {
            let Some((addr, path)) =
                parse_validated_http_url(control_url, allow_loopback_for_tests)
            else {
                continue;
            };
            if *addr.ip() != *base_addr.ip() {
                continue;
            }
            UpnpControlEndpoint {
                addr,
                path,
                service_type: service_type.to_owned(),
            }
        } else {
            let Some(path) = resolve_relative_control_path(base_path, control_url) else {
                continue;
            };
            UpnpControlEndpoint {
                addr: base_addr,
                path,
                service_type: service_type.to_owned(),
            }
        };
        found.push(endpoint);
    }
    found
}

/// Finds the next XML element whose local tag name matches `tag` (ignoring optional namespace prefix).
fn next_xml_element<'a>(xml: &'a str, tag: &str) -> Option<(&'a str, &'a str)> {
    let lower_xml = xml.to_ascii_lowercase();
    let lower_tag = tag.to_ascii_lowercase();
    let bytes = lower_xml.as_bytes();
    let mut offset = 0;

    while let Some(rel) = lower_xml[offset..].find('<') {
        let start = offset + rel;
        let name_start = start + 1;
        if bytes
            .get(name_start)
            .is_none_or(|&b| b == b'/' || b == b'!' || b == b'?')
        {
            offset = name_start;
            continue;
        }
        let rel_gt = lower_xml[name_start..].find('>')?;
        let open_end = name_start + rel_gt;
        if open_end > name_start && bytes[open_end - 1] == b'/' {
            offset = open_end + 1;
            continue;
        }
        let header = &lower_xml[name_start..open_end];
        let full_name = header.split_whitespace().next().unwrap_or("");
        let local_name = full_name
            .rsplit_once(':')
            .map_or(full_name, |(_, local)| local);
        if local_name != lower_tag {
            offset = open_end + 1;
            continue;
        }
        let content_start = open_end + 1;
        let close_exact = format!("</{full_name}>");
        if let Some(rel_close) = lower_xml[content_start..].find(&close_exact) {
            let content_end = content_start + rel_close;
            let after_close = content_end + close_exact.len();
            return Some((&xml[content_start..content_end], &xml[after_close..]));
        }
        offset = content_start;
    }
    None
}

fn extract_xml_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    next_xml_element(xml, tag).map(|(body, _)| body.trim())
}

fn request_upnp_mapping(
    endpoint: &UpnpControlEndpoint,
    local_ip: Ipv4Addr,
    internal_port: u16,
    external_port: u16,
    lease_secs: u32,
    timeout: Duration,
) -> Option<(Ipv4Addr, u16, u32)> {
    let external_ip = upnp_get_external_ip(endpoint, timeout)?;
    let (mapped_port, granted_lease) = upnp_add_port_mapping(
        endpoint,
        local_ip,
        internal_port,
        external_port,
        lease_secs,
        timeout,
    )?;
    Some((external_ip, mapped_port, granted_lease))
}

fn upnp_get_external_ip(endpoint: &UpnpControlEndpoint, timeout: Duration) -> Option<Ipv4Addr> {
    let body = format!(
        "<?xml version=\"1.0\"?>\
        <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
        s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
        <s:Body><u:GetExternalIPAddress xmlns:u=\"{}\"/></s:Body></s:Envelope>",
        endpoint.service_type
    );
    let (status, resp) = http_post_soap(endpoint, "GetExternalIPAddress", &body, timeout)?;
    if status != 200 {
        return None;
    }
    let ip = extract_xml_tag(&resp, "NewExternalIPAddress")?
        .parse::<Ipv4Addr>()
        .ok()?;
    (!ip.is_unspecified()).then_some(ip)
}

fn upnp_add_port_mapping(
    endpoint: &UpnpControlEndpoint,
    local_ip: Ipv4Addr,
    internal_port: u16,
    external_port: u16,
    lease_secs: u32,
    timeout: Duration,
) -> Option<(u16, u32)> {
    match try_upnp_add_with_725_fallback(
        endpoint,
        local_ip,
        internal_port,
        external_port,
        lease_secs,
        timeout,
    ) {
        Ok(granted_lease) => Some((external_port, granted_lease)),
        Err(Some("718")) => {
            // UPnP error 718 (ConflictInMappingEntry): another LAN host holds external_port.
            let alt_port = 49_152_u16.saturating_add(u16::from_le_bytes([
                local_ip.octets()[3],
                (internal_port & 0x3F) as u8,
            ]));
            if alt_port == external_port {
                return None;
            }
            try_upnp_add_with_725_fallback(
                endpoint,
                local_ip,
                internal_port,
                alt_port,
                lease_secs,
                timeout,
            )
            .ok()
            .map(|granted| (alt_port, granted))
        }
        Err(_) => None,
    }
}

fn try_upnp_add_with_725_fallback(
    endpoint: &UpnpControlEndpoint,
    local_ip: Ipv4Addr,
    internal_port: u16,
    external_port: u16,
    lease_secs: u32,
    timeout: Duration,
) -> Result<u32, Option<&'static str>> {
    let Some((status, resp)) = send_upnp_add_port_mapping(
        endpoint,
        local_ip,
        internal_port,
        external_port,
        lease_secs,
        timeout,
    ) else {
        return Err(None);
    };
    if status == 200 {
        return Ok(lease_secs);
    }
    let error_code = extract_xml_tag(&resp, "errorCode");
    if lease_secs > 0 && error_code == Some("725") {
        let Some((retry_status, _)) = send_upnp_add_port_mapping(
            endpoint,
            local_ip,
            internal_port,
            external_port,
            0,
            timeout,
        ) else {
            return Err(None);
        };
        if retry_status == 200 {
            return Ok(0);
        }
        return Err(None);
    }
    if error_code == Some("718") {
        return Err(Some("718"));
    }
    Err(None)
}

fn send_upnp_add_port_mapping(
    endpoint: &UpnpControlEndpoint,
    local_ip: Ipv4Addr,
    internal_port: u16,
    external_port: u16,
    lease_secs: u32,
    timeout: Duration,
) -> Option<(u16, String)> {
    let body = format!(
        "<?xml version=\"1.0\"?>\
        <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
        s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
        <s:Body><u:AddPortMapping xmlns:u=\"{}\">\
        <NewRemoteHost></NewRemoteHost>\
        <NewExternalPort>{external_port}</NewExternalPort>\
        <NewProtocol>UDP</NewProtocol>\
        <NewInternalPort>{internal_port}</NewInternalPort>\
        <NewInternalClient>{local_ip}</NewInternalClient>\
        <NewEnabled>1</NewEnabled>\
        <NewPortMappingDescription>{UPNP_PORT_DESCRIPTION}</NewPortMappingDescription>\
        <NewLeaseDuration>{lease_secs}</NewLeaseDuration>\
        </u:AddPortMapping></s:Body></s:Envelope>",
        endpoint.service_type
    );
    http_post_soap(endpoint, "AddPortMapping", &body, timeout)
}

fn upnp_delete_port_mapping(
    endpoint: &UpnpControlEndpoint,
    external_port: u16,
    timeout: Duration,
) -> bool {
    let body = format!(
        "<?xml version=\"1.0\"?>\
        <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
        s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
        <s:Body><u:DeletePortMapping xmlns:u=\"{}\">\
        <NewRemoteHost></NewRemoteHost>\
        <NewExternalPort>{external_port}</NewExternalPort>\
        <NewProtocol>UDP</NewProtocol>\
        </u:DeletePortMapping></s:Body></s:Envelope>",
        endpoint.service_type
    );
    http_post_soap(endpoint, "DeletePortMapping", &body, timeout)
        .is_some_and(|(status, _)| status == 200)
}

fn http_get_bounded(addr: SocketAddrV4, path: &str, timeout: Duration) -> Option<String> {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\nAccept: text/xml, application/xml\r\n\r\n"
    );
    let (status, body) = http_exchange_bounded(
        addr,
        request.as_bytes(),
        MAX_UPNP_DESCRIPTION_BYTES,
        timeout,
    )?;
    (status == 200).then_some(body)
}

fn http_post_soap(
    endpoint: &UpnpControlEndpoint,
    action: &str,
    body: &str,
    timeout: Duration,
) -> Option<(u16, String)> {
    let request = format!(
        "POST {} HTTP/1.1\r\n\
        Host: {}\r\n\
        Content-Type: text/xml; charset=\"utf-8\"\r\n\
        Content-Length: {}\r\n\
        SOAPACTION: \"{}#{action}\"\r\n\
        Connection: close\r\n\r\n\
        {body}",
        endpoint.path,
        endpoint.addr,
        body.len(),
        endpoint.service_type
    );
    http_exchange_bounded(
        endpoint.addr,
        request.as_bytes(),
        MAX_UPNP_SOAP_RESPONSE_BYTES,
        timeout,
    )
}

fn http_exchange_bounded(
    addr: SocketAddrV4,
    request: &[u8],
    max_bytes: usize,
    timeout: Duration,
) -> Option<(u16, String)> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::V4(addr), timeout).ok()?;
    stream.set_read_timeout(Some(timeout)).ok()?;
    stream.set_write_timeout(Some(timeout)).ok()?;
    stream.write_all(request).ok()?;
    let mut raw = Vec::new();
    let mut limited = stream.take((max_bytes + 4_096) as u64);
    let _ = limited.read_to_end(&mut raw);
    parse_http_response_bytes(&raw, max_bytes)
}

fn parse_http_response_bytes(raw: &[u8], max_bytes: usize) -> Option<(u16, String)> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let headers = std::str::from_utf8(&raw[..split]).ok()?;
    let body_bytes = &raw[split + 4..];
    let status = headers
        .lines()
        .next()?
        .split_whitespace()
        .nth(1)?
        .parse::<u16>()
        .ok()?;
    let is_chunked = headers.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.to_ascii_lowercase().contains("chunked")
        })
    });
    let decoded_bytes = if is_chunked {
        decode_chunked_body(body_bytes, max_bytes)?
    } else {
        let len = body_bytes.len().min(max_bytes);
        body_bytes[..len].to_vec()
    };
    Some((status, String::from_utf8_lossy(&decoded_bytes).into_owned()))
}

fn decode_chunked_body(raw: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut rest = raw;
    for _ in 0..512 {
        let crlf = rest.windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&rest[..crlf]).ok()?;
        let hex = size_line.split(';').next()?.trim();
        let len = usize::from_str_radix(hex, 16).ok()?;
        let after_size = &rest[crlf + 2..];
        if len == 0 {
            return Some(out);
        }
        if len > max_bytes.saturating_sub(out.len()) {
            return None;
        }
        let end = len.checked_add(2)?;
        if after_size.get(len..end) != Some(b"\r\n") {
            return None;
        }
        out.extend_from_slice(&after_size[..len]);
        rest = &after_size[end..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn pcp_map_round_trip_parses_external_endpoint_and_lease() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server_addr = server.local_addr().unwrap();
        let nonce = [0x42u8; 12];
        let local_ip = Ipv4Addr::new(192, 168, 1, 50);
        let wan_ip = Ipv4Addr::new(203, 0, 113, 19);

        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 128];
            let (len, from) = server.recv_from(&mut buf).unwrap();
            assert_eq!(len, PCP_MAP_LEN);
            assert_eq!(buf[0], PCP_VERSION);
            assert_eq!(buf[1], PCP_OPCODE_MAP);
            assert_eq!(&buf[24..36], &nonce);
            let mut resp = [0u8; PCP_MAP_LEN];
            resp[0] = PCP_VERSION;
            resp[1] = PCP_OPCODE_RESPONSE_BIT | PCP_OPCODE_MAP;
            resp[3] = PCP_RESULT_SUCCESS;
            resp[4..8].copy_from_slice(&1800u32.to_be_bytes());
            resp[24..36].copy_from_slice(&nonce);
            resp[36] = PCP_PROTOCOL_UDP;
            resp[40..42].copy_from_slice(&8081u16.to_be_bytes());
            resp[42..44].copy_from_slice(&8081u16.to_be_bytes());
            resp[54] = 0xFF;
            resp[55] = 0xFF;
            resp[56..60].copy_from_slice(&wan_ip.octets());
            server.send_to(&resp, from).unwrap();
        });

        let reply = request_pcp_mapping(
            server_addr,
            local_ip,
            nonce,
            8081,
            8081,
            Ipv4Addr::UNSPECIFIED,
            3600,
            Duration::from_secs(2),
        )
        .expect("pcp map succeeds");
        handle.join().unwrap();
        assert_eq!(reply.external_ip, wan_ip);
        assert_eq!(reply.external_port, 8081);
        assert_eq!(reply.lease_secs, 1800);
    }

    #[test]
    fn pcp_unsupported_version_falls_back_cleanly_to_nat_pmp() {
        let server = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server_addr = server.local_addr().unwrap();
        let wan_ip = Ipv4Addr::new(203, 0, 113, 44);

        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 128];
            let (_, from) = server.recv_from(&mut buf).unwrap();
            let unsupported = [NAT_PMP_VERSION, 0x80, 0x00, 0x01, 0, 0, 0, 1];
            server.send_to(&unsupported, from).unwrap();

            let (len, from) = server.recv_from(&mut buf).unwrap();
            assert_eq!(&buf[..len], &[0, 0]);
            let mut ip_resp = [0u8; 12];
            ip_resp[0] = NAT_PMP_VERSION;
            ip_resp[1] = NAT_PMP_RESPONSE_BIT | NAT_PMP_OPCODE_EXTERNAL_IP;
            ip_resp[8..12].copy_from_slice(&wan_ip.octets());
            server.send_to(&ip_resp, from).unwrap();

            let (len, from) = server.recv_from(&mut buf).unwrap();
            assert_eq!(len, 12);
            assert_eq!(buf[1], NAT_PMP_OPCODE_MAP_UDP);
            let mut map_resp = [0u8; 16];
            map_resp[0] = NAT_PMP_VERSION;
            map_resp[1] = NAT_PMP_RESPONSE_BIT | NAT_PMP_OPCODE_MAP_UDP;
            map_resp[8..10].copy_from_slice(&8081u16.to_be_bytes());
            map_resp[10..12].copy_from_slice(&8081u16.to_be_bytes());
            map_resp[12..16].copy_from_slice(&3600u32.to_be_bytes());
            server.send_to(&map_resp, from).unwrap();
        });

        let pcp_err = request_pcp_mapping(
            server_addr,
            Ipv4Addr::new(192, 168, 1, 10),
            [7u8; 12],
            8081,
            8081,
            Ipv4Addr::UNSPECIFIED,
            3600,
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert_eq!(pcp_err, PcpError::UnsupportedVersion);

        let (ip, port, lease) =
            request_nat_pmp_mapping(server_addr, 8081, 8081, 3600, Duration::from_secs(2))
                .expect("nat-pmp succeeds");
        handle.join().unwrap();
        assert_eq!(ip, wan_ip);
        assert_eq!(port, 8081);
        assert_eq!(lease, 3600);
    }

    #[test]
    fn upnp_igd_discovers_maps_with_725_fallback_and_deletes() {
        let http = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let http_addr = http.local_addr().unwrap();
        let ssdp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ssdp_addr = ssdp.local_addr().unwrap();
        let wan_ip = Ipv4Addr::new(203, 0, 113, 88);

        let ssdp_thread = std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            let (_, from) = ssdp.recv_from(&mut buf).unwrap();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nLOCATION: http://{http_addr}/upnp/rootDesc.xml\r\nST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n"
            );
            ssdp.send_to(reply.as_bytes(), from).unwrap();
        });

        let http_thread = std::thread::spawn(move || {
            let mut add_attempts = 0u8;
            for _ in 0..5 {
                let (mut conn, _) = http.accept().unwrap();
                let mut req_buf = [0u8; 4096];
                let n = conn.read(&mut req_buf).unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let (status, body) = if req.starts_with("GET /upnp/rootDesc.xml") {
                    (
                        "200 OK",
                        "<root><scpd:service><scpd:serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</scpd:serviceType><scpd:controlURL>ctl/IPConn</scpd:controlURL></scpd:service></root>".to_owned(),
                    )
                } else if req.starts_with("POST /upnp/ctl/IPConn")
                    && req.contains("GetExternalIPAddress")
                {
                    (
                        "200 OK",
                        format!("<u:NewExternalIPAddress>{wan_ip}</u:NewExternalIPAddress>"),
                    )
                } else if req.contains("AddPortMapping") {
                    add_attempts += 1;
                    if add_attempts == 1 {
                        assert!(req.contains("<NewLeaseDuration>3600</NewLeaseDuration>"));
                        (
                            "500 Internal Server Error",
                            "<s:errorCode>725</s:errorCode>".to_owned(),
                        )
                    } else {
                        assert!(req.contains("<NewLeaseDuration>0</NewLeaseDuration>"));
                        ("200 OK", "<u:AddPortMappingResponse/>".to_owned())
                    }
                } else if req.contains("DeletePortMapping") {
                    assert!(req.contains("<NewExternalPort>8081</NewExternalPort>"));
                    ("200 OK", "<u:DeletePortMappingResponse/>".to_owned())
                } else {
                    ("404 Not Found", String::new())
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                conn.write_all(resp.as_bytes()).unwrap();
            }
        });

        let shutdown = (Mutex::new(false), Condvar::new());
        let endpoints =
            discover_upnp_igd_services(Ipv4Addr::LOCALHOST, None, ssdp_addr, true, &shutdown);
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].path, "/upnp/ctl/IPConn");
        let (ip, port, lease) = request_upnp_mapping(
            &endpoints[0],
            Ipv4Addr::new(192, 168, 1, 20),
            8081,
            8081,
            3600,
            Duration::from_secs(2),
        )
        .expect("upnp add port mapping with 725 fallback");
        assert_eq!(ip, wan_ip);
        assert_eq!(port, 8081);
        assert_eq!(lease, 0);
        assert!(upnp_delete_port_mapping(
            &endpoints[0],
            8081,
            Duration::from_secs(2)
        ));

        ssdp_thread.join().unwrap();
        http_thread.join().unwrap();
    }

    #[test]
    fn upnp_igd_retries_alternate_external_port_on_718_conflict() {
        let http = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let http_addr = match http.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };
        let wan_ip = Ipv4Addr::new(203, 0, 113, 99);
        let endpoint = UpnpControlEndpoint {
            addr: http_addr,
            path: "/ctl/IPConn".to_owned(),
            service_type: "urn:schemas-upnp-org:service:WANIPConnection:2".to_owned(),
        };

        let server = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut conn, _) = http.accept().unwrap();
                let mut req_buf = [0u8; 4096];
                let n = conn.read(&mut req_buf).unwrap();
                let req = String::from_utf8_lossy(&req_buf[..n]);
                let (status, body) = match idx {
                    0 => (
                        "200 OK",
                        format!("<NewExternalIPAddress>{wan_ip}</NewExternalIPAddress>"),
                    ),
                    1 => {
                        assert!(req.contains("<NewExternalPort>8081</NewExternalPort>"));
                        (
                            "500 Internal Server Error",
                            "<errorCode>718</errorCode>".to_owned(),
                        )
                    }
                    _ => {
                        assert!(!req.contains("<NewExternalPort>8081</NewExternalPort>"));
                        assert!(req.contains("<NewInternalPort>8081</NewInternalPort>"));
                        ("200 OK", "<u:AddPortMappingResponse/>".to_owned())
                    }
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                conn.write_all(resp.as_bytes()).unwrap();
            }
        });

        let (ip, mapped_port, lease) = request_upnp_mapping(
            &endpoint,
            Ipv4Addr::new(192, 168, 1, 25),
            8081,
            8081,
            3600,
            Duration::from_secs(2),
        )
        .expect("upnp 718 conflict should remap to alternate external port");
        server.join().unwrap();
        assert_eq!(ip, wan_ip);
        assert_ne!(mapped_port, 8081);
        assert_eq!(lease, 3600);
    }

    #[test]
    fn upnp_chunked_decoder_handles_utf8_split_and_rejects_overflow_without_panicking() {
        // Split a 3-byte UTF-8 character across chunk boundaries + invalid Latin-1 byte.
        let mut raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding:chunked\r\n\r\n".to_vec();
        raw.extend_from_slice(b"5\r\n<n>\xE2\x9C\r\n");
        raw.extend_from_slice(b"6\r\n\x93\xFF</n>\r\n0\r\n\r\n");
        let (status, body) =
            parse_http_response_bytes(&raw, 1024).expect("chunked decode succeeds");
        assert_eq!(status, 200);
        assert!(body.starts_with("<n>\u{2713}"));
        assert!(body.ends_with("</n>"));

        // Huge hex chunk length must return None instead of overflowing len + 2.
        let overflow =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nffffffffffffffff\r\nabc\r\n";
        assert!(parse_http_response_bytes(overflow, 1024).is_none());
    }

    #[test]
    fn rejects_cgnat_and_unspecified_external_addresses() {
        assert!(!is_advertisable_external_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2)),
            8081
        )));
        assert!(!is_advertisable_external_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
            8081
        )));
        assert!(!is_advertisable_external_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            8081
        )));
        assert!(!is_advertisable_external_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(240, 0, 0, 1)),
            8081
        )));
        assert!(is_advertisable_external_addr(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)),
            8081
        )));
    }

    #[test]
    fn upnp_url_parser_rejects_public_hosts_dns_names_and_spaces() {
        assert!(parse_validated_http_url("http://192.168.1.1:5000/root.xml", false).is_some());
        assert!(parse_validated_http_url("http://10.0.0.1/desc.xml", false).is_some());
        assert!(parse_validated_http_url("http://8.8.8.8:80/evil.xml", false).is_none());
        assert!(parse_validated_http_url("http://127.0.0.1:80/local.xml", false).is_none());
        assert!(parse_validated_http_url("http://router.local/desc.xml", false).is_none());
        assert!(parse_validated_http_url("https://192.168.1.1/desc.xml", false).is_none());
        assert!(parse_validated_http_url("http://192.168.1.1/a HTTP/1.1", false).is_none());
    }

    #[test]
    fn parses_linux_proc_net_route_default_gateway_by_lowest_metric_and_mask() {
        // Includes a /1 split-tunnel route (Mask 00000080), a malformed line, and two default routes.
        let sample = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
                      tun0\t00000000\t0100000A\t0003\t0\t0\t10\t00000080\t0\t0\t0\n\
                      badline\n\
                      wlan0\t00000000\t0201A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n\
                      eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n";
        let gw = parse_linux_proc_net_route_gateway(sample).expect("gateway parsed");
        #[cfg(target_endian = "little")]
        assert_eq!(gw, Ipv4Addr::new(192, 168, 1, 1));
        #[cfg(target_endian = "big")]
        assert_eq!(gw, Ipv4Addr::new(1, 1, 168, 192));
    }
}
