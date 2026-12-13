//! Bounded TLV8 codecs for legacy HomeKit camera RTP negotiation.
//!
//! This module decodes and encodes `SetupEndpoints` and
//! `SelectedRTPStreamConfiguration` TLV8 payloads for both video (H.264) and
//! audio (Opus) streams.
//!
//! SRTP key direction follows HAP R2 section 9.107:
//! - Accessory-to-controller traffic (outgoing RTP video/audio and RTCP SR)
//!   uses the keys and SSRCs returned in [`SetupEndpointsResponse`].
//! - Controller-to-accessory traffic (incoming RTCP RR and return audio) uses
//!   the keys supplied by the controller in [`SetupEndpointsRequest`].

use crate::tlv8::{Tlv8Error, Tlv8Map, Tlv8Writer};
use std::{error::Error as StdError, fmt, net::IpAddr};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const SESSION_IDENTIFIER: u8 = 1;
const STATUS: u8 = 2;
const ADDRESS: u8 = 3;
const VIDEO_CRYPTO: u8 = 4;
const AUDIO_CRYPTO: u8 = 5;
const VIDEO_SSRC: u8 = 6;
const AUDIO_SSRC: u8 = 7;

const MAX_TLV_VALUE_BYTES: usize = 4 * 1024;
const MAX_TLV_ITEMS: usize = 32;

/// The 16-byte identifier shared by one legacy camera stream negotiation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LegacySessionId([u8; 16]);

impl LegacySessionId {
    /// Creates an identifier from its 16-byte HAP wire representation.
    pub const fn new(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// Returns the 16-byte HAP wire representation.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

/// RTP endpoints for the video and audio streams on one peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegacyRtpAddress {
    /// IPv4 or IPv6 address reachable by the peer.
    pub ip: IpAddr,
    /// UDP port carrying video RTP and RTCP packets.
    pub video_port: u16,
    /// UDP port carrying audio RTP and RTCP packets.
    pub audio_port: u16,
}

/// AES-128 SRTP key material negotiated for one directional media stream.
#[derive(Clone, PartialEq, Eq)]
pub struct LegacySrtpParameters {
    /// 16-byte AES-128 master key.
    pub master_key: [u8; 16],
    /// 14-byte SRTP master salt.
    pub master_salt: [u8; 14],
}

impl Zeroize for LegacySrtpParameters {
    fn zeroize(&mut self) {
        self.master_key.zeroize();
        self.master_salt.zeroize();
    }
}

impl Drop for LegacySrtpParameters {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for LegacySrtpParameters {}

impl fmt::Debug for LegacySrtpParameters {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LegacySrtpParameters")
            .field("master_key", &"[redacted; 16]")
            .field("master_salt", &"[redacted; 14]")
            .finish()
    }
}

impl LegacySrtpParameters {
    /// Concatenates the master key and salt into a zeroized 30-byte inline key.
    pub fn inline_key(&self) -> Zeroizing<[u8; 30]> {
        let mut value = Zeroizing::new([0_u8; 30]);
        value[..16].copy_from_slice(&self.master_key);
        value[16..].copy_from_slice(&self.master_salt);
        value
    }
}

/// Status byte carried in a `SetupEndpoints` response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SetupEndpointsStatus {
    /// Endpoints accepted and stream resources prepared.
    Success = 0,
    /// Accessory cannot accept another stream right now.
    Busy = 1,
    /// Request parameters were rejected.
    Error = 2,
}

/// Controller parameters decoded from a `SetupEndpoints` write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupEndpointsRequest {
    /// Negotiated stream session identifier.
    pub session_id: LegacySessionId,
    /// Controller UDP destination endpoints.
    pub controller: LegacyRtpAddress,
    /// SRTP key material for controller-to-accessory video RTCP traffic.
    pub video_srtp: LegacySrtpParameters,
    /// SRTP key material for controller-to-accessory audio and RTCP traffic.
    pub audio_srtp: LegacySrtpParameters,
}

/// Accessory parameters encoded for a `SetupEndpoints` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupEndpointsResponse {
    /// Negotiated stream session identifier.
    pub session_id: LegacySessionId,
    /// Accessory UDP endpoints receiving controller RTCP and return audio.
    pub accessory: LegacyRtpAddress,
    /// SRTP key material for accessory-to-controller video RTP and RTCP SR.
    pub video_srtp: LegacySrtpParameters,
    /// SRTP key material for accessory-to-controller audio RTP and RTCP SR.
    pub audio_srtp: LegacySrtpParameters,
    /// Accessory video SSRC used on accessory-to-controller video RTP/RTCP.
    pub video_ssrc: u32,
    /// Accessory audio SSRC used on accessory-to-controller audio RTP/RTCP.
    pub audio_ssrc: u32,
}

/// Controller command carried by `SelectedRTPStreamConfiguration`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyStreamCommand {
    /// Releases the prepared or active stream session.
    End,
    /// Starts media delivery.
    Start,
    /// Pauses media delivery while retaining the session.
    Suspend,
    /// Resumes media delivery with the retained configuration.
    Resume,
    /// Applies new media parameters to the active session.
    Reconfigure,
}

/// H.264 profile selected by the HomeKit controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyH264Profile {
    /// Constrained Baseline profile (`0`).
    ConstrainedBaseline,
    /// Main profile (`1`).
    Main,
    /// High profile (`2`).
    High,
}

/// H.264 level selected by the HomeKit controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyH264Level {
    /// H.264 Level 3.1 (`0`).
    Level31,
    /// H.264 Level 3.2 (`1`).
    Level32,
    /// H.264 Level 4.0 (`2`).
    Level40,
}

/// Audio codec selected by the HomeKit controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyAudioCodec {
    /// AAC-ELD (`2`).
    AacEld,
    /// Opus (`3`).
    Opus,
}

/// Audio bitrate mode selected by the HomeKit controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyAudioBitrateMode {
    /// Variable bitrate (`0`).
    Variable,
    /// Constant bitrate (`1`).
    Constant,
}

/// Audio sample rate selected by the HomeKit controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyAudioSampleRate {
    /// 8 kHz (`0`).
    Khz8,
    /// 16 kHz (`1`).
    Khz16,
    /// 24 kHz (`2`).
    Khz24,
}

impl LegacyAudioSampleRate {
    /// Returns the classic HAP RTP clock rate in hertz.
    pub const fn hz(self) -> u32 {
        match self {
            Self::Khz8 => 8_000,
            Self::Khz16 => 16_000,
            Self::Khz24 => 24_000,
        }
    }
}

/// Selected stream command and optional video and audio parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct SelectedStreamConfiguration {
    /// Session identifier from `SetupEndpoints`.
    pub session_id: LegacySessionId,
    /// Requested session transition.
    pub command: LegacyStreamCommand,
    /// Full video parameters decoded for non-reconfigure commands (`Start`).
    pub video: Option<LegacyVideoParameters>,
    /// Full audio parameters decoded for non-reconfigure commands (`Start`).
    pub audio: Option<LegacyAudioParameters>,
    /// Partial video parameter updates decoded for `Reconfigure` commands.
    pub reconfigure_video: Option<LegacyReconfigureVideoParameters>,
    /// Partial audio parameter updates decoded for `Reconfigure` commands.
    pub reconfigure_audio: Option<LegacyReconfigureAudioParameters>,
}

/// Controller-selected video RTP parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyVideoParameters {
    /// Codec written by the controller (`0` = H.264, `1` = reserved H.265).
    pub codec: u8,
    /// Selected H.264 profile.
    pub profile: LegacyH264Profile,
    /// Selected H.264 level.
    pub level: LegacyH264Level,
    /// Dynamic RTP payload type.
    pub payload_type: u8,
    /// Video synchronization source identifier.
    pub ssrc: u32,
    /// Maximum encoded bitrate in kilobits per second.
    pub maximum_bitrate_kbps: u16,
    /// Minimum RTCP sender-report interval in seconds.
    pub rtcp_interval_seconds: f32,
    /// Maximum RTP packet size when supplied by the controller.
    pub maximum_mtu: Option<u16>,
    /// Selected frame width in pixels.
    pub width: u16,
    /// Selected frame height in pixels.
    pub height: u16,
    /// Selected maximum frame rate.
    pub frame_rate: u8,
}

/// Controller-selected audio RTP parameters.
#[derive(Debug, Clone, PartialEq)]
pub struct LegacyAudioParameters {
    /// Negotiated audio codec.
    pub codec: LegacyAudioCodec,
    /// Channel count (`1` = mono).
    pub channels: u8,
    /// Negotiated bitrate mode.
    pub bitrate_mode: LegacyAudioBitrateMode,
    /// Negotiated sample rate (8, 16, or 24 kHz).
    pub sample_rate: LegacyAudioSampleRate,
    /// Negotiated RTP packetization interval in milliseconds (typically 20 or 60).
    pub packet_time_ms: u8,
    /// Dynamic RTP payload type (typically 110).
    pub payload_type: u8,
    /// Audio synchronization source identifier.
    pub ssrc: u32,
    /// Maximum encoded bitrate in kilobits per second.
    pub maximum_bitrate_kbps: u16,
    /// Minimum RTCP sender-report interval in seconds.
    pub rtcp_interval_seconds: f32,
    /// Optional comfort-noise RTP payload type.
    pub comfort_noise_payload_type: Option<u8>,
    /// Whether comfort noise is enabled.
    pub comfort_noise: bool,
}

/// Partial video RTP parameters carried by a `Reconfigure` command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LegacyReconfigureVideoParameters {
    /// Codec written by the controller (`0` = H.264, `1` = reserved H.265).
    pub codec: Option<u8>,
    /// Selected H.264 profile.
    pub profile: Option<LegacyH264Profile>,
    /// Selected H.264 level.
    pub level: Option<LegacyH264Level>,
    /// Dynamic RTP payload type.
    pub payload_type: Option<u8>,
    /// Video synchronization source identifier.
    pub ssrc: Option<u32>,
    /// Maximum encoded bitrate in kilobits per second.
    pub maximum_bitrate_kbps: Option<u16>,
    /// Minimum RTCP sender-report interval in seconds.
    pub rtcp_interval_seconds: Option<f32>,
    /// Maximum RTP packet size when supplied by the controller.
    pub maximum_mtu: Option<u16>,
    /// Selected frame width in pixels.
    pub width: Option<u16>,
    /// Selected frame height in pixels.
    pub height: Option<u16>,
    /// Selected maximum frame rate.
    pub frame_rate: Option<u8>,
}

impl LegacyReconfigureVideoParameters {
    /// Merges present fields onto `target` without modifying omitted fields.
    pub const fn apply_to(&self, target: &mut LegacyVideoParameters) {
        if let Some(codec) = self.codec {
            target.codec = codec;
        }
        if let Some(profile) = self.profile {
            target.profile = profile;
        }
        if let Some(level) = self.level {
            target.level = level;
        }
        if let Some(payload_type) = self.payload_type {
            target.payload_type = payload_type;
        }
        if let Some(ssrc) = self.ssrc {
            target.ssrc = ssrc;
        }
        if let Some(maximum_bitrate_kbps) = self.maximum_bitrate_kbps {
            target.maximum_bitrate_kbps = maximum_bitrate_kbps;
        }
        if let Some(rtcp_interval_seconds) = self.rtcp_interval_seconds {
            target.rtcp_interval_seconds = rtcp_interval_seconds;
        }
        if let Some(maximum_mtu) = self.maximum_mtu {
            target.maximum_mtu = Some(maximum_mtu);
        }
        if let Some(width) = self.width {
            target.width = width;
        }
        if let Some(height) = self.height {
            target.height = height;
        }
        if let Some(frame_rate) = self.frame_rate {
            target.frame_rate = frame_rate;
        }
    }
}

/// Partial audio RTP parameters carried by a `Reconfigure` command.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LegacyReconfigureAudioParameters {
    /// Negotiated audio codec.
    pub codec: Option<LegacyAudioCodec>,
    /// Channel count (`1` = mono).
    pub channels: Option<u8>,
    /// Negotiated bitrate mode.
    pub bitrate_mode: Option<LegacyAudioBitrateMode>,
    /// Negotiated sample rate (8, 16, or 24 kHz).
    pub sample_rate: Option<LegacyAudioSampleRate>,
    /// Negotiated RTP packetization interval in milliseconds.
    pub packet_time_ms: Option<u8>,
    /// Dynamic RTP payload type.
    pub payload_type: Option<u8>,
    /// Audio synchronization source identifier.
    pub ssrc: Option<u32>,
    /// Maximum encoded bitrate in kilobits per second.
    pub maximum_bitrate_kbps: Option<u16>,
    /// Minimum RTCP sender-report interval in seconds.
    pub rtcp_interval_seconds: Option<f32>,
    /// Optional comfort-noise RTP payload type.
    pub comfort_noise_payload_type: Option<u8>,
    /// Whether comfort noise is enabled.
    pub comfort_noise: Option<bool>,
}

impl LegacyReconfigureAudioParameters {
    /// Merges present fields onto `target` without modifying omitted fields.
    pub const fn apply_to(&self, target: &mut LegacyAudioParameters) {
        if let Some(codec) = self.codec {
            target.codec = codec;
        }
        if let Some(channels) = self.channels {
            target.channels = channels;
        }
        if let Some(bitrate_mode) = self.bitrate_mode {
            target.bitrate_mode = bitrate_mode;
        }
        if let Some(sample_rate) = self.sample_rate {
            target.sample_rate = sample_rate;
        }
        if let Some(packet_time_ms) = self.packet_time_ms {
            target.packet_time_ms = packet_time_ms;
        }
        if let Some(payload_type) = self.payload_type {
            target.payload_type = payload_type;
        }
        if let Some(ssrc) = self.ssrc {
            target.ssrc = ssrc;
        }
        if let Some(maximum_bitrate_kbps) = self.maximum_bitrate_kbps {
            target.maximum_bitrate_kbps = maximum_bitrate_kbps;
        }
        if let Some(rtcp_interval_seconds) = self.rtcp_interval_seconds {
            target.rtcp_interval_seconds = rtcp_interval_seconds;
        }
        if let Some(comfort_noise_payload_type) = self.comfort_noise_payload_type {
            target.comfort_noise_payload_type = Some(comfort_noise_payload_type);
        }
        if let Some(comfort_noise) = self.comfort_noise {
            target.comfort_noise = comfort_noise;
        }
    }
}

/// Failure while decoding legacy HomeKit camera TLV8.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LegacyRtpError {
    /// Underlying TLV8 decoding error.
    Tlv8(Tlv8Error),
    /// A required TLV8 field was absent.
    Missing(&'static str),
    /// A field had an unexpected byte width.
    InvalidLength {
        /// Field name.
        field: &'static str,
        /// Expected width in bytes.
        expected: usize,
        /// Actual width in bytes.
        actual: usize,
    },
    /// Controller IP address string could not be parsed.
    InvalidIpAddress,
    /// IP version tag did not match the parsed address family.
    UnsupportedIpVersion(u8),
    /// SRTP crypto suite was not `AES_CM_128_HMAC_SHA1_80` (`0`).
    UnsupportedCryptoSuite(u8),
    /// Video codec tag was unsupported.
    UnsupportedVideoCodec(u8),
    /// H.264 profile tag was unsupported.
    UnsupportedH264Profile(u8),
    /// H.264 level tag was unsupported.
    UnsupportedH264Level(u8),
    /// H.264 packetization mode was not non-interleaved (`0`).
    UnsupportedPacketizationMode(u8),
    /// Audio codec tag was unsupported.
    UnsupportedAudioCodec(u8),
    /// Audio bitrate mode tag was unsupported.
    UnsupportedAudioBitrateMode(u8),
    /// Audio sample rate tag was unsupported.
    UnsupportedAudioSampleRate(u8),
    /// Audio packet time was not a supported RTP interval (`20`, `30`, `40`, `60`).
    UnsupportedAudioPacketTime(u8),
    /// Stream command tag was unsupported.
    UnsupportedCommand(u8),
    /// Minimum RTCP interval float was NaN, infinite, or negative.
    InvalidRtcpInterval,
}

impl fmt::Display for LegacyRtpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tlv8(error) => error.fmt(f),
            Self::Missing(field) => write!(f, "missing {field}"),
            Self::InvalidLength {
                field,
                expected,
                actual,
            } => write!(f, "{field} has {actual} bytes; expected {expected}"),
            Self::InvalidIpAddress => f.write_str("invalid controller IP address"),
            Self::UnsupportedIpVersion(version) => {
                write!(f, "unsupported controller IP version {version}")
            }
            Self::UnsupportedCryptoSuite(suite) => {
                write!(f, "unsupported SRTP crypto suite {suite}")
            }
            Self::UnsupportedVideoCodec(codec) => {
                write!(f, "unsupported legacy video codec {codec}")
            }
            Self::UnsupportedH264Profile(profile) => {
                write!(f, "unsupported H.264 profile {profile}")
            }
            Self::UnsupportedH264Level(level) => {
                write!(f, "unsupported H.264 level {level}")
            }
            Self::UnsupportedPacketizationMode(mode) => {
                write!(f, "unsupported H.264 packetization mode {mode}")
            }
            Self::UnsupportedAudioCodec(codec) => {
                write!(f, "unsupported legacy audio codec {codec}")
            }
            Self::UnsupportedAudioBitrateMode(mode) => {
                write!(f, "unsupported audio bitrate mode {mode}")
            }
            Self::UnsupportedAudioSampleRate(rate) => {
                write!(f, "unsupported audio sample rate {rate}")
            }
            Self::UnsupportedAudioPacketTime(ms) => {
                write!(f, "unsupported audio packet time {ms}ms")
            }
            Self::UnsupportedCommand(command) => {
                write!(f, "unsupported legacy stream command {command}")
            }
            Self::InvalidRtcpInterval => {
                f.write_str("RTCP interval must be finite and non-negative")
            }
        }
    }
}

impl StdError for LegacyRtpError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Tlv8(error) => Some(error),
            _ => None,
        }
    }
}

impl From<Tlv8Error> for LegacyRtpError {
    fn from(value: Tlv8Error) -> Self {
        Self::Tlv8(value)
    }
}

/// Decodes a controller `SetupEndpoints` write using bounded TLV8 parsing.
///
/// # Errors
///
/// Returns [`LegacyRtpError`] if the TLV8 payload is malformed, exceeds bounds,
/// or omits required fields.
pub fn decode_setup_endpoints(value: &[u8]) -> Result<SetupEndpointsRequest, LegacyRtpError> {
    let map = parse_bounded(value)?;
    Ok(SetupEndpointsRequest {
        session_id: LegacySessionId(exact(
            required(&map, SESSION_IDENTIFIER, "session identifier")?,
            "session identifier",
        )?),
        controller: decode_address(required(&map, ADDRESS, "controller address")?)?,
        video_srtp: decode_srtp(required(&map, VIDEO_CRYPTO, "video SRTP parameters")?)?,
        audio_srtp: decode_srtp(required(&map, AUDIO_CRYPTO, "audio SRTP parameters")?)?,
    })
}

/// Encodes a successful accessory `SetupEndpoints` response.
pub fn encode_setup_endpoints_response(response: &SetupEndpointsResponse) -> Vec<u8> {
    let mut value = Vec::new();
    let mut writer = Tlv8Writer::new(&mut value);
    writer.push(SESSION_IDENTIFIER, response.session_id.as_bytes());
    writer.push_u8(STATUS, SetupEndpointsStatus::Success as u8);
    writer.push(ADDRESS, &encode_address(&response.accessory));
    writer.push(VIDEO_CRYPTO, &encode_srtp(&response.video_srtp));
    writer.push(AUDIO_CRYPTO, &encode_srtp(&response.audio_srtp));
    writer.push_u32(VIDEO_SSRC, response.video_ssrc);
    writer.push_u32(AUDIO_SSRC, response.audio_ssrc);
    value
}

/// Encodes a non-success `SetupEndpoints` status response (`Busy` or `Error`).
pub fn encode_setup_endpoints_status(
    session_id: LegacySessionId,
    status: SetupEndpointsStatus,
) -> Vec<u8> {
    let mut value = Vec::new();
    let mut writer = Tlv8Writer::new(&mut value);
    writer.push(SESSION_IDENTIFIER, session_id.as_bytes());
    writer.push_u8(STATUS, status as u8);
    value
}

/// Decodes a `SelectedRTPStreamConfiguration` write using bounded TLV8 parsing.
///
/// # Errors
///
/// Returns [`LegacyRtpError`] if the TLV8 payload or nested video/audio
/// sections are invalid.
pub fn decode_selected_stream(value: &[u8]) -> Result<SelectedStreamConfiguration, LegacyRtpError> {
    let map = parse_bounded(value)?;
    let control = parse_bounded(required(&map, 1, "session control")?)?;
    let session_id = LegacySessionId(exact(
        required(&control, 1, "session identifier")?,
        "session identifier",
    )?);
    let command = match required_u8(&control, 2, "stream command")? {
        0 => LegacyStreamCommand::End,
        1 => LegacyStreamCommand::Start,
        2 => LegacyStreamCommand::Suspend,
        3 => LegacyStreamCommand::Resume,
        4 => LegacyStreamCommand::Reconfigure,
        command => return Err(LegacyRtpError::UnsupportedCommand(command)),
    };
    if command == LegacyStreamCommand::Reconfigure {
        let reconfigure_video = map
            .get_unique(2)?
            .map(decode_reconfigure_video_configuration)
            .transpose()?;
        let reconfigure_audio = map
            .get_unique(3)?
            .map(decode_reconfigure_audio_configuration)
            .transpose()?;
        return Ok(SelectedStreamConfiguration {
            session_id,
            command,
            video: None,
            audio: None,
            reconfigure_video,
            reconfigure_audio,
        });
    }
    let video = map
        .get_unique(2)?
        .map(decode_video_configuration)
        .transpose()?;
    let audio = map
        .get_unique(3)?
        .map(decode_audio_configuration)
        .transpose()?;
    Ok(SelectedStreamConfiguration {
        session_id,
        command,
        video,
        audio,
        reconfigure_video: None,
        reconfigure_audio: None,
    })
}

fn parse_bounded(value: &[u8]) -> Result<Tlv8Map, LegacyRtpError> {
    Ok(Tlv8Map::parse_bounded(
        value,
        MAX_TLV_VALUE_BYTES,
        MAX_TLV_ITEMS,
    )?)
}

fn decode_address(value: &[u8]) -> Result<LegacyRtpAddress, LegacyRtpError> {
    let map = parse_bounded(value)?;
    let version = required_u8(&map, 1, "IP version")?;
    let ip = std::str::from_utf8(required(&map, 2, "IP address")?)
        .ok()
        .and_then(|addr| addr.parse::<IpAddr>().ok())
        .ok_or(LegacyRtpError::InvalidIpAddress)?;
    if !matches!((version, ip), (0, IpAddr::V4(_)) | (1, IpAddr::V6(_))) {
        return Err(LegacyRtpError::UnsupportedIpVersion(version));
    }
    Ok(LegacyRtpAddress {
        ip,
        video_port: decode_u16(required(&map, 3, "video RTP port")?, "video RTP port")?,
        audio_port: decode_u16(required(&map, 4, "audio RTP port")?, "audio RTP port")?,
    })
}

fn encode_address(address: &LegacyRtpAddress) -> Vec<u8> {
    let mut value = Vec::new();
    let mut writer = Tlv8Writer::new(&mut value);
    writer.push_u8(1, u8::from(address.ip.is_ipv6()));
    writer.push_str(2, &address.ip.to_string());
    writer.push_u16(3, address.video_port);
    writer.push_u16(4, address.audio_port);
    value
}

fn decode_srtp(value: &[u8]) -> Result<LegacySrtpParameters, LegacyRtpError> {
    let map = parse_bounded(value)?;
    let suite = required_u8(&map, 1, "SRTP crypto suite")?;
    if suite != 0 {
        return Err(LegacyRtpError::UnsupportedCryptoSuite(suite));
    }
    Ok(LegacySrtpParameters {
        master_key: exact(required(&map, 2, "SRTP master key")?, "SRTP master key")?,
        master_salt: exact(required(&map, 3, "SRTP master salt")?, "SRTP master salt")?,
    })
}

fn encode_srtp(parameters: &LegacySrtpParameters) -> Vec<u8> {
    let mut value = Vec::new();
    let mut writer = Tlv8Writer::new(&mut value);
    writer.push_u8(1, 0);
    writer.push(2, &parameters.master_key);
    writer.push(3, &parameters.master_salt);
    value
}

fn decode_video_configuration(value: &[u8]) -> Result<LegacyVideoParameters, LegacyRtpError> {
    let map = parse_bounded(value)?;
    let codec = required_u8(&map, 1, "video codec")?;
    if !matches!(codec, 0 | 1) {
        return Err(LegacyRtpError::UnsupportedVideoCodec(codec));
    }
    let codec_parameters = match map.get_unique(2)? {
        Some(raw) => parse_bounded(raw)?,
        None if codec == 1 => parse_bounded(&[])?,
        None => return Err(LegacyRtpError::Missing("video codec parameters")),
    };
    let profile = match codec_parameters.get_u8(1)? {
        Some(0) => LegacyH264Profile::ConstrainedBaseline,
        Some(1) | None => LegacyH264Profile::Main,
        Some(2) => LegacyH264Profile::High,
        Some(profile) => return Err(LegacyRtpError::UnsupportedH264Profile(profile)),
    };
    let level = match codec_parameters.get_u8(2)? {
        Some(0) => LegacyH264Level::Level31,
        Some(1) => LegacyH264Level::Level32,
        Some(2) | None => LegacyH264Level::Level40,
        Some(level) => return Err(LegacyRtpError::UnsupportedH264Level(level)),
    };
    let packetization_mode = codec_parameters.get_u8(3)?.unwrap_or(0);
    if packetization_mode != 0 {
        return Err(LegacyRtpError::UnsupportedPacketizationMode(
            packetization_mode,
        ));
    }
    let attributes = parse_bounded(required(&map, 3, "video attributes")?)?;
    let rtp = parse_bounded(required(&map, 4, "video RTP parameters")?)?;
    let rtcp_interval_seconds = decode_rtcp_interval(&rtp)?;
    Ok(LegacyVideoParameters {
        codec,
        profile,
        level,
        payload_type: required_u8(&rtp, 1, "video payload type")?,
        ssrc: decode_u32(required(&rtp, 2, "video SSRC")?, "video SSRC")?,
        maximum_bitrate_kbps: decode_u16(
            required(&rtp, 3, "maximum video bitrate")?,
            "maximum video bitrate",
        )?,
        rtcp_interval_seconds,
        maximum_mtu: rtp
            .get_unique(5)?
            .map(|raw| decode_u16(raw, "maximum MTU"))
            .transpose()?,
        width: decode_u16(required(&attributes, 1, "video width")?, "video width")?,
        height: decode_u16(required(&attributes, 2, "video height")?, "video height")?,
        frame_rate: required_u8(&attributes, 3, "video frame rate")?,
    })
}

fn decode_audio_configuration(value: &[u8]) -> Result<LegacyAudioParameters, LegacyRtpError> {
    let map = parse_bounded(value)?;
    let codec = match required_u8(&map, 1, "audio codec")? {
        2 => LegacyAudioCodec::AacEld,
        3 => LegacyAudioCodec::Opus,
        other => return Err(LegacyRtpError::UnsupportedAudioCodec(other)),
    };
    let codec_params = parse_bounded(required(&map, 2, "audio codec parameters")?)?;
    let channels = codec_params.get_u8(1)?.unwrap_or(1);
    let bitrate_mode = match codec_params.get_u8(2)?.unwrap_or(0) {
        0 => LegacyAudioBitrateMode::Variable,
        1 => LegacyAudioBitrateMode::Constant,
        other => return Err(LegacyRtpError::UnsupportedAudioBitrateMode(other)),
    };
    let sample_rate = match required_u8(&codec_params, 3, "audio sample rate")? {
        0 => LegacyAudioSampleRate::Khz8,
        1 => LegacyAudioSampleRate::Khz16,
        2 => LegacyAudioSampleRate::Khz24,
        other => return Err(LegacyRtpError::UnsupportedAudioSampleRate(other)),
    };
    let packet_time_ms = required_u8(&codec_params, 4, "audio packet time")?;
    if !matches!(packet_time_ms, 20 | 30 | 40 | 60) {
        return Err(LegacyRtpError::UnsupportedAudioPacketTime(packet_time_ms));
    }

    let rtp = parse_bounded(required(&map, 3, "audio RTP parameters")?)?;
    let rtcp_interval_seconds = decode_rtcp_interval(&rtp)?;
    let comfort_noise = map.get_bool(4)?.unwrap_or(false);

    Ok(LegacyAudioParameters {
        codec,
        channels,
        bitrate_mode,
        sample_rate,
        packet_time_ms,
        payload_type: required_u8(&rtp, 1, "audio payload type")?,
        ssrc: decode_u32(required(&rtp, 2, "audio SSRC")?, "audio SSRC")?,
        maximum_bitrate_kbps: decode_u16(
            required(&rtp, 3, "maximum audio bitrate")?,
            "maximum audio bitrate",
        )?,
        rtcp_interval_seconds,
        comfort_noise_payload_type: rtp.get_u8(5)?,
        comfort_noise,
    })
}

fn decode_reconfigure_video_configuration(
    value: &[u8],
) -> Result<LegacyReconfigureVideoParameters, LegacyRtpError> {
    let map = parse_bounded(value)?;
    let codec = map.get_u8(1)?;
    if let Some(codec_val) = codec
        && !matches!(codec_val, 0 | 1)
    {
        return Err(LegacyRtpError::UnsupportedVideoCodec(codec_val));
    }
    let (profile, level) = match map.get_unique(2)? {
        Some(raw) => decode_optional_h264_codec_params(raw)?,
        None => (None, None),
    };
    let (width, height, frame_rate) = match map.get_unique(3)? {
        Some(raw) => {
            let attrs = parse_bounded(raw)?;
            (
                attrs
                    .get_unique(1)?
                    .map(|b| decode_u16(b, "video width"))
                    .transpose()?,
                attrs
                    .get_unique(2)?
                    .map(|b| decode_u16(b, "video height"))
                    .transpose()?,
                attrs.get_u8(3)?,
            )
        }
        None => (None, None, None),
    };
    let rtp = map.get_unique(4)?.map(parse_bounded).transpose()?;
    let (payload_type, ssrc, maximum_bitrate_kbps, rtcp_interval_seconds, maximum_mtu) = match rtp {
        Some(ref rtp_map) => (
            rtp_map.get_u8(1)?,
            rtp_map
                .get_unique(2)?
                .map(|b| decode_u32(b, "video SSRC"))
                .transpose()?,
            rtp_map
                .get_unique(3)?
                .map(|b| decode_u16(b, "maximum video bitrate"))
                .transpose()?,
            rtp_map
                .get_unique(4)?
                .map(decode_rtcp_interval_bytes)
                .transpose()?,
            rtp_map
                .get_unique(5)?
                .map(|b| decode_u16(b, "maximum MTU"))
                .transpose()?,
        ),
        None => (None, None, None, None, None),
    };
    Ok(LegacyReconfigureVideoParameters {
        codec,
        profile,
        level,
        payload_type,
        ssrc,
        maximum_bitrate_kbps,
        rtcp_interval_seconds,
        maximum_mtu,
        width,
        height,
        frame_rate,
    })
}

fn decode_optional_h264_codec_params(
    raw: &[u8],
) -> Result<(Option<LegacyH264Profile>, Option<LegacyH264Level>), LegacyRtpError> {
    let codec_parameters = parse_bounded(raw)?;
    let profile = match codec_parameters.get_u8(1)? {
        Some(0) => Some(LegacyH264Profile::ConstrainedBaseline),
        Some(1) => Some(LegacyH264Profile::Main),
        Some(2) => Some(LegacyH264Profile::High),
        Some(profile) => return Err(LegacyRtpError::UnsupportedH264Profile(profile)),
        None => None,
    };
    let level = match codec_parameters.get_u8(2)? {
        Some(0) => Some(LegacyH264Level::Level31),
        Some(1) => Some(LegacyH264Level::Level32),
        Some(2) => Some(LegacyH264Level::Level40),
        Some(level) => return Err(LegacyRtpError::UnsupportedH264Level(level)),
        None => None,
    };
    if let Some(mode) = codec_parameters.get_u8(3)?
        && mode != 0
    {
        return Err(LegacyRtpError::UnsupportedPacketizationMode(mode));
    }
    Ok((profile, level))
}

fn decode_reconfigure_audio_configuration(
    value: &[u8],
) -> Result<LegacyReconfigureAudioParameters, LegacyRtpError> {
    let map = parse_bounded(value)?;
    let codec = match map.get_u8(1)? {
        Some(2) => Some(LegacyAudioCodec::AacEld),
        Some(3) => Some(LegacyAudioCodec::Opus),
        Some(other) => return Err(LegacyRtpError::UnsupportedAudioCodec(other)),
        None => None,
    };
    let codec_params = match map.get_unique(2)? {
        Some(raw) => decode_optional_audio_codec_params(raw)?,
        None => OptionalAudioCodecParams::default(),
    };
    let rtp = map.get_unique(3)?.map(parse_bounded).transpose()?;
    let (
        payload_type,
        ssrc,
        maximum_bitrate_kbps,
        rtcp_interval_seconds,
        comfort_noise_payload_type,
    ) = match rtp {
        Some(ref rtp_map) => (
            rtp_map.get_u8(1)?,
            rtp_map
                .get_unique(2)?
                .map(|b| decode_u32(b, "audio SSRC"))
                .transpose()?,
            rtp_map
                .get_unique(3)?
                .map(|b| decode_u16(b, "maximum audio bitrate"))
                .transpose()?,
            rtp_map
                .get_unique(4)?
                .map(decode_rtcp_interval_bytes)
                .transpose()?,
            rtp_map.get_u8(5)?,
        ),
        None => (None, None, None, None, None),
    };
    let comfort_noise = map.get_bool(4)?;
    Ok(LegacyReconfigureAudioParameters {
        codec,
        channels: codec_params.channels,
        bitrate_mode: codec_params.bitrate_mode,
        sample_rate: codec_params.sample_rate,
        packet_time_ms: codec_params.packet_time_ms,
        payload_type,
        ssrc,
        maximum_bitrate_kbps,
        rtcp_interval_seconds,
        comfort_noise_payload_type,
        comfort_noise,
    })
}

#[derive(Default)]
struct OptionalAudioCodecParams {
    channels: Option<u8>,
    bitrate_mode: Option<LegacyAudioBitrateMode>,
    sample_rate: Option<LegacyAudioSampleRate>,
    packet_time_ms: Option<u8>,
}

fn decode_optional_audio_codec_params(
    raw: &[u8],
) -> Result<OptionalAudioCodecParams, LegacyRtpError> {
    let codec_params = parse_bounded(raw)?;
    let channels = codec_params.get_u8(1)?;
    let bitrate_mode = match codec_params.get_u8(2)? {
        Some(0) => Some(LegacyAudioBitrateMode::Variable),
        Some(1) => Some(LegacyAudioBitrateMode::Constant),
        Some(other) => return Err(LegacyRtpError::UnsupportedAudioBitrateMode(other)),
        None => None,
    };
    let sample_rate = match codec_params.get_u8(3)? {
        Some(0) => Some(LegacyAudioSampleRate::Khz8),
        Some(1) => Some(LegacyAudioSampleRate::Khz16),
        Some(2) => Some(LegacyAudioSampleRate::Khz24),
        Some(other) => return Err(LegacyRtpError::UnsupportedAudioSampleRate(other)),
        None => None,
    };
    let packet_time_ms = codec_params.get_u8(4)?;
    if let Some(ms) = packet_time_ms
        && !matches!(ms, 20 | 30 | 40 | 60)
    {
        return Err(LegacyRtpError::UnsupportedAudioPacketTime(ms));
    }
    Ok(OptionalAudioCodecParams {
        channels,
        bitrate_mode,
        sample_rate,
        packet_time_ms,
    })
}

fn decode_rtcp_interval(rtp: &Tlv8Map) -> Result<f32, LegacyRtpError> {
    decode_rtcp_interval_bytes(required(rtp, 4, "minimum RTCP interval")?)
}

fn decode_rtcp_interval_bytes(raw: &[u8]) -> Result<f32, LegacyRtpError> {
    let bytes: [u8; 4] = exact(raw, "minimum RTCP interval")?;
    let value = f32::from_le_bytes(bytes);
    if !value.is_finite() || value < 0.0 {
        return Err(LegacyRtpError::InvalidRtcpInterval);
    }
    Ok(value)
}

fn required<'a>(
    map: &'a Tlv8Map,
    item_type: u8,
    field: &'static str,
) -> Result<&'a [u8], LegacyRtpError> {
    map.get_unique(item_type)?
        .ok_or(LegacyRtpError::Missing(field))
}

fn required_u8(map: &Tlv8Map, item_type: u8, field: &'static str) -> Result<u8, LegacyRtpError> {
    map.get_u8(item_type)?.ok_or(LegacyRtpError::Missing(field))
}

fn exact<const N: usize>(value: &[u8], field: &'static str) -> Result<[u8; N], LegacyRtpError> {
    value.try_into().map_err(|_| LegacyRtpError::InvalidLength {
        field,
        expected: N,
        actual: value.len(),
    })
}

fn decode_u16(value: &[u8], field: &'static str) -> Result<u16, LegacyRtpError> {
    Ok(u16::from_le_bytes(exact(value, field)?))
}

fn decode_u32(value: &[u8], field: &'static str) -> Result<u32, LegacyRtpError> {
    Ok(u32::from_le_bytes(exact(value, field)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srtp(seed: u8) -> LegacySrtpParameters {
        LegacySrtpParameters {
            master_key: [seed; 16],
            master_salt: [seed.wrapping_add(1); 14],
        }
    }

    #[test]
    fn decodes_setup_endpoints_and_encodes_response_and_status() {
        let mut address = Vec::new();
        let mut writer = Tlv8Writer::new(&mut address);
        writer.push_u8(1, 0);
        writer.push_str(2, "192.0.2.20");
        writer.push_u16(3, 50_000);
        writer.push_u16(4, 50_001);

        let mut request = Vec::new();
        let mut writer = Tlv8Writer::new(&mut request);
        writer.push(1, &[7; 16]);
        writer.push(3, &address);
        writer.push(4, &encode_srtp(&srtp(3)));
        writer.push(5, &encode_srtp(&srtp(5)));

        let decoded = decode_setup_endpoints(&request).unwrap();
        assert_eq!(decoded.session_id, LegacySessionId::new([7; 16]));
        assert_eq!(decoded.controller.video_port, 50_000);
        assert_eq!(decoded.video_srtp, srtp(3));

        let response = encode_setup_endpoints_response(&SetupEndpointsResponse {
            session_id: decoded.session_id,
            accessory: LegacyRtpAddress {
                ip: "192.0.2.10".parse().unwrap(),
                video_port: 40_000,
                audio_port: 40_001,
            },
            video_srtp: srtp(9),
            audio_srtp: srtp(11),
            video_ssrc: 0x1122_3344,
            audio_ssrc: 0x5566_7788,
        });
        let map = Tlv8Map::parse_bounded(&response, 1024, 32).unwrap();
        assert_eq!(map.get_u8(STATUS).unwrap(), Some(0));
        assert_eq!(map.get_u32(VIDEO_SSRC).unwrap(), Some(0x1122_3344));
        assert_eq!(map.get_u32(AUDIO_SSRC).unwrap(), Some(0x5566_7788));

        let busy = encode_setup_endpoints_status(decoded.session_id, SetupEndpointsStatus::Busy);
        let busy_map = Tlv8Map::parse_bounded(&busy, 256, 8).unwrap();
        assert_eq!(busy_map.get_u8(STATUS).unwrap(), Some(1));
    }

    #[test]
    fn decodes_selected_stream_with_both_video_and_audio_parameters() {
        let mut control = Vec::new();
        let mut w = Tlv8Writer::new(&mut control);
        w.push(1, &[7; 16]);
        w.push_u8(2, 1);

        let mut v_attrs = Vec::new();
        let mut w = Tlv8Writer::new(&mut v_attrs);
        w.push_u16(1, 1280);
        w.push_u16(2, 720);
        w.push_u8(3, 30);

        let mut v_rtp = Vec::new();
        let mut w = Tlv8Writer::new(&mut v_rtp);
        w.push_u8(1, 99);
        w.push_u32(2, 0x1122_3344);
        w.push_u16(3, 800);
        w.push(4, &0.5_f32.to_le_bytes());
        w.push_u16(5, 1200);

        let mut video = Vec::new();
        let mut w = Tlv8Writer::new(&mut video);
        w.push_u8(1, 0);
        w.push(2, &[1, 1, 1, 2, 1, 0, 3, 1, 0]);
        w.push(3, &v_attrs);
        w.push(4, &v_rtp);

        let mut a_params = Vec::new();
        let mut w = Tlv8Writer::new(&mut a_params);
        w.push_u8(1, 1);
        w.push_u8(2, 0);
        w.push_u8(3, 2); // 24 kHz
        w.push_u8(4, 60); // 60 ms LTE bundling

        let mut a_rtp = Vec::new();
        let mut w = Tlv8Writer::new(&mut a_rtp);
        w.push_u8(1, 110);
        w.push_u32(2, 0x5566_7788);
        w.push_u16(3, 24);
        w.push(4, &5.0_f32.to_le_bytes());
        w.push_u8(5, 13);

        let mut audio = Vec::new();
        let mut w = Tlv8Writer::new(&mut audio);
        w.push_u8(1, 3); // Opus
        w.push(2, &a_params);
        w.push(3, &a_rtp);
        w.push_bool(4, false);

        let mut selected = Vec::new();
        let mut w = Tlv8Writer::new(&mut selected);
        w.push(1, &control);
        w.push(2, &video);
        w.push(3, &audio);

        let decoded = decode_selected_stream(&selected).unwrap();
        assert_eq!(decoded.command, LegacyStreamCommand::Start);
        assert_eq!(decoded.video.as_ref().unwrap().maximum_mtu, Some(1200));
        let audio = decoded.audio.unwrap();
        assert_eq!(audio.codec, LegacyAudioCodec::Opus);
        assert_eq!(audio.sample_rate, LegacyAudioSampleRate::Khz24);
        assert_eq!(audio.sample_rate.hz(), 24_000);
        assert_eq!(audio.packet_time_ms, 60);
        assert_eq!(audio.payload_type, 110);
        assert_eq!(audio.ssrc, 0x5566_7788);
        assert_eq!(audio.comfort_noise_payload_type, Some(13));
        assert!(!audio.comfort_noise);
    }

    #[test]
    fn decodes_partial_ios_reconfigure_tlv8_while_keeping_start_strict() {
        let mut v_attrs = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut v_attrs);
            w.push_u16(1, 640);
            w.push_u16(2, 360);
            w.push_u8(3, 15);
        }
        let mut v_rtp = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut v_rtp);
            w.push_u16(3, 299);
            w.push(4, &1.0_f32.to_le_bytes());
            w.push_u16(5, 1100);
        }
        let mut partial_video = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut partial_video);
            w.push(3, &v_attrs);
            w.push(4, &v_rtp);
        }

        let mut a_rtp = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut a_rtp);
            w.push_u16(3, 16);
            w.push(4, &2.5_f32.to_le_bytes());
        }
        let mut partial_audio = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut partial_audio);
            w.push(3, &a_rtp);
        }

        let build_payload = |command: u8| {
            let mut control = Vec::new();
            {
                let mut w = Tlv8Writer::new(&mut control);
                w.push(1, &[9; 16]);
                w.push_u8(2, command);
            }
            let mut selected = Vec::new();
            let mut w = Tlv8Writer::new(&mut selected);
            w.push(1, &control);
            w.push(2, &partial_video);
            w.push(3, &partial_audio);
            selected
        };

        // Start command must stay strict and reject omitted video codec/SSRC/PT.
        assert_eq!(
            decode_selected_stream(&build_payload(1)).unwrap_err(),
            LegacyRtpError::Missing("video codec")
        );

        // Reconfigure command accepts partial iOS TLV8 and merges cleanly.
        let decoded = decode_selected_stream(&build_payload(4)).unwrap();
        assert_eq!(decoded.command, LegacyStreamCommand::Reconfigure);
        assert!(decoded.video.is_none());
        assert!(decoded.audio.is_none());
        let rv = decoded.reconfigure_video.unwrap();
        assert_eq!(rv.codec, None);
        assert_eq!(rv.payload_type, None);
        assert_eq!(rv.ssrc, None);
        assert_eq!(rv.width, Some(640));
        assert_eq!(rv.height, Some(360));
        assert_eq!(rv.frame_rate, Some(15));
        assert_eq!(rv.maximum_bitrate_kbps, Some(299));
        assert_eq!(rv.rtcp_interval_seconds, Some(1.0));
        assert_eq!(rv.maximum_mtu, Some(1100));

        let mut active_video = LegacyVideoParameters {
            codec: 0,
            profile: LegacyH264Profile::Main,
            level: LegacyH264Level::Level40,
            payload_type: 99,
            ssrc: 0x1122_3344,
            maximum_bitrate_kbps: 800,
            rtcp_interval_seconds: 0.5,
            maximum_mtu: Some(1378),
            width: 1280,
            height: 720,
            frame_rate: 30,
        };
        rv.apply_to(&mut active_video);
        assert_eq!(active_video.codec, 0);
        assert_eq!(active_video.payload_type, 99);
        assert_eq!(active_video.ssrc, 0x1122_3344);
        assert_eq!(active_video.width, 640);
        assert_eq!(active_video.height, 360);
        assert_eq!(active_video.frame_rate, 15);
        assert_eq!(active_video.maximum_bitrate_kbps, 299);
        assert_eq!(active_video.rtcp_interval_seconds, 1.0);
        assert_eq!(active_video.maximum_mtu, Some(1100));

        let ra = decoded.reconfigure_audio.unwrap();
        assert_eq!(ra.codec, None);
        assert_eq!(ra.maximum_bitrate_kbps, Some(16));
        assert_eq!(ra.rtcp_interval_seconds, Some(2.5));
    }

    #[test]
    fn debug_redacts_srtp_key_material_and_inline_key_concatenates() {
        let params = srtp(42);
        let debug = format!("{params:?}");
        assert!(debug.contains("LegacySrtpParameters"));
        assert!(!debug.contains("42"));
        assert!(!debug.contains("43"));
        let inline = params.inline_key();
        assert_eq!(&inline[..16], &[42; 16]);
        assert_eq!(&inline[16..], &[43; 14]);
    }
}
