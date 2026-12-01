//! Sans-I/O streaming multipart decoder and Dahua CGI event parser.
//!
//! Handles real-world Dahua `eventManager.cgi?action=attach&codes=[All]` quirks:
//! quoted and unquoted MIME boundaries, 1-byte reads, omitted blank lines
//! between part headers and `Code=...` payloads, injected mid-stream
//! `HTTP/1.0 200 OK` or `HTTP/1.1 200 OK` blocks, and multi-line `data={...}`
//! event records.

use std::collections::BTreeMap;
use std::fmt;

use crate::channel::Channel;
use crate::error::{Error, Kind};
use crate::{
    MULTIPART_HEADER_BYTES_MAX, MULTIPART_HEADERS_MAX, RESPONSE_SIZE_BYTES_MAX,
    SNAPSHOT_SIZE_BYTES_MAX,
};

const INPUT_CHUNK_BYTES_MAX: usize = 64 * 1024;
const BUFFER_SIZE_BYTES_MAX: usize =
    SNAPSHOT_SIZE_BYTES_MAX + MULTIPART_HEADER_BYTES_MAX + INPUT_CHUNK_BYTES_MAX;
const BOUNDARY_SIZE_BYTES_MAX: usize = 70;
const EVENT_FIELDS_MAX: usize = 64;

/// Media category of a decoded multipart event-stream part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PartKind {
    /// Plain text Dahua `Code=...` event payload.
    Text,
    /// JSON event payload.
    Json,
    /// JPEG image attachment.
    Jpeg,
    /// Any other recognized media type.
    Other,
}

/// One complete multipart part extracted from an attached Dahua event stream.
#[derive(Clone, Eq, PartialEq)]
pub struct Part {
    kind: PartKind,
    media_type: String,
    content_length: Option<usize>,
    body: Vec<u8>,
}

impl Part {
    /// Returns the media category of this part.
    pub const fn kind(&self) -> PartKind {
        self.kind
    }

    /// Returns the normalized MIME essence string (e.g. `text/plain`).
    pub fn media_type(&self) -> &str {
        &self.media_type
    }

    /// Returns the declared `Content-Length` if present.
    pub const fn content_length(&self) -> Option<usize> {
        self.content_length
    }

    /// Returns the raw payload bytes without multipart framing.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Consumes the part and returns its payload bytes.
    pub fn into_body(self) -> Vec<u8> {
        self.body
    }

    /// Decodes all `Code=...` events contained in a text part.
    ///
    /// Returns an empty list for non-text parts such as JPEG attachments.
    ///
    /// # Errors
    /// Rejects malformed UTF-8 or invalid `Code=...` event syntax.
    pub fn events(&self) -> Result<Vec<Event>, Error> {
        if self.kind != PartKind::Text {
            return Ok(Vec::new());
        }
        Event::parse_all(&self.body)
    }
}

impl fmt::Debug for Part {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Part")
            .field("kind", &self.kind)
            .field("media_type", &self.media_type)
            .field("body_size_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// Normalized Dahua event codes, preserving unknown codes in [`Self::Other`].
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum EventCode {
    /// Standard video motion (`VideoMotion`).
    VideoMotion,
    /// Extended motion region/target info (`VideoMotionInfo`).
    VideoMotionInfo,
    /// Audio anomaly / mutation (`AudioMutation`).
    AudioMutation,
    /// Smart motion human detection (`SmartMotionHuman`).
    SmartMotionHuman,
    /// Smart motion vehicle detection (`SmartMotionVehicle`).
    SmartMotionVehicle,
    /// Tripwire / line crossing (`CrossLineDetection`).
    CrossLineDetection,
    /// Intrusion / region crossing (`CrossRegionDetection`).
    CrossRegionDetection,
    /// Face detection (`FaceDetection`).
    FaceDetection,
    /// Camera tampering / video blind (`VideoBlind`).
    VideoBlind,
    /// Video signal loss (`VideoLoss`).
    VideoLoss,
    /// Local alarm input (`AlarmLocal`).
    AlarmLocal,
    /// VTO intercom call invite (`Invite`).
    Invite,
    /// VTO unanswered call (`CallNoAnswered`).
    CallNoAnswered,
    /// VTO hangup (`Hangup`).
    Hangup,
    /// VTO backlight key event (`BackKeyLight`).
    BackKeyLight,
    /// VTO / access controller event (`AccessControl`).
    AccessControl,
    /// Unrecognized vendor event code preserved verbatim.
    Other(String),
}

impl EventCode {
    /// Parses a Dahua event code string without failing on unknown variants.
    pub fn from_code(raw: &str) -> Self {
        match raw {
            "VideoMotion" => Self::VideoMotion,
            "VideoMotionInfo" => Self::VideoMotionInfo,
            "AudioMutation" => Self::AudioMutation,
            "SmartMotionHuman" => Self::SmartMotionHuman,
            "SmartMotionVehicle" => Self::SmartMotionVehicle,
            "CrossLineDetection" => Self::CrossLineDetection,
            "CrossRegionDetection" => Self::CrossRegionDetection,
            "FaceDetection" => Self::FaceDetection,
            "VideoBlind" => Self::VideoBlind,
            "VideoLoss" => Self::VideoLoss,
            "AlarmLocal" => Self::AlarmLocal,
            "Invite" => Self::Invite,
            "CallNoAnswered" => Self::CallNoAnswered,
            "Hangup" => Self::Hangup,
            "BackKeyLight" => Self::BackKeyLight,
            "AccessControl" => Self::AccessControl,
            other => Self::Other(other.to_owned()),
        }
    }

    /// Returns the wire event code string.
    pub const fn as_str(&self) -> &str {
        match self {
            Self::VideoMotion => "VideoMotion",
            Self::VideoMotionInfo => "VideoMotionInfo",
            Self::AudioMutation => "AudioMutation",
            Self::SmartMotionHuman => "SmartMotionHuman",
            Self::SmartMotionVehicle => "SmartMotionVehicle",
            Self::CrossLineDetection => "CrossLineDetection",
            Self::CrossRegionDetection => "CrossRegionDetection",
            Self::FaceDetection => "FaceDetection",
            Self::VideoBlind => "VideoBlind",
            Self::VideoLoss => "VideoLoss",
            Self::AlarmLocal => "AlarmLocal",
            Self::Invite => "Invite",
            Self::CallNoAnswered => "CallNoAnswered",
            Self::Hangup => "Hangup",
            Self::BackKeyLight => "BackKeyLight",
            Self::AccessControl => "AccessControl",
            Self::Other(other) => other.as_str(),
        }
    }
}

/// Normalized Dahua event lifecycle action.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum EventAction {
    /// Event started (`Start`).
    Start,
    /// Event cleared/stopped (`Stop`).
    Stop,
    /// Stateless pulse event (`Pulse`).
    Pulse,
    /// Unrecognized action preserved verbatim.
    Other(String),
}

impl EventAction {
    /// Parses a Dahua action string without failing on unknown variants.
    pub fn from_action(raw: &str) -> Self {
        match raw {
            "Start" => Self::Start,
            "Stop" => Self::Stop,
            "Pulse" => Self::Pulse,
            other => Self::Other(other.to_owned()),
        }
    }

    /// Returns the wire action string.
    pub const fn as_str(&self) -> &str {
        match self {
            Self::Start => "Start",
            Self::Stop => "Stop",
            Self::Pulse => "Pulse",
            Self::Other(other) => other.as_str(),
        }
    }
}

/// Parsed Dahua `Code=...;action=...;index=...;data={...}` event record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Event {
    /// Normalized event code.
    pub code: EventCode,
    /// Event action if supplied (`Start`, `Stop`, `Pulse`, or `Other`).
    pub action: Option<EventAction>,
    /// Zero-based channel or input index if supplied.
    pub index: Option<u32>,
    /// Parsed JSON `data={...}` payload if present.
    pub data: Option<serde_json::Value>,
    /// Raw top-level `key=value` fields preserved from the record.
    pub fields: BTreeMap<String, String>,
}

impl Event {
    /// Parses a single Dahua event record from UTF-8 bytes.
    ///
    /// # Errors
    /// Rejects oversized, non-UTF-8, multi-record, or malformed `Code=...` payloads.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let mut events = Self::parse_all(bytes)?;
        if events.len() != 1 {
            return Err(Error::new(Kind::Protocol));
        }
        Ok(events.remove(0))
    }

    /// Parses one or more Dahua event records from a single part payload.
    ///
    /// Handles multi-line `data={...}` JSON blocks and multiple newline-separated
    /// `Code=...` entries inside one part.
    ///
    /// # Errors
    /// Rejects oversized payloads, invalid UTF-8, missing `Code`, or invalid JSON `data`.
    pub fn parse_all(bytes: &[u8]) -> Result<Vec<Self>, Error> {
        if bytes.len() > RESPONSE_SIZE_BYTES_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::new(Kind::Protocol))?;
        let chunks = split_event_records(text)?;
        if chunks.is_empty() {
            return Err(Error::new(Kind::Protocol));
        }
        chunks.into_iter().map(parse_single_event).collect()
    }

    /// Converts the 0-based `index` field into a 1-based [`Channel`], if present and valid.
    pub fn channel(&self) -> Option<Channel> {
        self.index
            .and_then(|idx| Channel::from_zero_based(idx).ok())
    }
}

fn split_event_records(text: &str) -> Result<Vec<&str>, Error> {
    let mut records = Vec::new();
    let mut start: Option<usize> = None;
    let mut depth: u32 = 0;
    let mut in_string = false;
    let mut escaped = false;
    let mut line_start = 0usize;
    let mut line_started_at_zero = true;
    for (idx, byte) in text.bytes().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth = depth.saturating_add(1),
            b'}' => depth = depth.saturating_sub(1),
            b'\n' => {
                if line_started_at_zero {
                    let line = text[line_start..idx].trim_start();
                    if line.starts_with("Code=") {
                        if let Some(prev) = start {
                            records.push(text[prev..line_start].trim());
                        }
                        start = Some(line_start);
                    }
                }
                line_start = idx + 1;
                line_started_at_zero = depth == 0;
            }
            _ => {}
        }
    }
    if depth != 0 || in_string {
        return Err(Error::new(Kind::Protocol));
    }
    if line_start < text.len() && line_started_at_zero {
        let line = text[line_start..].trim_start();
        if line.starts_with("Code=") {
            if let Some(prev) = start {
                records.push(text[prev..line_start].trim());
            }
            start = Some(line_start);
        }
    }
    if let Some(prev) = start {
        let tail = text[prev..].trim();
        if !tail.is_empty() {
            records.push(tail);
        }
    }
    Ok(records)
}

fn parse_single_event(record: &str) -> Result<Event, Error> {
    let mut fields = BTreeMap::new();
    let segments = split_semicolon_top_level(record)?;
    if segments.len() > EVENT_FIELDS_MAX {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    for segment in segments {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let (key, value) = segment
            .split_once('=')
            .ok_or_else(|| Error::new(Kind::Protocol))?;
        let key = key.trim();
        let value = value.trim();
        if key.is_empty() {
            return Err(Error::new(Kind::Protocol));
        }
        fields.insert(key.to_owned(), value.to_owned());
    }
    let raw_code = fields
        .get("Code")
        .filter(|value| !value.is_empty())
        .ok_or_else(|| Error::new(Kind::Protocol))?;
    let code = EventCode::from_code(raw_code);
    let action = fields
        .get("action")
        .filter(|value| !value.is_empty())
        .map(|value| EventAction::from_action(value));
    let index = fields
        .get("index")
        .filter(|value| !value.is_empty())
        .map(|value| {
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(Error::new(Kind::Protocol));
            }
            value.parse::<u32>().map_err(|_| Error::new(Kind::Protocol))
        })
        .transpose()?;
    let data = fields
        .get("data")
        .filter(|value| !value.is_empty())
        .map(|value| serde_json::from_str::<serde_json::Value>(value))
        .transpose()?;
    Ok(Event {
        code,
        action,
        index,
        data,
        fields,
    })
}

fn split_semicolon_top_level(record: &str) -> Result<Vec<&str>, Error> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth: u32 = 0;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, byte) in record.bytes().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' | b'[' => depth = depth.saturating_add(1),
            b'}' | b']' => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| Error::new(Kind::Protocol))?;
            }
            b';' if depth == 0 => {
                out.push(&record[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if depth != 0 || in_string {
        return Err(Error::new(Kind::Protocol));
    }
    out.push(&record[start..]);
    Ok(out)
}

#[derive(Clone)]
struct PartHeaders {
    kind: PartKind,
    media_type: String,
    content_length: Option<usize>,
    is_multipart_wrapper: bool,
    updated_boundary: Option<String>,
}

impl PartHeaders {
    const fn body_limit(&self) -> usize {
        match self.kind {
            PartKind::Text | PartKind::Json => RESPONSE_SIZE_BYTES_MAX,
            PartKind::Jpeg | PartKind::Other => SNAPSHOT_SIZE_BYTES_MAX,
        }
    }
}

enum Phase {
    Boundary,
    Headers,
    Body(PartHeaders),
    Done,
    Failed,
}

/// Bounded Sans-I/O streaming multipart decoder for Dahua `eventManager.cgi` streams.
pub struct Decoder {
    boundary: Vec<u8>,
    crlf_delimiter: Vec<u8>,
    lf_delimiter: Vec<u8>,
    buffer: Vec<u8>,
    phase: Phase,
    padding_size_bytes: usize,
}

impl Decoder {
    /// Creates a decoder from the HTTP response `Content-Type` header.
    ///
    /// Supports `multipart/x-mixed-replace`, `multipart/mixed`, and
    /// `multipart/form-data` with quoted or unquoted `boundary` parameters.
    ///
    /// # Errors
    /// Rejects oversized headers, non-multipart media types, or missing/invalid boundaries.
    pub fn new(content_type: impl AsRef<str>) -> Result<Self, Error> {
        let content_type = content_type.as_ref();
        if content_type.len() > MULTIPART_HEADER_BYTES_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        let boundary = extract_multipart_boundary(content_type)?;
        let (boundary_bytes, crlf_delimiter, lf_delimiter) = build_boundary_markers(&boundary);
        Ok(Self {
            boundary: boundary_bytes,
            crlf_delimiter,
            lf_delimiter,
            buffer: Vec::with_capacity(8192),
            phase: Phase::Boundary,
            padding_size_bytes: 0,
        })
    }

    /// Appends up to 64 KiB of received network bytes into the bounded buffer.
    ///
    /// # Errors
    /// Rejects chunks above 64 KiB, buffer overflow, or pushes after parser failure.
    pub fn push(&mut self, bytes: impl AsRef<[u8]>) -> Result<(), Error> {
        if matches!(self.phase, Phase::Failed) {
            return Err(Error::new(Kind::Protocol));
        }
        let bytes = bytes.as_ref();
        if bytes.len() > INPUT_CHUNK_BYTES_MAX
            || bytes.len() > BUFFER_SIZE_BYTES_MAX.saturating_sub(self.buffer.len())
        {
            self.phase = Phase::Failed;
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        self.buffer.extend_from_slice(bytes);
        Ok(())
    }

    /// Returns the next complete multipart [`Part`], or `None` when more bytes are needed.
    ///
    /// # Errors
    /// Terminates the decoder and returns [`Kind::Protocol`] or [`Kind::ResponseTooLarge`]
    /// on malformed framing or exceeded bounds.
    pub fn next_part(&mut self) -> Result<Option<Part>, Error> {
        let result = self.parse_next();
        if result.is_err() {
            self.phase = Phase::Failed;
        }
        result
    }

    /// Verifies that the stream did not end inside an incomplete part or header block.
    ///
    /// # Errors
    /// Rejects leftover buffered data or an active header/body state.
    pub fn finish(&self) -> Result<(), Error> {
        let clean_boundary = matches!(self.phase, Phase::Boundary) && self.buffer.is_empty();
        let clean_done = matches!(self.phase, Phase::Done)
            && (self.buffer.is_empty() || self.buffer == b"\r\n" || self.buffer == b"\n");
        if clean_boundary || clean_done {
            return Ok(());
        }
        Err(Error::new(Kind::Protocol))
    }

    /// Reports whether the closing `--<boundary>--` delimiter was consumed.
    pub const fn is_finished(&self) -> bool {
        matches!(self.phase, Phase::Done)
    }

    fn set_boundary(&mut self, boundary: &str) {
        let (boundary_bytes, crlf_delimiter, lf_delimiter) = build_boundary_markers(boundary);
        self.boundary = boundary_bytes;
        self.crlf_delimiter = crlf_delimiter;
        self.lf_delimiter = lf_delimiter;
    }

    fn parse_next(&mut self) -> Result<Option<Part>, Error> {
        for _ in 0..8 {
            match self.phase {
                Phase::Boundary => match self.read_boundary()? {
                    BoundaryStep::NeedMore => return Ok(None),
                    BoundaryStep::Advanced => {}
                },
                Phase::Headers => {
                    if !self.read_headers()? {
                        return Ok(None);
                    }
                }
                Phase::Body(_) => return self.read_body(),
                Phase::Done
                    if self.buffer.len() <= 2
                        && (b"\r\n".starts_with(&self.buffer) || self.buffer == b"\n") =>
                {
                    return Ok(None);
                }
                Phase::Done | Phase::Failed => return Err(Error::new(Kind::Protocol)),
            }
        }
        Ok(None)
    }

    fn read_boundary(&mut self) -> Result<BoundaryStep, Error> {
        let padding = self
            .buffer
            .iter()
            .take_while(|&&byte| byte == b'\r' || byte == b'\n')
            .count();
        self.padding_size_bytes += padding;
        if self.padding_size_bytes > MULTIPART_HEADER_BYTES_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        if padding > 0 {
            self.buffer.drain(..padding);
        }
        if self.buffer.is_empty() {
            return Ok(BoundaryStep::NeedMore);
        }
        if could_be_http_prefix(&self.buffer) {
            if self.buffer.len() < 7 {
                return Ok(BoundaryStep::NeedMore);
            }
            if self.buffer.starts_with(b"HTTP/1.") {
                return self.consume_injected_http_block();
            }
        }
        let prefix_len = self.boundary.len().min(self.buffer.len());
        if self.buffer[..prefix_len] != self.boundary[..prefix_len] {
            return Err(Error::new(Kind::Protocol));
        }
        if self.buffer.len() <= self.boundary.len() {
            return Ok(BoundaryStep::NeedMore);
        }
        let after = &self.buffer[self.boundary.len()..];
        let consume_len = if after.starts_with(b"\r\n") {
            self.phase = Phase::Headers;
            self.boundary.len() + 2
        } else if after.starts_with(b"\n") {
            self.phase = Phase::Headers;
            self.boundary.len() + 1
        } else if after.starts_with(b"--") {
            self.phase = Phase::Done;
            self.boundary.len() + 2
        } else if after == b"\r" || after == b"-" {
            return Ok(BoundaryStep::NeedMore);
        } else {
            return Err(Error::new(Kind::Protocol));
        };
        self.buffer.drain(..consume_len);
        self.padding_size_bytes = 0;
        Ok(BoundaryStep::Advanced)
    }

    fn consume_injected_http_block(&mut self) -> Result<BoundaryStep, Error> {
        let Some((header_end, body_start)) = find_header_terminator(&self.buffer) else {
            if self.buffer.len() > MULTIPART_HEADER_BYTES_MAX {
                return Err(Error::new(Kind::ResponseTooLarge));
            }
            return Ok(BoundaryStep::NeedMore);
        };
        if body_start > MULTIPART_HEADER_BYTES_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        let block = std::str::from_utf8(&self.buffer[..header_end])
            .map_err(|_| Error::new(Kind::Protocol))?;
        let headers = parse_header_lines(block, true)?;
        self.buffer.drain(..body_start);
        self.padding_size_bytes = 0;
        if let Some(new_boundary) = headers.updated_boundary.as_deref() {
            self.set_boundary(new_boundary);
        }
        if headers.is_multipart_wrapper {
            self.phase = Phase::Boundary;
        } else {
            self.phase = Phase::Body(headers);
        }
        Ok(BoundaryStep::Advanced)
    }

    fn read_headers(&mut self) -> Result<bool, Error> {
        let mut cursor = 0usize;
        let mut saw_header_line = false;
        let mut saw_http_status = false;
        loop {
            if cursor > MULTIPART_HEADER_BYTES_MAX {
                return Err(Error::new(Kind::ResponseTooLarge));
            }
            if saw_header_line && self.buffer[cursor..].starts_with(b"Code=") {
                let header_text = std::str::from_utf8(&self.buffer[..cursor])
                    .map_err(|_| Error::new(Kind::Protocol))?;
                let headers = parse_header_lines(header_text, saw_http_status)?;
                self.buffer.drain(..cursor);
                self.phase = Phase::Body(headers);
                return Ok(true);
            }
            let Some(rel_nl) = self.buffer[cursor..].iter().position(|&byte| byte == b'\n') else {
                if self.buffer.len() > MULTIPART_HEADER_BYTES_MAX {
                    return Err(Error::new(Kind::ResponseTooLarge));
                }
                return Ok(false);
            };
            let line_end = cursor + rel_nl;
            let raw_line = &self.buffer[cursor..line_end];
            let line = raw_line.strip_suffix(b"\r").unwrap_or(raw_line);
            if line.is_empty() {
                let header_text = std::str::from_utf8(&self.buffer[..cursor])
                    .map_err(|_| Error::new(Kind::Protocol))?;
                let headers = parse_header_lines(header_text, saw_http_status)?;
                self.buffer.drain(..line_end + 1);
                if let Some(new_boundary) = headers.updated_boundary.as_deref() {
                    self.set_boundary(new_boundary);
                }
                self.phase = if headers.is_multipart_wrapper {
                    Phase::Boundary
                } else {
                    Phase::Body(headers)
                };
                return Ok(true);
            }
            if saw_header_line && line.starts_with(b"Code=") {
                let header_text = std::str::from_utf8(&self.buffer[..cursor])
                    .map_err(|_| Error::new(Kind::Protocol))?;
                let headers = parse_header_lines(header_text, saw_http_status)?;
                self.buffer.drain(..cursor);
                self.phase = Phase::Body(headers);
                return Ok(true);
            }
            if !saw_header_line && !saw_http_status && line.starts_with(b"HTTP/1.") {
                saw_http_status = true;
            } else {
                saw_header_line = true;
            }
            cursor = line_end + 1;
        }
    }

    fn read_body(&mut self) -> Result<Option<Part>, Error> {
        let Phase::Body(headers) = &self.phase else {
            unreachable!("body decoding requires parsed part headers");
        };
        let length = if let Some(length) = headers.content_length {
            if self.buffer.len() < length {
                return Ok(None);
            }
            length
        } else {
            let limit = headers.body_limit();
            let Some(offset) = self.find_delimiter() else {
                if self.buffer.len() > limit + self.crlf_delimiter.len() + 2 {
                    return Err(Error::new(Kind::ResponseTooLarge));
                }
                return Ok(None);
            };
            if offset > limit {
                return Err(Error::new(Kind::ResponseTooLarge));
            }
            offset
        };
        let Phase::Body(headers) = std::mem::replace(&mut self.phase, Phase::Boundary) else {
            unreachable!("body phase remains active until emission");
        };
        let body = self.buffer[..length].to_vec();
        self.buffer.drain(..length);
        Ok(Some(Part {
            kind: headers.kind,
            media_type: headers.media_type,
            content_length: headers.content_length,
            body,
        }))
    }

    fn find_delimiter(&self) -> Option<usize> {
        let mut idx = 0usize;
        while idx < self.buffer.len() {
            let matched = if self.buffer[idx..].starts_with(&self.crlf_delimiter) {
                Some(self.crlf_delimiter.len())
            } else if self.buffer[idx..].starts_with(&self.lf_delimiter) {
                Some(self.lf_delimiter.len())
            } else {
                None
            };
            if let Some(delim_len) = matched {
                let suffix = idx + delim_len;
                if suffix + 2 <= self.buffer.len() {
                    let tail = &self.buffer[suffix..];
                    if tail.starts_with(b"\r\n")
                        || tail.starts_with(b"\n")
                        || tail.starts_with(b"--")
                    {
                        return Some(idx);
                    }
                } else {
                    return None;
                }
            }
            idx += 1;
        }
        None
    }
}

impl fmt::Debug for Decoder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Decoder")
            .field("buffer_size_bytes", &self.buffer.len())
            .finish_non_exhaustive()
    }
}

enum BoundaryStep {
    NeedMore,
    Advanced,
}

fn could_be_http_prefix(buffer: &[u8]) -> bool {
    let prefix = b"HTTP/1.";
    let check_len = buffer.len().min(prefix.len());
    buffer[..check_len] == prefix[..check_len]
}

fn find_header_terminator(buffer: &[u8]) -> Option<(usize, usize)> {
    let mut idx = 0usize;
    while idx < buffer.len() {
        if buffer[idx..].starts_with(b"\r\n\r\n") {
            return Some((idx, idx + 4));
        }
        if buffer[idx..].starts_with(b"\n\n") {
            return Some((idx, idx + 2));
        }
        if buffer[idx..].starts_with(b"\nCode=") {
            return Some((idx, idx + 1));
        }
        idx += 1;
    }
    None
}

fn parse_header_lines(block: &str, expect_http_status: bool) -> Result<PartHeaders, Error> {
    let mut lines = block
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line));
    if expect_http_status {
        let status_line = lines.next().ok_or_else(|| Error::new(Kind::Protocol))?;
        if !is_valid_http_200_status_line(status_line) {
            return Err(Error::new(Kind::Protocol));
        }
    }
    let mut count = 0usize;
    let mut media_type: Option<String> = None;
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        count += 1;
        if count > MULTIPART_HEADERS_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        let (name, raw_value) = line
            .split_once(':')
            .ok_or_else(|| Error::new(Kind::Protocol))?;
        let name = name.trim();
        let value = raw_value.trim();
        if name.eq_ignore_ascii_case("content-type") {
            if media_type.is_some() {
                return Err(Error::new(Kind::Protocol));
            }
            media_type = Some(value.to_owned());
        } else if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some()
                || value.is_empty()
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(Error::new(Kind::Protocol));
            }
            let parsed = value
                .parse::<usize>()
                .map_err(|_| Error::new(Kind::ResponseTooLarge))?;
            content_length = Some(parsed);
        }
    }
    build_part_headers(media_type.as_deref(), content_length, expect_http_status)
}

fn build_part_headers(
    raw_media_type: Option<&str>,
    content_length: Option<usize>,
    is_http_block: bool,
) -> Result<PartHeaders, Error> {
    let Some(raw_media_type) = raw_media_type else {
        if is_http_block {
            return Ok(PartHeaders {
                kind: PartKind::Text,
                media_type: "text/plain".to_owned(),
                content_length,
                is_multipart_wrapper: true,
                updated_boundary: None,
            });
        }
        return Err(Error::new(Kind::Protocol));
    };
    let parsed: mime::Mime = raw_media_type
        .parse()
        .map_err(|_| Error::new(Kind::Protocol))?;
    if parsed.type_() == mime::MULTIPART {
        let updated_boundary = extract_multipart_boundary(raw_media_type).ok();
        return Ok(PartHeaders {
            kind: PartKind::Other,
            media_type: parsed.essence_str().to_owned(),
            content_length: None,
            is_multipart_wrapper: true,
            updated_boundary,
        });
    }
    let kind = match parsed.essence_str() {
        "text/plain" => PartKind::Text,
        "application/json" => PartKind::Json,
        "image/jpeg" => PartKind::Jpeg,
        _ => PartKind::Other,
    };
    let headers = PartHeaders {
        kind,
        media_type: parsed.essence_str().to_owned(),
        content_length,
        is_multipart_wrapper: false,
        updated_boundary: None,
    };
    if headers
        .content_length
        .is_some_and(|length| length > headers.body_limit())
    {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    Ok(headers)
}

fn is_valid_http_200_status_line(line: &str) -> bool {
    let rest = line
        .strip_prefix("HTTP/1.1 ")
        .or_else(|| line.strip_prefix("HTTP/1.0 "));
    let Some(rest) = rest else {
        return false;
    };
    rest == "200" || rest.starts_with("200 ")
}

fn extract_multipart_boundary(content_type: &str) -> Result<String, Error> {
    let parsed: mime::Mime = content_type
        .parse()
        .map_err(|_| Error::new(Kind::Protocol))?;
    if parsed.type_() != mime::MULTIPART
        || !matches!(
            parsed.subtype().as_str(),
            "x-mixed-replace" | "mixed" | "form-data"
        )
    {
        return Err(Error::new(Kind::Protocol));
    }
    let boundaries: Vec<_> = parsed
        .params()
        .filter(|(name, _)| name == &mime::BOUNDARY)
        .collect();
    if boundaries.len() != 1 {
        return Err(Error::new(Kind::Protocol));
    }
    let raw = boundaries[0].1.as_str();
    if !valid_boundary(raw) {
        return Err(Error::new(Kind::Protocol));
    }
    Ok(raw.to_owned())
}

fn valid_boundary(boundary: &str) -> bool {
    !boundary.is_empty()
        && boundary.len() <= BOUNDARY_SIZE_BYTES_MAX
        && !boundary.ends_with(' ')
        && boundary
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"'()+_,-./:=? ".contains(&byte))
}

fn build_boundary_markers(boundary: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let boundary_bytes = format!("--{boundary}").into_bytes();
    let crlf_delimiter = [b"\r\n".as_slice(), boundary_bytes.as_slice()].concat();
    let lf_delimiter = [b"\n".as_slice(), boundary_bytes.as_slice()].concat();
    (boundary_bytes, crlf_delimiter, lf_delimiter)
}
