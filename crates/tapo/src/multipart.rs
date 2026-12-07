//! Streaming bounded multipart parser and builder for TCP 8800 media sessions.

use std::fmt;

use crate::error::{Error, ErrorKind};
use crate::{HEADER_BYTES_MAX, MEDIA_PART_MAX};

const INPUT_CHUNK_MAX: usize = 64 * 1024;
const BUFFER_MAX: usize = MEDIA_PART_MAX + HEADER_BYTES_MAX + INPUT_CHUNK_MAX;
const BOUNDARY_LEN_MAX: usize = 70;
const HEADERS_COUNT_MAX: usize = 32;

/// Default device-to-client multipart boundary used by Tapo TCP 8800 firmware.
pub const DEFAULT_DEVICE_BOUNDARY: &str = "--device-stream-boundary--";

/// Default client-to-device multipart boundary sent in `POST /stream` headers.
pub const DEFAULT_CLIENT_BOUNDARY: &str = "--client-stream-boundary--";

/// One decoded TCP 8800 multipart part with validated headers and bounded payload.
#[derive(Clone, Eq, PartialEq)]
pub struct MultipartPart {
    /// Normalized MIME `Content-Type` essence (for example `"application/json"` or `"video/mp2t"`).
    pub content_type: String,
    /// Whether `X-If-Encrypt` was `1`.
    pub encrypted: bool,
    /// Optional `X-Session-Id` header value.
    pub session_id: Option<u64>,
    /// Optional `X-Data-Sequence` header value.
    pub data_sequence: Option<u64>,
    /// Exact payload bytes (without MIME framing).
    pub body: Vec<u8>,
}

impl fmt::Debug for MultipartPart {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MultipartPart")
            .field("content_type", &self.content_type)
            .field("encrypted", &self.encrypted)
            .field("session_id", &self.session_id)
            .field("data_sequence", &self.data_sequence)
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

#[derive(Clone)]
struct PartHeaders {
    content_type: String,
    content_length: usize,
    encrypted: bool,
    session_id: Option<u64>,
    data_sequence: Option<u64>,
}

enum Phase {
    Boundary,
    Headers,
    Body(PartHeaders),
    Done,
    Failed,
}

/// Incremental bounded TCP 8800 multipart decoder handling arbitrary read splits.
///
/// Accepts both RFC-prefixed `--<boundary>` and legacy Tapo boundaries where the
/// advertised parameter already includes leading `--`.
pub struct MultipartDecoder {
    candidates: Vec<Vec<u8>>,
    buffer: Vec<u8>,
    phase: Phase,
    padding_bytes: usize,
}

impl MultipartDecoder {
    /// Builds a decoder from an optional HTTP `Content-Type` header value.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if the header is present but invalid,
    /// or [`ErrorKind::LimitExceeded`] if the header exceeds [`HEADER_BYTES_MAX`].
    pub fn from_content_type(content_type: Option<&str>) -> Result<Self, Error> {
        let Some(ct) = content_type else {
            return Self::with_default_boundaries();
        };
        if ct.len() > HEADER_BYTES_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        extract_boundary_param(ct)?.map_or_else(Self::with_default_boundaries, Self::with_boundary)
    }

    fn with_default_boundaries() -> Result<Self, Error> {
        let mut decoder = Self::with_boundary(DEFAULT_DEVICE_BOUNDARY)?;
        for legacy in ["--data-boundary--", DEFAULT_CLIENT_BOUNDARY] {
            decoder.candidates.push(legacy.as_bytes().to_vec());
            decoder.candidates.push(format!("--{legacy}").into_bytes());
        }
        Ok(decoder)
    }

    /// Builds a decoder expecting `boundary` (supporting both `--<b>` and `<b>` on the wire).
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if `boundary` is empty, oversized, or has control bytes.
    pub fn with_boundary(boundary: &str) -> Result<Self, Error> {
        let trimmed = boundary.trim();
        if trimmed.is_empty()
            || trimmed.len() > BOUNDARY_LEN_MAX
            || trimmed.bytes().any(|b| b.is_ascii_control())
        {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        let mut candidates = Vec::with_capacity(2);
        let prefixed = format!("--{trimmed}").into_bytes();
        // Tapo firmware sometimes omits the extra "--" when boundary already starts with "--".
        if trimmed.starts_with("--") {
            candidates.push(trimmed.as_bytes().to_vec());
        }
        candidates.push(prefixed);
        Ok(Self {
            candidates,
            buffer: Vec::with_capacity(8192),
            phase: Phase::Boundary,
            padding_bytes: 0,
        })
    }

    /// Appends up to 64 KiB of raw TCP bytes into the bounded internal buffer.
    ///
    /// # Errors
    /// Returns [`ErrorKind::LimitExceeded`] on oversized chunks/buffer or [`ErrorKind::MalformedResponse`]
    /// if the decoder already entered a failed state.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if matches!(self.phase, Phase::Failed) {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        if bytes.len() > INPUT_CHUNK_MAX
            || bytes.len() > BUFFER_MAX.saturating_sub(self.buffer.len())
        {
            self.phase = Phase::Failed;
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        self.buffer.extend_from_slice(bytes);
        Ok(())
    }

    /// Extracts the next complete [`MultipartPart`], or `None` if more bytes are needed.
    ///
    /// # Errors
    /// Terminates the decoder on invalid headers, missing/oversized `Content-Length`,
    /// or malformed boundary framing.
    pub fn next_part(&mut self) -> Result<Option<MultipartPart>, Error> {
        let res = self.step_parse();
        if res.is_err() {
            self.phase = Phase::Failed;
        }
        res
    }

    /// Reports whether a closing `--` multipart delimiter was consumed.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    fn step_parse(&mut self) -> Result<Option<MultipartPart>, Error> {
        for _ in 0..8 {
            match self.phase {
                Phase::Boundary => {
                    if !self.read_boundary()? {
                        return Ok(None);
                    }
                }
                Phase::Headers => {
                    if !self.read_headers()? {
                        return Ok(None);
                    }
                }
                Phase::Body(_) => return self.read_body(),
                Phase::Done | Phase::Failed => return Ok(None),
            }
        }
        Ok(None)
    }

    fn read_boundary(&mut self) -> Result<bool, Error> {
        let padding = self
            .buffer
            .iter()
            .take_while(|&&b| b == b'\r' || b == b'\n')
            .count();
        self.padding_bytes += padding;
        if self.padding_bytes > HEADER_BYTES_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        self.buffer.drain(..padding);
        if self.buffer.is_empty() {
            return Ok(false);
        }
        let max_candidate_len = self
            .candidates
            .iter()
            .map(Vec::len)
            .max()
            .expect("at least one boundary candidate exists");
        let mut any_prefix = false;
        let mut matched_len: Option<usize> = None;
        for cand in &self.candidates {
            let check_len = cand.len().min(self.buffer.len());
            if self.buffer[..check_len] == cand[..check_len] {
                any_prefix = true;
                if self.buffer.len() >= cand.len() + 2 {
                    let suffix = &self.buffer[cand.len()..cand.len() + 2];
                    if suffix == b"\r\n" || suffix == b"--" {
                        matched_len = Some(cand.len());
                        break;
                    }
                } else if self.buffer.len() > cand.len() && self.buffer[cand.len()] == b'\n' {
                    matched_len = Some(cand.len());
                    break;
                }
            }
        }
        if let Some(len) = matched_len {
            let tail = &self.buffer[len..];
            let (next_phase, consume) = if tail.starts_with(b"\r\n") {
                (Phase::Headers, len + 2)
            } else if tail.starts_with(b"\n") {
                (Phase::Headers, len + 1)
            } else if tail.starts_with(b"--") {
                (Phase::Done, len + 2)
            } else {
                return Err(Error::new(ErrorKind::MalformedResponse));
            };
            self.buffer.drain(..consume);
            self.phase = next_phase;
            self.padding_bytes = 0;
            return Ok(true);
        }
        if !any_prefix || self.buffer.len() >= max_candidate_len + 2 {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        Ok(false)
    }

    fn read_headers(&mut self) -> Result<bool, Error> {
        let search_limit = self.buffer.len().min(HEADER_BYTES_MAX + 1);
        let Some(pos) = self.buffer[..search_limit]
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
        else {
            if self.buffer.len() > HEADER_BYTES_MAX {
                return Err(Error::new(ErrorKind::LimitExceeded));
            }
            return Ok(false);
        };
        let header_end = pos + 4;
        if header_end > HEADER_BYTES_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        let parsed = parse_part_headers(&self.buffer[..header_end])?;
        self.buffer.drain(..header_end);
        self.phase = Phase::Body(parsed);
        Ok(true)
    }

    fn read_body(&mut self) -> Result<Option<MultipartPart>, Error> {
        let Phase::Body(headers) = &self.phase else {
            unreachable!("read_body requires Phase::Body");
        };
        if self.buffer.len() < headers.content_length {
            return Ok(None);
        }
        let Phase::Body(headers) = std::mem::replace(&mut self.phase, Phase::Boundary) else {
            unreachable!("Phase::Body verified above");
        };
        let body = self.buffer[..headers.content_length].to_vec();
        self.buffer.drain(..headers.content_length);
        Ok(Some(MultipartPart {
            content_type: headers.content_type,
            encrypted: headers.encrypted,
            session_id: headers.session_id,
            data_sequence: headers.data_sequence,
            body,
        }))
    }
}

impl fmt::Debug for MultipartDecoder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MultipartDecoder")
            .field("buffered_bytes", &self.buffer.len())
            .field("finished", &self.is_finished())
            .finish_non_exhaustive()
    }
}

fn parse_part_headers(bytes: &[u8]) -> Result<PartHeaders, Error> {
    let mut slots = [httparse::EMPTY_HEADER; HEADERS_COUNT_MAX];
    let httparse::Status::Complete((_, headers)) = httparse::parse_headers(bytes, &mut slots)
        .map_err(|_| Error::new(ErrorKind::MalformedResponse))?
    else {
        return Err(Error::new(ErrorKind::MalformedResponse));
    };
    let raw_ct = single_header(headers, "content-type")?
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let content_type = raw_ct
        .split(';')
        .next()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?
        .to_ascii_lowercase();

    let raw_len = single_header(headers, "content-length")?
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    if raw_len.is_empty() || !raw_len.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let content_length = raw_len
        .parse::<usize>()
        .map_err(|_| Error::new(ErrorKind::LimitExceeded))?;
    if content_length > MEDIA_PART_MAX {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }

    let encrypted = match single_header(headers, "x-if-encrypt")? {
        None | Some("0") => false,
        Some("1") => true,
        Some(_) => return Err(Error::new(ErrorKind::MalformedResponse)),
    };
    let session_id = parse_opt_u64(single_header(headers, "x-session-id")?)?;
    let data_sequence = parse_opt_u64(single_header(headers, "x-data-sequence")?)?;
    Ok(PartHeaders {
        content_type,
        content_length,
        encrypted,
        session_id,
        data_sequence,
    })
}

fn single_header<'h>(
    headers: &'h [httparse::Header<'h>],
    name: &str,
) -> Result<Option<&'h str>, Error> {
    let mut matches = headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
    let first = matches.next();
    if matches.next().is_some() {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    first
        .map(|h| {
            std::str::from_utf8(h.value)
                .map(str::trim)
                .map_err(|_| Error::new(ErrorKind::MalformedResponse))
        })
        .transpose()
}

fn parse_opt_u64(raw: Option<&str>) -> Result<Option<u64>, Error> {
    raw.map(|text| {
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        text.parse::<u64>()
            .map_err(|_| Error::new(ErrorKind::MalformedResponse))
    })
    .transpose()
}

fn extract_boundary_param(content_type: &str) -> Result<Option<&str>, Error> {
    let mut parts = content_type.split(';');
    let Some(media_type) = parts.next().map(str::trim) else {
        return Err(Error::new(ErrorKind::MalformedResponse));
    };
    if !media_type.to_ascii_lowercase().starts_with("multipart/") {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let mut found = None;
    for param in parts {
        let Some((k, v)) = param.trim().split_once('=') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case("boundary") {
            if found.is_some() {
                return Err(Error::new(ErrorKind::MalformedResponse));
            }
            let val = v.trim().trim_matches('"');
            if val.is_empty() || val.len() > BOUNDARY_LEN_MAX {
                return Err(Error::new(ErrorKind::MalformedResponse));
            }
            found = Some(val);
        }
    }
    Ok(found)
}

/// Encodes one outbound multipart part for TCP 8800 JSON commands or `audio/mp2t` talkback.
///
/// # Errors
/// Returns [`ErrorKind::LimitExceeded`] if `body.len() > MEDIA_PART_MAX`.
pub fn encode_multipart_part(
    boundary: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) -> Result<Vec<u8>, Error> {
    if body.len() > MEDIA_PART_MAX {
        return Err(Error::new(ErrorKind::LimitExceeded));
    }
    assert!(!boundary.is_empty() && !content_type.is_empty());
    let mut out = Vec::with_capacity(256 + body.len());
    out.extend_from_slice(b"--");
    out.extend_from_slice(boundary.as_bytes());
    out.extend_from_slice(b"\r\nContent-Type: ");
    out.extend_from_slice(content_type.as_bytes());
    out.extend_from_slice(b"\r\n");
    for (k, v) in extra_headers {
        out.extend_from_slice(k.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(v.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body.len()).as_bytes());
    out.extend_from_slice(body);
    out.extend_from_slice(b"\r\n");
    Ok(out)
}
