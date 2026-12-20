//! Decoder SIMD kernels built on `fearless_simd` without `unsafe`.

use crate::Arch;
use crate::kiss_fft::KissFftState;
use crate::modes::CeltMode;
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
use fearless_simd::{Avx2, Sse2, f32x8, i16x16, i32x8};
#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
use fearless_simd::{f32x4, prelude::*};

const MDCT_MAX_N4: usize = 480;
const VERY_SMALL: f32 = 1e-30;
const DEEMPH_SCALE: f32 = 1.0 / 32768.0;

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches non-fused SimdFloat::mul_add on SSE2 and WASM SIMD128"
)]
#[inline(always)]
fn scalar_mla<const FUSED: bool>(a: f32, b: f32, c: f32) -> f32 {
    if FUSED { a.mul_add(b, c) } else { a * b + c }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn rev8(simd: Avx2, v: f32x8<Avx2>) -> f32x8<Avx2> {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let idx = _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0);
        _mm256_permutevar8x32_ps(v.into(), idx).simd_into(simd)
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn interleave8(simd: Avx2, a: f32x8<Avx2>, b: f32x8<Avx2>) -> (f32x8<Avx2>, f32x8<Avx2>) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let (a, b): (__m256, __m256) = (a.into(), b.into());
        let lo = _mm256_unpacklo_ps(a, b);
        let hi = _mm256_unpackhi_ps(a, b);
        (
            _mm256_permute2f128_ps::<0x20>(lo, hi).simd_into(simd),
            _mm256_permute2f128_ps::<0x31>(lo, hi).simd_into(simd),
        )
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn deinterleave_even8(simd: Avx2, src: &[f32]) -> f32x8<Avx2> {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let v0: __m256 = f32x8::from_slice(simd, &src[..8]).into();
        let v1: __m256 = f32x8::from_slice(simd, &src[8..16]).into();
        let p0 = _mm256_permute2f128_ps::<0x20>(v0, v1);
        let p1 = _mm256_permute2f128_ps::<0x31>(v0, v1);
        _mm256_shuffle_ps::<0x88>(p0, p1).simd_into(simd)
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[inline(always)]
    fn deinterleave_odd_rev8(simd: Avx2, src: &[f32]) -> f32x8<Avx2> {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let v0: __m256 = f32x8::from_slice(simd, &src[..8]).into();
        let v1: __m256 = f32x8::from_slice(simd, &src[8..16]).into();
        let p0 = _mm256_permute2f128_ps::<0x20>(v0, v1);
        let p1 = _mm256_permute2f128_ps::<0x31>(v0, v1);
        let odd = _mm256_shuffle_ps::<0xDD>(p0, p1);
        let idx = _mm256_setr_epi32(7, 6, 5, 4, 3, 2, 1, 0);
        _mm256_permutevar8x32_ps(odd, idx).simd_into(simd)
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
fn mdct_prerot_avx2(
    simd: Avx2,
    input: &[f32],
    bitrev: &[i16],
    t0: &[f32],
    t1: &[f32],
    n2: usize,
    n4: usize,
    stride: usize,
    re: &mut [f32],
    im: &mut [f32],
) {
    let chunks = n4 & !7;
    if stride == 1 {
        for i in (0..chunks).step_by(8) {
            let x1 = deinterleave_even8(simd, &input[2 * i..2 * i + 16]);
            let x2 = deinterleave_odd_rev8(simd, &input[n2 - 16 - 2 * i..n2 - 2 * i]);
            let tv0 = f32x8::from_slice(simd, &t0[i..i + 8]);
            let tv1 = f32x8::from_slice(simd, &t1[i..i + 8]);
            let yr = x1.mul_add(tv1, x2 * tv0).to_array();
            let yi = x2.mul_add(-tv1, x1 * tv0).to_array();
            let revs = &bitrev[i..i + 8];
            for k in 0..8 {
                let r = revs[k] as usize;
                re[r] = yi[k];
                im[r] = yr[k];
            }
        }
    } else {
        let step = 2 * stride;
        let last = stride * (n2 - 1);
        for i in (0..chunks).step_by(8) {
            let mut a1 = [0.0f32; 8];
            let mut a2 = [0.0f32; 8];
            for k in 0..8 {
                let off = (i + k) * step;
                a1[k] = input[off];
                a2[k] = input[last - off];
            }
            let x1 = f32x8::simd_from(simd, a1);
            let x2 = f32x8::simd_from(simd, a2);
            let tv0 = f32x8::from_slice(simd, &t0[i..i + 8]);
            let tv1 = f32x8::from_slice(simd, &t1[i..i + 8]);
            let yr = x1.mul_add(tv1, x2 * tv0).to_array();
            let yi = x2.mul_add(-tv1, x1 * tv0).to_array();
            let revs = &bitrev[i..i + 8];
            for k in 0..8 {
                let r = revs[k] as usize;
                re[r] = yi[k];
                im[r] = yr[k];
            }
        }
    }
    let step = 2 * stride;
    let last = stride * (n2 - 1);
    for i in chunks..n4 {
        let off = i * step;
        let x1 = input[off];
        let x2 = input[last - off];
        let yr = x1.mul_add(t1[i], x2 * t0[i]);
        let yi = x2.mul_add(-t1[i], x1 * t0[i]);
        let r = bitrev[i] as usize;
        re[r] = yi;
        im[r] = yr;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
fn mdct_postrot_tdac_avx2(
    simd: Avx2,
    re: &[f32],
    im: &[f32],
    t0: &[f32],
    t1: &[f32],
    output: &mut [f32],
    window: &[f32],
    overlap: usize,
    n2: usize,
    n4: usize,
) {
    let overlap2 = overlap / 2;
    let out = &mut output[overlap2..overlap2 + n2];
    let half = (n4 + 1) >> 1;
    let v_end = (n4 / 2) & !7;
    for i in (0..v_end).step_by(8) {
        let im0 = f32x8::from_slice(simd, &re[i..i + 8]);
        let re0 = f32x8::from_slice(simd, &im[i..i + 8]);
        let t0a = f32x8::from_slice(simd, &t0[i..i + 8]);
        let t1a = f32x8::from_slice(simd, &t1[i..i + 8]);
        let yr0 = im0.mul_add(t1a, re0 * t0a);
        let yi0 = im0.mul_add(-t0a, re0 * t1a);

        let jb = n4 - 8 - i;
        let im1 = f32x8::from_slice(simd, &re[jb..jb + 8]);
        let re1 = f32x8::from_slice(simd, &im[jb..jb + 8]);
        let t0b = f32x8::from_slice(simd, &t0[jb..jb + 8]);
        let t1b = f32x8::from_slice(simd, &t1[jb..jb + 8]);
        let yr1_f = im1.mul_add(t1b, re1 * t0b);
        let yi1_f = im1.mul_add(-t0b, re1 * t1b);

        let (lo0, lo1) = interleave8(simd, yr0, rev8(simd, yi1_f));
        let (hi0, hi1) = interleave8(simd, yr1_f, rev8(simd, yi0));
        lo0.store_slice(&mut out[2 * i..2 * i + 8]);
        lo1.store_slice(&mut out[2 * i + 8..2 * i + 16]);
        let hb = n2 - 16 - 2 * i;
        hi0.store_slice(&mut out[hb..hb + 8]);
        hi1.store_slice(&mut out[hb + 8..hb + 16]);
    }
    for i in v_end..half {
        let (im0, re0) = (re[i], im[i]);
        let yr0 = im0.mul_add(t1[i], re0 * t0[i]);
        let yi0 = im0.mul_add(-t0[i], re0 * t1[i]);
        let j = n4 - 1 - i;
        let (im1, re1) = (re[j], im[j]);
        let yr1 = im1.mul_add(t1[j], re1 * t0[j]);
        let yi1 = im1.mul_add(-t0[j], re1 * t1[j]);
        out[2 * i] = yr0;
        out[n2 - 1 - 2 * i] = yi0;
        out[n2 - 2 - 2 * i] = yr1;
        out[2 * i + 1] = yi1;
    }

    let (head, tail) = output[..overlap].split_at_mut(overlap2);
    let (w_head, w_tail) = window[..overlap].split_at(overlap2);
    let tdac_v = overlap2 & !7;
    for i in (0..tdac_v).step_by(8) {
        let tb = overlap2 - 8 - i;
        let a = f32x8::from_slice(simd, &head[i..i + 8]);
        let b = rev8(simd, f32x8::from_slice(simd, &tail[tb..tb + 8]));
        let wp1 = f32x8::from_slice(simd, &w_head[i..i + 8]);
        let wp2 = rev8(simd, f32x8::from_slice(simd, &w_tail[tb..tb + 8]));
        b.mul_add(-wp1, a * wp2).store_slice(&mut head[i..i + 8]);
        rev8(simd, b.mul_add(wp2, a * wp1)).store_slice(&mut tail[tb..tb + 8]);
    }
    for i in tdac_v..overlap2 {
        let tb = overlap2 - 1 - i;
        let (a, b) = (head[i], tail[tb]);
        let (wp1, wp2) = (w_head[i], w_tail[tb]);
        head[i] = b.mul_add(-wp1, a * wp2);
        tail[tb] = b.mul_add(wp2, a * wp1);
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
fn mdct_prerot_v4<S: Simd, const FUSED: bool>(
    simd: S,
    input: &[f32],
    bitrev: &[i16],
    t0: &[f32],
    t1: &[f32],
    n2: usize,
    n4: usize,
    stride: usize,
    re: &mut [f32],
    im: &mut [f32],
) {
    let chunks = n4 & !3;
    let step = 2 * stride;
    let last = stride * (n2 - 1);
    for i in (0..chunks).step_by(4) {
        let (x1, x2) = if stride == 1 {
            let a = f32x4::from_slice(simd, &input[2 * i..2 * i + 4]);
            let b = f32x4::from_slice(simd, &input[2 * i + 4..2 * i + 8]);
            let (ev, _) = simd.deinterleave_f32x4(a, b);
            let rb = n2 - 8 - 2 * i;
            let c = f32x4::from_slice(simd, &input[rb..rb + 4]);
            let d = f32x4::from_slice(simd, &input[rb + 4..rb + 8]);
            let (_, od) = simd.deinterleave_f32x4(c, d);
            (ev, simd.reverse_f32x4(od))
        } else {
            let a1 = core::array::from_fn(|k| input[(i + k) * step]);
            let a2 = core::array::from_fn(|k| input[last - (i + k) * step]);
            (f32x4::simd_from(simd, a1), f32x4::simd_from(simd, a2))
        };
        let tv0 = f32x4::from_slice(simd, &t0[i..i + 4]);
        let tv1 = f32x4::from_slice(simd, &t1[i..i + 4]);
        let yr = x1.mul_add(tv1, x2 * tv0).to_array();
        let yi = x2.mul_add(-tv1, x1 * tv0).to_array();
        for k in 0..4 {
            let r = bitrev[i + k] as usize;
            re[r] = yi[k];
            im[r] = yr[k];
        }
    }
    for i in chunks..n4 {
        let off = i * step;
        let (x1, x2) = (input[off], input[last - off]);
        let r = bitrev[i] as usize;
        re[r] = scalar_mla::<FUSED>(x2, -t1[i], x1 * t0[i]);
        im[r] = scalar_mla::<FUSED>(x1, t1[i], x2 * t0[i]);
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
fn mdct_postrot_tdac_v4<S: Simd, const FUSED: bool>(
    simd: S,
    re: &[f32],
    im: &[f32],
    t0: &[f32],
    t1: &[f32],
    output: &mut [f32],
    window: &[f32],
    overlap: usize,
    n2: usize,
    n4: usize,
) {
    let overlap2 = overlap / 2;
    let out = &mut output[overlap2..overlap2 + n2];
    let half = (n4 + 1) >> 1;
    let v_end = (n4 / 2) & !3;
    for i in (0..v_end).step_by(4) {
        let im0 = f32x4::from_slice(simd, &re[i..i + 4]);
        let re0 = f32x4::from_slice(simd, &im[i..i + 4]);
        let t0a = f32x4::from_slice(simd, &t0[i..i + 4]);
        let t1a = f32x4::from_slice(simd, &t1[i..i + 4]);
        let yr0 = im0.mul_add(t1a, re0 * t0a);
        let yi0 = im0.mul_add(-t0a, re0 * t1a);

        let jb = n4 - 4 - i;
        let im1 = f32x4::from_slice(simd, &re[jb..jb + 4]);
        let re1 = f32x4::from_slice(simd, &im[jb..jb + 4]);
        let t0b = f32x4::from_slice(simd, &t0[jb..jb + 4]);
        let t1b = f32x4::from_slice(simd, &t1[jb..jb + 4]);
        let yr1_f = im1.mul_add(t1b, re1 * t0b);
        let yi1_f = im1.mul_add(-t0b, re1 * t1b);

        let (lo0, lo1) = simd.interleave_f32x4(yr0, simd.reverse_f32x4(yi1_f));
        let (hi0, hi1) = simd.interleave_f32x4(yr1_f, simd.reverse_f32x4(yi0));
        lo0.store_slice(&mut out[2 * i..2 * i + 4]);
        lo1.store_slice(&mut out[2 * i + 4..2 * i + 8]);
        let hb = n2 - 8 - 2 * i;
        hi0.store_slice(&mut out[hb..hb + 4]);
        hi1.store_slice(&mut out[hb + 4..hb + 8]);
    }
    for i in v_end..half {
        let (im0, re0) = (re[i], im[i]);
        let yr0 = scalar_mla::<FUSED>(im0, t1[i], re0 * t0[i]);
        let yi0 = scalar_mla::<FUSED>(im0, -t0[i], re0 * t1[i]);
        let j = n4 - 1 - i;
        let (im1, re1) = (re[j], im[j]);
        let yr1 = scalar_mla::<FUSED>(im1, t1[j], re1 * t0[j]);
        let yi1 = scalar_mla::<FUSED>(im1, -t0[j], re1 * t1[j]);
        out[2 * i] = yr0;
        out[n2 - 1 - 2 * i] = yi0;
        out[n2 - 2 - 2 * i] = yr1;
        out[2 * i + 1] = yi1;
    }

    let (head, tail) = output[..overlap].split_at_mut(overlap2);
    let (w_head, w_tail) = window[..overlap].split_at(overlap2);
    let tdac_v = overlap2 & !3;
    for i in (0..tdac_v).step_by(4) {
        let tb = overlap2 - 4 - i;
        let a = f32x4::from_slice(simd, &head[i..i + 4]);
        let b = simd.reverse_f32x4(f32x4::from_slice(simd, &tail[tb..tb + 4]));
        let wp1 = f32x4::from_slice(simd, &w_head[i..i + 4]);
        let wp2 = simd.reverse_f32x4(f32x4::from_slice(simd, &w_tail[tb..tb + 4]));
        b.mul_add(-wp1, a * wp2).store_slice(&mut head[i..i + 4]);
        simd.reverse_f32x4(b.mul_add(wp2, a * wp1))
            .store_slice(&mut tail[tb..tb + 4]);
    }
    for i in tdac_v..overlap2 {
        let tb = overlap2 - 1 - i;
        let (a, b) = (head[i], tail[tb]);
        let (wp1, wp2) = (w_head[i], w_tail[tb]);
        head[i] = scalar_mla::<FUSED>(b, -wp1, a * wp2);
        tail[tb] = scalar_mla::<FUSED>(b, wp2, a * wp1);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn mdct_backward_avx2(
        avx2: Avx2,
        st: &KissFftState,
        input: &[f32],
        output: &mut [f32],
        window: &[f32],
        overlap: usize,
        n2: usize,
        n4: usize,
        stride: usize,
        t0: &[f32],
        t1: &[f32],
    ) {
        let mut re = [0.0f32; MDCT_MAX_N4];
        let mut im = [0.0f32; MDCT_MAX_N4];
        mdct_prerot_avx2(
            avx2,
            input,
            &st.bitrev[..n4],
            t0,
            t1,
            n2,
            n4,
            stride,
            &mut re[..n4],
            &mut im[..n4],
        );
        crate::kiss_fft::opus_fft_impl_soa(st, &mut re[..n4], &mut im[..n4]);
        mdct_postrot_tdac_avx2(
            avx2,
            &re[..n4],
            &im[..n4],
            t0,
            t1,
            output,
            window,
            overlap,
            n2,
            n4,
        );
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn mdct_backward_sse2(
        sse2: Sse2,
        st: &KissFftState,
        input: &[f32],
        output: &mut [f32],
        window: &[f32],
        overlap: usize,
        n2: usize,
        n4: usize,
        stride: usize,
        t0: &[f32],
        t1: &[f32],
    ) {
        let mut re = [0.0f32; MDCT_MAX_N4];
        let mut im = [0.0f32; MDCT_MAX_N4];
        mdct_prerot_v4::<_, false>(
            sse2,
            input,
            &st.bitrev[..n4],
            t0,
            t1,
            n2,
            n4,
            stride,
            &mut re[..n4],
            &mut im[..n4],
        );
        crate::kiss_fft::opus_fft_impl_soa(st, &mut re[..n4], &mut im[..n4]);
        mdct_postrot_tdac_v4::<_, false>(
            sse2,
            &re[..n4],
            &im[..n4],
            t0,
            t1,
            output,
            window,
            overlap,
            n2,
            n4,
        );
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn mdct_backward_neon(
        neon: Neon,
        st: &KissFftState,
        input: &[f32],
        output: &mut [f32],
        window: &[f32],
        overlap: usize,
        n2: usize,
        n4: usize,
        stride: usize,
        t0: &[f32],
        t1: &[f32],
    ) {
        let mut re = [0.0f32; MDCT_MAX_N4];
        let mut im = [0.0f32; MDCT_MAX_N4];
        mdct_prerot_v4::<_, true>(
            neon,
            input,
            &st.bitrev[..n4],
            t0,
            t1,
            n2,
            n4,
            stride,
            &mut re[..n4],
            &mut im[..n4],
        );
        crate::kiss_fft::opus_fft_impl_soa(st, &mut re[..n4], &mut im[..n4]);
        mdct_postrot_tdac_v4::<_, true>(
            neon,
            &re[..n4],
            &im[..n4],
            t0,
            t1,
            output,
            window,
            overlap,
            n2,
            n4,
        );
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn mdct_backward_wasm(
        wasm: WasmSimd128,
        st: &KissFftState,
        input: &[f32],
        output: &mut [f32],
        window: &[f32],
        overlap: usize,
        n2: usize,
        n4: usize,
        stride: usize,
        t0: &[f32],
        t1: &[f32],
    ) {
        let mut re = [0.0f32; MDCT_MAX_N4];
        let mut im = [0.0f32; MDCT_MAX_N4];
        mdct_prerot_v4::<_, false>(
            wasm,
            input,
            &st.bitrev[..n4],
            t0,
            t1,
            n2,
            n4,
            stride,
            &mut re[..n4],
            &mut im[..n4],
        );
        crate::kiss_fft::opus_fft_impl_soa(st, &mut re[..n4], &mut im[..n4]);
        mdct_postrot_tdac_v4::<_, false>(
            wasm,
            &re[..n4],
            &im[..n4],
            t0,
            t1,
            output,
            window,
            overlap,
            n2,
            n4,
        );
    }
);

/// Executes backward IMDCT with SoA SIMD pre-rotation, FFT, post-rotation, and TDAC.
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
pub fn mdct_backward_simd(
    st: &KissFftState,
    input: &[f32],
    output: &mut [f32],
    window: &[f32],
    overlap: usize,
    n2: usize,
    n4: usize,
    stride: usize,
    t0: &[f32],
    t1: &[f32],
) -> bool {
    if n4 > MDCT_MAX_N4 || !n4.is_multiple_of(4) || !n2.is_multiple_of(2) {
        return false;
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            mdct_backward_avx2(
                avx2, st, input, output, window, overlap, n2, n4, stride, t0, t1,
            );
            return true;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            mdct_backward_sse2(
                sse2, st, input, output, window, overlap, n2, n4, stride, t0, t1,
            );
            return true;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        mdct_backward_neon(
            neon, st, input, output, window, overlap, n2, n4, stride, t0, t1,
        );
        return true;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(wasm) = crate::arch::cpu_simd128() {
        mdct_backward_wasm(
            wasm, st, input, output, window, overlap, n2, n4, stride, t0, t1,
        );
        return true;
    }
    let _ = (st, input, output, window, overlap, n2, n4, stride, t0, t1);
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
fn comb_xfade_inplace_avx2(
    simd: Avx2,
    buf: &mut [f32],
    y_idx: usize,
    t0: usize,
    t1: usize,
    g0: [f32; 3],
    g1: [f32; 3],
    window: &[f32],
    overlap: usize,
) {
    let one = f32x8::splat(simd, 1.0);
    let [g00, g01, g02] = g0.map(|v| f32x8::splat(simd, v));
    let [g10, g11, g12] = g1.map(|v| f32x8::splat(simd, v));
    let v_end = overlap & !7;
    // Period clamps guarantee t0 >= 15 and t1 >= 15, so 8-lane history loads stay strictly before idx.
    for i in (0..v_end).step_by(8) {
        let idx = y_idx + i;
        let w = f32x8::from_slice(simd, &window[i..i + 8]);
        let f = w * w;
        let omf = one - f;
        let cur = f32x8::from_slice(simd, &buf[idx..idx + 8]);
        let p0 = idx - t0;
        let p1 = idx - t1;
        let mut acc = (omf * g00).mul_add(f32x8::from_slice(simd, &buf[p0..p0 + 8]), cur);
        let s01 = f32x8::from_slice(simd, &buf[p0 + 1..p0 + 9])
            + f32x8::from_slice(simd, &buf[p0 - 1..p0 + 7]);
        acc = (omf * g01).mul_add(s01, acc);
        let s02 = f32x8::from_slice(simd, &buf[p0 + 2..p0 + 10])
            + f32x8::from_slice(simd, &buf[p0 - 2..p0 + 6]);
        acc = (omf * g02).mul_add(s02, acc);
        acc = (f * g10).mul_add(f32x8::from_slice(simd, &buf[p1..p1 + 8]), acc);
        let s11 = f32x8::from_slice(simd, &buf[p1 + 1..p1 + 9])
            + f32x8::from_slice(simd, &buf[p1 - 1..p1 + 7]);
        acc = (f * g11).mul_add(s11, acc);
        let s12 = f32x8::from_slice(simd, &buf[p1 + 2..p1 + 10])
            + f32x8::from_slice(simd, &buf[p1 - 2..p1 + 6]);
        acc = (f * g12).mul_add(s12, acc);
        acc.store_slice(&mut buf[idx..idx + 8]);
    }
    for (i, &w) in window.iter().enumerate().take(overlap).skip(v_end) {
        let idx = y_idx + i;
        let f = w * w;
        let omf = 1.0 - f;
        buf[idx] = (f * g1[2]).mul_add(
            buf[idx - t1 + 2] + buf[idx - t1 - 2],
            (f * g1[1]).mul_add(
                buf[idx - t1 + 1] + buf[idx - t1 - 1],
                (f * g1[0]).mul_add(
                    buf[idx - t1],
                    (omf * g0[2]).mul_add(
                        buf[idx - t0 + 2] + buf[idx - t0 - 2],
                        (omf * g0[1]).mul_add(
                            buf[idx - t0 + 1] + buf[idx - t0 - 1],
                            (omf * g0[0]).mul_add(buf[idx - t0], buf[idx]),
                        ),
                    ),
                ),
            ),
        );
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[inline(always)]
fn comb_const_inplace_avx2(
    simd: Avx2,
    buf: &mut [f32],
    start: usize,
    t1: usize,
    len: usize,
    g1: [f32; 3],
    sse: bool,
) {
    let x = &mut buf[start..start + t1 + 2 + len];
    let [g10, g11, g12] = g1.map(|v| f32x8::splat(simd, v));
    let sse_end = if sse { len & !3 } else { 0 };
    let v_end = len & !7;
    if sse {
        for i in (0..v_end).step_by(8) {
            let x4 = f32x8::from_slice(simd, &x[i..i + 8]);
            let x3 = f32x8::from_slice(simd, &x[i + 1..i + 9]);
            let x2 = f32x8::from_slice(simd, &x[i + 2..i + 10]);
            let x1 = f32x8::from_slice(simd, &x[i + 3..i + 11]);
            let x0 = f32x8::from_slice(simd, &x[i + 4..i + 12]);
            let y_off = i + t1 + 2;
            let cur = f32x8::from_slice(simd, &x[y_off..y_off + 8]);
            let res = g10.mul_add(x2, cur) + g12.mul_add(x4 + x0, g11 * (x3 + x1));
            res.store_slice(&mut x[y_off..y_off + 8]);
        }
        if v_end + 4 <= sse_end {
            let i = v_end;
            let [s0, s1, s2] = g1.map(|v| f32x4::splat(simd, v));
            let x4 = f32x4::from_slice(simd, &x[i..i + 4]);
            let x3 = f32x4::from_slice(simd, &x[i + 1..i + 5]);
            let x2 = f32x4::from_slice(simd, &x[i + 2..i + 6]);
            let x1 = f32x4::from_slice(simd, &x[i + 3..i + 7]);
            let x0 = f32x4::from_slice(simd, &x[i + 4..i + 8]);
            let y_off = i + t1 + 2;
            let cur = f32x4::from_slice(simd, &x[y_off..y_off + 4]);
            (s0.mul_add(x2, cur) + s2.mul_add(x4 + x0, s1 * (x3 + x1)))
                .store_slice(&mut x[y_off..y_off + 4]);
        }
        for i in sse_end..len {
            let y_off = i + t1 + 2;
            x[y_off] = g1[2].mul_add(
                x[i + 4] + x[i],
                g1[1].mul_add(x[i + 3] + x[i + 1], g1[0].mul_add(x[i + 2], x[y_off])),
            );
        }
    } else {
        for i in (0..v_end).step_by(8) {
            let x4 = f32x8::from_slice(simd, &x[i..i + 8]);
            let x3 = f32x8::from_slice(simd, &x[i + 1..i + 9]);
            let x2 = f32x8::from_slice(simd, &x[i + 2..i + 10]);
            let x1 = f32x8::from_slice(simd, &x[i + 3..i + 11]);
            let x0 = f32x8::from_slice(simd, &x[i + 4..i + 12]);
            let y_off = i + t1 + 2;
            let cur = f32x8::from_slice(simd, &x[y_off..y_off + 8]);
            let res = g12.mul_add(x0 + x4, g11.mul_add(x1 + x3, g10.mul_add(x2, cur)));
            res.store_slice(&mut x[y_off..y_off + 8]);
        }
        for i in v_end..len {
            let y_off = i + t1 + 2;
            x[y_off] = g1[2].mul_add(
                x[i + 4] + x[i],
                g1[1].mul_add(x[i + 3] + x[i + 1], g1[0].mul_add(x[i + 2], x[y_off])),
            );
        }
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
fn comb_filter_inplace_v4<S: Simd, const FUSED: bool>(
    simd: S,
    buf: &mut [f32],
    y_idx: usize,
    t0: usize,
    t1: usize,
    n: usize,
    g0: [f32; 3],
    g1: [f32; 3],
    window: &[f32],
    overlap: usize,
    sse: bool,
) {
    let one = f32x4::splat(simd, 1.0);
    let [g00, g01, g02] = g0.map(|v| f32x4::splat(simd, v));
    let [g10, g11, g12] = g1.map(|v| f32x4::splat(simd, v));
    let v_ov = overlap & !3;
    for i in (0..v_ov).step_by(4) {
        let idx = y_idx + i;
        let w = f32x4::from_slice(simd, &window[i..i + 4]);
        let f = w * w;
        let omf = one - f;
        let cur = f32x4::from_slice(simd, &buf[idx..idx + 4]);
        let (p0, p1) = (idx - t0, idx - t1);
        let mut acc = (omf * g00).mul_add(f32x4::from_slice(simd, &buf[p0..p0 + 4]), cur);
        acc = (omf * g01).mul_add(
            f32x4::from_slice(simd, &buf[p0 + 1..p0 + 5])
                + f32x4::from_slice(simd, &buf[p0 - 1..p0 + 3]),
            acc,
        );
        acc = (omf * g02).mul_add(
            f32x4::from_slice(simd, &buf[p0 + 2..p0 + 6])
                + f32x4::from_slice(simd, &buf[p0 - 2..p0 + 2]),
            acc,
        );
        acc = (f * g10).mul_add(f32x4::from_slice(simd, &buf[p1..p1 + 4]), acc);
        acc = (f * g11).mul_add(
            f32x4::from_slice(simd, &buf[p1 + 1..p1 + 5])
                + f32x4::from_slice(simd, &buf[p1 - 1..p1 + 3]),
            acc,
        );
        acc = (f * g12).mul_add(
            f32x4::from_slice(simd, &buf[p1 + 2..p1 + 6])
                + f32x4::from_slice(simd, &buf[p1 - 2..p1 + 2]),
            acc,
        );
        acc.store_slice(&mut buf[idx..idx + 4]);
    }
    for (i, &w) in window.iter().enumerate().take(overlap).skip(v_ov) {
        let idx = y_idx + i;
        let f = w * w;
        let omf = 1.0 - f;
        let acc = scalar_mla::<FUSED>(omf * g0[0], buf[idx - t0], buf[idx]);
        let acc = scalar_mla::<FUSED>(omf * g0[1], buf[idx - t0 + 1] + buf[idx - t0 - 1], acc);
        let acc = scalar_mla::<FUSED>(omf * g0[2], buf[idx - t0 + 2] + buf[idx - t0 - 2], acc);
        let acc = scalar_mla::<FUSED>(f * g1[0], buf[idx - t1], acc);
        let acc = scalar_mla::<FUSED>(f * g1[1], buf[idx - t1 + 1] + buf[idx - t1 - 1], acc);
        buf[idx] = scalar_mla::<FUSED>(f * g1[2], buf[idx - t1 + 2] + buf[idx - t1 - 2], acc);
    }
    if g1 == [0.0; 3] || overlap >= n {
        return;
    }
    let len = n - overlap;
    let start = y_idx + overlap - t1 - 2;
    let x = &mut buf[start..y_idx + n];
    let v_len = len & !3;
    for i in (0..v_len).step_by(4) {
        let x4 = f32x4::from_slice(simd, &x[i..i + 4]);
        let x3 = f32x4::from_slice(simd, &x[i + 1..i + 5]);
        let x2 = f32x4::from_slice(simd, &x[i + 2..i + 6]);
        let x1 = f32x4::from_slice(simd, &x[i + 3..i + 7]);
        let x0 = f32x4::from_slice(simd, &x[i + 4..i + 8]);
        let y_off = i + t1 + 2;
        let cur = f32x4::from_slice(simd, &x[y_off..y_off + 4]);
        let res = if sse {
            g10.mul_add(x2, cur) + g12.mul_add(x4 + x0, g11 * (x3 + x1))
        } else {
            g12.mul_add(x0 + x4, g11.mul_add(x1 + x3, g10.mul_add(x2, cur)))
        };
        res.store_slice(&mut x[y_off..y_off + 4]);
    }
    for i in v_len..len {
        let y_off = i + t1 + 2;
        let acc = scalar_mla::<FUSED>(g1[0], x[i + 2], x[y_off]);
        let acc = scalar_mla::<FUSED>(g1[1], x[i + 3] + x[i + 1], acc);
        x[y_off] = scalar_mla::<FUSED>(g1[2], x[i + 4] + x[i], acc);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_inplace_avx2(
        avx2: Avx2,
        buf: &mut [f32],
        y_idx: usize,
        t0: usize,
        t1: usize,
        n: usize,
        g0: [f32; 3],
        g1: [f32; 3],
        window: &[f32],
        overlap: usize,
        sse: bool,
    ) {
        if overlap > 0 {
            comb_xfade_inplace_avx2(avx2, buf, y_idx, t0, t1, g0, g1, window, overlap);
        }
        if g1 != [0.0; 3] && overlap < n {
            comb_const_inplace_avx2(
                avx2,
                buf,
                y_idx + overlap - t1 - 2,
                t1,
                n - overlap,
                g1,
                sse,
            );
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_inplace_sse2(
        sse2: Sse2,
        buf: &mut [f32],
        y_idx: usize,
        t0: usize,
        t1: usize,
        n: usize,
        g0: [f32; 3],
        g1: [f32; 3],
        window: &[f32],
        overlap: usize,
        sse: bool,
    ) {
        comb_filter_inplace_v4::<_, false>(
            sse2, buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse,
        );
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_inplace_neon(
        neon: Neon,
        buf: &mut [f32],
        y_idx: usize,
        t0: usize,
        t1: usize,
        n: usize,
        g0: [f32; 3],
        g1: [f32; 3],
        window: &[f32],
        overlap: usize,
        sse: bool,
    ) {
        comb_filter_inplace_v4::<_, true>(
            neon, buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse,
        );
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    #[expect(
        clippy::too_many_arguments,
        reason = "decoder SIMD kernel mirrors libopus C function parameters"
    )]
    fn comb_filter_inplace_wasm(
        wasm: WasmSimd128,
        buf: &mut [f32],
        y_idx: usize,
        t0: usize,
        t1: usize,
        n: usize,
        g0: [f32; 3],
        g1: [f32; 3],
        window: &[f32],
        overlap: usize,
        sse: bool,
    ) {
        comb_filter_inplace_v4::<_, false>(
            wasm, buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse,
        );
    }
);

/// Runs the in-place CELT comb postfilter with SIMD, preserving `arch` rounding order.
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
pub fn comb_filter_inplace_simd(
    buf: &mut [f32],
    y_idx: usize,
    t0: usize,
    t1: usize,
    n: usize,
    g0: [f32; 3],
    g1: [f32; 3],
    window: &[f32],
    overlap: usize,
    arch: Arch,
) -> bool {
    let sse = arch != Arch::Scalar;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            comb_filter_inplace_avx2(avx2, buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse);
            return true;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            comb_filter_inplace_sse2(sse2, buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse);
            return true;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        comb_filter_inplace_neon(neon, buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse);
        return true;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(wasm) = crate::arch::cpu_simd128() {
        comb_filter_inplace_wasm(wasm, buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse);
        return true;
    }
    let _ = (buf, y_idx, t0, t1, n, g0, g1, window, overlap, sse);
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn deemph_stereo_avx2<const ACCUM: bool>(
        _avx2: Avx2,
        x0: &[f32],
        x1: &[f32],
        pcm: &mut [f32],
        coef0: f32,
        mem: &mut [f32],
    ) {
        let (mut m0, mut m1) = (mem[0], mem[1]);
        for ((&a, &b), out) in x0.iter().zip(x1).zip(pcm.as_chunks_mut::<2>().0) {
            let t0 = a + VERY_SMALL + m0;
            let t1 = b + VERY_SMALL + m1;
            m0 = coef0 * t0;
            m1 = coef0 * t1;
            if ACCUM {
                out[0] = DEEMPH_SCALE.mul_add(t0, out[0]);
                out[1] = DEEMPH_SCALE.mul_add(t1, out[1]);
            } else {
                out[0] = DEEMPH_SCALE * t0;
                out[1] = DEEMPH_SCALE * t1;
            }
        }
        mem[0] = m0;
        mem[1] = m1;
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn deemph_mono_avx2<const ACCUM: bool>(
        _avx2: Avx2,
        x: &[f32],
        pcm: &mut [f32],
        coef0: f32,
        mem: &mut f32,
    ) {
        let mut m = *mem;
        for (&xj, y) in x.iter().zip(pcm.iter_mut()) {
            let tmp = xj + VERY_SMALL + m;
            m = coef0 * tmp;
            if ACCUM {
                *y = DEEMPH_SCALE.mul_add(tmp, *y);
            } else {
                *y = DEEMPH_SCALE * tmp;
            }
        }
        *mem = m;
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn deemph_stereo_neon<const ACCUM: bool>(
        _neon: Neon,
        x0: &[f32],
        x1: &[f32],
        pcm: &mut [f32],
        coef0: f32,
        mem: &mut [f32],
    ) {
        let (mut m0, mut m1) = (mem[0], mem[1]);
        for ((&a, &b), out) in x0.iter().zip(x1).zip(pcm.as_chunks_mut::<2>().0) {
            let t0 = a + VERY_SMALL + m0;
            let t1 = b + VERY_SMALL + m1;
            m0 = coef0 * t0;
            m1 = coef0 * t1;
            if ACCUM {
                out[0] = DEEMPH_SCALE.mul_add(t0, out[0]);
                out[1] = DEEMPH_SCALE.mul_add(t1, out[1]);
            } else {
                out[0] = DEEMPH_SCALE * t0;
                out[1] = DEEMPH_SCALE * t1;
            }
        }
        mem[0] = m0;
        mem[1] = m1;
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn deemph_mono_neon<const ACCUM: bool>(
        _neon: Neon,
        x: &[f32],
        pcm: &mut [f32],
        coef0: f32,
        mem: &mut f32,
    ) {
        let mut m = *mem;
        for (&xj, y) in x.iter().zip(pcm.iter_mut()) {
            let tmp = xj + VERY_SMALL + m;
            m = coef0 * tmp;
            if ACCUM {
                *y = DEEMPH_SCALE.mul_add(tmp, *y);
            } else {
                *y = DEEMPH_SCALE * tmp;
            }
        }
        *mem = m;
    }
);

/// Interleaved stereo CELT deemphasis at 48 kHz (`ds == 1`), matching upstream commit `02ba31e`.
pub fn deemphasis_stereo_interleaved(
    x0: &[f32],
    x1: &[f32],
    pcm: &mut [f32],
    coef0: f32,
    mem: &mut [f32],
    accum: bool,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        if accum {
            deemph_stereo_avx2::<true>(avx2, x0, x1, pcm, coef0, mem);
        } else {
            deemph_stereo_avx2::<false>(avx2, x0, x1, pcm, coef0, mem);
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        if accum {
            deemph_stereo_neon::<true>(neon, x0, x1, pcm, coef0, mem);
        } else {
            deemph_stereo_neon::<false>(neon, x0, x1, pcm, coef0, mem);
        }
        return;
    }
    let (mut m0, mut m1) = (mem[0], mem[1]);
    for ((&a, &b), out) in x0.iter().zip(x1).zip(pcm.as_chunks_mut::<2>().0) {
        let t0 = a + VERY_SMALL + m0;
        let t1 = b + VERY_SMALL + m1;
        m0 = coef0 * t0;
        m1 = coef0 * t1;
        if accum {
            out[0] = DEEMPH_SCALE.mul_add(t0, out[0]);
            out[1] = DEEMPH_SCALE.mul_add(t1, out[1]);
        } else {
            out[0] = DEEMPH_SCALE * t0;
            out[1] = DEEMPH_SCALE * t1;
        }
    }
    mem[0] = m0;
    mem[1] = m1;
}

/// Contiguous single-channel CELT deemphasis at 48 kHz (`ds == 1`), matching upstream `02ba31e`.
pub fn deemphasis_contiguous(x: &[f32], pcm: &mut [f32], coef0: f32, mem: &mut f32, accum: bool) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        if accum {
            deemph_mono_avx2::<true>(avx2, x, pcm, coef0, mem);
        } else {
            deemph_mono_avx2::<false>(avx2, x, pcm, coef0, mem);
        }
        return;
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        if accum {
            deemph_mono_neon::<true>(neon, x, pcm, coef0, mem);
        } else {
            deemph_mono_neon::<false>(neon, x, pcm, coef0, mem);
        }
        return;
    }
    let mut m = *mem;
    for (&xj, y) in x.iter().zip(pcm.iter_mut()) {
        let tmp = xj + VERY_SMALL + m;
        m = coef0 * tmp;
        if accum {
            *y = DEEMPH_SCALE.mul_add(tmp, *y);
        } else {
            *y = DEEMPH_SCALE * tmp;
        }
    }
    *mem = m;
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_copy_avx2(avx2: Avx2, src: &[f32], dst: &mut [f32], g: f32) {
        let gv = f32x8::splat(avx2, g);
        let n = src.len();
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            (f32x8::from_slice(avx2, &src[i..i + 8]) * gv).store_slice(&mut dst[i..i + 8]);
        }
        for i in v_end..n {
            dst[i] = src[i] * g;
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_copy_sse2(sse2: Sse2, src: &[f32], dst: &mut [f32], g: f32) {
        let gv = f32x4::splat(sse2, g);
        let n = src.len();
        let v_end = n & !3;
        for i in (0..v_end).step_by(4) {
            (f32x4::from_slice(sse2, &src[i..i + 4]) * gv).store_slice(&mut dst[i..i + 4]);
        }
        for i in v_end..n {
            dst[i] = src[i] * g;
        }
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn scale_copy_neon(neon: Neon, src: &[f32], dst: &mut [f32], g: f32) {
        let gv = f32x4::splat(neon, g);
        let n = src.len();
        let v_end = n & !3;
        for i in (0..v_end).step_by(4) {
            (f32x4::from_slice(neon, &src[i..i + 4]) * gv).store_slice(&mut dst[i..i + 4]);
        }
        for i in v_end..n {
            dst[i] = src[i] * g;
        }
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn scale_copy_wasm(wasm: WasmSimd128, src: &[f32], dst: &mut [f32], g: f32) {
        let gv = f32x4::splat(wasm, g);
        let n = src.len();
        let v_end = n & !3;
        for i in (0..v_end).step_by(4) {
            (f32x4::from_slice(wasm, &src[i..i + 4]) * gv).store_slice(&mut dst[i..i + 4]);
        }
        for i in v_end..n {
            dst[i] = src[i] * g;
        }
    }
);

/// Denormalises CELT frequency bands with SIMD scaling.
#[expect(
    clippy::too_many_arguments,
    reason = "decoder SIMD kernel mirrors libopus C function parameters"
)]
pub fn denormalise_bands_simd(
    m: &CeltMode,
    x: &[f32],
    freq: &mut [f32],
    band_e: &[f32],
    start: usize,
    end: usize,
    channels: usize,
    m_val: usize,
) {
    let lm = m_val.trailing_zeros() as usize;
    let frame_size = m.short_mdct_size << lm;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let avx2 = crate::arch::cpu_avx2();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    let sse2 = crate::arch::cpu_sse2();
    #[cfg(target_arch = "aarch64")]
    let neon = crate::arch::cpu_neon();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let wasm = crate::arch::cpu_simd128();

    for c in 0..channels {
        for i in start..end {
            let base = c * frame_size + ((m.e_bands[i] as usize) << lm);
            let n = ((m.e_bands[i + 1] - m.e_bands[i]) as usize) << lm;
            let g = crate::mathops::celt_exp2(band_e[c * m.nb_ebands + i].min(32.0));
            let src = &x[base..base + n];
            let dst = &mut freq[base..base + n];
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if let Some(tok) = avx2 {
                scale_copy_avx2(tok, src, dst, g);
                continue;
            } else if let Some(tok) = sse2 {
                scale_copy_sse2(tok, src, dst, g);
                continue;
            }
            #[cfg(target_arch = "aarch64")]
            if let Some(tok) = neon {
                scale_copy_neon(tok, src, dst, g);
                continue;
            }
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            if let Some(tok) = wasm {
                scale_copy_wasm(tok, src, dst, g);
                continue;
            }
            for (d, &s) in dst.iter_mut().zip(src) {
                *d = s * g;
            }
        }
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn stereo_downmix_avx2(avx2: Avx2, left: &mut [f32], right: &[f32]) {
        let half = f32x8::splat(avx2, 0.5);
        let n = left.len();
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let l = f32x8::from_slice(avx2, &left[i..i + 8]);
            let r = f32x8::from_slice(avx2, &right[i..i + 8]);
            half.mul_add(r, half * l).store_slice(&mut left[i..i + 8]);
        }
        for i in v_end..n {
            left[i] = 0.5f32.mul_add(right[i], 0.5 * left[i]);
        }
    }
);

/// Downmixes stereo frequency bins into `left`: `l = 0.5 * r + 0.5 * l`.
pub fn stereo_downmix_simd(left: &mut [f32], right: &[f32]) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        stereo_downmix_avx2(avx2, left, right);
        return;
    }
    for (l, &r) in left.iter_mut().zip(right) {
        *l = 0.5f32.mul_add(r, 0.5 * *l);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_inplace_avx2(avx2: Avx2, pcm: &mut [f32], gain: f32) {
        let g = f32x8::splat(avx2, gain);
        let n = pcm.len();
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            (f32x8::from_slice(avx2, &pcm[i..i + 8]) * g).store_slice(&mut pcm[i..i + 8]);
        }
        for x in &mut pcm[v_end..n] {
            *x *= gain;
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn scale_inplace_sse2(sse2: Sse2, pcm: &mut [f32], gain: f32) {
        let g = f32x4::splat(sse2, gain);
        let n = pcm.len();
        let v_end = n & !3;
        for i in (0..v_end).step_by(4) {
            (f32x4::from_slice(sse2, &pcm[i..i + 4]) * g).store_slice(&mut pcm[i..i + 4]);
        }
        for x in &mut pcm[v_end..n] {
            *x *= gain;
        }
    }
);

/// Multiplies every sample in `pcm` by `gain`.
pub fn scale_slice_simd(pcm: &mut [f32], gain: f32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            scale_inplace_avx2(avx2, pcm, gain);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            scale_inplace_sse2(sse2, pcm, gain);
            return;
        }
    }
    for x in pcm {
        *x *= gain;
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
fn xcorr24_v4<S: Simd>(simd: S, r: &[f32; 24], y: &[f32], init: f32x4<S>, sse: bool) -> f32x4<S> {
    if sse {
        let mut even = init;
        let mut odd = f32x4::splat(simd, 0.0);
        for k in 0..12 {
            let j = 2 * k;
            even += f32x4::splat(simd, r[j]) * f32x4::from_slice(simd, &y[j..j + 4]);
            odd += f32x4::splat(simd, r[j + 1]) * f32x4::from_slice(simd, &y[j + 1..j + 5]);
        }
        even + odd
    } else {
        let mut sum = init;
        for j in 0..24 {
            sum += f32x4::splat(simd, r[j]) * f32x4::from_slice(simd, &y[j..j + 4]);
        }
        sum
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[expect(
    clippy::suboptimal_flops,
    reason = "matches celt_fir non-fused IEEE-754 mul+add without libm fmaf calls"
)]
#[inline(always)]
fn celt_fir_24_impl<S: Simd>(simd: S, rnum: &[f32; 24], sig: &[f32], exc: &mut [f32], sse: bool) {
    let groups = exc.len() & !3;
    for i in (0..groups).step_by(4) {
        let init = f32x4::from_slice(simd, &sig[24 + i..24 + i + 4]);
        xcorr24_v4(simd, rnum, &sig[i..], init, sse).store_slice(&mut exc[i..i + 4]);
    }
    for (i, out) in exc.iter_mut().enumerate().skip(groups) {
        let mut sum = sig[24 + i];
        for (j, &r) in rnum.iter().enumerate() {
            sum += r * sig[i + j];
        }
        *out = sum;
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
fn celt_iir_24_impl<S: Simd>(simd: S, x: &mut [f32], den: &[f32], mem: &[f32; 24], sse: bool) {
    const ORD: usize = 24;
    const MAX_N: usize = 1024 + 240;
    let n = x.len();
    assert!(
        n <= MAX_N,
        "celt_iir_24_impl length {n} exceeds fixed stack scratch capacity {MAX_N}"
    );
    let rden: [f32; ORD] = core::array::from_fn(|i| den[ORD - i - 1]);
    let mut y = [0.0f32; ORD + MAX_N];
    for i in 0..ORD {
        y[i] = -mem[ORD - i - 1];
    }
    let mut i = 0;
    while i + 3 < n {
        let init = f32x4::from_slice(simd, &x[i..i + 4]);
        let mut sum = xcorr24_v4(simd, &rden, &y[i..], init, sse).to_array();
        y[i + ORD] = -sum[0];
        sum[1] = y[i + ORD].mul_add(den[0], sum[1]);
        y[i + ORD + 1] = -sum[1];
        sum[2] = y[i + ORD + 1].mul_add(den[0], sum[2]);
        sum[2] = y[i + ORD].mul_add(den[1], sum[2]);
        y[i + ORD + 2] = -sum[2];
        sum[3] = y[i + ORD + 2].mul_add(den[0], sum[3]);
        sum[3] = y[i + ORD + 1].mul_add(den[1], sum[3]);
        sum[3] = y[i + ORD].mul_add(den[2], sum[3]);
        y[i + ORD + 3] = -sum[3];
        x[i..i + 4].copy_from_slice(&sum);
        i += 4;
    }
    while i < n {
        let mut sum = x[i];
        for j in 0..ORD {
            sum = rden[j].mul_add(-y[i + j], sum);
        }
        y[i + ORD] = sum;
        x[i] = sum;
        i += 1;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_fir_24_avx2(avx2: Avx2, rnum: &[f32; 24], sig: &[f32], exc: &mut [f32], sse: bool) {
        celt_fir_24_impl(avx2, rnum, sig, exc, sse);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_fir_24_sse2(sse2: Sse2, rnum: &[f32; 24], sig: &[f32], exc: &mut [f32], sse: bool) {
        celt_fir_24_impl(sse2, rnum, sig, exc, sse);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn celt_fir_24_neon(neon: Neon, rnum: &[f32; 24], sig: &[f32], exc: &mut [f32], sse: bool) {
        celt_fir_24_impl(neon, rnum, sig, exc, sse);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn celt_fir_24_wasm(
        wasm: WasmSimd128,
        rnum: &[f32; 24],
        sig: &[f32],
        exc: &mut [f32],
        sse: bool,
    ) {
        celt_fir_24_impl(wasm, rnum, sig, exc, sse);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_iir_24_avx2(avx2: Avx2, x: &mut [f32], den: &[f32], mem: &[f32; 24], sse: bool) {
        celt_iir_24_impl(avx2, x, den, mem, sse);
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn celt_iir_24_sse2(sse2: Sse2, x: &mut [f32], den: &[f32], mem: &[f32; 24], sse: bool) {
        celt_iir_24_impl(sse2, x, den, mem, sse);
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn celt_iir_24_neon(neon: Neon, x: &mut [f32], den: &[f32], mem: &[f32; 24], sse: bool) {
        celt_iir_24_impl(neon, x, den, mem, sse);
    }
);

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
fearless_simd::kernel!(
    fn celt_iir_24_wasm(wasm: WasmSimd128, x: &mut [f32], den: &[f32], mem: &[f32; 24], sse: bool) {
        celt_iir_24_impl(wasm, x, den, mem, sse);
    }
);

/// Runs the order-24 PLC whitening FIR with SIMD, preserving `arch` rounding order.
pub fn celt_fir_24_simd(rnum: &[f32; 24], sig: &[f32], exc: &mut [f32], arch: Arch) -> bool {
    let sse = arch != Arch::Scalar;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            celt_fir_24_avx2(avx2, rnum, sig, exc, sse);
            return true;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            celt_fir_24_sse2(sse2, rnum, sig, exc, sse);
            return true;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        celt_fir_24_neon(neon, rnum, sig, exc, sse);
        return true;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(wasm) = crate::arch::cpu_simd128() {
        celt_fir_24_wasm(wasm, rnum, sig, exc, sse);
        return true;
    }
    let _ = (rnum, sig, exc, sse);
    false
}

/// Runs the order-24 PLC synthesis IIR with SIMD, preserving `arch` rounding order.
pub fn celt_iir_24_simd(x: &mut [f32], den: &[f32], mem: &[f32; 24], arch: Arch) -> bool {
    let sse = arch != Arch::Scalar;
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            celt_iir_24_avx2(avx2, x, den, mem, sse);
            return true;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            celt_iir_24_sse2(sse2, x, den, mem, sse);
            return true;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        celt_iir_24_neon(neon, x, den, mem, sse);
        return true;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let Some(wasm) = crate::arch::cpu_simd128() {
        celt_iir_24_wasm(wasm, x, den, mem, sse);
        return true;
    }
    let _ = (x, den, mem, sse);
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn plc_energy_avx2(_avx2: Avx2, x: &[f32]) -> f32 {
        x.iter().fold(1.0f32, |e, &v| v.mul_add(v, e))
    }
);

/// Computes `1.0 + sum(v * v)` with hardware FMA when available, matching sequential fold order.
pub fn plc_energy_seq(x: &[f32]) -> f32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return plc_energy_avx2(avx2, x);
    }
    x.iter().fold(1.0f32, |e, &v| v.mul_add(v, e))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn limit2_within1_avx2(avx2: Avx2, pcm: &[f32]) -> bool {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let lo = _mm256_set1_ps(-1.0);
        let hi = _mm256_set1_ps(1.0);
        let mut all_ok = _mm256_castsi256_ps(_mm256_set1_epi32(-1));
        let n = pcm.len();
        let v_end = n & !15;
        for i in (0..v_end).step_by(16) {
            let a: __m256 = f32x8::from_slice(avx2, &pcm[i..i + 8]).into();
            let b: __m256 = f32x8::from_slice(avx2, &pcm[i + 8..i + 16]).into();
            let ok_a = _mm256_and_ps(
                _mm256_cmp_ps::<_CMP_GE_OQ>(a, lo),
                _mm256_cmp_ps::<_CMP_LE_OQ>(a, hi),
            );
            let ok_b = _mm256_and_ps(
                _mm256_cmp_ps::<_CMP_GE_OQ>(b, lo),
                _mm256_cmp_ps::<_CMP_LE_OQ>(b, hi),
            );
            all_ok = _mm256_and_ps(all_ok, _mm256_and_ps(ok_a, ok_b));
        }
        if _mm256_movemask_ps(all_ok) != 0xFF {
            return false;
        }
        pcm[v_end..].iter().all(|&x| (-1.0..=1.0).contains(&x))
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn limit2_within1_sse2(sse2: Sse2, pcm: &[f32]) -> bool {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let lo = _mm_set1_ps(-1.0);
        let hi = _mm_set1_ps(1.0);
        let mut all_ok = _mm_castsi128_ps(_mm_set1_epi32(-1));
        let n = pcm.len();
        let v_end = n & !3;
        for i in (0..v_end).step_by(4) {
            let a: __m128 = f32x4::from_slice(sse2, &pcm[i..i + 4]).into();
            let ok = _mm_and_ps(_mm_cmpge_ps(a, lo), _mm_cmple_ps(a, hi));
            all_ok = _mm_and_ps(all_ok, ok);
        }
        if _mm_movemask_ps(all_ok) != 0xF {
            return false;
        }
        pcm[v_end..].iter().all(|&x| (-1.0..=1.0).contains(&x))
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn limit2_within1_neon(neon: Neon, pcm: &[f32]) -> bool {
        use core::arch::aarch64::*;
        let lo = vdupq_n_f32(-1.0);
        let hi = vdupq_n_f32(1.0);
        let mut all_ok = vdupq_n_u32(u32::MAX);
        let n = pcm.len();
        let v_end = n & !3;
        for i in (0..v_end).step_by(4) {
            let a: float32x4_t = f32x4::from_slice(neon, &pcm[i..i + 4]).into();
            let ok = vandq_u32(vcgeq_f32(a, lo), vcleq_f32(a, hi));
            all_ok = vandq_u32(all_ok, ok);
        }
        if vminvq_u32(all_ok) == 0 {
            return false;
        }
        pcm[v_end..].iter().all(|&x| (-1.0..=1.0).contains(&x))
    }
);

/// Returns true when every sample is finite and within `[-1.0, 1.0]`.
pub fn limit2_check_within_1(pcm: &[f32]) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            return limit2_within1_avx2(avx2, pcm);
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            return limit2_within1_sse2(sse2, pcm);
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        return limit2_within1_neon(neon, pcm);
    }
    pcm.iter().all(|&x| (-1.0..=1.0).contains(&x))
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn float_to_i16_avx2(avx2: Avx2, src: &[f32], dst: &mut [i16]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let scale = _mm256_set1_ps(32768.0);
        let min_v = _mm256_set1_ps(-32768.0);
        let max_v = _mm256_set1_ps(32767.0);
        let n = src.len().min(dst.len());
        let v_end = n & !15;
        for i in (0..v_end).step_by(16) {
            let a: __m256 = f32x8::from_slice(avx2, &src[i..i + 8]).into();
            let b: __m256 = f32x8::from_slice(avx2, &src[i + 8..i + 16]).into();
            // x86 maxps/minps return the second operand on NaN, matching scalar NaN -> -32768.
            let ca = _mm256_min_ps(_mm256_max_ps(_mm256_mul_ps(a, scale), min_v), max_v);
            let cb = _mm256_min_ps(_mm256_max_ps(_mm256_mul_ps(b, scale), min_v), max_v);
            let ia = _mm256_cvttps_epi32(_mm256_round_ps::<0x08>(ca));
            let ib = _mm256_cvttps_epi32(_mm256_round_ps::<0x08>(cb));
            let packed = _mm256_permute4x64_epi64::<0xD8>(_mm256_packs_epi32(ia, ib));
            let out: i16x16<Avx2> = packed.simd_into(avx2);
            out.store_slice(&mut dst[i..i + 16]);
        }
        for i in v_end..n {
            dst[i] = crate::float2int16(src[i]);
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn float_to_i16_sse2(sse2: Sse2, src: &[f32], dst: &mut [i16]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let scale = _mm_set1_ps(32768.0);
        let min_v = _mm_set1_ps(-32768.0);
        let max_v = _mm_set1_ps(32767.0);
        let n = src.len().min(dst.len());
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let a: __m128 = f32x4::from_slice(sse2, &src[i..i + 4]).into();
            let b: __m128 = f32x4::from_slice(sse2, &src[i + 4..i + 8]).into();
            let ca = _mm_min_ps(_mm_max_ps(_mm_mul_ps(a, scale), min_v), max_v);
            let cb = _mm_min_ps(_mm_max_ps(_mm_mul_ps(b, scale), min_v), max_v);
            let packed = _mm_packs_epi32(_mm_cvtps_epi32(ca), _mm_cvtps_epi32(cb));
            let out: fearless_simd::i16x8<Sse2> = packed.simd_into(sse2);
            out.store_slice(&mut dst[i..i + 8]);
        }
        for i in v_end..n {
            dst[i] = crate::float2int16(src[i]);
        }
    }
);

#[cfg(target_arch = "aarch64")]
fearless_simd::kernel!(
    fn float_to_i16_neon(neon: Neon, src: &[f32], dst: &mut [i16]) {
        use core::arch::aarch64::*;
        let scale = vdupq_n_f32(32768.0);
        let min_v = vdupq_n_f32(-32768.0);
        let max_v = vdupq_n_f32(32767.0);
        let n = src.len().min(dst.len());
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let a: float32x4_t = f32x4::from_slice(neon, &src[i..i + 4]).into();
            let b: float32x4_t = f32x4::from_slice(neon, &src[i + 4..i + 8]).into();
            let ca = vminnmq_f32(vmaxnmq_f32(vmulq_f32(a, scale), min_v), max_v);
            let cb = vminnmq_f32(vmaxnmq_f32(vmulq_f32(b, scale), min_v), max_v);
            let lo = vqmovn_s32(vcvtnq_s32_f32(ca));
            let hi = vqmovn_s32(vcvtnq_s32_f32(cb));
            let out: fearless_simd::i16x8<fearless_simd::Neon> =
                vcombine_s16(lo, hi).simd_into(neon);
            out.store_slice(&mut dst[i..i + 8]);
        }
        for i in v_end..n {
            dst[i] = crate::float2int16(src[i]);
        }
    }
);

/// Converts float PCM to `i16` bit-identically to [`crate::float2int16`].
pub fn float_slice_to_i16(src: &[f32], dst: &mut [i16]) {
    let n = src.len().min(dst.len());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            float_to_i16_avx2(avx2, &src[..n], &mut dst[..n]);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            float_to_i16_sse2(sse2, &src[..n], &mut dst[..n]);
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if let Some(neon) = crate::arch::cpu_neon() {
        float_to_i16_neon(neon, &src[..n], &mut dst[..n]);
        return;
    }
    for (o, &x) in dst[..n].iter_mut().zip(&src[..n]) {
        *o = crate::float2int16(x);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn float_to_i24_avx2(avx2: Avx2, src: &[f32], dst: &mut [i32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let scale = _mm256_set1_ps(8_388_608.0);
        let min_v = _mm256_set1_ps(-16_777_216.0);
        let max_v = _mm256_set1_ps(16_777_216.0);
        let n = src.len().min(dst.len());
        let v_end = n & !7;
        for i in (0..v_end).step_by(8) {
            let a: __m256 = f32x8::from_slice(avx2, &src[i..i + 8]).into();
            let ca = _mm256_min_ps(_mm256_max_ps(_mm256_mul_ps(a, scale), min_v), max_v);
            let out: i32x8<Avx2> = _mm256_cvttps_epi32(_mm256_round_ps::<0x08>(ca)).simd_into(avx2);
            out.store_slice(&mut dst[i..i + 8]);
        }
        for i in v_end..n {
            dst[i] = <i32 as crate::decode_int::IntSample>::from_float(src[i]);
        }
    }
);

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn float_to_i24_sse2(sse2: Sse2, src: &[f32], dst: &mut [i32]) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let scale = _mm_set1_ps(8_388_608.0);
        let min_v = _mm_set1_ps(-16_777_216.0);
        let max_v = _mm_set1_ps(16_777_216.0);
        let n = src.len().min(dst.len());
        let v_end = n & !3;
        for i in (0..v_end).step_by(4) {
            let a: __m128 = f32x4::from_slice(sse2, &src[i..i + 4]).into();
            let ca = _mm_min_ps(_mm_max_ps(_mm_mul_ps(a, scale), min_v), max_v);
            let out: fearless_simd::i32x4<Sse2> = _mm_cvtps_epi32(ca).simd_into(sse2);
            out.store_slice(&mut dst[i..i + 4]);
        }
        for i in v_end..n {
            dst[i] = <i32 as crate::decode_int::IntSample>::from_float(src[i]);
        }
    }
);

/// Converts float PCM to signed 24-bit in `i32` bit-identically to `IntSample::from_float`.
pub fn float_slice_to_i24(src: &[f32], dst: &mut [i32]) {
    let n = src.len().min(dst.len());
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if let Some(avx2) = crate::arch::cpu_avx2() {
            float_to_i24_avx2(avx2, &src[..n], &mut dst[..n]);
            return;
        }
        if let Some(sse2) = crate::arch::cpu_sse2() {
            float_to_i24_sse2(sse2, &src[..n], &mut dst[..n]);
            return;
        }
    }
    for (o, &x) in dst[..n].iter_mut().zip(&src[..n]) {
        *o = <i32 as crate::decode_int::IntSample>::from_float(x);
    }
}

#[cfg(all(feature = "std", any(target_arch = "x86", target_arch = "x86_64")))]
fearless_simd::kernel!(
    fn mapping_out_float_avx2(
        avx2: Avx2,
        col: &[i16],
        input: &[f32],
        input_rows: usize,
        output: &mut [f32],
        output_rows: usize,
        frame_size: usize,
    ) {
        if output_rows == 4 {
            let c0 = DEEMPH_SCALE * col[0] as f32;
            let c1 = DEEMPH_SCALE * col[1] as f32;
            let c2 = DEEMPH_SCALE * col[2] as f32;
            let c3 = DEEMPH_SCALE * col[3] as f32;
            let cv = f32x8::simd_from(avx2, [c0, c1, c2, c3, c0, c1, c2, c3]);
            let pairs = frame_size & !1;
            for i in (0..pairs).step_by(2) {
                let x0 = input[input_rows * i];
                let x1 = input[input_rows * (i + 1)];
                let xv = f32x8::simd_from(avx2, [x0, x0, x0, x0, x1, x1, x1, x1]);
                let base = 4 * i;
                let cur = f32x8::from_slice(avx2, &output[base..base + 8]);
                cv.mul_add(xv, cur).store_slice(&mut output[base..base + 8]);
            }
            if pairs < frame_size {
                let x = input[input_rows * pairs];
                let base = 4 * pairs;
                output[base] = c0.mul_add(x, output[base]);
                output[base + 1] = c1.mul_add(x, output[base + 1]);
                output[base + 2] = c2.mul_add(x, output[base + 2]);
                output[base + 3] = c3.mul_add(x, output[base + 3]);
            }
            return;
        }
        let mut coefs = [0.0f32; 256];
        let use_cache = output_rows <= coefs.len();
        if use_cache {
            for (dst, &c) in coefs[..output_rows].iter_mut().zip(col) {
                *dst = DEEMPH_SCALE * c as f32;
            }
        }
        let v_rows = output_rows & !7;
        for i in 0..frame_size {
            let x = input[input_rows * i];
            let base = output_rows * i;
            if use_cache {
                let xv = f32x8::splat(avx2, x);
                for r in (0..v_rows).step_by(8) {
                    let cv = f32x8::from_slice(avx2, &coefs[r..r + 8]);
                    let cur = f32x8::from_slice(avx2, &output[base + r..base + r + 8]);
                    cv.mul_add(xv, cur)
                        .store_slice(&mut output[base + r..base + r + 8]);
                }
                for r in v_rows..output_rows {
                    output[base + r] = coefs[r].mul_add(x, output[base + r]);
                }
            } else {
                for r in 0..output_rows {
                    output[base + r] = (DEEMPH_SCALE * col[r] as f32).mul_add(x, output[base + r]);
                }
            }
        }
    }
);

#[cfg(all(feature = "std", any(target_arch = "x86", target_arch = "x86_64")))]
fearless_simd::kernel!(
    fn mapping_out_short_avx2(
        avx2: Avx2,
        col: &[i16],
        input: &[f32],
        input_rows: usize,
        output: &mut [i16],
        output_rows: usize,
        frame_size: usize,
    ) {
        #[cfg(target_arch = "x86")]
        use core::arch::x86::*;
        #[cfg(target_arch = "x86_64")]
        use core::arch::x86_64::*;
        let mut col32 = [0i32; 256];
        let use_cache = output_rows <= col32.len();
        if use_cache {
            for (d, &c) in col32[..output_rows].iter_mut().zip(col) {
                *d = c as i32;
            }
        }
        if output_rows == 4 {
            let c4 = _mm_setr_epi32(col32[0], col32[1], col32[2], col32[3]);
            let round = _mm_set1_epi32(16384);
            for i in 0..frame_size {
                let x = crate::float2int16(input[input_rows * i]) as i32;
                let prod = _mm_mullo_epi32(c4, _mm_set1_epi32(x));
                let shifted = _mm_srai_epi32::<15>(_mm_add_epi32(prod, round));
                let delta: fearless_simd::i32x4<Avx2> = shifted.simd_into(avx2);
                let d = delta.to_array();
                let base = 4 * i;
                for r in 0..4 {
                    output[base + r] = output[base + r].wrapping_add(d[r] as i16);
                }
            }
            return;
        }
        let round = _mm256_set1_epi32(16384);
        let v_rows = output_rows & !7;
        for i in 0..frame_size {
            let x = crate::float2int16(input[input_rows * i]) as i32;
            let base = output_rows * i;
            if use_cache && v_rows > 0 {
                let xv = _mm256_set1_epi32(x);
                for r in (0..v_rows).step_by(8) {
                    let cv: __m256i = i32x8::from_slice(avx2, &col32[r..r + 8]).into();
                    let shifted = _mm256_srai_epi32::<15>(_mm256_add_epi32(
                        _mm256_mullo_epi32(cv, xv),
                        round,
                    ));
                    let delta: i32x8<Avx2> = shifted.simd_into(avx2);
                    for (k, d) in delta.to_array().into_iter().enumerate() {
                        output[base + r + k] = output[base + r + k].wrapping_add(d as i16);
                    }
                }
                for r in v_rows..output_rows {
                    let tmp = col32[r] * x;
                    output[base + r] = output[base + r].wrapping_add(((tmp + 16384) >> 15) as i16);
                }
            } else {
                for r in 0..output_rows {
                    let tmp = col[r] as i32 * x;
                    output[base + r] = output[base + r].wrapping_add(((tmp + 16384) >> 15) as i16);
                }
            }
        }
    }
);

/// Adds one column of a Q15 projection demixing matrix into interleaved float output.
#[cfg(feature = "std")]
pub fn mapping_out_float_simd(
    col: &[i16],
    input: &[f32],
    input_rows: usize,
    output: &mut [f32],
    output_rows: usize,
    frame_size: usize,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        mapping_out_float_avx2(
            avx2,
            col,
            input,
            input_rows,
            output,
            output_rows,
            frame_size,
        );
        return true;
    }
    let _ = (col, input, input_rows, output, output_rows, frame_size);
    false
}

/// Adds one column of a Q15 projection demixing matrix into interleaved `i16` output.
#[cfg(feature = "std")]
pub fn mapping_out_short_simd(
    col: &[i16],
    input: &[f32],
    input_rows: usize,
    output: &mut [i16],
    output_rows: usize,
    frame_size: usize,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        mapping_out_short_avx2(
            avx2,
            col,
            input,
            input_rows,
            output,
            output_rows,
            frame_size,
        );
        return true;
    }
    let _ = (col, input, input_rows, output, output_rows, frame_size);
    false
}

#[cfg(all(feature = "std", any(target_arch = "x86", target_arch = "x86_64")))]
fearless_simd::kernel!(
    fn mapping_out_float_2col_foa_avx2(
        avx2: Avx2,
        col0: &[i16],
        col1: &[i16],
        stream_stereo: &[f32],
        output: &mut [f32],
        frame_size: usize,
    ) {
        let a = [
            DEEMPH_SCALE * col0[0] as f32,
            DEEMPH_SCALE * col0[1] as f32,
            DEEMPH_SCALE * col0[2] as f32,
            DEEMPH_SCALE * col0[3] as f32,
        ];
        let b = [
            DEEMPH_SCALE * col1[0] as f32,
            DEEMPH_SCALE * col1[1] as f32,
            DEEMPH_SCALE * col1[2] as f32,
            DEEMPH_SCALE * col1[3] as f32,
        ];
        let ca = f32x8::simd_from(avx2, [a[0], a[1], a[2], a[3], a[0], a[1], a[2], a[3]]);
        let cb = f32x8::simd_from(avx2, [b[0], b[1], b[2], b[3], b[0], b[1], b[2], b[3]]);
        let pairs = frame_size & !1;
        for i in (0..pairs).step_by(2) {
            let l0 = stream_stereo[2 * i];
            let r0 = stream_stereo[2 * i + 1];
            let l1 = stream_stereo[2 * i + 2];
            let r1 = stream_stereo[2 * i + 3];
            let vl = f32x8::simd_from(avx2, [l0, l0, l0, l0, l1, l1, l1, l1]);
            let vr = f32x8::simd_from(avx2, [r0, r0, r0, r0, r1, r1, r1, r1]);
            let base = 4 * i;
            let cur = f32x8::from_slice(avx2, &output[base..base + 8]);
            let mid = ca.mul_add(vl, cur);
            cb.mul_add(vr, mid).store_slice(&mut output[base..base + 8]);
        }
        if pairs < frame_size {
            let l = stream_stereo[2 * pairs];
            let r = stream_stereo[2 * pairs + 1];
            let base = 4 * pairs;
            for k in 0..4 {
                output[base + k] = b[k].mul_add(r, a[k].mul_add(l, output[base + k]));
            }
        }
    }
);

/// Fuses two adjacent demixing columns from a coupled stereo stream into 4-channel FOA output.
#[cfg(feature = "std")]
pub fn mapping_out_float_2col_foa_simd(
    col0: &[i16],
    col1: &[i16],
    stream_stereo: &[f32],
    output: &mut [f32],
    frame_size: usize,
) -> bool {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        mapping_out_float_2col_foa_avx2(avx2, col0, col1, stream_stereo, output, frame_size);
        return true;
    }
    let _ = (col0, col1, stream_stereo, output, frame_size);
    false
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn plc_extrapolate_energy_avx2(
        _avx2: Avx2,
        dst: &mut [f32],
        exc_slice: &[f32],
        sig_slice: &[f32],
        pitch_index: usize,
        attenuation: f32,
        decay: f32,
    ) -> f32 {
        let mut attenuation = attenuation;
        let mut s1 = 0.0f32;
        let mut j = 0usize;
        for out in dst.iter_mut() {
            if j >= pitch_index {
                j -= pitch_index;
                attenuation *= decay;
            }
            *out = attenuation * exc_slice[j];
            let tmp = attenuation * sig_slice[j];
            s1 = tmp.mul_add(tmp, s1);
            j += 1;
        }
        s1
    }
);

/// Extrapolates decayed PLC excitation and returns expected signal energy `s1`.
pub fn plc_extrapolate_energy_simd(
    dst: &mut [f32],
    exc_slice: &[f32],
    sig_slice: &[f32],
    pitch_index: usize,
    mut attenuation: f32,
    decay: f32,
) -> f32 {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        return plc_extrapolate_energy_avx2(
            avx2,
            dst,
            exc_slice,
            sig_slice,
            pitch_index,
            attenuation,
            decay,
        );
    }
    let mut s1 = 0.0f32;
    let mut j = 0usize;
    for out in dst.iter_mut() {
        if j >= pitch_index {
            j -= pitch_index;
            attenuation *= decay;
        }
        *out = attenuation * exc_slice[j];
        let tmp = attenuation * sig_slice[j];
        s1 = tmp.mul_add(tmp, s1);
        j += 1;
    }
    s1
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn plc_attenuate_avx2(avx2: Avx2, out: &mut [f32], window: &[f32], overlap: usize, ratio: f32) {
        let one = f32x8::splat(avx2, 1.0);
        let neg_diff = f32x8::splat(avx2, -(1.0 - ratio));
        let ov_end = overlap.min(out.len());
        let v_ov = ov_end & !7;
        for i in (0..v_ov).step_by(8) {
            let w = f32x8::from_slice(avx2, &window[i..i + 8]);
            let g = w.mul_add(neg_diff, one);
            (f32x8::from_slice(avx2, &out[i..i + 8]) * g).store_slice(&mut out[i..i + 8]);
        }
        for i in v_ov..ov_end {
            out[i] *= window[i].mul_add(-(1.0 - ratio), 1.0);
        }
        let rv = f32x8::splat(avx2, ratio);
        let tail = &mut out[ov_end..];
        let v_tail = tail.len() & !7;
        for i in (0..v_tail).step_by(8) {
            (f32x8::from_slice(avx2, &tail[i..i + 8]) * rv).store_slice(&mut tail[i..i + 8]);
        }
        for v in &mut tail[v_tail..] {
            *v *= ratio;
        }
    }
);

/// Applies windowed PLC gain attenuation with hardware FMA/SIMD.
pub fn plc_attenuate_simd(out: &mut [f32], window: &[f32], overlap: usize, ratio: f32) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        plc_attenuate_avx2(avx2, out, window, overlap, ratio);
        return;
    }
    for (i, v) in out.iter_mut().enumerate() {
        let g = if i < overlap {
            window[i].mul_add(-(1.0 - ratio), 1.0)
        } else {
            ratio
        };
        *v *= g;
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn plc_unfold_tdac_avx2(
        avx2: Avx2,
        buf: &mut [f32],
        window: &[f32],
        old_overlap: &[f32],
        etmp: &[f32],
        overlap: usize,
    ) {
        let half = overlap / 2;
        let v_end = half & !7;
        for i in (0..v_end).step_by(8) {
            let jb = overlap - 8 - i;
            let w1 = f32x8::from_slice(avx2, &window[i..i + 8]);
            let w2 = rev8(avx2, f32x8::from_slice(avx2, &window[jb..jb + 8]));
            let x2 = f32x8::from_slice(avx2, &old_overlap[i..i + 8]);
            let e1 = f32x8::from_slice(avx2, &etmp[i..i + 8]);
            let e2 = rev8(avx2, f32x8::from_slice(avx2, &etmp[jb..jb + 8]));
            let x1 = w1.mul_add(-e1, w2 * e2);
            w1.mul_add(-x1, w2 * x2).store_slice(&mut buf[i..i + 8]);
            rev8(avx2, w2.mul_add(x1, w1 * x2)).store_slice(&mut buf[jb..jb + 8]);
        }
        for i in v_end..half {
            let (w1, w2) = (window[i], window[overlap - 1 - i]);
            let x2 = old_overlap[i];
            let x1 = w1.mul_add(-etmp[i], w2 * etmp[overlap - 1 - i]);
            buf[i] = w1.mul_add(-x1, w2 * x2);
            buf[overlap - 1 - i] = w2.mul_add(x1, w1 * x2);
        }
    }
);

/// Unfolds the previous frame's TDAC overlap during periodic CELT PLC.
pub fn plc_unfold_tdac_simd(
    buf: &mut [f32],
    window: &[f32],
    old_overlap: &[f32],
    etmp: &[f32],
    overlap: usize,
) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        plc_unfold_tdac_avx2(avx2, buf, window, old_overlap, etmp, overlap);
        return;
    }
    for i in 0..overlap / 2 {
        let (w1, w2) = (window[i], window[overlap - 1 - i]);
        let x2 = old_overlap[i];
        let x1 = w1.mul_add(-etmp[i], w2 * etmp[overlap - 1 - i]);
        buf[i] = w1.mul_add(-x1, w2 * x2);
        buf[overlap - 1 - i] = w2.mul_add(x1, w1 * x2);
    }
}

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
fearless_simd::kernel!(
    fn plc_fold_overlap_avx2(
        avx2: Avx2,
        dst: &mut [f32],
        window: &[f32],
        etmp: &[f32],
        overlap: usize,
    ) {
        let half = overlap / 2;
        let v_end = half & !7;
        for i in (0..v_end).step_by(8) {
            let jb = overlap - 8 - i;
            let w1 = f32x8::from_slice(avx2, &window[i..i + 8]);
            let w2 = rev8(avx2, f32x8::from_slice(avx2, &window[jb..jb + 8]));
            let e1 = f32x8::from_slice(avx2, &etmp[i..i + 8]);
            let e2 = rev8(avx2, f32x8::from_slice(avx2, &etmp[jb..jb + 8]));
            w2.mul_add(e1, w1 * e2).store_slice(&mut dst[i..i + 8]);
        }
        for i in v_end..half {
            dst[i] = window[overlap - i - 1].mul_add(etmp[i], window[i] * etmp[overlap - 1 - i]);
        }
    }
);

/// Folds concealed overlap back into `dst[..overlap/2]` with hardware FMA/SIMD.
pub fn plc_fold_overlap_simd(dst: &mut [f32], window: &[f32], etmp: &[f32], overlap: usize) {
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if let Some(avx2) = crate::arch::cpu_avx2() {
        plc_fold_overlap_avx2(avx2, dst, window, etmp, overlap);
        return;
    }
    for i in 0..overlap / 2 {
        dst[i] = window[overlap - i - 1].mul_add(etmp[i], window[i] * etmp[overlap - 1 - i]);
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use crate::decode_int::IntSample;

    fn simd_backend_uses_fma() -> bool {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            crate::arch::cpu_avx2().is_some()
        }
        #[cfg(target_arch = "aarch64")]
        {
            crate::arch::cpu_neon().is_some()
        }
        #[cfg(not(any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")))]
        {
            false
        }
    }

    #[expect(
        clippy::suboptimal_flops,
        reason = "matches non-fused SimdFloat::mul_add on SSE2 and WASM SIMD128"
    )]
    fn mla_rt(fused: bool, a: f32, b: f32, c: f32) -> f32 {
        if fused { a.mul_add(b, c) } else { a * b + c }
    }

    #[test]
    fn float_to_i16_and_i24_bit_exact_including_edge_cases() {
        let mut src = std::vec::Vec::new();
        for &v in &[
            0.0f32,
            -0.0,
            1.0,
            -1.0,
            2.0,
            -2.0,
            0.5 / 32768.0,
            1.5 / 32768.0,
            2.5 / 32768.0,
            -0.5 / 32768.0,
            -1.5 / 32768.0,
            -2.5 / 32768.0,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            1e-20,
            0.999_999_9,
        ] {
            src.push(v);
        }
        let mut seed = 0x1234_5678u32;
        for _ in 0..100 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            src.push(((seed as i32) as f32) / (i32::MAX as f32) * 1.5);
        }
        let mut out16 = vec![0i16; src.len()];
        let mut out24 = vec![0i32; src.len()];
        float_slice_to_i16(&src, &mut out16);
        float_slice_to_i24(&src, &mut out24);
        for (i, &x) in src.iter().enumerate() {
            assert_eq!(out16[i], crate::float2int16(x), "i16 mismatch at {i}: {x}");
            assert_eq!(out24[i], i32::from_float(x), "i24 mismatch at {i}: {x}");
        }
    }

    #[test]
    fn limit2_within1_handles_bounds_and_nan() {
        let ok = vec![0.25f32; 35];
        assert!(limit2_check_within_1(&ok));
        let mut hi = ok.clone();
        hi[17] = 1.0001;
        assert!(!limit2_check_within_1(&hi));
        let mut lo = ok.clone();
        lo[34] = -1.0001;
        assert!(!limit2_check_within_1(&lo));
        let mut nan = ok;
        nan[5] = f32::NAN;
        assert!(!limit2_check_within_1(&nan));
    }

    #[test]
    fn celt_fir_and_iir_24_match_scalar_bit_exact() {
        let rnum: [f32; 24] = core::array::from_fn(|i| ((i as f32) * 0.13).sin() * 0.1);
        let den: [f32; 24] = core::array::from_fn(|i| rnum[23 - i]);
        let mem: [f32; 24] = core::array::from_fn(|i| ((i as f32) * 0.27).cos() * 0.5);
        let sig: std::vec::Vec<f32> = (0..128 + 24)
            .map(|i| ((i as f32) * 0.19).sin() * 0.8)
            .collect();
        for arch in [Arch::Scalar, Arch::Avx2] {
            let mut exc_simd = vec![0.0f32; 125];
            let mut exc_ref = vec![0.0f32; 125];
            let fir_ran = celt_fir_24_simd(&rnum, &sig, &mut exc_simd, arch);
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if crate::arch::cpu_avx2().is_some() || crate::arch::cpu_sse2().is_some() {
                assert!(fir_ran);
            }
            #[cfg(target_arch = "aarch64")]
            if crate::arch::cpu_neon().is_some() {
                assert!(fir_ran);
            }
            if !fir_ran {
                continue;
            }
            let groups = exc_ref.len() & !3;
            for i in (0..groups).step_by(4) {
                let init = core::array::from_fn(|k| sig[24 + i + k]);
                let s = match arch {
                    Arch::Scalar => crate::pitch::xcorr_kernel::<4, false>(&rnum, &sig[i..], init),
                    _ => crate::pitch::xcorr_kernel::<4, true>(&rnum, &sig[i..], init),
                };
                exc_ref[i..i + 4].copy_from_slice(&s);
            }
            #[expect(
                clippy::suboptimal_flops,
                reason = "matches celt_fir non-fused IEEE-754 mul+add"
            )]
            for i in groups..exc_ref.len() {
                let mut sum = sig[24 + i];
                for (j, &r) in rnum.iter().enumerate() {
                    sum += r * sig[i + j];
                }
                exc_ref[i] = sum;
            }
            for (a, b) in exc_simd.iter().zip(&exc_ref) {
                assert_eq!(a.to_bits(), b.to_bits());
            }

            let mut x_simd = exc_ref.clone();
            let iir_ran = celt_iir_24_simd(&mut x_simd, &den, &mem, arch);
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if crate::arch::cpu_avx2().is_some() || crate::arch::cpu_sse2().is_some() {
                assert!(iir_ran);
            }
            #[cfg(target_arch = "aarch64")]
            if crate::arch::cpu_neon().is_some() {
                assert!(iir_ran);
            }
            if !iir_ran {
                continue;
            }
            let mut x_ref = exc_ref;
            let mut y = [0.0f32; 24 + 128];
            for i in 0..24 {
                y[i] = -mem[23 - i];
            }
            let mut i = 0;
            while i + 3 < x_ref.len() {
                let sum = [x_ref[i], x_ref[i + 1], x_ref[i + 2], x_ref[i + 3]];
                let mut sum = match arch {
                    Arch::Scalar => crate::pitch::xcorr_kernel::<4, false>(&rnum, &y[i..], sum),
                    _ => crate::pitch::xcorr_kernel::<4, true>(&rnum, &y[i..], sum),
                };
                y[i + 24] = -sum[0];
                sum[1] = y[i + 24].mul_add(den[0], sum[1]);
                y[i + 25] = -sum[1];
                sum[2] = y[i + 25].mul_add(den[0], sum[2]);
                sum[2] = y[i + 24].mul_add(den[1], sum[2]);
                y[i + 26] = -sum[2];
                sum[3] = y[i + 26].mul_add(den[0], sum[3]);
                sum[3] = y[i + 25].mul_add(den[1], sum[3]);
                sum[3] = y[i + 24].mul_add(den[2], sum[3]);
                y[i + 27] = -sum[3];
                x_ref[i..i + 4].copy_from_slice(&sum);
                i += 4;
            }
            while i < x_ref.len() {
                let mut sum = x_ref[i];
                for j in 0..24 {
                    sum = rnum[j].mul_add(-y[i + j], sum);
                }
                y[i + 24] = sum;
                x_ref[i] = sum;
                i += 1;
            }
            for (a, b) in x_simd.iter().zip(&x_ref) {
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }
    }

    #[test]
    fn comb_filter_inplace_and_const_match_scalar_bit_exact() {
        let mode = crate::modes::default_mode();
        let window = mode.window;
        let overlap = mode.overlap;
        for arch in [Arch::Scalar, Arch::Avx2] {
            let mut buf_simd: std::vec::Vec<f32> = (0..1600)
                .map(|i| ((i as f32) * 0.071).sin() * 1234.0)
                .collect();
            let mut buf_ref = buf_simd.clone();
            let (y_idx, t0, t1, n) = (600, 15, 73, 485);
            let g0 = [0.21f32, 0.14, 0.05];
            let g1 = [0.32f32, 0.19, 0.07];
            let ran = comb_filter_inplace_simd(
                &mut buf_simd,
                y_idx,
                t0,
                t1,
                n,
                g0,
                g1,
                window,
                overlap,
                arch,
            );
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if crate::arch::cpu_avx2().is_some() || crate::arch::cpu_sse2().is_some() {
                assert!(ran);
            }
            #[cfg(target_arch = "aarch64")]
            if crate::arch::cpu_neon().is_some() {
                assert!(ran);
            }
            if !ran {
                continue;
            }
            let fused = simd_backend_uses_fma();
            for (i, &w) in window.iter().enumerate().take(overlap) {
                let idx = y_idx + i;
                let f = w * w;
                let omf = 1.0 - f;
                let acc = mla_rt(fused, omf * g0[0], buf_ref[idx - t0], buf_ref[idx]);
                let acc = mla_rt(
                    fused,
                    omf * g0[1],
                    buf_ref[idx - t0 + 1] + buf_ref[idx - t0 - 1],
                    acc,
                );
                let acc = mla_rt(
                    fused,
                    omf * g0[2],
                    buf_ref[idx - t0 + 2] + buf_ref[idx - t0 - 2],
                    acc,
                );
                let acc = mla_rt(fused, f * g1[0], buf_ref[idx - t1], acc);
                let acc = mla_rt(
                    fused,
                    f * g1[1],
                    buf_ref[idx - t1 + 1] + buf_ref[idx - t1 - 1],
                    acc,
                );
                buf_ref[idx] = mla_rt(
                    fused,
                    f * g1[2],
                    buf_ref[idx - t1 + 2] + buf_ref[idx - t1 - 2],
                    acc,
                );
            }
            let start = y_idx + overlap - t1 - 2;
            let len = n - overlap;
            let sse_end = if arch == Arch::Scalar { 0 } else { len & !3 };
            for i in 0..len {
                let y_off = start + i + t1 + 2;
                let (x4, x3, x2, x1, x0) = (
                    buf_ref[start + i],
                    buf_ref[start + i + 1],
                    buf_ref[start + i + 2],
                    buf_ref[start + i + 3],
                    buf_ref[start + i + 4],
                );
                buf_ref[y_off] = if i < sse_end {
                    mla_rt(fused, g1[0], x2, buf_ref[y_off])
                        + mla_rt(fused, g1[2], x4 + x0, g1[1] * (x3 + x1))
                } else {
                    let acc = mla_rt(fused, g1[0], x2, buf_ref[y_off]);
                    let acc = mla_rt(fused, g1[1], x1 + x3, acc);
                    mla_rt(fused, g1[2], x0 + x4, acc)
                };
            }
            for (i, (&a, &b)) in buf_simd.iter().zip(&buf_ref).enumerate() {
                assert_eq!(a.to_bits(), b.to_bits(), "comb mismatch at {i} ({arch:?})");
            }
        }
    }

    #[test]
    fn mapping_out_float_foa_and_short_match_scalar_bit_exact() {
        let col0: [i16; 4] = [16384, -8192, 4096, 12345];
        let col1: [i16; 4] = [-5432, 20000, -10000, 7777];
        let stream: std::vec::Vec<f32> = (0..2 * 19)
            .map(|i| ((i as f32) * 0.23).sin() * 0.7)
            .collect();
        let mut out_simd = vec![0.1f32; 4 * 19];
        let mut out_ref = out_simd.clone();
        let foa_ran = mapping_out_float_2col_foa_simd(&col0, &col1, &stream, &mut out_simd, 19);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if crate::arch::cpu_avx2().is_some() {
            assert!(foa_ran);
        }
        if foa_ran {
            for i in 0..19 {
                for r in 0..4 {
                    out_ref[4 * i + r] =
                        (DEEMPH_SCALE * col0[r] as f32).mul_add(stream[2 * i], out_ref[4 * i + r]);
                    out_ref[4 * i + r] = (DEEMPH_SCALE * col1[r] as f32)
                        .mul_add(stream[2 * i + 1], out_ref[4 * i + r]);
                }
            }
            for (a, b) in out_simd.iter().zip(&out_ref) {
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }

        let mut i16_simd = vec![100i16; 4 * 19];
        let mut i16_ref = i16_simd.clone();
        let short_ran = mapping_out_short_simd(&col0, &stream, 2, &mut i16_simd, 4, 19);
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if crate::arch::cpu_avx2().is_some() {
            assert!(short_ran);
        }
        if short_ran {
            for i in 0..19 {
                let x = crate::float2int16(stream[2 * i]) as i32;
                for r in 0..4 {
                    let tmp = col0[r] as i32 * x;
                    i16_ref[4 * i + r] =
                        i16_ref[4 * i + r].wrapping_add(((tmp + 16384) >> 15) as i16);
                }
            }
            assert_eq!(i16_simd, i16_ref);
        }
    }

    #[test]
    fn plc_helpers_and_deemphasis_match_scalar_bit_exact() {
        let mode = crate::modes::default_mode();
        let x0: std::vec::Vec<f32> = (0..120)
            .map(|i| ((i as f32) * 0.11).sin() * 2000.0)
            .collect();
        let x1: std::vec::Vec<f32> = (0..120)
            .map(|i| ((i as f32) * 0.17).cos() * 2000.0)
            .collect();
        for accum in [false, true] {
            let mut pcm_simd = vec![0.25f32; 240];
            let mut pcm_ref = pcm_simd.clone();
            let mut mem_simd = [12.5f32, -7.25];
            let mut mem_ref = mem_simd;
            deemphasis_stereo_interleaved(
                &x0,
                &x1,
                &mut pcm_simd,
                mode.preemph[0],
                &mut mem_simd,
                accum,
            );
            for j in 0..120 {
                for (c, x) in [&x0, &x1].into_iter().enumerate() {
                    let tmp = x[j] + VERY_SMALL + mem_ref[c];
                    mem_ref[c] = mode.preemph[0] * tmp;
                    if accum {
                        pcm_ref[2 * j + c] = DEEMPH_SCALE.mul_add(tmp, pcm_ref[2 * j + c]);
                    } else {
                        pcm_ref[2 * j + c] = DEEMPH_SCALE * tmp;
                    }
                }
            }
            assert_eq!(mem_simd[0].to_bits(), mem_ref[0].to_bits());
            assert_eq!(mem_simd[1].to_bits(), mem_ref[1].to_bits());
            for (a, b) in pcm_simd.iter().zip(&pcm_ref) {
                assert_eq!(a.to_bits(), b.to_bits());
            }
        }

        let mut att_simd = x0.clone();
        let mut att_ref = x0;
        plc_attenuate_simd(&mut att_simd, mode.window, 60, 0.65);
        for (i, v) in att_ref.iter_mut().enumerate() {
            let g = if i < 60 {
                mode.window[i].mul_add(-(1.0 - 0.65), 1.0)
            } else {
                0.65
            };
            *v *= g;
        }
        for (a, b) in att_simd.iter().zip(&att_ref) {
            assert_eq!(a.to_bits(), b.to_bits());
        }
    }

    #[test]
    fn mdct_backward_simd_matches_scalar_all_sizes() {
        let mode = crate::modes::default_mode();
        let overlap = mode.overlap;
        let overlap2 = overlap / 2;
        for (shift, stride) in [(0usize, 1usize), (1, 1), (2, 1), (3, 1), (3, 8)] {
            let st = mode.mdct.fft(shift);
            let n = mode.mdct.n >> shift;
            let n2 = n / 2;
            let n4 = n / 4;
            let t0: std::vec::Vec<f32> = (0..n4)
                .map(|i| (2.0 * core::f32::consts::PI * (i as f32 + 0.125) / n as f32).cos())
                .collect();
            let t1: std::vec::Vec<f32> = (0..n4)
                .map(|i| (2.0 * core::f32::consts::PI * (i as f32 + 0.125) / n as f32).sin())
                .collect();
            let inp: std::vec::Vec<f32> = (0..stride * (n2 - 1) + 1)
                .map(|i| ((i as f32) * 0.037).sin() * 2500.0)
                .collect();
            let mut out_simd = vec![0.0f32; overlap2 + n2];
            for (i, v) in out_simd[..overlap].iter_mut().enumerate() {
                *v = ((i as f32) * 0.13).cos() * 400.0;
            }
            let mut out_ref = out_simd.clone();
            let ran = mdct_backward_simd(
                st,
                &inp,
                &mut out_simd,
                mode.window,
                overlap,
                n2,
                n4,
                stride,
                &t0,
                &t1,
            );
            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if crate::arch::cpu_avx2().is_some() || crate::arch::cpu_sse2().is_some() {
                assert!(ran);
            }
            #[cfg(target_arch = "aarch64")]
            if crate::arch::cpu_neon().is_some() {
                assert!(ran);
            }
            if !ran {
                continue;
            }

            // Scalar reference matching MdctLookup::backward verbatim.
            let mut f2 = vec![crate::kiss_fft::KissCpx::new(0.0, 0.0); n4];
            let x1s = inp.iter().step_by(2 * stride);
            let x2s = inp.iter().rev().step_by(2 * stride);
            for ((&rev, (&x1, &x2)), (&tv0, &tv1)) in st.bitrev[..n4]
                .iter()
                .zip(x1s.zip(x2s))
                .zip(t0.iter().zip(&t1))
            {
                let yr = x1.mul_add(tv1, x2 * tv0);
                let yi = x2.mul_add(-tv1, x1 * tv0);
                f2[rev as usize] = crate::kiss_fft::KissCpx::new(yi, yr);
            }
            crate::kiss_fft::opus_fft_impl(st, &mut f2);
            let out = &mut out_ref[overlap2..overlap2 + n2];
            for i in 0..((n4 + 1) >> 1) {
                let (im0, re0) = (f2[i].r, f2[i].i);
                let yr0 = im0.mul_add(t1[i], re0 * t0[i]);
                let yi0 = im0.mul_add(-t0[i], re0 * t1[i]);
                let j = n4 - 1 - i;
                let (im1, re1) = (f2[j].r, f2[j].i);
                let yr1 = im1.mul_add(t1[j], re1 * t0[j]);
                let yi1 = im1.mul_add(-t0[j], re1 * t1[j]);
                out[2 * i] = yr0;
                out[n2 - 1 - 2 * i] = yi0;
                out[n2 - 2 - 2 * i] = yr1;
                out[2 * i + 1] = yi1;
            }
            let (head, tail) = out_ref[..overlap].split_at_mut(overlap2);
            let (w_head, w_tail) = mode.window[..overlap].split_at(overlap2);
            for (((x2, x1), &wp1), &wp2) in head
                .iter_mut()
                .zip(tail.iter_mut().rev())
                .zip(w_head)
                .zip(w_tail.iter().rev())
            {
                let (a, b) = (*x2, *x1);
                *x2 = b.mul_add(-wp1, a * wp2);
                *x1 = b.mul_add(wp2, a * wp1);
            }
            let fused = simd_backend_uses_fma();
            for (i, (&a, &b)) in out_simd.iter().zip(&out_ref).enumerate() {
                if fused {
                    assert_eq!(
                        a.to_bits(),
                        b.to_bits(),
                        "MDCT backward mismatch shift={shift} stride={stride} i={i}: {a} vs {b}"
                    );
                } else {
                    let tol = 1e-4 * b.abs().max(1.0);
                    assert!(
                        (a - b).abs() <= tol,
                        "MDCT backward mismatch shift={shift} stride={stride} i={i}: {a} vs {b} (tol={tol})"
                    );
                }
            }
        }
    }
}
