//! Pure-Rust synchronous mDNS responder for `_hap._tcp.local` accessories.
//!
//! Implements RFC 6762 and RFC 6763 DNS wire encoding and decoding for `_hap._tcp.local`
//! and `_services._dns-sd._udp.local` PTR, SRV, TXT, A, and AAAA records over a single
//! `polling::Poller` worker thread with dynamic service updates and `TTL=0` goodbye
//! packets on removal and shutdown.

use crate::shutdown::Shutdown;
use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};
use network_interface::{Addr, NetworkInterface, NetworkInterfaceConfig as _};
use polling::{Event as PollEvent, Events, Poller};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    collections::BTreeMap,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Standard mDNS multicast UDP port.
pub const MDNS_PORT: u16 = 5353;
/// Standard IPv4 mDNS multicast group address (`224.0.0.251`).
pub const MDNS_MULTICAST_V4: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
/// Bonjour service type advertised for HomeKit Accessory Protocol over IP.
pub const HAP_SERVICE_TYPE: &str = "_hap._tcp.local";
/// DNS-SD meta-query name for service type enumeration.
pub const DNS_SD_ENUMERATION_NAME: &str = "_services._dns-sd._udp.local";

/// DNS record type `A` (IPv4 address).
pub const DNS_TYPE_A: u16 = 1;
/// DNS record type `PTR` (domain name pointer).
pub const DNS_TYPE_PTR: u16 = 12;
/// DNS record type `TXT` (text strings).
pub const DNS_TYPE_TXT: u16 = 16;
/// DNS record type `AAAA` (IPv6 address).
pub const DNS_TYPE_AAAA: u16 = 28;
/// DNS record type `SRV` (service locator).
pub const DNS_TYPE_SRV: u16 = 33;
/// DNS query type `ANY`.
pub const DNS_TYPE_ANY: u16 = 255;

/// DNS class `IN` (Internet).
pub const DNS_CLASS_IN: u16 = 1;
/// RFC 6762 cache-flush bit set on unique SRV, TXT, A, and AAAA records.
pub const DNS_CLASS_CACHE_FLUSH: u16 = 0x8000;
/// RFC 6762 unicast-response bit (`QU`) in question `QCLASS`.
const DNS_CLASS_QU: u16 = 0x8000;

/// RFC 6762 default TTL for shared PTR records (75 minutes).
pub const TTL_PTR_SECS: u32 = 4_500;
/// RFC 6762 default TTL for unique host, SRV, and TXT records (2 minutes).
pub const TTL_HOST_SECS: u32 = 120;
/// RFC 6762 goodbye TTL instructing peers to flush cached records.
pub const TTL_GOODBYE_SECS: u32 = 0;

const MAX_MDNS_PACKET_BYTES: usize = 9_000;
const MAX_DNS_QUESTIONS: usize = 64;
const MAX_DNS_NAME_JUMPS: usize = 16;
const MAX_DNS_LABEL_BYTES: usize = 63;
const MAX_DNS_NAME_BYTES: usize = 255;
const MAX_TXT_ENTRY_BYTES: usize = 255;
const MAX_TXT_ENTRIES: usize = 32;
const MAX_ADVERTISED_SERVICES: usize = 256;
const MDNS_COMMAND_QUEUE_CAPACITY: usize = 128;
const MDNS_UDP_POLL_KEY: usize = 1;
const MDNS_POLL_INTERVAL: Duration = Duration::from_millis(250);
const ANNOUNCE_REPEAT_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
const MAX_INBOUND_PACKETS_PER_WAKE: usize = 64;

const _: () = {
    assert!(MAX_DNS_LABEL_BYTES == 63);
    assert!(MAX_DNS_NAME_BYTES == 255);
    assert!(MAX_ADVERTISED_SERVICES > 0);
    assert!(MDNS_COMMAND_QUEUE_CAPACITY > 0);
    assert!(MAX_INBOUND_PACKETS_PER_WAKE > 0);
};

/// Advertised HomeKit `_hap._tcp.local` service descriptor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsService {
    /// Stable registry key identifying this service (typically camera `profile_identity`).
    pub key: String,
    /// Single-label Bonjour instance name (1..=63 UTF-8 bytes, without `._hap._tcp.local`).
    pub instance_name: String,
    /// Single-label `.local` hostname (1..=63 ASCII letters, digits, or hyphens).
    pub host_label: String,
    /// TCP port serving HAP HTTP requests for this accessory.
    pub port: u16,
    /// HAP TXT key-value pairs (`c#`, `ff`, `id`, `md`, `pv`, `s#`, `sf`, `ci`, `sh`).
    pub txt_records: Vec<(String, String)>,
}

impl MdnsService {
    /// Validates labels, port bounds, and TXT entry limits before advertisement.
    ///
    /// # Errors
    /// Returns an error when any DNS label, port, or TXT record violates RFC 6763 bounds.
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.key.trim().is_empty(),
            "mDNS service key cannot be empty"
        );
        anyhow::ensure!(
            !self.instance_name.is_empty()
                && self.instance_name.len() <= MAX_DNS_LABEL_BYTES
                && !self.instance_name.bytes().any(|byte| byte == 0),
            "mDNS instance_name must contain 1 to {MAX_DNS_LABEL_BYTES} non-NUL bytes"
        );
        validate_host_label(&self.host_label)?;
        anyhow::ensure!(
            self.port >= crate::homekit::config::MIN_HOMEKIT_PORT,
            "mDNS service port must be at least {}",
            crate::homekit::config::MIN_HOMEKIT_PORT
        );
        anyhow::ensure!(
            self.txt_records.len() <= MAX_TXT_ENTRIES,
            "mDNS TXT record count cannot exceed {MAX_TXT_ENTRIES}"
        );
        for (key, value) in &self.txt_records {
            let entry_len = key.len() + 1 + value.len();
            anyhow::ensure!(
                !key.is_empty() && !key.contains('=') && entry_len <= MAX_TXT_ENTRY_BYTES,
                "mDNS TXT entry '{key}' exceeds {MAX_TXT_ENTRY_BYTES} bytes or contains '='"
            );
        }
        Ok(())
    }

    fn instance_labels(&self) -> Vec<&str> {
        vec![self.instance_name.as_str(), "_hap", "_tcp", "local"]
    }

    fn host_labels(&self) -> Vec<&str> {
        vec![self.host_label.as_str(), "local"]
    }
}

/// Parsed question section entry from an incoming mDNS query packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsQuestion {
    /// Lowercased domain labels (without trailing root label).
    pub labels: Vec<String>,
    /// Requested DNS record type (`QTYPE`).
    pub qtype: u16,
    /// Requested DNS class (`QCLASS` with the `QU` bit masked off).
    pub qclass: u16,
    /// `true` when the querier requested a unicast response (`QU` bit set).
    pub unicast_requested: bool,
}

/// Encoded DNS response produced for an incoming query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MdnsResponse {
    /// Wire-encoded DNS response message.
    pub payload: Vec<u8>,
    /// `true` when all matching questions requested a unicast response.
    pub unicast_requested: bool,
}

/// Packet emitted by an offline mDNS responder for deterministic testing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SentMdnsPacket {
    /// Destination address for the emitted DNS packet.
    pub destination: SocketAddr,
    /// Wire-encoded DNS response payload.
    pub payload: Vec<u8>,
}

enum ResponderCommand {
    Upsert(MdnsService),
    Remove(String),
    #[cfg(test)]
    InjectQuery {
        payload: Vec<u8>,
        from: SocketAddr,
    },
    Stop,
}

struct PendingAnnounce {
    next_at: Instant,
    remaining_index: usize,
}

/// Synchronous mDNS responder handle managing `_hap._tcp.local` advertisements.
pub struct MdnsResponder {
    commands_tx: Sender<ResponderCommand>,
    stop_flag: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    poller: Option<Arc<Poller>>,
    worker: Option<JoinHandle<()>>,
}

impl MdnsResponder {
    /// Starts a live mDNS responder for `_hap._tcp.local` services.
    ///
    /// On macOS, delegates registration to Apple's system `mDNSResponder` via `/usr/bin/dns-sd`
    /// when `bind` is unspecified (`0.0.0.0` / `::`) or loopback (`-lo`) so advertisements work
    /// across active interfaces without raw multicast socket privileges while honoring loopback
    /// isolation. For an explicit single-NIC `bind` address on macOS, or on other platforms (or if
    /// `dns-sd` is absent), binds a multicast UDP socket on port `5353` advertising only `bind`.
    ///
    /// # Errors
    /// Returns an error if no LAN address can be selected, the multicast socket cannot bind,
    /// or the responder thread cannot be spawned.
    pub fn start(bind: IpAddr, shutdown: Shutdown) -> anyhow::Result<Self> {
        #[cfg(target_os = "macos")]
        if (bind.is_unspecified() || bind.is_loopback())
            && std::path::Path::new(MACOS_DNS_SD_PATH).is_file()
        {
            return Self::start_macos_dns_sd(bind.is_loopback(), shutdown);
        }

        let addresses = resolve_advertised_addresses(bind);
        anyhow::ensure!(
            !addresses.is_empty(),
            "no routable LAN IP address is available for HomeKit mDNS advertisement"
        );
        let socket = bind_multicast_socket(bind, &addresses)?;
        let poller = Arc::new(Poller::new()?);
        let stop_flag = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let (commands_tx, commands_rx) = bounded(MDNS_COMMAND_QUEUE_CAPACITY);
        let worker_poller = Arc::clone(&poller);
        let worker_stop = Arc::clone(&stop_flag);
        let worker_error = Arc::clone(&last_error);
        let worker = thread::Builder::new()
            .name("homekit-mdns".to_owned())
            .spawn(move || {
                run_live_responder(
                    socket,
                    worker_poller,
                    addresses,
                    commands_rx,
                    worker_stop,
                    worker_error,
                    shutdown,
                );
            })?;
        Ok(Self {
            commands_tx,
            stop_flag,
            last_error,
            poller: Some(poller),
            worker: Some(worker),
        })
    }

    #[cfg(target_os = "macos")]
    fn start_macos_dns_sd(loopback_only: bool, shutdown: Shutdown) -> anyhow::Result<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let (commands_tx, commands_rx) = bounded(MDNS_COMMAND_QUEUE_CAPACITY);
        let worker_stop = Arc::clone(&stop_flag);
        let worker_error = Arc::clone(&last_error);
        let worker = thread::Builder::new()
            .name("homekit-mdns-bonjour".to_owned())
            .spawn(move || {
                run_macos_dns_sd_responder(
                    loopback_only,
                    commands_rx,
                    worker_stop,
                    worker_error,
                    shutdown,
                );
            })?;
        Ok(Self {
            commands_tx,
            stop_flag,
            last_error,
            poller: None,
            worker: Some(worker),
        })
    }

    /// Starts a deterministic in-memory responder thread without binding multicast UDP.
    ///
    /// Every emitted announce, query response, and `TTL=0` goodbye packet is sent to the
    /// returned bounded receiver so tests verify mDNS behavior without multicast privileges.
    ///
    /// # Errors
    /// Returns an error when `addresses` is empty or the responder thread cannot be spawned.
    pub fn start_offline(
        addresses: Vec<IpAddr>,
        shutdown: Shutdown,
    ) -> anyhow::Result<(Self, Receiver<SentMdnsPacket>)> {
        anyhow::ensure!(
            !addresses.is_empty(),
            "offline mDNS responder requires at least one advertised IP address"
        );
        let stop_flag = Arc::new(AtomicBool::new(false));
        let last_error = Arc::new(Mutex::new(None));
        let (commands_tx, commands_rx) = bounded(MDNS_COMMAND_QUEUE_CAPACITY);
        let (packets_tx, packets_rx) = bounded(256);
        let worker_stop = Arc::clone(&stop_flag);
        let worker = thread::Builder::new()
            .name("homekit-mdns-offline".to_owned())
            .spawn(move || {
                run_offline_responder(addresses, commands_rx, packets_tx, worker_stop, shutdown);
            })?;
        Ok((
            Self {
                commands_tx,
                stop_flag,
                last_error,
                poller: None,
                worker: Some(worker),
            },
            packets_rx,
        ))
    }

    /// Returns the most recent runtime advertisement error, if any.
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Inserts or updates an advertised accessory and triggers an announcement burst.
    ///
    /// # Errors
    /// Returns an error when `service` fails validation or the responder command queue is closed.
    pub fn upsert_service(&self, service: MdnsService) -> anyhow::Result<()> {
        service.validate()?;
        self.commands_tx
            .send(ResponderCommand::Upsert(service))
            .map_err(|_| anyhow::anyhow!("mDNS responder is stopped"))?;
        self.wake();
        Ok(())
    }

    /// Removes an advertised accessory by `key` and emits a `TTL=0` goodbye packet.
    ///
    /// # Errors
    /// Returns an error when the responder command queue is closed.
    pub fn remove_service(&self, key: &str) -> anyhow::Result<()> {
        self.commands_tx
            .send(ResponderCommand::Remove(key.to_owned()))
            .map_err(|_| anyhow::anyhow!("mDNS responder is stopped"))?;
        self.wake();
        Ok(())
    }

    /// Stops the responder, emits `TTL=0` goodbye packets for all services, and joins its thread.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        let _ = self.commands_tx.try_send(ResponderCommand::Stop);
        self.wake();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    fn wake(&self) {
        if let Some(poller) = &self.poller {
            let _ = poller.notify();
        }
    }

    #[cfg(test)]
    fn inject_query(&self, payload: Vec<u8>, from: SocketAddr) -> anyhow::Result<()> {
        self.commands_tx
            .send(ResponderCommand::InjectQuery { payload, from })
            .map_err(|_| anyhow::anyhow!("mDNS responder is stopped"))?;
        self.wake();
        Ok(())
    }
}

impl Drop for MdnsResponder {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Resolves IP addresses to advertise in mDNS `A`/`AAAA` records for `bind`.
#[must_use]
pub fn resolve_advertised_addresses(bind: IpAddr) -> Vec<IpAddr> {
    if !bind.is_unspecified() {
        return vec![bind];
    }
    let Ok(interfaces) = NetworkInterface::show() else {
        return Vec::new();
    };
    let mut ipv4 = Vec::new();
    let mut ipv6 = Vec::new();
    for interface in interfaces {
        for addr in interface.addr {
            match addr {
                Addr::V4(v4) if is_lan_ipv4(v4.ip) => ipv4.push(IpAddr::V4(v4.ip)),
                Addr::V6(v6) if bind.is_ipv6() && is_lan_ipv6(v6.ip) => {
                    ipv6.push(IpAddr::V6(v6.ip));
                }
                _ => {}
            }
        }
    }
    ipv4.sort_unstable();
    ipv4.dedup();
    ipv6.sort_unstable();
    ipv6.dedup();
    ipv4.extend(ipv6);
    ipv4
}

const fn is_lan_ipv4(ip: Ipv4Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_link_local()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && !ip.is_broadcast()
}

const fn is_lan_ipv6(ip: std::net::Ipv6Addr) -> bool {
    !ip.is_loopback()
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && (ip.segments()[0] & 0xffc0) != 0xfe80
}

struct PollerSocketGuard<'a> {
    poller: &'a Poller,
    socket: &'a UdpSocket,
}

impl Drop for PollerSocketGuard<'_> {
    fn drop(&mut self) {
        let _ = self.poller.delete(self.socket);
    }
}

fn bind_multicast_socket(bind: IpAddr, addresses: &[IpAddr]) -> anyhow::Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT).into())?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_multicast_ttl_v4(255)?;
    if let IpAddr::V4(v4) = bind
        && !v4.is_unspecified()
    {
        socket.set_multicast_if_v4(&v4)?;
    }

    let mut joined = false;
    for address in addresses {
        if let IpAddr::V4(v4) = *address
            && socket.join_multicast_v4(&MDNS_MULTICAST_V4, &v4).is_ok()
        {
            joined = true;
        }
    }
    if !joined {
        let interface = match bind {
            IpAddr::V4(v4) => v4,
            IpAddr::V6(_) => Ipv4Addr::UNSPECIFIED,
        };
        socket.join_multicast_v4(&MDNS_MULTICAST_V4, &interface)?;
    }
    socket.set_nonblocking(true)?;
    Ok(socket.into())
}

struct ResponderState {
    addresses: Vec<IpAddr>,
    services: BTreeMap<String, MdnsService>,
    pending_announces: BTreeMap<String, PendingAnnounce>,
}

impl ResponderState {
    const fn new(addresses: Vec<IpAddr>) -> Self {
        Self {
            addresses,
            services: BTreeMap::new(),
            pending_announces: BTreeMap::new(),
        }
    }

    fn apply_command(
        &mut self,
        command: ResponderCommand,
        now: Instant,
        emit: &mut impl FnMut(SocketAddr, Vec<u8>),
    ) -> bool {
        let multicast = SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));
        match command {
            ResponderCommand::Upsert(service) => {
                if !self.services.contains_key(&service.key)
                    && self.services.len() >= MAX_ADVERTISED_SERVICES
                {
                    tracing::warn!(
                        key = %service.key,
                        "HomeKit mDNS responder reached maximum advertised services"
                    );
                    return false;
                }
                if let Some(previous) = self.services.get(&service.key)
                    && previous.instance_name != service.instance_name
                    && let Ok(goodbye) = build_goodbye_packet(previous)
                {
                    emit(multicast, goodbye);
                }
                if let Ok(packet) = build_announce_packet(&service, &self.addresses) {
                    emit(multicast, packet);
                }
                self.pending_announces.insert(
                    service.key.clone(),
                    PendingAnnounce {
                        next_at: now + ANNOUNCE_REPEAT_DELAYS[0],
                        remaining_index: 0,
                    },
                );
                self.services.insert(service.key.clone(), service);
                false
            }
            ResponderCommand::Remove(key) => {
                self.pending_announces.remove(&key);
                if let Some(removed) = self.services.remove(&key)
                    && let Ok(packet) = build_goodbye_packet(&removed)
                {
                    emit(multicast, packet);
                }
                false
            }
            #[cfg(test)]
            ResponderCommand::InjectQuery { payload, from } => {
                self.handle_query(&payload, from, emit);
                false
            }
            ResponderCommand::Stop => true,
        }
    }

    fn flush_due_announces(
        &mut self,
        now: Instant,
        emit: &mut impl FnMut(SocketAddr, Vec<u8>),
    ) -> Option<Duration> {
        let multicast = SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));
        let due_keys: Vec<String> = self
            .pending_announces
            .iter()
            .filter(|(_, pending)| pending.next_at <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in due_keys {
            let Some(pending) = self.pending_announces.remove(&key) else {
                continue;
            };
            let Some(service) = self.services.get(&key) else {
                continue;
            };
            if let Ok(packet) = build_announce_packet(service, &self.addresses) {
                emit(multicast, packet);
            }
            let next_index = pending.remaining_index + 1;
            if let Some(delay) = ANNOUNCE_REPEAT_DELAYS.get(next_index) {
                self.pending_announces.insert(
                    key,
                    PendingAnnounce {
                        next_at: now + *delay,
                        remaining_index: next_index,
                    },
                );
            }
        }
        self.pending_announces
            .values()
            .map(|pending| pending.next_at.saturating_duration_since(now))
            .min()
    }

    fn handle_query(
        &self,
        packet: &[u8],
        from: SocketAddr,
        emit: &mut impl FnMut(SocketAddr, Vec<u8>),
    ) {
        let services: Vec<MdnsService> = self.services.values().cloned().collect();
        let Some(response) = build_query_response(packet, &services, &self.addresses) else {
            return;
        };
        let destination = if response.unicast_requested {
            from
        } else {
            SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT))
        };
        emit(destination, response.payload);
    }

    fn send_all_goodbyes(&self, emit: &mut impl FnMut(SocketAddr, Vec<u8>)) {
        let multicast = SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));
        for service in self.services.values() {
            if let Ok(packet) = build_goodbye_packet(service) {
                emit(multicast, packet);
            }
        }
    }
}

fn run_live_responder(
    socket: UdpSocket,
    poller: Arc<Poller>,
    addresses: Vec<IpAddr>,
    commands_rx: Receiver<ResponderCommand>,
    stop_flag: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    shutdown: Shutdown,
) {
    // SAFETY: `guard` deletes `socket` from `poller` before `socket` drops on any exit path.
    if unsafe { poller.add(&socket, PollEvent::readable(MDNS_UDP_POLL_KEY)) }.is_err() {
        return;
    }
    let _guard = PollerSocketGuard {
        poller: &poller,
        socket: &socket,
    };

    let ipv4_interfaces: Vec<Ipv4Addr> = addresses
        .iter()
        .filter_map(|addr| match *addr {
            IpAddr::V4(v4) => Some(v4),
            IpAddr::V6(_) => None,
        })
        .collect();
    let mut state = ResponderState::new(addresses);
    let mut events = Events::new();
    let mut recv_buf = vec![0_u8; MAX_MDNS_PACKET_BYTES];
    let mut emit = |dest: SocketAddr, payload: Vec<u8>| {
        send_mdns_packet(&socket, &ipv4_interfaces, dest, &payload, &last_error);
    };

    loop {
        if shutdown.is_cancelled()
            || stop_flag.load(Ordering::Acquire)
            || drain_commands(&commands_rx, &mut state, &mut emit)
        {
            break;
        }
        let next_announce = state.flush_due_announces(Instant::now(), &mut emit);
        let timeout =
            next_announce.map_or(MDNS_POLL_INTERVAL, |delay| delay.min(MDNS_POLL_INTERVAL));

        events.clear();
        if let Err(error) = poller.wait(&mut events, Some(timeout))
            && error.kind() != ErrorKind::Interrupted
        {
            tracing::debug!(%error, "HomeKit mDNS poller wait failed");
            break;
        }

        if !events.is_empty() {
            for _ in 0..MAX_INBOUND_PACKETS_PER_WAKE {
                match socket.recv_from(&mut recv_buf) {
                    Ok((len, from)) => state.handle_query(&recv_buf[..len], from, &mut emit),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                    Err(_) => break,
                }
            }
            let _ = poller.modify(&socket, PollEvent::readable(MDNS_UDP_POLL_KEY));
        }
    }

    state.send_all_goodbyes(&mut emit);
}

fn send_mdns_packet(
    socket: &UdpSocket,
    ipv4_interfaces: &[Ipv4Addr],
    dest: SocketAddr,
    payload: &[u8],
    last_error: &Mutex<Option<String>>,
) {
    let is_multicast = dest == SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT));
    if !is_multicast || ipv4_interfaces.is_empty() {
        match socket.send_to(payload, dest) {
            Ok(_) => clear_mdns_error(last_error),
            Err(error) => record_mdns_error(last_error, dest, &error),
        }
        return;
    }

    let sock_ref = socket2::SockRef::from(socket);
    let mut any_ok = false;
    let mut first_err: Option<std::io::Error> = None;
    for interface in ipv4_interfaces {
        let _ = sock_ref.set_multicast_if_v4(interface);
        match socket.send_to(payload, dest) {
            Ok(_) => any_ok = true,
            Err(error) => {
                if first_err.is_none() {
                    first_err = Some(error);
                }
            }
        }
    }
    if any_ok {
        clear_mdns_error(last_error);
    } else if let Some(error) = first_err {
        record_mdns_error(last_error, dest, &error);
    }
}

fn clear_mdns_error(last_error: &Mutex<Option<String>>) {
    let mut guard = last_error
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = None;
}

fn record_mdns_error(last_error: &Mutex<Option<String>>, dest: SocketAddr, error: &std::io::Error) {
    tracing::debug!(%error, %dest, "HomeKit mDNS packet send failed");
    let mut guard = last_error
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(format!("mDNS multicast send to {dest} failed: {error}"));
}

#[cfg(target_os = "macos")]
const MACOS_DNS_SD_PATH: &str = "/usr/bin/dns-sd";

#[cfg(target_os = "macos")]
fn run_macos_dns_sd_responder(
    loopback_only: bool,
    commands_rx: Receiver<ResponderCommand>,
    stop_flag: Arc<AtomicBool>,
    last_error: Arc<Mutex<Option<String>>>,
    shutdown: Shutdown,
) {
    let mut children: BTreeMap<String, std::process::Child> = BTreeMap::new();
    loop {
        if shutdown.is_cancelled() || stop_flag.load(Ordering::Acquire) {
            break;
        }
        match commands_rx.recv_timeout(MDNS_POLL_INTERVAL) {
            Ok(ResponderCommand::Upsert(service)) => {
                stop_dns_sd_child(children.remove(&service.key));
                if children.len() >= MAX_ADVERTISED_SERVICES {
                    tracing::warn!(
                        key = %service.key,
                        "HomeKit Bonjour responder reached maximum advertised services"
                    );
                    continue;
                }
                match spawn_macos_dns_sd(&service, loopback_only) {
                    Ok(child) => {
                        children.insert(service.key, child);
                        clear_mdns_error(&last_error);
                    }
                    Err(error) => {
                        tracing::warn!(%error, key = %service.key, "HomeKit Bonjour registration failed");
                        *last_error
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) =
                            Some(format!("macOS Bonjour registration failed: {error}"));
                    }
                }
            }
            Ok(ResponderCommand::Remove(key)) => {
                stop_dns_sd_child(children.remove(&key));
            }
            Ok(ResponderCommand::Stop) | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                break;
            }
            #[cfg(test)]
            Ok(ResponderCommand::InjectQuery { .. }) => {}
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
        }
        check_dns_sd_children(&mut children, &last_error);
    }

    for (_, child) in children {
        stop_dns_sd_child(Some(child));
    }
}

#[cfg(target_os = "macos")]
fn spawn_macos_dns_sd(
    service: &MdnsService,
    loopback_only: bool,
) -> std::io::Result<std::process::Child> {
    let mut cmd = std::process::Command::new(MACOS_DNS_SD_PATH);
    if loopback_only {
        cmd.arg("-lo");
    }
    cmd.arg("-R")
        .arg(&service.instance_name)
        .arg("_hap._tcp")
        .arg("local.")
        .arg(service.port.to_string());
    for (key, value) in &service.txt_records {
        cmd.arg(format!("{key}={value}"));
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
}

#[cfg(target_os = "macos")]
fn stop_dns_sd_child(child: Option<std::process::Child>) {
    let Some(mut child) = child else {
        return;
    };
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(target_os = "macos")]
fn check_dns_sd_children(
    children: &mut BTreeMap<String, std::process::Child>,
    last_error: &Mutex<Option<String>>,
) {
    let mut exited = Vec::new();
    for (key, child) in children.iter_mut() {
        if let Ok(Some(status)) = child.try_wait() {
            exited.push((key.clone(), status));
        }
    }
    for (key, status) in exited {
        children.remove(&key);
        tracing::warn!(key = %key, %status, "HomeKit Bonjour dns-sd child exited unexpectedly");
        *last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(format!(
            "macOS Bonjour registration for {key} exited ({status})"
        ));
    }
}

fn run_offline_responder(
    addresses: Vec<IpAddr>,
    commands_rx: Receiver<ResponderCommand>,
    packets_tx: Sender<SentMdnsPacket>,
    stop_flag: Arc<AtomicBool>,
    shutdown: Shutdown,
) {
    let mut state = ResponderState::new(addresses);
    let mut emit = |destination: SocketAddr, payload: Vec<u8>| {
        let _ = packets_tx.try_send(SentMdnsPacket {
            destination,
            payload,
        });
    };

    loop {
        if shutdown.is_cancelled() || stop_flag.load(Ordering::Acquire) {
            break;
        }
        let next_announce = state.flush_due_announces(Instant::now(), &mut emit);
        let wait = next_announce.map_or(Duration::from_millis(25), |delay| {
            delay.min(Duration::from_millis(25))
        });
        match commands_rx.recv_timeout(wait) {
            Ok(command) => {
                if state.apply_command(command, Instant::now(), &mut emit) {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }

    state.send_all_goodbyes(&mut emit);
}

fn drain_commands(
    commands_rx: &Receiver<ResponderCommand>,
    state: &mut ResponderState,
    emit: &mut impl FnMut(SocketAddr, Vec<u8>),
) -> bool {
    let now = Instant::now();
    for _ in 0..MDNS_COMMAND_QUEUE_CAPACITY {
        match commands_rx.try_recv() {
            Ok(command) => {
                if state.apply_command(command, now, emit) {
                    return true;
                }
            }
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => return true,
        }
    }
    false
}

/// Parses an incoming DNS query packet into bounded question entries.
///
/// Returns `None` for non-query packets (responses or non-zero opcodes) or malformed packets.
#[must_use]
pub fn parse_dns_query(packet: &[u8]) -> Option<Vec<DnsQuestion>> {
    if packet.len() < 12 || packet.len() > MAX_MDNS_PACKET_BYTES {
        return None;
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    // Ignore responses (QR = 1) and non-standard opcodes.
    if (flags & 0x8000) != 0 || ((flags >> 11) & 0x0f) != 0 {
        return None;
    }
    let qdcount = usize::from(u16::from_be_bytes([packet[4], packet[5]]));
    if qdcount == 0 || qdcount > MAX_DNS_QUESTIONS {
        return None;
    }

    let mut offset = 12usize;
    let mut questions = Vec::with_capacity(qdcount);
    for _ in 0..qdcount {
        let (labels, next_offset) = decode_dns_name(packet, offset)?;
        offset = next_offset;
        if offset + 4 > packet.len() {
            return None;
        }
        let qtype = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
        let raw_qclass = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]);
        offset += 4;
        questions.push(DnsQuestion {
            labels,
            qtype,
            qclass: raw_qclass & !DNS_CLASS_QU,
            unicast_requested: (raw_qclass & DNS_CLASS_QU) != 0,
        });
    }
    Some(questions)
}

/// Builds an authoritative unsolicited mDNS announcement packet for `service`.
///
/// # Errors
/// Returns an error when `service` fails validation or `addresses` is empty.
pub fn build_announce_packet(
    service: &MdnsService,
    addresses: &[IpAddr],
) -> anyhow::Result<Vec<u8>> {
    service.validate()?;
    anyhow::ensure!(
        !addresses.is_empty(),
        "at least one IP address is required for mDNS announcement"
    );
    let mut answers = vec![
        encode_ptr_record(
            &["_services", "_dns-sd", "_udp", "local"],
            &["_hap", "_tcp", "local"],
            TTL_PTR_SECS,
        )?,
        encode_ptr_record(
            &["_hap", "_tcp", "local"],
            &service.instance_labels(),
            TTL_PTR_SECS,
        )?,
        encode_srv_record(service, TTL_HOST_SECS)?,
        encode_txt_record(service, TTL_HOST_SECS)?,
    ];
    for address in addresses {
        answers.push(encode_addr_record(
            &service.host_labels(),
            *address,
            TTL_HOST_SECS,
        )?);
    }
    encode_response_packet(&answers, &[])
}

/// Builds an RFC 6762 `TTL=0` goodbye packet withdrawing `service`.
///
/// # Errors
/// Returns an error when `service` fails validation.
pub fn build_goodbye_packet(service: &MdnsService) -> anyhow::Result<Vec<u8>> {
    service.validate()?;
    let answers = vec![
        encode_ptr_record(
            &["_hap", "_tcp", "local"],
            &service.instance_labels(),
            TTL_GOODBYE_SECS,
        )?,
        encode_srv_record(service, TTL_GOODBYE_SECS)?,
        encode_txt_record(service, TTL_GOODBYE_SECS)?,
    ];
    encode_response_packet(&answers, &[])
}

/// Builds an mDNS response matching questions in `packet` against registered `services`.
///
/// Returns `None` when the packet is not a matching query.
#[must_use]
pub fn build_query_response(
    packet: &[u8],
    services: &[MdnsService],
    addresses: &[IpAddr],
) -> Option<MdnsResponse> {
    if services.is_empty() || addresses.is_empty() {
        return None;
    }
    let questions = parse_dns_query(packet)?;
    let mut answers = Vec::new();
    let mut additionals = Vec::new();
    let mut all_unicast = true;

    for question in &questions {
        if question.qclass != DNS_CLASS_IN && question.qclass != DNS_TYPE_ANY {
            continue;
        }
        let matched = match_question(
            question,
            services,
            addresses,
            &mut answers,
            &mut additionals,
        );
        if matched && !question.unicast_requested {
            all_unicast = false;
        }
    }

    if answers.is_empty() {
        return None;
    }
    let payload = encode_response_packet(&answers, &additionals).ok()?;
    Some(MdnsResponse {
        payload,
        unicast_requested: all_unicast,
    })
}

fn match_question(
    question: &DnsQuestion,
    services: &[MdnsService],
    addresses: &[IpAddr],
    answers: &mut Vec<Vec<u8>>,
    additionals: &mut Vec<Vec<u8>>,
) -> bool {
    let before = answers.len();
    let labels: Vec<&str> = question.labels.iter().map(String::as_str).collect();

    if labels == ["_services", "_dns-sd", "_udp", "local"]
        && matches!(question.qtype, DNS_TYPE_PTR | DNS_TYPE_ANY)
        && let Ok(record) = encode_ptr_record(
            &["_services", "_dns-sd", "_udp", "local"],
            &["_hap", "_tcp", "local"],
            TTL_PTR_SECS,
        )
    {
        answers.push(record);
    }

    if labels == ["_hap", "_tcp", "local"] && matches!(question.qtype, DNS_TYPE_PTR | DNS_TYPE_ANY)
    {
        for service in services {
            if let Ok(ptr) = encode_ptr_record(
                &["_hap", "_tcp", "local"],
                &service.instance_labels(),
                TTL_PTR_SECS,
            ) {
                answers.push(ptr);
            }
            push_service_additionals(service, addresses, additionals);
        }
    }

    for service in services {
        let instance_lower = service.instance_name.to_ascii_lowercase();
        let host_lower = service.host_label.to_ascii_lowercase();
        if labels == [instance_lower.as_str(), "_hap", "_tcp", "local"] {
            if matches!(question.qtype, DNS_TYPE_SRV | DNS_TYPE_ANY)
                && let Ok(srv) = encode_srv_record(service, TTL_HOST_SECS)
            {
                answers.push(srv);
                push_host_addresses(&service.host_labels(), addresses, additionals);
            }
            if matches!(question.qtype, DNS_TYPE_TXT | DNS_TYPE_ANY)
                && let Ok(txt) = encode_txt_record(service, TTL_HOST_SECS)
            {
                answers.push(txt);
            }
        } else if labels == [host_lower.as_str(), "local"] {
            for address in addresses {
                let wanted = match address {
                    IpAddr::V4(_) => matches!(question.qtype, DNS_TYPE_A | DNS_TYPE_ANY),
                    IpAddr::V6(_) => matches!(question.qtype, DNS_TYPE_AAAA | DNS_TYPE_ANY),
                };
                if wanted
                    && let Ok(record) =
                        encode_addr_record(&service.host_labels(), *address, TTL_HOST_SECS)
                {
                    answers.push(record);
                }
            }
        }
    }

    answers.len() > before
}

fn push_service_additionals(
    service: &MdnsService,
    addresses: &[IpAddr],
    additionals: &mut Vec<Vec<u8>>,
) {
    if let Ok(srv) = encode_srv_record(service, TTL_HOST_SECS) {
        additionals.push(srv);
    }
    if let Ok(txt) = encode_txt_record(service, TTL_HOST_SECS) {
        additionals.push(txt);
    }
    push_host_addresses(&service.host_labels(), addresses, additionals);
}

fn push_host_addresses(host_labels: &[&str], addresses: &[IpAddr], target: &mut Vec<Vec<u8>>) {
    for address in addresses {
        if let Ok(record) = encode_addr_record(host_labels, *address, TTL_HOST_SECS) {
            target.push(record);
        }
    }
}

fn encode_response_packet(answers: &[Vec<u8>], additionals: &[Vec<u8>]) -> anyhow::Result<Vec<u8>> {
    let ancount = u16::try_from(answers.len())
        .map_err(|_| anyhow::anyhow!("mDNS answer count exceeds u16"))?;
    let arcount = u16::try_from(additionals.len())
        .map_err(|_| anyhow::anyhow!("mDNS additional count exceeds u16"))?;
    let mut out = Vec::with_capacity(512);
    // Transaction ID = 0 (RFC 6762 §18.1), Flags = 0x8400 (QR=1, AA=1).
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&0x8400_u16.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&ancount.to_be_bytes());
    out.extend_from_slice(&0_u16.to_be_bytes());
    out.extend_from_slice(&arcount.to_be_bytes());

    for record in answers.iter().chain(additionals.iter()) {
        anyhow::ensure!(
            out.len() + record.len() <= MAX_MDNS_PACKET_BYTES,
            "mDNS response exceeds {MAX_MDNS_PACKET_BYTES} bytes"
        );
        out.extend_from_slice(record);
    }
    Ok(out)
}

fn encode_ptr_record(owner: &[&str], target: &[&str], ttl: u32) -> anyhow::Result<Vec<u8>> {
    let mut rdata = Vec::new();
    encode_dns_name(&mut rdata, target)?;
    encode_rr(owner, DNS_TYPE_PTR, DNS_CLASS_IN, ttl, &rdata)
}

fn encode_srv_record(service: &MdnsService, ttl: u32) -> anyhow::Result<Vec<u8>> {
    let mut rdata = Vec::new();
    rdata.extend_from_slice(&0_u16.to_be_bytes());
    rdata.extend_from_slice(&0_u16.to_be_bytes());
    rdata.extend_from_slice(&service.port.to_be_bytes());
    encode_dns_name(&mut rdata, &service.host_labels())?;
    encode_rr(
        &service.instance_labels(),
        DNS_TYPE_SRV,
        DNS_CLASS_IN | DNS_CLASS_CACHE_FLUSH,
        ttl,
        &rdata,
    )
}

fn encode_txt_record(service: &MdnsService, ttl: u32) -> anyhow::Result<Vec<u8>> {
    let mut rdata = Vec::new();
    if service.txt_records.is_empty() {
        rdata.push(0);
    } else {
        for (key, value) in &service.txt_records {
            let entry = format!("{key}={value}");
            let len = u8::try_from(entry.len())
                .map_err(|_| anyhow::anyhow!("mDNS TXT entry exceeds 255 bytes"))?;
            rdata.push(len);
            rdata.extend_from_slice(entry.as_bytes());
        }
    }
    encode_rr(
        &service.instance_labels(),
        DNS_TYPE_TXT,
        DNS_CLASS_IN | DNS_CLASS_CACHE_FLUSH,
        ttl,
        &rdata,
    )
}

fn encode_addr_record(host_labels: &[&str], address: IpAddr, ttl: u32) -> anyhow::Result<Vec<u8>> {
    match address {
        IpAddr::V4(v4) => encode_rr(
            host_labels,
            DNS_TYPE_A,
            DNS_CLASS_IN | DNS_CLASS_CACHE_FLUSH,
            ttl,
            &v4.octets(),
        ),
        IpAddr::V6(v6) => encode_rr(
            host_labels,
            DNS_TYPE_AAAA,
            DNS_CLASS_IN | DNS_CLASS_CACHE_FLUSH,
            ttl,
            &v6.octets(),
        ),
    }
}

fn encode_rr(
    owner: &[&str],
    rtype: u16,
    rclass: u16,
    ttl: u32,
    rdata: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let rdlength =
        u16::try_from(rdata.len()).map_err(|_| anyhow::anyhow!("DNS RDATA exceeds u16"))?;
    let mut out = Vec::with_capacity(64 + rdata.len());
    encode_dns_name(&mut out, owner)?;
    out.extend_from_slice(&rtype.to_be_bytes());
    out.extend_from_slice(&rclass.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&rdlength.to_be_bytes());
    out.extend_from_slice(rdata);
    Ok(out)
}

fn encode_dns_name(out: &mut Vec<u8>, labels: &[&str]) -> anyhow::Result<()> {
    let mut total_bytes = 1usize;
    for label in labels {
        let bytes = label.as_bytes();
        anyhow::ensure!(
            !bytes.is_empty() && bytes.len() <= MAX_DNS_LABEL_BYTES,
            "DNS label length must be 1 to {MAX_DNS_LABEL_BYTES} bytes"
        );
        total_bytes = total_bytes.saturating_add(1 + bytes.len());
        anyhow::ensure!(
            total_bytes <= MAX_DNS_NAME_BYTES,
            "DNS name exceeds {MAX_DNS_NAME_BYTES} bytes"
        );
        out.push(u8::try_from(bytes.len())?);
        out.extend_from_slice(bytes);
    }
    out.push(0);
    Ok(())
}

fn decode_dns_name(packet: &[u8], start: usize) -> Option<(Vec<String>, usize)> {
    let mut labels = Vec::new();
    let mut offset = start;
    let mut end_offset = None;
    let mut jumps = 0usize;
    let mut total_len = 1usize;

    loop {
        let len = usize::from(*packet.get(offset)?);
        if len == 0 {
            let final_offset = end_offset.unwrap_or(offset + 1);
            return Some((labels, final_offset));
        }
        if (len & 0xc0) == 0xc0 {
            let second = usize::from(*packet.get(offset + 1)?);
            let pointer = ((len & 0x3f) << 8) | second;
            if pointer >= packet.len() || jumps >= MAX_DNS_NAME_JUMPS {
                return None;
            }
            if end_offset.is_none() {
                end_offset = Some(offset + 2);
            }
            offset = pointer;
            jumps += 1;
            continue;
        }
        if (len & 0xc0) != 0 || len > MAX_DNS_LABEL_BYTES {
            return None;
        }
        offset += 1;
        let label_bytes = packet.get(offset..offset + len)?;
        total_len = total_len.checked_add(1 + len)?;
        if total_len > MAX_DNS_NAME_BYTES {
            return None;
        }
        let label = std::str::from_utf8(label_bytes).ok()?.to_ascii_lowercase();
        labels.push(label);
        offset += len;
    }
}

fn validate_host_label(label: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        !label.is_empty()
            && label.len() <= MAX_DNS_LABEL_BYTES
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "mDNS host_label must contain 1 to {MAX_DNS_LABEL_BYTES} ASCII letters, digits, or internal hyphens"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug)]
    struct ParsedRr {
        name: Vec<String>,
        rtype: u16,
        rclass: u16,
        ttl: u32,
        rdata: Vec<u8>,
    }

    fn parse_response_records(packet: &[u8]) -> (u16, Vec<ParsedRr>, Vec<ParsedRr>) {
        let flags = u16::from_be_bytes([packet[2], packet[3]]);
        let ancount = usize::from(u16::from_be_bytes([packet[6], packet[7]]));
        let arcount = usize::from(u16::from_be_bytes([packet[10], packet[11]]));
        let mut offset = 12usize;
        let mut parse_many = |count: usize| -> Vec<ParsedRr> {
            let mut records = Vec::with_capacity(count);
            for _ in 0..count {
                let (name, next) = decode_dns_name(packet, offset).unwrap();
                offset = next;
                let rtype = u16::from_be_bytes([packet[offset], packet[offset + 1]]);
                let rclass = u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]);
                let ttl = u32::from_be_bytes([
                    packet[offset + 4],
                    packet[offset + 5],
                    packet[offset + 6],
                    packet[offset + 7],
                ]);
                let rdlen =
                    usize::from(u16::from_be_bytes([packet[offset + 8], packet[offset + 9]]));
                offset += 10;
                let rdata = packet[offset..offset + rdlen].to_vec();
                offset += rdlen;
                records.push(ParsedRr {
                    name,
                    rtype,
                    rclass,
                    ttl,
                    rdata,
                });
            }
            records
        };
        let answers = parse_many(ancount);
        let additionals = parse_many(arcount);
        assert_eq!(offset, packet.len());
        (flags, answers, additionals)
    }

    fn build_query_packet(labels: &[&str], qtype: u16, unicast: bool) -> Vec<u8> {
        let mut out = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        encode_dns_name(&mut out, labels).unwrap();
        out.extend_from_slice(&qtype.to_be_bytes());
        let qclass = if unicast {
            DNS_CLASS_IN | DNS_CLASS_QU
        } else {
            DNS_CLASS_IN
        };
        out.extend_from_slice(&qclass.to_be_bytes());
        out
    }

    fn sample_service(sf: &str, config_number: &str) -> MdnsService {
        MdnsService {
            key: "profile-front".to_owned(),
            instance_name: "Front Door".to_owned(),
            host_label: "keeppeek-front".to_owned(),
            port: 32_000,
            txt_records: vec![
                ("c#".to_owned(), config_number.to_owned()),
                ("ff".to_owned(), "0".to_owned()),
                ("id".to_owned(), "02:11:22:33:44:55".to_owned()),
                ("md".to_owned(), "KeepPeek Camera".to_owned()),
                ("pv".to_owned(), "1.1".to_owned()),
                ("s#".to_owned(), "1".to_owned()),
                ("sf".to_owned(), sf.to_owned()),
                ("ci".to_owned(), "17".to_owned()),
                ("sh".to_owned(), "AbCdEf==".to_owned()),
            ],
        }
    }

    fn decode_txt_strings(rdata: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        while offset < rdata.len() {
            let len = usize::from(rdata[offset]);
            offset += 1;
            out.push(String::from_utf8(rdata[offset..offset + len].to_vec()).unwrap());
            offset += len;
        }
        out
    }

    #[test]
    fn encodes_announce_query_response_and_goodbye_packets_accurately() {
        let service = sample_service("1", "1");
        let addrs = [IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42))];

        let announce = build_announce_packet(&service, &addrs).unwrap();
        let (flags, answers, additionals) = parse_response_records(&announce);
        assert_eq!(flags, 0x8400);
        assert!(additionals.is_empty());
        assert_eq!(answers.len(), 5);
        assert_eq!(answers[0].name, ["_services", "_dns-sd", "_udp", "local"]);
        assert_eq!(answers[0].rtype, DNS_TYPE_PTR);
        assert_eq!(answers[0].rclass, DNS_CLASS_IN);
        assert_eq!(answers[0].ttl, TTL_PTR_SECS);
        assert_eq!(answers[1].name, ["_hap", "_tcp", "local"]);
        assert_eq!(answers[1].rtype, DNS_TYPE_PTR);
        assert_eq!(answers[2].name, ["front door", "_hap", "_tcp", "local"]);
        assert_eq!(answers[2].rtype, DNS_TYPE_SRV);
        assert_eq!(answers[2].rclass, DNS_CLASS_IN | DNS_CLASS_CACHE_FLUSH);
        assert_eq!(answers[2].ttl, TTL_HOST_SECS);
        assert_eq!(answers[3].rtype, DNS_TYPE_TXT);
        let txt = decode_txt_strings(&answers[3].rdata);
        assert!(txt.contains(&"sf=1".to_owned()));
        assert!(txt.contains(&"c#=1".to_owned()));
        assert!(txt.contains(&"ci=17".to_owned()));
        assert_eq!(answers[4].name, ["keeppeek-front", "local"]);
        assert_eq!(answers[4].rtype, DNS_TYPE_A);
        assert_eq!(answers[4].rdata, vec![192, 168, 1, 42]);

        let ptr_query = build_query_packet(&["_hap", "_tcp", "local"], DNS_TYPE_PTR, false);
        let resp =
            build_query_response(&ptr_query, std::slice::from_ref(&service), &addrs).unwrap();
        assert!(!resp.unicast_requested);
        let (_, resp_answers, resp_additionals) = parse_response_records(&resp.payload);
        assert_eq!(resp_answers.len(), 1);
        assert_eq!(resp_answers[0].rtype, DNS_TYPE_PTR);
        assert_eq!(resp_additionals.len(), 3);

        let enum_query = build_query_packet(
            &["_services", "_dns-sd", "_udp", "local"],
            DNS_TYPE_PTR,
            true,
        );
        let enum_resp =
            build_query_response(&enum_query, std::slice::from_ref(&service), &addrs).unwrap();
        assert!(enum_resp.unicast_requested);

        let goodbye = build_goodbye_packet(&service).unwrap();
        let (_, gb_answers, _) = parse_response_records(&goodbye);
        assert_eq!(gb_answers.len(), 3);
        assert!(gb_answers.iter().all(|rr| rr.ttl == TTL_GOODBYE_SECS));
    }

    #[test]
    fn rejects_compression_pointer_loops_and_non_queries() {
        // Pointer looping directly back onto itself at offset 12.
        let loop_packet = [0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 0x0c, 0, 12, 0, 1];
        assert!(parse_dns_query(&loop_packet).is_none());

        // Response packet (QR = 1) must be ignored.
        let response_packet = build_announce_packet(
            &sample_service("1", "1"),
            &[IpAddr::V4(Ipv4Addr::new(192, 168, 1, 42))],
        )
        .unwrap();
        assert!(parse_dns_query(&response_packet).is_none());
    }

    #[test]
    fn offline_responder_handles_upsert_txt_update_query_remove_and_shutdown_goodbye() {
        let shutdown = Shutdown::new();
        let addrs = vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))];
        let (responder, packets) = MdnsResponder::start_offline(addrs, shutdown.clone()).unwrap();

        responder.upsert_service(sample_service("1", "1")).unwrap();
        let first = packets.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(
            first.destination,
            SocketAddr::V4(SocketAddrV4::new(MDNS_MULTICAST_V4, MDNS_PORT))
        );
        let (_, first_answers, _) = parse_response_records(&first.payload);
        assert!(decode_txt_strings(&first_answers[3].rdata).contains(&"sf=1".to_owned()));

        // Update TXT to paired (sf=0) and bumped c#=2.
        responder.upsert_service(sample_service("0", "2")).unwrap();
        let updated = packets.recv_timeout(Duration::from_secs(2)).unwrap();
        let (_, updated_answers, _) = parse_response_records(&updated.payload);
        let updated_txt = decode_txt_strings(&updated_answers[3].rdata);
        assert!(updated_txt.contains(&"sf=0".to_owned()));
        assert!(updated_txt.contains(&"c#=2".to_owned()));

        // Inject a unicast SRV query and verify unicast destination.
        let querier: SocketAddr = "192.168.1.99:55123".parse().unwrap();
        let srv_query =
            build_query_packet(&["Front Door", "_hap", "_tcp", "local"], DNS_TYPE_SRV, true);
        responder.inject_query(srv_query, querier).unwrap();
        let query_reply = packets.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(query_reply.destination, querier);
        let (_, srv_answers, srv_add) = parse_response_records(&query_reply.payload);
        assert_eq!(srv_answers.len(), 1);
        assert_eq!(srv_answers[0].rtype, DNS_TYPE_SRV);
        assert_eq!(srv_add.len(), 1);
        assert_eq!(srv_add[0].rtype, DNS_TYPE_A);

        // Add a second service, remove the first (emits goodbye), then cancel shutdown (emits goodbye for second).
        let mut second = sample_service("1", "1");
        second.key = "profile-back".to_owned();
        second.instance_name = "Back Yard".to_owned();
        second.host_label = "keeppeek-back".to_owned();
        second.port = 32_001;
        responder.upsert_service(second).unwrap();
        let _second_announce = packets.recv_timeout(Duration::from_secs(2)).unwrap();

        responder.remove_service("profile-front").unwrap();
        let removed_goodbye = packets.recv_timeout(Duration::from_secs(2)).unwrap();
        let (_, gb_first, _) = parse_response_records(&removed_goodbye.payload);
        assert!(gb_first.iter().all(|rr| rr.ttl == TTL_GOODBYE_SECS));

        shutdown.cancel();
        responder.stop();

        let mut saw_shutdown_goodbye = false;
        while let Ok(packet) = packets.try_recv() {
            let (_, rr_list, _) = parse_response_records(&packet.payload);
            if !rr_list.is_empty() && rr_list.iter().all(|rr| rr.ttl == TTL_GOODBYE_SECS) {
                saw_shutdown_goodbye = true;
            }
        }
        assert!(
            saw_shutdown_goodbye,
            "shutdown must emit TTL=0 goodbye packets for remaining services"
        );
    }

    #[test]
    fn renaming_service_emits_goodbye_for_old_instance_name_before_announcing_new() {
        let shutdown = Shutdown::new();
        let addrs = vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))];
        let (responder, packets) = MdnsResponder::start_offline(addrs, shutdown).unwrap();

        responder.upsert_service(sample_service("1", "1")).unwrap();
        let _initial = packets.recv_timeout(Duration::from_secs(2)).unwrap();

        let mut renamed = sample_service("1", "2");
        renamed.instance_name = "Main Entry".to_owned();
        responder.upsert_service(renamed).unwrap();

        let goodbye = packets.recv_timeout(Duration::from_secs(2)).unwrap();
        let (_, gb_answers, _) = parse_response_records(&goodbye.payload);
        assert_eq!(gb_answers.len(), 3);
        assert!(gb_answers.iter().all(|rr| rr.ttl == TTL_GOODBYE_SECS));
        assert_eq!(gb_answers[1].name, ["front door", "_hap", "_tcp", "local"]);

        let announce = packets.recv_timeout(Duration::from_secs(2)).unwrap();
        let (_, ann_answers, _) = parse_response_records(&announce.payload);
        assert_eq!(ann_answers[2].name, ["main entry", "_hap", "_tcp", "local"]);
        assert_eq!(ann_answers[2].ttl, TTL_HOST_SECS);

        responder.stop();
    }

    #[test]
    fn explicit_bind_ip_takes_precedence_over_interface_scan() {
        let explicit = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 7));
        assert_eq!(resolve_advertised_addresses(explicit), vec![explicit]);
    }
}
