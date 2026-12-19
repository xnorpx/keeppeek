//! Safe `fearless_simd` kernels for the SILK float and fixed-point encoder hot paths.
//!
//! Every kernel preserves C `libopus` bit-exact arithmetic across all `Arch` levels.

use crate::silk::define::{LTP_ORDER, MAX_SHAPE_LPC_ORDER};
use crate::silk::macros::{
    silk_lshift, silk_mla, silk_smlabb, silk_smlawb, silk_smulwb, silk_smulww,
};

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
use fearless_simd::{f32x4, prelude::*};

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use fearless_simd::{Avx2, f32x8, f64x4, i16x8, i16x16, i32x4};

#[cfg(target_arch = "aarch64")]
use fearless_simd::Neon;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use fearless_simd::WasmSimd128;

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    /// Computes `silk_inner_product_FLP_avx2`: 8-wide and 4-wide `f64` FMA loops
    /// (`_mm256_cvtps_pd` + `_mm256_fmadd_pd`), `(s0 + s2) + (s1 + s3)` reduction,
    /// and non-fused IEEE-754 scalar tail matching `silk/float/x86/inner_product_FLP_avx2.c`.
    pub fn silk_inner_product_flp_avx2(simd: Avx2, data1: &[f32], data2: &[f32]) -> f64 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let n = data1.len();
        let data2 = &data2[..n];
        let mut accum1 = _mm256_setzero_pd();
        let mut accum2 = _mm256_setzero_pd();
        let mut i = 0;
        while i + 8 <= n {
            let x1a = _mm256_cvtps_pd(f32x4::from_slice(simd, &data1[i..i + 4]).into());
            let x2a = _mm256_cvtps_pd(f32x4::from_slice(simd, &data2[i..i + 4]).into());
            accum1 = _mm256_fmadd_pd(x1a, x2a, accum1);
            let x1b = _mm256_cvtps_pd(f32x4::from_slice(simd, &data1[i + 4..i + 8]).into());
            let x2b = _mm256_cvtps_pd(f32x4::from_slice(simd, &data2[i + 4..i + 8]).into());
            accum2 = _mm256_fmadd_pd(x1b, x2b, accum2);
            i += 8;
        }
        if i + 4 <= n {
            let x1a = _mm256_cvtps_pd(f32x4::from_slice(simd, &data1[i..i + 4]).into());
            let x2a = _mm256_cvtps_pd(f32x4::from_slice(simd, &data2[i..i + 4]).into());
            accum1 = _mm256_fmadd_pd(x1a, x2a, accum1);
            i += 4;
        }
        let sum = _mm256_add_pd(accum1, accum2);
        let sum = _mm256_add_pd(sum, _mm256_permute2f128_pd::<1>(sum, sum));
        let sum = _mm256_hadd_pd(sum, sum);
        let mut result = _mm256_cvtsd_f64(sum);
        #[expect(
            clippy::suboptimal_flops,
            reason = "matches inner_product_FLP_avx2.c scalar tail without FMA"
        )]
        while i < n {
            result += f64::from(data1[i]) * f64::from(data2[i]);
            i += 1;
        }
        result
    }
);

/// Computes `silk_energy_FLP` using SIMD `f32 -> f64` widening and squaring,
/// preserving the exact C left-to-right quad addition order `result += ((p0 + p1) + p2) + p3`.
#[inline]
pub fn silk_energy_flp_simd(data: &[f32]) -> f64 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return silk_energy_flp_avx2(avx2, data);
    }
    silk_energy_flp_scalar(data)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches silk_energy_FLP non-fused IEEE-754 mul+add"
    )]
    fn silk_energy_flp_avx2(simd: Avx2, data: &[f32]) -> f64 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let mut result = 0.0f64;
        let (quads, rest) = data.as_chunks::<4>();
        for q in quads {
            let xd = _mm256_cvtps_pd(f32x4::from_slice(simd, q).into());
            let sq: f64x4<Avx2> = _mm256_mul_pd(xd, xd).simd_into(simd);
            let p = sq.to_array();
            result += ((p[0] + p[1]) + p[2]) + p[3];
        }
        for &d in rest {
            result += f64::from(d) * f64::from(d);
        }
        result
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches silk_energy_FLP non-fused IEEE-754 mul+add without libm fma calls"
)]
fn silk_energy_flp_scalar(data: &[f32]) -> f64 {
    let mut result = 0.0f64;
    let (quads, rest) = data.as_chunks::<4>();
    for d in quads {
        let p0 = f64::from(d[0]) * f64::from(d[0]);
        let p1 = f64::from(d[1]) * f64::from(d[1]);
        let p2 = f64::from(d[2]) * f64::from(d[2]);
        let p3 = f64::from(d[3]) * f64::from(d[3]);
        result += ((p0 + p1) + p2) + p3;
    }
    for &d in rest {
        result += f64::from(d) * f64::from(d);
    }
    result
}

/// Computes `silk_inner_product_FLP_c` using SIMD `f32 -> f64` widening and
/// multiplication while preserving C's exact quad addition order.
#[inline]
pub fn silk_inner_product_flp_c_simd(data1: &[f32], data2: &[f32]) -> f64 {
    let data2 = &data2[..data1.len()];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return silk_inner_product_flp_c_avx2(avx2, data1, data2);
    }
    silk_inner_product_flp_c_scalar(data1, data2)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches silk_inner_product_FLP_c non-fused IEEE-754 mul+add"
    )]
    fn silk_inner_product_flp_c_avx2(simd: Avx2, data1: &[f32], data2: &[f32]) -> f64 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let mut result = 0.0f64;
        let (a, a_rest) = data1.as_chunks::<4>();
        let (b, b_rest) = data2.as_chunks::<4>();
        for (x, y) in a.iter().zip(b) {
            let xd = _mm256_cvtps_pd(f32x4::from_slice(simd, x).into());
            let yd = _mm256_cvtps_pd(f32x4::from_slice(simd, y).into());
            let pr: f64x4<Avx2> = _mm256_mul_pd(xd, yd).simd_into(simd);
            let p = pr.to_array();
            result += ((p[0] + p[1]) + p[2]) + p[3];
        }
        for (&x, &y) in a_rest.iter().zip(b_rest) {
            result += f64::from(x) * f64::from(y);
        }
        result
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches silk_inner_product_FLP_c non-fused IEEE-754 mul+add without libm fma calls"
)]
fn silk_inner_product_flp_c_scalar(data1: &[f32], data2: &[f32]) -> f64 {
    let mut result = 0.0f64;
    let (a, a_rest) = data1.as_chunks::<4>();
    let (b, b_rest) = data2.as_chunks::<4>();
    for (x, y) in a.iter().zip(b) {
        let p0 = f64::from(x[0]) * f64::from(y[0]);
        let p1 = f64::from(x[1]) * f64::from(y[1]);
        let p2 = f64::from(x[2]) * f64::from(y[2]);
        let p3 = f64::from(x[3]) * f64::from(y[3]);
        result += ((p0 + p1) + p2) + p3;
    }
    for (&x, &y) in a_rest.iter().zip(b_rest) {
        result += f64::from(x) * f64::from(y);
    }
    result
}

/// Vectorized `silk_LPC_analysis_filter_FLP` for fixed order `D` (6, 8, 10, 12, 16).
/// Computes 8 (AVX2) or 4 (SSE2/NEON/WASM128) independent output samples in parallel
/// with exact non-fused tap order `j = 0..D`, bit-exact with scalar C.
#[inline]
pub fn silk_lpc_filter_flp<const D: usize>(
    r_lpc: &mut [f32],
    pred_coef: &[f32; D],
    s: &[f32],
    length: usize,
) {
    assert!(
        length >= D && r_lpc.len() >= length && s.len() >= length,
        "silk_lpc_filter_flp buffer too short"
    );
    let r = &mut r_lpc[..length];
    let s = &s[..length];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            silk_lpc_filter_flp_avx2(avx2, r, pred_coef, s);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            silk_lpc_filter_flp_sse2(sse2, r, pred_coef, s);
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        silk_lpc_filter_flp_neon(neon, r, pred_coef, s);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        silk_lpc_filter_flp_wasm(simd128, r, pred_coef, s);
        return;
    }
    silk_lpc_filter_flp_scalar(r, pred_coef, s);
}

#[expect(
    clippy::suboptimal_flops,
    reason = "matches silk_LPC_analysis_filter_FLP non-fused IEEE-754 mul+add"
)]
fn silk_lpc_filter_flp_scalar<const D: usize>(r_lpc: &mut [f32], c: &[f32; D], s: &[f32]) {
    for ix in D..s.len() {
        let mut pred = s[ix - 1] * c[0];
        for j in 1..D {
            pred += s[ix - 1 - j] * c[j];
        }
        r_lpc[ix] = s[ix] - pred;
    }
    r_lpc[..D].fill(0.0);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches silk_LPC_analysis_filter_FLP non-fused IEEE-754 mul+add"
    )]
    fn silk_lpc_filter_flp_avx2<const D: usize>(
        simd: Avx2,
        r_lpc: &mut [f32],
        c: &[f32; D],
        s: &[f32],
    ) {
        let length = s.len();
        let mut vc = [f32x8::splat(simd, 0.0); D];
        for j in 0..D {
            vc[j] = f32x8::splat(simd, c[j]);
        }
        let mut ix = D;
        while ix + 8 <= length {
            let mut pred = f32x8::from_slice(simd, &s[ix - 1..ix + 7]) * vc[0];
            for j in 1..D {
                pred += f32x8::from_slice(simd, &s[ix - 1 - j..ix + 7 - j]) * vc[j];
            }
            let out = f32x8::from_slice(simd, &s[ix..ix + 8]) - pred;
            out.store_slice(&mut r_lpc[ix..ix + 8]);
            ix += 8;
        }
        while ix < length {
            let mut pred = s[ix - 1] * c[0];
            for j in 1..D {
                pred += s[ix - 1 - j] * c[j];
            }
            r_lpc[ix] = s[ix] - pred;
            ix += 1;
        }
        r_lpc[..D].fill(0.0);
    }
);

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches silk_LPC_analysis_filter_FLP non-fused IEEE-754 mul+add"
)]
fn silk_lpc_filter_flp_x4<S: fearless_simd::Simd, const D: usize>(
    simd: S,
    r_lpc: &mut [f32],
    c: &[f32; D],
    s: &[f32],
) {
    let length = s.len();
    let mut vc = [f32x4::splat(simd, 0.0); D];
    for j in 0..D {
        vc[j] = f32x4::splat(simd, c[j]);
    }
    let mut ix = D;
    while ix + 4 <= length {
        let mut pred = f32x4::from_slice(simd, &s[ix - 1..ix + 3]) * vc[0];
        for j in 1..D {
            pred += f32x4::from_slice(simd, &s[ix - 1 - j..ix + 3 - j]) * vc[j];
        }
        let out = f32x4::from_slice(simd, &s[ix..ix + 4]) - pred;
        out.store_slice(&mut r_lpc[ix..ix + 4]);
        ix += 4;
    }
    while ix < length {
        let mut pred = s[ix - 1] * c[0];
        for j in 1..D {
            pred += s[ix - 1 - j] * c[j];
        }
        r_lpc[ix] = s[ix] - pred;
        ix += 1;
    }
    r_lpc[..D].fill(0.0);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_lpc_filter_flp_sse2<const D: usize>(
        simd: Sse2,
        r_lpc: &mut [f32],
        c: &[f32; D],
        s: &[f32],
    ) {
        silk_lpc_filter_flp_x4(simd, r_lpc, c, s);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn silk_lpc_filter_flp_neon<const D: usize>(
        simd: Neon,
        r_lpc: &mut [f32],
        c: &[f32; D],
        s: &[f32],
    ) {
        silk_lpc_filter_flp_x4(simd, r_lpc, c, s);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn silk_lpc_filter_flp_wasm<const D: usize>(
        simd: WasmSimd128,
        r_lpc: &mut [f32],
        c: &[f32; D],
        s: &[f32],
    ) {
        silk_lpc_filter_flp_x4(simd, r_lpc, c, s);
    }
);

/// Vectorized 5-tap LTP analysis filter for one subframe (`silk_LTP_analysis_filter_FLP`).
/// Computes 8 (AVX2) or 4 (SSE2/NEON/WASM128) outputs at a time, bit-exact with scalar C.
#[inline]
pub fn silk_ltp_subfr_filter_flp(
    ltp_res: &mut [f32],
    x_cur: &[f32],
    x_lag_base: &[f32],
    btmp: &[f32; LTP_ORDER],
    inv_gain: f32,
) {
    let n = ltp_res.len();
    assert!(
        x_cur.len() >= n && x_lag_base.len() >= n + LTP_ORDER - 1,
        "silk_ltp_subfr_filter_flp buffer too short"
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            silk_ltp_subfr_filter_avx2(avx2, ltp_res, x_cur, x_lag_base, btmp, inv_gain);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            silk_ltp_subfr_filter_sse2(sse2, ltp_res, x_cur, x_lag_base, btmp, inv_gain);
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        silk_ltp_subfr_filter_neon(neon, ltp_res, x_cur, x_lag_base, btmp, inv_gain);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        silk_ltp_subfr_filter_wasm(simd128, ltp_res, x_cur, x_lag_base, btmp, inv_gain);
        return;
    }
    silk_ltp_subfr_filter_scalar(ltp_res, x_cur, x_lag_base, btmp, inv_gain);
}

#[expect(
    clippy::suboptimal_flops,
    reason = "matches silk_LTP_analysis_filter_FLP non-fused IEEE-754 mul+sub"
)]
fn silk_ltp_subfr_filter_scalar(
    ltp_res: &mut [f32],
    x_cur: &[f32],
    x_lag_base: &[f32],
    btmp: &[f32; LTP_ORDER],
    inv_gain: f32,
) {
    for i in 0..ltp_res.len() {
        let mut v = x_cur[i];
        v -= btmp[0] * x_lag_base[i + 4];
        v -= btmp[1] * x_lag_base[i + 3];
        v -= btmp[2] * x_lag_base[i + 2];
        v -= btmp[3] * x_lag_base[i + 1];
        v -= btmp[4] * x_lag_base[i];
        ltp_res[i] = v * inv_gain;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches silk_LTP_analysis_filter_FLP non-fused IEEE-754 mul+sub"
    )]
    fn silk_ltp_subfr_filter_avx2(
        simd: Avx2,
        ltp_res: &mut [f32],
        x_cur: &[f32],
        x_lag_base: &[f32],
        btmp: &[f32; LTP_ORDER],
        inv_gain: f32,
    ) {
        let n = ltp_res.len();
        let b0 = f32x8::splat(simd, btmp[0]);
        let b1 = f32x8::splat(simd, btmp[1]);
        let b2 = f32x8::splat(simd, btmp[2]);
        let b3 = f32x8::splat(simd, btmp[3]);
        let b4 = f32x8::splat(simd, btmp[4]);
        let ig = f32x8::splat(simd, inv_gain);
        let mut i = 0;
        while i + 8 <= n {
            let mut v = f32x8::from_slice(simd, &x_cur[i..i + 8]);
            v -= b0 * f32x8::from_slice(simd, &x_lag_base[i + 4..i + 12]);
            v -= b1 * f32x8::from_slice(simd, &x_lag_base[i + 3..i + 11]);
            v -= b2 * f32x8::from_slice(simd, &x_lag_base[i + 2..i + 10]);
            v -= b3 * f32x8::from_slice(simd, &x_lag_base[i + 1..i + 9]);
            v -= b4 * f32x8::from_slice(simd, &x_lag_base[i..i + 8]);
            (v * ig).store_slice(&mut ltp_res[i..i + 8]);
            i += 8;
        }
        while i < n {
            let mut v = x_cur[i];
            v -= btmp[0] * x_lag_base[i + 4];
            v -= btmp[1] * x_lag_base[i + 3];
            v -= btmp[2] * x_lag_base[i + 2];
            v -= btmp[3] * x_lag_base[i + 1];
            v -= btmp[4] * x_lag_base[i];
            ltp_res[i] = v * inv_gain;
            i += 1;
        }
    }
);

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches silk_LTP_analysis_filter_FLP non-fused IEEE-754 mul+sub"
)]
fn silk_ltp_subfr_filter_x4<S: fearless_simd::Simd>(
    simd: S,
    ltp_res: &mut [f32],
    x_cur: &[f32],
    x_lag_base: &[f32],
    btmp: &[f32; LTP_ORDER],
    inv_gain: f32,
) {
    let n = ltp_res.len();
    let b0 = f32x4::splat(simd, btmp[0]);
    let b1 = f32x4::splat(simd, btmp[1]);
    let b2 = f32x4::splat(simd, btmp[2]);
    let b3 = f32x4::splat(simd, btmp[3]);
    let b4 = f32x4::splat(simd, btmp[4]);
    let ig = f32x4::splat(simd, inv_gain);
    let mut i = 0;
    while i + 4 <= n {
        let mut v = f32x4::from_slice(simd, &x_cur[i..i + 4]);
        v -= b0 * f32x4::from_slice(simd, &x_lag_base[i + 4..i + 8]);
        v -= b1 * f32x4::from_slice(simd, &x_lag_base[i + 3..i + 7]);
        v -= b2 * f32x4::from_slice(simd, &x_lag_base[i + 2..i + 6]);
        v -= b3 * f32x4::from_slice(simd, &x_lag_base[i + 1..i + 5]);
        v -= b4 * f32x4::from_slice(simd, &x_lag_base[i..i + 4]);
        (v * ig).store_slice(&mut ltp_res[i..i + 4]);
        i += 4;
    }
    while i < n {
        let mut v = x_cur[i];
        v -= btmp[0] * x_lag_base[i + 4];
        v -= btmp[1] * x_lag_base[i + 3];
        v -= btmp[2] * x_lag_base[i + 2];
        v -= btmp[3] * x_lag_base[i + 1];
        v -= btmp[4] * x_lag_base[i];
        ltp_res[i] = v * inv_gain;
        i += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_ltp_subfr_filter_sse2(
        simd: Sse2,
        ltp_res: &mut [f32],
        x_cur: &[f32],
        x_lag_base: &[f32],
        btmp: &[f32; LTP_ORDER],
        inv_gain: f32,
    ) {
        silk_ltp_subfr_filter_x4(simd, ltp_res, x_cur, x_lag_base, btmp, inv_gain);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn silk_ltp_subfr_filter_neon(
        simd: Neon,
        ltp_res: &mut [f32],
        x_cur: &[f32],
        x_lag_base: &[f32],
        btmp: &[f32; LTP_ORDER],
        inv_gain: f32,
    ) {
        silk_ltp_subfr_filter_x4(simd, ltp_res, x_cur, x_lag_base, btmp, inv_gain);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn silk_ltp_subfr_filter_wasm(
        simd: WasmSimd128,
        ltp_res: &mut [f32],
        x_cur: &[f32],
        x_lag_base: &[f32],
        btmp: &[f32; LTP_ORDER],
        inv_gain: f32,
    ) {
        silk_ltp_subfr_filter_x4(simd, ltp_res, x_cur, x_lag_base, btmp, inv_gain);
    }
);

/// Computes `silk_warped_autocorrelation_FLP` using AVX2 `f64x4` accumulation
/// for `c[0..=order]` with exact non-fused IEEE-754 arithmetic.
#[inline]
pub fn silk_warped_autocorr_flp_simd(corr: &mut [f32], input: &[f32], warping: f32, order: usize) {
    assert!(
        order <= MAX_SHAPE_LPC_ORDER && order.is_multiple_of(2) && corr.len() > order,
        "silk_warped_autocorr_flp_simd invalid order"
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_warped_autocorr_flp_avx2(avx2, corr, input, warping, order);
        return;
    }
    silk_warped_autocorr_flp_scalar(corr, input, warping, order);
}

#[expect(
    clippy::suboptimal_flops,
    reason = "matches silk_warped_autocorrelation_FLP non-fused IEEE-754 arithmetic"
)]
fn silk_warped_autocorr_flp_scalar(corr: &mut [f32], input: &[f32], warping: f32, order: usize) {
    const N: usize = MAX_SHAPE_LPC_ORDER + 1;
    let mut state = [0.0f64; N];
    let mut c = [0.0f64; N];
    let w = f64::from(warping);
    for &x in input {
        let mut tmp1 = f64::from(x);
        for i in (0..order).step_by(2) {
            let tmp2 = state[i] + w * state[i + 1] - w * tmp1;
            state[i] = tmp1;
            c[i] += state[0] * tmp1;
            tmp1 = state[i + 1] + w * state[i + 2] - w * tmp2;
            state[i + 1] = tmp2;
            c[i + 1] += state[0] * tmp2;
        }
        state[order] = tmp1;
        c[order] += state[0] * tmp1;
    }
    for (o, &v) in corr[..=order].iter_mut().zip(&c) {
        *o = v as f32;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches silk_warped_autocorrelation_FLP non-fused IEEE-754 arithmetic"
    )]
    fn silk_warped_autocorr_flp_avx2(
        simd: Avx2,
        corr: &mut [f32],
        input: &[f32],
        warping: f32,
        order: usize,
    ) {
        const N: usize = MAX_SHAPE_LPC_ORDER + 4;
        let mut state = [0.0f64; N];
        let mut c = [0.0f64; N];
        let w = f64::from(warping);
        for &x in input {
            let mut tmp1 = f64::from(x);
            let s0 = tmp1;
            for i in (0..order).step_by(2) {
                let tmp2 = state[i] + w * state[i + 1] - w * tmp1;
                state[i] = tmp1;
                tmp1 = state[i + 1] + w * state[i + 2] - w * tmp2;
                state[i + 1] = tmp2;
            }
            state[order] = tmp1;
            let vs0 = f64x4::splat(simd, s0);
            let mut i = 0;
            while i <= order {
                let vc = f64x4::from_slice(simd, &c[i..i + 4]);
                let vs = f64x4::from_slice(simd, &state[i..i + 4]);
                (vc + vs0 * vs).store_slice(&mut c[i..i + 4]);
                i += 4;
            }
        }
        for (o, &v) in corr[..=order].iter_mut().zip(&c) {
            *o = v as f32;
        }
    }
);

/// Computes the VAD subframe energy `sum_i ((x[i] >> 3) * (x[i] >> 3))`,
/// porting C `silk/x86/VAD_sse4_1.c` with 16-wide AVX2 / 8-wide SSE2 `pmaddwd`.
#[inline]
pub fn silk_vad_subframe_energy(x: &[i16]) -> i32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            return silk_vad_subframe_energy_avx2(avx2, x);
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            return silk_vad_subframe_energy_sse2(sse2, x);
        }
    }
    let mut sum = 0i32;
    for &v in x {
        let t = (v >> 3) as i32;
        sum = silk_smlabb(sum, t, t);
    }
    sum
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_vad_subframe_energy_avx2(simd: Avx2, x: &[i16]) -> i32 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let mut acc = _mm256_setzero_si256();
        let (c16, rem) = x.as_chunks::<16>();
        for ch in c16 {
            let v: __m256i = i16x16::from_slice(simd, ch).into();
            let s = _mm256_srai_epi16::<3>(v);
            acc = _mm256_add_epi32(acc, _mm256_madd_epi16(s, s));
        }
        let lo = _mm256_castsi256_si128(acc);
        let hi = _mm256_extracti128_si256::<1>(acc);
        let mut acc4 = _mm_add_epi32(lo, hi);
        let (c8, rem) = rem.as_chunks::<8>();
        for ch in c8 {
            let v: __m128i = i16x8::from_slice(simd, ch).into();
            let s = _mm_srai_epi16::<3>(v);
            acc4 = _mm_add_epi32(acc4, _mm_madd_epi16(s, s));
        }
        acc4 = _mm_add_epi32(acc4, _mm_unpackhi_epi64(acc4, acc4));
        acc4 = _mm_add_epi32(acc4, _mm_shufflelo_epi16::<0x0E>(acc4));
        let mut sum = _mm_cvtsi128_si32(acc4);
        for &v in rem {
            let t = (v >> 3) as i32;
            sum = silk_smlabb(sum, t, t);
        }
        sum
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_vad_subframe_energy_sse2(simd: Sse2, x: &[i16]) -> i32 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let mut acc = _mm_setzero_si128();
        let (c8, rem) = x.as_chunks::<8>();
        for ch in c8 {
            let v: __m128i = i16x8::from_slice(simd, ch).into();
            let s = _mm_srai_epi16::<3>(v);
            acc = _mm_add_epi32(acc, _mm_madd_epi16(s, s));
        }
        acc = _mm_add_epi32(acc, _mm_unpackhi_epi64(acc, acc));
        acc = _mm_add_epi32(acc, _mm_shufflelo_epi16::<0x0E>(acc));
        let mut sum = _mm_cvtsi128_si32(acc);
        for &v in rem {
            let t = (v >> 3) as i32;
            sum = silk_smlabb(sum, t, t);
        }
        sum
    }
);

/// Evaluates `silk_VQ_WMat_EC` quadratic errors (`sum1_q15`) for four codebook rows
/// at a time using AVX2 64-bit multiplies, bit-exact with scalar `silk_VQ_WMat_EC_c`.
#[inline]
pub fn silk_vq_wmat_ec_quad_errors(
    neg_xx_q24: &[i32; LTP_ORDER],
    xx: &[i32; LTP_ORDER * LTP_ORDER],
    rows: &[[i8; LTP_ORDER]; 4],
) -> [i32; 4] {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return silk_vq_wmat_ec_quad_avx2(avx2, neg_xx_q24, xx, rows);
    }
    core::array::from_fn(|k| silk_vq_wmat_ec_row_scalar(neg_xx_q24, xx, &rows[k]))
}

#[inline(always)]
const fn silk_vq_wmat_ec_row_scalar(
    neg_xx_q24: &[i32; LTP_ORDER],
    xx: &[i32; LTP_ORDER * LTP_ORDER],
    cb_row: &[i8; LTP_ORDER],
) -> i32 {
    let mut sum1_q15 = 32801i32;
    let c0 = cb_row[0] as i32;
    let c1 = cb_row[1] as i32;
    let c2 = cb_row[2] as i32;
    let c3 = cb_row[3] as i32;
    let c4 = cb_row[4] as i32;

    let mut s = silk_mla(neg_xx_q24[0], xx[1], c1);
    s = silk_mla(s, xx[2], c2);
    s = silk_mla(s, xx[3], c3);
    s = silk_mla(s, xx[4], c4);
    s = silk_mla(silk_lshift(s, 1), xx[0], c0);
    sum1_q15 = silk_smlawb(sum1_q15, s, c0);

    s = silk_mla(neg_xx_q24[1], xx[7], c2);
    s = silk_mla(s, xx[8], c3);
    s = silk_mla(s, xx[9], c4);
    s = silk_mla(silk_lshift(s, 1), xx[6], c1);
    sum1_q15 = silk_smlawb(sum1_q15, s, c1);

    s = silk_mla(neg_xx_q24[2], xx[13], c3);
    s = silk_mla(s, xx[14], c4);
    s = silk_mla(silk_lshift(s, 1), xx[12], c2);
    sum1_q15 = silk_smlawb(sum1_q15, s, c2);

    s = silk_mla(neg_xx_q24[3], xx[19], c4);
    s = silk_mla(silk_lshift(s, 1), xx[18], c3);
    sum1_q15 = silk_smlawb(sum1_q15, s, c3);

    s = silk_mla(silk_lshift(neg_xx_q24[4], 1), xx[24], c4);
    silk_smlawb(sum1_q15, s, c4)
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_vq_wmat_ec_quad_avx2(
        simd: Avx2,
        neg_xx_q24: &[i32; LTP_ORDER],
        xx: &[i32; LTP_ORDER * LTP_ORDER],
        rows: &[[i8; LTP_ORDER]; 4],
    ) -> [i32; 4] {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let load_col = |col: usize| {
            _mm256_setr_epi64x(
                rows[0][col] as i64,
                rows[1][col] as i64,
                rows[2][col] as i64,
                rows[3][col] as i64,
            )
        };
        let splat = |v: i32| _mm256_set1_epi64x(v as i64);
        let mla =
            |acc: __m256i, x: i32, c: __m256i| _mm256_add_epi32(acc, _mm256_mul_epi32(splat(x), c));
        let smlawb = |acc: __m256i, b: __m256i, c: __m256i| {
            _mm256_add_epi32(acc, _mm256_srli_epi64::<16>(_mm256_mul_epi32(b, c)))
        };

        let c0 = load_col(0);
        let c1 = load_col(1);
        let c2 = load_col(2);
        let c3 = load_col(3);
        let c4 = load_col(4);

        let mut sum1 = splat(32801);

        let mut s = mla(splat(neg_xx_q24[0]), xx[1], c1);
        s = mla(s, xx[2], c2);
        s = mla(s, xx[3], c3);
        s = mla(s, xx[4], c4);
        s = mla(_mm256_slli_epi32::<1>(s), xx[0], c0);
        sum1 = smlawb(sum1, s, c0);

        s = mla(splat(neg_xx_q24[1]), xx[7], c2);
        s = mla(s, xx[8], c3);
        s = mla(s, xx[9], c4);
        s = mla(_mm256_slli_epi32::<1>(s), xx[6], c1);
        sum1 = smlawb(sum1, s, c1);

        s = mla(splat(neg_xx_q24[2]), xx[13], c3);
        s = mla(s, xx[14], c4);
        s = mla(_mm256_slli_epi32::<1>(s), xx[12], c2);
        sum1 = smlawb(sum1, s, c2);

        s = mla(splat(neg_xx_q24[3]), xx[19], c4);
        s = mla(_mm256_slli_epi32::<1>(s), xx[18], c3);
        sum1 = smlawb(sum1, s, c3);

        s = mla(_mm256_slli_epi32::<1>(splat(neg_xx_q24[4])), xx[24], c4);
        sum1 = smlawb(sum1, s, c4);

        let idx = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
        let packed = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(sum1, idx));
        let v: i32x4<Avx2> = packed.simd_into(simd);
        v.to_array()
    }
);

/// Scales `x16[..n]` into `out[..n]` with `silk_smulww(x16[i] as i32, gain)`
/// (port of `silk_nsq_scale_states_sse4_1`).
#[inline]
pub fn silk_scale_i16_smulww(out: &mut [i32], x16: &[i16], gain: i32) {
    let n = out.len().min(x16.len());
    let (out, x16) = (&mut out[..n], &x16[..n]);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_scale_i16_smulww_avx2(avx2, out, x16, gain);
        return;
    }
    for (o, &x) in out.iter_mut().zip(x16) {
        *o = silk_smulww(x as i32, gain);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_scale_i16_smulww_avx2(simd: Avx2, out: &mut [i32], x16: &[i16], gain: i32) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let vg = _mm256_set1_epi64x(gain as i64);
        let idx = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
        let (oc, orem) = out.as_chunks_mut::<4>();
        let (xc, xrem) = x16.as_chunks::<4>();
        for (o, x) in oc.iter_mut().zip(xc) {
            let vx = _mm256_setr_epi64x(x[0] as i64, x[1] as i64, x[2] as i64, x[3] as i64);
            let prod = _mm256_srli_epi64::<16>(_mm256_mul_epi32(vx, vg));
            let packed = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(prod, idx));
            let v: i32x4<Avx2> = packed.simd_into(simd);
            v.store_slice(o);
        }
        for (o, &x) in orem.iter_mut().zip(xrem) {
            *o = silk_smulww(x as i32, gain);
        }
    }
);

/// Scales `x16[..n]` into `out[..n]` with `silk_smulwb(gain, x16[i] as i32)`.
#[inline]
pub fn silk_scale_i16_smulwb(out: &mut [i32], x16: &[i16], gain: i32) {
    let n = out.len().min(x16.len());
    let (out, x16) = (&mut out[..n], &x16[..n]);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_scale_i16_smulww_avx2(avx2, out, x16, gain);
        return;
    }
    for (o, &x) in out.iter_mut().zip(x16) {
        *o = silk_smulwb(gain, x as i32);
    }
}

/// Scales `data[..]` in-place with `silk_smulww(gain, data[i])`.
#[inline]
pub fn silk_scale_i32_smulww_inplace(data: &mut [i32], gain: i32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_scale_i32_smulww_avx2(avx2, data, gain);
        return;
    }
    for v in data {
        *v = silk_smulww(gain, *v);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_scale_i32_smulww_avx2(simd: Avx2, data: &mut [i32], gain: i32) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let vg = _mm256_set1_epi64x(gain as i64);
        let idx = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
        let (chunks, rem) = data.as_chunks_mut::<4>();
        for ch in chunks {
            let vx = _mm256_cvtepi32_epi64(i32x4::from_slice(simd, ch).into());
            let prod = _mm256_srli_epi64::<16>(_mm256_mul_epi32(vx, vg));
            let packed = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(prod, idx));
            let v: i32x4<Avx2> = packed.simd_into(simd);
            v.store_slice(ch);
        }
        for v in rem {
            *v = silk_smulww(gain, *v);
        }
    }
);

/// Converts `input[..]` `i16` samples into `out[..]` `f32` samples.
#[inline]
pub fn silk_short2float_simd(out: &mut [f32], input: &[i16]) {
    let n = out.len().min(input.len());
    let (out, input) = (&mut out[..n], &input[..n]);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_short2float_avx2(avx2, out, input);
        return;
    }
    for (o, &x) in out.iter_mut().zip(input) {
        *o = f32::from(x);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_short2float_avx2(simd: Avx2, out: &mut [f32], input: &[i16]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let (oc, orem) = out.as_chunks_mut::<8>();
        let (ic, irem) = input.as_chunks::<8>();
        for (o, inp) in oc.iter_mut().zip(ic) {
            let v16: __m128i = i16x8::from_slice(simd, inp).into();
            let v32 = _mm256_cvtepi16_epi32(v16);
            let vf: f32x8<Avx2> = _mm256_cvtepi32_ps(v32).simd_into(simd);
            vf.store_slice(o);
        }
        for (o, &x) in orem.iter_mut().zip(irem) {
            *o = f32::from(x);
        }
    }
);

/// Scales `data[..]` in-place by `gain`.
#[inline]
pub fn silk_scale_vector_simd(data: &mut [f32], gain: f32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_scale_vector_avx2(avx2, data, gain);
        return;
    }
    for x in data {
        *x *= gain;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_scale_vector_avx2(simd: Avx2, data: &mut [f32], gain: f32) {
        let g = f32x8::splat(simd, gain);
        let (chunks, rem) = data.as_chunks_mut::<8>();
        for ch in chunks {
            (f32x8::from_slice(simd, ch) * g).store_slice(ch);
        }
        for x in rem {
            *x *= gain;
        }
    }
);

/// Vectorized `silk_LPC_analysis_filter` (8-wide AVX2) with overflow-safe
/// `((x >> 11) + 1) >> 1` rounding (matching upstream `212d66c`).
#[inline]
pub fn silk_lpc_analysis_filter_i16(
    out: &mut [i16],
    input: &[i16],
    b: &[i16],
    len: usize,
    d: usize,
) {
    assert!(d >= 6 && (d & 1) == 0 && d <= len && d <= crate::silk::define::MAX_LPC_ORDER);
    let out = &mut out[..len];
    let input = &input[..len];
    out[..d].fill(0);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_lpc_analysis_filter_avx2(avx2, out, input, &b[..d]);
        return;
    }
    crate::silk::sigproc_fix::silk_lpc_analysis_filter(out, input, b, len, d, 0);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_lpc_analysis_filter_avx2(simd: Avx2, out: &mut [i16], input: &[i16], b: &[i16]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let d = b.len();
        let len = out.len();
        let mut bv = [_mm256_setzero_si256(); crate::silk::define::MAX_LPC_ORDER];
        for k in 0..d {
            bv[k] = _mm256_set1_epi32(b[k] as i32);
        }
        let ones = _mm256_set1_epi32(1);
        let mut ix = d;
        while ix + 8 <= len {
            let mut acc = _mm256_setzero_si256();
            for k in 0..d {
                let x16: __m128i = i16x8::from_slice(simd, &input[ix - 1 - k..ix + 7 - k]).into();
                let x32 = _mm256_cvtepi16_epi32(x16);
                acc = _mm256_add_epi32(acc, _mm256_mullo_epi32(x32, bv[k]));
            }
            let cur16: __m128i = i16x8::from_slice(simd, &input[ix..ix + 8]).into();
            let cur32 = _mm256_slli_epi32(_mm256_cvtepi16_epi32(cur16), 12);
            let out32 = _mm256_sub_epi32(cur32, acc);
            let rnd = _mm256_srai_epi32(_mm256_add_epi32(_mm256_srai_epi32(out32, 11), ones), 1);
            let lo = _mm256_castsi256_si128(rnd);
            let hi = _mm256_extracti128_si256::<1>(rnd);
            let packed: i16x8<Avx2> = _mm_packs_epi32(lo, hi).simd_into(simd);
            packed.store_slice(&mut out[ix..ix + 8]);
            ix += 8;
        }
        while ix < len {
            let mut s = 0i32;
            for k in 0..d {
                s = s.wrapping_add((input[ix - 1 - k] as i32).wrapping_mul(b[k] as i32));
            }
            let out32_q12 = ((input[ix] as i32) << 12).wrapping_sub(s);
            out[ix] = crate::silk::macros::silk_sat16(crate::silk::macros::silk_rshift_round(
                out32_q12, 12,
            )) as i16;
            ix += 1;
        }
    }
);

/// Vectorized `silk_pitch_xcorr` (`i16` x `i16` -> wrapping `i32` across `max_pitch` lags).
#[inline]
pub fn silk_pitch_xcorr_i16(x: &[i16], y: &[i16], xcorr: &mut [i32], len: usize, max_pitch: usize) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_pitch_xcorr_i16_avx2(avx2, &x[..len], y, &mut xcorr[..max_pitch]);
        return;
    }
    crate::silk::sigproc_fix::silk_pitch_xcorr(x, y, xcorr, len, max_pitch);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_pitch_xcorr_i16_avx2(simd: Avx2, x: &[i16], y: &[i16], xcorr: &mut [i32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let len = x.len();
        let max_pitch = xcorr.len();
        let y_len = y.len();
        let hsum32 = |v: __m256i| -> i32 {
            let lo = _mm256_castsi256_si128(v);
            let hi = _mm256_extracti128_si256::<1>(v);
            let s = _mm_add_epi32(lo, hi);
            let s = _mm_add_epi32(s, _mm_unpackhi_epi64(s, s));
            let s = _mm_add_epi32(s, _mm_shuffle_epi32::<0x01>(s));
            _mm_cvtsi128_si32(s)
        };
        let len16 = len & !15;
        let mut i = 0;
        while i + 4 <= max_pitch && y_len >= i + len + 3 {
            let mut a0 = _mm256_setzero_si256();
            let mut a1 = _mm256_setzero_si256();
            let mut a2 = _mm256_setzero_si256();
            let mut a3 = _mm256_setzero_si256();
            let yw = &y[i..i + len + 3];
            let mut j = 0;
            while j < len16 {
                let xv: __m256i = i16x16::from_slice(simd, &x[j..j + 16]).into();
                let y0: __m256i = i16x16::from_slice(simd, &yw[j..j + 16]).into();
                let y1: __m256i = i16x16::from_slice(simd, &yw[j + 1..j + 17]).into();
                let y2: __m256i = i16x16::from_slice(simd, &yw[j + 2..j + 18]).into();
                let y3: __m256i = i16x16::from_slice(simd, &yw[j + 3..j + 19]).into();
                a0 = _mm256_add_epi32(a0, _mm256_madd_epi16(xv, y0));
                a1 = _mm256_add_epi32(a1, _mm256_madd_epi16(xv, y1));
                a2 = _mm256_add_epi32(a2, _mm256_madd_epi16(xv, y2));
                a3 = _mm256_add_epi32(a3, _mm256_madd_epi16(xv, y3));
                j += 16;
            }
            let mut s0 = hsum32(a0);
            let mut s1 = hsum32(a1);
            let mut s2 = hsum32(a2);
            let mut s3 = hsum32(a3);
            while j < len {
                let xj = x[j] as i32;
                s0 = s0.wrapping_add(xj.wrapping_mul(yw[j] as i32));
                s1 = s1.wrapping_add(xj.wrapping_mul(yw[j + 1] as i32));
                s2 = s2.wrapping_add(xj.wrapping_mul(yw[j + 2] as i32));
                s3 = s3.wrapping_add(xj.wrapping_mul(yw[j + 3] as i32));
                j += 1;
            }
            xcorr[i] = s0;
            xcorr[i + 1] = s1;
            xcorr[i + 2] = s2;
            xcorr[i + 3] = s3;
            i += 4;
        }
        while i < max_pitch {
            let avail = len.min(y_len.saturating_sub(i));
            let avail16 = avail & !15;
            let mut acc = _mm256_setzero_si256();
            let mut j = 0;
            while j < avail16 {
                let xv: __m256i = i16x16::from_slice(simd, &x[j..j + 16]).into();
                let yv: __m256i = i16x16::from_slice(simd, &y[i + j..i + j + 16]).into();
                acc = _mm256_add_epi32(acc, _mm256_madd_epi16(xv, yv));
                j += 16;
            }
            let mut s = hsum32(acc);
            while j < avail {
                s = s.wrapping_add((x[j] as i32).wrapping_mul(y[i + j] as i32));
                j += 1;
            }
            xcorr[i] = s;
            i += 1;
        }
    }
);

/// Exact `i64` sum of squares of `x[..]` (`sum_{i} (x[i] as i64)^2`), safe even for `i16::MIN`.
#[inline]
pub fn silk_sum_sqr_i64(x: &[i16]) -> i64 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return silk_sum_sqr_i64_avx2(avx2, x);
    }
    let mut sum = 0i64;
    for &s in x {
        let v = s as i64;
        sum += v * v;
    }
    sum
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_sum_sqr_i64_avx2(simd: Avx2, x: &[i16]) -> i64 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let zero = _mm256_setzero_si256();
        let mut acc = _mm256_setzero_si256();
        let (chunks, rem) = x.as_chunks::<16>();
        for ch in chunks {
            let v: __m256i = i16x16::from_slice(simd, ch).into();
            // Unsigned pair-sums in 0..=2^31; zero-extend u32 -> u64 to avoid sign wrap on i16::MIN.
            let p = _mm256_madd_epi16(v, v);
            let lo = _mm256_unpacklo_epi32(p, zero);
            let hi = _mm256_unpackhi_epi32(p, zero);
            acc = _mm256_add_epi64(acc, _mm256_add_epi64(lo, hi));
        }
        let lo = _mm256_castsi256_si128(acc);
        let hi = _mm256_extracti128_si256::<1>(acc);
        let s = _mm_add_epi64(lo, hi);
        let s_hi = _mm_unpackhi_epi64(s, s);
        let tot = _mm_add_epi64(s, s_hi);
        let mut sum = (_mm_cvtsi128_si32(tot) as u32 as u64
            | ((_mm_extract_epi32::<1>(tot) as u32 as u64) << 32)) as i64;
        for &v in rem {
            let s = v as i64;
            sum += s * s;
        }
        sum
    }
);

/// Exact `i64` inner product of `a[..n]` and `b[..n]` (`sum_{i} a[i] as i64 * b[i] as i64`).
#[inline]
pub fn silk_inner_prod16_i64(a: &[i16], b: &[i16]) -> i64 {
    let n = a.len().min(b.len());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return silk_inner_prod16_i64_avx2(avx2, &a[..n], &b[..n]);
    }
    let mut sum = 0i64;
    for (&x, &y) in a[..n].iter().zip(&b[..n]) {
        sum += (x as i64) * (y as i64);
    }
    sum
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_inner_prod16_i64_avx2(simd: Avx2, a: &[i16], b: &[i16]) -> i64 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        // Use i32*i32 -> i64 via pmuldq (4 lanes/vec) or i16->i32 mul + sign-extend.
        // Each single product a[i]*b[i] is in [-2^30+2^15, 2^30], so summing two
        // products in i32 cannot wrap EXCEPT (-32768)*(-32768)*2 = 2^31.
        // Using cvtepi16_epi32 + mullo_epi32 produces exact signed i32 products in [-2^30+2^15, 2^30],
        // which safely sign-extend to i64 with zero overflow!
        let mut acc = _mm256_setzero_si256();
        let (ac, ar) = a.as_chunks::<8>();
        let (bc, br) = b.as_chunks::<8>();
        for (av, bv) in ac.iter().zip(bc) {
            let va = _mm256_cvtepi16_epi32(i16x8::from_slice(simd, av).into());
            let vb = _mm256_cvtepi16_epi32(i16x8::from_slice(simd, bv).into());
            let p = _mm256_mullo_epi32(va, vb);
            let lo = _mm256_cvtepi32_epi64(_mm256_castsi256_si128(p));
            let hi = _mm256_cvtepi32_epi64(_mm256_extracti128_si256::<1>(p));
            acc = _mm256_add_epi64(acc, _mm256_add_epi64(lo, hi));
        }
        let lo = _mm256_castsi256_si128(acc);
        let hi = _mm256_extracti128_si256::<1>(acc);
        let s = _mm_add_epi64(lo, hi);
        let s_hi = _mm_unpackhi_epi64(s, s);
        let tot = _mm_add_epi64(s, s_hi);
        let mut sum = (_mm_cvtsi128_si32(tot) as u32 as u64
            | ((_mm_extract_epi32::<1>(tot) as u32 as u64) << 32)) as i64;
        for (&x, &y) in ar.iter().zip(br) {
            sum += (x as i64) * (y as i64);
        }
        sum
    }
);

/// Vectorized SILK stereo mid/side conversion:
/// `x1[n] = rshift_round(x1[n] + x2[n], 1)`, `side[n] = sat16(rshift_round(x1[n] - x2[n], 1))`.
#[inline]
pub fn silk_stereo_lr_to_ms_basic(x1: &mut [i16], x2: &[i16], side: &mut [i16]) {
    let n = x1.len().min(x2.len()).min(side.len());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_stereo_lr_to_ms_basic_avx2(avx2, &mut x1[..n], &x2[..n], &mut side[..n]);
        return;
    }
    for i in 0..n {
        let sum = x1[i] as i32 + x2[i] as i32;
        let diff = x1[i] as i32 - x2[i] as i32;
        x1[i] = crate::silk::macros::silk_rshift_round(sum, 1) as i16;
        side[i] =
            crate::silk::macros::silk_sat16(crate::silk::macros::silk_rshift_round(diff, 1)) as i16;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_stereo_lr_to_ms_basic_avx2(simd: Avx2, x1: &mut [i16], x2: &[i16], side: &mut [i16]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let ones = _mm256_set1_epi32(1);
        let n = x1.len();
        let mut i = 0;
        while i + 8 <= n {
            let l = _mm256_cvtepi16_epi32(i16x8::from_slice(simd, &x1[i..i + 8]).into());
            let r = _mm256_cvtepi16_epi32(i16x8::from_slice(simd, &x2[i..i + 8]).into());
            let sum = _mm256_srai_epi32(_mm256_add_epi32(_mm256_add_epi32(l, r), ones), 1);
            let diff = _mm256_srai_epi32(_mm256_add_epi32(_mm256_sub_epi32(l, r), ones), 1);
            let mid16: i16x8<Avx2> = _mm_packs_epi32(
                _mm256_castsi256_si128(sum),
                _mm256_extracti128_si256::<1>(sum),
            )
            .simd_into(simd);
            let side16: i16x8<Avx2> = _mm_packs_epi32(
                _mm256_castsi256_si128(diff),
                _mm256_extracti128_si256::<1>(diff),
            )
            .simd_into(simd);
            mid16.store_slice(&mut x1[i..i + 8]);
            side16.store_slice(&mut side[i..i + 8]);
            i += 8;
        }
        while i < n {
            let sum = x1[i] as i32 + x2[i] as i32;
            let diff = x1[i] as i32 - x2[i] as i32;
            x1[i] = crate::silk::macros::silk_rshift_round(sum, 1) as i16;
            side[i] =
                crate::silk::macros::silk_sat16(crate::silk::macros::silk_rshift_round(diff, 1))
                    as i16;
            i += 1;
        }
    }
);

/// Vectorized SILK stereo 3-tap LP/HP split:
/// `lp[n] = rshift_round(s[n] + 2*s[n+1] + s[n+2], 2)`, `hp[n] = s[n+1] - lp[n]`.
#[inline]
pub fn silk_stereo_lphp_split(s: &[i16], lp: &mut [i16], hp: &mut [i16]) {
    let n = lp.len().min(hp.len());
    assert!(s.len() >= n + 2, "silk_stereo_lphp_split input too short");
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        silk_stereo_lphp_split_avx2(avx2, s, &mut lp[..n], &mut hp[..n]);
        return;
    }
    for i in 0..n {
        let sum = crate::silk::macros::silk_rshift_round(
            (s[i] as i32 + s[i + 2] as i32) + ((s[i + 1] as i32) << 1),
            2,
        );
        lp[i] = sum as i16;
        hp[i] = (s[i + 1] as i32 - sum) as i16;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn silk_stereo_lphp_split_avx2(simd: Avx2, s: &[i16], lp: &mut [i16], hp: &mut [i16]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let twos = _mm256_set1_epi32(2);
        let n = lp.len();
        let mut i = 0;
        while i + 8 <= n {
            let s0 = _mm256_cvtepi16_epi32(i16x8::from_slice(simd, &s[i..i + 8]).into());
            let s1 = _mm256_cvtepi16_epi32(i16x8::from_slice(simd, &s[i + 1..i + 9]).into());
            let s2 = _mm256_cvtepi16_epi32(i16x8::from_slice(simd, &s[i + 2..i + 10]).into());
            let sum = _mm256_srai_epi32(
                _mm256_add_epi32(
                    _mm256_add_epi32(_mm256_add_epi32(s0, s2), _mm256_slli_epi32(s1, 1)),
                    twos,
                ),
                2,
            );
            let diff = _mm256_sub_epi32(s1, sum);
            let lp16: i16x8<Avx2> = _mm_packs_epi32(
                _mm256_castsi256_si128(sum),
                _mm256_extracti128_si256::<1>(sum),
            )
            .simd_into(simd);
            let hp16: i16x8<Avx2> = _mm_packs_epi32(
                _mm256_castsi256_si128(diff),
                _mm256_extracti128_si256::<1>(diff),
            )
            .simd_into(simd);
            lp16.store_slice(&mut lp[i..i + 8]);
            hp16.store_slice(&mut hp[i..i + 8]);
            i += 8;
        }
        while i < n {
            let sum = crate::silk::macros::silk_rshift_round(
                (s[i] as i32 + s[i + 2] as i32) + ((s[i + 1] as i32) << 1),
                2,
            );
            lp[i] = sum as i16;
            hp[i] = (s[i + 1] as i32 - sum) as i16;
            i += 1;
        }
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    struct Lcg(u32);
    impl Lcg {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }
        fn f32(&mut self) -> f32 {
            let u = (self.next_u32() >> 9) as f32 / (1u32 << 23) as f32;
            u.mul_add(2.0, -1.0)
        }
        fn i16(&mut self) -> i16 {
            (self.next_u32() >> 16) as i16
        }
        fn i32(&mut self) -> i32 {
            self.next_u32() as i32
        }
        fn i8(&mut self) -> i8 {
            (self.next_u32() >> 24) as i8
        }
    }

    fn assert_f32_bits_eq(got: &[f32], want: &[f32], ctx: &str) {
        assert_eq!(got.len(), want.len(), "{ctx}: len mismatch");
        for (i, (&a, &b)) in got.iter().zip(want).enumerate() {
            assert_eq!(a.to_bits(), b.to_bits(), "{ctx}[{i}]: got={a} want={b}");
        }
    }

    #[test]
    fn silk_float_simd_kernels_match_scalar_bitexact() {
        let mut rng = Lcg(0x1357_9BDF);
        for &n in &[0usize, 1, 3, 4, 5, 7, 8, 11, 16, 33, 80] {
            let a: Vec<f32> = (0..n).map(|_| rng.f32() * 100.0).collect();
            let b: Vec<f32> = (0..n).map(|_| rng.f32() * 100.0).collect();

            assert_eq!(
                silk_energy_flp_simd(&a).to_bits(),
                silk_energy_flp_scalar(&a).to_bits(),
                "silk_energy_flp n={n}"
            );
            assert_eq!(
                silk_inner_product_flp_c_simd(&a, &b).to_bits(),
                silk_inner_product_flp_c_scalar(&a, &b).to_bits(),
                "silk_inner_product_flp_c n={n}"
            );

            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if let Some(avx2) = crate::arch::cpu_avx2() {
                let got = silk_inner_product_flp_avx2(avx2, &a, &b);
                let mut acc1 = [0.0f64; 4];
                let mut acc2 = [0.0f64; 4];
                let mut i = 0;
                while i + 8 <= n {
                    for k in 0..4 {
                        acc1[k] = f64::from(a[i + k]).mul_add(f64::from(b[i + k]), acc1[k]);
                        acc2[k] = f64::from(a[i + 4 + k]).mul_add(f64::from(b[i + 4 + k]), acc2[k]);
                    }
                    i += 8;
                }
                if i + 4 <= n {
                    for k in 0..4 {
                        acc1[k] = f64::from(a[i + k]).mul_add(f64::from(b[i + k]), acc1[k]);
                    }
                    i += 4;
                }
                let s = core::array::from_fn::<f64, 4, _>(|k| acc1[k] + acc2[k]);
                let mut want = (s[0] + s[2]) + (s[1] + s[3]);
                #[expect(clippy::suboptimal_flops, reason = "reference non-fused tail")]
                while i < n {
                    want += f64::from(a[i]) * f64::from(b[i]);
                    i += 1;
                }
                assert_eq!(
                    got.to_bits(),
                    want.to_bits(),
                    "silk_inner_product_flp_avx2 n={n}"
                );
            }

            let mut va = a.clone();
            let mut vb = a.clone();
            silk_scale_vector_simd(&mut va, 0.625);
            for v in &mut vb {
                *v *= 0.625;
            }
            assert_f32_bits_eq(&va, &vb, "silk_scale_vector_simd");

            let x16: Vec<i16> = (0..n).map(|_| rng.i16()).collect();
            let mut fg = vec![0.0f32; n];
            let mut fw = vec![0.0f32; n];
            silk_short2float_simd(&mut fg, &x16);
            for (d, &s) in fw.iter_mut().zip(&x16) {
                *d = f32::from(s);
            }
            assert_f32_bits_eq(&fg, &fw, "silk_short2float_simd");
        }

        // LPC & LTP analysis filters and warped autocorrelation.
        for &len in &[16usize, 23, 80] {
            let s: Vec<f32> = (0..len).map(|_| rng.f32()).collect();
            let c10: [f32; 10] = core::array::from_fn(|_| rng.f32() * 0.25);
            let mut r_got = vec![0.0f32; len];
            let mut r_want = vec![0.0f32; len];
            silk_lpc_filter_flp(&mut r_got, &c10, &s, len);
            #[expect(clippy::suboptimal_flops, reason = "reference non-fused LPC filter")]
            for ix in 10..len {
                let mut pred = s[ix - 1] * c10[0];
                for j in 1..10 {
                    pred += s[ix - 1 - j] * c10[j];
                }
                r_want[ix] = s[ix] - pred;
            }
            assert_f32_bits_eq(&r_got, &r_want, "silk_lpc_filter_flp<10>");

            let c16: [f32; 16] = core::array::from_fn(|_| rng.f32() * 0.25);
            silk_lpc_filter_flp(&mut r_got, &c16, &s, len);
            r_want.fill(0.0);
            #[expect(clippy::suboptimal_flops, reason = "reference non-fused LPC filter")]
            for ix in 16..len {
                let mut pred = s[ix - 1] * c16[0];
                for j in 1..16 {
                    pred += s[ix - 1 - j] * c16[j];
                }
                r_want[ix] = s[ix] - pred;
            }
            assert_f32_bits_eq(&r_got, &r_want, "silk_lpc_filter_flp<16>");
        }

        for &n in &[1usize, 7, 8, 17, 80] {
            let x_cur: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let x_lag: Vec<f32> = (0..n + 4).map(|_| rng.f32()).collect();
            let btmp: [f32; LTP_ORDER] = core::array::from_fn(|_| rng.f32() * 0.25);
            let mut got = vec![0.0f32; n];
            let mut want = vec![0.0f32; n];
            silk_ltp_subfr_filter_flp(&mut got, &x_cur, &x_lag, &btmp, 1.25);
            #[expect(clippy::suboptimal_flops, reason = "reference non-fused LTP filter")]
            for i in 0..n {
                let mut v = x_cur[i];
                for j in 0..LTP_ORDER {
                    v -= btmp[j] * x_lag[i + 4 - j];
                }
                want[i] = v * 1.25;
            }
            assert_f32_bits_eq(&got, &want, "silk_ltp_subfr_filter_flp");
        }

        for &order in &[12usize, 16, 20, 24] {
            let inp: Vec<f32> = (0..120).map(|_| rng.f32()).collect();
            let mut got = [0.0f32; MAX_SHAPE_LPC_ORDER + 1];
            let mut want = [0.0f32; MAX_SHAPE_LPC_ORDER + 1];
            silk_warped_autocorr_flp_simd(&mut got, &inp, 0.125, order);
            let mut state = [0.0f64; MAX_SHAPE_LPC_ORDER + 1];
            let mut corr = [0.0f64; MAX_SHAPE_LPC_ORDER + 1];
            #[expect(
                clippy::suboptimal_flops,
                reason = "reference non-fused warped autocorr"
            )]
            for &sample in &inp {
                let mut tmp1 = f64::from(sample);
                for i in (0..order).step_by(2) {
                    let tmp2 = state[i] + 0.125 * (state[i + 1] - tmp1);
                    state[i] = tmp1;
                    corr[i] += state[0] * tmp1;
                    tmp1 = state[i + 1] + 0.125 * (state[i + 2] - tmp2);
                    state[i + 1] = tmp2;
                    corr[i + 1] += state[0] * tmp2;
                }
                state[order] = tmp1;
                corr[order] += state[0] * tmp1;
            }
            for i in 0..=order {
                want[i] = corr[i] as f32;
            }
            assert_f32_bits_eq(
                &got[..=order],
                &want[..=order],
                "silk_warped_autocorr_flp_simd",
            );
        }
    }

    #[test]
    fn silk_fixed_simd_kernels_match_scalar_and_edge_cases() {
        let mut rng = Lcg(0x2468_ACE0);
        // VAD energy: sum_i ((x[i] >> 3)^2), including all-i16::MIN (80 * 4096^2 = 1342177280).
        let min_vec = vec![i16::MIN; 80];
        let mut sat_want = 0i32;
        for &s in &min_vec {
            let t = i32::from(s >> 3);
            sat_want = silk_smlabb(sat_want, t, t);
        }
        assert_eq!(silk_vad_subframe_energy(&min_vec), sat_want);
        for &n in &[0usize, 1, 7, 16, 33, 80] {
            let x: Vec<i16> = (0..n).map(|_| rng.i16()).collect();
            let mut want = 0i32;
            for &s in &x {
                let t = i32::from(s >> 3);
                want = silk_smlabb(want, t, t);
            }
            assert_eq!(silk_vad_subframe_energy(&x), want, "vad energy n={n}");
        }

        // VQ WMat EC quad errors.
        let neg_xx: [i32; LTP_ORDER] = core::array::from_fn(|_| rng.i32() >> 8);
        let xx: [i32; LTP_ORDER * LTP_ORDER] = core::array::from_fn(|_| rng.i32() >> 10);
        let rows: [[i8; LTP_ORDER]; 4] =
            core::array::from_fn(|_| core::array::from_fn(|_| rng.i8()));
        let want_vq = core::array::from_fn(|k| silk_vq_wmat_ec_row_scalar(&neg_xx, &xx, &rows[k]));
        assert_eq!(silk_vq_wmat_ec_quad_errors(&neg_xx, &xx, &rows), want_vq);

        // Scaling helpers, LPC i16 filter, pitch xcorr i16, i64 dot products, stereo LR->MS.
        for &n in &[0usize, 1, 7, 8, 9, 17, 64] {
            let x16: Vec<i16> = (0..n).map(|_| rng.i16()).collect();
            let y16: Vec<i16> = (0..n).map(|_| rng.i16()).collect();
            let gain = rng.i32();
            let (mut o1, mut w1) = (vec![0i32; n], vec![0i32; n]);
            silk_scale_i16_smulww(&mut o1, &x16, gain);
            for (d, &s) in w1.iter_mut().zip(&x16) {
                *d = silk_smulww(i32::from(s), gain);
            }
            assert_eq!(o1, w1, "silk_scale_i16_smulww n={n}");

            silk_scale_i16_smulwb(&mut o1, &x16, gain);
            for (d, &s) in w1.iter_mut().zip(&x16) {
                *d = silk_smulwb(gain, i32::from(s));
            }
            assert_eq!(o1, w1, "silk_scale_i16_smulwb n={n}");

            let mut d_got: Vec<i32> = (0..n).map(|_| rng.i32()).collect();
            let mut d_want = d_got.clone();
            silk_scale_i32_smulww_inplace(&mut d_got, gain);
            for v in &mut d_want {
                *v = silk_smulww(*v, gain);
            }
            assert_eq!(d_got, d_want, "silk_scale_i32_smulww_inplace n={n}");

            let sum_want: i64 = x16.iter().map(|&v| i64::from(v) * i64::from(v)).sum();
            assert_eq!(silk_sum_sqr_i64(&x16), sum_want, "silk_sum_sqr_i64 n={n}");
            let prod_want: i64 = x16
                .iter()
                .zip(&y16)
                .map(|(&a, &b)| i64::from(a) * i64::from(b))
                .sum();
            assert_eq!(
                silk_inner_prod16_i64(&x16, &y16),
                prod_want,
                "silk_inner_prod16_i64 n={n}"
            );

            let mut m_got = x16.clone();
            let mut m_want = x16.clone();
            let mut s_got = vec![0i16; n];
            let mut s_want = vec![0i16; n];
            silk_stereo_lr_to_ms_basic(&mut m_got, &y16, &mut s_got);
            for i in 0..n {
                let sum = i32::from(m_want[i]) + i32::from(y16[i]);
                let diff = i32::from(m_want[i]) - i32::from(y16[i]);
                m_want[i] = crate::silk::macros::silk_rshift_round(sum, 1) as i16;
                s_want[i] = crate::silk::macros::silk_sat16(crate::silk::macros::silk_rshift_round(
                    diff, 1,
                )) as i16;
            }
            assert_eq!(m_got, m_want, "stereo basic mid n={n}");
            assert_eq!(s_got, s_want, "stereo basic side n={n}");

            let sp: Vec<i16> = (0..n + 2).map(|_| rng.i16()).collect();
            let (mut lpg, mut hpg) = (vec![0i16; n], vec![0i16; n]);
            let (mut lpw, mut hpw) = (vec![0i16; n], vec![0i16; n]);
            silk_stereo_lphp_split(&sp, &mut lpg, &mut hpg);
            for i in 0..n {
                let sum = crate::silk::macros::silk_rshift_round(
                    (i32::from(sp[i]) + i32::from(sp[i + 2])) + (i32::from(sp[i + 1]) << 1),
                    2,
                );
                lpw[i] = sum as i16;
                hpw[i] = (i32::from(sp[i + 1]) - sum) as i16;
            }
            assert_eq!(lpg, lpw, "stereo lphp lp n={n}");
            assert_eq!(hpg, hpw, "stereo lphp hp n={n}");
        }

        // Extreme i16::MIN / i16::MAX overflow & saturation edge cases (including upstream 212d66c).
        let ext_min = [i16::MIN; 32];
        assert_eq!(silk_sum_sqr_i64(&ext_min), 32 * 32768 * 32768);
        assert_eq!(
            silk_inner_prod16_i64(&ext_min, &ext_min),
            32 * 32768 * 32768
        );
        let mut ext_l = [
            i16::MAX,
            i16::MIN,
            i16::MAX,
            i16::MIN,
            0,
            -1,
            1,
            -32768,
            32767,
        ];
        let ext_r = [
            i16::MIN,
            i16::MAX,
            i16::MAX,
            i16::MIN,
            0,
            1,
            -1,
            32767,
            -32768,
        ];
        let mut ext_l_w = ext_l;
        let (mut ext_s_g, mut ext_s_w) = ([0i16; 9], [0i16; 9]);
        silk_stereo_lr_to_ms_basic(&mut ext_l, &ext_r, &mut ext_s_g);
        for i in 0..9 {
            ext_l_w[i] = crate::silk::macros::silk_rshift_round(
                i32::from(ext_l_w[i]) + i32::from(ext_r[i]),
                1,
            ) as i16;
            ext_s_w[i] = crate::silk::macros::silk_sat16(crate::silk::macros::silk_rshift_round(
                i32::from(
                    [
                        i16::MAX,
                        i16::MIN,
                        i16::MAX,
                        i16::MIN,
                        0,
                        -1,
                        1,
                        -32768,
                        32767,
                    ][i],
                ) - i32::from(ext_r[i]),
                1,
            )) as i16;
        }
        assert_eq!(ext_l, ext_l_w);
        assert_eq!(ext_s_g, ext_s_w);

        // LPC analysis filter i16 (orders 10, 16) + pitch_xcorr i16.
        for &d in &[10usize, 16] {
            let len = 45usize;
            let s: Vec<i16> = (0..len).map(|_| rng.i16()).collect();
            let b: Vec<i16> = (0..d).map(|_| rng.i16() >> 2).collect();
            let mut got = vec![0i16; len];
            let mut want = vec![0i16; len];
            silk_lpc_analysis_filter_i16(&mut got, &s, &b, len, d);
            for ix in d..len {
                let mut out32_q12 = i32::from(s[ix - 1]) * i32::from(b[0]);
                for j in 1..d {
                    out32_q12 = out32_q12.wrapping_add(i32::from(s[ix - 1 - j]) * i32::from(b[j]));
                }
                let out32_q12 = i32::from(s[ix]).wrapping_shl(12).wrapping_sub(out32_q12);
                let out32 = ((out32_q12 >> 11) + 1) >> 1;
                want[ix] = crate::silk::macros::silk_sat16(out32) as i16;
            }
            assert_eq!(got, want, "silk_lpc_analysis_filter_i16 d={d}");
        }

        for &len in &[1usize, 7, 16, 45] {
            for &lags in &[1usize, 3, 4, 9, 20] {
                let x: Vec<i16> = (0..len).map(|_| rng.i16() >> 3).collect();
                let y: Vec<i16> = (0..len + lags).map(|_| rng.i16() >> 3).collect();
                let mut got = vec![0i32; lags];
                let mut want = vec![0i32; lags];
                silk_pitch_xcorr_i16(&x, &y, &mut got, len, lags);
                for lag in 0..lags {
                    let mut sum = 0i32;
                    for j in 0..len {
                        sum = sum.wrapping_add(i32::from(x[j]) * i32::from(y[lag + j]));
                    }
                    want[lag] = sum;
                }
                assert_eq!(got, want, "silk_pitch_xcorr_i16 len={len} lags={lags}");
            }
        }
    }
}
