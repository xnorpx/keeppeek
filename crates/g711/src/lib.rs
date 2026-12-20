//! Pure-Rust ITU-T G.711 μ-law (PCMU) and A-law (PCMA) audio codec.
//!
//! Provides constant-time table-based scalar decoders, branchless `const fn` scalar encoders,
//! and portable `fearless_simd` batch encoders and decoders under `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

mod simd;

pub(crate) const ULAW_BIAS: i32 = 0x84;
pub(crate) const ULAW_CLIP: i32 = 32_635;
pub(crate) const ALAW_CLIP: i32 = 32_635;

const _: () = {
    assert!(ULAW_BIAS == 132);
    assert!(ULAW_CLIP + ULAW_BIAS == i16::MAX as i32);
    assert!(ALAW_CLIP <= i16::MAX as i32);
};

const ULAW_DECODE_TABLE: [i16; 256] = {
    let mut table = [0_i16; 256];
    let mut i = 0_usize;
    while i < 256 {
        table[i] = ulaw_to_linear_formula(i as u8);
        i += 1;
    }
    table
};

const ALAW_DECODE_TABLE: [i16; 256] = {
    let mut table = [0_i16; 256];
    let mut i = 0_usize;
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
    let sign = if wide < 0 { 0x80_u8 } else { 0x00_u8 };
    let abs_sample = wide.unsigned_abs();
    let clipped = if abs_sample > ULAW_CLIP as u32 {
        ULAW_CLIP as u32
    } else {
        abs_sample
    };
    let magnitude = clipped + ULAW_BIAS as u32;
    // `magnitude` is in 132..=32_767, so `leading_zeros` is in 17..=24 and `exponent` in 0..=7.
    let exponent = (24 - magnitude.leading_zeros()) as u8;
    let mantissa = ((magnitude >> (exponent + 3)) & 0x0F) as u8;
    !(sign | (exponent << 4) | mantissa)
}

/// Encodes a signed 16-bit linear PCM sample to ITU-T G.711 A-law (PCMA).
#[inline]
#[must_use]
pub const fn linear_to_alaw(sample: i16) -> u8 {
    let wide = sample as i32;
    let sign = if wide < 0 { 0x00_u8 } else { 0x80_u8 };
    let abs_sample = wide.unsigned_abs();
    let magnitude = if abs_sample > ALAW_CLIP as u32 {
        ALAW_CLIP as u32
    } else {
        abs_sample
    };

    let encoded = if magnitude >= 256 {
        let exponent = (24 - magnitude.leading_zeros()) as u8;
        let mantissa = ((magnitude >> (exponent + 3)) & 0x0F) as u8;
        sign | (exponent << 4) | mantissa
    } else {
        sign | ((magnitude >> 4) as u8)
    };
    encoded ^ 0x55
}

/// Decodes a slice of G.711 μ-law bytes into signed 16-bit linear PCM samples.
pub fn decode_ulaw_into(input: &[u8], output: &mut Vec<i16>) {
    simd::decode_ulaw_vec(simd::detect_level(), input, output);
}

/// Decodes a slice of G.711 μ-law bytes into normalized `f32` PCM samples (`-1.0..=1.0`).
pub fn decode_ulaw_f32_into(input: &[u8], output: &mut Vec<f32>) {
    simd::decode_ulaw_f32_vec(simd::detect_level(), input, output);
}

/// Decodes a slice of G.711 A-law bytes into signed 16-bit linear PCM samples.
pub fn decode_alaw_into(input: &[u8], output: &mut Vec<i16>) {
    simd::decode_alaw_vec(simd::detect_level(), input, output);
}

/// Decodes a slice of G.711 A-law bytes into normalized `f32` PCM samples (`-1.0..=1.0`).
pub fn decode_alaw_f32_into(input: &[u8], output: &mut Vec<f32>) {
    simd::decode_alaw_f32_vec(simd::detect_level(), input, output);
}

/// Encodes signed 16-bit linear PCM samples into G.711 μ-law bytes.
pub fn encode_ulaw_into(input: &[i16], output: &mut Vec<u8>) {
    simd::encode_ulaw_vec(simd::detect_level(), input, output);
}

/// Encodes signed 16-bit linear PCM samples into G.711 A-law bytes.
pub fn encode_alaw_into(input: &[i16], output: &mut Vec<u8>) {
    simd::encode_alaw_vec(simd::detect_level(), input, output);
}

/// Encodes normalized `f32` PCM samples (`-1.0..=1.0`) directly into G.711 μ-law bytes.
pub fn encode_ulaw_f32_into(input: &[f32], output: &mut Vec<u8>) {
    simd::encode_ulaw_f32_vec(simd::detect_level(), input, output);
}

/// Encodes normalized `f32` PCM samples (`-1.0..=1.0`) directly into G.711 A-law bytes.
pub fn encode_alaw_f32_into(input: &[f32], output: &mut Vec<u8>) {
    simd::encode_alaw_f32_vec(simd::detect_level(), input, output);
}

#[cfg(test)]
mod tests {
    use super::*;
    use fearless_simd::Level;

    fn available_levels() -> Vec<Level> {
        let mut levels = Vec::new();
        let detected = simd::detect_level();
        levels.push(detected);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if let Some(avx2) = detected.as_avx2() {
                levels.push(Level::Avx2(avx2));
            }
            if let Some(sse4_2) = detected.as_sse4_2() {
                levels.push(Level::Sse4_2(sse4_2));
            }
            if let Some(sse2) = detected.as_sse2() {
                levels.push(Level::Sse2(sse2));
            }
        }
        levels.push(Level::baseline());
        levels
    }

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
    fn simd_encode_and_decode_are_exhaustive_bit_exact_across_levels() {
        let all_i16: Vec<i16> = (i16::MIN..=i16::MAX).collect();
        let all_u8: Vec<u8> = (0_u8..=255).collect();

        let expected_ulaw: Vec<u8> = all_i16.iter().map(|&s| linear_to_ulaw(s)).collect();
        let expected_alaw: Vec<u8> = all_i16.iter().map(|&s| linear_to_alaw(s)).collect();
        let expected_dec_u: Vec<i16> = all_u8.iter().map(|&c| ulaw_to_linear(c)).collect();
        let expected_dec_a: Vec<i16> = all_u8.iter().map(|&c| alaw_to_linear(c)).collect();
        let expected_dec_u_f32: Vec<u32> = expected_dec_u
            .iter()
            .map(|&s| (f32::from(s) / 32_768.0).to_bits())
            .collect();
        let expected_dec_a_f32: Vec<u32> = expected_dec_a
            .iter()
            .map(|&s| (f32::from(s) / 32_768.0).to_bits())
            .collect();

        for level in available_levels() {
            let mut got_u = vec![0_u8; all_i16.len()];
            simd::encode_ulaw_slice(level, &all_i16, &mut got_u);
            assert_eq!(got_u, expected_ulaw, "u-law encode mismatch on {level:?}");

            let mut got_a = vec![0_u8; all_i16.len()];
            simd::encode_alaw_slice(level, &all_i16, &mut got_a);
            assert_eq!(got_a, expected_alaw, "A-law encode mismatch on {level:?}");

            let mut got_du = vec![0_i16; all_u8.len()];
            simd::decode_ulaw_slice(level, &all_u8, &mut got_du);
            assert_eq!(got_du, expected_dec_u, "u-law decode mismatch on {level:?}");

            let mut got_da = vec![0_i16; all_u8.len()];
            simd::decode_alaw_slice(level, &all_u8, &mut got_da);
            assert_eq!(got_da, expected_dec_a, "A-law decode mismatch on {level:?}");

            let mut got_du_f = vec![0.0_f32; all_u8.len()];
            simd::decode_ulaw_f32_slice(level, &all_u8, &mut got_du_f);
            let got_du_bits: Vec<u32> = got_du_f.iter().map(|v| v.to_bits()).collect();
            assert_eq!(
                got_du_bits, expected_dec_u_f32,
                "u-law f32 decode mismatch on {level:?}"
            );

            let mut got_da_f = vec![0.0_f32; all_u8.len()];
            simd::decode_alaw_f32_slice(level, &all_u8, &mut got_da_f);
            let got_da_bits: Vec<u32> = got_da_f.iter().map(|v| v.to_bits()).collect();
            assert_eq!(
                got_da_bits, expected_dec_a_f32,
                "A-law f32 decode mismatch on {level:?}"
            );
        }

        if let Some(ref_path) = std::env::var_os("G711_C_REF_BIN") {
            let bytes = std::fs::read(&ref_path).expect("read C reference binary");
            assert_eq!(bytes.len(), 65_536 * 2 + 256 * 4);
            let ref_enc_u = &bytes[..65_536];
            let ref_enc_a = &bytes[65_536..131_072];
            let ref_dec_u: Vec<i16> = bytes[131_072..131_584]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| i16::from_le_bytes(c))
                .collect();
            let ref_dec_a: Vec<i16> = bytes[131_584..132_096]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&c| i16::from_le_bytes(c))
                .collect();
            assert_eq!(expected_ulaw.as_slice(), ref_enc_u, "u-law encode vs C ref");
            assert_eq!(expected_alaw.as_slice(), ref_enc_a, "A-law encode vs C ref");
            assert_eq!(expected_dec_u, ref_dec_u, "u-law decode vs C ref");
            assert_eq!(expected_dec_a, ref_dec_a, "A-law decode vs C ref");
        }
    }

    #[test]
    fn simd_f32_encoders_match_scalar_across_edge_cases_and_tail_lengths() {
        let mut samples: Vec<f32> = vec![
            0.0,
            -0.0,
            1.0,
            -1.0,
            1.5,
            -1.5,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            0.5 / 32_767.0,
            -0.5 / 32_767.0,
            0.4999999 / 32_767.0,
            -0.4999999 / 32_767.0,
            255.5 / 32_767.0,
            256.0 / 32_767.0,
            -256.0 / 32_767.0,
        ];
        for i in -1_024..=1_024 {
            samples.push((i as f32) / 1_024.0);
        }
        // Keep a non-multiple-of-32 tail to exercise remainder handling.
        assert_ne!(samples.len() % 32, 0);

        let expected_u: Vec<u8> = samples
            .iter()
            .map(|&s| linear_to_ulaw((s.clamp(-1.0, 1.0) * 32_767.0).round() as i16))
            .collect();
        let expected_a: Vec<u8> = samples
            .iter()
            .map(|&s| linear_to_alaw((s.clamp(-1.0, 1.0) * 32_767.0).round() as i16))
            .collect();

        for level in available_levels() {
            let mut got_u = vec![0_u8; samples.len()];
            simd::encode_ulaw_f32_slice(level, &samples, &mut got_u);
            assert_eq!(got_u, expected_u, "u-law f32 encode mismatch on {level:?}");

            let mut got_a = vec![0_u8; samples.len()];
            simd::encode_alaw_f32_slice(level, &samples, &mut got_a);
            assert_eq!(got_a, expected_a, "A-law f32 encode mismatch on {level:?}");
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

    #[test]
    fn empty_and_odd_length_vectors_preserve_existing_output_prefix() {
        let mut out_u8 = vec![0xAB];
        encode_ulaw_into(&[], &mut out_u8);
        assert_eq!(out_u8, vec![0xAB]);
        encode_ulaw_into(&[0, 1000, -1000], &mut out_u8);
        assert_eq!(
            out_u8,
            vec![
                0xAB,
                linear_to_ulaw(0),
                linear_to_ulaw(1000),
                linear_to_ulaw(-1000),
            ]
        );
    }
}
