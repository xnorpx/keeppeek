use std::io::{self, BufReader, Read, Write};
use std::net::TcpStream;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::endpoints::{param_value, parse_query, split_target};
use crate::wire::CapturedRequest;
use crate::{AUDIO_BYTES_MAX, AudioUpload, COMMANDS_MAX, Shared};

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const PEER_CLOSE_TIMEOUT: Duration = Duration::from_millis(500);
const CHUNK_POLL_TIMEOUT: Duration = Duration::from_millis(100);

pub fn handle(
    reader: &mut BufReader<TcpStream>,
    request: &CapturedRequest,
    shared: &Shared,
) -> anyhow::Result<()> {
    let (_, query) = split_target(request.target());
    let params = parse_query(query);
    if param_value(&params, "action") != Some("postAudio") {
        return write_error(reader.get_mut(), 400, "Error\r\nBad Request!\r\n");
    }
    let (supported, channel) = {
        let state = shared.state.lock().unwrap();
        let ch = match param_value(&params, "channel") {
            Some(raw) => match raw.parse::<u32>() {
                Ok(ch) if (1..=state.profile.channels()).contains(&ch) => ch,
                _ => return write_error(reader.get_mut(), 400, "Error\r\nBad Request!\r\n"),
            },
            None => 1,
        };
        (state.profile.audio_output_supported(), ch)
    };
    if !supported {
        return write_error(reader.get_mut(), 400, "Error\r\nUnsupported!\r\n");
    }

    let codec = param_value(&params, "codec").map(ToOwned::to_owned);
    let rate = param_value(&params, "rate")
        .or_else(|| param_value(&params, "sampleRate"))
        .and_then(|v| v.parse::<u32>().ok());
    let content_type = request.header("content-type").map(ToOwned::to_owned);

    let (bytes, cleanly_closed) = read_audio_body(reader, request, shared)?;
    let mut state = shared.state.lock().unwrap();
    anyhow::ensure!(
        state.audio_uploads.len() < COMMANDS_MAX,
        "fake audio upload history exhausted"
    );
    state.audio_uploads.push(AudioUpload {
        channel,
        codec,
        rate,
        content_type,
        bytes,
        cleanly_closed,
    });
    if cleanly_closed {
        state.audio_upload_closed_count = state.audio_upload_closed_count.saturating_add(1);
    }
    shared.changed.notify_all();
    Ok(())
}

fn read_audio_body(
    reader: &mut BufReader<TcpStream>,
    request: &CapturedRequest,
    shared: &Shared,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let is_chunked = request
        .header("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));
    if is_chunked {
        let (bytes, finished) = read_chunked(reader, shared)?;
        if finished {
            write_ok_close(reader.get_mut());
            let eof = wait_for_peer_eof(reader, shared);
            return Ok((bytes, eof));
        }
        return Ok((bytes, false));
    }
    if let Some(len_str) = request.header("content-length") {
        let len = len_str.parse::<usize>()?;
        anyhow::ensure!(len <= AUDIO_BYTES_MAX, "audio upload exceeds limit");
        let (bytes, complete) = read_exact_bounded(reader, len, shared)?;
        if complete {
            write_ok_close(reader.get_mut());
            let eof = wait_for_peer_eof(reader, shared);
            return Ok((bytes, eof));
        }
        return Ok((bytes, false));
    }
    let (bytes, eof) = read_until_eof(reader, shared)?;
    if eof {
        write_ok_close(reader.get_mut());
    }
    Ok((bytes, eof))
}

fn read_chunked(
    reader: &mut BufReader<TcpStream>,
    shared: &Shared,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let _ = reader.get_ref().set_read_timeout(Some(CHUNK_POLL_TIMEOUT));
    let mut last_activity = Instant::now();
    loop {
        if shared.stopped.load(Ordering::Acquire) || last_activity.elapsed() >= STREAM_IDLE_TIMEOUT
        {
            return Ok((out, false));
        }
        let Some(size_line) = read_crlf_line(reader, &mut last_activity, shared)? else {
            return Ok((out, false));
        };
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)?;
        if size == 0 {
            let _ = read_crlf_line(reader, &mut last_activity, shared)?;
            return Ok((out, true));
        }
        anyhow::ensure!(
            out.len() + size <= AUDIO_BYTES_MAX,
            "chunked audio upload exceeds limit"
        );
        let (chunk, ok) = read_exact_bounded(reader, size, shared)?;
        out.extend_from_slice(&chunk);
        if !ok {
            return Ok((out, false));
        }
        let Some(crlf) = read_crlf_line(reader, &mut last_activity, shared)? else {
            return Ok((out, false));
        };
        anyhow::ensure!(crlf.is_empty(), "malformed chunk terminator");
        last_activity = Instant::now();
    }
}

fn read_crlf_line(
    reader: &mut BufReader<TcpStream>,
    last_activity: &mut Instant,
    shared: &Shared,
) -> anyhow::Result<Option<String>> {
    let mut line = Vec::new();
    let mut buf = [0_u8; 1];
    loop {
        if shared.stopped.load(Ordering::Acquire) || last_activity.elapsed() >= STREAM_IDLE_TIMEOUT
        {
            return Ok(None);
        }
        match reader.read(&mut buf) {
            Ok(0) => return Ok(None),
            Ok(_) => {
                *last_activity = Instant::now();
                line.push(buf[0]);
                anyhow::ensure!(line.len() <= 1024, "chunk header line exceeded limit");
                if line.ends_with(b"\r\n") {
                    line.truncate(line.len() - 2);
                    return Ok(Some(String::from_utf8(line)?));
                }
            }
            Err(err) if is_timeout(&err) => {}
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => return Ok(None),
            Err(err) => return Err(err.into()),
        }
    }
}

fn read_exact_bounded(
    reader: &mut BufReader<TcpStream>,
    total: usize,
    shared: &Shared,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let mut out = vec![0_u8; total];
    let mut offset = 0;
    let _ = reader.get_ref().set_read_timeout(Some(CHUNK_POLL_TIMEOUT));
    let mut last_activity = Instant::now();
    while offset < total {
        if shared.stopped.load(Ordering::Acquire) || last_activity.elapsed() >= STREAM_IDLE_TIMEOUT
        {
            out.truncate(offset);
            return Ok((out, false));
        }
        match reader.read(&mut out[offset..]) {
            Ok(0) => {
                out.truncate(offset);
                return Ok((out, false));
            }
            Ok(n) => {
                offset += n;
                last_activity = Instant::now();
            }
            Err(err) if is_timeout(&err) => {}
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {
                out.truncate(offset);
                return Ok((out, false));
            }
            Err(err) => return Err(err.into()),
        }
    }
    Ok((out, true))
}

fn read_until_eof(
    reader: &mut BufReader<TcpStream>,
    shared: &Shared,
) -> anyhow::Result<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut buf = [0_u8; 4096];
    let _ = reader.get_ref().set_read_timeout(Some(CHUNK_POLL_TIMEOUT));
    let mut last_activity = Instant::now();
    loop {
        if shared.stopped.load(Ordering::Acquire) || last_activity.elapsed() >= STREAM_IDLE_TIMEOUT
        {
            return Ok((out, false));
        }
        match reader.read(&mut buf) {
            Ok(0) => return Ok((out, true)),
            Ok(n) => {
                anyhow::ensure!(
                    out.len() + n <= AUDIO_BYTES_MAX,
                    "streaming audio upload exceeds limit"
                );
                out.extend_from_slice(&buf[..n]);
                last_activity = Instant::now();
            }
            Err(err) if is_timeout(&err) => {}
            Err(err) if err.kind() == io::ErrorKind::ConnectionReset => return Ok((out, false)),
            Err(err) => return Err(err.into()),
        }
    }
}

fn wait_for_peer_eof(reader: &mut BufReader<TcpStream>, shared: &Shared) -> bool {
    if !reader.buffer().is_empty() {
        return false;
    }
    let _ = reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(50)));
    let deadline = Instant::now() + PEER_CLOSE_TIMEOUT;
    let mut probe = [0_u8; 16];
    while Instant::now() < deadline && !shared.stopped.load(Ordering::Acquire) {
        match reader.read(&mut probe) {
            Ok(0) => return true,
            Ok(_) => return false,
            Err(err) if is_timeout(&err) => continue,
            Err(_) => return false,
        }
    }
    false
}

fn write_ok_close(socket: &mut TcpStream) {
    let _ = socket.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
    );
    let _ = socket.flush();
    let _ = socket.shutdown(std::net::Shutdown::Write);
}

fn write_error(socket: &mut TcpStream, status: u16, body: &str) -> anyhow::Result<()> {
    let header = format!(
        "HTTP/1.1 {status} Error\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(header.as_bytes())?;
    Ok(())
}

fn is_timeout(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}
