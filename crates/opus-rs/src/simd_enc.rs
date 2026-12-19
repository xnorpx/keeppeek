//! Safe `fearless_simd` kernels for the Opus and CELT encoder hot paths.
//!
//! Every kernel matches C `libopus` floating-point rounding order so encoder
//! output remains bit-exact across `Scalar`, `Sse2`, `Sse4_1`, and `Avx2`.

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
use fearless_simd::{f32x4, prelude::*};

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use fearless_simd::{Avx2, Sse2, f32x8};

#[cfg(target_arch = "aarch64")]
use fearless_simd::Neon;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use fearless_simd::WasmSimd128;

/// Computes `K` inner products matching C `celt_inner_prod_sse` / `dual_inner_prod_sse`:
/// four-lane non-fused IEEE-754 `mul` + `add`, folded as `(s0 + s2) + (s1 + s3)`,
/// followed by the scalar remainder in order.
#[inline]
pub fn inner_prods_sse<const K: usize>(x: &[f32], ys: [&[f32]; K], n: usize) -> [f32; K] {
    let x = &x[..n];
    let ys = ys.map(|y| &y[..n]);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            return inner_prods_sse_avx2(avx2, x, ys);
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            return inner_prods_sse_sse2(sse2, x, ys);
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        return inner_prods_sse_neon(neon, x, ys);
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        return inner_prods_sse_wasm(simd128, x, ys);
    }
    inner_prods_sse_fallback(x, ys)
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn inner_prods_sse_generic<S: fearless_simd::Simd, const K: usize>(
    simd: S,
    x: &[f32],
    ys: [&[f32]; K],
) -> [f32; K] {
    let n = x.len();
    let j = n & !3;
    let mut acc = [f32x4::splat(simd, 0.0); K];
    let mut i = 0;
    while i < j {
        let vx = f32x4::from_slice(simd, &x[i..i + 4]);
        for k in 0..K {
            let vy = f32x4::from_slice(simd, &ys[k][i..i + 4]);
            acc[k] += vx * vy;
        }
        i += 4;
    }
    let mut out = [0.0f32; K];
    for k in 0..K {
        let s = acc[k].to_array();
        let mut sum = (s[0] + s[2]) + (s[1] + s[3]);
        for idx in j..n {
            sum += x[idx] * ys[k][idx];
        }
        out[k] = sum;
    }
    out
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn inner_prods_sse_avx2<const K: usize>(simd: Avx2, x: &[f32], ys: [&[f32]; K]) -> [f32; K] {
        inner_prods_sse_generic(simd, x, ys)
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn inner_prods_sse_sse2<const K: usize>(simd: Sse2, x: &[f32], ys: [&[f32]; K]) -> [f32; K] {
        inner_prods_sse_generic(simd, x, ys)
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn inner_prods_sse_neon<const K: usize>(simd: Neon, x: &[f32], ys: [&[f32]; K]) -> [f32; K] {
        inner_prods_sse_generic(simd, x, ys)
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn inner_prods_sse_wasm<const K: usize>(
        simd: WasmSimd128,
        x: &[f32],
        ys: [&[f32]; K],
    ) -> [f32; K] {
        inner_prods_sse_generic(simd, x, ys)
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn inner_prods_sse_fallback<const K: usize>(x: &[f32], ys: [&[f32]; K]) -> [f32; K] {
    let n = x.len();
    let j = n & !3;
    let mut lanes = [[0.0f32; 4]; K];
    for (b, xb) in x[..j].as_chunks::<4>().0.iter().enumerate() {
        for k in 0..K {
            let yb = &ys[k][4 * b..4 * b + 4];
            for l in 0..4 {
                lanes[k][l] += xb[l] * yb[l];
            }
        }
    }
    let mut out = [0.0f32; K];
    for k in 0..K {
        let s = lanes[k];
        let mut sum = (s[0] + s[2]) + (s[1] + s[3]);
        for idx in j..n {
            sum += x[idx] * ys[k][idx];
        }
        out[k] = sum;
    }
    out
}

/// Computes `celt_fir` for all whole groups of four outputs inside one SIMD call.
/// Matches libopus `celt_fir_c` with `xcorr_kernel_sse` (for `sse == true`) or
/// scalar sequential sums (for `sse == false`).
#[inline]
pub fn celt_fir_groups(x: &[f32], rnum: &[f32], y: &mut [f32], sse: bool) {
    let groups = y.len() & !3;
    if groups == 0 {
        return;
    }
    let y = &mut y[..groups];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            if sse {
                celt_fir_groups_avx2_sse(avx2, x, rnum, y);
            } else {
                celt_fir_groups_avx2_scalar(avx2, x, rnum, y);
            }
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            if sse {
                celt_fir_groups_sse2_sse(sse2, x, rnum, y);
            } else {
                celt_fir_groups_sse2_scalar(sse2, x, rnum, y);
            }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        if sse {
            celt_fir_groups_neon_sse(neon, x, rnum, y);
        } else {
            celt_fir_groups_neon_scalar(neon, x, rnum, y);
        }
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        if sse {
            celt_fir_groups_wasm_sse(simd128, x, rnum, y);
        } else {
            celt_fir_groups_wasm_scalar(simd128, x, rnum, y);
        }
        return;
    }
    celt_fir_groups_fallback(x, rnum, y, sse);
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
fn celt_fir_groups_generic<S: fearless_simd::Simd, const SSE: bool>(
    simd: S,
    x: &[f32],
    rnum: &[f32],
    y: &mut [f32],
) {
    let ord = rnum.len();
    let groups = y.len();
    assert!(x.len() >= ord + groups, "celt_fir input too short");
    let mut i = 0;
    while i < groups {
        let mut even = f32x4::from_slice(simd, &x[ord + i..ord + i + 4]);
        let xw = &x[i..i + ord + 3];
        if SSE {
            let mut odd = f32x4::splat(simd, 0.0);
            let mut j = 0;
            while j + 2 <= ord {
                let y0 = f32x4::from_slice(simd, &xw[j..j + 4]);
                let y1 = f32x4::from_slice(simd, &xw[j + 1..j + 5]);
                even += f32x4::splat(simd, rnum[j]) * y0;
                odd += f32x4::splat(simd, rnum[j + 1]) * y1;
                j += 2;
            }
            if j < ord {
                let y0 = f32x4::from_slice(simd, &xw[j..j + 4]);
                even += f32x4::splat(simd, rnum[j]) * y0;
            }
            (even + odd).store_slice(&mut y[i..i + 4]);
        } else {
            for (j, &r) in rnum.iter().enumerate() {
                let y0 = f32x4::from_slice(simd, &xw[j..j + 4]);
                even += f32x4::splat(simd, r) * y0;
            }
            even.store_slice(&mut y[i..i + 4]);
        }
        i += 4;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_fir_groups_avx2_sse(simd: Avx2, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<Avx2, true>(simd, x, rnum, y);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_fir_groups_avx2_scalar(simd: Avx2, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<Avx2, false>(simd, x, rnum, y);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_fir_groups_sse2_sse(simd: Sse2, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<Sse2, true>(simd, x, rnum, y);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_fir_groups_sse2_scalar(simd: Sse2, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<Sse2, false>(simd, x, rnum, y);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn celt_fir_groups_neon_sse(simd: Neon, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<Neon, true>(simd, x, rnum, y);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn celt_fir_groups_neon_scalar(simd: Neon, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<Neon, false>(simd, x, rnum, y);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn celt_fir_groups_wasm_sse(simd: WasmSimd128, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<WasmSimd128, true>(simd, x, rnum, y);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn celt_fir_groups_wasm_scalar(simd: WasmSimd128, x: &[f32], rnum: &[f32], y: &mut [f32]) {
        celt_fir_groups_generic::<WasmSimd128, false>(simd, x, rnum, y);
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn celt_fir_groups_fallback(x: &[f32], rnum: &[f32], y: &mut [f32], sse: bool) {
    let ord = rnum.len();
    for i in (0..y.len()).step_by(4) {
        let mut even = [x[ord + i], x[ord + i + 1], x[ord + i + 2], x[ord + i + 3]];
        if sse {
            let mut odd = [0.0f32; 4];
            let mut j = 0;
            while j + 2 <= ord {
                for k in 0..4 {
                    even[k] += rnum[j] * x[i + j + k];
                    odd[k] += rnum[j + 1] * x[i + j + 1 + k];
                }
                j += 2;
            }
            if j < ord {
                for k in 0..4 {
                    even[k] += rnum[j] * x[i + j + k];
                }
            }
            for k in 0..4 {
                y[i + k] = even[k] + odd[k];
            }
        } else {
            for (j, &r) in rnum.iter().enumerate() {
                for k in 0..4 {
                    even[k] += r * x[i + j + k];
                }
            }
            y[i..i + 4].copy_from_slice(&even);
        }
    }
}

/// Computes `out[i] += sum_j i8_to_f32(weights[j * col_stride + i]) * x[j]`
/// in column order, bit-exact with scalar C `mlp.c::gemm_accum`.
#[inline]
pub fn gemm_accum_simd(
    out: &mut [f32],
    weights: &[i8],
    rows: usize,
    cols: usize,
    col_stride: usize,
    x: &[f32],
) {
    let out = &mut out[..rows];
    let x = &x[..cols];
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            if rows == 32 {
                gemm_accum_32_avx2(avx2, out, weights, col_stride, x);
                return;
            }
            if rows == 24 {
                gemm_accum_24_avx2(avx2, out, weights, col_stride, x);
                return;
            }
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            if rows == 32 {
                gemm_accum_32_sse2(sse2, out, weights, col_stride, x);
                return;
            }
            if rows == 24 {
                gemm_accum_24_sse2(sse2, out, weights, col_stride, x);
                return;
            }
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        if rows == 32 {
            gemm_accum_32_neon(neon, out, weights, col_stride, x);
            return;
        }
        if rows == 24 {
            gemm_accum_24_neon(neon, out, weights, col_stride, x);
            return;
        }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        if rows == 32 {
            gemm_accum_32_wasm(simd128, out, weights, col_stride, x);
            return;
        }
        if rows == 24 {
            gemm_accum_24_wasm(simd128, out, weights, col_stride, x);
            return;
        }
    }
    gemm_accum_scalar(out, weights, col_stride, x);
}

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn gemm_accum_scalar(out: &mut [f32], weights: &[i8], col_stride: usize, x: &[f32]) {
    let rows = out.len();
    for (j, &xj) in x.iter().enumerate() {
        let w = &weights[j * col_stride..j * col_stride + rows];
        for (o, &wv) in out.iter_mut().zip(w) {
            *o += f32::from(wv) * xj;
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
macro_rules! cvt_i8x8_to_f32x8_avx2 {
    ($simd:expr, $w:expr) => {{
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let w: &[i8] = $w;
        let lo = i32::from_le_bytes([w[0] as u8, w[1] as u8, w[2] as u8, w[3] as u8]);
        let hi = i32::from_le_bytes([w[4] as u8, w[5] as u8, w[6] as u8, w[7] as u8]);
        let v128 = _mm_set_epi32(0, 0, hi, lo);
        let vi32 = _mm256_cvtepi8_epi32(v128);
        let out: f32x8<Avx2> = _mm256_cvtepi32_ps(vi32).simd_into($simd);
        out
    }};
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn gemm_accum_32_avx2(
        simd: Avx2,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        let mut o0 = f32x8::from_slice(simd, &out[0..8]);
        let mut o1 = f32x8::from_slice(simd, &out[8..16]);
        let mut o2 = f32x8::from_slice(simd, &out[16..24]);
        let mut o3 = f32x8::from_slice(simd, &out[24..32]);
        for (j, &xj) in x.iter().enumerate() {
            let w = &weights[j * col_stride..j * col_stride + 32];
            let vx = f32x8::splat(simd, xj);
            o0 += cvt_i8x8_to_f32x8_avx2!(simd, &w[0..8]) * vx;
            o1 += cvt_i8x8_to_f32x8_avx2!(simd, &w[8..16]) * vx;
            o2 += cvt_i8x8_to_f32x8_avx2!(simd, &w[16..24]) * vx;
            o3 += cvt_i8x8_to_f32x8_avx2!(simd, &w[24..32]) * vx;
        }
        o0.store_slice(&mut out[0..8]);
        o1.store_slice(&mut out[8..16]);
        o2.store_slice(&mut out[16..24]);
        o3.store_slice(&mut out[24..32]);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn gemm_accum_24_avx2(
        simd: Avx2,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        let mut o0 = f32x8::from_slice(simd, &out[0..8]);
        let mut o1 = f32x8::from_slice(simd, &out[8..16]);
        let mut o2 = f32x8::from_slice(simd, &out[16..24]);
        for (j, &xj) in x.iter().enumerate() {
            let w = &weights[j * col_stride..j * col_stride + 24];
            let vx = f32x8::splat(simd, xj);
            o0 += cvt_i8x8_to_f32x8_avx2!(simd, &w[0..8]) * vx;
            o1 += cvt_i8x8_to_f32x8_avx2!(simd, &w[8..16]) * vx;
            o2 += cvt_i8x8_to_f32x8_avx2!(simd, &w[16..24]) * vx;
        }
        o0.store_slice(&mut out[0..8]);
        o1.store_slice(&mut out[8..16]);
        o2.store_slice(&mut out[16..24]);
    }
);

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
fn gemm_accum_f32x4<S: fearless_simd::Simd, const BLOCKS: usize>(
    simd: S,
    out: &mut [f32],
    weights: &[i8],
    col_stride: usize,
    x: &[f32],
) {
    let rows = BLOCKS * 4;
    let mut acc = [f32x4::splat(simd, 0.0); BLOCKS];
    for (b, a) in acc.iter_mut().enumerate() {
        *a = f32x4::from_slice(simd, &out[4 * b..4 * b + 4]);
    }
    for (j, &xj) in x.iter().enumerate() {
        let w = &weights[j * col_stride..j * col_stride + rows];
        let vx = f32x4::splat(simd, xj);
        for (b, a) in acc.iter_mut().enumerate() {
            let k = 4 * b;
            let vw = f32x4::from_slice(
                simd,
                &[
                    f32::from(w[k]),
                    f32::from(w[k + 1]),
                    f32::from(w[k + 2]),
                    f32::from(w[k + 3]),
                ],
            );
            *a += vw * vx;
        }
    }
    for (b, a) in acc.iter().enumerate() {
        a.store_slice(&mut out[4 * b..4 * b + 4]);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn gemm_accum_32_sse2(
        simd: Sse2,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        gemm_accum_f32x4::<Sse2, 8>(simd, out, weights, col_stride, x);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn gemm_accum_24_sse2(
        simd: Sse2,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        gemm_accum_f32x4::<Sse2, 6>(simd, out, weights, col_stride, x);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn gemm_accum_32_neon(
        simd: Neon,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        gemm_accum_f32x4::<Neon, 8>(simd, out, weights, col_stride, x);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn gemm_accum_24_neon(
        simd: Neon,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        gemm_accum_f32x4::<Neon, 6>(simd, out, weights, col_stride, x);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn gemm_accum_32_wasm(
        simd: WasmSimd128,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        gemm_accum_f32x4::<WasmSimd128, 8>(simd, out, weights, col_stride, x);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn gemm_accum_24_wasm(
        simd: WasmSimd128,
        out: &mut [f32],
        weights: &[i8],
        col_stride: usize,
        x: &[f32],
    ) {
        gemm_accum_f32x4::<WasmSimd128, 6>(simd, out, weights, col_stride, x);
    }
);

/// Accumulates `acc[j] += x[i] * x[i + TONE_LAGS[j]]` over `start..end` for all
/// 8 independent lags in parallel, preserving exact ascending `i` addition order.
#[inline]
pub fn tone_sums_8(acc: &mut [f32; 8], x: &[f32], start: usize, end: usize) {
    if start >= end {
        return;
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        tone_sums_8_avx2(avx2, acc, x, start, end);
        return;
    }
    tone_sums_8_scalar(acc, x, start, end);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn tone_sums_8_avx2(simd: Avx2, acc: &mut [f32; 8], x: &[f32], start: usize, end: usize) {
        assert!(x.len() >= end + 64, "tone_sums_8 slice too short");
        let mut vacc = f32x8::from_slice(simd, acc);
        for i in start..end {
            let w = &x[i..=i + 64];
            let x0 = f32x8::splat(simd, w[0]);
            let lags =
                f32x8::from_slice(simd, &[w[0], w[1], w[2], w[4], w[8], w[16], w[32], w[64]]);
            vacc += x0 * lags;
        }
        vacc.store_slice(acc);
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn tone_sums_8_scalar(acc: &mut [f32; 8], x: &[f32], start: usize, end: usize) {
    const LAGS: [usize; 8] = [0, 1, 2, 4, 8, 16, 32, 64];
    for i in start..end {
        let w = &x[i..=i + 64];
        let x0 = w[0];
        for j in 0..8 {
            acc[j] += x0 * w[LAGS[j]];
        }
    }
}

/// Scales `src[..n]` into `dst[..n]` by `gain` (`dst[i] = src[i] * gain`).
#[inline]
pub fn scale_copy_f32(dst: &mut [f32], src: &[f32], gain: f32) {
    let n = dst.len().min(src.len());
    let (dst, src) = (&mut dst[..n], &src[..n]);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            scale_copy_f32_avx2(avx2, dst, src, gain);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            scale_copy_f32_sse2(sse2, dst, src, gain);
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        scale_copy_f32_neon(neon, dst, src, gain);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        scale_copy_f32_wasm(simd128, dst, src, gain);
        return;
    }
    for (o, &v) in dst.iter_mut().zip(src) {
        *o = v * gain;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_copy_f32_avx2(simd: Avx2, dst: &mut [f32], src: &[f32], gain: f32) {
        let g = f32x8::splat(simd, gain);
        let (dc, dr) = dst.as_chunks_mut::<8>();
        let (sc, sr) = src.as_chunks::<8>();
        for (d, s) in dc.iter_mut().zip(sc) {
            (f32x8::from_slice(simd, s) * g).store_slice(d);
        }
        for (d, &s) in dr.iter_mut().zip(sr) {
            *d = s * gain;
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_copy_f32_sse2(simd: Sse2, dst: &mut [f32], src: &[f32], gain: f32) {
        let g = f32x4::splat(simd, gain);
        let (dc, dr) = dst.as_chunks_mut::<4>();
        let (sc, sr) = src.as_chunks::<4>();
        for (d, s) in dc.iter_mut().zip(sc) {
            (f32x4::from_slice(simd, s) * g).store_slice(d);
        }
        for (d, &s) in dr.iter_mut().zip(sr) {
            *d = s * gain;
        }
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn scale_copy_f32_neon(simd: Neon, dst: &mut [f32], src: &[f32], gain: f32) {
        let g = f32x4::splat(simd, gain);
        let (dc, dr) = dst.as_chunks_mut::<4>();
        let (sc, sr) = src.as_chunks::<4>();
        for (d, s) in dc.iter_mut().zip(sc) {
            (f32x4::from_slice(simd, s) * g).store_slice(d);
        }
        for (d, &s) in dr.iter_mut().zip(sr) {
            *d = s * gain;
        }
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn scale_copy_f32_wasm(simd: WasmSimd128, dst: &mut [f32], src: &[f32], gain: f32) {
        let g = f32x4::splat(simd, gain);
        let (dc, dr) = dst.as_chunks_mut::<4>();
        let (sc, sr) = src.as_chunks::<4>();
        for (d, s) in dc.iter_mut().zip(sc) {
            (f32x4::from_slice(simd, s) * g).store_slice(d);
        }
        for (d, &s) in dr.iter_mut().zip(sr) {
            *d = s * gain;
        }
    }
);

/// Counts elements in `x` where `xv * xv * n < {0.25, 0.0625, 0.015625}`.
#[inline]
pub fn spreading_counts(x: &[f32]) -> [i32; 3] {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return spreading_counts_avx2(avx2, x);
    }
    let nf = x.len() as f32;
    let mut t = [0i32; 3];
    for &xv in x {
        let x2n = xv * xv * nf;
        t[0] += i32::from(x2n < 0.25);
        t[1] += i32::from(x2n < 0.0625);
        t[2] += i32::from(x2n < 0.015625);
    }
    t
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn spreading_counts_avx2(simd: Avx2, x: &[f32]) -> [i32; 3] {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let nf = x.len() as f32;
        let vnf = f32x8::splat(simd, nf);
        let t0 = _mm256_set1_ps(0.25);
        let t1 = _mm256_set1_ps(0.0625);
        let t2 = _mm256_set1_ps(0.015625);
        let mut c0 = 0u32;
        let mut c1 = 0u32;
        let mut c2 = 0u32;
        let (chunks, rem) = x.as_chunks::<8>();
        for ch in chunks {
            let v = f32x8::from_slice(simd, ch);
            let x2n: __m256 = (v * v * vnf).into();
            c0 += (_mm256_movemask_ps(_mm256_cmp_ps::<_CMP_LT_OQ>(x2n, t0)) as u32).count_ones();
            c1 += (_mm256_movemask_ps(_mm256_cmp_ps::<_CMP_LT_OQ>(x2n, t1)) as u32).count_ones();
            c2 += (_mm256_movemask_ps(_mm256_cmp_ps::<_CMP_LT_OQ>(x2n, t2)) as u32).count_ones();
        }
        let mut out = [c0 as i32, c1 as i32, c2 as i32];
        for &xv in rem {
            let x2n = xv * xv * nf;
            out[0] += i32::from(x2n < 0.25);
            out[1] += i32::from(x2n < 0.0625);
            out[2] += i32::from(x2n < 0.015625);
        }
        out
    }
);

/// Forward MDCT post-rotation for `stride == 1`:
/// `out[2*i] = fp.i * t1[i] - fp.r * t0[i]` and `out[n2 - 1 - 2*i] = fp.r * t1[i] + fp.i * t0[i]`.
#[inline]
pub fn mdct_forward_post_stride1(
    f2: &[crate::kiss_fft::KissCpx],
    t0: &[f32],
    t1: &[f32],
    output: &mut [f32],
) {
    let n4 = f2.len();
    let n2 = n4 * 2;
    assert!(
        t0.len() >= n4 && t1.len() >= n4 && output.len() >= n2,
        "mdct_forward_post_stride1 buffer too small"
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        mdct_forward_post_stride1_avx2(avx2, f2, &t0[..n4], &t1[..n4], &mut output[..n2]);
        return;
    }
    mdct_forward_post_stride1_scalar(f2, &t0[..n4], &t1[..n4], &mut output[..n2]);
}

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn mdct_forward_post_stride1_scalar(
    f2: &[crate::kiss_fft::KissCpx],
    t0: &[f32],
    t1: &[f32],
    output: &mut [f32],
) {
    let n2 = f2.len() * 2;
    for (i, fp) in f2.iter().enumerate() {
        let yr = fp.i * t1[i] - fp.r * t0[i];
        let yi = fp.r * t1[i] + fp.i * t0[i];
        output[i * 2] = yr;
        output[n2 - 1 - 2 * i] = yi;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn mdct_forward_post_stride1_avx2(
        simd: Avx2,
        f2: &[crate::kiss_fft::KissCpx],
        t0: &[f32],
        t1: &[f32],
        output: &mut [f32],
    ) {
        let n4 = f2.len();
        let n2 = n4 * 2;
        let mut i = 0;
        while i + 8 <= n4 {
            let re = f32x8::from_slice(
                simd,
                &[
                    f2[i].r,
                    f2[i + 1].r,
                    f2[i + 2].r,
                    f2[i + 3].r,
                    f2[i + 4].r,
                    f2[i + 5].r,
                    f2[i + 6].r,
                    f2[i + 7].r,
                ],
            );
            let im = f32x8::from_slice(
                simd,
                &[
                    f2[i].i,
                    f2[i + 1].i,
                    f2[i + 2].i,
                    f2[i + 3].i,
                    f2[i + 4].i,
                    f2[i + 5].i,
                    f2[i + 6].i,
                    f2[i + 7].i,
                ],
            );
            let vt0 = f32x8::from_slice(simd, &t0[i..i + 8]);
            let vt1 = f32x8::from_slice(simd, &t1[i..i + 8]);
            let yr = (im * vt1 - re * vt0).to_array();
            let yi = (re * vt1 + im * vt0).to_array();
            for k in 0..8 {
                let idx = i + k;
                output[idx * 2] = yr[k];
                output[n2 - 1 - 2 * idx] = yi[k];
            }
            i += 8;
        }
        #[expect(
            clippy::suboptimal_flops,
            reason = "matches libopus non-fused IEEE-754 mul+add"
        )]
        while i < n4 {
            let fp = f2[i];
            output[i * 2] = fp.i * t1[i] - fp.r * t0[i];
            output[n2 - 1 - 2 * i] = fp.r * t1[i] + fp.i * t0[i];
            i += 1;
        }
    }
);

/// Computes `xcorr_lags` for non-AVX2 `Arch` levels (`Sse2`, `Sse4_1`, `Scalar`)
/// using SIMD registers with exact non-fused IEEE-754 `mul` + `add`.
#[inline]
pub fn xcorr_lags_non_fma(x: &[f32], y: &[f32], out: &mut [f32], sse: bool) {
    if out.is_empty() {
        return;
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            if sse {
                xcorr_lags_avx2_sse(avx2, x, y, out);
            } else {
                xcorr_lags_avx2_scalar(avx2, x, y, out);
            }
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            if sse {
                xcorr_lags_sse2_sse(sse2, x, y, out);
            } else {
                xcorr_lags_sse2_scalar(sse2, x, y, out);
            }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        if sse {
            xcorr_lags_neon_sse(neon, x, y, out);
        } else {
            xcorr_lags_neon_scalar(neon, x, y, out);
        }
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        if sse {
            xcorr_lags_wasm_sse(simd128, x, y, out);
        } else {
            xcorr_lags_wasm_scalar(simd128, x, y, out);
        }
        return;
    }
    xcorr_lags_fallback(x, y, out, sse);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn xcorr_lags_avx2_impl<const SSE: bool>(simd: Avx2, x: &[f32], y: &[f32], out: &mut [f32]) {
    let n = x.len();
    let total = out.len();
    let mut g = 0;
    while g + 8 <= total {
        let yw = &y[g..g + n + 7];
        let mut even = f32x8::splat(simd, 0.0);
        if SSE {
            let mut odd = f32x8::splat(simd, 0.0);
            let mut j = 0;
            while j + 2 <= n {
                even += f32x8::splat(simd, x[j]) * f32x8::from_slice(simd, &yw[j..j + 8]);
                odd += f32x8::splat(simd, x[j + 1]) * f32x8::from_slice(simd, &yw[j + 1..j + 9]);
                j += 2;
            }
            if j < n {
                even += f32x8::splat(simd, x[j]) * f32x8::from_slice(simd, &yw[j..j + 8]);
            }
            (even + odd).store_slice(&mut out[g..g + 8]);
        } else {
            for (j, &xj) in x.iter().enumerate() {
                even += f32x8::splat(simd, xj) * f32x8::from_slice(simd, &yw[j..j + 8]);
            }
            even.store_slice(&mut out[g..g + 8]);
        }
        g += 8;
    }
    if g + 4 <= total {
        let yw = &y[g..g + n + 3];
        let mut even = f32x4::splat(simd, 0.0);
        if SSE {
            let mut odd = f32x4::splat(simd, 0.0);
            let mut j = 0;
            while j + 2 <= n {
                even += f32x4::splat(simd, x[j]) * f32x4::from_slice(simd, &yw[j..j + 4]);
                odd += f32x4::splat(simd, x[j + 1]) * f32x4::from_slice(simd, &yw[j + 1..j + 5]);
                j += 2;
            }
            if j < n {
                even += f32x4::splat(simd, x[j]) * f32x4::from_slice(simd, &yw[j..j + 4]);
            }
            (even + odd).store_slice(&mut out[g..g + 4]);
        } else {
            for (j, &xj) in x.iter().enumerate() {
                even += f32x4::splat(simd, xj) * f32x4::from_slice(simd, &yw[j..j + 4]);
            }
            even.store_slice(&mut out[g..g + 4]);
        }
        g += 4;
    }
    xcorr_lags_tail(x, y, out, g, SSE);
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
fn xcorr_lags_f32x4_impl<S: fearless_simd::Simd, const SSE: bool>(
    simd: S,
    x: &[f32],
    y: &[f32],
    out: &mut [f32],
) {
    let n = x.len();
    let total = out.len();
    let mut g = 0;
    while g + 4 <= total {
        let yw = &y[g..g + n + 3];
        let mut even = f32x4::splat(simd, 0.0);
        if SSE {
            let mut odd = f32x4::splat(simd, 0.0);
            let mut j = 0;
            while j + 2 <= n {
                even += f32x4::splat(simd, x[j]) * f32x4::from_slice(simd, &yw[j..j + 4]);
                odd += f32x4::splat(simd, x[j + 1]) * f32x4::from_slice(simd, &yw[j + 1..j + 5]);
                j += 2;
            }
            if j < n {
                even += f32x4::splat(simd, x[j]) * f32x4::from_slice(simd, &yw[j..j + 4]);
            }
            (even + odd).store_slice(&mut out[g..g + 4]);
        } else {
            for (j, &xj) in x.iter().enumerate() {
                even += f32x4::splat(simd, xj) * f32x4::from_slice(simd, &yw[j..j + 4]);
            }
            even.store_slice(&mut out[g..g + 4]);
        }
        g += 4;
    }
    xcorr_lags_tail(x, y, out, g, SSE);
}

#[inline(always)]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn xcorr_lags_tail(x: &[f32], y: &[f32], out: &mut [f32], start: usize, sse: bool) {
    let n = x.len();
    let rem = out.len() - start;
    if rem == 0 {
        return;
    }
    if sse {
        let ys = |k: usize| &y[start + k..];
        match rem {
            1 => out[start..].copy_from_slice(&inner_prods_sse(x, [ys(0)], n)),
            2 => out[start..].copy_from_slice(&inner_prods_sse(x, [ys(0), ys(1)], n)),
            3 => out[start..].copy_from_slice(&inner_prods_sse(x, [ys(0), ys(1), ys(2)], n)),
            _ => unreachable!("xcorr tail exceeds 3 lags"),
        }
    } else {
        for k in start..out.len() {
            let mut sum = 0.0f32;
            let yk = &y[k..k + n];
            for (&xj, &yj) in x.iter().zip(yk) {
                sum += xj * yj;
            }
            out[k] = sum;
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn xcorr_lags_avx2_sse(simd: Avx2, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_avx2_impl::<true>(simd, x, y, out);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn xcorr_lags_avx2_scalar(simd: Avx2, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_avx2_impl::<false>(simd, x, y, out);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn xcorr_lags_sse2_sse(simd: Sse2, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_f32x4_impl::<Sse2, true>(simd, x, y, out);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn xcorr_lags_sse2_scalar(simd: Sse2, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_f32x4_impl::<Sse2, false>(simd, x, y, out);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn xcorr_lags_neon_sse(simd: Neon, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_f32x4_impl::<Neon, true>(simd, x, y, out);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn xcorr_lags_neon_scalar(simd: Neon, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_f32x4_impl::<Neon, false>(simd, x, y, out);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn xcorr_lags_wasm_sse(simd: WasmSimd128, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_f32x4_impl::<WasmSimd128, true>(simd, x, y, out);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn xcorr_lags_wasm_scalar(simd: WasmSimd128, x: &[f32], y: &[f32], out: &mut [f32]) {
        xcorr_lags_f32x4_impl::<WasmSimd128, false>(simd, x, y, out);
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus non-fused IEEE-754 mul+add without libm fmaf calls"
)]
fn xcorr_lags_fallback(x: &[f32], y: &[f32], out: &mut [f32], sse: bool) {
    let n = x.len();
    let total = out.len();
    let mut g = 0;
    while g + 4 <= total {
        let yw = &y[g..g + n + 3];
        let mut even = [0.0f32; 4];
        if sse {
            let mut odd = [0.0f32; 4];
            let mut j = 0;
            while j + 2 <= n {
                for k in 0..4 {
                    even[k] += x[j] * yw[j + k];
                    odd[k] += x[j + 1] * yw[j + 1 + k];
                }
                j += 2;
            }
            if j < n {
                for k in 0..4 {
                    even[k] += x[j] * yw[j + k];
                }
            }
            for k in 0..4 {
                out[g + k] = even[k] + odd[k];
            }
        } else {
            for (j, &xj) in x.iter().enumerate() {
                for k in 0..4 {
                    even[k] += xj * yw[j + k];
                }
            }
            out[g..g + 4].copy_from_slice(&even);
        }
        g += 4;
    }
    xcorr_lags_tail(x, y, out, g, sse);
}

/// Vectorized encoder constant comb filter matching `comb_filter_const_sse`
/// (`sse == true`, groups of 4) and `comb_filter_const_c` (`sse == false` or tail).
#[inline]
pub fn comb_filter_const_enc(
    y: &mut [f32],
    xs: &[f32],
    past: &[f32],
    g10: f32,
    g11: f32,
    g12: f32,
    sse: bool,
) {
    let n = y.len();
    assert!(
        xs.len() >= n && past.len() >= n + 4,
        "comb_filter_const_enc input too short"
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            if sse {
                comb_filter_const_avx2_sse(avx2, y, xs, past, g10, g11, g12);
            } else {
                comb_filter_const_avx2_c(avx2, y, xs, past, g10, g11, g12);
            }
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            if sse {
                comb_filter_const_sse2_sse(sse2, y, xs, past, g10, g11, g12);
            } else {
                comb_filter_const_sse2_c(sse2, y, xs, past, g10, g11, g12);
            }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        if sse {
            comb_filter_const_neon_sse(neon, y, xs, past, g10, g11, g12);
        } else {
            comb_filter_const_neon_c(neon, y, xs, past, g10, g11, g12);
        }
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        if sse {
            comb_filter_const_wasm_sse(simd128, y, xs, past, g10, g11, g12);
        } else {
            comb_filter_const_wasm_c(simd128, y, xs, past, g10, g11, g12);
        }
        return;
    }
    comb_filter_const_fallback(y, xs, past, g10, g11, g12, sse);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus comb_filter_const non-fused IEEE-754 mul+add"
)]
fn comb_filter_const_avx2_impl<const SSE: bool>(
    simd: Avx2,
    y: &mut [f32],
    xs: &[f32],
    past: &[f32],
    g10: f32,
    g11: f32,
    g12: f32,
) {
    let n = y.len();
    let vg10 = f32x8::splat(simd, g10);
    let vg11 = f32x8::splat(simd, g11);
    let vg12 = f32x8::splat(simd, g12);
    let mut i = 0;
    while i + 8 <= n {
        let xv = f32x8::from_slice(simd, &xs[i..i + 8]);
        let x4 = f32x8::from_slice(simd, &past[i..i + 8]);
        let x3 = f32x8::from_slice(simd, &past[i + 1..i + 9]);
        let x2 = f32x8::from_slice(simd, &past[i + 2..i + 10]);
        let x1 = f32x8::from_slice(simd, &past[i + 3..i + 11]);
        let x0 = f32x8::from_slice(simd, &past[i + 4..i + 12]);
        let out = if SSE {
            (xv + vg10 * x2) + (vg11 * (x3 + x1) + vg12 * (x4 + x0))
        } else {
            ((xv + vg10 * x2) + vg11 * (x1 + x3)) + vg12 * (x0 + x4)
        };
        out.store_slice(&mut y[i..i + 8]);
        i += 8;
    }
    if i + 4 <= n {
        let g10_4 = f32x4::splat(simd, g10);
        let g11_4 = f32x4::splat(simd, g11);
        let g12_4 = f32x4::splat(simd, g12);
        let xv = f32x4::from_slice(simd, &xs[i..i + 4]);
        let x4 = f32x4::from_slice(simd, &past[i..i + 4]);
        let x3 = f32x4::from_slice(simd, &past[i + 1..i + 5]);
        let x2 = f32x4::from_slice(simd, &past[i + 2..i + 6]);
        let x1 = f32x4::from_slice(simd, &past[i + 3..i + 7]);
        let x0 = f32x4::from_slice(simd, &past[i + 4..i + 8]);
        let out = if SSE {
            (xv + g10_4 * x2) + (g11_4 * (x3 + x1) + g12_4 * (x4 + x0))
        } else {
            ((xv + g10_4 * x2) + g11_4 * (x1 + x3)) + g12_4 * (x0 + x4)
        };
        out.store_slice(&mut y[i..i + 4]);
        i += 4;
    }
    while i < n {
        y[i] = ((xs[i] + g10 * past[i + 2]) + g11 * (past[i + 3] + past[i + 1]))
            + g12 * (past[i + 4] + past[i]);
        i += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn comb_filter_const_avx2_sse(
        simd: Avx2,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_avx2_impl::<true>(simd, y, xs, past, g10, g11, g12);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn comb_filter_const_avx2_c(
        simd: Avx2,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_avx2_impl::<false>(simd, y, xs, past, g10, g11, g12);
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
    reason = "matches libopus comb_filter_const non-fused IEEE-754 mul+add"
)]
fn comb_filter_const_f32x4_impl<S: fearless_simd::Simd, const SSE: bool>(
    simd: S,
    y: &mut [f32],
    xs: &[f32],
    past: &[f32],
    g10: f32,
    g11: f32,
    g12: f32,
) {
    let n = y.len();
    let vg10 = f32x4::splat(simd, g10);
    let vg11 = f32x4::splat(simd, g11);
    let vg12 = f32x4::splat(simd, g12);
    let mut i = 0;
    while i + 4 <= n {
        let xv = f32x4::from_slice(simd, &xs[i..i + 4]);
        let x4 = f32x4::from_slice(simd, &past[i..i + 4]);
        let x3 = f32x4::from_slice(simd, &past[i + 1..i + 5]);
        let x2 = f32x4::from_slice(simd, &past[i + 2..i + 6]);
        let x1 = f32x4::from_slice(simd, &past[i + 3..i + 7]);
        let x0 = f32x4::from_slice(simd, &past[i + 4..i + 8]);
        let out = if SSE {
            (xv + vg10 * x2) + (vg11 * (x3 + x1) + vg12 * (x4 + x0))
        } else {
            ((xv + vg10 * x2) + vg11 * (x1 + x3)) + vg12 * (x0 + x4)
        };
        out.store_slice(&mut y[i..i + 4]);
        i += 4;
    }
    while i < n {
        y[i] = ((xs[i] + g10 * past[i + 2]) + g11 * (past[i + 3] + past[i + 1]))
            + g12 * (past[i + 4] + past[i]);
        i += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn comb_filter_const_sse2_sse(
        simd: Sse2,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_f32x4_impl::<Sse2, true>(simd, y, xs, past, g10, g11, g12);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn comb_filter_const_sse2_c(
        simd: Sse2,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_f32x4_impl::<Sse2, false>(simd, y, xs, past, g10, g11, g12);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn comb_filter_const_neon_sse(
        simd: Neon,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_f32x4_impl::<Neon, true>(simd, y, xs, past, g10, g11, g12);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn comb_filter_const_neon_c(
        simd: Neon,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_f32x4_impl::<Neon, false>(simd, y, xs, past, g10, g11, g12);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn comb_filter_const_wasm_sse(
        simd: WasmSimd128,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_f32x4_impl::<WasmSimd128, true>(simd, y, xs, past, g10, g11, g12);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn comb_filter_const_wasm_c(
        simd: WasmSimd128,
        y: &mut [f32],
        xs: &[f32],
        past: &[f32],
        g10: f32,
        g11: f32,
        g12: f32,
    ) {
        comb_filter_const_f32x4_impl::<WasmSimd128, false>(simd, y, xs, past, g10, g11, g12);
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus comb_filter_const non-fused IEEE-754 mul+add"
)]
fn comb_filter_const_fallback(
    y: &mut [f32],
    xs: &[f32],
    past: &[f32],
    g10: f32,
    g11: f32,
    g12: f32,
    sse: bool,
) {
    let n = y.len();
    let sse_n = if sse { n & !3 } else { 0 };
    for i in 0..n {
        let (x4, x3, x2, x1, x0) = (past[i], past[i + 1], past[i + 2], past[i + 3], past[i + 4]);
        y[i] = if i < sse_n {
            (xs[i] + g10 * x2) + (g11 * (x3 + x1) + g12 * (x4 + x0))
        } else {
            ((xs[i] + g10 * x2) + g11 * (x1 + x3)) + g12 * (x0 + x4)
        };
    }
}

/// Vectorized encoder comb-filter overlap crossfade matching `celt.c:282-293`.
#[inline]
pub fn comb_filter_crossfade_enc(
    y: &mut [f32],
    xs: &[f32],
    past0: &[f32],
    past1: &[f32],
    window: &[f32],
    g0: [f32; 3],
    g1: [f32; 3],
) {
    let n = y.len();
    assert!(
        xs.len() >= n && past0.len() >= n + 4 && past1.len() >= n + 4 && window.len() >= n,
        "comb_filter_crossfade_enc slice too short"
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            comb_filter_crossfade_avx2(avx2, y, xs, past0, past1, window, g0, g1);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            comb_filter_crossfade_sse2(sse2, y, xs, past0, past1, window, g0, g1);
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        comb_filter_crossfade_neon(neon, y, xs, past0, past1, window, g0, g1);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(simd128) = crate::arch::cpu_simd128() {
        comb_filter_crossfade_wasm(simd128, y, xs, past0, past1, window, g0, g1);
        return;
    }
    comb_filter_crossfade_fallback(y, xs, past0, past1, window, g0, g1);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "encoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_crossfade_avx2(
        simd: Avx2,
        y: &mut [f32],
        xs: &[f32],
        past0: &[f32],
        past1: &[f32],
        window: &[f32],
        g0: [f32; 3],
        g1: [f32; 3],
    ) {
        let n = y.len();
        let one = f32x8::splat(simd, 1.0);
        let (vg00, vg01, vg02) = (
            f32x8::splat(simd, g0[0]),
            f32x8::splat(simd, g0[1]),
            f32x8::splat(simd, g0[2]),
        );
        let (vg10, vg11, vg12) = (
            f32x8::splat(simd, g1[0]),
            f32x8::splat(simd, g1[1]),
            f32x8::splat(simd, g1[2]),
        );
        let mut i = 0;
        while i + 8 <= n {
            let w = f32x8::from_slice(simd, &window[i..i + 8]);
            let f = w * w;
            let omf = one - f;
            let w00 = omf * vg00;
            let w01 = omf * vg01;
            let w02 = omf * vg02;
            let w10 = f * vg10;
            let w11 = f * vg11;
            let w12 = f * vg12;
            let p0_1 = f32x8::from_slice(simd, &past0[i + 3..i + 11])
                + f32x8::from_slice(simd, &past0[i + 1..i + 9]);
            let p0_2 = f32x8::from_slice(simd, &past0[i + 4..i + 12])
                + f32x8::from_slice(simd, &past0[i..i + 8]);
            let p1_1 = f32x8::from_slice(simd, &past1[i + 3..i + 11])
                + f32x8::from_slice(simd, &past1[i + 1..i + 9]);
            let p1_2 = f32x8::from_slice(simd, &past1[i + 4..i + 12])
                + f32x8::from_slice(simd, &past1[i..i + 8]);
            let mut v = f32x8::from_slice(simd, &xs[i..i + 8])
                + w00 * f32x8::from_slice(simd, &past0[i + 2..i + 10]);
            v += w01 * p0_1;
            v += w02 * p0_2;
            v += w10 * f32x8::from_slice(simd, &past1[i + 2..i + 10]);
            v += w11 * p1_1;
            v += w12 * p1_2;
            v.store_slice(&mut y[i..i + 8]);
            i += 8;
        }
        comb_filter_crossfade_fallback(
            &mut y[i..],
            &xs[i..],
            &past0[i..],
            &past1[i..],
            &window[i..],
            g0,
            g1,
        );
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
    clippy::too_many_arguments,
    reason = "encoder SIMD kernel mirrors libopus C function parameters"
)]
fn comb_filter_crossfade_f32x4_impl<S: fearless_simd::Simd>(
    simd: S,
    y: &mut [f32],
    xs: &[f32],
    past0: &[f32],
    past1: &[f32],
    window: &[f32],
    g0: [f32; 3],
    g1: [f32; 3],
) {
    let n = y.len();
    let one = f32x4::splat(simd, 1.0);
    let (vg00, vg01, vg02) = (
        f32x4::splat(simd, g0[0]),
        f32x4::splat(simd, g0[1]),
        f32x4::splat(simd, g0[2]),
    );
    let (vg10, vg11, vg12) = (
        f32x4::splat(simd, g1[0]),
        f32x4::splat(simd, g1[1]),
        f32x4::splat(simd, g1[2]),
    );
    let mut i = 0;
    while i + 4 <= n {
        let w = f32x4::from_slice(simd, &window[i..i + 4]);
        let f = w * w;
        let omf = one - f;
        let w00 = omf * vg00;
        let w01 = omf * vg01;
        let w02 = omf * vg02;
        let w10 = f * vg10;
        let w11 = f * vg11;
        let w12 = f * vg12;
        let p0_1 = f32x4::from_slice(simd, &past0[i + 3..i + 7])
            + f32x4::from_slice(simd, &past0[i + 1..i + 5]);
        let p0_2 = f32x4::from_slice(simd, &past0[i + 4..i + 8])
            + f32x4::from_slice(simd, &past0[i..i + 4]);
        let p1_1 = f32x4::from_slice(simd, &past1[i + 3..i + 7])
            + f32x4::from_slice(simd, &past1[i + 1..i + 5]);
        let p1_2 = f32x4::from_slice(simd, &past1[i + 4..i + 8])
            + f32x4::from_slice(simd, &past1[i..i + 4]);
        let mut v = f32x4::from_slice(simd, &xs[i..i + 4])
            + w00 * f32x4::from_slice(simd, &past0[i + 2..i + 6]);
        v += w01 * p0_1;
        v += w02 * p0_2;
        v += w10 * f32x4::from_slice(simd, &past1[i + 2..i + 6]);
        v += w11 * p1_1;
        v += w12 * p1_2;
        v.store_slice(&mut y[i..i + 4]);
        i += 4;
    }
    comb_filter_crossfade_fallback(
        &mut y[i..],
        &xs[i..],
        &past0[i..],
        &past1[i..],
        &window[i..],
        g0,
        g1,
    );
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "encoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_crossfade_sse2(
        simd: Sse2,
        y: &mut [f32],
        xs: &[f32],
        past0: &[f32],
        past1: &[f32],
        window: &[f32],
        g0: [f32; 3],
        g1: [f32; 3],
    ) {
        comb_filter_crossfade_f32x4_impl(simd, y, xs, past0, past1, window, g0, g1);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "encoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_crossfade_neon(
        simd: Neon,
        y: &mut [f32],
        xs: &[f32],
        past0: &[f32],
        past1: &[f32],
        window: &[f32],
        g0: [f32; 3],
        g1: [f32; 3],
    ) {
        comb_filter_crossfade_f32x4_impl(simd, y, xs, past0, past1, window, g0, g1);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "encoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_crossfade_wasm(
        simd: WasmSimd128,
        y: &mut [f32],
        xs: &[f32],
        past0: &[f32],
        past1: &[f32],
        window: &[f32],
        g0: [f32; 3],
        g1: [f32; 3],
    ) {
        comb_filter_crossfade_f32x4_impl(simd, y, xs, past0, past1, window, g0, g1);
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus comb_filter crossfade non-fused IEEE-754 mul+add"
)]
fn comb_filter_crossfade_fallback(
    y: &mut [f32],
    xs: &[f32],
    past0: &[f32],
    past1: &[f32],
    window: &[f32],
    g0: [f32; 3],
    g1: [f32; 3],
) {
    for i in 0..y.len() {
        let f = window[i] * window[i];
        let omf = 1.0 - f;
        y[i] = xs[i]
            + (omf * g0[0]) * past0[i + 2]
            + (omf * g0[1]) * (past0[i + 3] + past0[i + 1])
            + (omf * g0[2]) * (past0[i + 4] + past0[i])
            + (f * g1[0]) * past1[i + 2]
            + (f * g1[1]) * (past1[i + 3] + past1[i + 1])
            + (f * g1[2]) * (past1[i + 4] + past1[i]);
    }
}

/// Vectorized forward MDCT pre-rotation + windowing + bit-reversed scatter.
/// Bit-exact with `mdct.rs::forward()` non-fused IEEE-754 operations.
#[expect(
    clippy::too_many_arguments,
    reason = "encoder SIMD kernel mirrors libopus C function parameters"
)]
#[inline]
pub fn mdct_forward_pre(
    input: &[f32],
    window: &[f32],
    t0: &[f32],
    t1: &[f32],
    bitrev: &[i16],
    f2: &mut [crate::kiss_fft::KissCpx],
    n2: usize,
    overlap: usize,
    scale: f32,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        mdct_forward_pre_avx2(avx2, input, window, t0, t1, bitrev, f2, n2, overlap, scale);
        return;
    }
    mdct_forward_pre_scalar(input, window, t0, t1, bitrev, f2, n2, overlap, scale);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "encoder SIMD kernel mirrors libopus C function parameters"
    )]
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches libopus clt_mdct_forward non-fused IEEE-754 mul+add"
    )]
    fn mdct_forward_pre_avx2(
        simd: Avx2,
        input: &[f32],
        window: &[f32],
        t0: &[f32],
        t1: &[f32],
        bitrev: &[i16],
        f2: &mut [crate::kiss_fft::KissCpx],
        n2: usize,
        overlap: usize,
        scale: f32,
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let load_even_fwd8 = |s: &[f32]| -> f32x8<Avx2> {
            let a: __m256 = f32x8::from_slice(simd, &s[..8]).into();
            let b: __m256 = f32x8::from_slice(simd, &s[8..16]).into();
            let sh = _mm256_shuffle_ps::<0x88>(a, b);
            _mm256_castsi256_ps(_mm256_permute4x64_epi64::<0xD8>(_mm256_castps_si256(sh)))
                .simd_into(simd)
        };
        let load_odd_rev8 = |s: &[f32]| -> f32x8<Avx2> {
            let c: __m256 = f32x8::from_slice(simd, &s[..8]).into();
            let d: __m256 = f32x8::from_slice(simd, &s[8..16]).into();
            let sh = _mm256_shuffle_ps::<0x77>(d, c);
            _mm256_castsi256_ps(_mm256_permute4x64_epi64::<0x72>(_mm256_castps_si256(sh)))
                .simd_into(simd)
        };

        let n4 = f2.len();
        let overlap2 = overlap / 2;
        let limit = overlap.div_ceil(4);
        let mid = n4.saturating_sub(limit);
        let vscale = f32x8::splat(simd, scale);

        let rotate8 =
            |f2: &mut [crate::kiss_fft::KissCpx], i: usize, re: f32x8<Avx2>, im: f32x8<Avx2>| {
                let vt0 = f32x8::from_slice(simd, &t0[i..i + 8]);
                let vt1 = f32x8::from_slice(simd, &t1[i..i + 8]);
                let yr = ((re * vt0 - im * vt1) * vscale).to_array();
                let yi = ((im * vt0 + re * vt1) * vscale).to_array();
                for l in 0..8 {
                    f2[bitrev[i + l] as usize] = crate::kiss_fft::KissCpx::new(yr[l], yi[l]);
                }
            };
        let rotate1 = |f2: &mut [crate::kiss_fft::KissCpx], i: usize, re: f32, im: f32| {
            let yr = re * t0[i] - im * t1[i];
            let yi = im * t0[i] + re * t1[i];
            f2[bitrev[i] as usize] = crate::kiss_fft::KissCpx::new(yr * scale, yi * scale);
        };

        let mut xp1 = overlap2;
        let mut xp2 = n2 - 1 + overlap2;
        let mut wp1 = overlap2;
        let mut wp2 = overlap2.saturating_sub(1);

        let loop1_iters = limit.min(n4);
        let mut i = 0;
        while i + 8 <= loop1_iters && wp2 >= 15 && xp2 >= n2 + 15 {
            let w1 = load_even_fwd8(&window[wp1..wp1 + 16]);
            let w2 = load_odd_rev8(&window[wp2 - 15..wp2 + 1]);
            let in_p1_n2 = load_even_fwd8(&input[xp1 + n2..xp1 + n2 + 16]);
            let in_p2 = load_odd_rev8(&input[xp2 - 15..xp2 + 1]);
            let in_p1 = load_even_fwd8(&input[xp1..xp1 + 16]);
            let in_p2_n2 = load_odd_rev8(&input[xp2 - n2 - 15..xp2 - n2 + 1]);
            rotate8(
                f2,
                i,
                in_p1_n2 * w2 + in_p2 * w1,
                in_p1 * w1 - in_p2_n2 * w2,
            );
            i += 8;
            xp1 += 16;
            xp2 -= 16;
            wp1 += 16;
            wp2 -= 16;
        }
        while i < loop1_iters {
            let w1 = window[wp1];
            let w2 = window[wp2];
            rotate1(
                f2,
                i,
                input[xp1 + n2] * w2 + input[xp2] * w1,
                input[xp1] * w1 - input[xp2 - n2] * w2,
            );
            i += 1;
            xp1 += 2;
            xp2 -= 2;
            wp1 += 2;
            wp2 = wp2.saturating_sub(2);
        }

        let mut i = limit;
        while i + 8 <= mid && xp2 >= 15 {
            let re = load_odd_rev8(&input[xp2 - 15..xp2 + 1]);
            let im = load_even_fwd8(&input[xp1..xp1 + 16]);
            rotate8(f2, i, re, im);
            i += 8;
            xp1 += 16;
            xp2 -= 16;
        }
        while i < mid {
            rotate1(f2, i, input[xp2], input[xp1]);
            i += 1;
            xp1 += 2;
            xp2 -= 2;
        }

        let mut wp1 = 0usize;
        let mut wp2 = overlap.saturating_sub(1);
        let mut i = limit.max(mid).min(n4);
        while i + 8 <= n4 && wp2 >= 15 && xp1 >= n2 && xp2 >= 15 {
            let w1 = load_even_fwd8(&window[wp1..wp1 + 16]);
            let w2 = load_odd_rev8(&window[wp2 - 15..wp2 + 1]);
            let in_p2 = load_odd_rev8(&input[xp2 - 15..xp2 + 1]);
            let in_p1_m = load_even_fwd8(&input[xp1 - n2..xp1 - n2 + 16]);
            let in_p1 = load_even_fwd8(&input[xp1..xp1 + 16]);
            let in_p2_p = load_odd_rev8(&input[xp2 + n2 - 15..xp2 + n2 + 1]);
            rotate8(f2, i, in_p2 * w2 - in_p1_m * w1, in_p1 * w2 + in_p2_p * w1);
            i += 8;
            xp1 += 16;
            xp2 -= 16;
            wp1 += 16;
            wp2 -= 16;
        }
        while i < n4 {
            let w1 = window[wp1];
            let w2 = window[wp2];
            rotate1(
                f2,
                i,
                input[xp2] * w2 - input[xp1 - n2] * w1,
                input[xp1] * w2 + input[xp2 + n2] * w1,
            );
            i += 1;
            xp1 += 2;
            xp2 -= 2;
            wp1 += 2;
            wp2 = wp2.wrapping_sub(2);
        }
    }
);

#[expect(
    clippy::too_many_arguments,
    reason = "encoder SIMD kernel mirrors libopus C function parameters"
)]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus clt_mdct_forward non-fused IEEE-754 mul+add"
)]
fn mdct_forward_pre_scalar(
    input: &[f32],
    window: &[f32],
    t0: &[f32],
    t1: &[f32],
    bitrev: &[i16],
    f2: &mut [crate::kiss_fft::KissCpx],
    n2: usize,
    overlap: usize,
    scale: f32,
) {
    let n4 = f2.len();
    let overlap2 = overlap / 2;
    let mut rotate = |i: usize, re: f32, im: f32| {
        let yr = re * t0[i] - im * t1[i];
        let yi = im * t0[i] + re * t1[i];
        f2[bitrev[i] as usize] = crate::kiss_fft::KissCpx::new(yr * scale, yi * scale);
    };
    let mut xp1 = overlap2;
    let mut xp2 = n2 - 1 + overlap2;
    let mut wp1 = overlap2;
    let mut wp2 = overlap2.saturating_sub(1);
    let limit = overlap.div_ceil(4);
    let mid = n4.saturating_sub(limit);
    let loop1_iters = limit.min(n4);
    for i in 0..loop1_iters {
        let w1 = window[wp1];
        let w2 = window[wp2];
        rotate(
            i,
            input[xp1 + n2] * w2 + input[xp2] * w1,
            input[xp1] * w1 - input[xp2 - n2] * w2,
        );
        xp1 += 2;
        xp2 -= 2;
        wp1 += 2;
        wp2 = wp2.saturating_sub(2);
    }
    for i in limit..mid {
        rotate(i, input[xp2], input[xp1]);
        xp1 += 2;
        xp2 -= 2;
    }
    let mut wp1 = 0usize;
    let mut wp2 = overlap.saturating_sub(1);
    for i in limit.max(mid).min(n4)..n4 {
        let w1 = window[wp1];
        let w2 = window[wp2];
        rotate(
            i,
            input[xp2] * w2 - input[xp1 - n2] * w1,
            input[xp1] * w2 + input[xp2 + n2] * w1,
        );
        xp1 += 2;
        xp2 -= 2;
        wp1 += 2;
        wp2 = wp2.wrapping_sub(2);
    }
}

/// Vectorized CELT pre-emphasis for `upsample == 1`:
/// `x = clamp?(v * 32768.0); y[i] = x - prev_m; prev_m = x * coef`.
/// Returns updated `prev_m`.
#[inline]
pub fn celt_preemphasis_enc(
    syn: &mut [f32],
    input: &[f32],
    coef: f32,
    mem: f32,
    need_clip: bool,
) -> f32 {
    let n = syn.len();
    assert!(input.len() >= n, "celt_preemphasis_enc input too short");
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return celt_preemphasis_avx2(avx2, syn, &input[..n], coef, mem, need_clip);
    }
    let mut m = mem;
    for (y, &v) in syn.iter_mut().zip(&input[..n]) {
        let mut x = v * 32768.0;
        if need_clip {
            x = x.clamp(-65536.0, 65536.0);
        }
        *y = x - m;
        m = x * coef;
    }
    m
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_preemphasis_avx2(
        simd: Avx2,
        syn: &mut [f32],
        input: &[f32],
        coef: f32,
        mem: f32,
        need_clip: bool,
    ) -> f32 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let n = syn.len();
        let vscale = f32x8::splat(simd, 32768.0);
        let vcoef = f32x8::splat(simd, coef);
        let vlo = _mm256_set1_ps(-65536.0);
        let vhi = _mm256_set1_ps(65536.0);
        let mut m = mem;
        let mut i = 0;
        while i + 8 <= n {
            let mut x = f32x8::from_slice(simd, &input[i..i + 8]) * vscale;
            if need_clip {
                let xv: __m256 = x.into();
                x = _mm256_min_ps(_mm256_max_ps(xv, vlo), vhi).simd_into(simd);
            }
            let prod: __m256 = (x * vcoef).into();
            // Shift `prod` right by 1 lane, inserting scalar `m` at lane 0.
            let lo128 = _mm256_castps256_ps128(prod);
            let hi128 = _mm256_extractf128_ps::<1>(prod);
            let m_vec = _mm_set_ss(m);
            // [m, p0, p1, p2]
            let prev_lo = _mm_shuffle_ps::<0x40>(m_vec, lo128); // [m, m, p0, p1]
            let prev_lo = _mm_shuffle_ps::<0x98>(prev_lo, lo128); // [m, p0, p1, p2]
            // [p3, p4, p5, p6]
            let lo_hi = _mm_shuffle_ps::<0x03>(lo128, hi128); // [p3, p3, p4, p4]
            let prev_hi = _mm_shuffle_ps::<0x98>(lo_hi, hi128); // [p3, p4, p5, p6]
            let prev_m: f32x8<Avx2> = _mm256_set_m128(prev_hi, prev_lo).simd_into(simd);
            (x - prev_m).store_slice(&mut syn[i..i + 8]);
            m = _mm_cvtss_f32(_mm_shuffle_ps::<0xFF>(hi128, hi128));
            i += 8;
        }
        while i < n {
            let mut x = input[i] * 32768.0;
            if need_clip {
                x = x.clamp(-65536.0, 65536.0);
            }
            syn[i] = x - m;
            m = x * coef;
            i += 1;
        }
        m
    }
);

/// Vectorized maximum absolute value matching `f32::max` NaN skipping.
#[inline]
pub fn max_abs_f32(x: &[f32], init: f32) -> f32 {
    if init.is_nan() {
        return x.iter().fold(init, |m, &v| m.max(v.abs()));
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return max_abs_f32_avx2(avx2, x, init);
    }
    let mut m = [init; 8];
    let (blocks, rest) = x.as_chunks::<8>();
    for b in blocks {
        for (slot, v) in m.iter_mut().zip(b) {
            *slot = slot.max(v.abs());
        }
    }
    rest.iter().chain(&m).fold(init, |acc, v| acc.max(v.abs()))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn max_abs_f32_avx2(simd: Avx2, x: &[f32], init: f32) -> f32 {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let sign = _mm256_set1_ps(-0.0);
        let mut acc = _mm256_set1_ps(init);
        let (chunks, rem) = x.as_chunks::<8>();
        for ch in chunks {
            let v: __m256 = f32x8::from_slice(simd, ch).into();
            let a = _mm256_andnot_ps(sign, v);
            // `acc` as second operand preserves `acc` when `a` is NaN.
            acc = _mm256_max_ps(a, acc);
        }
        let arr: f32x8<Avx2> = acc.simd_into(simd);
        let mut best = init;
        for v in arr.to_array() {
            best = best.max(v);
        }
        for &v in rem {
            best = best.max(v.abs());
        }
        best
    }
);

/// Scales `x` in place by `gain` (`x[i] *= gain`).
#[inline]
pub fn scale_in_place_f32(x: &mut [f32], gain: f32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            scale_in_place_f32_avx2(avx2, x, gain);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            scale_in_place_f32_sse2(sse2, x, gain);
            return;
        }
    }
    for v in x.iter_mut() {
        *v *= gain;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_in_place_f32_avx2(simd: Avx2, x: &mut [f32], gain: f32) {
        let g = f32x8::splat(simd, gain);
        let (chunks, rem) = x.as_chunks_mut::<8>();
        for ch in chunks {
            (f32x8::from_slice(simd, ch) * g).store_slice(ch);
        }
        for v in rem {
            *v *= gain;
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_in_place_f32_sse2(simd: Sse2, x: &mut [f32], gain: f32) {
        let g = f32x4::splat(simd, gain);
        let (chunks, rem) = x.as_chunks_mut::<4>();
        for ch in chunks {
            (f32x4::from_slice(simd, ch) * g).store_slice(ch);
        }
        for v in rem {
            *v *= gain;
        }
    }
);

/// Converts `y[..n]` (`i32`) to `x[..n]` scaled by `gain` (`x[i] = y[i] as f32 * gain`).
#[inline]
pub fn i32_to_f32_scaled(x: &mut [f32], y: &[i32], gain: f32) {
    let n = x.len().min(y.len());
    let (x, y) = (&mut x[..n], &y[..n]);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        i32_to_f32_scaled_avx2(avx2, x, y, gain);
        return;
    }
    for (xv, &yv) in x.iter_mut().zip(y) {
        *xv = yv as f32 * gain;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn i32_to_f32_scaled_avx2(simd: Avx2, x: &mut [f32], y: &[i32], gain: f32) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let g = f32x8::splat(simd, gain);
        let (xc, xr) = x.as_chunks_mut::<8>();
        let (yc, yr) = y.as_chunks::<8>();
        for (xd, ys) in xc.iter_mut().zip(yc) {
            let yi: __m256i = fearless_simd::i32x8::from_slice(simd, ys).into();
            let yf: f32x8<Avx2> = _mm256_cvtepi32_ps(yi).simd_into(simd);
            (yf * g).store_slice(xd);
        }
        for (xv, &yv) in xr.iter_mut().zip(yr) {
            *xv = yv as f32 * gain;
        }
    }
);

/// Vectorized `haar1` for `stride == 1`: transforms pairs `(a, b)` into
/// `(s*a + s*b, s*a - s*b)` where `s = FRAC_1_SQRT_2`.
#[inline]
pub fn haar1_stride1(x: &mut [f32]) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        haar1_stride1_avx2(avx2, x);
        return;
    }
    let scale = core::f32::consts::FRAC_1_SQRT_2;
    for pair in x.as_chunks_mut::<2>().0 {
        let t1 = scale * pair[0];
        let t2 = scale * pair[1];
        pair[0] = t1 + t2;
        pair[1] = t1 - t2;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn haar1_stride1_avx2(simd: Avx2, x: &mut [f32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let scale = f32x8::splat(simd, core::f32::consts::FRAC_1_SQRT_2);
        let flip = f32x8::from_slice(simd, &[1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0]);
        let (chunks, rem) = x.as_chunks_mut::<8>();
        for ch in chunks {
            let t = f32x8::from_slice(simd, ch) * scale;
            let tv: __m256 = t.into();
            let a_dup: f32x8<Avx2> = _mm256_moveldup_ps(tv).simd_into(simd);
            let b_dup: f32x8<Avx2> = _mm256_movehdup_ps(tv).simd_into(simd);
            // Even lanes: t1 + t2; odd lanes: t1 - t2 (exact IEEE-754 since flip = ±1.0).
            (a_dup + b_dup * flip).store_slice(ch);
        }
        let s = core::f32::consts::FRAC_1_SQRT_2;
        for pair in rem.as_chunks_mut::<2>().0 {
            let t1 = s * pair[0];
            let t2 = s * pair[1];
            pair[0] = t1 + t2;
            pair[1] = t1 - t2;
        }
    }
);

/// Vectorized `stereo_split`: `l = s * x; r = s * y; x = l + r; y = r - l`.
#[inline]
pub fn stereo_split_f32(x: &mut [f32], y: &mut [f32]) {
    let n = x.len().min(y.len());
    let (x, y) = (&mut x[..n], &mut y[..n]);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        stereo_split_f32_avx2(avx2, x, y);
        return;
    }
    let s = core::f32::consts::FRAC_1_SQRT_2;
    for (xv, yv) in x.iter_mut().zip(y.iter_mut()) {
        let l = s * *xv;
        let r = s * *yv;
        *xv = l + r;
        *yv = r - l;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn stereo_split_f32_avx2(simd: Avx2, x: &mut [f32], y: &mut [f32]) {
        let s = f32x8::splat(simd, core::f32::consts::FRAC_1_SQRT_2);
        let (xc, xr) = x.as_chunks_mut::<8>();
        let (yc, yr) = y.as_chunks_mut::<8>();
        for (xd, yd) in xc.iter_mut().zip(yc.iter_mut()) {
            let l = s * f32x8::from_slice(simd, xd);
            let r = s * f32x8::from_slice(simd, yd);
            (l + r).store_slice(xd);
            (r - l).store_slice(yd);
        }
        let sc = core::f32::consts::FRAC_1_SQRT_2;
        for (xv, yv) in xr.iter_mut().zip(yr.iter_mut()) {
            let l = sc * *xv;
            let r = sc * *yv;
            *xv = l + r;
            *yv = r - l;
        }
    }
);

/// Deinterleaves stereo PCM `[l0, r0, l1, r1, ...]` into planar `left` and `right`.
#[inline]
pub fn deinterleave_stereo_f32(interleaved: &[f32], left: &mut [f32], right: &mut [f32]) {
    let n = left.len().min(right.len());
    assert!(
        interleaved.len() >= 2 * n,
        "deinterleave_stereo_f32 input too short"
    );
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        deinterleave_stereo_avx2(avx2, &interleaved[..2 * n], &mut left[..n], &mut right[..n]);
        return;
    }
    for (i, lr) in interleaved[..2 * n].as_chunks::<2>().0.iter().enumerate() {
        left[i] = lr[0];
        right[i] = lr[1];
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn deinterleave_stereo_avx2(
        simd: Avx2,
        interleaved: &[f32],
        left: &mut [f32],
        right: &mut [f32],
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let n = left.len();
        let mut i = 0;
        while i + 8 <= n {
            let a: __m256 = f32x8::from_slice(simd, &interleaved[2 * i..2 * i + 8]).into();
            let b: __m256 = f32x8::from_slice(simd, &interleaved[2 * i + 8..2 * i + 16]).into();
            let ev = _mm256_shuffle_ps::<0x88>(a, b);
            let od = _mm256_shuffle_ps::<0xDD>(a, b);
            let lv: f32x8<Avx2> =
                _mm256_castsi256_ps(_mm256_permute4x64_epi64::<0xD8>(_mm256_castps_si256(ev)))
                    .simd_into(simd);
            let rv: f32x8<Avx2> =
                _mm256_castsi256_ps(_mm256_permute4x64_epi64::<0xD8>(_mm256_castps_si256(od)))
                    .simd_into(simd);
            lv.store_slice(&mut left[i..i + 8]);
            rv.store_slice(&mut right[i..i + 8]);
            i += 8;
        }
        while i < n {
            left[i] = interleaved[2 * i];
            right[i] = interleaved[2 * i + 1];
            i += 1;
        }
    }
);

/// Vectorized `tonality_analysis` bin pass (bins `1..240`): computes
/// `tonality[i]`, `tonality2[i]`, `noisiness[i]`, `bin_e[i]`, and updates
/// `angle`, `d_angle`, `d2_angle` in 8-wide AVX2 with exact IEEE-754 arithmetic.
#[expect(
    clippy::too_many_arguments,
    reason = "encoder SIMD kernel mirrors libopus C function parameters"
)]
#[inline]
pub fn tonality_bins_pass(
    out: &[crate::kiss_fft::KissCpx; 480],
    angle_mem: &mut [f32; 240],
    d_angle_mem: &mut [f32; 240],
    d2_angle_mem: &mut [f32; 240],
    tonality: &mut [f32; 240],
    tonality2: &mut [f32; 240],
    noisiness: &mut [f32; 240],
    bin_e: &mut [f32; 240],
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        tonality_bins_avx2(
            avx2,
            out,
            angle_mem,
            d_angle_mem,
            d2_angle_mem,
            tonality,
            tonality2,
            noisiness,
            bin_e,
        );
        return;
    }
    tonality_bins_scalar(
        out,
        angle_mem,
        d_angle_mem,
        d2_angle_mem,
        tonality,
        tonality2,
        noisiness,
        bin_e,
    );
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "encoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn tonality_bins_avx2(
        simd: Avx2,
        out: &[crate::kiss_fft::KissCpx; 480],
        angle_mem: &mut [f32; 240],
        d_angle_mem: &mut [f32; 240],
        d2_angle_mem: &mut [f32; 240],
        tonality: &mut [f32; 240],
        tonality2: &mut [f32; 240],
        noisiness: &mut [f32; 240],
        bin_e: &mut [f32; 240],
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        const N: usize = 480;
        const N2: usize = 240;
        let pi4 = (core::f64::consts::PI
            * core::f64::consts::PI
            * core::f64::consts::PI
            * core::f64::consts::PI) as f32;
        let inv_2pi = f32x8::splat(simd, (0.5 / core::f64::consts::PI) as f32);
        let k_ton = f32x8::splat(simd, 40.0 * 16.0 * pi4);
        let one = f32x8::splat(simd, 1.0);
        let two = f32x8::splat(simd, 2.0);
        let quarter = f32x8::splat(simd, 0.25);
        let bias_t = f32x8::splat(simd, 0.015);
        let ca = f32x8::splat(simd, 0.431_579_74);
        let cb = f32x8::splat(simd, 0.678484);
        let cc = f32x8::splat(simd, 0.085_955_42);
        let ce = _mm256_set1_ps(core::f64::consts::PI as f32 / 2.0);
        let neg_ce = _mm256_set1_ps(-(core::f64::consts::PI as f32 / 2.0));
        let zero = _mm256_setzero_ps();
        let eps = _mm256_set1_ps(1e-18);
        let sign_bit = _mm256_set1_ps(-0.0);

        let fast_atan2_8 = |y: f32x8<Avx2>, x: f32x8<Avx2>| -> f32x8<Avx2> {
            let x2 = x * x;
            let y2 = y * y;
            let xy = x * y;
            let sum2: __m256 = (x2 + y2).into();
            let small = _mm256_cmp_ps::<_CMP_LT_OQ>(sum2, eps);
            let x2_lt_y2 = _mm256_cmp_ps::<_CMP_LT_OQ>(x2.into(), y2.into());
            let y_lt_0 = _mm256_cmp_ps::<_CMP_LT_OQ>(y.into(), zero);
            let xy_lt_0 = _mm256_cmp_ps::<_CMP_LT_OQ>(xy.into(), zero);
            let ce_y: f32x8<Avx2> = _mm256_blendv_ps(ce, neg_ce, y_lt_0).simd_into(simd);
            let ce_xy: f32x8<Avx2> = _mm256_blendv_ps(ce, neg_ce, xy_lt_0).simd_into(simd);

            let den1 = (y2 + cb * x2) * (y2 + cc * x2);
            let r1 = (-x * y * (y2 + ca * x2)) / den1 + ce_y;

            let den2 = (x2 + cb * y2) * (x2 + cc * y2);
            let r2 = (x * y * (x2 + ca * y2)) / den2 + ce_y - ce_xy;

            let res = _mm256_blendv_ps(r2.into(), r1.into(), x2_lt_y2);
            _mm256_andnot_ps(small, res).simd_into(simd)
        };

        let mut i = 1;
        while i + 8 <= N2 {
            let mut or_f = [0.0f32; 8];
            let mut oi_f = [0.0f32; 8];
            let mut or_b = [0.0f32; 8];
            let mut oi_b = [0.0f32; 8];
            for l in 0..8 {
                let k = i + l;
                or_f[l] = out[k].r;
                oi_f[l] = out[k].i;
                or_b[l] = out[N - k].r;
                oi_b[l] = out[N - k].i;
            }
            let orf = f32x8::from_slice(simd, &or_f);
            let oif = f32x8::from_slice(simd, &oi_f);
            let orb = f32x8::from_slice(simd, &or_b);
            let oib = f32x8::from_slice(simd, &oi_b);

            let be = orf * orf + orb * orb + oif * oif + oib * oib;
            be.store_slice(&mut bin_e[i..i + 8]);

            let x1r = orf + orb;
            let x1i = oif - oib;
            let x2r = oif + oib;
            let x2i = orb - orf;

            let angle = inv_2pi * fast_atan2_8(x1i, x1r);
            let prev_angle = f32x8::from_slice(simd, &angle_mem[i..i + 8]);
            let prev_d = f32x8::from_slice(simd, &d_angle_mem[i..i + 8]);
            let prev_d2 = f32x8::from_slice(simd, &d2_angle_mem[i..i + 8]);

            let d_angle = angle - prev_angle;
            let d2_angle = d_angle - prev_d;

            let angle2 = inv_2pi * fast_atan2_8(x2i, x2r);
            let d_angle2 = angle2 - angle;
            let d2_angle2 = d_angle2 - d_angle;

            let r1: f32x8<Avx2> = _mm256_round_ps::<
                { _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC },
            >(d2_angle.into())
            .simd_into(simd);
            let mut mod1 = d2_angle - r1;
            let abs1: f32x8<Avx2> = _mm256_andnot_ps(sign_bit, mod1.into()).simd_into(simd);
            mod1 = mod1 * mod1;
            mod1 = mod1 * mod1;

            let r2: f32x8<Avx2> = _mm256_round_ps::<
                { _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC },
            >(d2_angle2.into())
            .simd_into(simd);
            let mut mod2 = d2_angle2 - r2;
            let abs2: f32x8<Avx2> = _mm256_andnot_ps(sign_bit, mod2.into()).simd_into(simd);
            (abs1 + abs2).store_slice(&mut noisiness[i..i + 8]);
            mod2 = mod2 * mod2;
            mod2 = mod2 * mod2;

            let avg_mod = quarter * (prev_d2 + mod1 + two * mod2);
            let t1 = one / (one + k_ton * avg_mod) - bias_t;
            let t2 = one / (one + k_ton * mod2) - bias_t;
            t1.store_slice(&mut tonality[i..i + 8]);
            t2.store_slice(&mut tonality2[i..i + 8]);

            angle2.store_slice(&mut angle_mem[i..i + 8]);
            d_angle2.store_slice(&mut d_angle_mem[i..i + 8]);
            mod2.store_slice(&mut d2_angle_mem[i..i + 8]);
            i += 8;
        }
        tonality_bins_tail(
            out,
            angle_mem,
            d_angle_mem,
            d2_angle_mem,
            tonality,
            tonality2,
            noisiness,
            bin_e,
            i,
        );
    }
);

#[expect(
    clippy::too_many_arguments,
    reason = "encoder SIMD kernel mirrors libopus C function parameters"
)]
fn tonality_bins_scalar(
    out: &[crate::kiss_fft::KissCpx; 480],
    angle_mem: &mut [f32; 240],
    d_angle_mem: &mut [f32; 240],
    d2_angle_mem: &mut [f32; 240],
    tonality: &mut [f32; 240],
    tonality2: &mut [f32; 240],
    noisiness: &mut [f32; 240],
    bin_e: &mut [f32; 240],
) {
    tonality_bins_tail(
        out,
        angle_mem,
        d_angle_mem,
        d2_angle_mem,
        tonality,
        tonality2,
        noisiness,
        bin_e,
        1,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "encoder SIMD kernel mirrors libopus C function parameters"
)]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus tonality_analysis non-fused IEEE-754 mul+add"
)]
fn tonality_bins_tail(
    out: &[crate::kiss_fft::KissCpx; 480],
    angle_mem: &mut [f32; 240],
    d_angle_mem: &mut [f32; 240],
    d2_angle_mem: &mut [f32; 240],
    tonality: &mut [f32; 240],
    tonality2: &mut [f32; 240],
    noisiness: &mut [f32; 240],
    bin_e: &mut [f32; 240],
    start: usize,
) {
    const N: usize = 480;
    const N2: usize = 240;
    const CA: f32 = 0.431_579_74;
    const CB: f32 = 0.678484;
    const CC: f32 = 0.085_955_42;
    const CE: f32 = core::f64::consts::PI as f32 / 2.0;
    const MAGIC: f64 = 6_755_399_441_055_744.0;
    let pi4 = (core::f64::consts::PI
        * core::f64::consts::PI
        * core::f64::consts::PI
        * core::f64::consts::PI) as f32;
    let fast_atan2 = |y: f32, x: f32| -> f32 {
        let x2 = x * x;
        let y2 = y * y;
        if x2 + y2 < 1e-18 {
            return 0.0;
        }
        if x2 < y2 {
            let den = (y2 + CB * x2) * (y2 + CC * x2);
            -x * y * (y2 + CA * x2) / den + if y < 0.0 { -CE } else { CE }
        } else {
            let den = (x2 + CB * y2) * (x2 + CC * y2);
            x * y * (x2 + CA * y2) / den + if y < 0.0 { -CE } else { CE }
                - if x * y < 0.0 { -CE } else { CE }
        }
    };
    let f2i = |x: f32| ((f64::from(x) + MAGIC) - MAGIC) as i32;
    for i in start..N2 {
        bin_e[i] = out[i].r * out[i].r
            + out[N - i].r * out[N - i].r
            + out[i].i * out[i].i
            + out[N - i].i * out[N - i].i;
        let x1r = out[i].r + out[N - i].r;
        let x1i = out[i].i - out[N - i].i;
        let x2r = out[i].i + out[N - i].i;
        let x2i = out[N - i].r - out[i].r;

        let angle = (0.5 / core::f64::consts::PI) as f32 * fast_atan2(x1i, x1r);
        let d_angle = angle - angle_mem[i];
        let d2_angle = d_angle - d_angle_mem[i];

        let angle2 = (0.5 / core::f64::consts::PI) as f32 * fast_atan2(x2i, x2r);
        let d_angle2 = angle2 - angle;
        let d2_angle2 = d_angle2 - d_angle;

        let mut mod1 = d2_angle - f2i(d2_angle) as f32;
        noisiness[i] = mod1.abs();
        mod1 *= mod1;
        mod1 *= mod1;

        let mut mod2 = d2_angle2 - f2i(d2_angle2) as f32;
        noisiness[i] += mod2.abs();
        mod2 *= mod2;
        mod2 *= mod2;

        let avg_mod = 0.25 * (d2_angle_mem[i] + mod1 + 2.0 * mod2);
        tonality[i] = 1.0 / (1.0 + 40.0 * 16.0 * pi4 * avg_mod) - 0.015;
        tonality2[i] = 1.0 / (1.0 + 40.0 * 16.0 * pi4 * mod2) - 0.015;

        angle_mem[i] = angle2;
        d_angle_mem[i] = d_angle2;
        d2_angle_mem[i] = mod2;
    }
}

/// Vectorized in-place 5-tap FIR filter (`celt_fir5`) matching exact left-to-right
/// IEEE-754 non-fused accumulation order by sweeping backwards in 8-wide AVX2.
#[inline]
pub fn celt_fir5_enc(x: &mut [f32], num: &[f32; 5]) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if x.len() >= 13
        && let Some(avx2) = crate::arch::cpu_avx2()
    {
        celt_fir5_avx2(avx2, x, num);
        return;
    }
    celt_fir5_scalar(x, num);
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches libopus celt_fir5 non-fused IEEE-754 mul+add"
    )]
    fn celt_fir5_avx2(simd: Avx2, x: &mut [f32], num: &[f32; 5]) {
        let n = x.len();
        // Compute the first 5 samples in forward order before modifying `x` in place.
        let mut head = [0.0f32; 5];
        let mut mem = [0.0f32; 5];
        for i in 0..5 {
            let orig = x[i];
            let mut s = orig;
            s += num[0] * mem[0];
            s += num[1] * mem[1];
            s += num[2] * mem[2];
            s += num[3] * mem[3];
            s += num[4] * mem[4];
            mem[4] = mem[3];
            mem[3] = mem[2];
            mem[2] = mem[1];
            mem[1] = mem[0];
            mem[0] = orig;
            head[i] = s;
        }
        let n0 = f32x8::splat(simd, num[0]);
        let n1 = f32x8::splat(simd, num[1]);
        let n2 = f32x8::splat(simd, num[2]);
        let n3 = f32x8::splat(simd, num[3]);
        let n4 = f32x8::splat(simd, num[4]);
        let mut i = n;
        while i >= 13 {
            i -= 8;
            let mut s = f32x8::from_slice(simd, &x[i..i + 8]);
            s += n0 * f32x8::from_slice(simd, &x[i - 1..i + 7]);
            s += n1 * f32x8::from_slice(simd, &x[i - 2..i + 6]);
            s += n2 * f32x8::from_slice(simd, &x[i - 3..i + 5]);
            s += n3 * f32x8::from_slice(simd, &x[i - 4..i + 4]);
            s += n4 * f32x8::from_slice(simd, &x[i - 5..i + 3]);
            s.store_slice(&mut x[i..i + 8]);
        }
        while i > 5 {
            i -= 1;
            let mut s = x[i];
            s += num[0] * x[i - 1];
            s += num[1] * x[i - 2];
            s += num[2] * x[i - 3];
            s += num[3] * x[i - 4];
            s += num[4] * x[i - 5];
            x[i] = s;
        }
        x[..5].copy_from_slice(&head);
    }
);

#[expect(
    clippy::suboptimal_flops,
    reason = "matches libopus celt_fir5 non-fused IEEE-754 mul+add"
)]
fn celt_fir5_scalar(x: &mut [f32], num: &[f32; 5]) {
    let mut mem = [0.0f32; 5];
    for sample in x.iter_mut() {
        let orig = *sample;
        let mut sum = orig;
        sum += num[0] * mem[0];
        sum += num[1] * mem[1];
        sum += num[2] * mem[2];
        sum += num[3] * mem[3];
        sum += num[4] * mem[4];
        mem[4] = mem[3];
        mem[3] = mem[2];
        mem[2] = mem[1];
        mem[1] = mem[0];
        mem[0] = orig;
        *sample = sum;
    }
}

/// Accumulates factor-2 pitch downsampling (`0.5 * x[2*i] + 0.25 * x[2*i - 1] + 0.25 * x[2*i + 1]`)
/// into `lp[..]` for `i = 1..=lp.len()` (bit-exact with `pitch_downsample`).
#[inline]
pub fn pitch_downsample_accum_f2(lp: &mut [f32], x_k: &[f32]) {
    let n = lp.len();
    if n == 0 {
        return;
    }
    let avail = (x_k.len().saturating_sub(2)) / 2;
    let count = n.min(avail);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        pitch_downsample_f2_avx2(avx2, &mut lp[..count], x_k);
        return;
    }
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches libopus pitch_downsample non-fused IEEE-754 mul+add"
    )]
    for (i, o) in lp[..count].iter_mut().enumerate() {
        let base = 2 * i + 1;
        *o += 0.5 * x_k[base + 1] + 0.25 * x_k[base] + 0.25 * x_k[base + 2];
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::suboptimal_flops,
        reason = "matches libopus pitch_downsample non-fused IEEE-754 mul+add"
    )]
    fn pitch_downsample_f2_avx2(simd: Avx2, lp: &mut [f32], x_k: &[f32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;

        let n = lp.len();
        let half = f32x8::splat(simd, 0.5);
        let qtr = f32x8::splat(simd, 0.25);
        let mut i = 0;
        while i + 8 <= n {
            let base = 2 * i + 1;
            let a: __m256 = f32x8::from_slice(simd, &x_k[base..base + 8]).into();
            let b: __m256 = f32x8::from_slice(simd, &x_k[base + 8..base + 16]).into();
            let wm1_v = _mm256_castsi256_ps(_mm256_permute4x64_epi64::<0xD8>(_mm256_castps_si256(
                _mm256_shuffle_ps::<0x88>(a, b),
            )));
            let w0: f32x8<Avx2> = _mm256_castsi256_ps(_mm256_permute4x64_epi64::<0xD8>(
                _mm256_castps_si256(_mm256_shuffle_ps::<0xDD>(a, b)),
            ))
            .simd_into(simd);
            let lo128 = _mm256_castps256_ps128(wm1_v);
            let hi128 = _mm256_extractf128_ps::<1>(wm1_v);
            let tail_v = _mm_set_ss(x_k[base + 16]);
            let t_lo = _mm_shuffle_ps::<0x0E>(lo128, hi128);
            let wp1_lo = _mm_shuffle_ps::<0x99>(lo128, t_lo);
            let t_hi = _mm_shuffle_ps::<0x0E>(hi128, tail_v);
            let wp1_hi = _mm_shuffle_ps::<0x99>(hi128, t_hi);
            let wm1: f32x8<Avx2> = wm1_v.simd_into(simd);
            let wp1: f32x8<Avx2> = _mm256_set_m128(wp1_hi, wp1_lo).simd_into(simd);
            let cur = f32x8::from_slice(simd, &lp[i..i + 8]);
            let term = (half * w0 + qtr * wm1) + qtr * wp1;
            (cur + term).store_slice(&mut lp[i..i + 8]);
            i += 8;
        }
        while i < n {
            let base = 2 * i + 1;
            lp[i] += 0.5 * x_k[base + 1] + 0.25 * x_k[base] + 0.25 * x_k[base + 2];
            i += 1;
        }
    }
);

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;

    struct Lcg(u32);
    impl Lcg {
        const fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            self.0
        }
        fn f32(&mut self) -> f32 {
            let u = (self.next_u32() >> 9) as f32 / (1u32 << 23) as f32;
            u.mul_add(2.0, -1.0)
        }
        const fn i8(&mut self) -> i8 {
            (self.next_u32() >> 24) as i8
        }
        const fn i32(&mut self) -> i32 {
            self.next_u32() as i32
        }
    }

    fn assert_f32_bits_eq(got: &[f32], want: &[f32], ctx: &str) {
        assert_eq!(got.len(), want.len(), "{ctx}: len mismatch");
        for (i, (&a, &b)) in got.iter().zip(want).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "{ctx}[{i}]: got={a} ({:#x}) want={b} ({:#x})",
                a.to_bits(),
                b.to_bits()
            );
        }
    }

    #[test]
    fn inner_prods_and_fir_match_fallback_bitexact() {
        let mut rng = Lcg(0xA1B2_C3D4);
        for &n in &[0usize, 1, 3, 4, 5, 7, 8, 15, 16, 31, 64, 129] {
            let x: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let y0: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let y1: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let got = inner_prods_sse(&x, [&y0, &y1], n);
            let want = inner_prods_sse_fallback(&x, [&y0, &y1]);
            assert_f32_bits_eq(&got, &want, "inner_prods_sse");
        }

        for &ord in &[4usize, 5, 10, 12] {
            for &groups in &[4usize, 8, 12, 32] {
                let x: Vec<f32> = (0..ord + groups).map(|_| rng.f32()).collect();
                let rnum: Vec<f32> = (0..ord).map(|_| rng.f32()).collect();
                for sse in [false, true] {
                    let mut got = vec![0.0f32; groups];
                    let mut want = vec![0.0f32; groups];
                    celt_fir_groups(&x, &rnum, &mut got, sse);
                    celt_fir_groups_fallback(&x, &rnum, &mut want, sse);
                    assert_f32_bits_eq(&got, &want, "celt_fir_groups");
                }
            }
        }
    }

    #[test]
    fn mlp_tone_scale_and_spreading_match_scalar_bitexact() {
        let mut rng = Lcg(0xDEAD_BEEF);
        for &rows in &[24usize, 32] {
            let cols = 17usize;
            let stride = rows;
            let weights: Vec<i8> = (0..cols * stride).map(|_| rng.i8()).collect();
            let x: Vec<f32> = (0..cols).map(|_| rng.f32()).collect();
            let mut got: Vec<f32> = (0..rows).map(|_| rng.f32()).collect();
            let mut want = got.clone();
            gemm_accum_simd(&mut got, &weights, rows, cols, stride, &x);
            #[expect(clippy::suboptimal_flops, reason = "reference non-fused accumulation")]
            for (j, &xj) in x.iter().enumerate() {
                for r in 0..rows {
                    want[r] += f32::from(weights[j * stride + r]) * xj;
                }
            }
            assert_f32_bits_eq(&got, &want, "gemm_accum_simd");
        }

        let tone_x: Vec<f32> = (0..256).map(|_| rng.f32()).collect();
        let mut acc_got = [0.5f32; 8];
        let mut acc_want = acc_got;
        tone_sums_8(&mut acc_got, &tone_x, 3, 180);
        tone_sums_8_scalar(&mut acc_want, &tone_x, 3, 180);
        assert_f32_bits_eq(&acc_got, &acc_want, "tone_sums_8");

        for &n in &[0usize, 1, 7, 8, 9, 17, 64] {
            let src: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let mut dst = vec![0.0f32; n];
            let gain = 0.375f32;
            scale_copy_f32(&mut dst, &src, gain);
            let want: Vec<f32> = src.iter().map(|&v| v * gain).collect();
            assert_f32_bits_eq(&dst, &want, "scale_copy_f32");

            let mut inp = src.clone();
            scale_in_place_f32(&mut inp, gain);
            assert_f32_bits_eq(&inp, &want, "scale_in_place_f32");

            let yi: Vec<i32> = (0..n).map(|_| rng.i32()).collect();
            let mut xf = vec![0.0f32; n];
            i32_to_f32_scaled(&mut xf, &yi, gain);
            let wf: Vec<f32> = yi.iter().map(|&v| v as f32 * gain).collect();
            assert_f32_bits_eq(&xf, &wf, "i32_to_f32_scaled");

            let got_c = spreading_counts(&src);
            let nf = n as f32;
            let mut want_c = [0i32; 3];
            for &xv in &src {
                let x2n = xv * xv * nf;
                want_c[0] += i32::from(x2n < 0.25);
                want_c[1] += i32::from(x2n < 0.0625);
                want_c[2] += i32::from(x2n < 0.015625);
            }
            assert_eq!(got_c, want_c, "spreading_counts n={n}");
        }
    }

    #[test]
    fn xcorr_comb_preemph_haar_and_stereo_match_scalar_bitexact() {
        let mut rng = Lcg(0xCAFE_BABE);
        for &n in &[1usize, 7, 8, 15, 32, 65] {
            for &lags in &[1usize, 3, 4, 7, 8, 13, 24] {
                let x: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
                let y: Vec<f32> = (0..n + lags + 8).map(|_| rng.f32()).collect();
                for sse in [false, true] {
                    let mut got = vec![0.0f32; lags];
                    let mut want = vec![0.0f32; lags];
                    xcorr_lags_non_fma(&x, &y, &mut got, sse);
                    xcorr_lags_fallback(&x, &y, &mut want, sse);
                    assert_f32_bits_eq(&got, &want, "xcorr_lags_non_fma");
                }
            }
        }

        for &n in &[1usize, 7, 8, 15, 16, 45] {
            let xs: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let past0: Vec<f32> = (0..n + 4).map(|_| rng.f32()).collect();
            let past1: Vec<f32> = (0..n + 4).map(|_| rng.f32()).collect();
            let window: Vec<f32> = (0..n).map(|i| (i as f32) / (n.max(1) as f32)).collect();
            let (g0, g1) = ([0.3, 0.2, 0.1], [0.4, 0.15, 0.05]);
            for sse in [false, true] {
                let mut got = vec![0.0f32; n];
                let mut want = vec![0.0f32; n];
                comb_filter_const_enc(&mut got, &xs, &past0, g0[0], g0[1], g0[2], sse);
                comb_filter_const_fallback(&mut want, &xs, &past0, g0[0], g0[1], g0[2], sse);
                assert_f32_bits_eq(&got, &want, "comb_filter_const_enc");
            }
            let mut got = vec![0.0f32; n];
            let mut want = vec![0.0f32; n];
            comb_filter_crossfade_enc(&mut got, &xs, &past0, &past1, &window, g0, g1);
            comb_filter_crossfade_fallback(&mut want, &xs, &past0, &past1, &window, g0, g1);
            assert_f32_bits_eq(&got, &want, "comb_filter_crossfade_enc");
        }

        for &n in &[0usize, 1, 7, 8, 9, 31, 64] {
            let inp: Vec<f32> = (0..n).map(|_| rng.f32() * 3.0).collect();
            for clip in [false, true] {
                let mut got = vec![0.0f32; n];
                let m_got = celt_preemphasis_enc(&mut got, &inp, 0.85, 12.5, clip);
                let mut want = vec![0.0f32; n];
                let mut m_want = 12.5f32;
                for (y, &v) in want.iter_mut().zip(&inp) {
                    let mut x = v * 32768.0;
                    if clip {
                        x = x.clamp(-65536.0, 65536.0);
                    }
                    *y = x - m_want;
                    m_want = x * 0.85;
                }
                assert_f32_bits_eq(&got, &want, "celt_preemphasis_enc");
                assert_eq!(
                    m_got.to_bits(),
                    m_want.to_bits(),
                    "celt_preemphasis_enc mem"
                );
            }

            let want_max = inp.iter().fold(0.25f32, |acc, &v| acc.max(v.abs()));
            assert_eq!(
                max_abs_f32(&inp, 0.25).to_bits(),
                want_max.to_bits(),
                "max_abs_f32 n={n}"
            );

            let mut hx_got: Vec<f32> = (0..2 * n).map(|_| rng.f32()).collect();
            let mut hx_want = hx_got.clone();
            haar1_stride1(&mut hx_got);
            for pair in hx_want.as_chunks_mut::<2>().0 {
                let tmp1 = core::f32::consts::FRAC_1_SQRT_2 * pair[0];
                let tmp2 = core::f32::consts::FRAC_1_SQRT_2 * pair[1];
                pair[0] = tmp1 + tmp2;
                pair[1] = tmp1 - tmp2;
            }
            assert_f32_bits_eq(&hx_got, &hx_want, "haar1_stride1");

            let mut sx_got: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let mut sy_got: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let mut sx_want = sx_got.clone();
            let mut sy_want = sy_got.clone();
            stereo_split_f32(&mut sx_got, &mut sy_got);
            for (x, y) in sx_want.iter_mut().zip(&mut sy_want) {
                let l = core::f32::consts::FRAC_1_SQRT_2 * *x;
                let r = core::f32::consts::FRAC_1_SQRT_2 * *y;
                *x = l + r;
                *y = r - l;
            }
            assert_f32_bits_eq(&sx_got, &sx_want, "stereo_split_f32 x");
            assert_f32_bits_eq(&sy_got, &sy_want, "stereo_split_f32 y");

            let inter: Vec<f32> = (0..2 * n).map(|_| rng.f32()).collect();
            let (mut lg, mut rg) = (vec![0.0; n], vec![0.0; n]);
            let (mut lw, mut rw) = (vec![0.0; n], vec![0.0; n]);
            deinterleave_stereo_f32(&inter, &mut lg, &mut rg);
            for i in 0..n {
                lw[i] = inter[2 * i];
                rw[i] = inter[2 * i + 1];
            }
            assert_f32_bits_eq(&lg, &lw, "deinterleave left");
            assert_f32_bits_eq(&rg, &rw, "deinterleave right");
        }
    }

    #[test]
    fn mdct_fir5_downsample_and_tonality_match_scalar_bitexact() {
        let mut rng = Lcg(0x55AA_1234);
        let overlap = 120usize;
        for &n2 in &[60usize, 120, 240, 480] {
            let n4 = n2 / 2;
            let input: Vec<f32> = (0..n2 + overlap).map(|_| rng.f32()).collect();
            let window: Vec<f32> = (0..overlap).map(|_| rng.f32().abs()).collect();
            let t0: Vec<f32> = (0..n4).map(|_| rng.f32()).collect();
            let t1: Vec<f32> = (0..n4).map(|_| rng.f32()).collect();
            let bitrev: Vec<i16> = (0..n4).map(|i| (n4 - 1 - i) as i16).collect();
            let mut f_got = vec![crate::kiss_fft::KissCpx::default(); n4];
            let mut f_want = vec![crate::kiss_fft::KissCpx::default(); n4];
            mdct_forward_pre(
                &input, &window, &t0, &t1, &bitrev, &mut f_got, n2, overlap, 0.25,
            );
            mdct_forward_pre_scalar(
                &input,
                &window,
                &t0,
                &t1,
                &bitrev,
                &mut f_want,
                n2,
                overlap,
                0.25,
            );
            for i in 0..n4 {
                assert_eq!(f_got[i].r.to_bits(), f_want[i].r.to_bits());
                assert_eq!(f_got[i].i.to_bits(), f_want[i].i.to_bits());
            }

            let mut out_got = vec![0.0f32; n2];
            let mut out_want = vec![0.0f32; n2];
            mdct_forward_post_stride1(&f_got, &t0, &t1, &mut out_got);
            #[expect(clippy::suboptimal_flops, reason = "reference non-fused post-rotation")]
            for (i, fp) in f_got.iter().enumerate() {
                out_want[2 * i] = fp.i * t1[i] - fp.r * t0[i];
                out_want[n2 - 1 - 2 * i] = fp.r * t1[i] + fp.i * t0[i];
            }
            assert_f32_bits_eq(&out_got, &out_want, "mdct_forward_post_stride1");
        }

        let num = [0.2f32, -0.15, 0.08, -0.04, 0.02];
        for &n in &[0usize, 1, 5, 12, 13, 14, 21, 64, 240] {
            let mut got: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let mut want = got.clone();
            celt_fir5_enc(&mut got, &num);
            celt_fir5_scalar(&mut want, &num);
            assert_f32_bits_eq(&got, &want, "celt_fir5_enc");
        }

        for &n in &[0usize, 1, 7, 8, 9, 16, 17, 240] {
            let x_k: Vec<f32> = (0..2 * n + 2).map(|_| rng.f32()).collect();
            let mut got: Vec<f32> = (0..n).map(|_| rng.f32()).collect();
            let mut want = got.clone();
            pitch_downsample_accum_f2(&mut got, &x_k);
            #[expect(clippy::suboptimal_flops, reason = "reference non-fused downsampling")]
            for (i, o) in want.iter_mut().enumerate() {
                let base = 2 * i + 1;
                *o += 0.5 * x_k[base + 1] + 0.25 * x_k[base] + 0.25 * x_k[base + 2];
            }
            assert_f32_bits_eq(&got, &want, "pitch_downsample_accum_f2");
        }

        let out: [crate::kiss_fft::KissCpx; 480] =
            core::array::from_fn(|_| crate::kiss_fft::KissCpx::new(rng.f32(), rng.f32()));
        let mut a1 = [0.0f32; 240];
        let mut da1 = [0.0f32; 240];
        let mut d2a1 = [0.0f32; 240];
        for i in 0..240 {
            a1[i] = rng.f32();
            da1[i] = rng.f32();
            d2a1[i] = rng.f32();
        }
        let (mut a2, mut da2, mut d2a2) = (a1, da1, d2a1);
        let (mut t1, mut t2, mut n1, mut b1) = ([0.0; 240], [0.0; 240], [0.0; 240], [0.0; 240]);
        let (mut t1s, mut t2s, mut n1s, mut b1s) = ([0.0; 240], [0.0; 240], [0.0; 240], [0.0; 240]);
        tonality_bins_pass(
            &out, &mut a1, &mut da1, &mut d2a1, &mut t1, &mut t2, &mut n1, &mut b1,
        );
        tonality_bins_scalar(
            &out, &mut a2, &mut da2, &mut d2a2, &mut t1s, &mut t2s, &mut n1s, &mut b1s,
        );
        assert_f32_bits_eq(&a1, &a2, "tonality angle");
        assert_f32_bits_eq(&da1, &da2, "tonality d_angle");
        assert_f32_bits_eq(&d2a1, &d2a2, "tonality d2_angle");
        assert_f32_bits_eq(&t1, &t1s, "tonality");
        assert_f32_bits_eq(&t2, &t2s, "tonality2");
        assert_f32_bits_eq(&n1, &n1s, "noisiness");
        assert_f32_bits_eq(&b1, &b1s, "bin_e");
    }
}
