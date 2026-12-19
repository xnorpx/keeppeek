//! Portable `fearless_simd` kernels for ITU-T G.711 μ-law and A-law coding.

use crate::{
    ALAW_CLIP, ULAW_BIAS, ULAW_CLIP, alaw_to_linear, linear_to_alaw, linear_to_ulaw, ulaw_to_linear,
};
use fearless_simd::{Level, dispatch, prelude::*};

// IEEE-754 biased exponent offset for segment 0 (bit 7 -> 127 + 7 = 134), shifted to bits 11..4.
const G711_FLOAT_EXP_OFFSET: u32 = (127 + 7) << 4;
// IEEE-754 bit base for `((mantissa << 3) + 0x84) << exponent` as f32 (exp=134, bit 18 set).
const G711_DECODE_I16_BASE_BITS: u32 = (134 << 23) | (1 << 18);
// Same bit base scaled by 2^-15 (`1.0 / 32768.0`) for direct normalized f32 decode.
const G711_DECODE_F32_BASE_BITS: u32 = ((134 - 15) << 23) | (1 << 18);
const ULAW_BIAS_F32: f32 = (ULAW_BIAS as f32) / 32_768.0;
const ALAW_LO_OFFSET_F32: f32 = 256.0 / 32_768.0;
const PCM_F32_SCALE: f32 = 32_767.0;
const ROUND_HALF_BIAS: f32 = f32::next_down(0.5);

#[inline]
pub fn detect_level() -> Level {
    Level::try_detect().unwrap_or_else(Level::baseline)
}

#[inline(always)]
fn encode_ulaw_i32s<S: Simd>(simd: S, samples: S::i32s) -> S::u32s {
    let sign = (samples.cast_unsigned() >> 24) & 0x80;
    let mag = samples.abs().min(ULAW_CLIP) + ULAW_BIAS;
    let bits = mag.to_float::<S::f32s>().to_bits();
    let exp_man = (bits >> 19) - G711_FLOAT_EXP_OFFSET;
    // Output fits in 0..=255; final bitwise NOT runs once after packing to `S::u8s`.
    let _ = simd;
    sign | exp_man
}

#[inline(always)]
fn encode_alaw_i32s<S: Simd>(simd: S, samples: S::i32s) -> S::u32s {
    let sign = ((!samples.cast_unsigned()) >> 24) & 0x80;
    let mag = samples.abs().min(ALAW_CLIP);
    let hi_mask = mag.simd_ge(256);
    let hi_exp_man = (mag.to_float::<S::f32s>().to_bits() >> 19) - G711_FLOAT_EXP_OFFSET;
    let lo_man = mag.cast_unsigned() >> 4;
    let exp_man = hi_mask.select(hi_exp_man, lo_man);
    let _ = simd;
    sign | exp_man
}

#[inline(always)]
fn f32s_to_pcm_i32s<S: Simd>(simd: S, samples: S::f32s) -> S::i32s {
    let zero = S::f32s::splat(simd, 0.0);
    let clean = samples.is_nan().select(zero, samples).clamp(-1.0, 1.0);
    let scaled = clean * PCM_F32_SCALE;
    let bias = S::f32s::splat(simd, ROUND_HALF_BIAS).copysign(scaled);
    (scaled + bias).to_int::<S::i32s>()
}

#[inline(always)]
fn encode_ulaw_slice_simd<S: Simd>(simd: S, input: &[i16], output: &mut [u8]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 u-law encode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let half_w = S::i16s::LEN;
    debug_assert_eq!(half_w * 2, lane_w);

    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let v0 = S::i16s::from_slice(simd, &in_chunk[..half_w]);
        let v1 = S::i16s::from_slice(simd, &in_chunk[half_w..]);
        let (a0, a1) = v0.widen();
        let (b0, b1) = v1.widen();
        let u0 = encode_ulaw_i32s(simd, a0).relaxed_narrow(encode_ulaw_i32s(simd, a1));
        let u1 = encode_ulaw_i32s(simd, b0).relaxed_narrow(encode_ulaw_i32s(simd, b1));
        (!u0.relaxed_narrow(u1)).store_slice(out_chunk);
    }
    for (&s, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        *dst = linear_to_ulaw(s);
    }
}

#[inline(always)]
fn encode_alaw_slice_simd<S: Simd>(simd: S, input: &[i16], output: &mut [u8]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 A-law encode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let half_w = S::i16s::LEN;
    debug_assert_eq!(half_w * 2, lane_w);

    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let v0 = S::i16s::from_slice(simd, &in_chunk[..half_w]);
        let v1 = S::i16s::from_slice(simd, &in_chunk[half_w..]);
        let (a0, a1) = v0.widen();
        let (b0, b1) = v1.widen();
        let u0 = encode_alaw_i32s(simd, a0).relaxed_narrow(encode_alaw_i32s(simd, a1));
        let u1 = encode_alaw_i32s(simd, b0).relaxed_narrow(encode_alaw_i32s(simd, b1));
        (u0.relaxed_narrow(u1) ^ 0x55).store_slice(out_chunk);
    }
    for (&s, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        *dst = linear_to_alaw(s);
    }
}

#[inline(always)]
fn encode_ulaw_f32_slice_simd<S: Simd>(simd: S, input: &[f32], output: &mut [u8]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 f32 u-law encode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let f_w = S::f32s::LEN;
    debug_assert_eq!(f_w * 4, lane_w);

    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let s0 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[..f_w]));
        let s1 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[f_w..2 * f_w]));
        let s2 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[2 * f_w..3 * f_w]));
        let s3 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[3 * f_w..]));
        let u0 = encode_ulaw_i32s(simd, s0).relaxed_narrow(encode_ulaw_i32s(simd, s1));
        let u1 = encode_ulaw_i32s(simd, s2).relaxed_narrow(encode_ulaw_i32s(simd, s3));
        (!u0.relaxed_narrow(u1)).store_slice(out_chunk);
    }
    for (&s, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        let pcm = (s.clamp(-1.0, 1.0) * PCM_F32_SCALE).round() as i16;
        *dst = linear_to_ulaw(pcm);
    }
}

#[inline(always)]
fn encode_alaw_f32_slice_simd<S: Simd>(simd: S, input: &[f32], output: &mut [u8]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 f32 A-law encode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let f_w = S::f32s::LEN;
    debug_assert_eq!(f_w * 4, lane_w);

    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let s0 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[..f_w]));
        let s1 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[f_w..2 * f_w]));
        let s2 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[2 * f_w..3 * f_w]));
        let s3 = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[3 * f_w..]));
        let u0 = encode_alaw_i32s(simd, s0).relaxed_narrow(encode_alaw_i32s(simd, s1));
        let u1 = encode_alaw_i32s(simd, s2).relaxed_narrow(encode_alaw_i32s(simd, s3));
        (u0.relaxed_narrow(u1) ^ 0x55).store_slice(out_chunk);
    }
    for (&s, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        let pcm = (s.clamp(-1.0, 1.0) * PCM_F32_SCALE).round() as i16;
        *dst = linear_to_alaw(pcm);
    }
}

#[inline(always)]
fn decode_ulaw_u32_to_i32<S: Simd>(inv: S::u32s) -> S::i32s {
    let exp_man = inv & 0x7F;
    let mag_f32 = S::f32s::from_bits((exp_man << 19) + G711_DECODE_I16_BASE_BITS);
    let mag_i32 = (mag_f32 - (ULAW_BIAS as f32)).to_int::<S::i32s>();
    let neg_mask = (inv << 24).cast_signed() >> 31;
    (mag_i32 ^ neg_mask) - neg_mask
}

#[inline(always)]
fn decode_ulaw_u32_to_f32<S: Simd>(inv: S::u32s) -> S::f32s {
    let exp_man = inv & 0x7F;
    let sign_bit = (inv & 0x80) << 24;
    let mag_f32 = S::f32s::from_bits((exp_man << 19) + G711_DECODE_F32_BASE_BITS) - ULAW_BIAS_F32;
    // Adding +0.0 turns -0.0 (from codepoint 0x7F) into +0.0 to match scalar bit-for-bit.
    S::f32s::from_bits(mag_f32.to_bits() | sign_bit) + 0.0
}

#[inline(always)]
fn decode_alaw_u32_to_i32<S: Simd>(unmasked: S::u32s) -> S::i32s {
    let exp_man = unmasked & 0x7F;
    let exp_zero = exp_man.simd_lt(0x10);
    let hi_f32 = S::f32s::from_bits((exp_man << 19) + G711_DECODE_I16_BASE_BITS);
    let lo_f32 = hi_f32.mul_add(2.0, -256.0);
    let mag_i32 = exp_zero.select(lo_f32, hi_f32).to_int::<S::i32s>();
    let neg_mask = ((!unmasked) << 24).cast_signed() >> 31;
    (mag_i32 ^ neg_mask) - neg_mask
}

#[inline(always)]
fn decode_alaw_u32_to_f32<S: Simd>(unmasked: S::u32s) -> S::f32s {
    let exp_man = unmasked & 0x7F;
    let exp_zero = exp_man.simd_lt(0x10);
    let hi_f32 = S::f32s::from_bits((exp_man << 19) + G711_DECODE_F32_BASE_BITS);
    let lo_f32 = hi_f32.mul_add(2.0, -ALAW_LO_OFFSET_F32);
    let mag_f32 = exp_zero.select(lo_f32, hi_f32);
    let sign_bit = ((!unmasked) & 0x80) << 24;
    S::f32s::from_bits(mag_f32.to_bits() | sign_bit)
}

#[inline(always)]
fn decode_ulaw_slice_simd<S: Simd>(simd: S, input: &[u8], output: &mut [i16]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 u-law decode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let half_w = S::i16s::LEN;
    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let inv = !S::u8s::from_slice(simd, in_chunk);
        let (u16_lo, u16_hi) = inv.widen();
        let (a0, a1) = u16_lo.widen();
        let (b0, b1) = u16_hi.widen();
        decode_ulaw_u32_to_i32::<S>(a0)
            .saturating_narrow(decode_ulaw_u32_to_i32::<S>(a1))
            .store_slice(&mut out_chunk[..half_w]);
        decode_ulaw_u32_to_i32::<S>(b0)
            .saturating_narrow(decode_ulaw_u32_to_i32::<S>(b1))
            .store_slice(&mut out_chunk[half_w..]);
    }
    for (&b, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        *dst = ulaw_to_linear(b);
    }
}

#[inline(always)]
fn decode_alaw_slice_simd<S: Simd>(simd: S, input: &[u8], output: &mut [i16]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 A-law decode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let half_w = S::i16s::LEN;
    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let unmasked = S::u8s::from_slice(simd, in_chunk) ^ 0x55;
        let (u16_lo, u16_hi) = unmasked.widen();
        let (a0, a1) = u16_lo.widen();
        let (b0, b1) = u16_hi.widen();
        decode_alaw_u32_to_i32::<S>(a0)
            .saturating_narrow(decode_alaw_u32_to_i32::<S>(a1))
            .store_slice(&mut out_chunk[..half_w]);
        decode_alaw_u32_to_i32::<S>(b0)
            .saturating_narrow(decode_alaw_u32_to_i32::<S>(b1))
            .store_slice(&mut out_chunk[half_w..]);
    }
    for (&b, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        *dst = alaw_to_linear(b);
    }
}

#[inline(always)]
fn decode_ulaw_f32_slice_simd<S: Simd>(simd: S, input: &[u8], output: &mut [f32]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 f32 u-law decode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let f_w = S::f32s::LEN;
    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let inv = !S::u8s::from_slice(simd, in_chunk);
        let (u16_lo, u16_hi) = inv.widen();
        let (a0, a1) = u16_lo.widen();
        let (b0, b1) = u16_hi.widen();
        decode_ulaw_u32_to_f32::<S>(a0).store_slice(&mut out_chunk[..f_w]);
        decode_ulaw_u32_to_f32::<S>(a1).store_slice(&mut out_chunk[f_w..2 * f_w]);
        decode_ulaw_u32_to_f32::<S>(b0).store_slice(&mut out_chunk[2 * f_w..3 * f_w]);
        decode_ulaw_u32_to_f32::<S>(b1).store_slice(&mut out_chunk[3 * f_w..]);
    }
    for (&b, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        *dst = f32::from(ulaw_to_linear(b)) / 32_768.0;
    }
}

#[inline(always)]
fn decode_alaw_f32_slice_simd<S: Simd>(simd: S, input: &[u8], output: &mut [f32]) {
    assert_eq!(
        input.len(),
        output.len(),
        "g711 f32 A-law decode slice length mismatch: input {}, output {}",
        input.len(),
        output.len()
    );
    let lane_w = S::u8s::LEN;
    let f_w = S::f32s::LEN;
    let mut in_chunks = input.chunks_exact(lane_w);
    let mut out_chunks = output.chunks_exact_mut(lane_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let unmasked = S::u8s::from_slice(simd, in_chunk) ^ 0x55;
        let (u16_lo, u16_hi) = unmasked.widen();
        let (a0, a1) = u16_lo.widen();
        let (b0, b1) = u16_hi.widen();
        decode_alaw_u32_to_f32::<S>(a0).store_slice(&mut out_chunk[..f_w]);
        decode_alaw_u32_to_f32::<S>(a1).store_slice(&mut out_chunk[f_w..2 * f_w]);
        decode_alaw_u32_to_f32::<S>(b0).store_slice(&mut out_chunk[2 * f_w..3 * f_w]);
        decode_alaw_u32_to_f32::<S>(b1).store_slice(&mut out_chunk[3 * f_w..]);
    }
    for (&b, dst) in in_chunks
        .remainder()
        .iter()
        .zip(out_chunks.into_remainder())
    {
        *dst = f32::from(alaw_to_linear(b)) / 32_768.0;
    }
}

#[cfg(test)]
pub fn encode_ulaw_slice(level: Level, input: &[i16], output: &mut [u8]) {
    dispatch!(level, simd => encode_ulaw_slice_simd(simd, input, output));
}

#[cfg(test)]
pub fn encode_alaw_slice(level: Level, input: &[i16], output: &mut [u8]) {
    dispatch!(level, simd => encode_alaw_slice_simd(simd, input, output));
}

#[cfg(test)]
pub fn encode_ulaw_f32_slice(level: Level, input: &[f32], output: &mut [u8]) {
    dispatch!(level, simd => encode_ulaw_f32_slice_simd(simd, input, output));
}

#[cfg(test)]
pub fn encode_alaw_f32_slice(level: Level, input: &[f32], output: &mut [u8]) {
    dispatch!(level, simd => encode_alaw_f32_slice_simd(simd, input, output));
}

#[cfg(test)]
pub fn decode_ulaw_slice(level: Level, input: &[u8], output: &mut [i16]) {
    dispatch!(level, simd => decode_ulaw_slice_simd(simd, input, output));
}

#[cfg(test)]
pub fn decode_alaw_slice(level: Level, input: &[u8], output: &mut [i16]) {
    dispatch!(level, simd => decode_alaw_slice_simd(simd, input, output));
}

#[cfg(test)]
pub fn decode_ulaw_f32_slice(level: Level, input: &[u8], output: &mut [f32]) {
    dispatch!(level, simd => decode_ulaw_f32_slice_simd(simd, input, output));
}

#[cfg(test)]
pub fn decode_alaw_f32_slice(level: Level, input: &[u8], output: &mut [f32]) {
    dispatch!(level, simd => decode_alaw_f32_slice_simd(simd, input, output));
}

#[inline(always)]
fn run_direct<T: Copy, U: Copy + Default>(
    input: &[T],
    output: &mut Vec<U>,
    mut f: impl FnMut(&[T], &mut [U]),
) {
    if input.is_empty() {
        return;
    }
    let start = output.len();
    output.resize(start + input.len(), U::default());
    f(input, &mut output[start..]);
}

pub fn encode_ulaw_vec(level: Level, input: &[i16], output: &mut Vec<u8>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| encode_ulaw_slice_simd(simd, src, dst)));
}

pub fn encode_alaw_vec(level: Level, input: &[i16], output: &mut Vec<u8>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| encode_alaw_slice_simd(simd, src, dst)));
}

pub fn encode_ulaw_f32_vec(level: Level, input: &[f32], output: &mut Vec<u8>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| encode_ulaw_f32_slice_simd(simd, src, dst)));
}

pub fn encode_alaw_f32_vec(level: Level, input: &[f32], output: &mut Vec<u8>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| encode_alaw_f32_slice_simd(simd, src, dst)));
}

pub fn decode_ulaw_vec(level: Level, input: &[u8], output: &mut Vec<i16>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| decode_ulaw_slice_simd(simd, src, dst)));
}

pub fn decode_alaw_vec(level: Level, input: &[u8], output: &mut Vec<i16>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| decode_alaw_slice_simd(simd, src, dst)));
}

pub fn decode_ulaw_f32_vec(level: Level, input: &[u8], output: &mut Vec<f32>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| decode_ulaw_f32_slice_simd(simd, src, dst)));
}

pub fn decode_alaw_f32_vec(level: Level, input: &[u8], output: &mut Vec<f32>) {
    dispatch!(level, simd => run_direct(input, output, |src, dst| decode_alaw_f32_slice_simd(simd, src, dst)));
}
