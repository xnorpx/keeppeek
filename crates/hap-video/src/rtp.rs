//! RFC 6184 H.264, RFC 6716 Opus, and RFC 3550 RTCP media packetizers for HAP.
//!
//! This module provides:
//! - [`H264Packetizer`] accepting AVCC or Annex-B access units, stripping AUD
//!   NALs, prepending STAP-A `[SPS, PPS]` (`0x18`, `Marker = false`) before
//!   every IDR slice, fragmenting oversized NALs into FU-A packets within the
//!   negotiated MTU, and setting `Marker = true` strictly on the final packet
//!   of an access unit.
//! - [`OpusRtpPacketizer`] emitting single 20 ms or RFC 6716 Code-3 VBR bundled
//!   60 ms Opus RTP packets using classic HAP sample-rate clock increments.
//! - [`build_rtcp_sr`] and [`parse_rtcp_packet`] for RTCP Sender Reports with
//!   true 64-bit NTP timestamps and bounded controller RTCP RR/BYE validation.

use crate::srtp::AUTH_TAG_LEN;
use std::{error::Error as StdError, fmt};

const RTP_FIXED_HEADER_LEN: usize = 12;
const STAP_A_HEADER: u8 = 0x18;
const FU_A_TYPE: u8 = 28;
const FU_HEADER_LEN: usize = 2;
const NAL_LENGTH_PREFIX: usize = 4;
const MIN_H264_PAYLOAD_LEN: usize = FU_HEADER_LEN + 1;

const NAL_TYPE_IDR: u8 = 5;
const NAL_TYPE_SPS: u8 = 7;
const NAL_TYPE_PPS: u8 = 8;
const NAL_TYPE_AUD: u8 = 9;

const NTP_UNIX_EPOCH_OFFSET_SECS: u64 = 2_208_988_800;
const MAX_RTCP_COMPOUND_PACKETS: usize = 16;
const MAX_OPUS_VBR_FRAME_LEN: usize = 1275;
const MAX_OPUS_BUNDLE_FRAMES: usize = 3;

/// Failure while packetizing video or audio frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketizeError {
    /// Configured payload budget cannot carry an FU-A fragment.
    PayloadTooSmall,
    /// An AVCC length prefix extended past the end of the access unit.
    TruncatedAccessUnit,
    /// An access unit contained a zero-length NAL unit.
    EmptyNal,
    /// An Opus frame was empty or had an invalid framing code for bundling.
    InvalidOpusFrame,
    /// An Opus frame exceeded RFC 6716 Code-3 VBR frame length limit (1275 B).
    OpusFrameTooLarge,
    /// Negotiated audio packet time is not a supported multiple of 20 ms.
    UnsupportedPacketTime(u8),
}

impl fmt::Display for PacketizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooSmall => f.write_str("payload budget cannot carry an FU-A fragment"),
            Self::TruncatedAccessUnit => f.write_str("NAL length prefix exceeds the access unit"),
            Self::EmptyNal => f.write_str("access unit contains a zero-length NAL"),
            Self::InvalidOpusFrame => {
                f.write_str("Opus frame is empty or incompatible with Code-3")
            }
            Self::OpusFrameTooLarge => {
                f.write_str("Opus frame exceeds RFC 6716 1275-byte VBR limit")
            }
            Self::UnsupportedPacketTime(ms) => {
                write!(f, "Opus packet time {ms}ms must be 20, 40, or 60ms")
            }
        }
    }
}

impl StdError for PacketizeError {}

/// Failure while validating an inbound RTCP packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtcpError {
    /// Buffer was shorter than an RTCP header or declared packet length.
    Truncated,
    /// Packet did not carry RTP/RTCP version 2 or a valid RTCP packet type.
    InvalidHeader,
    /// Compound RTCP packet exceeded the bounded sub-packet limit.
    TooManyPackets,
}

impl fmt::Display for RtcpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("RTCP packet is truncated"),
            Self::InvalidHeader => f.write_str("RTCP packet has an invalid version or type"),
            Self::TooManyPackets => {
                write!(
                    f,
                    "compound RTCP exceeds {MAX_RTCP_COMPOUND_PACKETS} packets"
                )
            }
        }
    }
}

impl StdError for RtcpError {}

/// Summary extracted from a validated inbound RTCP compound packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtcpSummary {
    /// Sender SSRC from the first RTCP sub-packet.
    pub ssrc: u32,
    /// True if a Receiver Report (`PT = 201`) was present.
    pub has_receiver_report: bool,
    /// True if a BYE (`PT = 203`) was present.
    pub has_bye: bool,
    /// RTCP packet types encountered in order.
    pub packet_types: Vec<u8>,
}

/// Builds RFC 6184 RTP packets for one H.264 synchronization source.
#[derive(Debug)]
pub struct H264Packetizer {
    payload_type: u8,
    ssrc: u32,
    sequence: u16,
    max_payload: usize,
    cached_sps: Option<Vec<u8>>,
    cached_pps: Option<Vec<u8>>,
    packets_sent: u32,
    octets_sent: u32,
}

impl H264Packetizer {
    /// Creates an H.264 packetizer where `max_payload` is the maximum RTP
    /// payload length in bytes (excluding RTP header and SRTP tag).
    pub const fn new(
        payload_type: u8,
        ssrc: u32,
        initial_sequence: u16,
        max_payload: usize,
    ) -> Self {
        Self {
            payload_type,
            ssrc,
            sequence: initial_sequence,
            max_payload,
            cached_sps: None,
            cached_pps: None,
            packets_sent: 0,
            octets_sent: 0,
        }
    }

    /// Creates an H.264 packetizer from a negotiated HAP `Maximum MTU` value,
    /// reserving bytes for the 12-byte RTP header and 10-byte SRTP auth tag.
    pub const fn from_max_mtu(
        payload_type: u8,
        ssrc: u32,
        initial_sequence: u16,
        max_mtu: u16,
    ) -> Self {
        let max_payload = (max_mtu as usize).saturating_sub(RTP_FIXED_HEADER_LEN + AUTH_TAG_LEN);
        Self::new(payload_type, ssrc, initial_sequence, max_payload)
    }

    /// Pre-seeds cached SPS and PPS NAL units used for STAP-A before IDRs.
    pub fn set_parameter_sets(&mut self, sps: &[u8], pps: &[u8]) {
        if !sps.is_empty() {
            self.cached_sps = Some(sps.to_vec());
        }
        if !pps.is_empty() {
            self.cached_pps = Some(pps.to_vec());
        }
    }

    /// Updates payload type and maximum MTU in place (e.g., on HAP `Reconfigure`)
    /// without resetting sequence numbers, cached SPS/PPS, or cumulative RTCP SR counters.
    pub const fn update_transport(&mut self, payload_type: u8, max_mtu: u16) {
        self.payload_type = payload_type & 0x7F;
        self.max_payload = (max_mtu as usize).saturating_sub(RTP_FIXED_HEADER_LEN + AUTH_TAG_LEN);
    }

    /// Returns the sequence number the next emitted packet will carry.
    pub const fn next_sequence(&self) -> u16 {
        self.sequence
    }

    /// Returns the cumulative RTP packet count for RTCP Sender Reports.
    pub const fn packets_sent(&self) -> u32 {
        self.packets_sent
    }

    /// Returns the cumulative RTP payload octet count for RTCP Sender Reports.
    pub const fn octets_sent(&self) -> u32 {
        self.octets_sent
    }

    /// Appends RTP packets for one 4-byte length-prefixed AVCC access unit.
    ///
    /// # Errors
    ///
    /// Returns [`PacketizeError`] if `max_payload` is too small or the AVCC
    /// buffer contains a zero-length or truncated NAL unit.
    pub fn packetize_avcc(
        &mut self,
        access_unit: &[u8],
        timestamp: u32,
        output: &mut Vec<Vec<u8>>,
    ) -> Result<(), PacketizeError> {
        let nals = parse_avcc_nals(access_unit)?;
        self.packetize_nals(&nals, timestamp, output)
    }

    /// Appends RTP packets for one Annex-B (`00 00 01` / `00 00 00 01`) access unit.
    ///
    /// # Errors
    ///
    /// Returns [`PacketizeError::PayloadTooSmall`] if `max_payload` cannot fit
    /// an FU-A fragment.
    pub fn packetize_annexb(
        &mut self,
        access_unit: &[u8],
        timestamp: u32,
        output: &mut Vec<Vec<u8>>,
    ) -> Result<(), PacketizeError> {
        let nals = parse_annexb_nals(access_unit);
        self.packetize_nals(&nals, timestamp, output)
    }

    fn packetize_nals(
        &mut self,
        nals: &[&[u8]],
        timestamp: u32,
        output: &mut Vec<Vec<u8>>,
    ) -> Result<(), PacketizeError> {
        if self.max_payload < MIN_H264_PAYLOAD_LEN {
            return Err(PacketizeError::PayloadTooSmall);
        }

        let mut has_idr = false;
        for nal in nals {
            if nal.is_empty() {
                return Err(PacketizeError::EmptyNal);
            }
            match nal[0] & 0x1F {
                NAL_TYPE_SPS => self.cached_sps = Some((*nal).to_vec()),
                NAL_TYPE_PPS => self.cached_pps = Some((*nal).to_vec()),
                NAL_TYPE_IDR => has_idr = true,
                _ => {}
            }
        }

        let first = output.len();
        let mut emitted_idr_params = false;
        for nal in nals {
            let nal_type = nal[0] & 0x1F;
            if nal_type == NAL_TYPE_AUD {
                continue;
            }
            if has_idr && matches!(nal_type, NAL_TYPE_SPS | NAL_TYPE_PPS) {
                continue;
            }
            if has_idr && !emitted_idr_params {
                self.emit_parameter_sets(timestamp, output);
                emitted_idr_params = true;
            }
            self.emit_nal(nal, timestamp, output);
        }

        if output.len() > first
            && let Some(last) = output.last_mut()
        {
            last[1] |= 0x80;
        }
        Ok(())
    }

    fn emit_parameter_sets(&mut self, timestamp: u32, output: &mut Vec<Vec<u8>>) {
        let (Some(sps), Some(pps)) = (self.cached_sps.clone(), self.cached_pps.clone()) else {
            return;
        };
        if let (Ok(sps_len), Ok(pps_len)) = (u16::try_from(sps.len()), u16::try_from(pps.len())) {
            let stap_len = 1_usize
                .saturating_add(2)
                .saturating_add(sps.len())
                .saturating_add(2)
                .saturating_add(pps.len());
            if stap_len <= self.max_payload {
                let mut stap = Vec::with_capacity(stap_len);
                stap.push(STAP_A_HEADER);
                stap.extend_from_slice(&sps_len.to_be_bytes());
                stap.extend_from_slice(&sps);
                stap.extend_from_slice(&pps_len.to_be_bytes());
                stap.extend_from_slice(&pps);
                output.push(self.packet(timestamp, &stap));
                return;
            }
        }
        self.emit_nal(&sps, timestamp, output);
        self.emit_nal(&pps, timestamp, output);
    }

    fn emit_nal(&mut self, nal: &[u8], timestamp: u32, output: &mut Vec<Vec<u8>>) {
        if nal.len() <= self.max_payload {
            output.push(self.packet(timestamp, nal));
            return;
        }
        let header = nal[0];
        let indicator = (header & 0xE0) | FU_A_TYPE;
        let nal_type = header & 0x1F;
        let budget = self.max_payload - FU_HEADER_LEN;
        let mut body = &nal[1..];
        let mut start = true;
        while !body.is_empty() {
            let take = budget.min(body.len());
            let last = take == body.len();
            let mut fu_header = nal_type;
            if start {
                fu_header |= 0x80;
            }
            if last {
                fu_header |= 0x40;
            }
            let mut payload = Vec::with_capacity(FU_HEADER_LEN + take);
            payload.push(indicator);
            payload.push(fu_header);
            payload.extend_from_slice(&body[..take]);
            output.push(self.packet(timestamp, &payload));
            body = &body[take..];
            start = false;
        }
    }

    fn packet(&mut self, timestamp: u32, payload: &[u8]) -> Vec<u8> {
        let pkt = build_rtp_packet(
            self.payload_type,
            false,
            self.sequence,
            timestamp,
            self.ssrc,
            payload,
        );
        self.sequence = self.sequence.wrapping_add(1);
        self.packets_sent = self.packets_sent.wrapping_add(1);
        self.octets_sent = self.octets_sent.wrapping_add(payload.len() as u32);
        pkt
    }
}

fn parse_avcc_nals(access_unit: &[u8]) -> Result<Vec<&[u8]>, PacketizeError> {
    let mut nals = Vec::new();
    let mut offset = 0_usize;
    while offset < access_unit.len() {
        let prefix_end = offset
            .checked_add(NAL_LENGTH_PREFIX)
            .filter(|&end| end <= access_unit.len())
            .ok_or(PacketizeError::TruncatedAccessUnit)?;
        let length = u32::from_be_bytes([
            access_unit[offset],
            access_unit[offset + 1],
            access_unit[offset + 2],
            access_unit[offset + 3],
        ]) as usize;
        if length == 0 {
            return Err(PacketizeError::EmptyNal);
        }
        let nal_end = prefix_end
            .checked_add(length)
            .filter(|&end| end <= access_unit.len())
            .ok_or(PacketizeError::TruncatedAccessUnit)?;
        nals.push(&access_unit[prefix_end..nal_end]);
        offset = nal_end;
    }
    Ok(nals)
}

fn parse_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0_usize;
    let mut current_start: Option<usize> = None;

    while i < data.len() {
        let start_code_len = if i + 3 < data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            4
        } else if i + 2 < data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else {
            0
        };

        if start_code_len > 0 {
            if let Some(start) = current_start
                && start < i
            {
                nals.push(&data[start..i]);
            }
            i += start_code_len;
            current_start = Some(i);
        } else {
            i += 1;
        }
    }
    if let Some(start) = current_start
        && start < data.len()
    {
        nals.push(&data[start..]);
    }
    nals
}

/// Builds RFC 3550 Opus RTP packets with classic HAP timestamp increments and
/// optional RFC 6716 Code-3 VBR bundling (for 60 ms LTE/remote sessions).
#[derive(Debug)]
pub struct OpusRtpPacketizer {
    payload_type: u8,
    ssrc: u32,
    sequence: u16,
    timestamp: u32,
    timestamp_increment: u32,
    frames_per_packet: usize,
    pending_frames: Vec<Vec<u8>>,
    packets_sent: u32,
    octets_sent: u32,
}

impl OpusRtpPacketizer {
    /// Creates an Opus RTP packetizer for the negotiated HAP sample rate
    /// (`8_000`, `16_000`, or `24_000` Hz) and packet time (`20`, `40`, or `60` ms).
    ///
    /// # Errors
    ///
    /// Returns [`PacketizeError::UnsupportedPacketTime`] if `packet_time_ms`
    /// is not `20`, `40`, or `60`.
    pub fn new(
        payload_type: u8,
        ssrc: u32,
        initial_sequence: u16,
        initial_timestamp: u32,
        sample_rate_hz: u32,
        packet_time_ms: u8,
    ) -> Result<Self, PacketizeError> {
        let frames_per_packet = match packet_time_ms {
            20 => 1,
            40 => 2,
            60 => 3,
            other => return Err(PacketizeError::UnsupportedPacketTime(other)),
        };
        let timestamp_increment = sample_rate_hz * u32::from(packet_time_ms) / 1_000;
        Ok(Self {
            payload_type,
            ssrc,
            sequence: initial_sequence,
            timestamp: initial_timestamp,
            timestamp_increment,
            frames_per_packet,
            pending_frames: Vec::with_capacity(frames_per_packet),
            packets_sent: 0,
            octets_sent: 0,
        })
    }

    /// Returns the classic HAP RTP timestamp increment per emitted packet.
    pub const fn timestamp_increment(&self) -> u32 {
        self.timestamp_increment
    }

    /// Returns the RTP timestamp that the next emitted packet will carry.
    pub const fn next_timestamp(&self) -> u32 {
        self.timestamp
    }

    /// Returns the cumulative RTP packet count for RTCP Sender Reports.
    pub const fn packets_sent(&self) -> u32 {
        self.packets_sent
    }

    /// Returns the cumulative RTP payload octet count for RTCP Sender Reports.
    pub const fn octets_sent(&self) -> u32 {
        self.octets_sent
    }

    /// Pushes one 20 ms single-frame Opus packet and emits an RTP packet once
    /// `packet_time_ms / 20` frames have been collected.
    ///
    /// # Errors
    ///
    /// Returns [`PacketizeError::InvalidOpusFrame`] or
    /// [`PacketizeError::OpusFrameTooLarge`] if bundling fails.
    pub fn push_frame_20ms(
        &mut self,
        opus_packet: &[u8],
    ) -> Result<Option<Vec<u8>>, PacketizeError> {
        if opus_packet.is_empty() {
            return Err(PacketizeError::InvalidOpusFrame);
        }
        if self.frames_per_packet == 1 {
            return Ok(Some(self.emit_payload(opus_packet)));
        }
        if opus_packet[0] & 0x03 != 0 {
            return Err(PacketizeError::InvalidOpusFrame);
        }
        if let Some(first) = self.pending_frames.first()
            && (first[0] & 0xFC) != (opus_packet[0] & 0xFC)
        {
            self.pending_frames.clear();
        }
        self.pending_frames.push(opus_packet.to_vec());
        if self.pending_frames.len() < self.frames_per_packet {
            return Ok(None);
        }
        let refs: Vec<&[u8]> = self.pending_frames.iter().map(Vec::as_slice).collect();
        let bundled = bundle_opus_vbr(&refs)?;
        self.pending_frames.clear();
        Ok(Some(self.emit_payload(&bundled)))
    }

    fn emit_payload(&mut self, payload: &[u8]) -> Vec<u8> {
        let pkt = build_rtp_packet(
            self.payload_type,
            false,
            self.sequence,
            self.timestamp,
            self.ssrc,
            payload,
        );
        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(self.timestamp_increment);
        self.packets_sent = self.packets_sent.wrapping_add(1);
        self.octets_sent = self.octets_sent.wrapping_add(payload.len() as u32);
        pkt
    }
}

/// Bundles 1 to 3 single-frame 20 ms Opus packets into one RFC 6716 Code-3 VBR packet.
///
/// # Errors
///
/// Returns [`PacketizeError::InvalidOpusFrame`] if `frames` is empty, exceeds
/// 3 frames, contains a non-Code-0 frame, or mixes TOC configs, or
/// [`PacketizeError::OpusFrameTooLarge`] if a non-final frame exceeds 1275 bytes.
pub fn bundle_opus_vbr(frames: &[&[u8]]) -> Result<Vec<u8>, PacketizeError> {
    if frames.is_empty() || frames.len() > MAX_OPUS_BUNDLE_FRAMES {
        return Err(PacketizeError::InvalidOpusFrame);
    }
    if frames.len() == 1 {
        if frames[0].is_empty() {
            return Err(PacketizeError::InvalidOpusFrame);
        }
        return Ok(frames[0].to_vec());
    }
    let first_toc = *frames[0].first().ok_or(PacketizeError::InvalidOpusFrame)?;
    if first_toc & 0x03 != 0 {
        return Err(PacketizeError::InvalidOpusFrame);
    }
    let toc_prefix = first_toc & 0xFC;
    for frame in frames {
        let Some(&toc) = frame.first() else {
            return Err(PacketizeError::InvalidOpusFrame);
        };
        if (toc & 0x03) != 0 || (toc & 0xFC) != toc_prefix {
            return Err(PacketizeError::InvalidOpusFrame);
        }
    }

    let mut out = Vec::new();
    out.push(toc_prefix | 0x03); // Code 3
    out.push(0x80 | (frames.len() as u8)); // VBR=1, padding=0, M=frames.len()
    for frame in &frames[..frames.len() - 1] {
        let len = frame.len() - 1; // Payload excluding per-frame TOC byte.
        encode_opus_frame_length(len, &mut out)?;
    }
    for frame in frames {
        out.extend_from_slice(&frame[1..]);
    }
    Ok(out)
}

fn encode_opus_frame_length(len: usize, out: &mut Vec<u8>) -> Result<(), PacketizeError> {
    if len <= 251 {
        out.push(len as u8);
        Ok(())
    } else if len <= MAX_OPUS_VBR_FRAME_LEN {
        let adjusted = len - 252;
        out.push((252 + (adjusted % 4)) as u8);
        out.push((adjusted / 4) as u8);
        Ok(())
    } else {
        Err(PacketizeError::OpusFrameTooLarge)
    }
}

/// Builds a 28-byte RFC 3550 RTCP Sender Report (`PT = 200`) with a true 64-bit
/// NTP timestamp derived from `unix_secs` and `subsec_nanos`.
pub fn build_rtcp_sr(
    ssrc: u32,
    unix_secs: u64,
    subsec_nanos: u32,
    rtp_timestamp: u32,
    packet_count: u32,
    octet_count: u32,
) -> Vec<u8> {
    let clamped_nanos = u64::from(subsec_nanos.min(999_999_999));
    let ntp_msw = unix_secs.wrapping_add(NTP_UNIX_EPOCH_OFFSET_SECS) as u32;
    let ntp_lsw = ((clamped_nanos << 32) / 1_000_000_000) as u32;

    let mut out = Vec::with_capacity(28);
    out.extend_from_slice(&[0x80, 200, 0x00, 0x06]);
    out.extend_from_slice(&ssrc.to_be_bytes());
    out.extend_from_slice(&ntp_msw.to_be_bytes());
    out.extend_from_slice(&ntp_lsw.to_be_bytes());
    out.extend_from_slice(&rtp_timestamp.to_be_bytes());
    out.extend_from_slice(&packet_count.to_be_bytes());
    out.extend_from_slice(&octet_count.to_be_bytes());
    out
}

/// Validates a bounded inbound RTCP compound packet for controller liveness.
///
/// # Errors
///
/// Returns [`RtcpError`] if the buffer is truncated, has an invalid RTCP
/// version or packet type, or exceeds 16 compound sub-packets.
pub fn parse_rtcp_packet(packet: &[u8]) -> Result<RtcpSummary, RtcpError> {
    if packet.len() < 8 {
        return Err(RtcpError::Truncated);
    }
    let mut offset = 0_usize;
    let mut first_ssrc = None;
    let mut has_receiver_report = false;
    let mut has_bye = false;
    let mut packet_types = Vec::new();

    while offset < packet.len() {
        if packet_types.len() >= MAX_RTCP_COMPOUND_PACKETS {
            return Err(RtcpError::TooManyPackets);
        }
        if packet.len() - offset < 4 {
            return Err(RtcpError::Truncated);
        }
        let version = packet[offset] >> 6;
        let pt = packet[offset + 1];
        if version != 2 || !(192..=223).contains(&pt) {
            return Err(RtcpError::InvalidHeader);
        }
        let words_minus_one =
            usize::from(u16::from_be_bytes([packet[offset + 2], packet[offset + 3]]));
        let sub_len = (words_minus_one + 1)
            .checked_mul(4)
            .ok_or(RtcpError::Truncated)?;
        let end = offset
            .checked_add(sub_len)
            .filter(|&end| end <= packet.len())
            .ok_or(RtcpError::Truncated)?;
        if first_ssrc.is_none() {
            if sub_len < 8 {
                return Err(RtcpError::Truncated);
            }
            first_ssrc = Some(u32::from_be_bytes([
                packet[offset + 4],
                packet[offset + 5],
                packet[offset + 6],
                packet[offset + 7],
            ]));
        }
        if pt == 201 {
            has_receiver_report = true;
        } else if pt == 203 {
            has_bye = true;
        }
        packet_types.push(pt);
        offset = end;
    }

    Ok(RtcpSummary {
        ssrc: first_ssrc.ok_or(RtcpError::Truncated)?,
        has_receiver_report,
        has_bye,
        packet_types,
    })
}

fn build_rtp_packet(
    payload_type: u8,
    marker: bool,
    sequence: u16,
    timestamp: u32,
    ssrc: u32,
    payload: &[u8],
) -> Vec<u8> {
    let mut out = Vec::with_capacity(RTP_FIXED_HEADER_LEN + payload.len());
    out.push(0x80);
    out.push((payload_type & 0x7F) | if marker { 0x80 } else { 0 });
    out.extend_from_slice(&sequence.to_be_bytes());
    out.extend_from_slice(&timestamp.to_be_bytes());
    out.extend_from_slice(&ssrc.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn avcc(nals: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
        out
    }

    fn payload(packet: &[u8]) -> &[u8] {
        &packet[RTP_FIXED_HEADER_LEN..]
    }

    #[test]
    fn prepends_stap_a_sps_pps_before_idr_strips_aud_and_marks_only_last() {
        let mut p = H264Packetizer::from_max_mtu(99, 0x1234_5678, 7, 1378);
        let sps = [0x67, 0x42, 0xE0, 0x1F];
        let pps = [0x68, 0xCE, 0x38, 0x80];
        let aud = [0x09, 0x10];
        let idr = [0x65, 0x88, 0x84, 0x21];

        let mut out = Vec::new();
        p.packetize_avcc(&avcc(&[&aud, &sps, &pps, &idr]), 900, &mut out)
            .unwrap();
        assert_eq!(out.len(), 2);
        // Packet 0: STAP-A [SPS, PPS] with Marker=false.
        assert_eq!(out[0][1] & 0x80, 0);
        let stap = payload(&out[0]);
        assert_eq!(stap[0], STAP_A_HEADER);
        assert_eq!(&stap[1..3], &(sps.len() as u16).to_be_bytes());
        assert_eq!(&stap[3..7], &sps);
        assert_eq!(&stap[7..9], &(pps.len() as u16).to_be_bytes());
        assert_eq!(&stap[9..13], &pps);
        // Packet 1: IDR with Marker=true.
        assert_eq!(out[1][1] & 0x80, 0x80);
        assert_eq!(payload(&out[1]), &idr);

        // Next IDR without inline SPS/PPS still gets cached STAP-A prepended.
        let mut out2 = Vec::new();
        let mut annexb = Vec::new();
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&aud);
        annexb.extend_from_slice(&[0, 0, 1]);
        annexb.extend_from_slice(&idr);
        p.packetize_annexb(&annexb, 3900, &mut out2).unwrap();
        assert_eq!(out2.len(), 2);
        assert_eq!(payload(&out2[0])[0], STAP_A_HEADER);
        assert_eq!(out2[0][1] & 0x80, 0);
        assert_eq!(out2[1][1] & 0x80, 0x80);
    }

    #[test]
    fn fragments_large_nal_into_fu_a_within_mtu_and_checks_overflow() {
        let mut p = H264Packetizer::new(99, 1, 0, 10);
        let mut nal = vec![0x65];
        nal.extend(1..=40_u8);
        let mut out = Vec::new();
        p.packetize_avcc(&avcc(&[&nal]), 0, &mut out).unwrap();

        assert!(out.len() > 1);
        let mut reassembled = vec![0x65];
        for (idx, pkt) in out.iter().enumerate() {
            assert!(payload(pkt).len() <= 10);
            let body = payload(pkt);
            assert_eq!(body[0], 0x60 | FU_A_TYPE);
            assert_eq!(body[1] & 0x1F, 0x05);
            assert_eq!(body[1] & 0x80 != 0, idx == 0);
            assert_eq!(body[1] & 0x40 != 0, idx == out.len() - 1);
            assert_eq!(pkt[1] & 0x80 != 0, idx == out.len() - 1);
            reassembled.extend_from_slice(&body[2..]);
        }
        assert_eq!(reassembled, nal);

        // Overflowing 0xFFFF_FFFF AVCC prefix must fail cleanly.
        assert_eq!(
            p.packetize_avcc(&[0xFF, 0xFF, 0xFF, 0xFF, 0x65], 0, &mut Vec::new()),
            Err(PacketizeError::TruncatedAccessUnit)
        );
    }

    #[test]
    fn opus_packetizer_uses_classic_hap_clocks_and_code3_vbr_bundling() {
        let mut p16_20 = OpusRtpPacketizer::new(110, 1, 10, 1000, 16_000, 20).unwrap();
        assert_eq!(p16_20.timestamp_increment(), 320);
        let pkt = p16_20.push_frame_20ms(&[0xB8, 1, 2, 3]).unwrap().unwrap();
        assert_eq!(u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]), 1000);
        assert_eq!(p16_20.next_timestamp(), 1320);

        let mut p24_60 = OpusRtpPacketizer::new(110, 2, 20, 5000, 24_000, 60).unwrap();
        assert_eq!(p24_60.timestamp_increment(), 1440);
        assert!(
            p24_60
                .push_frame_20ms(&[0xF8, 0xAA, 0xBB])
                .unwrap()
                .is_none()
        );
        let mut medium_frame = vec![0xF8];
        medium_frame.extend(vec![0xCC; 260]);
        assert!(p24_60.push_frame_20ms(&medium_frame).unwrap().is_none());
        let bundled_rtp = p24_60
            .push_frame_20ms(&[0xF8, 0xDD, 0xEE, 0xFF])
            .unwrap()
            .unwrap();
        assert_eq!(p24_60.next_timestamp(), 6440);

        let body = payload(&bundled_rtp);
        assert_eq!(body[0], 0xF8 | 0x03); // Code 3
        assert_eq!(body[1], 0x83); // VBR + 3 frames
        assert_eq!(body[2], 2); // Frame 0 len = 2
        // Frame 1 len = 260 => 252 + (8 % 4) = 252, (8 / 4) = 2 => 4*2 + 252 = 260!
        assert_eq!(body[3], 252);
        assert_eq!(body[4], 2);
        assert_eq!(&body[5..7], &[0xAA, 0xBB]);
        assert_eq!(&body[7..267], &vec![0xCC; 260][..]);
        assert_eq!(&body[267..270], &[0xDD, 0xEE, 0xFF]);
    }

    #[test]
    fn builds_rtcp_sr_with_true_64bit_ntp_and_parses_compound_rr_bye() {
        let sr = build_rtcp_sr(0x1122_3344, 1_700_000_000, 500_000_000, 90_000, 42, 12_345);
        assert_eq!(sr.len(), 28);
        assert_eq!(&sr[0..4], &[0x80, 200, 0x00, 0x06]);
        let ntp_msw = u32::from_be_bytes([sr[8], sr[9], sr[10], sr[11]]);
        let ntp_lsw = u32::from_be_bytes([sr[12], sr[13], sr[14], sr[15]]);
        assert_eq!(
            ntp_msw,
            (1_700_000_000_u64 + NTP_UNIX_EPOCH_OFFSET_SECS) as u32
        );
        assert_eq!(ntp_lsw, 0x8000_0000); // Exact 0.5 seconds in 32-bit NTP fraction!

        // Compound RTCP: RR (PT=201, 8 bytes) + BYE (PT=203, 8 bytes).
        let compound = [
            0x80, 201, 0x00, 0x01, 0xCA, 0xFE, 0xBA, 0xBE, 0x81, 203, 0x00, 0x01, 0xCA, 0xFE, 0xBA,
            0xBE,
        ];
        let summary = parse_rtcp_packet(&compound).unwrap();
        assert_eq!(summary.ssrc, 0xCAFE_BABE);
        assert!(summary.has_receiver_report);
        assert!(summary.has_bye);
        assert_eq!(summary.packet_types, vec![201, 203]);
    }

    #[test]
    fn sei_on_idr_is_emitted_after_stap_a_parameter_sets() {
        let mut p = H264Packetizer::from_max_mtu(99, 0x1234, 1, 1200);
        let mut au = Vec::new();
        // [AUD(9), SPS(7), PPS(8), SEI(6), IDR(5)]
        for nal in [
            &[0x09_u8, 0x10][..],
            &[0x67, 0x64, 0x00, 0x1F][..],
            &[0x68, 0xEE, 0x3C, 0x80][..],
            &[0x06, 0x05, 0x01, 0xAA][..],
            &[0x65, 0x88, 0x84, 0x21][..],
        ] {
            au.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            au.extend_from_slice(nal);
        }
        let mut out = Vec::new();
        p.packetize_avcc(&au, 90_000, &mut out).unwrap();
        assert_eq!(out.len(), 3);
        // Packet 0 must be STAP-A containing [SPS, PPS], BEFORE SEI and IDR.
        assert_eq!(payload(&out[0])[0], STAP_A_HEADER);
        assert_eq!(payload(&out[1])[0] & 0x1F, 6); // SEI
        assert_eq!(payload(&out[2])[0] & 0x1F, NAL_TYPE_IDR); // IDR
        assert_eq!(out[2][1] & 0x80, 0x80); // Marker bit on last packet
    }

    #[test]
    fn update_transport_preserves_sequence_counters_and_parameter_sets() {
        let mut p = H264Packetizer::from_max_mtu(99, 0x5678, 100, 1200);
        p.set_parameter_sets(&[0x67, 0x42, 0x00, 0x1E], &[0x68, 0xCE, 0x38, 0x80]);
        let mut au = Vec::new();
        let idr = [0x65_u8, 0x88, 0x01, 0x02];
        au.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        au.extend_from_slice(&idr);
        let mut out = Vec::new();
        p.packetize_avcc(&au, 1_000, &mut out).unwrap();
        let packets_before = p.packets_sent();
        let octets_before = p.octets_sent();
        let seq_before = p.next_sequence();

        p.update_transport(102, 500);
        assert_eq!(p.packets_sent(), packets_before);
        assert_eq!(p.octets_sent(), octets_before);
        assert_eq!(p.next_sequence(), seq_before);

        out.clear();
        p.packetize_avcc(&au, 4_000, &mut out).unwrap();
        assert_eq!(out.len(), 2); // Cached SPS/PPS still emitted as STAP-A before IDR
        assert_eq!(out[0][1] & 0x7F, 102);
        assert_eq!(p.packets_sent(), packets_before + 2);
        assert!(p.octets_sent() > octets_before);
    }
}
