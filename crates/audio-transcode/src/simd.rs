//! Portable `fearless_simd` kernels for PCM conversion, channel mixing, and FIR dot products.

use fearless_simd::{Level, dispatch, prelude::*};

const INV_I16_SCALE: f32 = 1.0 / 32_768.0;
const PCM_S16_SCALE: f32 = 32_767.0;
const ROUND_HALF_BIAS: f32 = f32::next_down(0.5);

#[inline]
pub fn detect_level() -> Level {
    Level::try_detect().unwrap_or_else(Level::baseline)
}

#[inline(always)]
fn pcm_s16le_to_f32_slice_simd<S: Simd>(simd: S, bytes: &[u8], out: &mut [f32]) {
    let i16_w = S::i16s::LEN;
    let f_w = S::f32s::LEN;
    let byte_w = S::u8s::LEN;
    debug_assert_eq!(i16_w * 2, byte_w);
    debug_assert_eq!(f_w * 2, i16_w);
    assert_eq!(
        bytes.len() / 2,
        out.len(),
        "PCM S16LE decode length mismatch: {} sample pairs vs {} f32 slots",
        bytes.len() / 2,
        out.len()
    );

    let scale = S::f32s::splat(simd, INV_I16_SCALE);
    let mut in_chunks = bytes.chunks_exact(byte_w);
    let mut out_chunks = out.chunks_exact_mut(i16_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let raw_i16: S::i16s = S::u8s::from_slice(simd, in_chunk).bitcast();
        #[cfg(target_endian = "big")]
        let raw_i16 = raw_i16.swap_bytes();
        let (lo_i32, hi_i32) = raw_i16.widen();
        (lo_i32.to_float::<S::f32s>() * scale).store_slice(&mut out_chunk[..f_w]);
        (hi_i32.to_float::<S::f32s>() * scale).store_slice(&mut out_chunk[f_w..]);
    }
    let rem_pairs = in_chunks.remainder().as_chunks::<2>().0;
    for (&pair, dst) in rem_pairs.iter().zip(out_chunks.into_remainder()) {
        *dst = f32::from(i16::from_le_bytes(pair)) * INV_I16_SCALE;
    }
}

pub fn pcm_s16le_to_f32_into(level: Level, bytes: &[u8], out: &mut Vec<f32>) {
    let sample_count = bytes.len() / 2;
    if sample_count == 0 {
        return;
    }
    let start = out.len();
    out.resize(start + sample_count, 0.0);
    let aligned_bytes = &bytes[..sample_count * 2];
    dispatch!(level, simd => pcm_s16le_to_f32_slice_simd(simd, aligned_bytes, &mut out[start..]));
}

#[inline(always)]
fn pcm_f32_clamp_slice_simd<S: Simd>(simd: S, bytes: &[u8], out: &mut [f32]) {
    let f_w = S::f32s::LEN;
    let byte_w = S::u8s::LEN;
    debug_assert_eq!(f_w * 4, byte_w);
    assert_eq!(
        bytes.len() / 4,
        out.len(),
        "PCM F32 decode length mismatch: {} floats vs {} slots",
        bytes.len() / 4,
        out.len()
    );

    let min_v = S::f32s::splat(simd, -1.0);
    let max_v = S::f32s::splat(simd, 1.0);
    let mut in_chunks = bytes.chunks_exact(byte_w);
    let mut out_chunks = out.chunks_exact_mut(f_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let v: S::f32s = S::u8s::from_slice(simd, in_chunk).bitcast();
        v.clamp(min_v, max_v).store_slice(out_chunk);
    }
    let rem_quads = in_chunks.remainder().as_chunks::<4>().0;
    for (&quad, dst) in rem_quads.iter().zip(out_chunks.into_remainder()) {
        *dst = f32::from_ne_bytes(quad).clamp(-1.0, 1.0);
    }
}

pub fn pcm_f32_clamp_into(level: Level, bytes: &[u8], out: &mut Vec<f32>) {
    let sample_count = bytes.len() / 4;
    if sample_count == 0 {
        return;
    }
    let start = out.len();
    out.resize(start + sample_count, 0.0);
    let aligned_bytes = &bytes[..sample_count * 4];
    dispatch!(level, simd => pcm_f32_clamp_slice_simd(simd, aligned_bytes, &mut out[start..]));
}

#[inline(always)]
fn f32s_to_pcm_i32s<S: Simd>(simd: S, samples: S::f32s) -> S::i32s {
    let zero = S::f32s::splat(simd, 0.0);
    let clean = samples.is_nan().select(zero, samples).clamp(-1.0, 1.0);
    let scaled = clean * PCM_S16_SCALE;
    let bias = S::f32s::splat(simd, ROUND_HALF_BIAS).copysign(scaled);
    (scaled + bias).to_int::<S::i32s>()
}

#[inline(always)]
fn f32_to_pcm_s16le_slice_simd<S: Simd>(simd: S, samples: &[f32], out_bytes: &mut [u8]) {
    let f_w = S::f32s::LEN;
    let i16_w = S::i16s::LEN;
    let byte_w = S::u8s::LEN;
    debug_assert_eq!(f_w * 2, i16_w);
    debug_assert_eq!(i16_w * 2, byte_w);
    assert_eq!(
        samples.len() * 2,
        out_bytes.len(),
        "PCM S16LE encode length mismatch: {} samples vs {} bytes",
        samples.len(),
        out_bytes.len()
    );

    let mut in_chunks = samples.chunks_exact(i16_w);
    let mut out_chunks = out_bytes.chunks_exact_mut(byte_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let lo = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[..f_w]));
        let hi = f32s_to_pcm_i32s(simd, S::f32s::from_slice(simd, &in_chunk[f_w..]));
        let packed = lo.saturating_narrow(hi);
        #[cfg(target_endian = "big")]
        let packed = packed.swap_bytes();
        packed.to_bytes().store_slice(out_chunk);
    }
    let rem_out = out_chunks.into_remainder().as_chunks_mut::<2>().0;
    for (&s, dst) in in_chunks.remainder().iter().zip(rem_out) {
        let pcm = (s.clamp(-1.0, 1.0) * PCM_S16_SCALE).round() as i16;
        *dst = pcm.to_le_bytes();
    }
}

pub fn f32_to_pcm_s16le_vec(level: Level, samples: &[f32]) -> Vec<u8> {
    let mut out = vec![0_u8; samples.len() * 2];
    if !samples.is_empty() {
        dispatch!(level, simd => f32_to_pcm_s16le_slice_simd(simd, samples, &mut out));
    }
    out
}

#[inline(always)]
fn mix_stereo_to_mono_slice_simd<S: Simd>(simd: S, input: &[f32], out: &mut [f32]) {
    let f_w = S::f32s::LEN;
    let pair_w = f_w * 2;
    assert_eq!(
        input.len() / 2,
        out.len(),
        "stereo-to-mono mix length mismatch: {} frames vs {} output samples",
        input.len() / 2,
        out.len()
    );

    let half = S::f32s::splat(simd, 0.5);
    let mut in_chunks = input.chunks_exact(pair_w);
    let mut out_chunks = out.chunks_exact_mut(f_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let a = S::f32s::from_slice(simd, &in_chunk[..f_w]);
        let b = S::f32s::from_slice(simd, &in_chunk[f_w..]);
        let (left, right) = a.deinterleave(b);
        ((left + right) * half).store_slice(out_chunk);
    }
    let rem_pairs = in_chunks.remainder().as_chunks::<2>().0;
    for (&[l, r], dst) in rem_pairs.iter().zip(out_chunks.into_remainder()) {
        *dst = 0.5 * (l + r);
    }
}

#[inline(always)]
fn mix_mono_to_stereo_slice_simd<S: Simd>(simd: S, input: &[f32], out: &mut [f32]) {
    let f_w = S::f32s::LEN;
    let pair_w = f_w * 2;
    assert_eq!(
        input.len() * 2,
        out.len(),
        "mono-to-stereo mix length mismatch: {} samples vs {} stereo slots",
        input.len(),
        out.len()
    );

    let mut in_chunks = input.chunks_exact(f_w);
    let mut out_chunks = out.chunks_exact_mut(pair_w);
    for (in_chunk, out_chunk) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
        let v = S::f32s::from_slice(simd, in_chunk);
        let (lo, hi) = v.interleave(v);
        lo.store_slice(&mut out_chunk[..f_w]);
        hi.store_slice(&mut out_chunk[f_w..]);
    }
    let rem_out = out_chunks.into_remainder().as_chunks_mut::<2>().0;
    for (&s, dst) in in_chunks.remainder().iter().zip(rem_out) {
        dst[0] = s;
        dst[1] = s;
    }
}

pub fn mix_channels_into(
    level: Level,
    input: &[f32],
    in_ch: usize,
    out_ch: usize,
    output: &mut Vec<f32>,
) {
    if in_ch == out_ch {
        output.extend_from_slice(input);
        return;
    }
    match (in_ch, out_ch) {
        (2, 1) => {
            let frames = input.len() / 2;
            if frames == 0 {
                return;
            }
            let start = output.len();
            output.resize(start + frames, 0.0);
            dispatch!(level, simd => mix_stereo_to_mono_slice_simd(simd, &input[..frames * 2], &mut output[start..]));
        }
        (1, 2) => {
            if input.is_empty() {
                return;
            }
            let start = output.len();
            output.resize(start + input.len() * 2, 0.0);
            dispatch!(level, simd => mix_mono_to_stereo_slice_simd(simd, input, &mut output[start..]));
        }
        _ => {}
    }
}

#[inline(always)]
fn deinterleave_stereo_slice_simd<S: Simd>(
    simd: S,
    interleaved: &[f32],
    left_out: &mut [f32],
    right_out: &mut [f32],
) {
    let f_w = S::f32s::LEN;
    let pair_w = f_w * 2;
    assert_eq!(left_out.len(), right_out.len());
    assert_eq!(interleaved.len(), left_out.len() * 2);

    let mut in_chunks = interleaved.chunks_exact(pair_w);
    let mut l_chunks = left_out.chunks_exact_mut(f_w);
    let mut r_chunks = right_out.chunks_exact_mut(f_w);
    for ((in_c, l_c), r_c) in in_chunks
        .by_ref()
        .zip(l_chunks.by_ref())
        .zip(r_chunks.by_ref())
    {
        let a = S::f32s::from_slice(simd, &in_c[..f_w]);
        let b = S::f32s::from_slice(simd, &in_c[f_w..]);
        let (l, r) = a.deinterleave(b);
        l.store_slice(l_c);
        r.store_slice(r_c);
    }
    let rem_pairs = in_chunks.remainder().as_chunks::<2>().0;
    for ((&[l, r], dst_l), dst_r) in rem_pairs
        .iter()
        .zip(l_chunks.into_remainder())
        .zip(r_chunks.into_remainder())
    {
        *dst_l = l;
        *dst_r = r;
    }
}

pub fn deinterleave_stereo(
    level: Level,
    interleaved: &[f32],
    left_out: &mut [f32],
    right_out: &mut [f32],
) {
    if left_out.is_empty() {
        return;
    }
    dispatch!(level, simd => deinterleave_stereo_slice_simd(simd, interleaved, left_out, right_out));
}

#[inline(always)]
pub fn dot_f32<S: Simd>(simd: S, x: &[f32], h: &[f32]) -> f32 {
    debug_assert_eq!(x.len(), h.len());
    debug_assert!(h.len().is_multiple_of(S::f32s::LEN));
    let w = S::f32s::LEN;
    let w4 = w * 4;
    let mut acc0 = S::f32s::splat(simd, 0.0);
    let mut acc1 = S::f32s::splat(simd, 0.0);
    let mut acc2 = S::f32s::splat(simd, 0.0);
    let mut acc3 = S::f32s::splat(simd, 0.0);

    let mut x4 = x.chunks_exact(w4);
    let mut h4 = h.chunks_exact(w4);
    for (xc, hc) in x4.by_ref().zip(h4.by_ref()) {
        acc0 =
            S::f32s::from_slice(simd, &xc[..w]).mul_add(S::f32s::from_slice(simd, &hc[..w]), acc0);
        acc1 = S::f32s::from_slice(simd, &xc[w..2 * w])
            .mul_add(S::f32s::from_slice(simd, &hc[w..2 * w]), acc1);
        acc2 = S::f32s::from_slice(simd, &xc[2 * w..3 * w])
            .mul_add(S::f32s::from_slice(simd, &hc[2 * w..3 * w]), acc2);
        acc3 = S::f32s::from_slice(simd, &xc[3 * w..])
            .mul_add(S::f32s::from_slice(simd, &hc[3 * w..]), acc3);
    }

    let x1 = x4.remainder().chunks_exact(w);
    let h1 = h4.remainder().chunks_exact(w);
    for (xc, hc) in x1.zip(h1) {
        acc0 = S::f32s::from_slice(simd, xc).mul_add(S::f32s::from_slice(simd, hc), acc0);
    }
    ((acc0 + acc1) + (acc2 + acc3)).reduce_sum()
}

#[inline(always)]
pub fn dot_f32_x4_shared<S: Simd>(
    simd: S,
    x0: &[f32],
    x1: &[f32],
    x2: &[f32],
    x3: &[f32],
    h: &[f32],
) -> [f32; 4] {
    let w = S::f32s::LEN;
    debug_assert_eq!(x0.len(), h.len());
    debug_assert_eq!(x1.len(), h.len());
    debug_assert_eq!(x2.len(), h.len());
    debug_assert_eq!(x3.len(), h.len());
    debug_assert!(h.len().is_multiple_of(w));

    let mut a0 = S::f32s::splat(simd, 0.0);
    let mut a1 = S::f32s::splat(simd, 0.0);
    let mut a2 = S::f32s::splat(simd, 0.0);
    let mut a3 = S::f32s::splat(simd, 0.0);

    let it = h
        .chunks_exact(w)
        .zip(x0.chunks_exact(w))
        .zip(x1.chunks_exact(w))
        .zip(x2.chunks_exact(w))
        .zip(x3.chunks_exact(w));
    for ((((hc, c0), c1), c2), c3) in it {
        let hv = S::f32s::from_slice(simd, hc);
        a0 = S::f32s::from_slice(simd, c0).mul_add(hv, a0);
        a1 = S::f32s::from_slice(simd, c1).mul_add(hv, a1);
        a2 = S::f32s::from_slice(simd, c2).mul_add(hv, a2);
        a3 = S::f32s::from_slice(simd, c3).mul_add(hv, a3);
    }
    [
        a0.reduce_sum(),
        a1.reduce_sum(),
        a2.reduce_sum(),
        a3.reduce_sum(),
    ]
}

#[inline(always)]
pub fn dot_f32_x4_const<S: Simd, const TAPS: usize>(
    simd: S,
    xs: [&[f32; TAPS]; 4],
    hs: [&[f32; TAPS]; 4],
) -> [f32; 4] {
    let w = S::f32s::LEN;
    debug_assert!(TAPS.is_multiple_of(w));

    let mut a0 = S::f32s::splat(simd, 0.0);
    let mut a1 = S::f32s::splat(simd, 0.0);
    let mut a2 = S::f32s::splat(simd, 0.0);
    let mut a3 = S::f32s::splat(simd, 0.0);

    let mut i = 0_usize;
    while i < TAPS {
        a0 = S::f32s::from_slice(simd, &xs[0][i..i + w])
            .mul_add(S::f32s::from_slice(simd, &hs[0][i..i + w]), a0);
        a1 = S::f32s::from_slice(simd, &xs[1][i..i + w])
            .mul_add(S::f32s::from_slice(simd, &hs[1][i..i + w]), a1);
        a2 = S::f32s::from_slice(simd, &xs[2][i..i + w])
            .mul_add(S::f32s::from_slice(simd, &hs[2][i..i + w]), a2);
        a3 = S::f32s::from_slice(simd, &xs[3][i..i + w])
            .mul_add(S::f32s::from_slice(simd, &hs[3][i..i + w]), a3);
        i += w;
    }
    [
        a0.reduce_sum(),
        a1.reduce_sum(),
        a2.reduce_sum(),
        a3.reduce_sum(),
    ]
}

#[inline(always)]
pub fn dot_f32_x4<S: Simd>(simd: S, xs: [&[f32]; 4], hs: [&[f32]; 4]) -> [f32; 4] {
    let w = S::f32s::LEN;
    let n = hs[0].len();
    debug_assert!(n.is_multiple_of(w));

    let mut a0 = S::f32s::splat(simd, 0.0);
    let mut a1 = S::f32s::splat(simd, 0.0);
    let mut a2 = S::f32s::splat(simd, 0.0);
    let mut a3 = S::f32s::splat(simd, 0.0);

    let it = xs[0]
        .chunks_exact(w)
        .zip(hs[0].chunks_exact(w))
        .zip(xs[1].chunks_exact(w).zip(hs[1].chunks_exact(w)))
        .zip(xs[2].chunks_exact(w).zip(hs[2].chunks_exact(w)))
        .zip(xs[3].chunks_exact(w).zip(hs[3].chunks_exact(w)));
    for ((((c0, h0), (c1, h1)), (c2, h2)), (c3, h3)) in it {
        a0 = S::f32s::from_slice(simd, c0).mul_add(S::f32s::from_slice(simd, h0), a0);
        a1 = S::f32s::from_slice(simd, c1).mul_add(S::f32s::from_slice(simd, h1), a1);
        a2 = S::f32s::from_slice(simd, c2).mul_add(S::f32s::from_slice(simd, h2), a2);
        a3 = S::f32s::from_slice(simd, c3).mul_add(S::f32s::from_slice(simd, h3), a3);
    }
    [
        a0.reduce_sum(),
        a1.reduce_sum(),
        a2.reduce_sum(),
        a3.reduce_sum(),
    ]
}

#[inline(always)]
pub fn dot_f32_stereo<S: Simd>(simd: S, xl: &[f32], xr: &[f32], h: &[f32]) -> (f32, f32) {
    let w = S::f32s::LEN;
    let w2 = w * 2;
    debug_assert_eq!(xl.len(), h.len());
    debug_assert_eq!(xr.len(), h.len());
    debug_assert!(h.len().is_multiple_of(w));

    let mut al0 = S::f32s::splat(simd, 0.0);
    let mut al1 = S::f32s::splat(simd, 0.0);
    let mut ar0 = S::f32s::splat(simd, 0.0);
    let mut ar1 = S::f32s::splat(simd, 0.0);

    let mut xl2 = xl.chunks_exact(w2);
    let mut xr2 = xr.chunks_exact(w2);
    let mut h2 = h.chunks_exact(w2);
    for ((lc, rc), hc) in xl2.by_ref().zip(xr2.by_ref()).zip(h2.by_ref()) {
        let c0 = S::f32s::from_slice(simd, &hc[..w]);
        let c1 = S::f32s::from_slice(simd, &hc[w..]);
        al0 = S::f32s::from_slice(simd, &lc[..w]).mul_add(c0, al0);
        ar0 = S::f32s::from_slice(simd, &rc[..w]).mul_add(c0, ar0);
        al1 = S::f32s::from_slice(simd, &lc[w..]).mul_add(c1, al1);
        ar1 = S::f32s::from_slice(simd, &rc[w..]).mul_add(c1, ar1);
    }

    let xl1 = xl2.remainder().chunks_exact(w);
    let xr1 = xr2.remainder().chunks_exact(w);
    let h1 = h2.remainder().chunks_exact(w);
    for ((lc, rc), hc) in xl1.zip(xr1).zip(h1) {
        let c = S::f32s::from_slice(simd, hc);
        al0 = S::f32s::from_slice(simd, lc).mul_add(c, al0);
        ar0 = S::f32s::from_slice(simd, rc).mul_add(c, ar0);
    }

    ((al0 + al1).reduce_sum(), (ar0 + ar1).reduce_sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_levels() -> Vec<Level> {
        let mut levels = vec![detect_level()];
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            let d = detect_level();
            if let Some(avx2) = d.as_avx2() {
                levels.push(Level::Avx2(avx2));
            }
            if let Some(sse4_2) = d.as_sse4_2() {
                levels.push(Level::Sse4_2(sse4_2));
            }
            if let Some(sse2) = d.as_sse2() {
                levels.push(Level::Sse2(sse2));
            }
        }
        levels.push(Level::baseline());
        levels
    }

    #[test]
    fn pcm_conversions_match_scalar_across_levels() {
        let s16_vals: Vec<i16> = (-1_000..=1_000)
            .map(|i| (i * 31).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16)
            .chain([i16::MIN, i16::MAX, 0, -1, 1])
            .collect();
        let mut s16_bytes = Vec::with_capacity(s16_vals.len() * 2 + 1);
        for &s in &s16_vals {
            s16_bytes.extend_from_slice(&s.to_le_bytes());
        }
        s16_bytes.push(0xFF); // Trailing odd byte must be ignored safely.

        let expected_f32: Vec<f32> = s16_vals.iter().map(|&s| f32::from(s) / 32_768.0).collect();
        for level in test_levels() {
            let mut got = Vec::new();
            pcm_s16le_to_f32_into(level, &s16_bytes, &mut got);
            assert_eq!(got, expected_f32, "pcm_s16le_to_f32 mismatch on {level:?}");
        }

        let mut f32_vals: Vec<f32> = (-200..=200).map(|i| (i as f32) / 100.0).collect();
        f32_vals.extend_from_slice(&[f32::INFINITY, f32::NEG_INFINITY, f32::NAN, -0.0, 0.0]);
        let expected_s16: Vec<u8> = f32_vals
            .iter()
            .flat_map(|&s| ((s.clamp(-1.0, 1.0) * 32_767.0).round() as i16).to_le_bytes())
            .collect();
        for level in test_levels() {
            let got = f32_to_pcm_s16le_vec(level, &f32_vals);
            assert_eq!(got, expected_s16, "f32_to_pcm_s16le mismatch on {level:?}");
        }
    }

    #[test]
    fn channel_mixing_matches_scalar_across_levels() {
        let stereo: Vec<f32> = (0..103).map(|i| ((i as f32) - 50.0) * 0.01).collect();
        let expected_mono: Vec<f32> = stereo
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&[l, r]| 0.5 * (l + r))
            .collect();
        let mono: Vec<f32> = (0..53).map(|i| (i as f32).mul_add(0.02, -0.5)).collect();
        let expected_stereo: Vec<f32> = mono.iter().flat_map(|&s| [s, s]).collect();

        for level in test_levels() {
            let mut got_m = Vec::new();
            mix_channels_into(level, &stereo, 2, 1, &mut got_m);
            assert_eq!(got_m, expected_mono, "2->1 mix mismatch on {level:?}");

            let mut got_s = Vec::new();
            mix_channels_into(level, &mono, 1, 2, &mut got_s);
            assert_eq!(got_s, expected_stereo, "1->2 mix mismatch on {level:?}");
        }
    }
}
