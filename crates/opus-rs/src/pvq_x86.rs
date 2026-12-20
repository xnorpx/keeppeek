//! Vectorized `op_pvq_search_sse2` (celt/x86/vq_sse2.c) via `fearless_simd`.
//!
//! Uses a single AVX2 (8-wide pulse search with exact 4-lane tie-breaking) or
//! SSE2 (4-wide) kernel covering magnitude extraction, L1 pre-search projection,
//! pulse search, and sign restoration with zero libm `fmaf` calls.

#[cfg(target_arch = "x86")]
use core::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

use fearless_simd::{Avx2, Sse2, f32x4, f32x8, i32x4, prelude::*};

use crate::compat::with_scratch;

/// libopus `op_pvq_search_sse2`: the pulses `iy` (`x.len()` of them, `k`
/// in all) whose direction best matches `x`.
pub fn op_pvq_search_sse2(x: &[f32], iy: &mut [i32], k: i32) {
    let n = x.len();
    let padded = n.next_multiple_of(8).max(n + 3);
    with_scratch(padded, |xs: &mut [f32]| {
        with_scratch(padded, |y: &mut [f32]| {
            with_scratch(n.next_multiple_of(4), |iy4: &mut [i32]| {
                if let Some(avx2) = crate::arch::cpu_avx2() {
                    search_and_sign_avx2(avx2, x, xs, y, iy4, iy, k);
                } else {
                    let simd = crate::arch::cpu_sse2().expect("levels above Scalar have SSE2");
                    search_and_sign_sse2(simd, x, xs, y, iy4, iy, k);
                }
            });
        });
    });
}

macro_rules! hsum_4 {
    ($v:expr) => {{
        let v: __m128 = $v;
        let shuf = _mm_add_ps(v, _mm_movehl_ps(v, v));
        let sum = _mm_add_ss(shuf, _mm_shuffle_ps::<0x55>(shuf, shuf));
        _mm_cvtss_f32(sum)
    }};
}

fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches op_pvq_search_sse2 non-fused IEEE-754 mul+add"
    )]
    fn search_and_sign_avx2(
        simd: Avx2,
        x: &[f32],
        xs: &mut [f32],
        y: &mut [f32],
        iy4: &mut [i32],
        iy: &mut [i32],
        k: i32,
    ) {
        let n = x.len();
        let blocks4 = n.div_ceil(4);
        let sign_mask = _mm_set1_ps(-0.0);
        let mut sums = _mm_setzero_ps();

        let full4 = n & !3;
        let mut j = 0;
        while j < full4 {
            let v: __m128 = f32x4::from_slice(simd, &x[j..j + 4]).into();
            let a = _mm_andnot_ps(sign_mask, v);
            let af: f32x4<Avx2> = a.simd_into(simd);
            af.store_slice(&mut xs[j..j + 4]);
            sums = _mm_add_ps(sums, a);
            j += 4;
        }
        if j < n {
            let mut tail = [0.0f32; 4];
            for (l, &v) in x[j..n].iter().enumerate() {
                tail[l] = v.abs();
            }
            xs[j..j + 4].copy_from_slice(&tail);
            let a: __m128 = f32x4::from_slice(simd, &tail).into();
            sums = _mm_add_ps(sums, a);
        }

        let (mut xy, mut yy) = (0.0f32, 0.0f32);
        let mut pulses_left = k;
        if k > (n >> 1) as i32 {
            let mut sum = hsum_4!(sums);
            if !(sum > 1e-15 && sum < 64.0) {
                xs[0] = 1.0;
                xs[1..n].fill(0.0);
                sum = 1.0;
            }
            let rcp_v = _mm_mul_ps(
                _mm_set1_ps((k as f64 + 0.8) as f32),
                _mm_rcp_ps(_mm_set1_ps(sum)),
            );
            let mut xy4 = _mm_setzero_ps();
            let mut yy4 = _mm_setzero_ps();
            let mut p4 = _mm_setzero_si128();
            for b in 0..blocks4 {
                let off = 4 * b;
                let xv: __m128 = f32x4::from_slice(simd, &xs[off..off + 4]).into();
                let iv = _mm_cvttps_epi32(_mm_mul_ps(xv, rcp_v));
                p4 = _mm_add_epi32(p4, iv);
                let iv_w: i32x4<Avx2> = iv.simd_into(simd);
                iv_w.store_slice(&mut iy4[off..off + 4]);
                let yv = _mm_cvtepi32_ps(iv);
                xy4 = _mm_add_ps(xy4, _mm_mul_ps(xv, yv));
                yy4 = _mm_add_ps(yy4, _mm_mul_ps(yv, yv));
                let y2: f32x4<Avx2> = _mm_add_ps(yv, yv).simd_into(simd);
                y2.store_slice(&mut y[off..off + 4]);
            }
            let p_arr: i32x4<Avx2> = p4.simd_into(simd);
            let pa = p_arr.to_array();
            let pulses = pa[0]
                .wrapping_add(pa[1])
                .wrapping_add(pa[2])
                .wrapping_add(pa[3]);
            pulses_left -= pulses;
            xy = hsum_4!(xy4);
            yy = hsum_4!(yy4);
        } else {
            y[..n].fill(0.0);
            iy4[..n].fill(0);
        }

        let padded8 = n.next_multiple_of(8);
        xs[n..padded8].fill(-100.0);
        y[n..padded8].fill(100.0);

        if pulses_left > n as i32 + 3 {
            let tmp = pulses_left as f32;
            yy += tmp * tmp;
            yy += tmp * y[0];
            iy4[0] += pulses_left;
            pulses_left = 0;
        }

        if padded8 >= 8 && pulses_left > 0 {
            let blocks8 = padded8 / 8;
            let eights = _mm256_set1_epi32(8);
            let init_count = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
            let big = _mm_set1_epi32(i32::MAX);
            for _ in 0..pulses_left {
                yy += 1.0;
                let xy8 = _mm256_set1_ps(xy);
                let yy8 = _mm256_set1_ps(yy);
                let mut max = _mm256_setzero_ps();
                let mut pos = _mm256_setzero_si256();
                let mut count = init_count;
                for b in 0..blocks8 {
                    let off = 8 * b;
                    let xv: __m256 = f32x8::from_slice(simd, &xs[off..off + 8]).into();
                    let yv: __m256 = f32x8::from_slice(simd, &y[off..off + 8]).into();
                    let x8 = _mm256_add_ps(xv, xy8);
                    let y8 = _mm256_rsqrt_ps(_mm256_add_ps(yv, yy8));
                    let r8 = _mm256_mul_ps(x8, y8);
                    let gt = _mm256_castps_si256(_mm256_cmp_ps::<_CMP_GT_OQ>(r8, max));
                    pos = _mm256_max_epi32(pos, _mm256_and_si256(count, gt));
                    max = _mm256_max_ps(max, r8);
                    count = _mm256_add_epi32(count, eights);
                }
                // Merge even/odd 4-lane halves keeping the smaller index on ties,
                // matching SSE2's strictly-greater per-lane scan across blocks.
                let max_lo = _mm256_castps256_ps128(max);
                let max_hi = _mm256_extractf128_ps::<1>(max);
                let pos_lo = _mm256_castsi256_si128(pos);
                let pos_hi = _mm256_extracti128_si256::<1>(pos);
                let max4 = _mm_max_ps(max_lo, max_hi);
                let eq_lo = _mm_castps_si128(_mm_cmpeq_ps(max_lo, max4));
                let eq_hi = _mm_castps_si128(_mm_cmpeq_ps(max_hi, max4));
                let p_lo = _mm_blendv_epi8(big, pos_lo, eq_lo);
                let p_hi = _mm_blendv_epi8(big, pos_hi, eq_hi);
                let mut pos4 = _mm_min_epi32(p_lo, p_hi);
                let max2 = _mm_max_ps(max4, _mm_shuffle_ps::<0b01_00_11_10>(max4, max4));
                let max2 = _mm_max_ps(max2, _mm_shuffle_ps::<0b10_11_00_01>(max2, max2));
                pos4 = _mm_and_si128(pos4, _mm_castps_si128(_mm_cmpeq_ps(max4, max2)));
                pos4 = _mm_max_epi16(pos4, _mm_unpackhi_epi64(pos4, pos4));
                pos4 = _mm_max_epi16(pos4, _mm_shufflelo_epi16::<0b01_00_11_10>(pos4));
                let best_id = _mm_cvtsi128_si32(pos4) as usize;
                xy += xs[best_id];
                yy += y[best_id];
                y[best_id] += 2.0;
                iy4[best_id] += 1;
            }
        }

        // Restore original signs.
        let zero = _mm_setzero_ps();
        let mut i = 0;
        while i < full4 {
            let xv: __m128 = f32x4::from_slice(simd, &x[i..i + 4]).into();
            let pv: __m128i = i32x4::from_slice(simd, &iy4[i..i + 4]).into();
            let neg = _mm_castps_si128(_mm_cmplt_ps(xv, zero));
            let res: i32x4<Avx2> = _mm_xor_si128(_mm_add_epi32(pv, neg), neg).simd_into(simd);
            res.store_slice(&mut iy[i..i + 4]);
            i += 4;
        }
        while i < n {
            let s = -((x[i] < 0.0) as i32);
            iy[i] = (iy4[i] + s) ^ s;
            i += 1;
        }
    }
);

fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches op_pvq_search_sse2 non-fused IEEE-754 mul+add"
    )]
    fn search_and_sign_sse2(
        simd: Sse2,
        x: &[f32],
        xs: &mut [f32],
        y: &mut [f32],
        iy4: &mut [i32],
        iy: &mut [i32],
        k: i32,
    ) {
        let n = x.len();
        let blocks = n.div_ceil(4);
        let sign_mask = _mm_set1_ps(-0.0);
        let mut sums = _mm_setzero_ps();

        let full4 = n & !3;
        let mut j = 0;
        while j < full4 {
            let v: __m128 = f32x4::from_slice(simd, &x[j..j + 4]).into();
            let a = _mm_andnot_ps(sign_mask, v);
            let af: f32x4<Sse2> = a.simd_into(simd);
            af.store_slice(&mut xs[j..j + 4]);
            sums = _mm_add_ps(sums, a);
            j += 4;
        }
        if j < n {
            let mut tail = [0.0f32; 4];
            for (l, &v) in x[j..n].iter().enumerate() {
                tail[l] = v.abs();
            }
            xs[j..j + 4].copy_from_slice(&tail);
            let a: __m128 = f32x4::from_slice(simd, &tail).into();
            sums = _mm_add_ps(sums, a);
        }

        let (mut xy, mut yy) = (0.0f32, 0.0f32);
        let mut pulses_left = k;
        if k > (n >> 1) as i32 {
            let mut sum = hsum_4!(sums);
            if !(sum > 1e-15 && sum < 64.0) {
                xs[0] = 1.0;
                xs[1..n].fill(0.0);
                sum = 1.0;
            }
            let rcp_v = _mm_mul_ps(
                _mm_set1_ps((k as f64 + 0.8) as f32),
                _mm_rcp_ps(_mm_set1_ps(sum)),
            );
            let mut xy4 = _mm_setzero_ps();
            let mut yy4 = _mm_setzero_ps();
            let mut p4 = _mm_setzero_si128();
            for b in 0..blocks {
                let off = 4 * b;
                let xv: __m128 = f32x4::from_slice(simd, &xs[off..off + 4]).into();
                let iv = _mm_cvttps_epi32(_mm_mul_ps(xv, rcp_v));
                p4 = _mm_add_epi32(p4, iv);
                let iv_w: i32x4<Sse2> = iv.simd_into(simd);
                iv_w.store_slice(&mut iy4[off..off + 4]);
                let yv = _mm_cvtepi32_ps(iv);
                xy4 = _mm_add_ps(xy4, _mm_mul_ps(xv, yv));
                yy4 = _mm_add_ps(yy4, _mm_mul_ps(yv, yv));
                let y2: f32x4<Sse2> = _mm_add_ps(yv, yv).simd_into(simd);
                y2.store_slice(&mut y[off..off + 4]);
            }
            let p_arr: i32x4<Sse2> = p4.simd_into(simd);
            let pa = p_arr.to_array();
            let pulses = pa[0]
                .wrapping_add(pa[1])
                .wrapping_add(pa[2])
                .wrapping_add(pa[3]);
            pulses_left -= pulses;
            xy = hsum_4!(xy4);
            yy = hsum_4!(yy4);
        } else {
            y[..n].fill(0.0);
            iy4[..n].fill(0);
        }

        xs[n..n + 3].fill(-100.0);
        y[n..n + 3].fill(100.0);

        if pulses_left > n as i32 + 3 {
            let tmp = pulses_left as f32;
            yy += tmp * tmp;
            yy += tmp * y[0];
            iy4[0] += pulses_left;
            pulses_left = 0;
        }

        let fours = _mm_set1_epi32(4);
        for _ in 0..pulses_left {
            yy += 1.0;
            let xy4 = _mm_set1_ps(xy);
            let yy4 = _mm_set1_ps(yy);
            let mut max = _mm_setzero_ps();
            let mut pos = _mm_setzero_si128();
            let mut count = _mm_set_epi32(3, 2, 1, 0);
            for b in 0..blocks {
                let off = 4 * b;
                let xv: __m128 = f32x4::from_slice(simd, &xs[off..off + 4]).into();
                let yv: __m128 = f32x4::from_slice(simd, &y[off..off + 4]).into();
                let x4 = _mm_add_ps(xv, xy4);
                let y4 = _mm_rsqrt_ps(_mm_add_ps(yv, yy4));
                let r4 = _mm_mul_ps(x4, y4);
                let gt = _mm_castps_si128(_mm_cmpgt_ps(r4, max));
                pos = _mm_max_epi16(pos, _mm_and_si128(count, gt));
                max = _mm_max_ps(max, r4);
                count = _mm_add_epi32(count, fours);
            }
            let max2 = _mm_max_ps(max, _mm_shuffle_ps::<0b01_00_11_10>(max, max));
            let max2 = _mm_max_ps(max2, _mm_shuffle_ps::<0b10_11_00_01>(max2, max2));
            pos = _mm_and_si128(pos, _mm_castps_si128(_mm_cmpeq_ps(max, max2)));
            pos = _mm_max_epi16(pos, _mm_unpackhi_epi64(pos, pos));
            pos = _mm_max_epi16(pos, _mm_shufflelo_epi16::<0b01_00_11_10>(pos));
            let best_id = _mm_cvtsi128_si32(pos) as usize;
            xy += xs[best_id];
            yy += y[best_id];
            y[best_id] += 2.0;
            iy4[best_id] += 1;
        }

        let zero = _mm_setzero_ps();
        let mut i = 0;
        while i < full4 {
            let xv: __m128 = f32x4::from_slice(simd, &x[i..i + 4]).into();
            let pv: __m128i = i32x4::from_slice(simd, &iy4[i..i + 4]).into();
            let neg = _mm_castps_si128(_mm_cmplt_ps(xv, zero));
            let res: i32x4<Sse2> = _mm_xor_si128(_mm_add_epi32(pv, neg), neg).simd_into(simd);
            res.store_slice(&mut iy[i..i + 4]);
            i += 4;
        }
        while i < n {
            let s = -((x[i] < 0.0) as i32);
            iy[i] = (iy4[i] + s) ^ s;
            i += 1;
        }
    }
);

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    #[test]
    fn avx2_pvq_search_matches_sse2_bitexact() {
        let (Some(avx2), Some(sse2)) = (crate::arch::cpu_avx2(), crate::arch::cpu_sse2()) else {
            return;
        };
        let mut seed = 0x1234_5678u32;
        let mut next_f32 = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let bits = (seed >> 9) as f32 / (1u32 << 23) as f32;
            bits.mul_add(2.0, -1.0)
        };
        for &n in &[
            1usize, 2, 3, 4, 5, 7, 8, 9, 15, 16, 17, 31, 32, 33, 64, 96, 176,
        ] {
            for &k in &[1i32, 2, 3, 5, 8, 17, 32, 64] {
                let mut x = vec![0.0f32; n];
                for v in &mut x {
                    *v = next_f32();
                }
                let padded = n.next_multiple_of(8).max(n + 3);
                let mut xs_a = vec![0.0f32; padded];
                let mut y_a = vec![0.0f32; padded];
                let mut iy4_a = vec![0i32; n.next_multiple_of(4)];
                let mut iy_a = vec![0i32; n];
                search_and_sign_avx2(avx2, &x, &mut xs_a, &mut y_a, &mut iy4_a, &mut iy_a, k);

                let mut xs_s = vec![0.0f32; padded];
                let mut y_s = vec![0.0f32; padded];
                let mut iy4_s = vec![0i32; n.next_multiple_of(4)];
                let mut iy_s = vec![0i32; n];
                search_and_sign_sse2(sse2, &x, &mut xs_s, &mut y_s, &mut iy4_s, &mut iy_s, k);

                assert_eq!(iy_a, iy_s, "mismatch for random n={n} k={k}");
            }
        }
        // Tie-breaking (equal magnitudes across even/odd and 4-lane boundaries) and zero vectors.
        for &n in &[4usize, 7, 8, 12, 16, 21] {
            for pattern in 0..3 {
                let x: Vec<f32> = match pattern {
                    0 => vec![0.0; n],
                    1 => (0..n)
                        .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
                        .collect(),
                    _ => (0..n)
                        .map(|i| if i % 4 == 1 || i % 4 == 3 { 0.25 } else { 0.0 })
                        .collect(),
                };
                for &k in &[1i32, 4, 15, 40] {
                    let padded = n.next_multiple_of(8).max(n + 3);
                    let mut xs_a = vec![0.0f32; padded];
                    let mut y_a = vec![0.0f32; padded];
                    let mut iy4_a = vec![0i32; n.next_multiple_of(4)];
                    let mut iy_a = vec![0i32; n];
                    search_and_sign_avx2(avx2, &x, &mut xs_a, &mut y_a, &mut iy4_a, &mut iy_a, k);

                    let mut xs_s = vec![0.0f32; padded];
                    let mut y_s = vec![0.0f32; padded];
                    let mut iy4_s = vec![0i32; n.next_multiple_of(4)];
                    let mut iy_s = vec![0i32; n];
                    search_and_sign_sse2(sse2, &x, &mut xs_s, &mut y_s, &mut iy4_s, &mut iy_s, k);

                    assert_eq!(iy_a, iy_s, "mismatch for pattern={pattern} n={n} k={k}");
                }
            }
        }
    }
}
