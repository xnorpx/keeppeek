use std::time::Duration;

use crate::Reply;
use crate::profile::{DeviceProfile, ProfileKind};

const DEFAULT_BOUNDARY: &str = "myboundary";

/// A single Dahua multipart event part for `/cgi-bin/eventManager.cgi`.
#[derive(Clone, Debug)]
pub struct EventPart {
    code: String,
    action: String,
    index: u32,
    data_json: Option<String>,
    delay: Duration,
    omit_header_blank_line: bool,
    include_content_length: bool,
}

impl EventPart {
    /// Creates a Dahua event part with explicit `Code`, `action`, `index`, and optional `data` JSON.
    pub fn new(
        code: impl Into<String>,
        action: impl Into<String>,
        index: u32,
        data_json: Option<String>,
    ) -> Self {
        Self {
            code: code.into(),
            action: action.into(),
            index,
            data_json,
            delay: Duration::ZERO,
            omit_header_blank_line: false,
            include_content_length: true,
        }
    }

    /// Creates a `VideoMotion` Start or Stop event on zero-based channel `index`.
    pub fn video_motion(index: u32, start: bool) -> Self {
        let action = if start { "Start" } else { "Stop" };
        Self::new(
            "VideoMotion",
            action,
            index,
            Some("{\n   \"Id\" : [ 0 ],\n   \"RegionName\" : [ \"Region1\" ]\n}".to_owned()),
        )
    }

    /// Creates a `SmartMotionHuman` Start or Stop event on zero-based channel `index`.
    pub fn smart_motion_human(index: u32, start: bool) -> Self {
        let action = if start { "Start" } else { "Stop" };
        Self::new(
            "SmartMotionHuman",
            action,
            index,
            Some("{\n   \"Object\" : [ \"Human\" ]\n}".to_owned()),
        )
    }

    /// Creates a `SmartMotionVehicle` Start or Stop event on zero-based channel `index`.
    pub fn smart_motion_vehicle(index: u32, start: bool) -> Self {
        let action = if start { "Start" } else { "Stop" };
        Self::new(
            "SmartMotionVehicle",
            action,
            index,
            Some("{\n   \"Object\" : [ \"Vehicle\" ]\n}".to_owned()),
        )
    }

    /// Creates a VTO `Invite` doorbell event on zero-based channel `index`.
    pub fn vto_invite(index: u32) -> Self {
        Self::new(
            "Invite",
            "Start",
            index,
            Some("{\n   \"CallID\" : \"101\",\n   \"UserID\" : \"9901\"\n}".to_owned()),
        )
    }

    /// Creates a VTO `Hangup` event on zero-based channel `index`.
    pub fn vto_hangup(index: u32) -> Self {
        Self::new(
            "Hangup",
            "Start",
            index,
            Some("{\n   \"CallID\" : \"101\"\n}".to_owned()),
        )
    }

    /// Creates a VTO `AccessControl` event on zero-based channel `index`.
    pub fn vto_access_control(index: u32, start: bool) -> Self {
        let action = if start { "Start" } else { "Stop" };
        Self::new(
            "AccessControl",
            action,
            index,
            Some("{\n   \"Method\" : 1,\n   \"Status\" : 1\n}".to_owned()),
        )
    }

    /// Delays sending this part after the previous item.
    pub const fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Omits the blank line between part headers and `Code=...` to simulate buggy firmware.
    pub const fn omit_header_blank_line(mut self, omit: bool) -> Self {
        self.omit_header_blank_line = omit;
        self
    }

    /// Controls whether the part header emits `Content-Length`.
    pub const fn include_content_length(mut self, include: bool) -> Self {
        self.include_content_length = include;
        self
    }

    pub(crate) fn render_default_bytes(&self) -> Vec<u8> {
        self.render_bytes(DEFAULT_BOUNDARY)
    }

    fn render_bytes(&self, boundary: &str) -> Vec<u8> {
        let payload = self.data_json.as_ref().map_or_else(
            || {
                format!(
                    "Code={};action={};index={}\r\n",
                    self.code, self.action, self.index
                )
            },
            |data| {
                format!(
                    "Code={};action={};index={};data={data}\r\n",
                    self.code, self.action, self.index
                )
            },
        );
        let mut out = Vec::with_capacity(payload.len() + 96);
        out.extend_from_slice(format!("--{boundary}\r\nContent-Type: text/plain\r\n").as_bytes());
        if self.include_content_length {
            out.extend_from_slice(format!("Content-Length: {}\r\n", payload.len()).as_bytes());
        }
        if !self.omit_header_blank_line {
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(payload.as_bytes());
        out
    }
}

#[derive(Clone, Debug)]
enum StreamItem {
    Part(EventPart),
    Raw { delay: Duration, bytes: Vec<u8> },
}

/// Scripted multipart response for `/cgi-bin/eventManager.cgi?action=attach`.
#[derive(Clone, Debug)]
pub struct EventScript {
    boundary: String,
    quoted_boundary: bool,
    items: Vec<StreamItem>,
    chunk_bytes: Option<usize>,
    hold_open: bool,
    close_with_boundary: bool,
}

impl Default for EventScript {
    fn default() -> Self {
        Self::new()
    }
}

impl EventScript {
    /// Creates an empty event script using unquoted `myboundary`.
    pub fn new() -> Self {
        Self {
            boundary: DEFAULT_BOUNDARY.to_owned(),
            quoted_boundary: false,
            items: Vec::new(),
            chunk_bytes: None,
            hold_open: false,
            close_with_boundary: false,
        }
    }

    /// Sets the multipart boundary token and whether `Content-Type` quotes it.
    pub fn boundary(mut self, boundary: impl Into<String>, quoted: bool) -> Self {
        self.boundary = boundary.into();
        self.quoted_boundary = quoted;
        self
    }

    /// Appends a single [`EventPart`] to this stream script.
    pub fn part(mut self, part: EventPart) -> Self {
        self.items.push(StreamItem::Part(part));
        self
    }

    /// Appends multiple [`EventPart`] items to this stream script.
    pub fn parts(mut self, parts: impl IntoIterator<Item = EventPart>) -> Self {
        for part in parts {
            self.items.push(StreamItem::Part(part));
        }
        self
    }

    /// Injects a mid-stream `HTTP/1.0 200 OK` block observed on Dahua firmware.
    pub fn inject_http_10_ok(self) -> Self {
        let block = format!(
            "HTTP/1.0 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary={}\r\n\r\n",
            self.boundary
        );
        self.inject_raw(Duration::ZERO, block.into_bytes())
    }

    /// Injects a mid-stream `HTTP/1.1 200 OK` block observed on Dahua firmware.
    pub fn inject_http_11_ok(self) -> Self {
        let block = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary={}\r\n\r\n",
            self.boundary
        );
        self.inject_raw(Duration::ZERO, block.into_bytes())
    }

    /// Injects arbitrary raw bytes into the stream after `delay`.
    pub fn inject_raw(mut self, delay: Duration, bytes: impl Into<Vec<u8>>) -> Self {
        self.items.push(StreamItem::Raw {
            delay,
            bytes: bytes.into(),
        });
        self
    }

    /// Keeps the connection open after sending all parts until the fake device stops.
    pub const fn hold_open(mut self, hold: bool) -> Self {
        self.hold_open = hold;
        self
    }

    /// Appends a terminating `--boundary--` marker after all items.
    pub const fn close_with_boundary(mut self, close: bool) -> Self {
        self.close_with_boundary = close;
        self
    }

    /// Splits outgoing stream writes into chunks of `chunk_bytes` (`1..=65536`).
    ///
    /// # Errors
    /// Returns an error if `chunk_bytes` is outside `1..=65536`.
    pub fn fragmented(mut self, chunk_bytes: usize) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (1..=65_536).contains(&chunk_bytes),
            "invalid event stream fragment size"
        );
        self.chunk_bytes = Some(chunk_bytes);
        Ok(self)
    }

    pub(crate) fn to_reply(&self) -> anyhow::Result<Reply> {
        let header_boundary = if self.quoted_boundary {
            format!("\"{}\"", self.boundary)
        } else {
            self.boundary.clone()
        };
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: multipart/x-mixed-replace; boundary={header_boundary}\r\nConnection: close\r\n\r\n"
        );
        let mut reply = Reply::raw(header.into_bytes());
        for item in &self.items {
            match item {
                StreamItem::Part(part) => {
                    reply = reply.then(part.delay, part.render_bytes(&self.boundary));
                }
                StreamItem::Raw { delay, bytes } => {
                    reply = reply.then(*delay, bytes.clone());
                }
            }
        }
        if self.close_with_boundary {
            reply = reply.then(
                Duration::ZERO,
                format!("--{}--\r\n", self.boundary).into_bytes(),
            );
        }
        if let Some(chunk_bytes) = self.chunk_bytes {
            reply = reply.fragmented(chunk_bytes)?;
        }
        if self.hold_open {
            reply = reply.hold_open();
        }
        Ok(reply)
    }
}

pub fn default_profile_script(profile: &DeviceProfile) -> EventScript {
    match profile.kind() {
        ProfileKind::Nvr => {
            let mut script = EventScript::new().hold_open(true);
            for ch in 0..profile.channels() {
                script = script.part(EventPart::video_motion(ch, true));
            }
            script
        }
        ProfileKind::Vto => EventScript::new()
            .part(EventPart::vto_invite(0))
            .part(EventPart::vto_access_control(0, true))
            .part(EventPart::vto_hangup(0))
            .hold_open(true),
        ProfileKind::IpcT54irZeS3 | ProfileKind::Ipc | ProfileKind::Ptz => {
            EventScript::new().hold_open(true)
        }
    }
}
