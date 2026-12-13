//! Pure-Rust, zero-dependency AAC-LC (ISO/IEC 14496-3) audio decoder.
//!
//! Forked from Project Symphonia (`symphonia-codec-aac`, `MPL-2.0`) and trimmed
//! to a self-contained, `#![forbid(unsafe_code)]` frame decoder with no external
//! crate dependencies.

#![forbid(unsafe_code)]

/// Minimal stdlib `LazyLock` shim replacing `lazy_static::lazy_static!`.
#[macro_export]
#[doc(hidden)]
macro_rules! lazy_static {
    ($($(#[$meta:meta])* $vis:vis static ref $name:ident : $ty:ty = $expr:expr;)+) => {
        $(
            $(#[$meta])*
            $vis static $name: std::sync::LazyLock<$ty> = std::sync::LazyLock::new(|| $expr);
        )+
    };
}

mod aac;
pub mod audio;
mod dsp;
pub mod errors;
mod io;
pub mod mpeg_audio;

pub use aac::AacLcDecoder;
pub use audio::AudioBuffer;
pub use errors::{AacError, Result};
pub use mpeg_audio::{AdtsFrame, AudioObjectType, AudioSpecificConfig, strip_adts_header};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_standard_aac_lc_audio_specific_config() {
        // AOT=2 (AAC-LC, 5 bits: 00010), freq_idx=3 (48kHz, 4 bits: 0011),
        // channel_cfg=1 (mono, 4 bits: 0001), frame_length=0 (1024, 1 bit), ...
        // 00010_001 | 1_0001_000 = 0x11, 0x88
        let asc = AudioSpecificConfig::read(&[0x11, 0x88]).unwrap();
        assert_eq!(asc.object_type, AudioObjectType::Lc);
        assert_eq!(asc.sample_rate, 48_000);
        assert_eq!(asc.channels, 1);
        assert_eq!(asc.samples, 1024);

        // 16kHz mono (freq_idx=8: 1000, ch=1: 0001) => 00010_100 | 0_0001_000 = 0x14, 0x08
        let asc16 = AudioSpecificConfig::read(&[0x14, 0x08]).unwrap();
        assert_eq!(asc16.sample_rate, 16_000);
        assert_eq!(asc16.channels, 1);
    }

    #[test]
    fn decodes_valid_silent_aac_lc_mono_frame() {
        // Minimal valid raw AAC-LC mono silent frame:
        // ID_SCE (000) + tag (0000) + global_gain (00000000) + ics_info (0, 00, 0, max_sfb=000000, predictor=0)
        // + pulse=0 + tns=0 + gain_ctrl=0 + ID_TERM (111) + zero pad.
        // Bitstream (32 bits):
        // 000 0000 00000000 | 0 00 0 000000 0 | 0 0 0 111 = [0x00, 0x00, 0x00, 0x07]
        let silent_frame = [0x00, 0x00, 0x00, 0x07];
        let mut decoder = AacLcDecoder::new(48_000, 1).unwrap();
        let buf = decoder.decode(&silent_frame).unwrap();
        assert_eq!(buf.sample_rate(), 48_000);
        assert_eq!(buf.channels(), 1);
        assert_eq!(buf.samples_per_channel(), 1024);
        let plane = buf.plane(0).unwrap();
        assert!(plane.iter().all(|&s| s.abs() < 1e-6));
    }

    #[test]
    fn strips_adts_header_and_decodes_silent_frame() {
        let raw = [0x00_u8, 0x00, 0x00, 0x07];
        let frame_len = 7 + raw.len();
        let adts = [
            0xFF,
            0xF1,                                        // MPEG-4, Layer 0, no CRC
            (1 << 6) | (3 << 2),                         // AAC-LC, 48kHz (idx 3), ch bit 2 = 0
            (1 << 6) | ((frame_len >> 11) as u8 & 0x03), // mono
            ((frame_len >> 3) & 0xFF) as u8,
            (((frame_len & 0x07) << 5) as u8) | 0x1F,
            0xFC,
            raw[0],
            raw[1],
            raw[2],
            raw[3],
        ];
        let parsed = strip_adts_header(&adts).unwrap();
        assert_eq!(parsed.sample_rate, 48_000);
        assert_eq!(parsed.channels, 1);
        assert_eq!(parsed.payload, &raw);

        let mut decoder = AacLcDecoder::new(48_000, 1).unwrap();
        let buf = decoder.decode(&adts).unwrap();
        assert_eq!(buf.samples_per_channel(), 1024);
    }
}
