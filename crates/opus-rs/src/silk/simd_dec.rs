//! Bit-exact SILK decoder SIMD kernels built on `fearless_simd` without `unsafe`.

use crate::silk::macros::*;
#[cfg(target_arch = "x86")]
use core::arch::x86::__m256i;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::__m256i;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use fearless_simd::{Avx2, f32x8, i16x8, i16x16, i32x4, i32x8, prelude::*};
#[cfg(target_arch = "aarch64")]
use fearless_simd::{Neon, f32x4, i16x8, prelude::*};

const SILK_UP2_HQ_0: [i16; 3] = [1746, 14986, (39083 - 65536) as i16];
const SILK_UP2_HQ_1: [i16; 3] = [6854, 25769, (55542 - 65536) as i16];

/// Full 8-tap phase FIR table built from symmetric `SILK_RESAMPLER_FRAC_FIR_12`.
pub const FRAC_FIR_12_FULL: [[i16; 8]; 12] = [
    [189, -600, 617, 30567, 2996, -1375, 425, -46],
    [117, -159, -1070, 29704, 5784, -2143, 611, -71],
    [52, 221, -2392, 28276, 8798, -2865, 773, -91],
    [-4, 529, -3350, 26341, 11950, -3487, 896, -103],
    [-48, 758, -3956, 23973, 15143, -3957, 967, -107],
    [-80, 905, -4235, 21254, 18278, -4222, 972, -99],
    [-99, 972, -4222, 18278, 21254, -4235, 905, -80],
    [-107, 967, -3957, 15143, 23973, -3956, 758, -48],
    [-103, 896, -3487, 11950, 26341, -3350, 529, -4],
    [-91, 773, -2865, 8798, 28276, -2392, 221, 52],
    [-71, 611, -2143, 5784, 29704, -1070, -159, 117],
    [-46, 425, -1375, 2996, 30567, 617, -600, 189],
];

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    /// Runs both 3-stage all-pass branches of `silk_resampler_private_up2_hq` in parallel.
    fn up2_hq_avx2(_avx2: Avx2, s: &mut [i32], out: &mut [i16], input: &[i16], len: usize) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        // Lanes 0 and 2 hold even and odd branch states so _mm_mul_epi32 runs both in parallel.
        let mut s0 = _mm_setr_epi32(s[0], 0, s[3], 0);
        let mut s1 = _mm_setr_epi32(s[1], 0, s[4], 0);
        let mut s2 = _mm_setr_epi32(s[2], 0, s[5], 0);
        let c0 = _mm_setr_epi32(SILK_UP2_HQ_0[0] as i32, 0, SILK_UP2_HQ_1[0] as i32, 0);
        let c1 = _mm_setr_epi32(SILK_UP2_HQ_0[1] as i32, 0, SILK_UP2_HQ_1[1] as i32, 0);
        let c2 = _mm_setr_epi32(SILK_UP2_HQ_0[2] as i32, 0, SILK_UP2_HQ_1[2] as i32, 0);
        let one = _mm_set1_epi32(1);

        for (&inp, dst) in input[..len]
            .iter()
            .zip(out[..2 * len].as_chunks_mut::<2>().0)
        {
            let in32 = _mm_set1_epi32((inp as i32) << 10);

            let y0 = _mm_sub_epi32(in32, s0);
            let x0 = _mm_srli_epi64::<16>(_mm_mul_epi32(y0, c0));
            let o1 = _mm_add_epi32(s0, x0);
            s0 = _mm_add_epi32(in32, x0);

            let y1 = _mm_sub_epi32(o1, s1);
            let x1 = _mm_srli_epi64::<16>(_mm_mul_epi32(y1, c1));
            let o2 = _mm_add_epi32(s1, x1);
            s1 = _mm_add_epi32(o1, x1);

            let y2 = _mm_sub_epi32(o2, s2);
            let x2 = _mm_add_epi32(y2, _mm_srli_epi64::<16>(_mm_mul_epi32(y2, c2)));
            let o3 = _mm_add_epi32(s2, x2);
            s2 = _mm_add_epi32(o2, x2);

            let r = _mm_add_epi32(
                _mm_srai_epi32::<10>(o3),
                _mm_and_si128(_mm_srai_epi32::<9>(o3), one),
            );
            let p = _mm_packs_epi32(r, r);
            dst[0] = _mm_extract_epi16::<0>(p) as i16;
            dst[1] = _mm_extract_epi16::<2>(p) as i16;
        }
        s[0] = _mm_cvtsi128_si32(s0);
        s[3] = _mm_extract_epi32::<2>(s0);
        s[1] = _mm_cvtsi128_si32(s1);
        s[4] = _mm_extract_epi32::<2>(s1);
        s[2] = _mm_cvtsi128_si32(s2);
        s[5] = _mm_extract_epi32::<2>(s2);
    }
);

/// Runs `silk_resampler_private_up2_hq` using register-cached or SIMD dual-branch all-pass filters.
pub fn up2_hq_fast(s: &mut [i32], out: &mut [i16], input: &[i16], len: usize) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        up2_hq_avx2(avx2, s, out, input, len);
        return;
    }
    let (mut s0, mut s1, mut s2) = (s[0], s[1], s[2]);
    let (mut s3, mut s4, mut s5) = (s[3], s[4], s[5]);
    for (&inp, dst) in input[..len]
        .iter()
        .zip(out[..2 * len].as_chunks_mut::<2>().0)
    {
        let in32 = (inp as i32) << 10;

        let y = in32 - s0;
        let x = silk_smulwb(y, SILK_UP2_HQ_0[0] as i32);
        let o1 = s0 + x;
        s0 = in32 + x;
        let y = o1 - s1;
        let x = silk_smulwb(y, SILK_UP2_HQ_0[1] as i32);
        let o2 = s1 + x;
        s1 = o1 + x;
        let y = o2 - s2;
        let x = silk_smlawb(y, y, SILK_UP2_HQ_0[2] as i32);
        let o3 = s2 + x;
        s2 = o2 + x;
        dst[0] = silk_sat16(silk_rshift_round(o3, 10)) as i16;

        let y = in32 - s3;
        let x = silk_smulwb(y, SILK_UP2_HQ_1[0] as i32);
        let o1 = s3 + x;
        s3 = in32 + x;
        let y = o1 - s4;
        let x = silk_smulwb(y, SILK_UP2_HQ_1[1] as i32);
        let o2 = s4 + x;
        s4 = o1 + x;
        let y = o2 - s5;
        let x = silk_smlawb(y, y, SILK_UP2_HQ_1[2] as i32);
        let o3 = s5 + x;
        s5 = o2 + x;
        dst[1] = silk_sat16(silk_rshift_round(o3, 10)) as i16;
    }
    s[0] = s0;
    s[1] = s1;
    s[2] = s2;
    s[3] = s3;
    s[4] = s4;
    s[5] = s5;
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn iir_fir_interp_avx2(
        avx2: Avx2,
        buf: &[i16],
        out: &mut [i16],
        max_index_q16: i32,
        inv_ratio_q16: i32,
    ) -> usize {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let max_at = buf.len() - 8;
        let one = _mm_set1_epi32(1);
        let mut index_q16 = 0i32;
        let mut n_out = 0usize;
        let step4 = inv_ratio_q16.saturating_mul(4);

        while index_q16 <= max_index_q16.saturating_sub(step4) && n_out + 4 <= out.len() {
            let i0 = index_q16;
            let i1 = i0 + inv_ratio_q16;
            let i2 = i1 + inv_ratio_q16;
            let i3 = i2 + inv_ratio_q16;
            index_q16 = i3 + inv_ratio_q16;

            let a0 = ((i0 >> 16) as usize).min(max_at);
            let a1 = ((i1 >> 16) as usize).min(max_at);
            let a2 = ((i2 >> 16) as usize).min(max_at);
            let a3 = ((i3 >> 16) as usize).min(max_at);

            let t0 = silk_smulwb(i0 & 0xFFFF, 12) as usize;
            let t1 = silk_smulwb(i1 & 0xFFFF, 12) as usize;
            let t2 = silk_smulwb(i2 & 0xFFFF, 12) as usize;
            let t3 = silk_smulwb(i3 & 0xFFFF, 12) as usize;

            let x0: __m128i = i16x8::from_slice(avx2, &buf[a0..a0 + 8]).into();
            let x1: __m128i = i16x8::from_slice(avx2, &buf[a1..a1 + 8]).into();
            let x2: __m128i = i16x8::from_slice(avx2, &buf[a2..a2 + 8]).into();
            let x3: __m128i = i16x8::from_slice(avx2, &buf[a3..a3 + 8]).into();

            let c0: __m128i = i16x8::from_slice(avx2, &FRAC_FIR_12_FULL[t0]).into();
            let c1: __m128i = i16x8::from_slice(avx2, &FRAC_FIR_12_FULL[t1]).into();
            let c2: __m128i = i16x8::from_slice(avx2, &FRAC_FIR_12_FULL[t2]).into();
            let c3: __m128i = i16x8::from_slice(avx2, &FRAC_FIR_12_FULL[t3]).into();

            let p01 = _mm256_madd_epi16(_mm256_set_m128i(x1, x0), _mm256_set_m128i(c1, c0));
            let p23 = _mm256_madd_epi16(_mm256_set_m128i(x3, x2), _mm256_set_m128i(c3, c2));
            let h1 = _mm256_hadd_epi32(p01, p23);
            let h2 = _mm256_hadd_epi32(h1, h1);
            // Low lane holds [sum0, sum2, ..]; high lane holds [sum1, sum3, ..].
            let lo = _mm256_castsi256_si128(h2);
            let hi = _mm256_extracti128_si256::<1>(h2);
            let sums = _mm_unpacklo_epi32(lo, hi);

            let rounded = _mm_add_epi32(
                _mm_srai_epi32::<15>(sums),
                _mm_and_si128(_mm_srai_epi32::<14>(sums), one),
            );
            let sat = _mm_packs_epi32(rounded, rounded);
            let packed: i16x8<Avx2> = sat.simd_into(avx2);
            let arr = packed.to_array();
            out[n_out..n_out + 4].copy_from_slice(&arr[..4]);
            n_out += 4;
        }
        while index_q16 < max_index_q16 {
            let t = silk_smulwb(index_q16 & 0xFFFF, 12) as usize;
            let at = ((index_q16 >> 16) as usize).min(max_at);
            let x: __m128i = i16x8::from_slice(avx2, &buf[at..at + 8]).into();
            let c: __m128i = i16x8::from_slice(avx2, &FRAC_FIR_12_FULL[t]).into();
            let p = _mm_madd_epi16(x, c);
            let s1 = _mm_add_epi32(p, _mm_shuffle_epi32::<0x4E>(p));
            let s2 = _mm_add_epi32(s1, _mm_shuffle_epi32::<0xB1>(s1));
            let res_q15 = _mm_cvtsi128_si32(s2);
            if let Some(o) = out.get_mut(n_out) {
                *o = silk_sat16(silk_rshift_round(res_q15, 15)) as i16;
                n_out += 1;
            }
            index_q16 += inv_ratio_q16;
        }
        n_out
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn iir_fir_interp_sse2(
        sse2: Sse2,
        buf: &[i16],
        out: &mut [i16],
        max_index_q16: i32,
        inv_ratio_q16: i32,
    ) -> usize {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let max_at = buf.len() - 8;
        let mut index_q16 = 0i32;
        let mut n_out = 0usize;
        while index_q16 < max_index_q16 {
            let t = silk_smulwb(index_q16 & 0xFFFF, 12) as usize;
            let at = ((index_q16 >> 16) as usize).min(max_at);
            let x: __m128i = i16x8::from_slice(sse2, &buf[at..at + 8]).into();
            let c: __m128i = i16x8::from_slice(sse2, &FRAC_FIR_12_FULL[t]).into();
            let p = _mm_madd_epi16(x, c);
            let s1 = _mm_add_epi32(p, _mm_shuffle_epi32::<0x4E>(p));
            let s2 = _mm_add_epi32(s1, _mm_shuffle_epi32::<0xB1>(s1));
            let res_q15 = _mm_cvtsi128_si32(s2);
            if let Some(o) = out.get_mut(n_out) {
                *o = silk_sat16(silk_rshift_round(res_q15, 15)) as i16;
                n_out += 1;
            }
            index_q16 += inv_ratio_q16;
        }
        n_out
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn iir_fir_interp_neon(
        neon: Neon,
        buf: &[i16],
        out: &mut [i16],
        max_index_q16: i32,
        inv_ratio_q16: i32,
    ) -> usize {
        use core::arch::aarch64::*;
        let max_at = buf.len() - 8;
        let mut index_q16 = 0i32;
        let mut n_out = 0usize;
        while index_q16 < max_index_q16 {
            let t = silk_smulwb(index_q16 & 0xFFFF, 12) as usize;
            let at = ((index_q16 >> 16) as usize).min(max_at);
            let x: int16x8_t = i16x8::from_slice(neon, &buf[at..at + 8]).into();
            let c: int16x8_t = i16x8::from_slice(neon, &FRAC_FIR_12_FULL[t]).into();
            let lo = vmull_s16(vget_low_s16(x), vget_low_s16(c));
            let sum = vmlal_high_s16(lo, x, c);
            let res_q15 = vaddvq_s32(sum);
            if let Some(o) = out.get_mut(n_out) {
                *o = silk_sat16(silk_rshift_round(res_q15, 15)) as i16;
                n_out += 1;
            }
            index_q16 += inv_ratio_q16;
        }
        n_out
    }
);

/// Computes the 8-tap fractional FIR interpolation of `silk_resampler_private_IIR_FIR`.
pub fn iir_fir_interp_simd(
    buf: &[i16],
    out: &mut [i16],
    max_index_q16: i32,
    inv_ratio_q16: i32,
) -> usize {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            return iir_fir_interp_avx2(avx2, buf, out, max_index_q16, inv_ratio_q16);
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            return iir_fir_interp_sse2(sse2, buf, out, max_index_q16, inv_ratio_q16);
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        return iir_fir_interp_neon(neon, buf, out, max_index_q16, inv_ratio_q16);
    }
    let max_at = buf.len() - 8;
    let mut index_q16 = 0i32;
    let mut n_out = 0usize;
    while index_q16 < max_index_q16 {
        let t = silk_smulwb(index_q16 & 0xFFFF, 12) as usize;
        let taps = &FRAC_FIR_12_FULL[t];
        let at = ((index_q16 >> 16) as usize).min(max_at);
        let x: &[i16; 8] = buf[at..at + 8].try_into().unwrap();
        let mut res_q15 = silk_smulbb(x[0] as i32, taps[0] as i32);
        for k in 1..8 {
            res_q15 = silk_smlabb(res_q15, x[k] as i32, taps[k] as i32);
        }
        if let Some(o) = out.get_mut(n_out) {
            *o = silk_sat16(silk_rshift_round(res_q15, 15)) as i16;
            n_out += 1;
        }
        index_q16 += inv_ratio_q16;
    }
    n_out
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn smulwb8_sum(avx2: Avx2, x: __m256i, c_even: __m256i, c_odd: __m256i) -> __m256i {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let _ = avx2;
        let pe = _mm256_srli_epi64::<16>(_mm256_mul_epi32(x, c_even));
        let po = _mm256_srli_epi64::<16>(_mm256_mul_epi32(_mm256_srli_epi64::<32>(x), c_odd));
        _mm256_add_epi32(pe, po)
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn hsum_even4_i32(_avx2: Avx2, v: __m256i) -> i32 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let lo = _mm256_castsi256_si128(v);
        let hi = _mm256_extracti128_si256::<1>(v);
        let s = _mm_add_epi32(lo, hi);
        let s2 = _mm_add_epi32(s, _mm_shuffle_epi32::<0x0E>(s));
        _mm_cvtsi128_si32(s2)
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn down_fir_sym36_avx2(avx2: Avx2, buf: &[i32], fir_coefs: &[i16], p: usize) -> i32 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let rev = _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0);
        let a0: __m256i = i32x8::from_slice(avx2, &buf[p..p + 8]).into();
        let b0: __m256i = i32x8::from_slice(avx2, &buf[p + 28..p + 36]).into();
        let sym0 = _mm256_add_epi32(a0, _mm256_permutevar8x32_epi32(b0, rev));
        let ce0 = _mm256_setr_epi32(
            fir_coefs[0] as i32,
            0,
            fir_coefs[2] as i32,
            0,
            fir_coefs[4] as i32,
            0,
            fir_coefs[6] as i32,
            0,
        );
        let co0 = _mm256_setr_epi32(
            fir_coefs[1] as i32,
            0,
            fir_coefs[3] as i32,
            0,
            fir_coefs[5] as i32,
            0,
            fir_coefs[7] as i32,
            0,
        );
        let a1: __m256i = i32x8::from_slice(avx2, &buf[p + 8..p + 16]).into();
        let b1: __m256i = i32x8::from_slice(avx2, &buf[p + 20..p + 28]).into();
        let sym1 = _mm256_add_epi32(a1, _mm256_permutevar8x32_epi32(b1, rev));
        let ce1 = _mm256_setr_epi32(
            fir_coefs[8] as i32,
            0,
            fir_coefs[10] as i32,
            0,
            fir_coefs[12] as i32,
            0,
            fir_coefs[14] as i32,
            0,
        );
        let co1 = _mm256_setr_epi32(
            fir_coefs[9] as i32,
            0,
            fir_coefs[11] as i32,
            0,
            fir_coefs[13] as i32,
            0,
            fir_coefs[15] as i32,
            0,
        );
        let acc = _mm256_add_epi32(
            smulwb8_sum(avx2, sym0, ce0, co0),
            smulwb8_sum(avx2, sym1, ce1, co1),
        );
        let mut r = hsum_even4_i32(avx2, acc);
        r = silk_smlawb(
            r,
            buf[p + 16].wrapping_add(buf[p + 19]),
            fir_coefs[16] as i32,
        );
        silk_smlawb(
            r,
            buf[p + 17].wrapping_add(buf[p + 18]),
            fir_coefs[17] as i32,
        )
    }
);

/// Computes a 36-tap symmetric SILK down-FIR dot product (`18` symmetric pairs).
#[inline(always)]
pub fn down_fir_sym36_simd(buf: &[i32], fir_coefs: &[i16], p: usize) -> i32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return down_fir_sym36_avx2(avx2, buf, fir_coefs, p);
    }
    let mut r = 0i32;
    for k in 0..18 {
        r = silk_smlawb(
            r,
            buf[p + k].wrapping_add(buf[p + 35 - k]),
            fir_coefs[k] as i32,
        );
    }
    r
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn lpc_analysis_16_avx2(avx2: Avx2, out: &mut [i16], input: &[i16], b: &[i16], len: usize) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let rb: [i16; 16] = core::array::from_fn(|j| b[15 - j]);
        let vb: __m256i = i16x16::from_slice(avx2, &rb).into();
        let mut ix = 16usize;
        while ix + 1 < len {
            let h0: __m256i = i16x16::from_slice(avx2, &input[ix - 16..ix]).into();
            let h1: __m256i = i16x16::from_slice(avx2, &input[ix - 15..ix + 1]).into();
            let p0 = _mm256_madd_epi16(h0, vb);
            let p1 = _mm256_madd_epi16(h1, vb);
            let s0 = _mm_add_epi32(
                _mm256_castsi256_si128(p0),
                _mm256_extracti128_si256::<1>(p0),
            );
            let s1 = _mm_add_epi32(
                _mm256_castsi256_si128(p1),
                _mm256_extracti128_si256::<1>(p1),
            );
            let h = _mm_hadd_epi32(s0, s1);
            let hh = _mm_hadd_epi32(h, h);
            let d0 = _mm_cvtsi128_si32(hh);
            let d1 = _mm_extract_epi32::<1>(hh);
            let r0 = ((input[ix] as i32) << 12).wrapping_sub(d0);
            let r1 = ((input[ix + 1] as i32) << 12).wrapping_sub(d1);
            out[ix] = silk_sat16(silk_rshift_round(r0, 12)) as i16;
            out[ix + 1] = silk_sat16(silk_rshift_round(r1, 12)) as i16;
            ix += 2;
        }
        if ix < len {
            let h0: __m256i = i16x16::from_slice(avx2, &input[ix - 16..ix]).into();
            let p0 = _mm256_madd_epi16(h0, vb);
            let s0 = _mm_add_epi32(
                _mm256_castsi256_si128(p0),
                _mm256_extracti128_si256::<1>(p0),
            );
            let t1 = _mm_add_epi32(s0, _mm_shuffle_epi32::<0x4E>(s0));
            let d0 = _mm_cvtsi128_si32(_mm_add_epi32(t1, _mm_shuffle_epi32::<0xB1>(t1)));
            let r0 = ((input[ix] as i32) << 12).wrapping_sub(d0);
            out[ix] = silk_sat16(silk_rshift_round(r0, 12)) as i16;
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn lpc_analysis_10_avx2(avx2: Avx2, out: &mut [i16], input: &[i16], b: &[i16], len: usize) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let rb8: [i16; 8] = core::array::from_fn(|j| b[9 - j]);
        let vb8: __m128i = i16x8::from_slice(avx2, &rb8).into();
        let (b1, b0) = (b[1] as i32, b[0] as i32);
        for ix in 10..len {
            let h: __m128i = i16x8::from_slice(avx2, &input[ix - 10..ix - 2]).into();
            let p = _mm_madd_epi16(h, vb8);
            let s1 = _mm_add_epi32(p, _mm_shuffle_epi32::<0x4E>(p));
            let s2 = _mm_add_epi32(s1, _mm_shuffle_epi32::<0xB1>(s1));
            let dot = _mm_cvtsi128_si32(s2)
                .wrapping_add(input[ix - 2] as i32 * b1)
                .wrapping_add(input[ix - 1] as i32 * b0);
            let r = ((input[ix] as i32) << 12).wrapping_sub(dot);
            out[ix] = silk_sat16(silk_rshift_round(r, 12)) as i16;
        }
    }
);

/// Computes SILK LPC analysis filter (`d == 10` or `d == 16`) with exact integer SIMD.
pub fn lpc_analysis_filter_simd(
    out: &mut [i16],
    input: &[i16],
    b: &[i16],
    len: usize,
    d: usize,
) -> bool {
    if len <= d || !b[..d].iter().all(|&c| c != i16::MIN) {
        return false;
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        out[..d].fill(0);
        if d == 16 {
            lpc_analysis_16_avx2(avx2, out, input, b, len);
            return true;
        }
        if d == 10 {
            lpc_analysis_10_avx2(avx2, out, input, b, len);
            return true;
        }
    }
    let _ = (out, input, b, len, d);
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_ltp_i16_avx2(avx2: Avx2, dst: &mut [i32], src: &[i16], inv_gain_q31: i32) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let n = dst.len().min(src.len());
        let g = _mm256_set1_epi32(inv_gain_q31);
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let x16: __m128i = i16x8::from_slice(avx2, &src[i..i + 8]).into();
            let x32 = _mm256_cvtepi16_epi32(x16);
            let pe = _mm256_srli_epi64::<16>(_mm256_mul_epi32(g, x32));
            let po = _mm256_srli_epi64::<16>(_mm256_mul_epi32(g, _mm256_srli_epi64::<32>(x32)));
            let merged = _mm256_blend_epi32::<0xAA>(pe, _mm256_slli_epi64::<32>(po));
            let out: i32x8<Avx2> = merged.simd_into(avx2);
            out.store_slice(&mut dst[i..i + 8]);
        }
        for i in v_end..n {
            dst[i] = silk_smulwb(inv_gain_q31, src[i] as i32);
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_ltp_i32_avx2(avx2: Avx2, dst: &mut [i32], gain_adj_q16: i32) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let n = dst.len();
        let g = _mm256_set1_epi32(gain_adj_q16);
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let x32: __m256i = i32x8::from_slice(avx2, &dst[i..i + 8]).into();
            let pe = _mm256_srli_epi64::<16>(_mm256_mul_epi32(g, x32));
            let po = _mm256_srli_epi64::<16>(_mm256_mul_epi32(g, _mm256_srli_epi64::<32>(x32)));
            let merged = _mm256_blend_epi32::<0xAA>(pe, _mm256_slli_epi64::<32>(po));
            let out: i32x8<Avx2> = merged.simd_into(avx2);
            out.store_slice(&mut dst[i..i + 8]);
        }
        for v in &mut dst[v_end..n] {
            *v = silk_smulww(gain_adj_q16, *v);
        }
    }
);

/// Computes `dst[i] = silk_smulwb(inv_gain_q31, src[i] as i32)` for contiguous LTP buffers.
pub fn scale_ltp_i16_simd(dst: &mut [i32], src: &[i16], inv_gain_q31: i32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        scale_ltp_i16_avx2(avx2, dst, src, inv_gain_q31);
        return;
    }
    for (d, &s) in dst.iter_mut().zip(src) {
        *d = silk_smulwb(inv_gain_q31, s as i32);
    }
}

/// Computes `dst[i] = silk_smulww(gain_adj_q16, dst[i])` in place.
pub fn scale_ltp_i32_simd(dst: &mut [i32], gain_adj_q16: i32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        scale_ltp_i32_avx2(avx2, dst, gain_adj_q16);
        return;
    }
    for v in dst {
        *v = silk_smulww(gain_adj_q16, *v);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn lpc_synth_4x_avx2<const ORDER: usize, const INPLACE: bool>(
        avx2: Avx2,
        s: &mut [i32],
        res: &[i32],
        a_q12: &[i16],
        len: usize,
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let (a0, a1, a2) = (a_q12[0] as i32, a_q12[1] as i32, a_q12[2] as i32);
        let mut av = [_mm256_setzero_si256(); 16];
        for j in 3..ORDER {
            av[j] = _mm256_set1_epi64x(a_q12[j] as i64);
        }
        let bias = _mm256_set1_epi64x((ORDER as i64) >> 1);
        let groups = len & !3;
        for i in (0..groups).step_by(4) {
            let mut acc = bias;
            // Taps j = ORDER-1 down to 3 read history strictly before s[16 + i], avoiding store-forwarding stalls.
            for j in (3..ORDER).rev() {
                let base = i + 15 - j;
                let h4: __m128i = i32x4::from_slice(avx2, &s[base..base + 4]).into();
                let prod =
                    _mm256_srli_epi64::<16>(_mm256_mul_epi32(_mm256_cvtepi32_epi64(h4), av[j]));
                acc = _mm256_add_epi32(acc, prod);
            }
            let lo = _mm256_castsi256_si128(acc);
            let hi = _mm256_extracti128_si256::<1>(acc);
            let mut p0 = _mm_cvtsi128_si32(lo);
            let mut p1 = _mm_extract_epi32::<2>(lo);
            let mut p2 = _mm_cvtsi128_si32(hi);
            let mut p3 = _mm_extract_epi32::<2>(hi);

            let (hm3, hm2, hm1) = (s[i + 13], s[i + 14], s[i + 15]);
            p0 = silk_smlawb(silk_smlawb(silk_smlawb(p0, hm3, a2), hm2, a1), hm1, a0);
            let y0 = silk_add_sat32(
                if INPLACE { s[16 + i] } else { res[i] },
                silk_lshift_sat32(p0, 4),
            );
            p1 = silk_smlawb(silk_smlawb(silk_smlawb(p1, hm2, a2), hm1, a1), y0, a0);
            let y1 = silk_add_sat32(
                if INPLACE { s[17 + i] } else { res[i + 1] },
                silk_lshift_sat32(p1, 4),
            );
            p2 = silk_smlawb(silk_smlawb(silk_smlawb(p2, hm1, a2), y0, a1), y1, a0);
            let y2 = silk_add_sat32(
                if INPLACE { s[18 + i] } else { res[i + 2] },
                silk_lshift_sat32(p2, 4),
            );
            p3 = silk_smlawb(silk_smlawb(silk_smlawb(p3, y0, a2), y1, a1), y2, a0);
            let y3 = silk_add_sat32(
                if INPLACE { s[19 + i] } else { res[i + 3] },
                silk_lshift_sat32(p3, 4),
            );
            // Store all 4 outputs together so the next group's 128-bit load forwards cleanly.
            i32x4::simd_from(avx2, [y0, y1, y2, y3]).store_slice(&mut s[16 + i..20 + i]);
        }
        for i in groups..len {
            let mut pred = (ORDER as i32) >> 1;
            for j in 0..ORDER {
                pred = silk_smlawb(pred, s[15 + i - j], a_q12[j] as i32);
            }
            let r = if INPLACE { s[16 + i] } else { res[i] };
            s[16 + i] = silk_add_sat32(r, silk_lshift_sat32(pred, 4));
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn scale_q14_to_i16_avx2<const ADD_SAT: bool>(
        avx2: Avx2,
        s_q14: &[i32],
        gain_q10: i32,
        xq: &mut [i16],
        len: usize,
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let gv = _mm256_set1_epi32(gain_q10);
        let one = _mm256_set1_epi32(1);
        let v_end = len & !7;
        for i in (0..v_end).step_by(8) {
            let x32: __m256i = i32x8::from_slice(avx2, &s_q14[i..i + 8]).into();
            let pe = _mm256_srli_epi64::<16>(_mm256_mul_epi32(x32, gv));
            let po = _mm256_srli_epi64::<16>(_mm256_mul_epi32(_mm256_srli_epi64::<32>(x32), gv));
            let prod = _mm256_blend_epi32::<0xAA>(pe, _mm256_slli_epi64::<32>(po));
            let rounded = _mm256_add_epi32(
                _mm256_srai_epi32::<8>(prod),
                _mm256_and_si256(_mm256_srai_epi32::<7>(prod), one),
            );
            let lo = _mm256_castsi256_si128(rounded);
            let hi = _mm256_extracti128_si256::<1>(rounded);
            let mut packed = _mm_packs_epi32(lo, hi);
            if ADD_SAT {
                let prev: __m128i = i16x8::from_slice(avx2, &xq[i..i + 8]).into();
                packed = _mm_adds_epi16(prev, packed);
            }
            let out: i16x8<Avx2> = packed.simd_into(avx2);
            out.store_slice(&mut xq[i..i + 8]);
        }
        for i in v_end..len {
            let v = silk_sat16(silk_rshift_round(silk_smulww(s_q14[i], gain_q10), 8)) as i16;
            xq[i] = if ADD_SAT { silk_add_sat16(xq[i], v) } else { v };
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn lpc_synth_subfr_16_avx2(
        avx2: Avx2,
        s_lpc_q14: &mut [i32],
        res_q14: &[i32],
        a_q12: &[i16],
        gain_q10: i32,
        xq: &mut [i16],
        subfr_len: usize,
    ) {
        lpc_synth_4x_avx2::<16, false>(avx2, s_lpc_q14, res_q14, a_q12, subfr_len);
        scale_q14_to_i16_avx2::<false>(avx2, &s_lpc_q14[16..], gain_q10, xq, subfr_len);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn lpc_synth_subfr_10_avx2(
        avx2: Avx2,
        s_lpc_q14: &mut [i32],
        res_q14: &[i32],
        a_q12: &[i16],
        gain_q10: i32,
        xq: &mut [i16],
        subfr_len: usize,
    ) {
        lpc_synth_4x_avx2::<10, false>(avx2, s_lpc_q14, res_q14, a_q12, subfr_len);
        scale_q14_to_i16_avx2::<false>(avx2, &s_lpc_q14[16..], gain_q10, xq, subfr_len);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn lpc_synth_inplace_avx2<const ORDER: usize, const ADD_SAT: bool>(
        avx2: Avx2,
        s_lpc_q14: &mut [i32],
        a_q12: &[i16],
        gain_q10: i32,
        frame: &mut [i16],
        len: usize,
    ) {
        lpc_synth_4x_avx2::<ORDER, true>(avx2, s_lpc_q14, &[], a_q12, len);
        scale_q14_to_i16_avx2::<ADD_SAT>(avx2, &s_lpc_q14[16..], gain_q10, frame, len);
    }
);

/// Synthesizes in-place SILK PLC or CNG LPC state and writes or saturating-adds `i16` output.
pub fn lpc_synth_inplace_simd(
    s_lpc_q14: &mut [i32],
    a_q12: &[i16],
    order: usize,
    gain_q10: i32,
    frame: &mut [i16],
    len: usize,
    add_sat: bool,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        match (order, add_sat) {
            (16, false) => {
                lpc_synth_inplace_avx2::<16, false>(avx2, s_lpc_q14, a_q12, gain_q10, frame, len);
                return true;
            }
            (10, false) => {
                lpc_synth_inplace_avx2::<10, false>(avx2, s_lpc_q14, a_q12, gain_q10, frame, len);
                return true;
            }
            (16, true) => {
                lpc_synth_inplace_avx2::<16, true>(avx2, s_lpc_q14, a_q12, gain_q10, frame, len);
                return true;
            }
            (10, true) => {
                lpc_synth_inplace_avx2::<10, true>(avx2, s_lpc_q14, a_q12, gain_q10, frame, len);
                return true;
            }
            _ => {}
        }
    }
    let _ = (s_lpc_q14, a_q12, order, gain_q10, frame, len, add_sat);
    false
}

/// Synthesizes one SILK subframe (`order == 10` or `order == 16`) and scales to `i16`.
pub fn lpc_synth_subfr_simd(
    s_lpc_q14: &mut [i32],
    res_q14: &[i32],
    a_q12: &[i16],
    order: usize,
    gain_q10: i32,
    xq: &mut [i16],
    subfr_len: usize,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        if order == 16 {
            lpc_synth_subfr_16_avx2(avx2, s_lpc_q14, res_q14, a_q12, gain_q10, xq, subfr_len);
            return true;
        }
        if order == 10 {
            lpc_synth_subfr_10_avx2(avx2, s_lpc_q14, res_q14, a_q12, gain_q10, xq, subfr_len);
            return true;
        }
    }
    let _ = (s_lpc_q14, res_q14, a_q12, order, gain_q10, xq, subfr_len);
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn stereo_steady_and_lr_avx2(
        avx2: Avx2,
        x1: &mut [i16],
        x2: &mut [i16],
        pred0_q13: i32,
        pred1_q13: i32,
        interp_len: usize,
        fl: usize,
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let p0 = _mm256_set1_epi32(pred0_q13 as i16 as i32);
        let p1 = _mm256_set1_epi32(pred1_q13 as i16 as i32);
        let one = _mm256_set1_epi32(1);
        let mut n = interp_len;
        while n + 8 <= fl {
            let m0 = _mm256_cvtepi16_epi32(i16x8::from_slice(avx2, &x1[n..n + 8]).into());
            let m1 = _mm256_cvtepi16_epi32(i16x8::from_slice(avx2, &x1[n + 1..n + 9]).into());
            let m2 = _mm256_cvtepi16_epi32(i16x8::from_slice(avx2, &x1[n + 2..n + 10]).into());
            let s1 = _mm256_cvtepi16_epi32(i16x8::from_slice(avx2, &x2[n + 1..n + 9]).into());

            let lp = _mm256_slli_epi32::<9>(_mm256_add_epi32(
                _mm256_add_epi32(m0, m2),
                _mm256_slli_epi32::<1>(m1),
            ));
            let lp_e = _mm256_srli_epi64::<16>(_mm256_mul_epi32(lp, p0));
            let lp_o = _mm256_srli_epi64::<16>(_mm256_mul_epi32(_mm256_srli_epi64::<32>(lp), p0));
            let term0 = _mm256_blend_epi32::<0xAA>(lp_e, _mm256_slli_epi64::<32>(lp_o));

            let m1_11 = _mm256_slli_epi32::<11>(m1);
            let m_e = _mm256_srli_epi64::<16>(_mm256_mul_epi32(m1_11, p1));
            let m_o = _mm256_srli_epi64::<16>(_mm256_mul_epi32(_mm256_srli_epi64::<32>(m1_11), p1));
            let term1 = _mm256_blend_epi32::<0xAA>(m_e, _mm256_slli_epi64::<32>(m_o));

            let sum = _mm256_add_epi32(_mm256_add_epi32(_mm256_slli_epi32::<8>(s1), term0), term1);
            let rounded = _mm256_add_epi32(
                _mm256_srai_epi32::<8>(sum),
                _mm256_and_si256(_mm256_srai_epi32::<7>(sum), one),
            );
            let lo = _mm256_castsi256_si128(rounded);
            let hi = _mm256_extracti128_si256::<1>(rounded);
            let out: i16x8<Avx2> = _mm_packs_epi32(lo, hi).simd_into(avx2);
            out.store_slice(&mut x2[n + 1..n + 9]);
            n += 8;
        }
        while n < fl {
            let sum = silk_lshift(
                silk_add_lshift32(x1[n] as i32 + x1[n + 2] as i32, x1[n + 1] as i32, 1),
                9,
            );
            let sum = silk_smlawb(silk_lshift(x2[n + 1] as i32, 8), sum, pred0_q13);
            let sum = silk_smlawb(sum, silk_lshift(x1[n + 1] as i32, 11), pred1_q13);
            x2[n + 1] = silk_sat16(silk_rshift_round(sum, 8)) as i16;
            n += 1;
        }

        // Convert Mid/Side to Left/Right with saturating 16-bit add/sub (16 samples/iter).
        let v_end = fl & !15;
        for i in (0..v_end).step_by(16) {
            let mid: __m256i = i16x16::from_slice(avx2, &x1[i + 1..i + 17]).into();
            let side: __m256i = i16x16::from_slice(avx2, &x2[i + 1..i + 17]).into();
            let left: i16x16<Avx2> = _mm256_adds_epi16(mid, side).simd_into(avx2);
            let right: i16x16<Avx2> = _mm256_subs_epi16(mid, side).simd_into(avx2);
            left.store_slice(&mut x1[i + 1..i + 17]);
            right.store_slice(&mut x2[i + 1..i + 17]);
        }
        for i in v_end..fl {
            let mid = x1[i + 1] as i32;
            let side = x2[i + 1] as i32;
            x1[i + 1] = silk_sat16(mid + side) as i16;
            x2[i + 1] = silk_sat16(mid - side) as i16;
        }
    }
);

/// Runs steady-state MS prediction and Mid/Side -> Left/Right saturating butterflies.
pub fn stereo_steady_and_lr_simd(
    x1: &mut [i16],
    x2: &mut [i16],
    pred0_q13: i32,
    pred1_q13: i32,
    interp_len: usize,
    fl: usize,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        stereo_steady_and_lr_avx2(avx2, x1, x2, pred0_q13, pred1_q13, interp_len, fl);
        return true;
    }
    let _ = (x1, x2, pred0_q13, pred1_q13, interp_len, fl);
    false
}

const I16_TO_F32_SCALE: f32 = 1.0 / 32768.0;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn i16_to_f32_avx2(avx2: Avx2, src: &[i16], dst: &mut [f32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let scale = _mm256_set1_ps(I16_TO_F32_SCALE);
        let n = src.len().min(dst.len());
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let x16: __m128i = i16x8::from_slice(avx2, &src[i..i + 8]).into();
            let vf = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(x16)), scale);
            let out: f32x8<Avx2> = vf.simd_into(avx2);
            out.store_slice(&mut dst[i..i + 8]);
        }
        for i in v_end..n {
            dst[i] = src[i] as f32 * I16_TO_F32_SCALE;
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn i16_stereo_to_f32_avx2(avx2: Avx2, left: &[i16], right: &[i16], dst: &mut [f32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let scale = _mm256_set1_ps(I16_TO_F32_SCALE);
        let n = left.len().min(right.len());
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let l16: __m128i = i16x8::from_slice(avx2, &left[i..i + 8]).into();
            let r16: __m128i = i16x8::from_slice(avx2, &right[i..i + 8]).into();
            let lf = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(l16)), scale);
            let rf = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(r16)), scale);
            let lo = _mm256_unpacklo_ps(lf, rf);
            let hi = _mm256_unpackhi_ps(lf, rf);
            let o0: f32x8<Avx2> = _mm256_permute2f128_ps::<0x20>(lo, hi).simd_into(avx2);
            let o1: f32x8<Avx2> = _mm256_permute2f128_ps::<0x31>(lo, hi).simd_into(avx2);
            o0.store_slice(&mut dst[2 * i..2 * i + 8]);
            o1.store_slice(&mut dst[2 * i + 8..2 * i + 16]);
        }
        for i in v_end..n {
            dst[2 * i] = left[i] as f32 * I16_TO_F32_SCALE;
            dst[2 * i + 1] = right[i] as f32 * I16_TO_F32_SCALE;
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn i16_mono_to_stereo_f32_avx2(avx2: Avx2, mono: &[i16], dst: &mut [f32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let scale = _mm256_set1_ps(I16_TO_F32_SCALE);
        let n = mono.len();
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let m16: __m128i = i16x8::from_slice(avx2, &mono[i..i + 8]).into();
            let mf = _mm256_mul_ps(_mm256_cvtepi32_ps(_mm256_cvtepi16_epi32(m16)), scale);
            let lo = _mm256_unpacklo_ps(mf, mf);
            let hi = _mm256_unpackhi_ps(mf, mf);
            let o0: f32x8<Avx2> = _mm256_permute2f128_ps::<0x20>(lo, hi).simd_into(avx2);
            let o1: f32x8<Avx2> = _mm256_permute2f128_ps::<0x31>(lo, hi).simd_into(avx2);
            o0.store_slice(&mut dst[2 * i..2 * i + 8]);
            o1.store_slice(&mut dst[2 * i + 8..2 * i + 16]);
        }
        for i in v_end..n {
            let v = mono[i] as f32 * I16_TO_F32_SCALE;
            dst[2 * i] = v;
            dst[2 * i + 1] = v;
        }
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn i16_to_f32_neon(neon: Neon, src: &[i16], dst: &mut [f32]) {
        use core::arch::aarch64::*;
        let scale = vdupq_n_f32(I16_TO_F32_SCALE);
        let n = src.len().min(dst.len());
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let x16: int16x8_t = i16x8::from_slice(neon, &src[i..i + 8]).into();
            let lo: f32x4<Neon> =
                vmulq_f32(vcvtq_f32_s32(vmovl_s16(vget_low_s16(x16))), scale).simd_into(neon);
            let hi: f32x4<Neon> =
                vmulq_f32(vcvtq_f32_s32(vmovl_high_s16(x16)), scale).simd_into(neon);
            lo.store_slice(&mut dst[i..i + 4]);
            hi.store_slice(&mut dst[i + 4..i + 8]);
        }
        for i in v_end..n {
            dst[i] = src[i] as f32 * I16_TO_F32_SCALE;
        }
    }
);

/// Converts contiguous `i16` PCM to `f32` scaled by `1/32768`.
pub fn i16_to_f32_simd(src: &[i16], dst: &mut [f32]) {
    let n = src.len().min(dst.len());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        i16_to_f32_avx2(avx2, &src[..n], &mut dst[..n]);
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        i16_to_f32_neon(neon, &src[..n], &mut dst[..n]);
        return;
    }
    for (o, &v) in dst[..n].iter_mut().zip(&src[..n]) {
        *o = v as f32 * I16_TO_F32_SCALE;
    }
}

/// Converts planar `left` and `right` `i16` slices into interleaved stereo `f32`.
pub fn i16_stereo_to_f32_simd(left: &[i16], right: &[i16], dst: &mut [f32]) {
    let n = left.len().min(right.len()).min(dst.len() / 2);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        i16_stereo_to_f32_avx2(avx2, &left[..n], &right[..n], &mut dst[..2 * n]);
        return;
    }
    for i in 0..n {
        dst[2 * i] = left[i] as f32 * I16_TO_F32_SCALE;
        dst[2 * i + 1] = right[i] as f32 * I16_TO_F32_SCALE;
    }
}

/// Converts mono `i16` to interleaved duplicated stereo `f32`.
pub fn i16_mono_to_stereo_f32_simd(mono: &[i16], dst: &mut [f32]) {
    let n = mono.len().min(dst.len() / 2);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        i16_mono_to_stereo_f32_avx2(avx2, &mono[..n], &mut dst[..2 * n]);
        return;
    }
    for i in 0..n {
        let v = mono[i] as f32 * I16_TO_F32_SCALE;
        dst[2 * i] = v;
        dst[2 * i + 1] = v;
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    #[test]
    fn silk_up2_hq_and_interp_match_scalar_bit_exact() {
        let mut seed = 0xCAFE_BABEu32;
        let inp: std::vec::Vec<i16> = (0..160)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 16) as i16
            })
            .collect();
        let mut s_simd = [12345i32, -67890, 54321, -11111, 22222, -33333];
        let mut s_ref = s_simd;
        let mut o_simd = vec![0i16; 320];
        let mut o_ref = vec![0i16; 320];
        up2_hq_fast(&mut s_simd, &mut o_simd, &inp, 160);
        for k in 0..160 {
            let in32 = (inp[k] as i32) << 10;
            let y = in32 - s_ref[0];
            let x = silk_smulwb(y, SILK_UP2_HQ_0[0] as i32);
            let o1 = s_ref[0] + x;
            s_ref[0] = in32 + x;
            let y = o1 - s_ref[1];
            let x = silk_smulwb(y, SILK_UP2_HQ_0[1] as i32);
            let o2 = s_ref[1] + x;
            s_ref[1] = o1 + x;
            let y = o2 - s_ref[2];
            let x = silk_smlawb(y, y, SILK_UP2_HQ_0[2] as i32);
            let o3 = s_ref[2] + x;
            s_ref[2] = o2 + x;
            o_ref[2 * k] = silk_sat16(silk_rshift_round(o3, 10)) as i16;

            let y = in32 - s_ref[3];
            let x = silk_smulwb(y, SILK_UP2_HQ_1[0] as i32);
            let o1 = s_ref[3] + x;
            s_ref[3] = in32 + x;
            let y = o1 - s_ref[4];
            let x = silk_smulwb(y, SILK_UP2_HQ_1[1] as i32);
            let o2 = s_ref[4] + x;
            s_ref[4] = o1 + x;
            let y = o2 - s_ref[5];
            let x = silk_smlawb(y, y, SILK_UP2_HQ_1[2] as i32);
            let o3 = s_ref[5] + x;
            s_ref[5] = o2 + x;
            o_ref[2 * k + 1] = silk_sat16(silk_rshift_round(o3, 10)) as i16;
        }
        assert_eq!(s_simd, s_ref);
        assert_eq!(o_simd, o_ref);

        // Verify 16k -> 48k fractional FIR bit-exactness.
        let mut inv_ratio = ((((16000i64) << 15) / 48000) << 2) as i32;
        while silk_smulww(inv_ratio, 48000) < 32000 {
            inv_ratio += 1;
        }
        let mut buf = vec![0i16; 328];
        buf[8..].copy_from_slice(&o_ref);
        let mut f_simd = vec![0i16; 480];
        let mut f_ref = vec![0i16; 480];
        let n_simd = iir_fir_interp_simd(&buf, &mut f_simd, 160 << 17, inv_ratio);
        let mut idx = 0i32;
        let mut n_ref = 0usize;
        while idx < (160 << 17) {
            let t = silk_smulwb(idx & 0xFFFF, 12) as usize;
            let at = ((idx >> 16) as usize).min(buf.len() - 8);
            let taps = &FRAC_FIR_12_FULL[t];
            let mut acc = 0i32;
            for k in 0..8 {
                acc = silk_smlabb(acc, buf[at + k] as i32, taps[k] as i32);
            }
            f_ref[n_ref] = silk_sat16(silk_rshift_round(acc, 15)) as i16;
            n_ref += 1;
            idx += inv_ratio;
        }
        assert_eq!(n_simd, n_ref);
        assert_eq!(f_simd, f_ref);
    }

    #[test]
    fn silk_lpc_synth_and_analysis_match_scalar_bit_exact() {
        let mut seed = 0x55AA_1234u32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as i32
        };
        for order in [10usize, 16usize] {
            let a_q12: [i16; 16] =
                core::array::from_fn(|i| if i < order { (next() >> 20) as i16 } else { 0 });
            let res: [i32; 80] = core::array::from_fn(|_| next() >> 10);
            let mut s_simd = [0i32; 96];
            for v in &mut s_simd[..16] {
                *v = next() >> 10;
            }
            let mut s_ref = s_simd;
            let gain_q10 = 123456;
            let mut xq_simd = [0i16; 80];
            let mut xq_ref = [0i16; 80];
            let synth_ran =
                lpc_synth_subfr_simd(&mut s_simd, &res, &a_q12, order, gain_q10, &mut xq_simd, 80);
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if crate::arch::cpu_avx2().is_some() {
                assert!(synth_ran);
            }
            if synth_ran {
                for i in 0..80 {
                    let mut pred = (order as i32) >> 1;
                    for j in 0..order {
                        pred = silk_smlawb(pred, s_ref[15 + i - j], a_q12[j] as i32);
                    }
                    s_ref[16 + i] = silk_add_sat32(res[i], silk_lshift_sat32(pred, 4));
                    xq_ref[i] =
                        silk_sat16(silk_rshift_round(silk_smulww(s_ref[16 + i], gain_q10), 8))
                            as i16;
                }
                assert_eq!(s_simd, s_ref);
                assert_eq!(xq_simd, xq_ref);
            }

            // Also verify LPC analysis filter bit-exactness.
            let inp: std::vec::Vec<i16> = (0..120).map(|_| (next() >> 16) as i16).collect();
            let mut o_simd = vec![0i16; 120];
            let mut o_ref = vec![0i16; 120];
            let analysis_ran = lpc_analysis_filter_simd(&mut o_simd, &inp, &a_q12, 120, order);
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if crate::arch::cpu_avx2().is_some() {
                assert!(analysis_ran);
            }
            if analysis_ran {
                for ix in order..120 {
                    let mut dot = 0i32;
                    for j in 0..order {
                        dot =
                            dot.wrapping_add(silk_smulbb(inp[ix - 1 - j] as i32, a_q12[j] as i32));
                    }
                    let r = ((inp[ix] as i32) << 12).wrapping_sub(dot);
                    o_ref[ix] = silk_sat16(silk_rshift_round(r, 12)) as i16;
                }
                assert_eq!(o_simd, o_ref);
            }
        }
    }

    #[test]
    fn silk_stereo_down_fir_ltp_scale_and_to_float_match_scalar() {
        let mut seed = 0xDEAD_BEEFu32;
        let mut next = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as i32
        };

        // Test stereo steady-state + MS->LR including saturation edge cases.
        let mut x1_simd: std::vec::Vec<i16> = (0..162).map(|_| (next() >> 16) as i16).collect();
        let mut x2_simd: std::vec::Vec<i16> = (0..162).map(|_| (next() >> 16) as i16).collect();
        x1_simd[10] = i16::MAX;
        x2_simd[10] = i16::MAX;
        x1_simd[11] = i16::MIN;
        x2_simd[11] = i16::MAX;
        let (mut x1_ref, mut x2_ref) = (x1_simd.clone(), x2_simd.clone());
        let (p0, p1) = (4123, -2987);
        let stereo_ran = stereo_steady_and_lr_simd(&mut x1_simd, &mut x2_simd, p0, p1, 64, 160);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if crate::arch::cpu_avx2().is_some() {
            assert!(stereo_ran);
        }
        for n in 64..160 {
            let sum = silk_lshift(
                silk_add_lshift32(
                    x1_ref[n] as i32 + x1_ref[n + 2] as i32,
                    x1_ref[n + 1] as i32,
                    1,
                ),
                9,
            );
            let sum = silk_smlawb(silk_lshift(x2_ref[n + 1] as i32, 8), sum, p0);
            let sum = silk_smlawb(sum, silk_lshift(x1_ref[n + 1] as i32, 11), p1);
            x2_ref[n + 1] = silk_sat16(silk_rshift_round(sum, 8)) as i16;
        }
        for n in 0..160 {
            let (m, s) = (x1_ref[n + 1] as i32, x2_ref[n + 1] as i32);
            x1_ref[n + 1] = silk_sat16(m + s) as i16;
            x2_ref[n + 1] = silk_sat16(m - s) as i16;
        }
        if stereo_ran {
            assert_eq!(x1_simd, x1_ref);
            assert_eq!(x2_simd, x2_ref);
        }

        // Test 36-tap symmetric down-FIR.
        let buf: std::vec::Vec<i32> = (0..64).map(|_| next() >> 4).collect();
        let coefs: [i16; 18] = core::array::from_fn(|_| (next() >> 18) as i16);
        for p in 0..10 {
            let mut r = 0i32;
            for k in 0..18 {
                r = silk_smlawb(r, buf[p + k].wrapping_add(buf[p + 35 - k]), coefs[k] as i32);
            }
            assert_eq!(down_fir_sym36_simd(&buf, &coefs, p), r);
        }

        // Test LTP scalers and i16 -> f32 converters.
        let src16: std::vec::Vec<i16> = (0..37).map(|_| (next() >> 16) as i16).collect();
        let mut dst32 = vec![0i32; 37];
        scale_ltp_i16_simd(&mut dst32, &src16, 0x3456_789A);
        for (i, &v) in dst32.iter().enumerate() {
            assert_eq!(v, silk_smulwb(0x3456_789A, src16[i] as i32));
        }
        let mut dst32_ref = dst32.clone();
        scale_ltp_i32_simd(&mut dst32, 71234);
        for v in &mut dst32_ref {
            *v = silk_smulww(71234, *v);
        }
        assert_eq!(dst32, dst32_ref);

        let mut f_mono = vec![0.0f32; 37];
        i16_to_f32_simd(&src16, &mut f_mono);
        for (i, &s) in src16.iter().enumerate() {
            assert_eq!(f_mono[i].to_bits(), (s as f32 * I16_TO_F32_SCALE).to_bits());
        }
        let mut f_st = vec![0.0f32; 74];
        i16_stereo_to_f32_simd(&src16, &x1_ref[..37], &mut f_st);
        for i in 0..37 {
            assert_eq!(
                f_st[2 * i].to_bits(),
                (src16[i] as f32 * I16_TO_F32_SCALE).to_bits()
            );
            assert_eq!(
                f_st[2 * i + 1].to_bits(),
                (x1_ref[i] as f32 * I16_TO_F32_SCALE).to_bits()
            );
        }
        let mut f_dup = vec![0.0f32; 74];
        i16_mono_to_stereo_f32_simd(&src16, &mut f_dup);
        for i in 0..37 {
            let want = (src16[i] as f32 * I16_TO_F32_SCALE).to_bits();
            assert_eq!(f_dup[2 * i].to_bits(), want);
            assert_eq!(f_dup[2 * i + 1].to_bits(), want);
        }
    }
}
