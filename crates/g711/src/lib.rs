//! Pure-Rust ITU-T G.711 μ-law (PCMU) and A-law (PCMA) audio codec.
//!
//! Provides constant-time table-based decoders and bit-exact ITU-T G.711
//! encoders with zero external dependencies and `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

const ULAW_BIAS: i32 = 0x84;
const ULAW_CLIP: i32 = 32_635;
const ALAW_CLIP: i32 = 32_635;

/// Precomputed 256-entry ITU-T G.711 μ-law to linear 16-bit PCM lookup table.
const ULAW_DECODE_TABLE: [i16; 256] = {
    let mut table = [0_i16; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = ulaw_to_linear_formula(i as u8);
        i += 1;
    }
    table
};

/// Precomputed 256-entry ITU-T G.711 A-law to linear 16-bit PCM lookup table.
const ALAW_DECODE_TABLE: [i16; 256] = {
    let mut table = [0_i16; 256];
    let mut i = 0usize;
    while i < 256 {
        table[i] = alaw_to_linear_formula(i as u8);
        i += 1;
    }
    table
};

const fn ulaw_to_linear_formula(code: u8) -> i16 {
    let inverted = !code;
    let sign = inverted & 0x80;
    let exponent = (inverted >> 4) & 0x07;
    let mantissa = (inverted & 0x0F) as i32;
    let magnitude = ((mantissa << 3) + ULAW_BIAS) << exponent;
    let sample = magnitude - ULAW_BIAS;
    if sign != 0 {
        -(sample as i16)
    } else {
        sample as i16
    }
}

const fn alaw_to_linear_formula(code: u8) -> i16 {
    let unmasked = code ^ 0x55;
    let sign = unmasked & 0x80;
    let exponent = (unmasked >> 4) & 0x07;
    let mantissa = (unmasked & 0x0F) as i32;
    let sample = if exponent == 0 {
        (mantissa << 4) + 8
    } else {
        ((mantissa << 4) + 0x108) << (exponent - 1)
    };
    if sign != 0 {
        sample as i16
    } else {
        -(sample as i16)
    }
}

/// Decodes a single ITU-T G.711 μ-law (PCMU) byte to signed 16-bit linear PCM.
#[inline]
#[must_use]
pub const fn ulaw_to_linear(code: u8) -> i16 {
    ULAW_DECODE_TABLE[code as usize]
}

/// Decodes a single ITU-T G.711 A-law (PCMA) byte to signed 16-bit linear PCM.
#[inline]
#[must_use]
pub const fn alaw_to_linear(code: u8) -> i16 {
    ALAW_DECODE_TABLE[code as usize]
}

/// Encodes a signed 16-bit linear PCM sample to ITU-T G.711 μ-law (PCMU).
#[inline]
#[must_use]
pub const fn linear_to_ulaw(sample: i16) -> u8 {
    let wide = sample as i32;
    let (sign, mut magnitude) = if wide < 0 {
        (0x80_u8, -wide)
    } else {
        (0x00_u8, wide)
    };
    if magnitude > ULAW_CLIP {
        magnitude = ULAW_CLIP;
    }
    magnitude += ULAW_BIAS;

    let mut exponent = 7_u8;
    let mut mask = 0x4000_i32;
    while exponent > 0 && (magnitude & mask) == 0 {
        exponent -= 1;
        mask >>= 1;
    }
    let mantissa = ((magnitude >> (exponent + 3)) & 0x0F) as u8;
    !(sign | (exponent << 4) | mantissa)
}

/// Encodes a signed 16-bit linear PCM sample to ITU-T G.711 A-law (PCMA).
#[inline]
#[must_use]
pub const fn linear_to_alaw(sample: i16) -> u8 {
    let wide = sample as i32;
    let (sign, mut magnitude) = if wide < 0 {
        (0x00_u8, -wide)
    } else {
        (0x80_u8, wide)
    };
    if magnitude > ALAW_CLIP {
        magnitude = ALAW_CLIP;
    }

    let encoded = if magnitude >= 256 {
        let mut exponent = 7_u8;
        let mut mask = 0x4000_i32;
        while exponent > 1 && (magnitude & mask) == 0 {
            exponent -= 1;
            mask >>= 1;
        }
        let mantissa = ((magnitude >> (exponent + 3)) & 0x0F) as u8;
        sign | (exponent << 4) | mantissa
    } else {
        let mantissa = ((magnitude >> 4) & 0x0F) as u8;
        sign | mantissa
    };
    encoded ^ 0x55
}

/// Decodes a slice of G.711 μ-law bytes into signed 16-bit linear PCM samples.
pub fn decode_ulaw_into(input: &[u8], output: &mut Vec<i16>) {
    output.reserve(input.len());
    for &byte in input {
        output.push(ulaw_to_linear(byte));
    }
}

/// Decodes a slice of G.711 μ-law bytes into normalized `f32` PCM samples (`-1.0..=1.0`).
pub fn decode_ulaw_f32_into(input: &[u8], output: &mut Vec<f32>) {
    output.reserve(input.len());
    for &byte in input {
        output.push(f32::from(ulaw_to_linear(byte)) / 32_768.0);
    }
}

/// Decodes a slice of G.711 A-law bytes into signed 16-bit linear PCM samples.
pub fn decode_alaw_into(input: &[u8], output: &mut Vec<i16>) {
    output.reserve(input.len());
    for &byte in input {
        output.push(alaw_to_linear(byte));
    }
}

/// Decodes a slice of G.711 A-law bytes into normalized `f32` PCM samples (`-1.0..=1.0`).
pub fn decode_alaw_f32_into(input: &[u8], output: &mut Vec<f32>) {
    output.reserve(input.len());
    for &byte in input {
        output.push(f32::from(alaw_to_linear(byte)) / 32_768.0);
    }
}

/// Encodes signed 16-bit linear PCM samples into G.711 μ-law bytes.
pub fn encode_ulaw_into(input: &[i16], output: &mut Vec<u8>) {
    output.reserve(input.len());
    for &sample in input {
        output.push(linear_to_ulaw(sample));
    }
}

/// Encodes signed 16-bit linear PCM samples into G.711 A-law bytes.
pub fn encode_alaw_into(input: &[i16], output: &mut Vec<u8>) {
    output.reserve(input.len());
    for &sample in input {
        output.push(linear_to_alaw(sample));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ulaw_silence_and_extremes_match_itu_t_g711() {
        assert_eq!(ulaw_to_linear(0xFF), 0);
        assert_eq!(ulaw_to_linear(0x7F), 0);
        assert_eq!(linear_to_ulaw(0), 0xFF);
        assert_eq!(ulaw_to_linear(0x80), 32_124);
        assert_eq!(ulaw_to_linear(0x00), -32_124);
        assert_eq!(linear_to_ulaw(i16::MAX), 0x80);
        assert_eq!(linear_to_ulaw(i16::MIN), 0x00);
    }

    #[test]
    fn alaw_silence_and_extremes_match_itu_t_g711() {
        assert_eq!(alaw_to_linear(0xD5), 8);
        assert_eq!(alaw_to_linear(0x55), -8);
        assert_eq!(linear_to_alaw(0), 0xD5);
        assert_eq!(alaw_to_linear(0xAA), 32_256);
        assert_eq!(alaw_to_linear(0x2A), -32_256);
        assert_eq!(linear_to_alaw(i16::MAX), 0xAA);
        assert_eq!(linear_to_alaw(i16::MIN), 0x2A);
    }

    #[test]
    fn ulaw_round_trips_all_256_codepoints_except_negative_zero() {
        for code in 0_u8..=255 {
            let pcm = ulaw_to_linear(code);
            let reencoded = linear_to_ulaw(pcm);
            if code == 0x7F {
                assert_eq!(reencoded, 0xFF);
            } else {
                assert_eq!(
                    reencoded, code,
                    "u-law mismatch for 0x{code:02X} (pcm={pcm})"
                );
            }
        }
    }

    #[test]
    fn alaw_round_trips_all_256_codepoints() {
        for code in 0_u8..=255 {
            let pcm = alaw_to_linear(code);
            let reencoded = linear_to_alaw(pcm);
            assert_eq!(
                reencoded, code,
                "A-law mismatch for 0x{code:02X} (pcm={pcm})"
            );
        }
    }

    #[test]
    fn slice_helpers_decode_and_encode_cleanly() {
        let pcm: Vec<i16> = (-16_000..=16_000).step_by(500).collect();
        let mut ulaw = Vec::new();
        encode_ulaw_into(&pcm, &mut ulaw);
        let mut decoded_ulaw = Vec::new();
        decode_ulaw_into(&ulaw, &mut decoded_ulaw);
        assert_eq!(decoded_ulaw.len(), pcm.len());
        for (&orig, &dec) in pcm.iter().zip(&decoded_ulaw) {
            let max_err = (i32::from(orig).abs() / 16).max(32);
            assert!((i32::from(orig) - i32::from(dec)).abs() <= max_err);
        }

        let mut alaw = Vec::new();
        encode_alaw_into(&pcm, &mut alaw);
        let mut decoded_alaw = Vec::new();
        decode_alaw_f32_into(&alaw, &mut decoded_alaw);
        assert_eq!(decoded_alaw.len(), pcm.len());
        for (&orig, &dec) in pcm.iter().zip(&decoded_alaw) {
            let expected = f32::from(orig) / 32_768.0;
            assert!((expected - dec).abs() < 0.05);
        }
    }
}
