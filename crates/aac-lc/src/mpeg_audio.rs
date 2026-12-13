//! Minimal MPEG-4 AudioSpecificConfig and ADTS header parser for AAC-LC.

use crate::errors::{Result, decode_error, unsupported_error};
use crate::io::{BitReaderLtr, ReadBitsLtr};

/// MPEG-4 Audio Object Types referenced by the AAC-LC decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioObjectType {
    /// AAC Low Complexity (AOT 2).
    Lc,
    /// AAC Scalable Sample Rate (AOT 3, unsupported by baseline LC).
    Ssr,
    /// AAC Long Term Prediction (AOT 4, unsupported by baseline LC).
    Ltp,
    /// Unsupported object type.
    Unsupported(u32),
}

/// Parsed MPEG-4 AudioSpecificConfig for AAC-LC streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioSpecificConfig {
    /// Audio object type (`AudioObjectType::Lc`).
    pub object_type: AudioObjectType,
    /// Output sample rate in hertz.
    pub sample_rate: u32,
    /// Output channel count (`1` or `2`).
    pub channels: u8,
    /// Samples per frame (`1024` for standard AAC-LC).
    pub samples: usize,
    /// Whether Spectral Band Replication (HE-AAC) is signaled.
    pub sbr_present: bool,
}

const SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

impl AudioSpecificConfig {
    /// Parses an MPEG-4 `AudioSpecificConfig` buffer (ISO/IEC 14496-3).
    pub fn read(buf: &[u8]) -> Result<Self> {
        if buf.len() < 2 {
            return decode_error("aac: audio specific config too short");
        }
        let mut bs = BitReaderLtr::new(buf);
        let mut aot_raw = bs.read_bits_leq32(5)?;
        if aot_raw == 31 {
            aot_raw = 32 + bs.read_bits_leq32(6)?;
        }
        let object_type = match aot_raw {
            2 => AudioObjectType::Lc,
            other => AudioObjectType::Unsupported(other),
        };

        let freq_index = bs.read_bits_leq32(4)? as usize;
        let sample_rate = if freq_index == 15 {
            bs.read_bits_leq32(24)?
        } else if let Some(&rate) = SAMPLE_RATES.get(freq_index) {
            rate
        } else {
            return decode_error("aac: invalid sampling frequency index");
        };

        let channel_cfg = bs.read_bits_leq32(4)?;
        let channels = match channel_cfg {
            1 => 1,
            2 => 2,
            0 => return unsupported_error("aac: program config element channels unsupported"),
            _ => return unsupported_error("aac: multichannel (>2) unsupported"),
        };

        let frame_length_flag = bs.read_bool()?;
        let samples = if frame_length_flag { 960 } else { 1024 };

        Ok(Self {
            object_type,
            sample_rate,
            channels,
            samples,
            sbr_present: false,
        })
    }
}

/// Metadata extracted from an ADTS header preceding a raw AAC-LC frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdtsFrame<'a> {
    /// Sample rate parsed from the ADTS header.
    pub sample_rate: u32,
    /// Channel count parsed from the ADTS header.
    pub channels: u8,
    /// Raw AAC-LC access unit bytes after stripping the 7- or 9-byte ADTS header.
    pub payload: &'a [u8],
}

/// Strips a 7- or 9-byte ADTS header when present, returning the raw AAC-LC payload.
#[must_use]
pub fn strip_adts_header(data: &[u8]) -> Option<AdtsFrame<'_>> {
    if data.len() < 7 || data[0] != 0xFF || (data[1] & 0xF6) != 0xF0 {
        return None;
    }
    let protection_absent = (data[1] & 0x01) != 0;
    let header_len = if protection_absent { 7 } else { 9 };
    if data.len() < header_len {
        return None;
    }
    let freq_index = usize::from((data[2] >> 2) & 0x0F);
    let sample_rate = *SAMPLE_RATES.get(freq_index)?;
    let channels = ((data[2] & 0x01) << 2) | ((data[3] >> 6) & 0x03);
    if channels == 0 || channels > 2 {
        return None;
    }
    let frame_len = (usize::from(data[3] & 0x03) << 11)
        | (usize::from(data[4]) << 3)
        | usize::from((data[5] >> 5) & 0x07);
    let end = if frame_len >= header_len && frame_len <= data.len() {
        frame_len
    } else {
        data.len()
    };
    Some(AdtsFrame {
        sample_rate,
        channels,
        payload: &data[header_len..end],
    })
}
