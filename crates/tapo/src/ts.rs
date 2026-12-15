//! Bounded zero-unsafe 188-byte MPEG-TS PAT/PMT/PES demuxer and `audio/mp2t` muxer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::error::{Error, ErrorKind};
use crate::{MEDIA_PART_MAX, TS_RESYNC_BYTES_MAX};

// ponytail: Implemented a bounded 188-byte PAT/PMT/PES parser directly in `crates/tapo/src/ts.rs`
// instead of pulling `mpeg2ts-reader`, avoiding extra dependency tree churn while enforcing
// strict resync caps, Tapo 0x90/0x91/Opus detection, VPS/SPS/PPS injection, and silence checks.

/// Standard MPEG-TS packet length in bytes.
pub const TS_PACKET_LEN: usize = 188;
/// Hub-child (H200) talkback PCMA payload size per 120 ms group (960 samples @ 8 kHz).
pub const HUB_CHILD_TALKBACK_FRAME_BYTES: usize = 960;
/// Hub-child (H200) talkback MPEG-TS group size (PAT + PMT + 6 PES packets = 1504 bytes).
pub const HUB_CHILD_TALKBACK_GROUP_BYTES: usize = 8 * TS_PACKET_LEN;
/// Hub-child (H200) talkback PTS increment per 120 ms group at 90 kHz.
pub const HUB_CHILD_TALKBACK_PTS_STEP_90KHZ: u64 = 10_800;
const TS_SYNC_BYTE: u8 = 0x47;
const TS_BUFFER_MAX: usize = 2 * MEDIA_PART_MAX;
const PES_BUFFER_MAX: usize = MEDIA_PART_MAX;
const PTS_WRAP_MOD: u64 = 1 << 33;
const MAX_DISCONTINUITY_JUMP_90KHZ: u64 = 90_000 * 10;
const MAX_CONSECUTIVE_CORRUPT_TS_PACKETS: u32 = 16;
const MAX_CONSECUTIVE_PES_OVERFLOWS: u32 = 8;
const TRACKS_MAX: usize = 8;

/// Detected MPEG-TS video codec from PMT evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum VideoCodec {
    /// H.264 / AVC (`stream_type = 0x1B`).
    H264,
    /// H.265 / HEVC (`stream_type = 0x24`).
    H265,
}

/// Detected MPEG-TS audio codec and sample rate from PMT/descriptor evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum AudioCodec {
    /// G.711 A-law at 8 kHz (`stream_type = 0x90`).
    Pcma8k,
    /// G.711 mu-law at 16 kHz (`stream_type = 0x91`).
    Pcmu16k,
    /// Opus audio (`stream_type = 0x06` with Opus descriptor).
    Opus,
    /// AAC audio (`stream_type = 0x0F` or `0x11`).
    Aac,
}

/// Codec classification for an elementary PID discovered in the PMT.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrackCodec {
    /// Video elementary stream.
    Video(VideoCodec),
    /// Audio elementary stream.
    Audio(AudioCodec),
    /// Unrecognized PMT `stream_type` preserved for diagnostics.
    Unknown(u8),
}

/// Media payload category emitted by [`TsDemuxer`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SampleCodec {
    /// Video frame with detected codec.
    Video(VideoCodec),
    /// Audio frame with detected codec.
    Audio(AudioCodec),
}

/// Demuxed elementary-stream unit with timestamps, keyframe flags, and diagnostics.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DemuxedSample {
    /// Elementary PID from the PMT.
    pub pid: u16,
    /// Codec detected from PMT evidence.
    pub codec: SampleCodec,
    /// Unwrapped monotonic 90 kHz PTS when present in the PES header.
    pub pts_90khz: Option<u64>,
    /// Unwrapped monotonic 90 kHz DTS when present in the PES header.
    pub dts_90khz: Option<u64>,
    /// True if a TS discontinuity indicator, PTS backward jump, or large gap occurred.
    pub discontinuity: bool,
    /// True for H.264 IDR or H.265 IRAP keyframes.
    pub is_keyframe: bool,
    /// True when a video keyframe lacked VPS/SPS/PPS with no cached parameter sets.
    pub missing_parameter_sets: bool,
    /// True if an audio packet contains only constant digital silence bytes.
    pub is_digital_silence: bool,
    /// Elementary payload bytes (with cached parameter sets injected on keyframes if needed).
    pub data: Vec<u8>,
}

/// Per-stream diagnostics exposing silent audio and unknown PMT tracks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TsDiagnostics {
    /// Detected video codec if PMT declared one.
    pub video_codec: Option<VideoCodec>,
    /// Detected audio codec if PMT declared one.
    pub audio_codec: Option<AudioCodec>,
    /// Unknown PMT stream types encountered.
    pub unknown_stream_types: Vec<u8>,
    /// Total audio packets observed.
    pub audio_packets: u64,
    /// Audio packets consisting solely of constant digital silence.
    pub silent_audio_packets: u64,
    /// Keyframes observed without any cached parameter sets.
    pub missing_parameter_set_frames: u64,
    /// Total bytes discarded while resynchronizing corrupted framing.
    pub resync_discarded_bytes: u64,
    /// Recoverable TS packets discarded due to invalid adaptation lengths.
    pub corrupt_packets: u64,
    /// Recoverable PES buffers dropped upon exceeding `PES_BUFFER_MAX`.
    pub pes_overflows: u64,
}

impl TsDiagnostics {
    /// Reports whether an audio track exists but has produced only digital silence so far.
    #[must_use]
    pub const fn audio_present_but_silent(&self) -> bool {
        self.audio_codec.is_some()
            && self.audio_packets > 0
            && self.silent_audio_packets == self.audio_packets
    }
}

#[derive(Default)]
struct ParamSetCache {
    h264_sps: Option<Vec<u8>>,
    h264_pps: Option<Vec<u8>>,
    h265_vps: Option<Vec<u8>>,
    h265_sps: Option<Vec<u8>>,
    h265_pps: Option<Vec<u8>>,
}

struct TrackState {
    codec: TrackCodec,
    pes_buf: Vec<u8>,
    expected_len: Option<usize>,
    pending_pts: Option<u64>,
    pending_dts: Option<u64>,
    pending_discontinuity: bool,
    last_pts_33: Option<u64>,
    pts_wraps: u64,
    last_dts_33: Option<u64>,
    dts_wraps: u64,
}

impl TrackState {
    const fn new(codec: TrackCodec) -> Self {
        Self {
            codec,
            pes_buf: Vec::new(),
            expected_len: None,
            pending_pts: None,
            pending_dts: None,
            pending_discontinuity: false,
            last_pts_33: None,
            pts_wraps: 0,
            last_dts_33: None,
            dts_wraps: 0,
        }
    }
}

/// Bounded streaming 188-byte MPEG-TS PAT/PMT/PES demuxer.
pub struct TsDemuxer {
    buffer: Vec<u8>,
    pmt_pid: Option<u16>,
    tracks: BTreeMap<u16, TrackState>,
    param_cache: ParamSetCache,
    diagnostics: TsDiagnostics,
    resync_run_bytes: usize,
    consecutive_corrupt_packets: u32,
    consecutive_pes_overflows: u32,
}

impl Default for TsDemuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for TsDemuxer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TsDemuxer")
            .field("buffered_bytes", &self.buffer.len())
            .field("pmt_pid", &self.pmt_pid)
            .field("track_count", &self.tracks.len())
            .finish_non_exhaustive()
    }
}

impl TsDemuxer {
    /// Creates an empty MPEG-TS demuxer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer: Vec::with_capacity(8192),
            pmt_pid: None,
            tracks: BTreeMap::new(),
            param_cache: ParamSetCache::default(),
            diagnostics: TsDiagnostics::default(),
            resync_run_bytes: 0,
            consecutive_corrupt_packets: 0,
            consecutive_pes_overflows: 0,
        }
    }

    /// Returns accumulated codec, silence, and resync diagnostics.
    #[must_use]
    pub const fn diagnostics(&self) -> &TsDiagnostics {
        &self.diagnostics
    }

    /// Feeds bytes into the bounded TS buffer.
    ///
    /// # Errors
    /// Returns [`ErrorKind::LimitExceeded`] if the internal buffer would exceed 2 MiB.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.len() > TS_BUFFER_MAX.saturating_sub(self.buffer.len()) {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        self.buffer.extend_from_slice(bytes);
        Ok(())
    }

    /// Demuxes all complete packets currently buffered and returns emitted samples.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if resync exceeds [`TS_RESYNC_BYTES_MAX`]
    /// or a PES buffer exceeds [`MEDIA_PART_MAX`].
    pub fn drain_samples(&mut self) -> Result<Vec<DemuxedSample>, Error> {
        let mut samples = Vec::new();
        while self.sync_next_packet()? {
            let mut packet = [0u8; TS_PACKET_LEN];
            packet.copy_from_slice(&self.buffer[..TS_PACKET_LEN]);
            self.buffer.drain(..TS_PACKET_LEN);
            self.process_packet(&packet, &mut samples)?;
        }
        Ok(samples)
    }

    /// Flushes any trailing unbounded video PES at clean stream end.
    pub fn finish(&mut self) -> Vec<DemuxedSample> {
        let mut out = Vec::new();
        let pids: Vec<u16> = self.tracks.keys().copied().collect();
        for pid in pids {
            if let Some(sample) = self.flush_track(pid) {
                out.push(sample);
            }
        }
        out
    }

    fn sync_next_packet(&mut self) -> Result<bool, Error> {
        while !self.buffer.is_empty() {
            if self.buffer[0] == TS_SYNC_BYTE {
                if self.buffer.len() < TS_PACKET_LEN {
                    return Ok(false);
                }
                if self.buffer.len() >= TS_PACKET_LEN * 2
                    && self.buffer[TS_PACKET_LEN] != TS_SYNC_BYTE
                {
                    self.advance_resync(1)?;
                    continue;
                }
                self.resync_run_bytes = 0;
                return Ok(true);
            }
            let pos = self
                .buffer
                .iter()
                .position(|&b| b == TS_SYNC_BYTE)
                .unwrap_or(self.buffer.len());
            self.advance_resync(pos)?;
        }
        Ok(false)
    }

    fn advance_resync(&mut self, count: usize) -> Result<(), Error> {
        assert!(count > 0 && count <= self.buffer.len());
        self.resync_run_bytes = self.resync_run_bytes.saturating_add(count);
        self.diagnostics.resync_discarded_bytes = self
            .diagnostics
            .resync_discarded_bytes
            .saturating_add(count as u64);
        self.buffer.drain(..count);
        if self.resync_run_bytes > TS_RESYNC_BYTES_MAX {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        Ok(())
    }

    fn process_packet(
        &mut self,
        packet: &[u8; TS_PACKET_LEN],
        samples: &mut Vec<DemuxedSample>,
    ) -> Result<(), Error> {
        assert!(packet[0] == TS_SYNC_BYTE);
        let tei = (packet[1] & 0x80) != 0;
        let pusi = (packet[1] & 0x40) != 0;
        let pid = u16::from_be_bytes([packet[1] & 0x1F, packet[2]]);
        let adaptation_ctrl = (packet[3] >> 4) & 0x03;
        if tei || pid == 0x1FFF || adaptation_ctrl == 0 {
            return Ok(());
        }
        let (payload, discontinuity) = match extract_ts_payload(packet, adaptation_ctrl) {
            Ok(pair) => {
                self.consecutive_corrupt_packets = 0;
                pair
            }
            Err(err) => {
                self.diagnostics.corrupt_packets =
                    self.diagnostics.corrupt_packets.saturating_add(1);
                self.consecutive_corrupt_packets =
                    self.consecutive_corrupt_packets.saturating_add(1);
                for track in self.tracks.values_mut() {
                    track.pending_discontinuity = true;
                }
                if self.consecutive_corrupt_packets > MAX_CONSECUTIVE_CORRUPT_TS_PACKETS {
                    return Err(err);
                }
                return Ok(());
            }
        };
        if pid == 0x0000 {
            if let Some(pmt) = parse_pat(payload, pusi) {
                self.pmt_pid = Some(pmt);
            }
            return Ok(());
        }
        if Some(pid) == self.pmt_pid {
            self.apply_pmt(payload, pusi);
            return Ok(());
        }
        let Some(track) = self.tracks.get_mut(&pid) else {
            return Ok(());
        };
        if discontinuity {
            track.pending_discontinuity = true;
        }
        if payload.is_empty() {
            return Ok(());
        }
        if pusi {
            if let Some(prev) = self.flush_track(pid) {
                samples.push(prev);
            }
            self.start_pes_unit(pid, payload, samples)?;
        } else {
            self.append_pes_unit(pid, payload, samples)?;
        }
        Ok(())
    }

    fn apply_pmt(&mut self, payload: &[u8], pusi: bool) {
        let Some(entries) = parse_pmt(payload, pusi) else {
            return;
        };
        for (elem_pid, codec) in entries {
            match codec {
                TrackCodec::Video(v) => self.diagnostics.video_codec = Some(v),
                TrackCodec::Audio(a) => self.diagnostics.audio_codec = Some(a),
                TrackCodec::Unknown(st) => {
                    if !self.diagnostics.unknown_stream_types.contains(&st) {
                        self.diagnostics.unknown_stream_types.push(st);
                    }
                }
            }
            if !self.tracks.contains_key(&elem_pid) && self.tracks.len() >= TRACKS_MAX {
                continue;
            }
            self.tracks
                .entry(elem_pid)
                .or_insert_with(|| TrackState::new(codec));
        }
    }

    fn start_pes_unit(
        &mut self,
        pid: u16,
        payload: &[u8],
        samples: &mut Vec<DemuxedSample>,
    ) -> Result<(), Error> {
        let Some(parsed) = parse_pes_header(payload) else {
            return Ok(());
        };
        let track = self
            .tracks
            .get_mut(&pid)
            .expect("verified track PID exists");
        track.pes_buf.clear();
        let (pts, pts_disc) =
            unwrap_timestamp(parsed.pts_33, &mut track.last_pts_33, &mut track.pts_wraps);
        let (dts, dts_disc) =
            unwrap_timestamp(parsed.dts_33, &mut track.last_dts_33, &mut track.dts_wraps);
        if pts_disc || dts_disc {
            track.pending_discontinuity = true;
        }
        track.pending_pts = pts;
        track.pending_dts = dts;
        track.expected_len = parsed.expected_payload_len;
        self.append_pes_unit(pid, parsed.body, samples)
    }

    fn append_pes_unit(
        &mut self,
        pid: u16,
        chunk: &[u8],
        samples: &mut Vec<DemuxedSample>,
    ) -> Result<(), Error> {
        let overflow = {
            let track = self
                .tracks
                .get_mut(&pid)
                .expect("verified track PID exists");
            track.pes_buf.len().saturating_add(chunk.len()) > PES_BUFFER_MAX
        };
        if overflow {
            let track = self
                .tracks
                .get_mut(&pid)
                .expect("verified track PID exists");
            track.pes_buf.clear();
            track.expected_len = None;
            track.pending_discontinuity = true;
            self.diagnostics.pes_overflows = self.diagnostics.pes_overflows.saturating_add(1);
            self.consecutive_pes_overflows = self.consecutive_pes_overflows.saturating_add(1);
            if self.consecutive_pes_overflows > MAX_CONSECUTIVE_PES_OVERFLOWS {
                return Err(Error::new(ErrorKind::LimitExceeded));
            }
            return Ok(());
        }
        let track = self
            .tracks
            .get_mut(&pid)
            .expect("verified track PID exists");
        track.pes_buf.extend_from_slice(chunk);
        if let Some(expected) = track.expected_len
            && track.pes_buf.len() >= expected
        {
            track.pes_buf.truncate(expected);
            if let Some(sample) = self.flush_track(pid) {
                samples.push(sample);
            }
        }
        Ok(())
    }

    fn flush_track(&mut self, pid: u16) -> Option<DemuxedSample> {
        let track = self.tracks.get_mut(&pid)?;
        if track.pes_buf.is_empty() {
            return None;
        }
        self.consecutive_pes_overflows = 0;
        let raw_data = std::mem::take(&mut track.pes_buf);
        let meta = PesMeta {
            pts_90khz: track.pending_pts.take(),
            dts_90khz: track.pending_dts.take(),
            discontinuity: std::mem::take(&mut track.pending_discontinuity),
        };
        track.expected_len = None;
        let codec = match track.codec {
            TrackCodec::Video(v) => SampleCodec::Video(v),
            TrackCodec::Audio(a) => SampleCodec::Audio(a),
            TrackCodec::Unknown(_) => return None,
        };
        Some(finalize_sample(
            pid,
            codec,
            meta,
            raw_data,
            &mut self.param_cache,
            &mut self.diagnostics,
        ))
    }
}

struct PesMeta {
    pts_90khz: Option<u64>,
    dts_90khz: Option<u64>,
    discontinuity: bool,
}

fn finalize_sample(
    pid: u16,
    codec: SampleCodec,
    meta: PesMeta,
    raw_data: Vec<u8>,
    cache: &mut ParamSetCache,
    diagnostics: &mut TsDiagnostics,
) -> DemuxedSample {
    let mut is_keyframe = false;
    let mut missing_parameter_sets = false;
    let mut is_digital_silence = false;
    let data = match codec {
        SampleCodec::Video(VideoCodec::H264) => {
            let (out, kf, missing) = process_h264_annexb(raw_data, cache);
            is_keyframe = kf;
            missing_parameter_sets = missing;
            if missing {
                diagnostics.missing_parameter_set_frames += 1;
            }
            out
        }
        SampleCodec::Video(VideoCodec::H265) => {
            let (out, kf, missing) = process_h265_annexb(raw_data, cache);
            is_keyframe = kf;
            missing_parameter_sets = missing;
            if missing {
                diagnostics.missing_parameter_set_frames += 1;
            }
            out
        }
        SampleCodec::Audio(audio_codec) => {
            let payload = if audio_codec == AudioCodec::Opus {
                strip_mpegts_opus_au_header(raw_data)
            } else {
                raw_data
            };
            diagnostics.audio_packets += 1;
            is_digital_silence = is_constant_digital_silence(audio_codec, &payload);
            if is_digital_silence {
                diagnostics.silent_audio_packets += 1;
            }
            payload
        }
    };
    DemuxedSample {
        pid,
        codec,
        pts_90khz: meta.pts_90khz,
        dts_90khz: meta.dts_90khz,
        discontinuity: meta.discontinuity,
        is_keyframe,
        missing_parameter_sets,
        is_digital_silence,
        data,
    }
}

fn extract_ts_payload(
    packet: &[u8; TS_PACKET_LEN],
    adaptation_ctrl: u8,
) -> Result<(&[u8], bool), Error> {
    if adaptation_ctrl == 1 {
        return Ok((&packet[4..], false));
    }
    let ad_len = usize::from(packet[4]);
    let payload_start = 5 + ad_len;
    if payload_start > TS_PACKET_LEN {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let discontinuity = ad_len >= 1 && (packet[5] & 0x80) != 0;
    if adaptation_ctrl == 2 {
        return Ok((&[], discontinuity));
    }
    Ok((&packet[payload_start..], discontinuity))
}

fn psi_section(payload: &[u8], pusi: bool, expected_table_id: u8) -> Option<&[u8]> {
    if !pusi || payload.is_empty() {
        return None;
    }
    let pointer = usize::from(payload[0]);
    let start = 1 + pointer;
    if start + 8 > payload.len() || payload[start] != expected_table_id {
        return None;
    }
    let section_len =
        usize::from(u16::from_be_bytes([payload[start + 1], payload[start + 2]]) & 0x0FFF);
    let end = start + 3 + section_len;
    if section_len < 9 || end > payload.len() {
        return None;
    }
    // Strip the 5-byte PSI subheader and 4-byte trailing CRC32.
    Some(&payload[start + 8..end - 4])
}

fn parse_pat(payload: &[u8], pusi: bool) -> Option<u16> {
    let body = psi_section(payload, pusi, 0x00)?;
    for chunk in body.as_chunks::<4>().0 {
        let program_num = u16::from_be_bytes([chunk[0], chunk[1]]);
        let pid = u16::from_be_bytes([chunk[2], chunk[3]]) & 0x1FFF;
        if program_num != 0 {
            return Some(pid);
        }
    }
    None
}

fn parse_pmt(payload: &[u8], pusi: bool) -> Option<Vec<(u16, TrackCodec)>> {
    let body = psi_section(payload, pusi, 0x02)?;
    if body.len() < 4 {
        return None;
    }
    let prog_info_len = usize::from(u16::from_be_bytes([body[2], body[3]]) & 0x0FFF);
    let mut cursor = 4 + prog_info_len;
    if cursor > body.len() {
        return None;
    }
    let mut entries = Vec::new();
    while cursor + 5 <= body.len() {
        let stream_type = body[cursor];
        let elem_pid = u16::from_be_bytes([body[cursor + 1], body[cursor + 2]]) & 0x1FFF;
        let es_info_len =
            usize::from(u16::from_be_bytes([body[cursor + 3], body[cursor + 4]]) & 0x0FFF);
        cursor += 5;
        if cursor + es_info_len > body.len() {
            break;
        }
        let descriptors = &body[cursor..cursor + es_info_len];
        cursor += es_info_len;
        entries.push((elem_pid, classify_pmt_stream(stream_type, descriptors)));
    }
    Some(entries)
}

fn classify_pmt_stream(stream_type: u8, descriptors: &[u8]) -> TrackCodec {
    match stream_type {
        0x1B => TrackCodec::Video(VideoCodec::H264),
        0x24 => TrackCodec::Video(VideoCodec::H265),
        0x90 => TrackCodec::Audio(AudioCodec::Pcma8k),
        0x91 => TrackCodec::Audio(AudioCodec::Pcmu16k),
        0x0F | 0x11 => TrackCodec::Audio(AudioCodec::Aac),
        0x06 if has_opus_descriptor(descriptors) => TrackCodec::Audio(AudioCodec::Opus),
        other => TrackCodec::Unknown(other),
    }
}

fn has_opus_descriptor(descriptors: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 2 <= descriptors.len() {
        let tag = descriptors[i];
        let len = usize::from(descriptors[i + 1]);
        i += 2;
        if i + len > descriptors.len() {
            break;
        }
        let data = &descriptors[i..i + len];
        if (tag == 0x05 && data.starts_with(b"Opus"))
            || (tag == 0x7F && data.first() == Some(&0x80))
        {
            return true;
        }
        i += len;
    }
    false
}

struct ParsedPes<'a> {
    expected_payload_len: Option<usize>,
    pts_33: Option<u64>,
    dts_33: Option<u64>,
    body: &'a [u8],
}

fn parse_pes_header(payload: &[u8]) -> Option<ParsedPes<'_>> {
    if payload.len() < 9 || payload[0] != 0x00 || payload[1] != 0x00 || payload[2] != 0x01 {
        return None;
    }
    let pes_len = usize::from(u16::from_be_bytes([payload[4], payload[5]]));
    let pts_dts_flags = (payload[7] >> 6) & 0x03;
    let opt_len = usize::from(payload[8]);
    let header_end = 9 + opt_len;
    if header_end > payload.len() {
        return None;
    }
    let pts_33 = if (pts_dts_flags & 0x02) != 0 && opt_len >= 5 {
        Some(decode_pts_33(&payload[9..14]))
    } else {
        None
    };
    let dts_33 = if pts_dts_flags == 0x03 && opt_len >= 10 {
        Some(decode_pts_33(&payload[14..19]))
    } else {
        None
    };
    let expected_payload_len = if pes_len == 0 {
        None
    } else {
        pes_len.checked_sub(3 + opt_len)
    };
    Some(ParsedPes {
        expected_payload_len,
        pts_33,
        dts_33,
        body: &payload[header_end..],
    })
}

fn decode_pts_33(b: &[u8]) -> u64 {
    (u64::from(b[0] & 0x0E) << 29)
        | (u64::from(b[1]) << 22)
        | (u64::from(b[2] & 0xFE) << 14)
        | (u64::from(b[3]) << 7)
        | (u64::from(b[4]) >> 1)
}

const fn unwrap_timestamp(
    raw: Option<u64>,
    last: &mut Option<u64>,
    wraps: &mut u64,
) -> (Option<u64>, bool) {
    let Some(curr) = raw else {
        return (None, false);
    };
    let mut discontinuity = false;
    if let Some(prev) = *last {
        if curr < prev {
            if prev - curr > PTS_WRAP_MOD / 2 {
                *wraps += 1;
            } else {
                discontinuity = true;
            }
        } else if curr - prev > MAX_DISCONTINUITY_JUMP_90KHZ {
            discontinuity = true;
        }
    }
    *last = Some(curr);
    (Some((*wraps) * PTS_WRAP_MOD + curr), discontinuity)
}

fn process_h264_annexb(raw: Vec<u8>, cache: &mut ParamSetCache) -> (Vec<u8>, bool, bool) {
    let mut has_sps = false;
    let mut has_pps = false;
    let mut is_keyframe = false;
    for nal in split_annexb_nals(&raw) {
        let Some(&hdr) = nal.first() else {
            continue;
        };
        match hdr & 0x1F {
            7 => {
                has_sps = true;
                cache.h264_sps = Some(with_start_code(nal));
            }
            8 => {
                has_pps = true;
                cache.h264_pps = Some(with_start_code(nal));
            }
            5 => is_keyframe = true,
            _ => {}
        }
    }
    if !is_keyframe || (has_sps && has_pps) {
        return (raw, is_keyframe, false);
    }
    let (Some(sps), Some(pps)) = (&cache.h264_sps, &cache.h264_pps) else {
        return (raw, true, true);
    };
    let mut injected = Vec::with_capacity(sps.len() + pps.len() + raw.len());
    if !has_sps {
        injected.extend_from_slice(sps);
    }
    if !has_pps {
        injected.extend_from_slice(pps);
    }
    injected.extend_from_slice(&raw);
    (injected, true, false)
}

fn process_h265_annexb(raw: Vec<u8>, cache: &mut ParamSetCache) -> (Vec<u8>, bool, bool) {
    let nals = split_annexb_nals(&raw);
    let mut has_vps = false;
    let mut has_sps = false;
    let mut has_pps = false;
    let mut is_keyframe = false;
    let mut has_invalid_nal = false;
    for nal in &nals {
        if nal.len() < 2 {
            has_invalid_nal = true;
            continue;
        }
        let nal_type = (nal[0] >> 1) & 0x3F;
        if nal_type == 39 && nal.len() <= 2 {
            has_invalid_nal = true;
            continue;
        }
        match nal_type {
            32 => {
                has_vps = true;
                cache.h265_vps = Some(with_start_code(nal));
            }
            33 => {
                has_sps = true;
                cache.h265_sps = Some(with_start_code(nal));
            }
            34 => {
                has_pps = true;
                cache.h265_pps = Some(with_start_code(nal));
            }
            16..=21 => is_keyframe = true,
            _ => {}
        }
    }
    let need_inject = is_keyframe && !(has_vps && has_sps && has_pps);
    let missing_params = need_inject
        && (cache.h265_vps.is_none() || cache.h265_sps.is_none() || cache.h265_pps.is_none());
    if (!need_inject || missing_params) && !has_invalid_nal {
        return (raw, is_keyframe, missing_params);
    }
    let mut out = Vec::with_capacity(raw.len() + 128);
    if need_inject
        && let (Some(v), Some(s), Some(p)) = (&cache.h265_vps, &cache.h265_sps, &cache.h265_pps)
    {
        if !has_vps {
            out.extend_from_slice(v);
        }
        if !has_sps {
            out.extend_from_slice(s);
        }
        if !has_pps {
            out.extend_from_slice(p);
        }
    }
    for nal in &nals {
        let nal_type = nal.first().map_or(0, |b| (b >> 1) & 0x3F);
        if nal.len() < 2 || (nal_type == 39 && nal.len() <= 2) {
            continue;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
    }
    (out, is_keyframe, missing_params)
}

fn strip_mpegts_opus_au_header(raw: Vec<u8>) -> Vec<u8> {
    if raw.len() < 3 || raw[0] != 0x7F || (raw[1] & 0xE0) != 0xE0 {
        return raw;
    }
    let start_trim_flag = (raw[1] & 0x10) != 0;
    let end_trim_flag = (raw[1] & 0x08) != 0;
    let ext_flag = (raw[1] & 0x04) != 0;
    let mut idx = 2usize;
    let mut payload_len = 0usize;
    for _ in 0..8 {
        if idx >= raw.len() {
            return raw;
        }
        let byte = raw[idx];
        idx += 1;
        payload_len = payload_len.saturating_add(usize::from(byte));
        if byte != 255 {
            break;
        }
    }
    if start_trim_flag {
        idx = idx.saturating_add(2);
    }
    if end_trim_flag {
        idx = idx.saturating_add(2);
    }
    if ext_flag {
        if idx >= raw.len() {
            return raw;
        }
        let ext_len = usize::from(raw[idx]);
        idx = idx.saturating_add(1 + ext_len);
    }
    if payload_len == 0 || idx.saturating_add(payload_len) > raw.len() {
        return raw;
    }
    raw[idx..idx + payload_len].to_vec()
}

fn split_annexb_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut offsets = Vec::new();
    let mut i = 0usize;
    while i + 3 <= data.len() {
        if i + 4 <= data.len() && data[i..i + 4] == [0, 0, 0, 1] {
            offsets.push((i, i + 4));
            i += 4;
        } else if data[i..i + 3] == [0, 0, 1] {
            offsets.push((i, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(offsets.len());
    for idx in 0..offsets.len() {
        let start = offsets[idx].1;
        let end = offsets.get(idx + 1).map_or(data.len(), |next| next.0);
        if start < end {
            nals.push(&data[start..end]);
        }
    }
    nals
}

fn with_start_code(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + nal.len());
    out.extend_from_slice(&[0, 0, 0, 1]);
    out.extend_from_slice(nal);
    out
}

fn is_constant_digital_silence(codec: AudioCodec, payload: &[u8]) -> bool {
    if payload.is_empty() {
        return true;
    }
    match codec {
        AudioCodec::Pcma8k => {
            payload.iter().all(|&b| matches!(b, 0xD5 | 0x55)) || payload.iter().all(|&b| b == 0x00)
        }
        AudioCodec::Pcmu16k => {
            payload.iter().all(|&b| matches!(b, 0xFF | 0x7F)) || payload.iter().all(|&b| b == 0x00)
        }
        AudioCodec::Opus | AudioCodec::Aac => payload.iter().all(|&b| b == 0x00),
    }
}

/// Minimal `audio/mp2t` muxer generating PAT, PMT, and PES packets for Tapo talkback.
#[derive(Debug)]
pub struct TsMuxer {
    codec: AudioCodec,
    audio_pid: u16,
    pmt_pid: u16,
    pcr_pid: u16,
    pat_cc: u8,
    pmt_cc: u8,
    audio_cc: u8,
}

impl TsMuxer {
    /// Creates an MPEG-TS talkback muxer for direct camera sessions (`PMT=0x1000, ES=0x0100`).
    #[must_use]
    pub const fn new(codec: AudioCodec) -> Self {
        Self {
            codec,
            audio_pid: 0x0100,
            pmt_pid: 0x1000,
            pcr_pid: 0x0100,
            pat_cc: 0,
            pmt_cc: 0,
            audio_cc: 0,
        }
    }

    /// Creates an MPEG-TS talkback muxer for H200 hub children (`PMT=66, ES=68, PCR=0x0100`).
    #[must_use]
    pub const fn new_hub_child(codec: AudioCodec) -> Self {
        Self {
            codec,
            audio_pid: 68,
            pmt_pid: 66,
            pcr_pid: 0x0100,
            pat_cc: 0,
            pmt_cc: 0,
            audio_cc: 0,
        }
    }

    /// Generates PAT and PMT initialization packets (376 bytes).
    #[must_use]
    pub fn header_packets(&mut self) -> Vec<u8> {
        let mut out = Vec::with_capacity(TS_PACKET_LEN * 2);
        out.extend_from_slice(&self.build_pat_packet(false));
        out.extend_from_slice(&self.build_pmt_packet(false));
        out
    }

    /// Muxes one 960-byte PCMA hub-child frame into an 8-packet (1504-byte) MPEG-TS group.
    ///
    /// Matches Tapo H200 firmware framing (per go2rtc #2013).
    /// Resets continuity counters to 0, repeats PAT and PMT (zero CRC32, `PMT=66`, `ES=68`,
    /// `PCR=0x0100`), and writes `PES_packet_length = 960`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if `samples.len() != HUB_CHILD_TALKBACK_FRAME_BYTES`.
    pub fn mux_hub_child_group(
        &mut self,
        pts_90khz: u64,
        samples: &[u8],
    ) -> Result<Vec<u8>, Error> {
        if samples.len() != HUB_CHILD_TALKBACK_FRAME_BYTES {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        self.pat_cc = 0;
        self.pmt_cc = 0;
        self.audio_cc = 0;
        let mut out = Vec::with_capacity(HUB_CHILD_TALKBACK_GROUP_BYTES);
        out.extend_from_slice(&self.build_pat_packet(true));
        out.extend_from_slice(&self.build_pmt_packet(true));
        let pes_len = u16::try_from(samples.len()).expect("hub child frame fits u16");
        let pes = build_audio_pes(Some(pts_90khz), samples, Some(pes_len));
        self.packetize_pes(&pes, &mut out);
        assert_eq!(
            out.len(),
            HUB_CHILD_TALKBACK_GROUP_BYTES,
            "hub-child talkback group must be exactly 1504 bytes"
        );
        Ok(out)
    }

    /// Muxes one audio frame into 188-byte MPEG-TS PES packets with optional 90 kHz PTS.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidInput`] if `samples` is empty or exceeds [`MEDIA_PART_MAX`].
    pub fn mux_audio_frame(
        &mut self,
        pts_90khz: Option<u64>,
        samples: &[u8],
    ) -> Result<Vec<u8>, Error> {
        if samples.is_empty() || samples.len() > MEDIA_PART_MAX / 2 {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        let pes = build_audio_pes(pts_90khz, samples, None);
        let mut out = Vec::with_capacity(pes.len() + TS_PACKET_LEN);
        self.packetize_pes(&pes, &mut out);
        Ok(out)
    }

    fn packetize_pes(&mut self, pes: &[u8], out: &mut Vec<u8>) {
        let mut offset = 0usize;
        while offset < pes.len() {
            let first = offset == 0;
            let remaining = pes.len() - offset;
            let take = remaining.min(184);
            let mut pkt = [0xFFu8; TS_PACKET_LEN];
            pkt[0] = TS_SYNC_BYTE;
            pkt[1] = if first { 0x40 } else { 0x00 } | ((self.audio_pid >> 8) as u8 & 0x1F);
            pkt[2] = (self.audio_pid & 0xFF) as u8;
            let cc = self.audio_cc;
            self.audio_cc = (self.audio_cc + 1) & 0x0F;
            if take == 184 {
                pkt[3] = 0x10 | cc;
                pkt[4..188].copy_from_slice(&pes[offset..offset + 184]);
            } else {
                let stuff_len = 184 - take;
                pkt[3] = 0x30 | cc;
                pkt[4] = u8::try_from(stuff_len - 1).expect("stuffing fits u8");
                if stuff_len >= 2 {
                    pkt[5] = 0x00;
                }
                pkt[4 + stuff_len..188].copy_from_slice(&pes[offset..offset + take]);
            }
            out.extend_from_slice(&pkt);
            offset += take;
        }
    }

    fn build_pat_packet(&mut self, zero_crc: bool) -> [u8; TS_PACKET_LEN] {
        let mut pkt = [0xFFu8; TS_PACKET_LEN];
        let cc = self.pat_cc;
        self.pat_cc = (self.pat_cc + 1) & 0x0F;
        pkt[0] = TS_SYNC_BYTE;
        pkt[1] = 0x40;
        pkt[2] = 0x00;
        pkt[3] = 0x10 | cc;
        pkt[4] = 0x00; // pointer field
        let section_len: u16 = 13;
        pkt[5] = 0x00; // PAT table_id
        pkt[6] = 0xB0 | ((section_len >> 8) as u8 & 0x0F);
        pkt[7] = (section_len & 0xFF) as u8;
        pkt[8..13].copy_from_slice(&[0x00, 0x01, 0xC1, 0x00, 0x00]);
        pkt[13] = 0x00;
        pkt[14] = 0x01; // program 1
        pkt[15] = 0xE0 | ((self.pmt_pid >> 8) as u8 & 0x1F);
        pkt[16] = (self.pmt_pid & 0xFF) as u8;
        let crc = if zero_crc { 0 } else { mpeg_crc32(&pkt[5..17]) };
        pkt[17..21].copy_from_slice(&crc.to_be_bytes());
        pkt
    }

    fn build_pmt_packet(&mut self, zero_crc: bool) -> [u8; TS_PACKET_LEN] {
        let mut pkt = [0xFFu8; TS_PACKET_LEN];
        let cc = self.pmt_cc;
        self.pmt_cc = (self.pmt_cc + 1) & 0x0F;
        pkt[0] = TS_SYNC_BYTE;
        pkt[1] = 0x40 | ((self.pmt_pid >> 8) as u8 & 0x1F);
        pkt[2] = (self.pmt_pid & 0xFF) as u8;
        pkt[3] = 0x10 | cc;
        pkt[4] = 0x00;
        let (stream_type, desc): (u8, &[u8]) = match self.codec {
            AudioCodec::Pcma8k => (0x90, &[]),
            AudioCodec::Pcmu16k => (0x91, &[]),
            AudioCodec::Aac => (0x0F, &[]),
            AudioCodec::Opus => (0x06, &[0x05, 0x04, b'O', b'p', b'u', b's']),
        };
        let section_len = 18 + u16::try_from(desc.len()).expect("descriptor len fits u16");
        pkt[5] = 0x02; // PMT table_id
        pkt[6] = 0xB0 | ((section_len >> 8) as u8 & 0x0F);
        pkt[7] = (section_len & 0xFF) as u8;
        pkt[8..13].copy_from_slice(&[0x00, 0x01, 0xC1, 0x00, 0x00]);
        pkt[13] = 0xE0 | ((self.pcr_pid >> 8) as u8 & 0x1F);
        pkt[14] = (self.pcr_pid & 0xFF) as u8;
        pkt[15] = 0xF0;
        pkt[16] = 0x00; // program_info_length = 0
        pkt[17] = stream_type;
        pkt[18] = 0xE0 | ((self.audio_pid >> 8) as u8 & 0x1F);
        pkt[19] = (self.audio_pid & 0xFF) as u8;
        pkt[20] = 0xF0;
        pkt[21] = u8::try_from(desc.len()).expect("descriptor len fits u8");
        pkt[22..22 + desc.len()].copy_from_slice(desc);
        let crc_start = 22 + desc.len();
        let crc = if zero_crc {
            0
        } else {
            mpeg_crc32(&pkt[5..crc_start])
        };
        pkt[crc_start..crc_start + 4].copy_from_slice(&crc.to_be_bytes());
        pkt
    }
}

fn build_audio_pes(
    pts_90khz: Option<u64>,
    payload: &[u8],
    explicit_pes_len: Option<u16>,
) -> Vec<u8> {
    let opt_len: usize = if pts_90khz.is_some() { 5 } else { 0 };
    let pes_payload_len = 3 + opt_len + payload.len();
    let pes_len_field =
        explicit_pes_len.unwrap_or_else(|| u16::try_from(pes_payload_len).unwrap_or(0));
    let mut pes = Vec::with_capacity(9 + opt_len + payload.len());
    pes.extend_from_slice(&[0x00, 0x00, 0x01, 0xC0]);
    pes.extend_from_slice(&pes_len_field.to_be_bytes());
    pes.push(0x80);
    pes.push(if pts_90khz.is_some() { 0x80 } else { 0x00 });
    pes.push(u8::try_from(opt_len).expect("opt_len fits u8"));
    if let Some(pts) = pts_90khz {
        pes.extend_from_slice(&encode_pts_33(pts));
    }
    pes.extend_from_slice(payload);
    pes
}

const fn encode_pts_33(pts: u64) -> [u8; 5] {
    let p = pts & ((1u64 << 33) - 1);
    [
        0x21 | (((p >> 29) as u8) & 0x0E),
        ((p >> 22) & 0xFF) as u8,
        0x01 | (((p >> 14) as u8) & 0xFE),
        ((p >> 7) & 0xFF) as u8,
        0x01 | (((p << 1) as u8) & 0xFE),
    ]
}

fn mpeg_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_pmt_caps_tracks_at_tracks_max() {
        let mut demuxer = TsDemuxer::new();
        let mut section = vec![
            0x02, 0xB0, 0x00, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xE1, 0x00, 0xF0, 0x00,
        ];
        for idx in 0..12_u16 {
            let pid = 0x0100 + idx;
            section.extend_from_slice(&[
                0x1B,
                0xE0 | ((pid >> 8) as u8 & 0x1F),
                (pid & 0xFF) as u8,
                0xF0,
                0x00,
            ]);
        }
        let section_len = u16::try_from(section.len() - 3 + 4).unwrap();
        section[1] = 0xB0 | ((section_len >> 8) as u8 & 0x0F);
        section[2] = (section_len & 0xFF) as u8;
        let crc = mpeg_crc32(&section);
        section.extend_from_slice(&crc.to_be_bytes());
        let mut pmt_payload = vec![0x00];
        pmt_payload.extend_from_slice(&section);
        demuxer.apply_pmt(&pmt_payload, true);
        assert_eq!(demuxer.tracks.len(), TRACKS_MAX);
    }
}
