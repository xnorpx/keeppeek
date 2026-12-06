use super::{Query, boolean, nonzero, number, replacement, required};
use crate::error::Kind;
use crate::{Document, Error, Request};

/// Validated device identity with its full response retained.
#[derive(Clone, Debug)]
pub struct DeviceInfo {
    document: Document,
    model: String,
    name: Option<String>,
    serial: Option<String>,
    firmware: Option<String>,
    hardware_version: Option<String>,
    mac_address: Option<String>,
    manufacturer: Option<String>,
}

impl DeviceInfo {
    /// Creates the standard read-only device identity query.
    ///
    /// # Errors
    /// Returns request validation errors.
    pub fn query() -> Result<Query<Self>, Error> {
        Query::new("/ISAPI/System/deviceInfo", Self::parse)
    }
    fn parse(document: Document) -> Result<Self, Error> {
        let root = document.root("DeviceInfo")?;
        Ok(Self {
            model: required(root, "model")?,
            name: root.field("deviceName")?,
            serial: root.field("serialNumber")?,
            firmware: root.field("firmwareVersion")?,
            hardware_version: root.field("hardwareVersion")?,
            mac_address: root.field("macAddress")?,
            manufacturer: root.field("manufacturer")?,
            document,
        })
    }
    /// Returns the reported model without vendor inference.
    pub fn model(&self) -> &str {
        &self.model
    }
    /// Returns the configured device name.
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }
    /// Returns the reported serial number.
    pub fn serial(&self) -> Option<&str> {
        self.serial.as_deref()
    }
    /// Returns the reported firmware version.
    pub fn firmware(&self) -> Option<&str> {
        self.firmware.as_deref()
    }
    /// Returns the reported hardware version.
    pub fn hardware_version(&self) -> Option<&str> {
        self.hardware_version.as_deref()
    }
    /// Returns the reported MAC address.
    pub fn mac_address(&self) -> Option<&str> {
        self.mac_address.as_deref()
    }
    /// Returns the reported manufacturer name.
    pub fn manufacturer(&self) -> Option<&str> {
        self.manufacturer.as_deref()
    }
    /// Returns unknown identity extensions as well as the typed fields.
    pub const fn document(&self) -> &Document {
        &self.document
    }
}

/// A device clock's explicit synchronization mode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimeMode {
    /// The caller sets the clock explicitly.
    Manual,
    /// The device uses its configured NTP servers.
    Ntp,
}

/// A clock configuration retained for explicit read/modify/write operations.
#[derive(Clone, Debug)]
pub struct Time {
    document: Document,
    mode: TimeMode,
    local: Option<String>,
    zone: Option<String>,
}

impl Time {
    /// Creates the read-only clock query.
    ///
    /// # Errors
    /// Returns request validation errors.
    pub fn query() -> Result<Query<Self>, Error> {
        Query::new("/ISAPI/System/time", Self::parse)
    }
    fn parse(document: Document) -> Result<Self, Error> {
        let root = document.root("Time")?;
        let mode = match required(root, "timeMode")?.as_str() {
            "manual" => TimeMode::Manual,
            "NTP" | "ntp" => TimeMode::Ntp,
            _ => return Err(Error::new(Kind::Protocol)),
        };
        let local = root.field("localTime")?;
        if let Some(local) = &local {
            chrono::DateTime::parse_from_rfc3339(local).map_err(|_| Error::new(Kind::Protocol))?;
        }
        Ok(Self {
            mode,
            local,
            zone: root.field("timeZone")?,
            document,
        })
    }
    /// Returns the validated clock mode.
    pub const fn mode(&self) -> TimeMode {
        self.mode
    }
    /// Returns the device's original timestamp including its offset.
    pub fn local_time(&self) -> Option<&str> {
        self.local.as_deref()
    }
    /// Returns the camera's timezone syntax without translating it.
    pub fn zone(&self) -> Option<&str> {
        self.zone.as_deref()
    }
    /// Sets the clock explicitly without sending a request.
    ///
    /// # Errors
    /// Rejects timestamps that are not RFC 3339 or timezones over 128 bytes.
    pub fn set(&mut self, mode: TimeMode, local: &str, zone: &str) -> Result<(), Error> {
        chrono::DateTime::parse_from_rfc3339(local).map_err(|_| Error::new(Kind::InvalidInput))?;
        if zone.is_empty() || zone.len() > 128 || zone.chars().any(char::is_control) {
            return Err(Error::new(Kind::InvalidInput));
        }
        let mut document = self.document.clone();
        document.set(
            "Time",
            &["timeMode"],
            match mode {
                TimeMode::Manual => "manual",
                TimeMode::Ntp => "NTP",
            }
            .into(),
        )?;
        document.set("Time", &["localTime"], local.into())?;
        document.set("Time", &["timeZone"], zone.into())?;
        self.document = document;
        self.mode = mode;
        self.local = Some(local.to_owned());
        self.zone = Some(zone.to_owned());
        Ok(())
    }
    /// Builds an explicit replacement while preserving unknown clock fields.
    ///
    /// # Errors
    /// Rejects serialized bodies exceeding the request limit.
    pub fn update(&self) -> Result<Request, Error> {
        replacement(&self.document, "/ISAPI/System/time".to_owned())
    }
}

/// Active-cell summary decoded from an ISAPI Motion 2.0 detection grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionGrid {
    rows: u32,
    columns: u32,
    active_cells: u32,
    total_cells: u32,
}

impl MotionGrid {
    /// Returns the grid row count (`rowGranularity`).
    pub const fn rows(&self) -> u32 {
        self.rows
    }
    /// Returns the grid column count (`columnGranularity`).
    pub const fn columns(&self) -> u32 {
        self.columns
    }
    /// Returns the number of active detection cells across all rows.
    pub const fn active_cells(&self) -> u32 {
        self.active_cells
    }
    /// Returns total cells (`rows * columns`).
    pub const fn total_cells(&self) -> u32 {
        self.total_cells
    }
    /// Returns percentage of active detection cells in `[0.0, 100.0]`.
    pub fn coverage_percent(&self) -> f64 {
        if self.total_cells == 0 {
            return 0.0;
        }
        (f64::from(self.active_cells) / f64::from(self.total_cells)) * 100.0
    }
}

/// A motion configuration that preserves masks, schedules and vendor extensions.
#[derive(Clone, Debug)]
pub struct Motion {
    document: Document,
    enabled: bool,
    has_layout: bool,
    sensitivity_in_layout: bool,
    sensitivity: Option<u32>,
    target_types: Option<Vec<String>>,
    grid: Option<MotionGrid>,
}

impl Motion {
    /// Queries one video input channel's motion configuration.
    ///
    /// # Errors
    /// Rejects channel zero.
    pub fn query(channel: u32) -> Result<Query<Self>, Error> {
        Query::new(
            format!(
                "/ISAPI/System/Video/inputs/channels/{}/motionDetection",
                nonzero(channel)?
            ),
            Self::parse,
        )
    }
    fn parse(document: Document) -> Result<Self, Error> {
        let root = document.root("MotionDetection")?;
        let layout = root.child("MotionDetectionLayout")?;
        let layout_sensitivity = layout
            .map(|node| number(node, "sensitivityLevel"))
            .transpose()?
            .flatten();
        let top_sensitivity = number(root, "sensitivityLevel")?;
        let sensitivity_in_layout =
            layout_sensitivity.is_some() || (layout.is_some() && top_sensitivity.is_none());
        let sensitivity = layout_sensitivity.or(top_sensitivity);
        if sensitivity.is_some_and(|value| value > 100) {
            return Err(Error::new(Kind::Protocol));
        }
        let target_types = parse_motion_targets(layout)?;
        let grid = parse_motion_grid(root, layout)?;
        Ok(Self {
            enabled: boolean(root, "enabled")?,
            has_layout: layout.is_some(),
            sensitivity_in_layout,
            sensitivity,
            target_types,
            grid,
            document,
        })
    }
    /// Returns the enabled state read from the device.
    pub const fn enabled(&self) -> bool {
        self.enabled
    }
    /// Returns the sensitivity, if this model reports one.
    pub const fn sensitivity(&self) -> Option<u32> {
        self.sensitivity
    }
    /// Returns the Motion 2.0 target-type filter (`human`, `vehicle`), if present.
    pub fn target_types(&self) -> Option<&[String]> {
        self.target_types.as_deref()
    }
    /// Returns the decoded Motion 2.0 grid dimensions and active cell coverage.
    pub const fn grid(&self) -> Option<MotionGrid> {
        self.grid
    }
    /// Changes only the enabled state in the retained configuration.
    ///
    /// # Errors
    /// Rejects an invalid stored document.
    pub fn set_enabled(&mut self, enabled: bool) -> Result<(), Error> {
        self.document
            .set("MotionDetection", &["enabled"], enabled.into())?;
        self.enabled = enabled;
        Ok(())
    }
    /// Changes only sensitivity, preserving region masks and unknown fields.
    ///
    /// # Errors
    /// Rejects values above 100.
    pub fn set_sensitivity(&mut self, sensitivity: u32) -> Result<(), Error> {
        if sensitivity > 100 {
            return Err(Error::new(Kind::InvalidInput));
        }
        let path: &[&str] = if self.sensitivity_in_layout {
            &["MotionDetectionLayout", "sensitivityLevel"]
        } else {
            &["sensitivityLevel"]
        };
        self.document
            .set("MotionDetection", path, sensitivity.into())?;
        self.sensitivity = Some(sensitivity);
        Ok(())
    }
    /// Updates Motion 2.0 `targetType` filter tokens (or clears it with an empty slice).
    ///
    /// # Errors
    /// Rejects cameras without `MotionDetectionLayout` or invalid target names.
    pub fn set_target_types(&mut self, targets: &[&str]) -> Result<(), Error> {
        if !self.has_layout || targets.len() > 8 {
            return Err(Error::new(Kind::InvalidInput));
        }
        let mut normalized = Vec::with_capacity(targets.len());
        for raw in targets {
            if raw.is_empty()
                || raw.len() > 32
                || !raw.bytes().all(|byte| byte.is_ascii_lowercase())
            {
                return Err(Error::new(Kind::InvalidInput));
            }
            if !normalized.iter().any(|existing: &String| existing == raw) {
                normalized.push((*raw).to_owned());
            }
        }
        let joined = normalized.join(",");
        self.document.set(
            "MotionDetection",
            &["MotionDetectionLayout", "targetType"],
            joined.into(),
        )?;
        self.target_types = Some(normalized);
        Ok(())
    }
    /// Enables every cell across the Motion 2.0 detection grid.
    ///
    /// # Errors
    /// Rejects cameras without a parsed Motion 2.0 grid layout.
    pub fn set_full_grid(&mut self) -> Result<(), Error> {
        let Some(grid) = self.grid else {
            return Err(Error::new(Kind::InvalidInput));
        };
        if !self.has_layout || grid.rows == 0 || grid.columns == 0 {
            return Err(Error::new(Kind::InvalidInput));
        }
        let hex = encode_full_grid_hex(grid.rows, grid.columns);
        self.document.set(
            "MotionDetection",
            &["MotionDetectionLayout", "layout", "gridMap"],
            hex.into(),
        )?;
        self.grid = Some(MotionGrid {
            active_cells: grid.total_cells,
            ..grid
        });
        Ok(())
    }
    /// Builds an explicit replacement for the selected input channel.
    ///
    /// # Errors
    /// Rejects channel zero and oversized serialized bodies.
    pub fn update(&self, channel: u32) -> Result<Request, Error> {
        replacement(
            &self.document,
            Self::query(channel)?.request.resource().to_owned(),
        )
    }
    /// Returns the retained configuration, including masks and vendor fields.
    pub const fn document(&self) -> &Document {
        &self.document
    }
}

fn parse_motion_targets(
    layout: Option<crate::document::Node<'_>>,
) -> Result<Option<Vec<String>>, Error> {
    let Some(node) = layout else {
        return Ok(None);
    };
    let Some(raw) = node.field("targetType")? else {
        return Ok(None);
    };
    Ok(Some(
        raw.split(',')
            .map(str::trim)
            .filter(|token| !token.is_empty())
            .map(str::to_owned)
            .collect(),
    ))
}

fn parse_motion_grid(
    root: crate::document::Node<'_>,
    layout: Option<crate::document::Node<'_>>,
) -> Result<Option<MotionGrid>, Error> {
    let (Some(layout_node), Some(grid_node)) = (layout, root.child("Grid")?) else {
        return Ok(None);
    };
    let (Some(rows), Some(columns)) = (
        number(grid_node, "rowGranularity")?,
        number(grid_node, "columnGranularity")?,
    ) else {
        return Ok(None);
    };
    if !(1..=64).contains(&rows) || !(1..=64).contains(&columns) {
        return Err(Error::new(Kind::Protocol));
    }
    let Some(inner) = layout_node.child("layout")? else {
        return Ok(None);
    };
    let total_cells = rows * columns;
    let active_cells = match inner.field("gridMap")? {
        Some(raw) if !raw.trim().is_empty() => count_grid_active_cells(raw.trim(), rows, columns)?,
        _ => 0,
    };
    Ok(Some(MotionGrid {
        rows,
        columns,
        active_cells,
        total_cells,
    }))
}

fn count_grid_active_cells(hex: &str, rows: u32, columns: u32) -> Result<u32, Error> {
    let row_bytes = (columns as usize).div_ceil(8);
    let expected_hex_len = (rows as usize)
        .checked_mul(row_bytes)
        .and_then(|bytes| bytes.checked_mul(2))
        .ok_or_else(|| Error::new(Kind::Protocol))?;
    if hex.len() != expected_hex_len || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(Error::new(Kind::Protocol));
    }
    let rem = columns % 8;
    let tail_mask = if rem == 0 {
        0xffu8
    } else {
        0xffu8 << (8 - rem)
    };
    let mut active = 0u32;
    let bytes = hex.as_bytes();
    for row in 0..rows as usize {
        for col_byte in 0..row_bytes {
            let offset = (row * row_bytes + col_byte) * 2;
            let pair = std::str::from_utf8(&bytes[offset..offset + 2])
                .map_err(|_| Error::new(Kind::Protocol))?;
            let value = u8::from_str_radix(pair, 16).map_err(|_| Error::new(Kind::Protocol))?;
            let masked = if col_byte + 1 == row_bytes {
                value & tail_mask
            } else {
                value
            };
            active += masked.count_ones();
        }
    }
    Ok(active)
}

fn encode_full_grid_hex(rows: u32, columns: u32) -> String {
    let full_bytes = (columns / 8) as usize;
    let rem = columns % 8;
    let mut row_hex = "ff".repeat(full_bytes);
    if rem != 0 {
        use std::fmt::Write;
        let _ = write!(row_hex, "{:02x}", 0xffu8 << (8 - rem));
    }
    row_hex.repeat(rows as usize)
}

/// A streaming channel with retained encoder and transport extensions.
#[derive(Clone, Debug)]
pub struct Stream {
    document: Document,
    id: u32,
}

impl Stream {
    /// Lists streaming channels while rejecting duplicate device IDs.
    ///
    /// # Errors
    /// Rejects invalid responses or lists over 512 channels.
    pub fn list() -> Result<Query<Vec<Self>>, Error> {
        Query::new("/ISAPI/Streaming/channels", |document| {
            let nodes = document
                .root("StreamingChannelList")?
                .children("StreamingChannel");
            if nodes.len() > 512 {
                return Err(Error::new(Kind::Limit));
            }
            let mut ids = std::collections::BTreeSet::new();
            nodes
                .into_iter()
                .map(|node| {
                    let stream = Self::parse(node.document())?;
                    if !ids.insert(stream.id) {
                        return Err(Error::new(Kind::Protocol));
                    }
                    Ok(stream)
                })
                .collect()
        })
    }
    /// Queries a stream ID such as 101 (main) or 102 (sub).
    ///
    /// # Errors
    /// Rejects stream zero.
    pub fn query(stream: u32) -> Result<Query<Self>, Error> {
        Query::new(
            format!("/ISAPI/Streaming/channels/{}", nonzero(stream)?),
            Self::parse,
        )
    }
    fn parse(document: Document) -> Result<Self, Error> {
        let root = document.root("StreamingChannel")?;
        let id = number(root, "id")?
            .filter(|id| *id > 0)
            .ok_or_else(|| Error::new(Kind::Protocol))?;
        Ok(Self { id, document })
    }
    /// Returns the stream's explicit device ID.
    pub const fn id(&self) -> u32 {
        self.id
    }
    /// Returns the retained channel configuration.
    pub const fn document(&self) -> &Document {
        &self.document
    }
    /// Returns the reported GOP length in frames (`Video/GovLength`), if present.
    ///
    /// # Errors
    /// Rejects non-numeric `GovLength` elements.
    pub fn gov_length(&self) -> Result<Option<u32>, Error> {
        let Some(video) = self.document.root("StreamingChannel")?.child("Video")? else {
            return Ok(None);
        };
        number(video, "GovLength")
    }
    /// Returns the reported keyframe interval in milliseconds (`Video/keyFrameInterval`), if present.
    ///
    /// # Errors
    /// Rejects non-numeric `keyFrameInterval` elements.
    pub fn key_frame_interval_ms(&self) -> Result<Option<u32>, Error> {
        let Some(video) = self.document.root("StreamingChannel")?.child("Video")? else {
            return Ok(None);
        };
        number(video, "keyFrameInterval")
    }
    /// Returns the configured maximum frame rate in hundredths of a frame per second, if present.
    ///
    /// # Errors
    /// Rejects non-numeric `maxFrameRate` elements.
    pub fn frame_rate_hundredths(&self) -> Result<Option<u32>, Error> {
        let Some(video) = self.document.root("StreamingChannel")?.child("Video")? else {
            return Ok(None);
        };
        number(video, "maxFrameRate")
    }
    /// Sets validated encoder dimensions, bitrate and frame rate while preserving extensions.
    ///
    /// # Errors
    /// Rejects dimensions outside 1..8192, bitrate outside 1..100000 Kbps and frame rates outside 1..12000 hundredths of a frame per second.
    pub fn set_video(
        &mut self,
        width: u32,
        height: u32,
        bitrate_kbps: u32,
        frame_rate_hundredths: u32,
    ) -> Result<(), Error> {
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || !(1..=100_000).contains(&bitrate_kbps)
            || !(1..=12_000).contains(&frame_rate_hundredths)
        {
            return Err(Error::new(Kind::InvalidInput));
        }
        let existing_gov = self.gov_length()?;
        let has_key_frame_interval = self.key_frame_interval_ms()?.is_some();
        let mut document = self.document.clone();
        for (name, value) in [
            ("videoResolutionWidth", width),
            ("videoResolutionHeight", height),
            ("constantBitRate", bitrate_kbps),
            ("maxFrameRate", frame_rate_hundredths),
        ] {
            document.set("StreamingChannel", &["Video", name], value.into())?;
        }
        if has_key_frame_interval && let Some(gov_length) = existing_gov.filter(|gov| *gov > 0) {
            let interval_ms = key_frame_interval_for_gov(gov_length, frame_rate_hundredths);
            document.set(
                "StreamingChannel",
                &["Video", "keyFrameInterval"],
                interval_ms.into(),
            )?;
        }
        self.document = document;
        Ok(())
    }
    /// Sets the validated GOP length in frames (`Video/GovLength`) while preserving extensions.
    ///
    /// When `Video/keyFrameInterval` and a non-zero `Video/maxFrameRate` already exist in the
    /// retained document, `keyFrameInterval` (in milliseconds) is updated consistently.
    ///
    /// # Errors
    /// Rejects GOP lengths outside 1..=1000.
    pub fn set_gov_length(&mut self, gov_length: u32) -> Result<(), Error> {
        if !(1..=1000).contains(&gov_length) {
            return Err(Error::new(Kind::InvalidInput));
        }
        let has_key_frame_interval = self.key_frame_interval_ms()?.is_some();
        let fps_hundredths = self.frame_rate_hundredths()?;
        let mut document = self.document.clone();
        document.set(
            "StreamingChannel",
            &["Video", "GovLength"],
            gov_length.into(),
        )?;
        if has_key_frame_interval && let Some(fps) = fps_hundredths.filter(|value| *value > 0) {
            let interval_ms = key_frame_interval_for_gov(gov_length, fps);
            document.set(
                "StreamingChannel",
                &["Video", "keyFrameInterval"],
                interval_ms.into(),
            )?;
        }
        self.document = document;
        Ok(())
    }
    /// Replaces this stream explicitly, with no network retry policy.
    ///
    /// # Errors
    /// Rejects serialized bodies above the request limit.
    pub fn update(&self) -> Result<Request, Error> {
        replacement(
            &self.document,
            Self::query(self.id)?.request.resource().to_owned(),
        )
    }
}

fn key_frame_interval_for_gov(gov_length: u32, frame_rate_hundredths: u32) -> u32 {
    let ms = (u64::from(gov_length) * 100_000) / u64::from(frame_rate_hundredths.max(1));
    u32::try_from(ms.clamp(1, u64::from(u32::MAX))).unwrap_or(u32::MAX)
}
