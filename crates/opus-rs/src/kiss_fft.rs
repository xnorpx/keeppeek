use core::f64::consts::PI;

#[cfg(not(feature = "std"))]
use crate::compat::Math;
use crate::fixedvec::FixedVec;

pub const MAXFACTORS: usize = 8;

/// Maximum FFT size (`nfft`) used by the MDCT plans. Bounded by `MAX_N4 = 480`.
pub const KISS_MAX_N: usize = 480;

#[derive(Clone, Copy, Debug, Default)]
#[repr(C)]
pub struct KissCpx {
    pub r: f32,
    pub i: f32,
}

impl crate::fixedvec::ConstDefault for KissCpx {
    const DEFAULT: Self = Self::new(0.0, 0.0);
}

impl KissCpx {
    #[inline(always)]
    pub const fn new(r: f32, i: f32) -> Self {
        Self { r, i }
    }
}

#[inline(always)]
fn c_mul(a: &KissCpx, b: &KissCpx) -> KissCpx {
    KissCpx {
        r: a.i.mul_add(-b.i, a.r * b.r),
        i: a.i.mul_add(b.r, a.r * b.i),
    }
}

#[inline(always)]
fn c_sub(a: &KissCpx, b: &KissCpx) -> KissCpx {
    KissCpx {
        r: a.r - b.r,
        i: a.i - b.i,
    }
}

#[inline(always)]
fn c_add(a: &KissCpx, b: &KissCpx) -> KissCpx {
    KissCpx {
        r: a.r + b.r,
        i: a.i + b.i,
    }
}

pub struct KissFftState {
    nfft: usize,
    scale: f32,
    shift: i32,
    factors: [i16; 2 * MAXFACTORS],
    pub bitrev: FixedVec<i16, KISS_MAX_N>,
    twiddles: FixedVec<KissCpx, KISS_MAX_N>,
}

fn kf_factor(n_orig: usize, factors: &mut [i16; 2 * MAXFACTORS]) -> bool {
    if n_orig > KISS_MAX_N {
        return false;
    }
    let mut n = n_orig;
    let mut p: i32 = 4;
    let mut stages = 0;

    loop {
        while !n.is_multiple_of(p as usize) {
            p = match p {
                4 => 2,
                2 => 3,
                _ => p + 2,
            };
            if p > 32000 || (p as i64) * (p as i64) > n as i64 {
                p = n as i32;
            }
        }
        n /= p as usize;

        if p > 5 {
            return false;
        }

        factors[2 * stages] = p as i16;

        if p == 2 && stages > 1 {
            factors[2 * stages] = 4;
            factors[2] = 2;
        }
        stages += 1;

        if n <= 1 {
            break;
        }
    }

    for i in 0..(stages / 2) {
        factors.swap(2 * i, 2 * (stages - i - 1));
    }

    n = n_orig;
    for i in 0..stages {
        n /= factors[2 * i] as usize;
        factors[2 * i + 1] = n as i16;
    }

    true
}

fn compute_bitrev_table(
    fout: i32,
    f: &mut [i16],
    fstride: usize,
    in_stride: usize,
    factors: &[i16],
) {
    let p = factors[0] as i32;
    let m = factors[1] as i32;

    if m == 1 {
        for j in 0..p {
            let idx = (j as usize) * fstride * in_stride;
            f[idx] = (fout + j) as i16;
        }
    } else {
        let mut fout = fout;
        let mut f_offset = 0usize;
        for _ in 0..p {
            compute_bitrev_table(
                fout,
                &mut f[f_offset..],
                fstride * (p as usize),
                in_stride,
                &factors[2..],
            );
            f_offset += fstride * in_stride;
            fout += m;
        }
    }
}

/// Computes double-precision FFT twiddle factors, rounded to `f32` like libopus.
fn compute_twiddles(nfft: usize) -> FixedVec<KissCpx, KISS_MAX_N> {
    let mut out: FixedVec<KissCpx, KISS_MAX_N> = FixedVec::new();
    for i in 0..nfft {
        let phase = (-2.0 * PI / nfft as f64) * i as f64;
        out.push(KissCpx::new(phase.cos() as f32, phase.sin() as f32));
    }
    out
}

impl KissFftState {
    pub fn new(nfft: usize) -> Option<Self> {
        let mut factors = [0i16; 2 * MAXFACTORS];
        if !kf_factor(nfft, &mut factors) {
            return None;
        }

        let scale = 1.0 / nfft as f32;
        let twiddles = compute_twiddles(nfft);

        let mut bitrev = FixedVec::from_value(0i16, nfft);
        compute_bitrev_table(0, &mut bitrev, 1, 1, &factors);

        Some(Self {
            nfft,
            scale,
            shift: -1,
            factors,
            bitrev,
            twiddles,
        })
    }

    pub fn new_sub(base: &Self, nfft: usize) -> Option<Self> {
        let mut factors = [0i16; 2 * MAXFACTORS];
        if !kf_factor(nfft, &mut factors) {
            return None;
        }

        let mut shift = 0i32;
        while shift < 32 && (nfft << shift) != base.nfft {
            shift += 1;
        }
        if shift >= 32 {
            return None;
        }

        let mut bitrev = FixedVec::from_value(0i16, nfft);
        compute_bitrev_table(0, &mut bitrev, 1, 1, &factors);

        Some(Self {
            nfft,
            scale: 1.0 / nfft as f32,
            shift,
            factors,
            bitrev,
            twiddles: base.twiddles.clone(),
        })
    }

    /// Constructs a static-mode FFT plan from precomputed libopus tables.
    pub(crate) const fn from_tables(
        nfft: usize,
        shift: i32,
        factors: [i16; 2 * MAXFACTORS],
        bitrev: [i16; KISS_MAX_N],
        twiddles: [KissCpx; KISS_MAX_N],
    ) -> Self {
        Self {
            nfft,
            scale: 1.0 / nfft as f32,
            shift,
            factors,
            bitrev: FixedVec::from_array(bitrev, nfft),
            twiddles: FixedVec::from_array(twiddles, KISS_MAX_N),
        }
    }

    /// Returns plan metadata with floats as raw bits for plan comparisons in tests.
    #[cfg(all(test, feature = "std"))]
    pub(crate) fn fingerprint(&self) -> impl PartialEq + core::fmt::Debug + use<> {
        (
            (self.nfft, self.scale.to_bits(), self.shift, self.factors),
            self.bitrev.iter().copied().collect::<std::vec::Vec<_>>(),
        )
    }

    /// Returns twiddle factors as flat `(re, im)` pairs for plan comparisons in tests.
    #[cfg(all(test, feature = "std"))]
    pub(crate) fn twiddle_values(&self) -> std::vec::Vec<f32> {
        self.twiddles.iter().flat_map(|c| [c.r, c.i]).collect()
    }

    #[inline]
    pub const fn nfft(&self) -> usize {
        self.nfft
    }

    #[inline]
    pub const fn scale(&self) -> f32 {
        self.scale
    }
}

/// Iterates the `n` butterfly groups of `p * m` values spaced by `mm`.
#[inline(always)]
fn groups(
    fout: &mut [KissCpx],
    p: usize,
    m: usize,
    n: usize,
    mm: usize,
) -> impl Iterator<Item = &mut [KissCpx]> {
    let len = p * m;
    let step = if n > 1 { mm } else { len };
    fout.chunks_mut(step).take(n).map(move |g| &mut g[..len])
}

#[inline(always)]
fn kf_bfly2(fout: &mut [KissCpx], m: usize, n: usize) {
    if m == 1 {
        for f in fout.as_chunks_mut::<2>().0.iter_mut().take(n) {
            let t = f[1];
            f[1] = c_sub(&f[0], &t);
            f[0] = c_add(&f[0], &t);
        }
    } else {
        let tw: f32 = core::f32::consts::FRAC_1_SQRT_2;
        for f in fout.as_chunks_mut::<8>().0.iter_mut().take(n) {
            let t = f[4];
            f[4] = c_sub(&f[0], &t);
            f[0] = c_add(&f[0], &t);

            let t = KissCpx::new((f[5].r + f[5].i) * tw, (f[5].i - f[5].r) * tw);
            f[5] = c_sub(&f[1], &t);
            f[1] = c_add(&f[1], &t);

            let t = KissCpx::new(f[6].i, -f[6].r);
            f[6] = c_sub(&f[2], &t);
            f[2] = c_add(&f[2], &t);

            let t = KissCpx::new((f[7].i - f[7].r) * tw, -(f[7].i + f[7].r) * tw);
            f[7] = c_sub(&f[3], &t);
            f[3] = c_add(&f[3], &t);
        }
    }
}

#[inline(always)]
fn kf_bfly4(
    fout: &mut [KissCpx],
    fstride: usize,
    twiddles: &[KissCpx],
    m: usize,
    n: usize,
    mm: usize,
) {
    if m == 1 {
        for f in fout.as_chunks_mut::<4>().0.iter_mut().take(n) {
            let scratch0 = c_sub(&f[0], &f[2]);
            let sum02 = c_add(&f[0], &f[2]);
            let scratch1 = c_add(&f[1], &f[3]);
            let diff13 = c_sub(&f[1], &f[3]);

            f[0] = c_add(&sum02, &scratch1);
            f[2] = c_sub(&sum02, &scratch1);
            f[1] = KissCpx::new(scratch0.r + diff13.i, scratch0.i - diff13.r);
            f[3] = KissCpx::new(scratch0.r - diff13.i, scratch0.i + diff13.r);
        }
        return;
    }
    for g in groups(fout, 4, m, n, mm) {
        let (f0, rest) = g.split_at_mut(m);
        let (f1, rest) = rest.split_at_mut(m);
        let (f2, f3) = rest.split_at_mut(m);
        let tw1 = twiddles.iter().step_by(fstride);
        let tw2 = twiddles.iter().step_by(2 * fstride);
        let tw3 = twiddles.iter().step_by(3 * fstride);
        let quarters = f0.iter_mut().zip(f1).zip(f2).zip(f3);
        for ((((a, b), c), d), ((t1, t2), t3)) in quarters.zip(tw1.zip(tw2).zip(tw3)) {
            let scratch0 = c_mul(b, t1);
            let scratch1 = c_mul(c, t2);
            let scratch2 = c_mul(d, t3);

            let scratch5 = c_sub(a, &scratch1);
            *a = c_add(a, &scratch1);

            let scratch3 = c_add(&scratch0, &scratch2);
            let scratch4 = c_sub(&scratch0, &scratch2);

            *c = c_sub(a, &scratch3);
            *a = c_add(a, &scratch3);

            *b = KissCpx::new(scratch5.r + scratch4.i, scratch5.i - scratch4.r);
            *d = KissCpx::new(scratch5.r - scratch4.i, scratch5.i + scratch4.r);
        }
    }
}

#[inline(always)]
fn kf_bfly3(
    fout: &mut [KissCpx],
    fstride: usize,
    twiddles: &[KissCpx],
    m: usize,
    n: usize,
    mm: usize,
) {
    let epi3_i = twiddles[fstride * m].i;
    for g in groups(fout, 3, m, n, mm) {
        let (f0, rest) = g.split_at_mut(m);
        let (f1, f2) = rest.split_at_mut(m);
        let tw1 = twiddles.iter().step_by(fstride);
        let tw2 = twiddles.iter().step_by(2 * fstride);
        for (((a, b), c), (t1, t2)) in f0.iter_mut().zip(f1).zip(f2).zip(tw1.zip(tw2)) {
            let scratch1 = c_mul(b, t1);
            let scratch2 = c_mul(c, t2);

            let scratch3 = c_add(&scratch1, &scratch2);
            let scratch0 = c_sub(&scratch1, &scratch2);

            let half_scratch3 = KissCpx::new(scratch3.r * 0.5, scratch3.i * 0.5);
            let fout_m = KissCpx::new(a.r - half_scratch3.r, a.i - half_scratch3.i);
            let scratch0_scaled = KissCpx::new(scratch0.r * epi3_i, scratch0.i * epi3_i);

            *a = c_add(a, &scratch3);
            *b = KissCpx::new(fout_m.r - scratch0_scaled.i, fout_m.i + scratch0_scaled.r);
            *c = KissCpx::new(fout_m.r + scratch0_scaled.i, fout_m.i - scratch0_scaled.r);
        }
    }
}

#[inline(always)]
fn kf_bfly5(
    fout: &mut [KissCpx],
    fstride: usize,
    twiddles: &[KissCpx],
    m: usize,
    n: usize,
    mm: usize,
) {
    let ya = twiddles[fstride * m];
    let yb = twiddles[2 * fstride * m];
    for g in groups(fout, 5, m, n, mm) {
        let (f0, rest) = g.split_at_mut(m);
        let (f1, rest) = rest.split_at_mut(m);
        let (f2, rest) = rest.split_at_mut(m);
        let (f3, f4) = rest.split_at_mut(m);
        let tw1 = twiddles.iter().step_by(fstride);
        let tw2 = twiddles.iter().step_by(2 * fstride);
        let tw3 = twiddles.iter().step_by(3 * fstride);
        let tw4 = twiddles.iter().step_by(4 * fstride);
        let fifths = f0.iter_mut().zip(f1).zip(f2).zip(f3).zip(f4);
        let tws = tw1.zip(tw2).zip(tw3).zip(tw4);
        for (((((f0, f1), f2), f3), f4), (((t1, t2), t3), t4)) in fifths.zip(tws) {
            let scratch0 = *f0;

            let scratch1 = c_mul(f1, t1);
            let scratch2 = c_mul(f2, t2);
            let scratch3 = c_mul(f3, t3);
            let scratch4 = c_mul(f4, t4);

            let scratch7 = c_add(&scratch1, &scratch4);
            let scratch10 = c_sub(&scratch1, &scratch4);
            let scratch8 = c_add(&scratch2, &scratch3);
            let scratch9 = c_sub(&scratch2, &scratch3);

            *f0 = KissCpx::new(
                scratch0.r + (scratch7.r + scratch8.r),
                scratch0.i + (scratch7.i + scratch8.i),
            );

            let scratch5 = KissCpx::new(
                scratch0.r + scratch8.r.mul_add(yb.r, scratch7.r * ya.r),
                scratch0.i + scratch8.i.mul_add(yb.r, scratch7.i * ya.r),
            );

            let scratch6 = KissCpx::new(
                scratch9.i.mul_add(yb.i, scratch10.i * ya.i),
                -scratch9.r.mul_add(yb.i, scratch10.r * ya.i),
            );

            *f1 = c_sub(&scratch5, &scratch6);
            *f4 = c_add(&scratch5, &scratch6);

            let scratch11 = KissCpx::new(
                scratch0.r + scratch8.r.mul_add(ya.r, scratch7.r * yb.r),
                scratch0.i + scratch8.i.mul_add(ya.r, scratch7.i * yb.r),
            );

            let scratch12 = KissCpx::new(
                scratch10.i.mul_add(-yb.i, scratch9.i * ya.i),
                scratch9.r.mul_add(-ya.i, scratch10.r * yb.i),
            );

            *f2 = c_add(&scratch11, &scratch12);
            *f3 = c_sub(&scratch11, &scratch12);
        }
    }
}

/// Runs the FFT stages in place on interleaved `KissCpx` values.
pub fn opus_fft_impl(st: &KissFftState, fout: &mut [KissCpx]) {
    assert!(
        fout.len() >= st.nfft,
        "opus_fft_impl: fout.len() ({}) < nfft ({})",
        fout.len(),
        st.nfft
    );
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    if st.nfft <= KISS_MAX_N && st.nfft.is_multiple_of(4) {
        let mut re = [0.0f32; KISS_MAX_N];
        let mut im = [0.0f32; KISS_MAX_N];
        let n = st.nfft;
        if simd_fft::deinterleave_and_run(st, &mut fout[..n], &mut re[..n], &mut im[..n]) {
            return;
        }
    }
    fft_stages(st, fout);
}

/// Runs the FFT stages in place on separate real and imaginary buffers.
pub(crate) fn opus_fft_impl_soa(st: &KissFftState, re: &mut [f32], im: &mut [f32]) {
    let n = st.nfft;
    assert!(
        re.len() >= n && im.len() >= n,
        "opus_fft_impl_soa: buffers ({}, {}) < nfft ({n})",
        re.len(),
        im.len()
    );
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    if n.is_multiple_of(4) && simd_fft::run_soa(st, &mut re[..n], &mut im[..n]) {
        return;
    }
    let mut cpx = [KissCpx::new(0.0, 0.0); KISS_MAX_N];
    for i in 0..n {
        cpx[i] = KissCpx::new(re[i], im[i]);
    }
    fft_stages(st, &mut cpx[..n]);
    for i in 0..n {
        re[i] = cpx[i].r;
        im[i] = cpx[i].i;
    }
}

#[inline(always)]
fn fft_stages(st: &KissFftState, fout: &mut [KissCpx]) {
    assert!(
        fout.len() >= st.nfft,
        "opus_fft_impl: fout.len() ({}) < nfft ({})",
        fout.len(),
        st.nfft
    );
    let factors = &st.factors;
    let twiddles = &st.twiddles;

    let mut fstride = [0usize; MAXFACTORS + 1];
    fstride[0] = 1;
    let mut l = 0;
    let mut m;

    loop {
        let p = factors[2 * l] as usize;
        m = factors[2 * l + 1] as usize;
        fstride[l + 1] = fstride[l] * p;
        l += 1;
        if m == 1 {
            break;
        }
    }

    let shift = if st.shift > 0 { st.shift as usize } else { 0 };

    m = factors[2 * l - 1] as usize;
    for i in (0..l).rev() {
        let p = factors[2 * i] as usize;
        let fstride_i = fstride[i];
        let fstride_adjusted = fstride_i << shift;

        let m2 = if i > 0 {
            factors[2 * i - 1] as usize
        } else {
            1
        };

        match p {
            2 => kf_bfly2(fout, m, fstride_i),
            4 => kf_bfly4(fout, fstride_adjusted, twiddles, m, fstride_i, m2),
            3 => kf_bfly3(fout, fstride_adjusted, twiddles, m, fstride_i, m2),
            5 => kf_bfly5(fout, fstride_adjusted, twiddles, m, fstride_i, m2),
            _ => {}
        }

        m = m2;
    }
}

pub fn opus_fft(st: &KissFftState, fin: &[KissCpx], fout: &mut [KissCpx]) {
    let scale = st.scale;
    let nfft = st.nfft;
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    if nfft <= KISS_MAX_N && nfft.is_multiple_of(4) {
        let mut re = [0.0f32; KISS_MAX_N];
        let mut im = [0.0f32; KISS_MAX_N];
        for (x, &rev) in fin[..nfft].iter().zip(&st.bitrev[..nfft]) {
            let idx = rev as usize;
            re[idx] = x.r * scale;
            im[idx] = x.i * scale;
        }
        if simd_fft::run_soa_and_interleave(st, &mut re[..nfft], &mut im[..nfft], &mut fout[..nfft])
        {
            return;
        }
    }

    for (x, &rev) in fin[..nfft].iter().zip(&st.bitrev[..nfft]) {
        fout[rev as usize] = KissCpx::new(x.r * scale, x.i * scale);
    }

    opus_fft_impl(st, fout);
}

pub fn opus_ifft(st: &KissFftState, fin: &[KissCpx], fout: &mut [KissCpx]) {
    let nfft = st.nfft;
    #[cfg(any(
        target_arch = "x86",
        target_arch = "x86_64",
        target_arch = "aarch64",
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    if nfft <= KISS_MAX_N && nfft.is_multiple_of(4) {
        let mut re = [0.0f32; KISS_MAX_N];
        let mut im = [0.0f32; KISS_MAX_N];
        for (x, &rev) in fin[..nfft].iter().zip(&st.bitrev[..nfft]) {
            let idx = rev as usize;
            re[idx] = x.r;
            im[idx] = -x.i;
        }
        if simd_fft::run_soa_and_interleave_conj(
            st,
            &mut re[..nfft],
            &mut im[..nfft],
            &mut fout[..nfft],
        ) {
            return;
        }
    }

    for (x, &rev) in fin[..nfft].iter().zip(&st.bitrev[..nfft]) {
        fout[rev as usize] = KissCpx::new(x.r, -x.i);
    }

    opus_fft_impl(st, fout);

    for x in &mut fout[..nfft] {
        x.i = -x.i;
    }
}

#[cfg(any(
    target_arch = "x86",
    target_arch = "x86_64",
    target_arch = "aarch64",
    all(target_arch = "wasm32", target_feature = "simd128")
))]
mod simd_fft {
    use super::{KissCpx, KissFftState, MAXFACTORS};
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    use fearless_simd::{Avx2, f32x8};
    use fearless_simd::{f32x4, prelude::*};

    #[inline(always)]
    fn cpx_mul_v<S: Simd, V: SimdFloat<S>>(ar: V, ai: V, br: V, bi: V) -> (V, V) {
        (ai.mul_add(-bi, ar * br), ai.mul_add(br, ar * bi))
    }

    #[inline(always)]
    fn deinterleave_cpx4<S: Simd>(simd: S, src: &[KissCpx], re: &mut [f32], im: &mut [f32]) {
        for ((c, r), i) in src
            .as_chunks::<4>()
            .0
            .iter()
            .zip(re.as_chunks_mut::<4>().0)
            .zip(im.as_chunks_mut::<4>().0)
        {
            let a = f32x4::simd_from(simd, [c[0].r, c[0].i, c[1].r, c[1].i]);
            let b = f32x4::simd_from(simd, [c[2].r, c[2].i, c[3].r, c[3].i]);
            let (vr, vi) = simd.deinterleave_f32x4(a, b);
            vr.store_slice(r);
            vi.store_slice(i);
        }
    }

    #[inline(always)]
    fn interleave_cpx4<S: Simd, const CONJ: bool>(
        simd: S,
        re: &[f32],
        im: &[f32],
        dst: &mut [KissCpx],
    ) {
        for ((r, i), c) in re
            .as_chunks::<4>()
            .0
            .iter()
            .zip(im.as_chunks::<4>().0)
            .zip(dst.as_chunks_mut::<4>().0)
        {
            let vr = f32x4::from_slice(simd, r);
            let mut vi = f32x4::from_slice(simd, i);
            if CONJ {
                vi = -vi;
            }
            let (lo, hi) = simd.interleave_f32x4(vr, vi);
            let a = lo.to_array();
            let b = hi.to_array();
            c[0] = KissCpx::new(a[0], a[1]);
            c[1] = KissCpx::new(a[2], a[3]);
            c[2] = KissCpx::new(b[0], b[1]);
            c[3] = KissCpx::new(b[2], b[3]);
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fearless_simd::kernel!(
        #[inline(always)]
        fn transpose4x4_f32x8(
            simd: Avx2,
            a: f32x8<Avx2>,
            b: f32x8<Avx2>,
            c: f32x8<Avx2>,
            d: f32x8<Avx2>,
        ) -> [f32x8<Avx2>; 4] {
            #[cfg(target_arch = "x86")]
            use core::arch::x86::*;
            #[cfg(target_arch = "x86_64")]
            use core::arch::x86_64::*;
            let (a, b, c, d): (__m256, __m256, __m256, __m256) =
                (a.into(), b.into(), c.into(), d.into());
            let t0 = _mm256_unpacklo_ps(a, b);
            let t1 = _mm256_unpackhi_ps(a, b);
            let t2 = _mm256_unpacklo_ps(c, d);
            let t3 = _mm256_unpackhi_ps(c, d);
            [
                _mm256_shuffle_ps::<0x44>(t0, t2).simd_into(simd),
                _mm256_shuffle_ps::<0xEE>(t0, t2).simd_into(simd),
                _mm256_shuffle_ps::<0x44>(t1, t3).simd_into(simd),
                _mm256_shuffle_ps::<0xEE>(t1, t3).simd_into(simd),
            ]
        }
    );

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[inline(always)]
    fn bfly4_m1_avx2(simd: Avx2, re: &mut [f32], im: &mut [f32], n: usize) {
        let groups8 = n & !7;
        for g in (0..groups8).step_by(8) {
            let b = g * 4;
            let [r0, r1, r2, r3] = transpose4x4_f32x8(
                simd,
                f32x8::from_slice(simd, &re[b..b + 8]),
                f32x8::from_slice(simd, &re[b + 8..b + 16]),
                f32x8::from_slice(simd, &re[b + 16..b + 24]),
                f32x8::from_slice(simd, &re[b + 24..b + 32]),
            );
            let [i0, i1, i2, i3] = transpose4x4_f32x8(
                simd,
                f32x8::from_slice(simd, &im[b..b + 8]),
                f32x8::from_slice(simd, &im[b + 8..b + 16]),
                f32x8::from_slice(simd, &im[b + 16..b + 24]),
                f32x8::from_slice(simd, &im[b + 24..b + 32]),
            );
            let (s0r, s0i) = (r0 - r2, i0 - i2);
            let (sum02r, sum02i) = (r0 + r2, i0 + i2);
            let (s1r, s1i) = (r1 + r3, i1 + i3);
            let (d13r, d13i) = (r1 - r3, i1 - i3);
            let [or0, or1, or2, or3] =
                transpose4x4_f32x8(simd, sum02r + s1r, s0r + d13i, sum02r - s1r, s0r - d13i);
            let [oi0, oi1, oi2, oi3] =
                transpose4x4_f32x8(simd, sum02i + s1i, s0i - d13r, sum02i - s1i, s0i + d13r);
            or0.store_slice(&mut re[b..b + 8]);
            or1.store_slice(&mut re[b + 8..b + 16]);
            or2.store_slice(&mut re[b + 16..b + 24]);
            or3.store_slice(&mut re[b + 24..b + 32]);
            oi0.store_slice(&mut im[b..b + 8]);
            oi1.store_slice(&mut im[b + 8..b + 16]);
            oi2.store_slice(&mut im[b + 16..b + 24]);
            oi3.store_slice(&mut im[b + 24..b + 32]);
        }
        if groups8 < n {
            let off = groups8 * 4;
            bfly4_m1_v4(simd, &mut re[off..], &mut im[off..], n - groups8);
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    fearless_simd::kernel!(
        #[inline(always)]
        fn bfly2_m4_avx2(simd: Avx2, re: &mut [f32], im: &mut [f32], n: usize) {
            #[cfg(target_arch = "x86")]
            use core::arch::x86::*;
            #[cfg(target_arch = "x86_64")]
            use core::arch::x86_64::*;
            let tw = _mm256_set1_ps(core::f32::consts::FRAC_1_SQRT_2);
            let sign = _mm256_set1_ps(-0.0);
            let pairs = n & !1;
            for g in (0..pairs).step_by(2) {
                let b = g * 8;
                let r_lo: __m256 = f32x8::from_slice(simd, &re[b..b + 8]).into();
                let r_hi: __m256 = f32x8::from_slice(simd, &re[b + 8..b + 16]).into();
                let i_lo: __m256 = f32x8::from_slice(simd, &im[b..b + 8]).into();
                let i_hi: __m256 = f32x8::from_slice(simd, &im[b + 8..b + 16]).into();
                let ar = _mm256_permute2f128_ps::<0x20>(r_lo, r_hi);
                let br = _mm256_permute2f128_ps::<0x31>(r_lo, r_hi);
                let ai = _mm256_permute2f128_ps::<0x20>(i_lo, i_hi);
                let bi = _mm256_permute2f128_ps::<0x31>(i_lo, i_hi);
                let sum_tw = _mm256_mul_ps(_mm256_add_ps(br, bi), tw);
                let diff_tw = _mm256_mul_ps(_mm256_sub_ps(bi, br), tw);
                let tr = _mm256_blend_ps::<0b1100_1100>(
                    _mm256_blend_ps::<0b1010_1010>(br, sum_tw),
                    _mm256_blend_ps::<0b1010_1010>(bi, diff_tw),
                );
                let ti = _mm256_blend_ps::<0b1100_1100>(
                    _mm256_blend_ps::<0b1010_1010>(bi, diff_tw),
                    _mm256_blend_ps::<0b1010_1010>(
                        _mm256_xor_ps(br, sign),
                        _mm256_xor_ps(sum_tw, sign),
                    ),
                );
                let oar = _mm256_add_ps(ar, tr);
                let obr = _mm256_sub_ps(ar, tr);
                let oai = _mm256_add_ps(ai, ti);
                let obi = _mm256_sub_ps(ai, ti);
                let out_r0: f32x8<Avx2> = _mm256_permute2f128_ps::<0x20>(oar, obr).simd_into(simd);
                let out_r1: f32x8<Avx2> = _mm256_permute2f128_ps::<0x31>(oar, obr).simd_into(simd);
                let out_i0: f32x8<Avx2> = _mm256_permute2f128_ps::<0x20>(oai, obi).simd_into(simd);
                let out_i1: f32x8<Avx2> = _mm256_permute2f128_ps::<0x31>(oai, obi).simd_into(simd);
                out_r0.store_slice(&mut re[b..b + 8]);
                out_r1.store_slice(&mut re[b + 8..b + 16]);
                out_i0.store_slice(&mut im[b..b + 8]);
                out_i1.store_slice(&mut im[b + 8..b + 16]);
            }
            if pairs < n {
                let off = pairs * 8;
                bfly2_m4_v4(simd, &mut re[off..], &mut im[off..], 1);
            }
        }
    );

    #[inline(always)]
    fn bfly4_m1_v4<S: Simd>(simd: S, re: &mut [f32], im: &mut [f32], n: usize) {
        let groups4 = n & !3;
        for g in (0..groups4).step_by(4) {
            let base = g * 4;
            let [r0, r1, r2, r3] = f32x4::load_four_interleaved(simd, &re[base..base + 16]);
            let [i0, i1, i2, i3] = f32x4::load_four_interleaved(simd, &im[base..base + 16]);
            let s0r = r0 - r2;
            let s0i = i0 - i2;
            let sum02r = r0 + r2;
            let sum02i = i0 + i2;
            let s1r = r1 + r3;
            let s1i = i1 + i3;
            let d13r = r1 - r3;
            let d13i = i1 - i3;
            f32x4::store_four_interleaved(
                [sum02r + s1r, s0r + d13i, sum02r - s1r, s0r - d13i],
                &mut re[base..base + 16],
            );
            f32x4::store_four_interleaved(
                [sum02i + s1i, s0i - d13r, sum02i - s1i, s0i + d13r],
                &mut im[base..base + 16],
            );
        }
        for g in groups4..n {
            let b = g * 4;
            let (r0, r1, r2, r3) = (re[b], re[b + 1], re[b + 2], re[b + 3]);
            let (i0, i1, i2, i3) = (im[b], im[b + 1], im[b + 2], im[b + 3]);
            let (s0r, s0i) = (r0 - r2, i0 - i2);
            let (sum02r, sum02i) = (r0 + r2, i0 + i2);
            let (s1r, s1i) = (r1 + r3, i1 + i3);
            let (d13r, d13i) = (r1 - r3, i1 - i3);
            re[b] = sum02r + s1r;
            im[b] = sum02i + s1i;
            re[b + 2] = sum02r - s1r;
            im[b + 2] = sum02i - s1i;
            re[b + 1] = s0r + d13i;
            im[b + 1] = s0i - d13r;
            re[b + 3] = s0r - d13i;
            im[b + 3] = s0i + d13r;
        }
    }

    #[inline(always)]
    fn bfly2_m4_v4<S: Simd>(simd: S, re: &mut [f32], im: &mut [f32], n: usize) {
        let tw = f32x4::splat(simd, core::f32::consts::FRAC_1_SQRT_2);
        let mask_b = simd.simd_lt_f32x4(
            f32x4::simd_from(simd, [0.0, 1.0, 0.0, 1.0]),
            f32x4::splat(simd, 0.5),
        );
        let mask_lo = simd.simd_lt_f32x4(
            f32x4::simd_from(simd, [0.0, 0.0, 1.0, 1.0]),
            f32x4::splat(simd, 0.5),
        );
        for g in 0..n {
            let b = g * 8;
            let ar = f32x4::from_slice(simd, &re[b..b + 4]);
            let ai = f32x4::from_slice(simd, &im[b..b + 4]);
            let br = f32x4::from_slice(simd, &re[b + 4..b + 8]);
            let bi = f32x4::from_slice(simd, &im[b + 4..b + 8]);
            let sum_tw = (br + bi) * tw;
            let diff_tw = (bi - br) * tw;
            // Real t: [br0, (br1+bi1)*tw, bi2, (bi3-br3)*tw]
            let tr_lo = mask_b.select(br, sum_tw);
            let tr_hi = mask_b.select(bi, diff_tw);
            let tr = mask_lo.select(tr_lo, tr_hi);
            // Imag t: [bi0, (bi1-br1)*tw, -br2, -(bi3+br3)*tw]
            let ti_lo = mask_b.select(bi, diff_tw);
            let ti_hi = mask_b.select(-br, -sum_tw);
            let ti = mask_lo.select(ti_lo, ti_hi);
            (ar + tr).store_slice(&mut re[b..b + 4]);
            (ai + ti).store_slice(&mut im[b..b + 4]);
            (ar - tr).store_slice(&mut re[b + 4..b + 8]);
            (ai - ti).store_slice(&mut im[b + 4..b + 8]);
        }
    }

    #[inline(always)]
    fn load_tw4<S: Simd>(
        simd: S,
        tw: &[KissCpx],
        start: usize,
        step: usize,
    ) -> (f32x4<S>, f32x4<S>) {
        let t0 = tw[start];
        let t1 = tw[start + step];
        let t2 = tw[start + 2 * step];
        let t3 = tw[start + 3 * step];
        (
            f32x4::simd_from(simd, [t0.r, t1.r, t2.r, t3.r]),
            f32x4::simd_from(simd, [t0.i, t1.i, t2.i, t3.i]),
        )
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[inline(always)]
    fn load_tw8(
        simd: Avx2,
        tw: &[KissCpx],
        start: usize,
        step: usize,
    ) -> (f32x8<Avx2>, f32x8<Avx2>) {
        let t0 = tw[start];
        let t1 = tw[start + step];
        let t2 = tw[start + 2 * step];
        let t3 = tw[start + 3 * step];
        let t4 = tw[start + 4 * step];
        let t5 = tw[start + 5 * step];
        let t6 = tw[start + 6 * step];
        let t7 = tw[start + 7 * step];
        (
            f32x8::simd_from(simd, [t0.r, t1.r, t2.r, t3.r, t4.r, t5.r, t6.r, t7.r]),
            f32x8::simd_from(simd, [t0.i, t1.i, t2.i, t3.i, t4.i, t5.i, t6.i, t7.i]),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "SoA FFT butterfly takes explicit real/imag planes, strides, and twiddles"
    )]
    #[inline(always)]
    fn bfly4_v4<S: Simd>(
        simd: S,
        re: &mut [f32],
        im: &mut [f32],
        fstride: usize,
        tw: &[KissCpx],
        m: usize,
        n: usize,
        mm: usize,
    ) {
        let step = if n > 1 { mm } else { 4 * m };
        for j in (0..m).step_by(4) {
            let (t1r, t1i) = load_tw4(simd, tw, j * fstride, fstride);
            let (t2r, t2i) = load_tw4(simd, tw, j * 2 * fstride, 2 * fstride);
            let (t3r, t3i) = load_tw4(simd, tw, j * 3 * fstride, 3 * fstride);
            for g in 0..n {
                let b0 = g * step + j;
                let (b1, b2, b3) = (b0 + m, b0 + 2 * m, b0 + 3 * m);
                let ar = f32x4::from_slice(simd, &re[b0..b0 + 4]);
                let ai = f32x4::from_slice(simd, &im[b0..b0 + 4]);
                let (s0r, s0i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b1..b1 + 4]),
                    f32x4::from_slice(simd, &im[b1..b1 + 4]),
                    t1r,
                    t1i,
                );
                let (s1r, s1i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b2..b2 + 4]),
                    f32x4::from_slice(simd, &im[b2..b2 + 4]),
                    t2r,
                    t2i,
                );
                let (s2r, s2i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b3..b3 + 4]),
                    f32x4::from_slice(simd, &im[b3..b3 + 4]),
                    t3r,
                    t3i,
                );
                let s5r = ar - s1r;
                let s5i = ai - s1i;
                let ar = ar + s1r;
                let ai = ai + s1i;
                let s3r = s0r + s2r;
                let s3i = s0i + s2i;
                let s4r = s0r - s2r;
                let s4i = s0i - s2i;
                (ar + s3r).store_slice(&mut re[b0..b0 + 4]);
                (ai + s3i).store_slice(&mut im[b0..b0 + 4]);
                (ar - s3r).store_slice(&mut re[b2..b2 + 4]);
                (ai - s3i).store_slice(&mut im[b2..b2 + 4]);
                (s5r + s4i).store_slice(&mut re[b1..b1 + 4]);
                (s5i - s4r).store_slice(&mut im[b1..b1 + 4]);
                (s5r - s4i).store_slice(&mut re[b3..b3 + 4]);
                (s5i + s4r).store_slice(&mut im[b3..b3 + 4]);
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[expect(
        clippy::too_many_arguments,
        reason = "SoA FFT butterfly takes explicit real/imag planes, strides, and twiddles"
    )]
    #[inline(always)]
    fn bfly4_v8(
        simd: Avx2,
        re: &mut [f32],
        im: &mut [f32],
        fstride: usize,
        tw: &[KissCpx],
        m: usize,
        n: usize,
        mm: usize,
    ) {
        let step = if n > 1 { mm } else { 4 * m };
        for j in (0..m).step_by(8) {
            let (t1r, t1i) = load_tw8(simd, tw, j * fstride, fstride);
            let (t2r, t2i) = load_tw8(simd, tw, j * 2 * fstride, 2 * fstride);
            let (t3r, t3i) = load_tw8(simd, tw, j * 3 * fstride, 3 * fstride);
            for g in 0..n {
                let b0 = g * step + j;
                let (b1, b2, b3) = (b0 + m, b0 + 2 * m, b0 + 3 * m);
                let ar = f32x8::from_slice(simd, &re[b0..b0 + 8]);
                let ai = f32x8::from_slice(simd, &im[b0..b0 + 8]);
                let (s0r, s0i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b1..b1 + 8]),
                    f32x8::from_slice(simd, &im[b1..b1 + 8]),
                    t1r,
                    t1i,
                );
                let (s1r, s1i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b2..b2 + 8]),
                    f32x8::from_slice(simd, &im[b2..b2 + 8]),
                    t2r,
                    t2i,
                );
                let (s2r, s2i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b3..b3 + 8]),
                    f32x8::from_slice(simd, &im[b3..b3 + 8]),
                    t3r,
                    t3i,
                );
                let s5r = ar - s1r;
                let s5i = ai - s1i;
                let ar = ar + s1r;
                let ai = ai + s1i;
                let s3r = s0r + s2r;
                let s3i = s0i + s2i;
                let s4r = s0r - s2r;
                let s4i = s0i - s2i;
                (ar + s3r).store_slice(&mut re[b0..b0 + 8]);
                (ai + s3i).store_slice(&mut im[b0..b0 + 8]);
                (ar - s3r).store_slice(&mut re[b2..b2 + 8]);
                (ai - s3i).store_slice(&mut im[b2..b2 + 8]);
                (s5r + s4i).store_slice(&mut re[b1..b1 + 8]);
                (s5i - s4r).store_slice(&mut im[b1..b1 + 8]);
                (s5r - s4i).store_slice(&mut re[b3..b3 + 8]);
                (s5i + s4r).store_slice(&mut im[b3..b3 + 8]);
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "SoA FFT butterfly takes explicit real/imag planes, strides, and twiddles"
    )]
    #[inline(always)]
    fn bfly3_v4<S: Simd>(
        simd: S,
        re: &mut [f32],
        im: &mut [f32],
        fstride: usize,
        tw: &[KissCpx],
        m: usize,
        n: usize,
        mm: usize,
    ) {
        let epi3_i = f32x4::splat(simd, tw[fstride * m].i);
        let half = f32x4::splat(simd, 0.5);
        let step = if n > 1 { mm } else { 3 * m };
        for j in (0..m).step_by(4) {
            let (t1r, t1i) = load_tw4(simd, tw, j * fstride, fstride);
            let (t2r, t2i) = load_tw4(simd, tw, j * 2 * fstride, 2 * fstride);
            for g in 0..n {
                let b0 = g * step + j;
                let (b1, b2) = (b0 + m, b0 + 2 * m);
                let ar = f32x4::from_slice(simd, &re[b0..b0 + 4]);
                let ai = f32x4::from_slice(simd, &im[b0..b0 + 4]);
                let (s1r, s1i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b1..b1 + 4]),
                    f32x4::from_slice(simd, &im[b1..b1 + 4]),
                    t1r,
                    t1i,
                );
                let (s2r, s2i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b2..b2 + 4]),
                    f32x4::from_slice(simd, &im[b2..b2 + 4]),
                    t2r,
                    t2i,
                );
                let s3r = s1r + s2r;
                let s3i = s1i + s2i;
                let s0r = (s1r - s2r) * epi3_i;
                let s0i = (s1i - s2i) * epi3_i;
                let fmr = ar - s3r * half;
                let fmi = ai - s3i * half;
                (ar + s3r).store_slice(&mut re[b0..b0 + 4]);
                (ai + s3i).store_slice(&mut im[b0..b0 + 4]);
                (fmr - s0i).store_slice(&mut re[b1..b1 + 4]);
                (fmi + s0r).store_slice(&mut im[b1..b1 + 4]);
                (fmr + s0i).store_slice(&mut re[b2..b2 + 4]);
                (fmi - s0r).store_slice(&mut im[b2..b2 + 4]);
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[expect(
        clippy::too_many_arguments,
        reason = "SoA FFT butterfly takes explicit real/imag planes, strides, and twiddles"
    )]
    #[inline(always)]
    fn bfly3_v8(
        simd: Avx2,
        re: &mut [f32],
        im: &mut [f32],
        fstride: usize,
        tw: &[KissCpx],
        m: usize,
        n: usize,
        mm: usize,
    ) {
        let epi3_i = f32x8::splat(simd, tw[fstride * m].i);
        let half = f32x8::splat(simd, 0.5);
        let step = if n > 1 { mm } else { 3 * m };
        for j in (0..m).step_by(8) {
            let (t1r, t1i) = load_tw8(simd, tw, j * fstride, fstride);
            let (t2r, t2i) = load_tw8(simd, tw, j * 2 * fstride, 2 * fstride);
            for g in 0..n {
                let b0 = g * step + j;
                let (b1, b2) = (b0 + m, b0 + 2 * m);
                let ar = f32x8::from_slice(simd, &re[b0..b0 + 8]);
                let ai = f32x8::from_slice(simd, &im[b0..b0 + 8]);
                let (s1r, s1i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b1..b1 + 8]),
                    f32x8::from_slice(simd, &im[b1..b1 + 8]),
                    t1r,
                    t1i,
                );
                let (s2r, s2i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b2..b2 + 8]),
                    f32x8::from_slice(simd, &im[b2..b2 + 8]),
                    t2r,
                    t2i,
                );
                let s3r = s1r + s2r;
                let s3i = s1i + s2i;
                let s0r = (s1r - s2r) * epi3_i;
                let s0i = (s1i - s2i) * epi3_i;
                let fmr = ar - s3r * half;
                let fmi = ai - s3i * half;
                (ar + s3r).store_slice(&mut re[b0..b0 + 8]);
                (ai + s3i).store_slice(&mut im[b0..b0 + 8]);
                (fmr - s0i).store_slice(&mut re[b1..b1 + 8]);
                (fmi + s0r).store_slice(&mut im[b1..b1 + 8]);
                (fmr + s0i).store_slice(&mut re[b2..b2 + 8]);
                (fmi - s0r).store_slice(&mut im[b2..b2 + 8]);
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "SoA FFT butterfly takes explicit real/imag planes, strides, and twiddles"
    )]
    #[inline(always)]
    fn bfly5_v4<S: Simd>(
        simd: S,
        re: &mut [f32],
        im: &mut [f32],
        fstride: usize,
        tw: &[KissCpx],
        m: usize,
        n: usize,
        mm: usize,
    ) {
        let ya = tw[fstride * m];
        let yb = tw[2 * fstride * m];
        let (yar, yai) = (f32x4::splat(simd, ya.r), f32x4::splat(simd, ya.i));
        let (ybr, ybi) = (f32x4::splat(simd, yb.r), f32x4::splat(simd, yb.i));
        let step = if n > 1 { mm } else { 5 * m };
        for j in (0..m).step_by(4) {
            let (t1r, t1i) = load_tw4(simd, tw, j * fstride, fstride);
            let (t2r, t2i) = load_tw4(simd, tw, j * 2 * fstride, 2 * fstride);
            let (t3r, t3i) = load_tw4(simd, tw, j * 3 * fstride, 3 * fstride);
            let (t4r, t4i) = load_tw4(simd, tw, j * 4 * fstride, 4 * fstride);
            for g in 0..n {
                let b0 = g * step + j;
                let (b1, b2, b3, b4) = (b0 + m, b0 + 2 * m, b0 + 3 * m, b0 + 4 * m);
                let s0r = f32x4::from_slice(simd, &re[b0..b0 + 4]);
                let s0i = f32x4::from_slice(simd, &im[b0..b0 + 4]);
                let (s1r, s1i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b1..b1 + 4]),
                    f32x4::from_slice(simd, &im[b1..b1 + 4]),
                    t1r,
                    t1i,
                );
                let (s2r, s2i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b2..b2 + 4]),
                    f32x4::from_slice(simd, &im[b2..b2 + 4]),
                    t2r,
                    t2i,
                );
                let (s3r, s3i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b3..b3 + 4]),
                    f32x4::from_slice(simd, &im[b3..b3 + 4]),
                    t3r,
                    t3i,
                );
                let (s4r, s4i) = cpx_mul_v(
                    f32x4::from_slice(simd, &re[b4..b4 + 4]),
                    f32x4::from_slice(simd, &im[b4..b4 + 4]),
                    t4r,
                    t4i,
                );
                let (s7r, s7i) = (s1r + s4r, s1i + s4i);
                let (s10r, s10i) = (s1r - s4r, s1i - s4i);
                let (s8r, s8i) = (s2r + s3r, s2i + s3i);
                let (s9r, s9i) = (s2r - s3r, s2i - s3i);

                (s0r + (s7r + s8r)).store_slice(&mut re[b0..b0 + 4]);
                (s0i + (s7i + s8i)).store_slice(&mut im[b0..b0 + 4]);

                let s5r = s0r + s8r.mul_add(ybr, s7r * yar);
                let s5i = s0i + s8i.mul_add(ybr, s7i * yar);
                let s6r = s9i.mul_add(ybi, s10i * yai);
                let s6i = -s9r.mul_add(ybi, s10r * yai);
                (s5r - s6r).store_slice(&mut re[b1..b1 + 4]);
                (s5i - s6i).store_slice(&mut im[b1..b1 + 4]);
                (s5r + s6r).store_slice(&mut re[b4..b4 + 4]);
                (s5i + s6i).store_slice(&mut im[b4..b4 + 4]);

                let s11r = s0r + s8r.mul_add(yar, s7r * ybr);
                let s11i = s0i + s8i.mul_add(yar, s7i * ybr);
                let s12r = s10i.mul_add(-ybi, s9i * yai);
                let s12i = s9r.mul_add(-yai, s10r * ybi);
                (s11r + s12r).store_slice(&mut re[b2..b2 + 4]);
                (s11i + s12i).store_slice(&mut im[b2..b2 + 4]);
                (s11r - s12r).store_slice(&mut re[b3..b3 + 4]);
                (s11i - s12i).store_slice(&mut im[b3..b3 + 4]);
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[expect(
        clippy::too_many_arguments,
        reason = "SoA FFT butterfly takes explicit real/imag planes, strides, and twiddles"
    )]
    #[inline(always)]
    fn bfly5_v8(
        simd: Avx2,
        re: &mut [f32],
        im: &mut [f32],
        fstride: usize,
        tw: &[KissCpx],
        m: usize,
        n: usize,
        mm: usize,
    ) {
        let ya = tw[fstride * m];
        let yb = tw[2 * fstride * m];
        let (yar, yai) = (f32x8::splat(simd, ya.r), f32x8::splat(simd, ya.i));
        let (ybr, ybi) = (f32x8::splat(simd, yb.r), f32x8::splat(simd, yb.i));
        let step = if n > 1 { mm } else { 5 * m };
        for j in (0..m).step_by(8) {
            let (t1r, t1i) = load_tw8(simd, tw, j * fstride, fstride);
            let (t2r, t2i) = load_tw8(simd, tw, j * 2 * fstride, 2 * fstride);
            let (t3r, t3i) = load_tw8(simd, tw, j * 3 * fstride, 3 * fstride);
            let (t4r, t4i) = load_tw8(simd, tw, j * 4 * fstride, 4 * fstride);
            for g in 0..n {
                let b0 = g * step + j;
                let (b1, b2, b3, b4) = (b0 + m, b0 + 2 * m, b0 + 3 * m, b0 + 4 * m);
                let s0r = f32x8::from_slice(simd, &re[b0..b0 + 8]);
                let s0i = f32x8::from_slice(simd, &im[b0..b0 + 8]);
                let (s1r, s1i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b1..b1 + 8]),
                    f32x8::from_slice(simd, &im[b1..b1 + 8]),
                    t1r,
                    t1i,
                );
                let (s2r, s2i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b2..b2 + 8]),
                    f32x8::from_slice(simd, &im[b2..b2 + 8]),
                    t2r,
                    t2i,
                );
                let (s3r, s3i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b3..b3 + 8]),
                    f32x8::from_slice(simd, &im[b3..b3 + 8]),
                    t3r,
                    t3i,
                );
                let (s4r, s4i) = cpx_mul_v(
                    f32x8::from_slice(simd, &re[b4..b4 + 8]),
                    f32x8::from_slice(simd, &im[b4..b4 + 8]),
                    t4r,
                    t4i,
                );
                let (s7r, s7i) = (s1r + s4r, s1i + s4i);
                let (s10r, s10i) = (s1r - s4r, s1i - s4i);
                let (s8r, s8i) = (s2r + s3r, s2i + s3i);
                let (s9r, s9i) = (s2r - s3r, s2i - s3i);

                (s0r + (s7r + s8r)).store_slice(&mut re[b0..b0 + 8]);
                (s0i + (s7i + s8i)).store_slice(&mut im[b0..b0 + 8]);

                let s5r = s0r + s8r.mul_add(ybr, s7r * yar);
                let s5i = s0i + s8i.mul_add(ybr, s7i * yar);
                let s6r = s9i.mul_add(ybi, s10i * yai);
                let s6i = -s9r.mul_add(ybi, s10r * yai);
                (s5r - s6r).store_slice(&mut re[b1..b1 + 8]);
                (s5i - s6i).store_slice(&mut im[b1..b1 + 8]);
                (s5r + s6r).store_slice(&mut re[b4..b4 + 8]);
                (s5i + s6i).store_slice(&mut im[b4..b4 + 8]);

                let s11r = s0r + s8r.mul_add(yar, s7r * ybr);
                let s11i = s0i + s8i.mul_add(yar, s7i * ybr);
                let s12r = s10i.mul_add(-ybi, s9i * yai);
                let s12i = s9r.mul_add(-yai, s10r * ybi);
                (s11r + s12r).store_slice(&mut re[b2..b2 + 8]);
                (s11i + s12i).store_slice(&mut im[b2..b2 + 8]);
                (s11r - s12r).store_slice(&mut re[b3..b3 + 8]);
                (s11i - s12i).store_slice(&mut im[b3..b3 + 8]);
            }
        }
    }

    #[inline(always)]
    const fn plan_stages(st: &KissFftState) -> ([usize; MAXFACTORS + 1], usize) {
        let mut fstride = [0usize; MAXFACTORS + 1];
        fstride[0] = 1;
        let mut l = 0;
        loop {
            let p = st.factors[2 * l] as usize;
            let m = st.factors[2 * l + 1] as usize;
            fstride[l + 1] = fstride[l] * p;
            l += 1;
            if m == 1 {
                break;
            }
        }
        (fstride, l)
    }

    /// Checks whether all butterfly stages match the SIMD alignment contract.
    #[inline(always)]
    fn is_simd_compatible(st: &KissFftState, l: usize) -> bool {
        let mut m = st.factors[2 * l - 1] as usize;
        for i in (0..l).rev() {
            let p = st.factors[2 * i] as usize;
            let ok = match p {
                2 => m == 4,
                4 => m == 1 || m.is_multiple_of(4),
                3 | 5 => m.is_multiple_of(4),
                _ => false,
            };
            if !ok {
                return false;
            }
            m = if i > 0 {
                st.factors[2 * i - 1] as usize
            } else {
                1
            };
        }
        true
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[inline(always)]
    fn stages_avx2(simd: Avx2, st: &KissFftState, re: &mut [f32], im: &mut [f32]) -> bool {
        let (fstride, l) = plan_stages(st);
        if !is_simd_compatible(st, l) {
            return false;
        }
        let shift = if st.shift > 0 { st.shift as usize } else { 0 };
        let tw = &st.twiddles;
        let mut m = st.factors[2 * l - 1] as usize;
        for i in (0..l).rev() {
            let p = st.factors[2 * i] as usize;
            let fs_i = fstride[i];
            let fs_adj = fs_i << shift;
            let m2 = if i > 0 {
                st.factors[2 * i - 1] as usize
            } else {
                1
            };
            match p {
                2 => bfly2_m4_avx2(simd, re, im, fs_i),
                4 if m == 1 => bfly4_m1_avx2(simd, re, im, fs_i),
                4 if m.is_multiple_of(8) => bfly4_v8(simd, re, im, fs_adj, tw, m, fs_i, m2),
                4 => bfly4_v4(simd, re, im, fs_adj, tw, m, fs_i, m2),
                3 if m.is_multiple_of(8) => bfly3_v8(simd, re, im, fs_adj, tw, m, fs_i, m2),
                3 => bfly3_v4(simd, re, im, fs_adj, tw, m, fs_i, m2),
                5 if m.is_multiple_of(8) => bfly5_v8(simd, re, im, fs_adj, tw, m, fs_i, m2),
                5 => bfly5_v4(simd, re, im, fs_adj, tw, m, fs_i, m2),
                _ => return false,
            }
            m = m2;
        }
        true
    }

    #[inline(always)]
    fn stages_v4<S: Simd>(simd: S, st: &KissFftState, re: &mut [f32], im: &mut [f32]) -> bool {
        let (fstride, l) = plan_stages(st);
        if !is_simd_compatible(st, l) {
            return false;
        }
        let shift = if st.shift > 0 { st.shift as usize } else { 0 };
        let tw = &st.twiddles;
        let mut m = st.factors[2 * l - 1] as usize;
        for i in (0..l).rev() {
            let p = st.factors[2 * i] as usize;
            let fs_i = fstride[i];
            let fs_adj = fs_i << shift;
            let m2 = if i > 0 {
                st.factors[2 * i - 1] as usize
            } else {
                1
            };
            match p {
                2 => bfly2_m4_v4(simd, re, im, fs_i),
                4 if m == 1 => bfly4_m1_v4(simd, re, im, fs_i),
                4 => bfly4_v4(simd, re, im, fs_adj, tw, m, fs_i, m2),
                3 => bfly3_v4(simd, re, im, fs_adj, tw, m, fs_i, m2),
                5 => bfly5_v4(simd, re, im, fs_adj, tw, m, fs_i, m2),
                _ => return false,
            }
            m = m2;
        }
        true
    }

    fearless_simd::kernel!(
        fn run_soa_avx2(avx2: Avx2, st: &KissFftState, re: &mut [f32], im: &mut [f32]) -> bool {
            stages_avx2(avx2, st, re, im)
        }
    );

    fearless_simd::kernel!(
        fn run_soa_sse2(sse2: Sse2, st: &KissFftState, re: &mut [f32], im: &mut [f32]) -> bool {
            stages_v4(sse2, st, re, im)
        }
    );

    fearless_simd::kernel!(
        fn run_soa_neon(neon: Neon, st: &KissFftState, re: &mut [f32], im: &mut [f32]) -> bool {
            stages_v4(neon, st, re, im)
        }
    );

    fearless_simd::kernel!(
        fn run_soa_wasm(
            wasm: WasmSimd128,
            st: &KissFftState,
            re: &mut [f32],
            im: &mut [f32],
        ) -> bool {
            stages_v4(wasm, st, re, im)
        }
    );

    fearless_simd::kernel!(
        fn deinterleave_and_run_avx2(
            avx2: Avx2,
            st: &KissFftState,
            fout: &mut [KissCpx],
            re: &mut [f32],
            im: &mut [f32],
        ) -> bool {
            deinterleave_cpx4(avx2, fout, re, im);
            if !stages_avx2(avx2, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, false>(avx2, re, im, fout);
            true
        }
    );

    fearless_simd::kernel!(
        fn deinterleave_and_run_sse2(
            sse2: Sse2,
            st: &KissFftState,
            fout: &mut [KissCpx],
            re: &mut [f32],
            im: &mut [f32],
        ) -> bool {
            deinterleave_cpx4(sse2, fout, re, im);
            if !stages_v4(sse2, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, false>(sse2, re, im, fout);
            true
        }
    );

    fearless_simd::kernel!(
        fn deinterleave_and_run_neon(
            neon: Neon,
            st: &KissFftState,
            fout: &mut [KissCpx],
            re: &mut [f32],
            im: &mut [f32],
        ) -> bool {
            deinterleave_cpx4(neon, fout, re, im);
            if !stages_v4(neon, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, false>(neon, re, im, fout);
            true
        }
    );

    fearless_simd::kernel!(
        fn deinterleave_and_run_wasm(
            wasm: WasmSimd128,
            st: &KissFftState,
            fout: &mut [KissCpx],
            re: &mut [f32],
            im: &mut [f32],
        ) -> bool {
            deinterleave_cpx4(wasm, fout, re, im);
            if !stages_v4(wasm, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, false>(wasm, re, im, fout);
            true
        }
    );

    fearless_simd::kernel!(
        fn run_soa_and_interleave_avx2<const CONJ: bool>(
            avx2: Avx2,
            st: &KissFftState,
            re: &mut [f32],
            im: &mut [f32],
            fout: &mut [KissCpx],
        ) -> bool {
            if !stages_avx2(avx2, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, CONJ>(avx2, re, im, fout);
            true
        }
    );

    fearless_simd::kernel!(
        fn run_soa_and_interleave_sse2<const CONJ: bool>(
            sse2: Sse2,
            st: &KissFftState,
            re: &mut [f32],
            im: &mut [f32],
            fout: &mut [KissCpx],
        ) -> bool {
            if !stages_v4(sse2, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, CONJ>(sse2, re, im, fout);
            true
        }
    );

    fearless_simd::kernel!(
        fn run_soa_and_interleave_neon<const CONJ: bool>(
            neon: Neon,
            st: &KissFftState,
            re: &mut [f32],
            im: &mut [f32],
            fout: &mut [KissCpx],
        ) -> bool {
            if !stages_v4(neon, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, CONJ>(neon, re, im, fout);
            true
        }
    );

    fearless_simd::kernel!(
        fn run_soa_and_interleave_wasm<const CONJ: bool>(
            wasm: WasmSimd128,
            st: &KissFftState,
            re: &mut [f32],
            im: &mut [f32],
            fout: &mut [KissCpx],
        ) -> bool {
            if !stages_v4(wasm, st, re, im) {
                return false;
            }
            interleave_cpx4::<_, CONJ>(wasm, re, im, fout);
            true
        }
    );

    pub(super) fn run_soa(st: &KissFftState, re: &mut [f32], im: &mut [f32]) -> bool {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if let Some(avx2) = crate::arch::cpu_avx2() {
                return run_soa_avx2(avx2, st, re, im);
            }
            if let Some(sse2) = crate::arch::cpu_sse2() {
                return run_soa_sse2(sse2, st, re, im);
            }
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(neon) = crate::arch::cpu_neon() {
            return run_soa_neon(neon, st, re, im);
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if let Some(wasm) = crate::arch::cpu_simd128() {
            return run_soa_wasm(wasm, st, re, im);
        }
        false
    }

    pub(super) fn deinterleave_and_run(
        st: &KissFftState,
        fout: &mut [KissCpx],
        re: &mut [f32],
        im: &mut [f32],
    ) -> bool {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if let Some(avx2) = crate::arch::cpu_avx2() {
                return deinterleave_and_run_avx2(avx2, st, fout, re, im);
            }
            if let Some(sse2) = crate::arch::cpu_sse2() {
                return deinterleave_and_run_sse2(sse2, st, fout, re, im);
            }
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(neon) = crate::arch::cpu_neon() {
            return deinterleave_and_run_neon(neon, st, fout, re, im);
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if let Some(wasm) = crate::arch::cpu_simd128() {
            return deinterleave_and_run_wasm(wasm, st, fout, re, im);
        }
        false
    }

    pub(super) fn run_soa_and_interleave(
        st: &KissFftState,
        re: &mut [f32],
        im: &mut [f32],
        fout: &mut [KissCpx],
    ) -> bool {
        run_soa_and_interleave_impl::<false>(st, re, im, fout)
    }

    pub(super) fn run_soa_and_interleave_conj(
        st: &KissFftState,
        re: &mut [f32],
        im: &mut [f32],
        fout: &mut [KissCpx],
    ) -> bool {
        run_soa_and_interleave_impl::<true>(st, re, im, fout)
    }

    fn run_soa_and_interleave_impl<const CONJ: bool>(
        st: &KissFftState,
        re: &mut [f32],
        im: &mut [f32],
        fout: &mut [KissCpx],
    ) -> bool {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if let Some(avx2) = crate::arch::cpu_avx2() {
                return run_soa_and_interleave_avx2::<CONJ>(avx2, st, re, im, fout);
            }
            if let Some(sse2) = crate::arch::cpu_sse2() {
                return run_soa_and_interleave_sse2::<CONJ>(sse2, st, re, im, fout);
            }
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(neon) = crate::arch::cpu_neon() {
            return run_soa_and_interleave_neon::<CONJ>(neon, st, re, im, fout);
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        if let Some(wasm) = crate::arch::cpu_simd128() {
            return run_soa_and_interleave_wasm::<CONJ>(wasm, st, re, im, fout);
        }
        false
    }
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use core::f32::consts::PI;

    /// Verifies SIMD SoA FFT matches scalar stages bit-for-bit on AVX2/NEON.
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[test]
    fn avx2_stages_match_scalar() {
        let Some(_avx2) = crate::arch::cpu_avx2() else {
            return;
        };
        let mut seed = 3u32;
        for n in [60, 120, 240, 480] {
            let st = KissFftState::new(n).unwrap();
            let x: std::vec::Vec<KissCpx> = (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    KissCpx::new(
                        (seed >> 8) as f32 / 8e6 - 1.0,
                        (seed >> 4) as f32 / 1.3e8 - 1.0,
                    )
                })
                .collect();
            let (mut a, mut b) = (x.clone(), x);
            fft_stages(&st, &mut a);
            opus_fft_impl(&st, &mut b);
            let bits = |v: &[KissCpx]| {
                v.iter()
                    .map(|c| (c.r.to_bits(), c.i.to_bits()))
                    .collect::<std::vec::Vec<_>>()
            };
            assert_eq!(bits(&a), bits(&b), "n {n}");
        }
    }

    fn almost_equal(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() < tolerance
    }

    fn cpx_almost_equal(a: &KissCpx, b: &KissCpx, tolerance: f32) -> bool {
        almost_equal(a.r, b.r, tolerance) && almost_equal(a.i, b.i, tolerance)
    }

    #[test]
    fn test_kf_factor_60() {
        let st = KissFftState::new(60).unwrap();
        assert!(!st.factors.iter().all(|&f| f == 0));
        assert_eq!(st.bitrev.len(), 60);
    }

    #[test]
    fn test_kf_factor_240() {
        let st = KissFftState::new(240).unwrap();
        assert!(!st.factors.iter().all(|&f| f == 0));
        assert_eq!(st.bitrev.len(), 240);
    }

    #[test]
    fn test_bitrev_permutation() {
        for &nfft in &[60, 120, 240, 480] {
            let st = KissFftState::new(nfft).unwrap();
            let mut sorted: Vec<i16> = st.bitrev.as_slice().to_vec();
            sorted.sort();
            let expected: Vec<i16> = (0..nfft).map(|x| x as i16).collect();
            assert_eq!(
                sorted,
                expected,
                "bitrev for nfft={} should be a permutation of 0..{}",
                nfft,
                nfft - 1
            );
        }
    }

    #[test]
    fn test_sub_fft() {
        let nfft = 480;
        let base = KissFftState::new(nfft).unwrap();

        for &n in &[60, 120, 240] {
            let sub = KissFftState::new_sub(&base, n).unwrap();
            assert_eq!(sub.nfft(), n);
            assert_eq!(sub.twiddles.len(), nfft);
        }
    }

    #[test]
    fn test_fft_roundtrip_60() {
        let nfft = 60;
        let st = KissFftState::new(nfft).unwrap();

        let mut fin = vec![KissCpx::default(); nfft];
        let mut fout = vec![KissCpx::default(); nfft];
        let mut finv = vec![KissCpx::default(); nfft];

        fin[0] = KissCpx::new(1.0, 0.0);

        opus_fft(&st, &fin, &mut fout);
        opus_ifft(&st, &fout, &mut finv);

        for (i, val) in finv.iter().enumerate().take(nfft) {
            let expected = if i == 0 { 1.0 } else { 0.0 };
            assert!(
                cpx_almost_equal(val, &KissCpx::new(expected, 0.0), 1e-5),
                "Roundtrip failed at index {}: got ({}, {}), expected ({}, 0)",
                i,
                val.r,
                val.i,
                expected
            );
        }
    }

    #[test]
    fn test_fft_roundtrip_120() {
        let nfft = 120;
        let st = KissFftState::new(nfft).unwrap();

        let mut fin = vec![KissCpx::default(); nfft];
        let mut fout = vec![KissCpx::default(); nfft];
        let mut finv = vec![KissCpx::default(); nfft];

        for (i, slot) in fin.iter_mut().enumerate().take(nfft) {
            *slot = KissCpx::new((2.0 * PI * 3.0 * i as f32 / nfft as f32).sin(), 0.0);
        }

        opus_fft(&st, &fin, &mut fout);
        opus_ifft(&st, &fout, &mut finv);

        for i in 0..nfft {
            assert!(
                cpx_almost_equal(&finv[i], &fin[i], 1e-4),
                "Roundtrip failed at index {}: got ({}, {}), expected ({}, {})",
                i,
                finv[i].r,
                finv[i].i,
                fin[i].r,
                fin[i].i
            );
        }
    }

    #[test]
    fn test_fft_roundtrip_480() {
        let nfft = 480;
        let st = KissFftState::new(nfft).unwrap();

        let mut fin = vec![KissCpx::default(); nfft];
        let mut fout = vec![KissCpx::default(); nfft];
        let mut finv = vec![KissCpx::default(); nfft];

        for (i, slot) in fin.iter_mut().enumerate().take(nfft) {
            *slot = KissCpx::new(
                (2.0 * PI * 7.0 * i as f32 / nfft as f32).sin(),
                (2.0 * PI * 11.0 * i as f32 / nfft as f32).cos(),
            );
        }

        opus_fft(&st, &fin, &mut fout);
        opus_ifft(&st, &fout, &mut finv);

        for i in 0..nfft {
            assert!(
                cpx_almost_equal(&finv[i], &fin[i], 1e-4),
                "Roundtrip failed at index {}: got ({}, {}), expected ({}, {})",
                i,
                finv[i].r,
                finv[i].i,
                fin[i].r,
                fin[i].i
            );
        }
    }

    #[test]
    fn test_fft_dc_component() {
        let nfft = 120;
        let st = KissFftState::new(nfft).unwrap();

        let mut fin = vec![KissCpx::default(); nfft];
        let mut fout = vec![KissCpx::default(); nfft];

        fin[..nfft].fill(KissCpx::new(1.0, 0.0));

        opus_fft(&st, &fin, &mut fout);

        assert!(almost_equal(fout[0].r, 1.0, 1e-5));
        assert!(almost_equal(fout[0].i, 0.0, 1e-5));

        for (i, val) in fout.iter().enumerate().take(nfft).skip(1) {
            assert!(
                cpx_almost_equal(val, &KissCpx::new(0.0, 0.0), 1e-5),
                "Non-DC component at index {} is ({}, {}), expected (0, 0)",
                i,
                val.r,
                val.i
            );
        }
    }

    #[test]
    fn test_fft_performance() {
        use std::time::Instant;

        let nfft = 480;
        let st = KissFftState::new(nfft).unwrap();

        let mut fin = vec![KissCpx::default(); nfft];
        let mut fout = vec![KissCpx::default(); nfft];
        let mut finv = vec![KissCpx::default(); nfft];

        for (i, slot) in fin.iter_mut().enumerate().take(nfft) {
            *slot = KissCpx::new(
                (2.0 * PI * 7.0 * i as f32 / nfft as f32).sin(),
                (2.0 * PI * 11.0 * i as f32 / nfft as f32).cos(),
            );
        }

        for _ in 0..100 {
            opus_fft(&st, &fin, &mut fout);
            opus_ifft(&st, &fout, &mut finv);
        }

        let iterations = 10000;
        let start = Instant::now();

        for _ in 0..iterations {
            opus_fft(&st, &fin, &mut fout);
            opus_ifft(&st, &fout, &mut finv);
        }

        let elapsed = start.elapsed();
        let ns_per_iter = elapsed.as_nanos() as f64 / (iterations as f64 * 2.0);

        println!("\nFFT/IFFT performance (nfft={nfft}):");
        println!("  Total time for {iterations} FFT+IFFT pairs: {elapsed:?}");
        println!("  Time per FFT or IFFT: {ns_per_iter:.2} ns");
        println!(
            "  Throughput: {:.2} M points/sec",
            (nfft as f64) / ns_per_iter * 1000.0
        );
    }
}
