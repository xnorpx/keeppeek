//! Pure-Rust streaming audio transcoding pipeline without FFmpeg or unsafe code.
//!
//! Combines `aac-lc`, `g711`, `opus-rs`, a `fearless_simd` channel mixer and rational polyphase
//! resampler (with `rubato` fallback for exotic ratios), and a bounded contiguous sample FIFO.
//! Bypasses resampling when input and output sample rates match.

#![forbid(unsafe_code)]

mod fifo;
mod resampler;
mod simd;

use crate::fifo::SampleFifo;
use crate::resampler::StreamingResampler;
use aac_lc::AacLcDecoder;
use fearless_simd::Level;
use opus_rs::{Application, OpusDecoder, OpusEncoder};
use std::fmt;

const MAX_INPUT_PACKET_BYTES: usize = 64 * 1024;
const MAX_PENDING_PCM_SAMPLES: usize = 48_000 * 2;
const MAX_OPUS_PACKET_BYTES: usize = 1_500;
const OPUS_DECODE_MAX_FRAME_SAMPLES: usize = 5_760;

const _: () = {
    assert!(MAX_INPUT_PACKET_BYTES >= 4 * 1024);
    assert!(MAX_PENDING_PCM_SAMPLES >= 48_000);
    assert!(MAX_OPUS_PACKET_BYTES >= 1_275);
};

/// Input audio codec accepted by [`AudioTranscoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputCodec {
    /// MPEG-4 AAC Low Complexity (raw access units or ADTS-wrapped frames).
    AacLc,
    /// ITU-T G.711 μ-law (PCMU).
    G711Ulaw,
    /// ITU-T G.711 A-law (PCMA).
    G711Alaw,
    /// Signed 16-bit little-endian interleaved linear PCM.
    PcmS16Le,
    /// Native-endian `f32` interleaved linear PCM (`-1.0..=1.0`).
    PcmF32,
    /// RFC 6716 Opus packet.
    Opus,
}

/// Output audio codec produced by [`AudioTranscoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputCodec {
    /// RFC 6716 Opus packet.
    Opus,
    /// ITU-T G.711 μ-law (PCMU).
    G711Ulaw,
    /// ITU-T G.711 A-law (PCMA).
    G711Alaw,
    /// Signed 16-bit little-endian interleaved linear PCM.
    PcmS16Le,
}

/// Input stream format for [`AudioTranscoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputAudioConfig {
    /// Source codec.
    pub codec: InputCodec,
    /// Source sample rate in hertz (for example `8000`, `16000`, `44100`, `48000`).
    pub sample_rate_hz: u32,
    /// Source channel count (`1` or `2`).
    pub channels: u8,
    /// Optional MPEG-4 `AudioSpecificConfig` bytes for `InputCodec::AacLc`.
    pub aac_specific_config: Option<Vec<u8>>,
}

/// Output stream format for [`AudioTranscoder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputAudioConfig {
    /// Target codec.
    pub codec: OutputCodec,
    /// Target sample rate in hertz (`8000`, `12000`, `16000`, `24000`, or `48000` for Opus).
    pub sample_rate_hz: u32,
    /// Target channel count (`1` or `2`).
    pub channels: u8,
    /// Output packet frame duration in milliseconds (`20` by default).
    pub frame_duration_ms: u16,
    /// Target encoder bitrate in bits per second (used for `OutputCodec::Opus`).
    pub bitrate_bps: u32,
    /// Uses `Application::RestrictedLowdelay` when `true`, `Application::Voip` otherwise.
    pub low_delay: bool,
}

impl OutputAudioConfig {
    /// Preset for Apple HomeKit legacy HAP RTP Opus audio (mono, 20ms frames).
    #[must_use]
    pub const fn homekit_opus(sample_rate_hz: u32, bitrate_kbps: u16) -> Self {
        let clamped_rate = match sample_rate_hz {
            8_000 | 16_000 | 24_000 | 48_000 => sample_rate_hz,
            _ => 16_000,
        };
        let kbps = if bitrate_kbps < 12 {
            12
        } else if bitrate_kbps > 128 {
            128
        } else {
            bitrate_kbps
        };
        Self {
            codec: OutputCodec::Opus,
            sample_rate_hz: clamped_rate,
            channels: 1,
            frame_duration_ms: 20,
            bitrate_bps: (kbps as u32) * 1_000,
            low_delay: true,
        }
    }

    /// Returns an Opus config at `input_sample_rate_hz` when native, or at the nearest higher
    /// Opus rate.
    #[must_use]
    pub const fn opus_for_input_rate(
        input_sample_rate_hz: u32,
        channels: u8,
        bitrate_kbps: u16,
    ) -> Self {
        let target_rate = nearest_opus_sample_rate(input_sample_rate_hz);
        let ch = if channels >= 2 { 2 } else { 1 };
        let kbps = if bitrate_kbps < 12 {
            12
        } else if bitrate_kbps > 128 {
            128
        } else {
            bitrate_kbps
        };
        Self {
            codec: OutputCodec::Opus,
            sample_rate_hz: target_rate,
            channels: ch,
            frame_duration_ms: 20,
            bitrate_bps: (kbps as u32) * 1_000,
            low_delay: true,
        }
    }
}

/// Returns `hz` when it matches a native RFC 6716 Opus rate (`8000`, `12000`, `16000`, `24000`,
/// or `48000`).
///
/// Otherwise returns the nearest higher Opus rate.
#[must_use]
pub const fn nearest_opus_sample_rate(hz: u32) -> u32 {
    match hz {
        0..=8_000 => 8_000,
        8_001..=12_000 => 12_000,
        12_001..=16_000 => 16_000,
        16_001..=24_000 => 24_000,
        _ => 48_000,
    }
}

/// Error returned while creating or running [`AudioTranscoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscodeError {
    /// Invalid sample rate, channel count, or frame duration configuration.
    InvalidConfig(String),
    /// Input packet exceeded size bounds or failed decoding.
    Decode(String),
    /// Output encoder rejected frame or parameters.
    Encode(String),
}

impl fmt::Display for TranscodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidConfig(msg) => write!(f, "invalid audio transcode config: {msg}"),
            Self::Decode(msg) => write!(f, "audio decode failed: {msg}"),
            Self::Encode(msg) => write!(f, "audio encode failed: {msg}"),
        }
    }
}

impl std::error::Error for TranscodeError {}

enum DecoderStage {
    AacLc(Box<AacLcDecoder>),
    G711Ulaw,
    G711Alaw,
    PcmS16Le,
    PcmF32,
    Opus {
        decoder: Box<OpusDecoder>,
        scratch: Vec<f32>,
    },
}

enum EncoderStage {
    Opus {
        encoder: Box<OpusEncoder>,
        scratch: Vec<u8>,
    },
    G711Ulaw,
    G711Alaw,
    PcmS16Le,
}

/// Stateful pure-Rust streaming audio transcoder.
pub struct AudioTranscoder {
    simd_level: Level,
    decoder: DecoderStage,
    in_channels: usize,
    out_channels: usize,
    out_frame_samples_per_ch: usize,
    resampler: StreamingResampler,
    pending_pcm: SampleFifo,
    decoded_scratch: Vec<f32>,
    mixed_scratch: Vec<f32>,
    encoder: EncoderStage,
}

impl fmt::Debug for AudioTranscoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioTranscoder")
            .field("in_channels", &self.in_channels)
            .field("out_channels", &self.out_channels)
            .field("out_frame_samples_per_ch", &self.out_frame_samples_per_ch)
            .field("pending_samples", &self.pending_pcm.len())
            .finish_non_exhaustive()
    }
}

impl AudioTranscoder {
    /// Builds a new streaming audio transcoder from `input` to `output`.
    ///
    /// # Errors
    /// Returns [`TranscodeError::InvalidConfig`] when sample rates, channel counts,
    /// frame duration, or codec parameters are invalid.
    pub fn new(input: InputAudioConfig, output: OutputAudioConfig) -> Result<Self, TranscodeError> {
        validate_configs(&input, &output)?;
        let simd_level = simd::detect_level();
        let (decoder, effective_in_rate, effective_in_channels) = build_decoder(&input)?;

        let out_channels = usize::from(output.channels);
        let out_frame_samples_per_ch = ((u64::from(output.sample_rate_hz)
            * u64::from(output.frame_duration_ms))
            / 1_000) as usize;
        if out_frame_samples_per_ch == 0 {
            return Err(TranscodeError::InvalidConfig(
                "output frame size evaluated to zero samples".to_owned(),
            ));
        }

        let encoder = build_encoder(output, out_channels)?;
        let resampler = StreamingResampler::new(
            effective_in_rate,
            output.sample_rate_hz,
            out_channels,
            simd_level,
        )?;

        Ok(Self {
            simd_level,
            decoder,
            in_channels: effective_in_channels,
            out_channels,
            out_frame_samples_per_ch,
            resampler,
            pending_pcm: SampleFifo::with_capacity(out_frame_samples_per_ch * out_channels * 4),
            decoded_scratch: Vec::with_capacity(2_048),
            mixed_scratch: Vec::with_capacity(if effective_in_channels == out_channels {
                0
            } else {
                2_048
            }),
            encoder,
        })
    }

    /// Resets decoder, resampler, FIFO buffer, and encoder state after a discontinuity.
    pub fn reset(&mut self) {
        match &mut self.decoder {
            DecoderStage::AacLc(dec) => dec.reset(),
            DecoderStage::Opus { decoder, .. } => decoder.reset(),
            DecoderStage::G711Ulaw
            | DecoderStage::G711Alaw
            | DecoderStage::PcmS16Le
            | DecoderStage::PcmF32 => {}
        }
        if let EncoderStage::Opus { encoder, .. } = &mut self.encoder {
            encoder.reset();
        }
        self.resampler.reset();
        self.pending_pcm.clear();
    }

    /// Transcodes one input packet and appends zero or more output packets to `out_packets`.
    ///
    /// # Errors
    /// Returns an error if the input packet exceeds `MAX_INPUT_PACKET_BYTES` or fails decoding or
    /// encoding.
    pub fn transcode_into(
        &mut self,
        input_packet: &[u8],
        out_packets: &mut Vec<Vec<u8>>,
    ) -> Result<(), TranscodeError> {
        if input_packet.is_empty() {
            return Ok(());
        }
        if input_packet.len() > MAX_INPUT_PACKET_BYTES {
            return Err(TranscodeError::Decode(format!(
                "input packet length {} exceeds limit {MAX_INPUT_PACKET_BYTES}",
                input_packet.len()
            )));
        }

        let decoded = decode_stage(
            self.simd_level,
            &mut self.decoder,
            self.in_channels,
            input_packet,
            &mut self.decoded_scratch,
        )?;

        let mixed: &[f32] = if self.in_channels == self.out_channels {
            decoded
        } else {
            self.mixed_scratch.clear();
            simd::mix_channels_into(
                self.simd_level,
                decoded,
                self.in_channels,
                self.out_channels,
                &mut self.mixed_scratch,
            );
            &self.mixed_scratch
        };

        let frame_total_samples = self.out_frame_samples_per_ch * self.out_channels;
        if matches!(self.resampler, StreamingResampler::PassThrough) && self.pending_pcm.is_empty()
        {
            return encode_passthrough_frames(
                self.simd_level,
                &mut self.encoder,
                &mut self.pending_pcm,
                mixed,
                self.out_frame_samples_per_ch,
                self.out_channels,
                out_packets,
            );
        }

        self.resampler.process(mixed, &mut self.pending_pcm)?;
        self.pending_pcm
            .trim_to_max(MAX_PENDING_PCM_SAMPLES, self.out_channels);
        self.encode_pending_frames(frame_total_samples, out_packets)
    }

    fn encode_pending_frames(
        &mut self,
        frame_total_samples: usize,
        out_packets: &mut Vec<Vec<u8>>,
    ) -> Result<(), TranscodeError> {
        while self.pending_pcm.len() >= frame_total_samples {
            let packet = encode_frame(
                self.simd_level,
                &mut self.encoder,
                &self.pending_pcm.as_slice()[..frame_total_samples],
                self.out_frame_samples_per_ch,
            )?;
            self.pending_pcm.consume(frame_total_samples);
            out_packets.push(packet);
        }
        Ok(())
    }
}

fn encode_passthrough_frames(
    simd_level: Level,
    encoder: &mut EncoderStage,
    pending_pcm: &mut SampleFifo,
    mixed: &[f32],
    out_frame_samples_per_ch: usize,
    out_channels: usize,
    out_packets: &mut Vec<Vec<u8>>,
) -> Result<(), TranscodeError> {
    let frame_total_samples = out_frame_samples_per_ch * out_channels;
    let mut frames = mixed.chunks_exact(frame_total_samples);
    for frame in frames.by_ref() {
        let packet = encode_frame(simd_level, encoder, frame, out_frame_samples_per_ch)?;
        out_packets.push(packet);
    }
    pending_pcm.push_slice(frames.remainder());
    pending_pcm.trim_to_max(MAX_PENDING_PCM_SAMPLES, out_channels);
    Ok(())
}

fn validate_configs(
    input: &InputAudioConfig,
    output: &OutputAudioConfig,
) -> Result<(), TranscodeError> {
    validate_channel_count(input.channels, "input")?;
    validate_channel_count(output.channels, "output")?;
    if input.sample_rate_hz == 0 || input.sample_rate_hz > 192_000 {
        return Err(TranscodeError::InvalidConfig(format!(
            "unsupported input sample rate {} Hz",
            input.sample_rate_hz
        )));
    }
    if output.sample_rate_hz == 0 || output.sample_rate_hz > 192_000 {
        return Err(TranscodeError::InvalidConfig(format!(
            "unsupported output sample rate {} Hz",
            output.sample_rate_hz
        )));
    }
    if output.frame_duration_ms == 0 || output.frame_duration_ms > 120 {
        return Err(TranscodeError::InvalidConfig(format!(
            "unsupported output frame duration {} ms",
            output.frame_duration_ms
        )));
    }
    Ok(())
}

fn build_decoder(input: &InputAudioConfig) -> Result<(DecoderStage, u32, usize), TranscodeError> {
    match input.codec {
        InputCodec::AacLc => {
            let dec = if let Some(asc) = input.aac_specific_config.as_deref()
                && asc.len() >= 2
            {
                AacLcDecoder::from_audio_specific_config(asc)
            } else {
                AacLcDecoder::new(input.sample_rate_hz, input.channels)
            }
            .map_err(|err| TranscodeError::InvalidConfig(err.to_string()))?;
            let sr = dec.sample_rate();
            let ch = usize::from(dec.channels());
            Ok((DecoderStage::AacLc(Box::new(dec)), sr, ch))
        }
        InputCodec::G711Ulaw => Ok((
            DecoderStage::G711Ulaw,
            input.sample_rate_hz,
            usize::from(input.channels),
        )),
        InputCodec::G711Alaw => Ok((
            DecoderStage::G711Alaw,
            input.sample_rate_hz,
            usize::from(input.channels),
        )),
        InputCodec::PcmS16Le => Ok((
            DecoderStage::PcmS16Le,
            input.sample_rate_hz,
            usize::from(input.channels),
        )),
        InputCodec::PcmF32 => Ok((
            DecoderStage::PcmF32,
            input.sample_rate_hz,
            usize::from(input.channels),
        )),
        InputCodec::Opus => {
            let ch = usize::from(input.channels);
            let dec = OpusDecoder::new(input.sample_rate_hz as i32, ch)
                .map_err(|err| TranscodeError::InvalidConfig(err.to_owned()))?;
            Ok((
                DecoderStage::Opus {
                    decoder: Box::new(dec),
                    scratch: vec![0.0_f32; OPUS_DECODE_MAX_FRAME_SAMPLES * ch],
                },
                input.sample_rate_hz,
                ch,
            ))
        }
    }
}

fn build_encoder(
    output: OutputAudioConfig,
    out_channels: usize,
) -> Result<EncoderStage, TranscodeError> {
    match output.codec {
        OutputCodec::Opus => {
            let app = if output.low_delay {
                Application::RestrictedLowDelay
            } else {
                Application::Voip
            };
            let mut enc = OpusEncoder::new(output.sample_rate_hz as i32, out_channels, app)
                .map_err(|err| TranscodeError::InvalidConfig(err.to_owned()))?;
            let bitrate = output.bitrate_bps.clamp(6_000, 510_000) as i32;
            let _ = enc.set_bitrate(bitrate);
            let _ = enc.set_complexity(5);
            Ok(EncoderStage::Opus {
                encoder: Box::new(enc),
                scratch: vec![0_u8; MAX_OPUS_PACKET_BYTES],
            })
        }
        OutputCodec::G711Ulaw => Ok(EncoderStage::G711Ulaw),
        OutputCodec::G711Alaw => Ok(EncoderStage::G711Alaw),
        OutputCodec::PcmS16Le => Ok(EncoderStage::PcmS16Le),
    }
}

fn decode_stage<'a>(
    level: Level,
    decoder: &'a mut DecoderStage,
    in_channels: usize,
    input_packet: &[u8],
    decoded_scratch: &'a mut Vec<f32>,
) -> Result<&'a [f32], TranscodeError> {
    if let DecoderStage::Opus { decoder, scratch } = decoder {
        let decoded_per_ch = decoder
            .decode(input_packet, OPUS_DECODE_MAX_FRAME_SAMPLES, scratch)
            .map_err(|err| TranscodeError::Decode(err.to_owned()))?;
        return Ok(&scratch[..decoded_per_ch * in_channels]);
    }

    decoded_scratch.clear();
    match decoder {
        DecoderStage::AacLc(dec) => {
            let buf = dec
                .decode(input_packet)
                .map_err(|err| TranscodeError::Decode(err.to_string()))?;
            buf.copy_interleaved_f32(decoded_scratch);
        }
        DecoderStage::G711Ulaw => g711::decode_ulaw_f32_into(input_packet, decoded_scratch),
        DecoderStage::G711Alaw => g711::decode_alaw_f32_into(input_packet, decoded_scratch),
        DecoderStage::PcmS16Le => {
            simd::pcm_s16le_to_f32_into(level, input_packet, decoded_scratch);
        }
        DecoderStage::PcmF32 => {
            simd::pcm_f32_clamp_into(level, input_packet, decoded_scratch);
        }
        DecoderStage::Opus { .. } => unreachable!("handled above"),
    }
    let aligned = decoded_scratch.len() - (decoded_scratch.len() % in_channels);
    Ok(&decoded_scratch[..aligned])
}

fn validate_channel_count(channels: u8, role: &str) -> Result<(), TranscodeError> {
    if channels == 1 || channels == 2 {
        Ok(())
    } else {
        Err(TranscodeError::InvalidConfig(format!(
            "{role} channel count {channels} is unsupported (expected 1 or 2)"
        )))
    }
}

fn encode_frame(
    level: Level,
    encoder: &mut EncoderStage,
    frame: &[f32],
    samples_per_ch: usize,
) -> Result<Vec<u8>, TranscodeError> {
    match encoder {
        EncoderStage::Opus { encoder, scratch } => {
            let written = encoder
                .encode(frame, samples_per_ch, scratch)
                .map_err(|err| TranscodeError::Encode(err.to_owned()))?;
            Ok(scratch[..written].to_vec())
        }
        EncoderStage::G711Ulaw => {
            let mut out = Vec::with_capacity(frame.len());
            g711::encode_ulaw_f32_into(frame, &mut out);
            Ok(out)
        }
        EncoderStage::G711Alaw => {
            let mut out = Vec::with_capacity(frame.len());
            g711::encode_alaw_f32_into(frame, &mut out);
            Ok(out)
        }
        EncoderStage::PcmS16Le => Ok(simd::f32_to_pcm_s16le_vec(level, frame)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine_i16(sample_rate_hz: u32, freq_hz: f32, num_samples: usize) -> Vec<i16> {
        (0..num_samples)
            .map(|i| {
                let t = (i as f32) / (sample_rate_hz as f32);
                ((TAU * freq_hz * t).sin() * 16_000.0) as i16
            })
            .collect()
    }

    #[test]
    fn transcodes_g711_ulaw_8khz_to_homekit_opus_16khz_and_decodes_cleanly() {
        let pcm = sine_i16(8_000, 440.0, 800); // 100ms @ 8kHz
        let mut ulaw = Vec::new();
        g711::encode_ulaw_into(&pcm, &mut ulaw);

        let mut transcoder = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::G711Ulaw,
                sample_rate_hz: 8_000,
                channels: 1,
                aac_specific_config: None,
            },
            OutputAudioConfig::homekit_opus(16_000, 24),
        )
        .unwrap();

        let mut opus_packets = Vec::new();
        for chunk in ulaw.chunks(160) {
            transcoder.transcode_into(chunk, &mut opus_packets).unwrap();
        }
        assert!(
            opus_packets.len() >= 4,
            "expected at least 4 20ms Opus packets"
        );

        let mut decoder = OpusDecoder::new(16_000, 1).unwrap();
        let mut decoded = vec![0.0_f32; 320];
        let mut max_amp = 0.0_f32;
        for packet in &opus_packets {
            let n = decoder.decode(packet, 320, &mut decoded).unwrap();
            assert_eq!(n, 320);
            for &s in &decoded {
                max_amp = max_amp.max(s.abs());
            }
        }
        assert!(
            max_amp > 0.2,
            "decoded Opus audio was unexpectedly silent: max_amp={max_amp}"
        );
    }

    #[test]
    fn transcodes_g711_alaw_8khz_to_opus_24khz() {
        let pcm = sine_i16(8_000, 880.0, 640); // 80ms @ 8kHz
        let mut alaw = Vec::new();
        g711::encode_alaw_into(&pcm, &mut alaw);

        let mut transcoder = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::G711Alaw,
                sample_rate_hz: 8_000,
                channels: 1,
                aac_specific_config: None,
            },
            OutputAudioConfig::homekit_opus(24_000, 32),
        )
        .unwrap();

        let mut opus_packets = Vec::new();
        transcoder.transcode_into(&alaw, &mut opus_packets).unwrap();
        assert!(opus_packets.len() >= 3);
    }

    #[test]
    fn transcodes_aac_lc_48khz_to_homekit_opus_16khz() {
        let silent_aac_frame = [0x00_u8, 0x00, 0x00, 0x07];
        let mut transcoder = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::AacLc,
                sample_rate_hz: 48_000,
                channels: 1,
                aac_specific_config: Some(vec![0x11, 0x88]),
            },
            OutputAudioConfig::homekit_opus(16_000, 24),
        )
        .unwrap();

        let mut opus_packets = Vec::new();
        for _ in 0..4 {
            transcoder
                .transcode_into(&silent_aac_frame, &mut opus_packets)
                .unwrap();
        }
        assert!(opus_packets.len() >= 3);
    }

    #[test]
    fn transcodes_stereo_44100_pcm_to_mono_16khz_opus_and_back_to_g711() {
        let mono = sine_i16(44_100, 660.0, 4_410); // 100ms
        let mut stereo_bytes = Vec::with_capacity(mono.len() * 4);
        for s in mono {
            stereo_bytes.extend_from_slice(&s.to_le_bytes());
            stereo_bytes.extend_from_slice(&s.to_le_bytes());
        }

        let mut to_opus = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::PcmS16Le,
                sample_rate_hz: 44_100,
                channels: 2,
                aac_specific_config: None,
            },
            OutputAudioConfig::homekit_opus(16_000, 24),
        )
        .unwrap();

        let mut opus_packets = Vec::new();
        to_opus
            .transcode_into(&stereo_bytes, &mut opus_packets)
            .unwrap();
        assert!(opus_packets.len() >= 4);

        let mut to_ulaw = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::Opus,
                sample_rate_hz: 16_000,
                channels: 1,
                aac_specific_config: None,
            },
            OutputAudioConfig {
                codec: OutputCodec::G711Ulaw,
                sample_rate_hz: 8_000,
                channels: 1,
                frame_duration_ms: 20,
                bitrate_bps: 0,
                low_delay: true,
            },
        )
        .unwrap();

        let mut ulaw_packets = Vec::new();
        for pkt in &opus_packets {
            to_ulaw.transcode_into(pkt, &mut ulaw_packets).unwrap();
        }
        assert!(!ulaw_packets.is_empty());
        assert!(ulaw_packets.iter().all(|p| p.len() == 160));
    }

    #[test]
    fn nearest_opus_rate_keeps_native_rates_and_maps_non_opus_rates_for_rubato() {
        assert_eq!(nearest_opus_sample_rate(8_000), 8_000);
        assert_eq!(nearest_opus_sample_rate(12_000), 12_000);
        assert_eq!(nearest_opus_sample_rate(16_000), 16_000);
        assert_eq!(nearest_opus_sample_rate(24_000), 24_000);
        assert_eq!(nearest_opus_sample_rate(48_000), 48_000);
        assert_eq!(nearest_opus_sample_rate(11_025), 12_000);
        assert_eq!(nearest_opus_sample_rate(22_050), 24_000);
        assert_eq!(nearest_opus_sample_rate(32_000), 48_000);
        assert_eq!(nearest_opus_sample_rate(44_100), 48_000);
    }

    #[test]
    fn rubato_resamples_weird_rates_and_skips_resampling_for_native_opus_rates() {
        for weird_rate in [11_025_u32, 22_050, 32_000, 44_100] {
            let pcm = sine_i16(weird_rate, 500.0, (weird_rate / 5) as usize); // 200ms
            let mut bytes = Vec::with_capacity(pcm.len() * 2);
            for s in pcm {
                bytes.extend_from_slice(&s.to_le_bytes());
            }
            let out_cfg = OutputAudioConfig::opus_for_input_rate(weird_rate, 1, 32);
            let mut transcoder = AudioTranscoder::new(
                InputAudioConfig {
                    codec: InputCodec::PcmS16Le,
                    sample_rate_hz: weird_rate,
                    channels: 1,
                    aac_specific_config: None,
                },
                out_cfg,
            )
            .unwrap();
            let mut packets = Vec::new();
            transcoder.transcode_into(&bytes, &mut packets).unwrap();
            assert!(
                packets.len() >= 5,
                "expected resampled Opus packets for {weird_rate} Hz, got {}",
                packets.len()
            );
        }

        let native_pcm = sine_i16(16_000, 440.0, 1_600); // 100ms
        let mut native_bytes = Vec::with_capacity(native_pcm.len() * 2);
        for s in native_pcm {
            native_bytes.extend_from_slice(&s.to_le_bytes());
        }
        let mut direct = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::PcmS16Le,
                sample_rate_hz: 16_000,
                channels: 1,
                aac_specific_config: None,
            },
            OutputAudioConfig::opus_for_input_rate(16_000, 1, 24),
        )
        .unwrap();
        assert!(matches!(direct.resampler, StreamingResampler::PassThrough));
        let mut direct_packets = Vec::new();
        direct
            .transcode_into(&native_bytes, &mut direct_packets)
            .unwrap();
        assert_eq!(direct_packets.len(), 5);
    }

    #[test]
    fn reset_clears_state_and_boundary_errors_are_reported() {
        let invalid = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::PcmS16Le,
                sample_rate_hz: 0,
                channels: 1,
                aac_specific_config: None,
            },
            OutputAudioConfig::homekit_opus(16_000, 24),
        );
        assert!(matches!(invalid, Err(TranscodeError::InvalidConfig(_))));

        let mut tx = AudioTranscoder::new(
            InputAudioConfig {
                codec: InputCodec::PcmF32,
                sample_rate_hz: 48_000,
                channels: 2,
                aac_specific_config: None,
            },
            OutputAudioConfig {
                codec: OutputCodec::G711Alaw,
                sample_rate_hz: 8_000,
                channels: 1,
                frame_duration_ms: 20,
                bitrate_bps: 0,
                low_delay: true,
            },
        )
        .unwrap();

        let oversized = vec![0_u8; MAX_INPUT_PACKET_BYTES + 1];
        let mut out = Vec::new();
        assert!(matches!(
            tx.transcode_into(&oversized, &mut out),
            Err(TranscodeError::Decode(_))
        ));

        let stereo_20ms: Vec<u8> = (0..960 * 2)
            .flat_map(|i| (((i as f32) * 0.01).sin() * 0.5).to_ne_bytes())
            .collect();
        tx.transcode_into(&stereo_20ms, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 160);

        tx.reset();
        out.clear();
        tx.transcode_into(&stereo_20ms, &mut out).unwrap();
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].len(), 160);
    }
}
