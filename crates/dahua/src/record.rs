//! Line-oriented Dahua CGI `key=value` parser and typed configuration decoders.

use std::collections::BTreeMap;

use crate::RESPONSE_SIZE_BYTES_MAX;
use crate::channel::Channel;
use crate::error::{Error, Kind};

const RECORD_LINES_MAX: usize = 8192;
const RECORD_KEY_BYTES_MAX: usize = 512;
const RECORD_SCALAR_BYTES_MAX: usize = 4096;

/// Parsed line-oriented `key=value` response from Dahua CGI endpoints.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Record {
    entries: BTreeMap<String, String>,
}

impl Record {
    /// Parses a Dahua `key=value` body and classifies HTTP-200 error bodies.
    ///
    /// Supports both `\r\n` and `\n` line endings, splits at the first `=` only,
    /// preserves indexed keys verbatim, and rejects conflicting duplicate keys.
    ///
    /// # Errors
    /// Returns [`Kind::ResponseTooLarge`], [`Kind::Protocol`], or a classified
    /// device error when the body starts with a Dahua `Error` block.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > RESPONSE_SIZE_BYTES_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::new(Kind::Protocol))?;
        if let Some(error) = classify_error_body(text) {
            return Err(error);
        }
        let mut entries = BTreeMap::new();
        let mut line_count = 0usize;
        for raw_line in text.split('\n') {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.trim().is_empty() {
                continue;
            }
            line_count += 1;
            if line_count > RECORD_LINES_MAX {
                return Err(Error::new(Kind::ResponseTooLarge));
            }
            let (raw_key, value) = line
                .split_once('=')
                .ok_or_else(|| Error::new(Kind::Protocol))?;
            let key = raw_key.trim();
            validate_key_and_value(key, value)?;
            if let Some(existing) = entries.get(key) {
                if existing != value {
                    return Err(Error::new(Kind::Protocol));
                }
            } else {
                entries.insert(key.to_owned(), value.to_owned());
            }
        }
        Ok(Self { entries })
    }

    /// Validates an action response body that succeeds with `OK` or fails with `Error`.
    ///
    /// # Errors
    /// Returns a classified device error or [`Kind::Protocol`] for unexpected text.
    pub fn ensure_ok(bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() > RESPONSE_SIZE_BYTES_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| Error::new(Kind::Protocol))?;
        if let Some(error) = classify_error_body(text) {
            return Err(error);
        }
        let first = text.lines().map(str::trim).find(|line| !line.is_empty());
        match first {
            None => Ok(()),
            Some(line) if line.eq_ignore_ascii_case("OK") => Ok(()),
            Some(_) => Err(Error::new(Kind::Protocol)),
        }
    }

    /// Returns the raw scalar value for `key` if present.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    /// Iterates over `(key, value)` pairs in sorted key order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    /// Returns the number of distinct keys in the record.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Reports whether the record contains zero entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

fn validate_key_and_value(key: &str, value: &str) -> Result<(), Error> {
    if key.is_empty() || key.bytes().any(|byte| byte.is_ascii_control()) {
        return Err(Error::new(Kind::Protocol));
    }
    if key.len() > RECORD_KEY_BYTES_MAX || value.len() > RECORD_SCALAR_BYTES_MAX {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    if value
        .bytes()
        .any(|byte| byte.is_ascii_control() && byte != b'\t')
    {
        return Err(Error::new(Kind::Protocol));
    }
    Ok(())
}

pub(crate) fn classify_error_body(text: &str) -> Option<Error> {
    let mut non_empty = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = non_empty.next()?;
    let detail_inline = if first == "Error" {
        None
    } else {
        let rest = first.strip_prefix("Error:")?;
        Some(rest.trim())
    };
    let mut detail = detail_inline.unwrap_or_default().to_ascii_lowercase();
    for line in non_empty {
        if !detail.is_empty() {
            detail.push(' ');
        }
        detail.push_str(&line.to_ascii_lowercase());
    }
    let kind = if contains_any(
        &detail,
        &[
            "bad request",
            "invalid argument",
            "illegal parameter",
            "invalid param",
            "parameter error",
        ],
    ) {
        Kind::InvalidInput
    } else if contains_any(
        &detail,
        &[
            "not support",
            "unsupported",
            "not implement",
            "no such",
            "interface not exist",
            "method not found",
        ],
    ) {
        Kind::Unsupported
    } else if contains_any(
        &detail,
        &["authority", "unauthorized", "permission", "denied"],
    ) {
        Kind::Authentication
    } else if detail.contains("not found") {
        Kind::NotFound
    } else if contains_any(&detail, &["rate limit", "too many", "busy", "locked"]) {
        Kind::RateLimited
    } else {
        Kind::DeviceError
    };
    Some(Error::new(kind))
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Device identification and firmware versions from `magicBox.cgi`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SystemInfo {
    /// Device model or type string (`deviceType`).
    pub device_type: Option<String>,
    /// Device serial number (`serialNumber`).
    pub serial_number: Option<String>,
    /// Hardware revision string (`hardwareVersion`).
    pub hardware_version: Option<String>,
    /// Firmware software version (`softwareVersion` or `version`).
    pub software_version: Option<String>,
    /// Firmware build date extracted from `buildDate` or `version=...,build:...`.
    pub build_date: Option<String>,
    /// Processor identifier (`processor`).
    pub processor: Option<String>,
    /// Update serial / platform family (`updateSerial`).
    pub update_serial: Option<String>,
    /// Reported manufacturer or vendor name if present.
    pub manufacturer: Option<String>,
    /// Whether the device reports `appAutoStart`.
    pub app_auto_start: Option<bool>,
}

impl SystemInfo {
    /// Decodes `SystemInfo` from a `getSystemInfo` (and/or `getSoftwareVersion`) record.
    ///
    /// # Errors
    /// Rejects records containing no recognized system-info fields or invalid booleans.
    pub fn from_record(record: &Record) -> Result<Self, Error> {
        let mut info = Self::default();
        let mut recognized = false;
        for (key, value) in record.iter() {
            let normalized = key.rsplit('.').next().unwrap_or(key);
            if normalized.eq_ignore_ascii_case("deviceType") {
                info.device_type = non_empty(value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("serialNumber") {
                info.serial_number = non_empty(value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("hardwareVersion") {
                info.hardware_version = non_empty(value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("softwareVersion")
                || normalized.eq_ignore_ascii_case("version")
            {
                apply_version_field(&mut info, value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("buildDate") {
                info.build_date = non_empty(value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("processor") {
                info.processor = non_empty(value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("updateSerial") {
                info.update_serial = non_empty(value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("manufacturer")
                || normalized.eq_ignore_ascii_case("vendor")
            {
                info.manufacturer = non_empty(value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("appAutoStart") {
                info.app_auto_start = Some(parse_bool(value)?);
                recognized = true;
            }
        }
        if !recognized {
            return Err(Error::new(Kind::Protocol));
        }
        Ok(info)
    }

    /// Merges fields from a `magicBox.cgi?action=getSoftwareVersion` record.
    ///
    /// # Errors
    /// Rejects records without a version or build-date field.
    pub fn merge_software_version(&mut self, record: &Record) -> Result<(), Error> {
        let mut recognized = false;
        for (key, value) in record.iter() {
            let normalized = key.rsplit('.').next().unwrap_or(key);
            if normalized.eq_ignore_ascii_case("version")
                || normalized.eq_ignore_ascii_case("softwareVersion")
            {
                apply_version_field(self, value);
                recognized = true;
            } else if normalized.eq_ignore_ascii_case("buildDate") {
                self.build_date = non_empty(value);
                recognized = true;
            }
        }
        if !recognized {
            return Err(Error::new(Kind::Protocol));
        }
        Ok(())
    }
}

fn apply_version_field(info: &mut SystemInfo, value: &str) {
    if let Some((ver, build)) = value.split_once(",build:") {
        info.software_version = non_empty(ver.trim());
        if info.build_date.is_none() {
            info.build_date = non_empty(build.trim());
        }
    } else {
        info.software_version = non_empty(value.trim());
    }
}

/// Video stream encoding parameters for a single stream profile.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VideoFormat {
    /// Whether video encoding is enabled for this profile.
    pub enabled: Option<bool>,
    /// Video codec name (e.g. `H.264`, `H.265`).
    pub compression: Option<String>,
    /// Encoded frame width in pixels.
    pub width: Option<u32>,
    /// Encoded frame height in pixels.
    pub height: Option<u32>,
    /// Target frame rate in frames per second.
    pub fps: Option<u32>,
    /// Target bitrate in kbps.
    pub bitrate_kbps: Option<u32>,
    /// Keyframe interval in frames.
    pub gop: Option<u32>,
}

/// Audio stream encoding parameters for a single stream profile.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AudioStreamFormat {
    /// Whether audio encoding is enabled for this profile.
    pub enabled: Option<bool>,
    /// Audio codec name (e.g. `G.711A`, `G.711Mu`, `AAC`).
    pub compression: Option<String>,
    /// Audio sample rate in Hz.
    pub sample_rate_hz: Option<u32>,
    /// Audio bitrate in kbps.
    pub bitrate_kbps: Option<u32>,
}

/// Combined video and audio settings for one main or extra stream profile.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct StreamFormat {
    /// Video settings.
    pub video: VideoFormat,
    /// Audio settings.
    pub audio: AudioStreamFormat,
}

/// Per-channel main and extra stream encoding configuration.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChannelEncodeConfig {
    /// One-based channel identifier.
    pub channel: Channel,
    /// Main stream profiles keyed by 0-based profile index.
    pub main_formats: BTreeMap<u32, StreamFormat>,
    /// Extra (sub) stream profiles keyed by 0-based profile index.
    pub extra_formats: BTreeMap<u32, StreamFormat>,
}

impl ChannelEncodeConfig {
    /// Returns the primary main stream profile (`MainFormat[0]`).
    pub fn main(&self) -> Option<&StreamFormat> {
        self.main_formats.get(&0)
    }

    /// Returns the primary extra/substream profile (`ExtraFormat[0]`).
    pub fn sub(&self) -> Option<&StreamFormat> {
        self.extra_formats.get(&0)
    }
}

/// Decoded `configManager.cgi?action=getConfig&name=Encode` response.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EncodeConfig {
    /// Channel encoding entries sorted by channel number.
    pub channels: Vec<ChannelEncodeConfig>,
}

impl EncodeConfig {
    /// Decodes per-channel main and extra stream configurations from a [`Record`].
    ///
    /// # Errors
    /// Rejects malformed channel/profile indices, conflicting dimensions, or invalid numbers.
    pub fn from_record(record: &Record) -> Result<Self, Error> {
        let mut by_channel: BTreeMap<Channel, ChannelEncodeConfig> = BTreeMap::new();
        for (key, value) in record.iter() {
            let trimmed = key.strip_prefix("table.").unwrap_or(key);
            let Some(rest) = trimmed.strip_prefix("Encode[") else {
                continue;
            };
            let (ch_idx, rest) = parse_bracket_index(rest)?;
            let channel = Channel::from_zero_based(ch_idx)?;
            let Some(rest) = rest.strip_prefix('.') else {
                continue;
            };
            let (is_main, profile_idx, field) =
                if let Some(after) = rest.strip_prefix("MainFormat[") {
                    let (idx, after) = parse_bracket_index(after)?;
                    (true, idx, after.strip_prefix('.').unwrap_or(after))
                } else if let Some(after) = rest.strip_prefix("ExtraFormat[") {
                    let (idx, after) = parse_bracket_index(after)?;
                    (false, idx, after.strip_prefix('.').unwrap_or(after))
                } else {
                    continue;
                };
            let entry = by_channel
                .entry(channel)
                .or_insert_with(|| ChannelEncodeConfig {
                    channel,
                    main_formats: BTreeMap::new(),
                    extra_formats: BTreeMap::new(),
                });
            let map = if is_main {
                &mut entry.main_formats
            } else {
                &mut entry.extra_formats
            };
            let stream = map.entry(profile_idx).or_default();
            apply_encode_field(stream, field, value)?;
        }
        if by_channel.is_empty() {
            return Err(Error::new(Kind::Protocol));
        }
        Ok(Self {
            channels: by_channel.into_values().collect(),
        })
    }

    /// Returns the encoding configuration for `channel` if present.
    pub fn channel(&self, channel: Channel) -> Option<&ChannelEncodeConfig> {
        self.channels.iter().find(|entry| entry.channel == channel)
    }
}

fn apply_encode_field(stream: &mut StreamFormat, field: &str, value: &str) -> Result<(), Error> {
    if field.eq_ignore_ascii_case("VideoEnable") {
        stream.video.enabled = Some(parse_bool(value)?);
    } else if field.eq_ignore_ascii_case("Video.Compression") {
        stream.video.compression = non_empty(value);
    } else if field.eq_ignore_ascii_case("Video.Width") {
        let width = parse_u32(value)?;
        if stream.video.width.is_some_and(|prev| prev != width) {
            return Err(Error::new(Kind::Protocol));
        }
        stream.video.width = Some(width);
    } else if field.eq_ignore_ascii_case("Video.Height") {
        let height = parse_u32(value)?;
        if stream.video.height.is_some_and(|prev| prev != height) {
            return Err(Error::new(Kind::Protocol));
        }
        stream.video.height = Some(height);
    } else if field.eq_ignore_ascii_case("Video.Resolution") {
        let (width, height) = parse_resolution(value)?;
        if stream.video.width.is_some_and(|prev| prev != width)
            || stream.video.height.is_some_and(|prev| prev != height)
        {
            return Err(Error::new(Kind::Protocol));
        }
        stream.video.width = Some(width);
        stream.video.height = Some(height);
    } else if field.eq_ignore_ascii_case("Video.FPS") {
        stream.video.fps = Some(parse_u32(value)?);
    } else if field.eq_ignore_ascii_case("Video.BitRate")
        || field.eq_ignore_ascii_case("Video.Bitrate")
    {
        stream.video.bitrate_kbps = Some(parse_u32(value)?);
    } else if field.eq_ignore_ascii_case("Video.GOP") {
        stream.video.gop = Some(parse_u32(value)?);
    } else if field.eq_ignore_ascii_case("AudioEnable") {
        stream.audio.enabled = Some(parse_bool(value)?);
    } else if field.eq_ignore_ascii_case("Audio.Compression") {
        stream.audio.compression = non_empty(value);
    } else if field.eq_ignore_ascii_case("Audio.Frequency")
        || field.eq_ignore_ascii_case("Audio.SampleRate")
    {
        stream.audio.sample_rate_hz = Some(parse_u32(value)?);
    } else if field.eq_ignore_ascii_case("Audio.Bitrate")
        || field.eq_ignore_ascii_case("Audio.BitRate")
    {
        stream.audio.bitrate_kbps = Some(parse_u32(value)?);
    }
    Ok(())
}

/// Per-channel encoder capabilities reported by `encode.cgi?action=getConfigCaps`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChannelEncodeCaps {
    /// One-based channel identifier.
    pub channel: Channel,
    /// Supported video codec names.
    pub video_compressions: Vec<String>,
    /// Supported `(width, height)` video resolutions.
    pub resolutions: Vec<(u32, u32)>,
    /// Maximum supported video FPS if advertised.
    pub fps_max: Option<u32>,
    /// Supported audio codec names.
    pub audio_compressions: Vec<String>,
    /// Supported audio sample rates in Hz.
    pub audio_sample_rates_hz: Vec<u32>,
}

/// Decoded `encode.cgi?action=getConfigCaps` capabilities.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EncodeCaps {
    /// Channel capability entries.
    pub channels: Vec<ChannelEncodeCaps>,
}

impl EncodeCaps {
    /// Decodes encoder capabilities from an `encode.cgi?action=getConfigCaps` record.
    ///
    /// # Errors
    /// Rejects malformed indices, invalid resolutions, or records with no capability keys.
    pub fn from_record(record: &Record) -> Result<Self, Error> {
        let mut by_channel: BTreeMap<Channel, ChannelEncodeCaps> = BTreeMap::new();
        for (key, value) in record.iter() {
            let trimmed = key.strip_prefix("table.").unwrap_or(key);
            let (channel, rest) = if let Some(after) = trimmed.strip_prefix("caps[") {
                let (idx, after) = parse_bracket_index(after)?;
                (
                    Channel::from_zero_based(idx)?,
                    after.strip_prefix('.').unwrap_or(after),
                )
            } else if let Some(after) = trimmed.strip_prefix("EncodeCaps[") {
                let (idx, after) = parse_bracket_index(after)?;
                (
                    Channel::from_zero_based(idx)?,
                    after.strip_prefix('.').unwrap_or(after),
                )
            } else if let Some(after) = trimmed.strip_prefix("caps.") {
                (Channel::new(1)?, after)
            } else {
                continue;
            };
            let entry = by_channel
                .entry(channel)
                .or_insert_with(|| ChannelEncodeCaps {
                    channel,
                    video_compressions: Vec::new(),
                    resolutions: Vec::new(),
                    fps_max: None,
                    audio_compressions: Vec::new(),
                    audio_sample_rates_hz: Vec::new(),
                });
            apply_caps_field(entry, rest, value)?;
        }
        if by_channel.is_empty() {
            return Err(Error::new(Kind::Protocol));
        }
        Ok(Self {
            channels: by_channel.into_values().collect(),
        })
    }

    /// Returns capabilities for `channel` if present.
    pub fn channel(&self, channel: Channel) -> Option<&ChannelEncodeCaps> {
        self.channels.iter().find(|entry| entry.channel == channel)
    }
}

fn strip_caps_format_and_index(rest: &str) -> &str {
    let without_format = ["MainFormat[", "ExtraFormat["]
        .into_iter()
        .find_map(|prefix| {
            let after = rest.strip_prefix(prefix)?;
            let (_, tail) = parse_bracket_index(after).ok()?;
            Some(tail.strip_prefix('.').unwrap_or(tail))
        })
        .unwrap_or(rest);
    strip_trailing_bracket_index(without_format)
}

fn strip_trailing_bracket_index(field: &str) -> &str {
    let Some(open) = field.rfind('[') else {
        return field;
    };
    let Some(suffix) = field.strip_suffix(']') else {
        return field;
    };
    let index = &suffix[open + 1..];
    if !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()) {
        &field[..open]
    } else {
        field
    }
}

fn apply_caps_field(entry: &mut ChannelEncodeCaps, rest: &str, value: &str) -> Result<(), Error> {
    let field = strip_caps_format_and_index(rest);
    if field.eq_ignore_ascii_case("Video.CompressionTypes") {
        push_unique_strings(&mut entry.video_compressions, value);
    } else if field.eq_ignore_ascii_case("Video.ResolutionTypes") {
        for item in value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            let resolution = parse_resolution(item)?;
            if !entry.resolutions.contains(&resolution) {
                entry.resolutions.push(resolution);
            }
        }
    } else if field.eq_ignore_ascii_case("Video.FPSMax") {
        let fps = parse_u32(value)?;
        entry.fps_max = Some(entry.fps_max.map_or(fps, |prev| prev.max(fps)));
    } else if field.eq_ignore_ascii_case("Audio.CompressionTypes") {
        push_unique_strings(&mut entry.audio_compressions, value);
    } else if field.eq_ignore_ascii_case("Audio.Frequency")
        || field.eq_ignore_ascii_case("Audio.SampleRate")
    {
        for item in value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            let rate = parse_u32(item)?;
            if !entry.audio_sample_rates_hz.contains(&rate) {
                entry.audio_sample_rates_hz.push(rate);
            }
        }
    }
    Ok(())
}

/// Advertised audio output format entry from `devAudioOutput.cgi?action=getCollect`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AudioFormat {
    /// Codec label reported by the device (e.g. `G.711A`, `G.711Mu`).
    pub codec: String,
    /// Optional sample rate in Hz.
    pub sample_rate_hz: Option<u32>,
    /// Optional sample bit depth.
    pub bits_per_sample: Option<u32>,
}

/// Speaker / talkback capability summary decoded from `devAudioOutput.cgi?action=getCollect`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AudioOutputCaps {
    /// `true` only when the response positively indicates audio output support.
    pub supported: bool,
    /// Number of advertised audio output channels if reported.
    pub channel_count: Option<u32>,
    /// Explicitly advertised audio output formats.
    pub formats: Vec<AudioFormat>,
    /// Explicitly advertised sample rates in Hz.
    pub sample_rates_hz: Vec<u32>,
}

#[derive(Default)]
struct AudioOutputParseState {
    caps: AudioOutputCaps,
    top_support: Option<bool>,
    channels_zero: bool,
    entry_support_seen: bool,
    entry_support_any: bool,
    per_entry: BTreeMap<u32, AudioFormat>,
    recognized: bool,
}

fn apply_audio_output_entry(
    state: &mut AudioOutputParseState,
    idx: u32,
    field: &str,
    value: &str,
) -> Result<(), Error> {
    let fmt_entry = state.per_entry.entry(idx).or_default();
    if field.eq_ignore_ascii_case("Support") || field.eq_ignore_ascii_case("Enable") {
        let flag = parse_bool(value)?;
        state.entry_support_seen = true;
        state.entry_support_any |= flag;
        state.recognized = true;
    } else if field.eq_ignore_ascii_case("Compression") || field.eq_ignore_ascii_case("EncodeType")
    {
        if let Some(codec) = non_empty(value) {
            fmt_entry.codec = codec;
        }
        state.recognized = true;
    } else if field.eq_ignore_ascii_case("Frequency") || field.eq_ignore_ascii_case("SampleRate") {
        let rate = parse_u32(value)?;
        fmt_entry.sample_rate_hz = Some(rate);
        push_unique_u32(&mut state.caps.sample_rates_hz, rate);
        state.recognized = true;
    } else if field.eq_ignore_ascii_case("Depth") || field.eq_ignore_ascii_case("BitsPerSample") {
        fmt_entry.bits_per_sample = Some(parse_u32(value)?);
        state.recognized = true;
    }
    Ok(())
}

fn apply_audio_output_top_level(
    state: &mut AudioOutputParseState,
    key: &str,
    value: &str,
) -> Result<(), Error> {
    if key.eq_ignore_ascii_case("collect")
        || key.eq_ignore_ascii_case("result")
        || key.eq_ignore_ascii_case("support")
    {
        let flag = parse_support_flag(value)?;
        state.top_support = Some(state.top_support.unwrap_or(true) && flag);
        if key.eq_ignore_ascii_case("collect")
            && let Ok(count) = value.trim().parse::<u32>()
            && count > 0
        {
            state.caps.channel_count = Some(count);
        }
        state.recognized = true;
    } else if key.eq_ignore_ascii_case("channels") {
        let count = parse_u32(value)?;
        state.caps.channel_count = Some(count);
        if count == 0 {
            state.channels_zero = true;
        }
        state.recognized = true;
    } else if key.eq_ignore_ascii_case("formats") {
        for item in value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            state.caps.formats.push(AudioFormat {
                codec: item.to_owned(),
                sample_rate_hz: None,
                bits_per_sample: None,
            });
        }
        state.recognized = true;
    } else if key.eq_ignore_ascii_case("sampleRates") {
        for item in value
            .split(',')
            .map(str::trim)
            .filter(|item| !item.is_empty())
        {
            push_unique_u32(&mut state.caps.sample_rates_hz, parse_u32(item)?);
        }
        state.recognized = true;
    }
    Ok(())
}

impl AudioOutputCaps {
    /// Decodes audio output capabilities from a `devAudioOutput.cgi?action=getCollect` record.
    ///
    /// Never infers support without positive evidence. Explicit `collect=0`, `channels=0`, or
    /// all-false `Support=false` entries yield `supported = false`.
    ///
    /// # Errors
    /// Rejects malformed numeric/boolean fields or empty records with no recognized fields.
    pub fn from_record(record: &Record) -> Result<Self, Error> {
        let mut state = AudioOutputParseState::default();
        for (key, value) in record.iter() {
            let trimmed = key.strip_prefix("table.").unwrap_or(key);
            if let Some(after) = trimmed
                .strip_prefix("AudioOutput[")
                .or_else(|| trimmed.strip_prefix("AudioFormat["))
            {
                let (idx, field) = parse_bracket_index(after)?;
                let field = field.strip_prefix('.').unwrap_or(field);
                apply_audio_output_entry(&mut state, idx, field, value)?;
            } else {
                apply_audio_output_top_level(&mut state, trimmed, value)?;
            }
        }
        if !state.recognized {
            return Err(Error::new(Kind::Protocol));
        }
        for (_, entry) in state.per_entry {
            if !entry.codec.is_empty() || entry.sample_rate_hz.is_some() {
                state.caps.formats.push(entry);
            }
        }
        state.caps.supported = !state.channels_zero
            && state.top_support != Some(false)
            && if state.entry_support_seen {
                state.entry_support_any
            } else {
                state.top_support.unwrap_or(false)
            };
        Ok(state.caps)
    }
}

/// Per-channel motion detection settings from `configManager.cgi?action=getConfig&name=MotionDetect`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChannelMotionDetect {
    /// One-based channel identifier.
    pub channel: Channel,
    /// Whether motion detection is enabled on this channel.
    pub enabled: bool,
    /// Reported sensitivity value if present.
    pub sensitivity: Option<u32>,
}

/// Decoded motion detection configuration across all reported channels.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MotionDetectConfig {
    /// Per-channel motion detection settings.
    pub channels: Vec<ChannelMotionDetect>,
}

impl MotionDetectConfig {
    /// Decodes motion detection configuration from a [`Record`].
    ///
    /// # Errors
    /// Rejects malformed indices, missing `Enable` fields, or invalid booleans/integers.
    pub fn from_record(record: &Record) -> Result<Self, Error> {
        let mut enabled_map: BTreeMap<Channel, bool> = BTreeMap::new();
        let mut sensitivity_map: BTreeMap<Channel, u32> = BTreeMap::new();
        for (key, value) in record.iter() {
            let trimmed = key.strip_prefix("table.").unwrap_or(key);
            let Some(rest) = trimmed.strip_prefix("MotionDetect[") else {
                continue;
            };
            let (idx, field) = parse_bracket_index(rest)?;
            let channel = Channel::from_zero_based(idx)?;
            let field = field.strip_prefix('.').unwrap_or(field);
            if field.eq_ignore_ascii_case("Enable") {
                enabled_map.insert(channel, parse_bool(value)?);
            } else if field.eq_ignore_ascii_case("Sensitivity")
                || field.eq_ignore_ascii_case("Sensitive")
            {
                sensitivity_map.insert(channel, parse_u32(value)?);
            } else if let Some(window_rest) = field.strip_prefix("MotionDetectWindow[") {
                let (window_idx, window_field) = parse_bracket_index(window_rest)?;
                let window_field = window_field.strip_prefix('.').unwrap_or(window_field);
                if (window_field.eq_ignore_ascii_case("Sensitive")
                    || window_field.eq_ignore_ascii_case("Sensitivity"))
                    && (window_idx == 0 || !sensitivity_map.contains_key(&channel))
                {
                    sensitivity_map.insert(channel, parse_u32(value)?);
                }
            }
        }
        if enabled_map.is_empty() {
            return Err(Error::new(Kind::Protocol));
        }
        let channels = enabled_map
            .into_iter()
            .map(|(channel, enabled)| ChannelMotionDetect {
                channel,
                enabled,
                sensitivity: sensitivity_map.get(&channel).copied(),
            })
            .collect();
        Ok(Self { channels })
    }

    /// Returns motion detection settings for `channel` if present.
    pub fn channel(&self, channel: Channel) -> Option<&ChannelMotionDetect> {
        self.channels.iter().find(|entry| entry.channel == channel)
    }
}

/// Stored PTZ preset reported by `ptz.cgi?action=getPresets`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PtzPreset {
    /// Positive preset number used with `GotoPreset`.
    pub index: u32,
    /// Preset display name.
    pub name: String,
}

impl PtzPreset {
    /// Decodes all presets from a `ptz.cgi?action=getPresets` record.
    ///
    /// # Errors
    /// Rejects malformed indices, zero preset IDs, or records with no preset keys.
    pub fn list_from_record(record: &Record) -> Result<Vec<Self>, Error> {
        let mut by_slot: BTreeMap<u32, (Option<u32>, String)> = BTreeMap::new();
        for (key, value) in record.iter() {
            let trimmed = key.strip_prefix("table.").unwrap_or(key);
            let Some(rest) = trimmed
                .strip_prefix("presets[")
                .or_else(|| trimmed.strip_prefix("PtzPreset["))
            else {
                continue;
            };
            let (slot, field) = parse_bracket_index(rest)?;
            let field = field.strip_prefix('.').unwrap_or(field);
            let entry = by_slot.entry(slot).or_insert_with(|| (None, String::new()));
            if field.eq_ignore_ascii_case("Index") {
                let index = parse_u32(value)?;
                if index == 0 {
                    return Err(Error::new(Kind::Protocol));
                }
                entry.0 = Some(index);
            } else if field.eq_ignore_ascii_case("Name") {
                entry.1 = value.to_owned();
            }
        }
        if by_slot.is_empty() {
            return Err(Error::new(Kind::Protocol));
        }
        let mut presets = Vec::with_capacity(by_slot.len());
        for (slot, (index, name)) in by_slot {
            let index = index.ok_or_else(|| Error::new(Kind::Protocol))?;
            let _ = slot;
            presets.push(Self { index, name });
        }
        presets.sort_by_key(|preset| preset.index);
        Ok(presets)
    }
}

/// Probed PTZ capabilities and presets for a Dahua channel.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PtzCapabilities {
    /// True when the device positively confirms PTZ control on this channel.
    pub supported: bool,
    /// True when the device supports continuous pan and tilt.
    pub supports_pan_tilt: bool,
    /// True when the device supports continuous zoom.
    pub supports_zoom: bool,
    /// True when the device supports PTZ presets.
    pub supports_presets: bool,
    /// Discovered PTZ presets.
    pub presets: Vec<PtzPreset>,
}

impl PtzCapabilities {
    /// Builds [`PtzCapabilities`] from a `ptz.cgi?action=getPresets` record.
    ///
    /// # Errors
    /// Propagates preset decoding errors.
    pub fn from_presets_record(record: &Record) -> Result<Self, Error> {
        let presets = PtzPreset::list_from_record(record)?;
        Ok(Self {
            supported: true,
            supports_pan_tilt: true,
            supports_zoom: true,
            supports_presets: true,
            presets,
        })
    }

    /// Returns a capability descriptor representing an unsupported PTZ endpoint.
    pub const fn unsupported() -> Self {
        Self {
            supported: false,
            supports_pan_tilt: false,
            supports_zoom: false,
            supports_presets: false,
            presets: Vec::new(),
        }
    }
}

/// Per-channel image color parameters from `configManager.cgi?action=getConfig&name=VideoColor`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ChannelVideoColor {
    /// One-based channel identifier.
    pub channel: Channel,
    /// Brightness setting if reported.
    pub brightness: Option<u32>,
    /// Contrast setting if reported.
    pub contrast: Option<u32>,
    /// Saturation setting if reported.
    pub saturation: Option<u32>,
    /// Hue setting if reported.
    pub hue: Option<u32>,
}

/// Decoded `configManager.cgi?action=getConfig&name=VideoColor` response.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VideoColorConfig {
    /// Per-channel color settings.
    pub channels: Vec<ChannelVideoColor>,
}

impl VideoColorConfig {
    /// Decodes per-channel video color settings from a [`Record`].
    ///
    /// # Errors
    /// Rejects malformed channel/profile indices, invalid integers, or empty color tables.
    pub fn from_record(record: &Record) -> Result<Self, Error> {
        let mut by_channel: BTreeMap<(Channel, u32), ChannelVideoColor> = BTreeMap::new();
        for (key, value) in record.iter() {
            let trimmed = key.strip_prefix("table.").unwrap_or(key);
            let Some(rest) = trimmed.strip_prefix("VideoColor[") else {
                continue;
            };
            let (ch_idx, rest) = parse_bracket_index(rest)?;
            let channel = Channel::from_zero_based(ch_idx)?;
            let (profile, field) = if let Some(after) = rest.strip_prefix('[') {
                let (prof, after) = parse_bracket_index(after)?;
                (prof, after.strip_prefix('.').unwrap_or(after))
            } else {
                (0, rest.strip_prefix('.').unwrap_or(rest))
            };
            let entry = by_channel
                .entry((channel, profile))
                .or_insert_with(|| ChannelVideoColor {
                    channel,
                    brightness: None,
                    contrast: None,
                    saturation: None,
                    hue: None,
                });
            if field.eq_ignore_ascii_case("Brightness") {
                entry.brightness = Some(parse_u32(value)?);
            } else if field.eq_ignore_ascii_case("Contrast") {
                entry.contrast = Some(parse_u32(value)?);
            } else if field.eq_ignore_ascii_case("Saturation") {
                entry.saturation = Some(parse_u32(value)?);
            } else if field.eq_ignore_ascii_case("Hue") {
                entry.hue = Some(parse_u32(value)?);
            }
        }
        if by_channel.is_empty() {
            return Err(Error::new(Kind::Protocol));
        }
        let mut channels: Vec<ChannelVideoColor> = Vec::new();
        for ((channel, _profile), entry) in by_channel {
            if !channels.iter().any(|existing| existing.channel == channel) {
                channels.push(entry);
            }
        }
        Ok(Self { channels })
    }

    /// Returns video color settings for `channel` if present.
    pub fn channel(&self, channel: Channel) -> Option<&ChannelVideoColor> {
        self.channels.iter().find(|entry| entry.channel == channel)
    }
}

fn parse_bracket_index(input: &str) -> Result<(u32, &str), Error> {
    let (digits, rest) = input
        .split_once(']')
        .ok_or_else(|| Error::new(Kind::Protocol))?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::new(Kind::Protocol));
    }
    let index = digits
        .parse::<u32>()
        .map_err(|_| Error::new(Kind::Protocol))?;
    Ok((index, rest))
}

fn parse_bool(value: &str) -> Result<bool, Error> {
    let trimmed = value.trim();
    if trimmed.eq_ignore_ascii_case("true") || trimmed == "1" {
        Ok(true)
    } else if trimmed.eq_ignore_ascii_case("false") || trimmed == "0" {
        Ok(false)
    } else {
        Err(Error::new(Kind::Protocol))
    }
}

fn parse_support_flag(value: &str) -> Result<bool, Error> {
    let trimmed = value.trim();
    if let Ok(number) = trimmed.parse::<u32>() {
        return Ok(number > 0);
    }
    parse_bool(trimmed)
}

fn parse_u32(value: &str) -> Result<u32, Error> {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(Error::new(Kind::Protocol));
    }
    trimmed
        .parse::<u32>()
        .map_err(|_| Error::new(Kind::Protocol))
}

fn parse_resolution(value: &str) -> Result<(u32, u32), Error> {
    let trimmed = value.trim();
    let (w, h) = trimmed
        .split_once('*')
        .or_else(|| trimmed.split_once('x'))
        .or_else(|| trimmed.split_once('X'))
        .ok_or_else(|| Error::new(Kind::Protocol))?;
    let width = parse_u32(w)?;
    let height = parse_u32(h)?;
    if width == 0 || height == 0 {
        return Err(Error::new(Kind::Protocol));
    }
    Ok((width, height))
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn push_unique_strings(target: &mut Vec<String>, csv: &str) {
    for item in csv
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        if !target.iter().any(|existing| existing == item) {
            target.push(item.to_owned());
        }
    }
}

fn push_unique_u32(target: &mut Vec<u32>, value: u32) {
    if !target.contains(&value) {
        target.push(value);
    }
}
