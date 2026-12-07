use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

/// Sends an unauthenticated Tapo doorbell UDP ring pulse datagram to `target`.
///
/// # Errors
/// Returns an error if binding an ephemeral loopback UDP socket or sending fails.
pub fn emit_doorbell_ring(target: SocketAddr, payload: &[u8]) -> anyhow::Result<SocketAddr> {
    anyhow::ensure!(
        target.ip().is_loopback(),
        "fake-tapo doorbell emitter only targets loopback addresses"
    );
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
    let local = socket.local_addr()?;
    socket.send_to(payload, target)?;
    Ok(local)
}
