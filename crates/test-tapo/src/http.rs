use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use crate::state::{Reply, Shared};

pub const HEADERS_BYTES_MAX: usize = 16 * 1024;
pub const BODY_BYTES_MAX: usize = 256 * 1024;
const DELAY_MAX: Duration = Duration::from_secs(60);

pub struct RawHttpRequest {
    pub method: String,
    pub target: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub fn read_http_request<R: Read>(
    stream: &mut R,
    read_body: bool,
) -> anyhow::Result<Option<RawHttpRequest>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut bytes = Vec::new();
    let mut byte = [0_u8; 1];
    while !bytes.ends_with(b"\r\n\r\n") {
        anyhow::ensure!(
            bytes.len() < HEADERS_BYTES_MAX && Instant::now() < deadline,
            "http request headers exceeded limits"
        );
        match stream.read(&mut byte) {
            Ok(0) if bytes.is_empty() => return Ok(None),
            Ok(0) => anyhow::bail!("unexpected EOF in http headers"),
            Ok(_) => bytes.push(byte[0]),
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if bytes.is_empty() {
                    return Ok(None);
                }
                anyhow::bail!("http header read timed out");
            }
            Err(err) => return Err(err.into()),
        }
    }

    let mut slots = [httparse::EMPTY_HEADER; 32];
    let mut parsed = httparse::Request::new(&mut slots);
    anyhow::ensure!(
        parsed.parse(&bytes)?.is_complete(),
        "incomplete http request headers"
    );
    let mut headers = BTreeMap::new();
    for header in parsed.headers {
        let name = header.name.to_ascii_lowercase();
        let val = std::str::from_utf8(header.value)?.to_owned();
        headers.insert(name, val);
    }
    let method = parsed.method.unwrap_or_default().to_owned();
    let target = parsed.path.unwrap_or_default().to_owned();
    let body = if read_body {
        read_fixed_body(stream, &headers, deadline)?
    } else {
        Vec::new()
    };
    Ok(Some(RawHttpRequest {
        method,
        target,
        headers,
        body,
    }))
}

fn read_fixed_body<R: Read>(
    stream: &mut R,
    headers: &BTreeMap<String, String>,
    deadline: Instant,
) -> anyhow::Result<Vec<u8>> {
    let length = headers
        .get("content-length")
        .map(|value| value.parse::<usize>())
        .transpose()?
        .unwrap_or(0);
    anyhow::ensure!(length <= BODY_BYTES_MAX, "http request body exceeded limit");
    let mut body = vec![0_u8; length];
    for chunk in body.chunks_mut(8192) {
        anyhow::ensure!(Instant::now() < deadline, "http body deadline expired");
        stream.read_exact(chunk)?;
    }
    Ok(body)
}

pub fn send_reply<W: Write>(writer: &mut W, reply: Reply, shared: &Shared) -> anyhow::Result<()> {
    for (delay, bytes) in reply.fragments {
        anyhow::ensure!(delay <= DELAY_MAX, "fake response delay exceeds limit");
        if (!delay.is_zero() && shared.wait(delay))
            || shared.stopped.load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(());
        }
        writer.write_all(&bytes)?;
    }
    writer.flush()?;
    if reply.hold {
        shared.wait(DELAY_MAX);
    }
    Ok(())
}

pub fn json_http_response(status: u16, body: &[u8], keep_alive: bool) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Test",
    };
    let conn = if keep_alive { "keep-alive" } else { "close" };
    let mut bytes = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {conn}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    bytes.extend_from_slice(body);
    bytes
}
