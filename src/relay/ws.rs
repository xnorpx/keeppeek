//! Minimal bounded RFC 6455 WebSocket client codec over `native_tls` / `TcpStream`.
//!
//! Zero Tokio and zero new crates: reuses `native_tls`, `httparse`, `sha1`, `base64`, and `rand`.

use super::protocol::{MAX_FRAME_BYTES, SIGNAL_SUBPROTOCOL};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use native_tls::{TlsConnector, TlsStream};
use rand::RngExt as _;
use sha1::{Digest as _, Sha1};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;
use url::Url;

const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const MAX_HTTP_HEADER_BYTES: usize = 8 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_READ_TIMEOUT: Duration = Duration::from_millis(500);

const OP_CONT: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

/// Inbound WebSocket frame decoded from the relay connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsEvent {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close { code: u16, reason: String },
}

enum WsStream {
    Tls(Box<TlsStream<TcpStream>>),
    Plain(TcpStream),
}

impl Read for WsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.read(buf),
            Self::Plain(s) => s.read(buf),
        }
    }
}

impl Write for WsStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.write(buf),
            Self::Plain(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tls(s) => s.flush(),
            Self::Plain(s) => s.flush(),
        }
    }
}

impl WsStream {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Tls(s) => s.get_ref().set_read_timeout(timeout),
            Self::Plain(s) => s.set_read_timeout(timeout),
        }
    }
}

/// Bounded RFC 6455 client connection with `TCP_NODELAY` enabled.
pub struct WsClient {
    stream: WsStream,
}

impl WsClient {
    /// Connects to a `wss://` endpoint with `Authorization: Bearer` and `keeppeek.signal.v1`.
    pub fn connect_wss(url: &Url, bearer_token: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(url.scheme() == "wss", "relay signaling URL must use wss://");
        let host = url
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("signaling URL missing host"))?;
        let port = url.port_or_known_default().unwrap_or(443);
        let tcp = connect_tcp_prioritized_ipv4(host, port, CONNECT_TIMEOUT)?;
        tcp.set_nodelay(true)?;
        // Keep full handshake timeout during TLS negotiation and HTTP 101 upgrade.
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT))?;
        tcp.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        let connector = TlsConnector::new()?;
        let tls = connector.connect(host, tcp)?;
        let mut client = Self {
            stream: WsStream::Tls(Box::new(tls)),
        };
        let path = url
            .query()
            .map_or_else(|| url.path().to_owned(), |q| format!("{}?{q}", url.path()));
        client.handshake(host, &path, bearer_token)?;
        client.stream.set_read_timeout(Some(POLL_READ_TIMEOUT))?;
        Ok(client)
    }

    /// Connects to a plaintext `ws://` loopback endpoint for local integration tests only.
    pub(crate) fn connect_plain_loopback(url: &Url, bearer_token: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            url.scheme() == "ws",
            "loopback relay signaling URL must use ws://"
        );
        let host = url
            .host_str()
            .ok_or_else(|| anyhow::anyhow!("signaling URL missing host"))?;
        anyhow::ensure!(
            matches!(host, "127.0.0.1" | "localhost" | "[::1]"),
            "plaintext ws:// relay signaling is allowed only for loopback hosts"
        );
        let port = url.port().unwrap_or(80);
        let addr = (host, port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| anyhow::anyhow!("loopback signaling host did not resolve"))?;
        let tcp = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT)?;
        tcp.set_nodelay(true)?;
        tcp.set_read_timeout(Some(CONNECT_TIMEOUT))?;
        tcp.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        let mut client = Self {
            stream: WsStream::Plain(tcp),
        };
        let path = url
            .query()
            .map_or_else(|| url.path().to_owned(), |q| format!("{}?{q}", url.path()));
        client.handshake(host, &path, bearer_token)?;
        client.stream.set_read_timeout(Some(POLL_READ_TIMEOUT))?;
        Ok(client)
    }

    #[cfg(test)]
    pub(crate) fn connect_plain_for_test(url: &Url, bearer_token: &str) -> anyhow::Result<Self> {
        Self::connect_plain_loopback(url, bearer_token)
    }

    fn handshake(&mut self, host: &str, path: &str, bearer_token: &str) -> anyhow::Result<()> {
        let mut nonce = [0u8; 16];
        rand::rng().fill(&mut nonce);
        let key_b64 = BASE64.encode(nonce);
        let req = format!(
            "GET {path} HTTP/1.1\r\n\
             Host: {host}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: {key_b64}\r\n\
             Sec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Protocol: {SIGNAL_SUBPROTOCOL}\r\n\
             Authorization: Bearer {bearer_token}\r\n\r\n"
        );
        self.stream.write_all(req.as_bytes())?;
        self.stream.flush()?;

        let mut buf = Vec::with_capacity(1024);
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            anyhow::ensure!(
                buf.len() < MAX_HTTP_HEADER_BYTES,
                "WebSocket upgrade response headers exceed limit"
            );
            let n = self.stream.read(&mut byte)?;
            anyhow::ensure!(n > 0, "EOF during WebSocket upgrade handshake");
            buf.push(byte[0]);
        }
        let header_text = std::str::from_utf8(&buf)?;
        let mut lines = header_text.split("\r\n");
        let status_line = lines
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing HTTP status line in WebSocket upgrade"))?;
        anyhow::ensure!(
            status_line.starts_with("HTTP/1.1 101"),
            "WebSocket upgrade rejected with status line {status_line}"
        );
        let expected_accept = compute_accept_key(&key_b64);
        let accept = lines.find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("sec-websocket-accept")
                .then(|| value.trim())
        });
        anyhow::ensure!(
            accept == Some(expected_accept.as_str()),
            "invalid Sec-WebSocket-Accept header"
        );
        Ok(())
    }

    /// Sends a masked UTF-8 text frame.
    pub fn send_text(&mut self, text: &str) -> anyhow::Result<()> {
        anyhow::ensure!(text.len() <= MAX_FRAME_BYTES, "text frame too large");
        self.write_frame(OP_TEXT, text.as_bytes())
    }

    /// Sends a masked WebSocket Ping frame.
    pub fn send_ping(&mut self, payload: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(payload.len() <= 125, "ping payload too large");
        self.write_frame(OP_PING, payload)
    }

    /// Sends a masked WebSocket Pong frame.
    pub fn send_pong(&mut self, payload: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(payload.len() <= 125, "pong payload too large");
        self.write_frame(OP_PONG, payload)
    }

    /// Sends a masked WebSocket Close frame.
    pub fn send_close(&mut self, code: u16, reason: &str) -> anyhow::Result<()> {
        let mut payload = Vec::with_capacity(2 + reason.len().min(123));
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(&reason.as_bytes()[..reason.len().min(123)]);
        self.write_frame(OP_CLOSE, &payload)
    }

    /// Reads the next complete event, or `Ok(None)` on read timeout / `WouldBlock`.
    pub fn read_event(&mut self) -> anyhow::Result<Option<WsEvent>> {
        let mut text_buf = Vec::new();
        let mut in_fragment = false;
        loop {
            let mut hdr = [0u8; 2];
            match self.stream.read(&mut hdr) {
                Ok(0) => anyhow::bail!("WebSocket peer closed connection"),
                Ok(1) => self.stream.read_exact(&mut hdr[1..])?,
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) && !in_fragment =>
                {
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0F;
            let masked = (hdr[1] & 0x80) != 0;
            let len = self.read_frame_len(hdr[1] & 0x7F)?;
            anyhow::ensure!(len <= MAX_FRAME_BYTES, "inbound WS frame exceeds cap");
            let mask = if masked {
                let mut m = [0u8; 4];
                self.stream.read_exact(&mut m)?;
                Some(m)
            } else {
                None
            };
            let mut payload = vec![0u8; len];
            self.stream.read_exact(&mut payload)?;
            if let Some(m) = mask {
                for (i, b) in payload.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }
            match opcode {
                OP_PING => return Ok(Some(WsEvent::Ping(payload))),
                OP_PONG => return Ok(Some(WsEvent::Pong(payload))),
                OP_CLOSE => return Ok(Some(parse_close(&payload))),
                OP_TEXT | OP_CONT => {
                    anyhow::ensure!(
                        text_buf.len().saturating_add(payload.len()) <= MAX_FRAME_BYTES,
                        "fragmented WS message exceeds cap"
                    );
                    text_buf.extend_from_slice(&payload);
                    if fin {
                        let text = String::from_utf8(text_buf)?;
                        return Ok(Some(WsEvent::Text(text)));
                    }
                    in_fragment = true;
                }
                _ => anyhow::bail!("unsupported WebSocket opcode {opcode}"),
            }
        }
    }

    fn read_frame_len(&mut self, short: u8) -> anyhow::Result<usize> {
        match short {
            0..=125 => Ok(usize::from(short)),
            126 => {
                let mut ext = [0u8; 2];
                self.stream.read_exact(&mut ext)?;
                Ok(usize::from(u16::from_be_bytes(ext)))
            }
            127 => {
                let mut ext = [0u8; 8];
                self.stream.read_exact(&mut ext)?;
                let len = u64::from_be_bytes(ext);
                Ok(usize::try_from(len)?)
            }
            _ => anyhow::bail!("invalid frame length prefix"),
        }
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> anyhow::Result<()> {
        let mut mask = [0u8; 4];
        rand::rng().fill(&mut mask);
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x80 | opcode);
        if payload.len() <= 125 {
            frame.push(0x80 | payload.len() as u8);
        } else if payload.len() <= u16::MAX as usize {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.stream.write_all(&frame)?;
        self.stream.flush()?;
        Ok(())
    }
}

fn connect_tcp_prioritized_ipv4(
    host: &str,
    port: u16,
    timeout: Duration,
) -> anyhow::Result<TcpStream> {
    let mut addrs: Vec<_> = (host, port).to_socket_addrs()?.collect();
    anyhow::ensure!(!addrs.is_empty(), "signaling host did not resolve");
    addrs.sort_by_key(|addr| addr.is_ipv6());
    let deadline = std::time::Instant::now() + timeout;
    let mut last_err = None;
    for (idx, addr) in addrs.iter().enumerate() {
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let per_addr = if idx + 1 < addrs.len() {
            remaining.min(Duration::from_secs(5))
        } else {
            remaining
        };
        match TcpStream::connect_timeout(addr, per_addr) {
            Ok(stream) => return Ok(stream),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.map_or_else(
        || anyhow::anyhow!("signaling TCP connect timed out"),
        Into::into,
    ))
}

fn parse_close(payload: &[u8]) -> WsEvent {
    if payload.len() < 2 {
        return WsEvent::Close {
            code: 1005,
            reason: String::new(),
        };
    }
    let code = u16::from_be_bytes([payload[0], payload[1]]);
    let reason = String::from_utf8_lossy(&payload[2..]).into_owned();
    WsEvent::Close { code, reason }
}

/// Computes `Sec-WebSocket-Accept` from `Sec-WebSocket-Key`.
#[must_use]
pub fn compute_accept_key(key_b64: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key_b64.as_bytes());
    hasher.update(WS_GUID);
    BASE64.encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn ws_client_completes_handshake_text_ping_and_close() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                sock.read_exact(&mut b).unwrap();
                req.push(b[0]);
            }
            let text = String::from_utf8(req).unwrap();
            let key = text
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("sec-websocket-key")
                        .then(|| v.trim())
                })
                .unwrap();
            let accept = compute_accept_key(key);
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            sock.write_all(resp.as_bytes()).unwrap();
            // Send unmasked server text frame "hi" + Ping + Close(1001).
            sock.write_all(&[0x81, 0x02, b'h', b'i']).unwrap();
            sock.write_all(&[0x89, 0x02, b'p', b'1']).unwrap();
            sock.write_all(&[0x88, 0x02, 0x03, 0xE9]).unwrap();
            sock.flush().unwrap();
        });

        let url = Url::parse(&format!("ws://{addr}/api/v1/signal/nvr")).unwrap();
        let mut ws = WsClient::connect_plain_for_test(&url, "tok").unwrap();
        assert_eq!(
            ws.read_event().unwrap(),
            Some(WsEvent::Text("hi".to_owned()))
        );
        assert_eq!(
            ws.read_event().unwrap(),
            Some(WsEvent::Ping(b"p1".to_vec()))
        );
        assert_eq!(
            ws.read_event().unwrap(),
            Some(WsEvent::Close {
                code: 1001,
                reason: String::new(),
            })
        );
        server.join().unwrap();
    }
}
