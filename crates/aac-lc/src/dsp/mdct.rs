//! SIMD-accelerated Inverse Modified Discrete Cosine Transform (IMDCT).

use std::sync::LazyLock;

use fearless_simd::prelude::*;

use crate::dsp::fft::{Fft, MAX_SIZE};

struct ImdctTwiddles {
    re: Box<[f32]>,
    im: Box<[f32]>,
}

impl ImdctTwiddles {
    fn build(n: usize, scale: f64) -> Self {
        let n2 = n / 2;
        let mut re = Vec::with_capacity(n2);
        let mut im = Vec::with_capacity(n2);

        let alpha = 0.125
            + if scale.is_sign_positive() {
                0.0
            } else {
                n2 as f64
            };
        let pi_n = std::f64::consts::PI / n as f64;
        let sqrt_scale = scale.abs().sqrt();

        for k in 0..n2 {
            let theta = pi_n * (alpha + k as f64);
            re.push((sqrt_scale * theta.cos()) as f32);
            im.push((sqrt_scale * theta.sin()) as f32);
        }

        Self {
            re: re.into_boxed_slice(),
            im: im.into_boxed_slice(),
        }
    }
}

static AAC_LONG_TWIDDLES: LazyLock<ImdctTwiddles> =
    LazyLock::new(|| ImdctTwiddles::build(1024, 1.0 / 2048.0));
static AAC_SHORT_TWIDDLES: LazyLock<ImdctTwiddles> =
    LazyLock::new(|| ImdctTwiddles::build(128, 1.0 / 256.0));

enum TwiddleStorage {
    Static(&'static ImdctTwiddles),
    Owned(ImdctTwiddles),
}

impl TwiddleStorage {
    #[inline(always)]
    const fn as_ref(&self) -> &ImdctTwiddles {
        match self {
            Self::Static(tw) => tw,
            Self::Owned(tw) => tw,
        }
    }
}

/// Inverse Modified Discrete Cosine Transform backed by a SoA Stockham SIMD FFT.
pub struct Imdct {
    fft: Fft,
    twiddle: TwiddleStorage,
    buf_a_re: Box<[f32]>,
    buf_a_im: Box<[f32]>,
    buf_b_re: Box<[f32]>,
    buf_b_im: Box<[f32]>,
}

impl Imdct {
    /// Instantiates an N-point IMDCT with `scale`.
    pub fn new_scaled(n: usize, scale: f64) -> Self {
        assert!(n.is_power_of_two(), "imdct size {n} must be a power of two");
        assert!(n >= 4, "imdct size {n} must be at least 4");
        assert!(
            n <= 2 * MAX_SIZE,
            "imdct size {n} exceeds maximum {}",
            2 * MAX_SIZE
        );

        let n2 = n / 2;
        let twiddle = if n == 1024 && (scale - 1.0 / 2048.0).abs() == 0.0 {
            TwiddleStorage::Static(&AAC_LONG_TWIDDLES)
        } else if n == 128 && (scale - 1.0 / 256.0).abs() == 0.0 {
            TwiddleStorage::Static(&AAC_SHORT_TWIDDLES)
        } else {
            TwiddleStorage::Owned(ImdctTwiddles::build(n, scale))
        };

        Self {
            fft: Fft::new(n2),
            twiddle,
            buf_a_re: vec![0.0_f32; n2].into_boxed_slice(),
            buf_a_im: vec![0.0_f32; n2].into_boxed_slice(),
            buf_b_re: vec![0.0_f32; n2].into_boxed_slice(),
            buf_b_im: vec![0.0_f32; n2].into_boxed_slice(),
        }
    }

    #[cfg(test)]
    pub fn imdct_with_level(&mut self, level: fearless_simd::Level, spec: &[f32], out: &mut [f32]) {
        fearless_simd::dispatch!(level, simd => self.imdct_with_simd(simd, spec, out));
    }

    #[inline(always)]
    fn run_pre_and_fft<S: Simd>(&mut self, simd: S, spec: &[f32]) -> bool {
        let n2 = self.fft.size();
        let n = n2 << 1;
        assert_eq!(spec.len(), n, "imdct spec length must equal {n}");

        let tw = self.twiddle.as_ref();
        pre_twiddle(
            simd,
            spec,
            &tw.re,
            &tw.im,
            &mut self.buf_a_re,
            &mut self.buf_a_im,
        );

        self.fft.fft_soa(
            simd,
            &mut self.buf_a_re,
            &mut self.buf_a_im,
            &mut self.buf_b_re,
            &mut self.buf_b_im,
        )
    }

    /// Runs the N-point IMDCT inside an already-dispatched SIMD context.
    #[inline(always)]
    pub fn imdct_with_simd<S: Simd>(&mut self, simd: S, spec: &[f32], out: &mut [f32]) {
        let n = self.fft.size() << 1;
        assert_eq!(out.len(), 2 * n, "imdct out length must equal {}", 2 * n);

        let in_b = self.run_pre_and_fft(simd, spec);
        let tw = self.twiddle.as_ref();
        let (fft_re, fft_im) = if in_b {
            (&self.buf_b_re[..], &self.buf_b_im[..])
        } else {
            (&self.buf_a_re[..], &self.buf_a_im[..])
        };

        post_twiddle(simd, fft_re, fft_im, &tw.re, &tw.im, out);
    }

    /// Runs the N-point IMDCT fused with windowing, overlap-add into `dst`, and delay update.
    ///
    /// Eliminates the 2N-sample intermediate buffer for `ONLY_LONG_SEQUENCE`.
    #[inline(always)]
    pub fn imdct_only_long_fused<S: Simd>(
        &mut self,
        simd: S,
        spec: &[f32; 1024],
        prev_win: &[f32; 1024],
        win_rev: &[f32; 1024],
        delay: &mut [f32; 1024],
        dst: &mut [f32],
    ) {
        debug_assert_eq!(self.fft.size(), 512);
        debug_assert_eq!(dst.len(), 1024);

        let in_b = self.run_pre_and_fft(simd, spec);
        let tw = self.twiddle.as_ref();
        let (fft_re, fft_im) = if in_b {
            (&self.buf_b_re[..], &self.buf_b_im[..])
        } else {
            (&self.buf_a_re[..], &self.buf_a_im[..])
        };

        post_twiddle_only_long_fused(
            simd, fft_re, fft_im, &tw.re, &tw.im, prev_win, win_rev, delay, dst,
        );
    }

    /// Runs a 128-point short IMDCT fused with short windowing into `first_half` and `second_half`.
    ///
    /// When `accumulate_first` is true, adds the first half into `first_half`; otherwise overwrites it.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "fused IMDCT kernel takes explicit spectrum, window, overlap, and scratch buffers"
    )]
    pub fn imdct_short_fused<S: Simd>(
        &mut self,
        simd: S,
        spec: &[f32; 128],
        win_first: &[f32; 128],
        win_second_rev: &[f32; 128],
        first_half: &mut [f32],
        second_half: &mut [f32],
        accumulate_first: bool,
    ) {
        debug_assert_eq!(self.fft.size(), 64);
        debug_assert_eq!(first_half.len(), 128);
        debug_assert_eq!(second_half.len(), 128);

        let in_b = self.run_pre_and_fft(simd, spec);
        let tw = self.twiddle.as_ref();
        let (fft_re, fft_im) = if in_b {
            (&self.buf_b_re[..], &self.buf_b_im[..])
        } else {
            (&self.buf_a_re[..], &self.buf_a_im[..])
        };

        post_twiddle_short_fused(
            simd,
            fft_re,
            fft_im,
            &tw.re,
            &tw.im,
            win_first,
            win_second_rev,
            first_half,
            second_half,
            accumulate_first,
        );
    }
}

#[inline(always)]
fn pre_twiddle<S: Simd>(
    simd: S,
    spec: &[f32],
    tw_re: &[f32],
    tw_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
) {
    let n = spec.len();
    let n2 = n >> 1;
    let n4 = n >> 2;
    let w = S::f32s::LEN;

    if n4 < w {
        for i in 0..n2 {
            let even = spec[2 * i];
            let odd = -spec[n - 1 - 2 * i];
            let wr = tw_re[i];
            let wi = tw_im[i];
            dst_re[i] = even.mul_add(-wr, odd * wi);
            dst_im[i] = even.mul_add(wi, odd * wr);
        }
        return;
    }

    let mut base = 0usize;
    while base < n4 {
        let bn = base.wrapping_add(w);
        let hi_base = n2.wrapping_sub(bn);
        let hi_end = hi_base.wrapping_add(w);
        let lo_spec = base << 1;
        let hi_spec = hi_base << 1;

        let v0 = S::f32s::from_slice(simd, &spec[lo_spec..lo_spec.wrapping_add(w)]);
        let v1 = S::f32s::from_slice(
            simd,
            &spec[lo_spec.wrapping_add(w)..lo_spec.wrapping_add(w << 1)],
        );
        let (lo_even, lo_odd_raw) = v0.deinterleave(v1);

        let r0 = S::f32s::from_slice(simd, &spec[hi_spec..hi_spec.wrapping_add(w)]);
        let r1 = S::f32s::from_slice(
            simd,
            &spec[hi_spec.wrapping_add(w)..hi_spec.wrapping_add(w << 1)],
        );
        let (hi_even, hi_odd_raw) = r0.deinterleave(r1);

        let lo_odd = -hi_odd_raw.reverse();
        let hi_odd = -lo_odd_raw.reverse();

        let wl_r = S::f32s::from_slice(simd, &tw_re[base..bn]);
        let wl_i = S::f32s::from_slice(simd, &tw_im[base..bn]);
        lo_odd
            .mul_sub(wl_i, lo_even * wl_r)
            .store_slice(&mut dst_re[base..bn]);
        lo_even
            .mul_add(wl_i, lo_odd * wl_r)
            .store_slice(&mut dst_im[base..bn]);

        let wh_r = S::f32s::from_slice(simd, &tw_re[hi_base..hi_end]);
        let wh_i = S::f32s::from_slice(simd, &tw_im[hi_base..hi_end]);
        hi_odd
            .mul_sub(wh_i, hi_even * wh_r)
            .store_slice(&mut dst_re[hi_base..hi_end]);
        hi_even
            .mul_add(wh_i, hi_odd * wh_r)
            .store_slice(&mut dst_im[hi_base..hi_end]);

        base = bn;
    }
}

#[inline(always)]
fn post_twiddle_block<S: Simd>(
    simd: S,
    fft_re: &[f32],
    fft_im: &[f32],
    tw_re: &[f32],
    tw_im: &[f32],
    base: usize,
    n2: usize,
) -> (S::f32s, S::f32s, S::f32s, S::f32s) {
    let w = S::f32s::LEN;
    let bn = base.wrapping_add(w);
    let j = n2.wrapping_sub(bn);
    let jn = j.wrapping_add(w);

    let xr_a = S::f32s::from_slice(simd, &fft_re[base..bn]);
    let xi_a = S::f32s::from_slice(simd, &fft_im[base..bn]);
    let wr_a = S::f32s::from_slice(simd, &tw_re[base..bn]);
    let wi_a = S::f32s::from_slice(simd, &tw_im[base..bn]);
    let a_re = wr_a.mul_add(xr_a, wi_a * xi_a);
    let a_im = wi_a.mul_sub(xr_a, wr_a * xi_a);

    let xr_b = S::f32s::from_slice(simd, &fft_re[j..jn]);
    let xi_b = S::f32s::from_slice(simd, &fft_im[j..jn]);
    let wr_b = S::f32s::from_slice(simd, &tw_re[j..jn]);
    let wi_b = S::f32s::from_slice(simd, &tw_im[j..jn]);
    let b_re_rev = wr_b.mul_add(xr_b, wi_b * xi_b).reverse();
    let b_im_rev = wi_b.mul_sub(xr_b, wr_b * xi_b).reverse();

    let (v1_lo, v1_hi) = a_im.interleave(b_re_rev);
    let (v3_lo, v3_hi) = a_re.interleave(b_im_rev);
    (v1_lo, v1_hi, v3_lo, v3_hi)
}

#[inline(always)]
fn post_twiddle<S: Simd>(
    simd: S,
    fft_re: &[f32],
    fft_im: &[f32],
    tw_re: &[f32],
    tw_im: &[f32],
    out: &mut [f32],
) {
    let n2 = fft_re.len();
    let n4 = n2 >> 1;
    let w = S::f32s::LEN;

    let (vec0, rest) = out.split_at_mut(n2);
    let (vec1, rest) = rest.split_at_mut(n2);
    let (vec2, vec3) = rest.split_at_mut(n2);

    if n4 < w {
        post_twiddle_scalar(fft_re, fft_im, tw_re, tw_im, vec0, vec1, vec2, vec3);
        return;
    }

    let mut base = 0usize;
    while base < n4 {
        let (v1_lo, v1_hi, v3_lo, v3_hi) =
            post_twiddle_block(simd, fft_re, fft_im, tw_re, tw_im, base, n2);

        let fwd = base << 1;
        let fwd_m = fwd.wrapping_add(w);
        let fwd_e = fwd_m.wrapping_add(w);
        let rev = n2.wrapping_sub(fwd_e);
        let rev_m = rev.wrapping_add(w);
        let rev_e = rev_m.wrapping_add(w);

        v1_lo.store_slice(&mut vec1[fwd..fwd_m]);
        v1_hi.store_slice(&mut vec1[fwd_m..fwd_e]);
        (-v1_hi.reverse()).store_slice(&mut vec0[rev..rev_m]);
        (-v1_lo.reverse()).store_slice(&mut vec0[rev_m..rev_e]);

        v3_lo.store_slice(&mut vec3[fwd..fwd_m]);
        v3_hi.store_slice(&mut vec3[fwd_m..fwd_e]);
        v3_hi.reverse().store_slice(&mut vec2[rev..rev_m]);
        v3_lo.reverse().store_slice(&mut vec2[rev_m..rev_e]);

        base = base.wrapping_add(w);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "fused IMDCT kernel takes explicit spectrum, window, overlap, and scratch buffers"
)]
fn post_twiddle_scalar(
    fft_re: &[f32],
    fft_im: &[f32],
    tw_re: &[f32],
    tw_im: &[f32],
    vec0: &mut [f32],
    vec1: &mut [f32],
    vec2: &mut [f32],
    vec3: &mut [f32],
) {
    let n2 = fft_re.len();
    let n4 = n2 >> 1;
    for i in 0..n4 {
        let (xr, xi, wr, wi) = (fft_re[i], fft_im[i], tw_re[i], tw_im[i]);
        let val_re = wr.mul_add(xr, wi * xi);
        let val_im = wi.mul_add(xr, -(wr * xi));
        let fi = 2 * i;
        let ri = n2 - 1 - 2 * i;
        vec0[ri] = -val_im;
        vec1[fi] = val_im;
        vec2[ri] = val_re;
        vec3[fi] = val_re;
    }
    for i in 0..n4 {
        let j = n4 + i;
        let (xr, xi, wr, wi) = (fft_re[j], fft_im[j], tw_re[j], tw_im[j]);
        let val_re = wr.mul_add(xr, wi * xi);
        let val_im = wi.mul_add(xr, -(wr * xi));
        let fi = 2 * i;
        let ri = n2 - 1 - 2 * i;
        vec0[fi] = -val_re;
        vec1[ri] = val_re;
        vec2[fi] = val_im;
        vec3[ri] = val_im;
    }
}

#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "fused IMDCT kernel takes explicit spectrum, window, overlap, and scratch buffers"
)]
fn post_twiddle_only_long_fused<S: Simd>(
    simd: S,
    fft_re: &[f32],
    fft_im: &[f32],
    tw_re: &[f32],
    tw_im: &[f32],
    prev_win: &[f32; 1024],
    win_rev: &[f32; 1024],
    delay: &mut [f32; 1024],
    dst: &mut [f32],
) {
    const N2: usize = 512;
    const N4: usize = 256;
    let w = S::f32s::LEN;

    let (dst0, dst1) = dst.split_at_mut(N2);
    let (del0, del1) = delay.split_at_mut(N2);
    let (pw0, pw1) = prev_win.split_at(N2);
    let (lw0, lw1) = win_rev.split_at(N2);

    let mut base = 0usize;
    while base < N4 {
        let (v1_lo, v1_hi, v3_lo, v3_hi) =
            post_twiddle_block(simd, fft_re, fft_im, tw_re, tw_im, base, N2);

        let fwd = base << 1;
        let fwd_m = fwd.wrapping_add(w);
        let fwd_e = fwd_m.wrapping_add(w);
        let rev = N2.wrapping_sub(fwd_e);
        let rev_m = rev.wrapping_add(w);
        let rev_e = rev_m.wrapping_add(w);

        v1_lo
            .mul_add(
                S::f32s::from_slice(simd, &pw1[fwd..fwd_m]),
                S::f32s::from_slice(simd, &del1[fwd..fwd_m]),
            )
            .store_slice(&mut dst1[fwd..fwd_m]);
        v1_hi
            .mul_add(
                S::f32s::from_slice(simd, &pw1[fwd_m..fwd_e]),
                S::f32s::from_slice(simd, &del1[fwd_m..fwd_e]),
            )
            .store_slice(&mut dst1[fwd_m..fwd_e]);
        (-v1_hi.reverse())
            .mul_add(
                S::f32s::from_slice(simd, &pw0[rev..rev_m]),
                S::f32s::from_slice(simd, &del0[rev..rev_m]),
            )
            .store_slice(&mut dst0[rev..rev_m]);
        (-v1_lo.reverse())
            .mul_add(
                S::f32s::from_slice(simd, &pw0[rev_m..rev_e]),
                S::f32s::from_slice(simd, &del0[rev_m..rev_e]),
            )
            .store_slice(&mut dst0[rev_m..rev_e]);

        (v3_lo * S::f32s::from_slice(simd, &lw1[fwd..fwd_m])).store_slice(&mut del1[fwd..fwd_m]);
        (v3_hi * S::f32s::from_slice(simd, &lw1[fwd_m..fwd_e]))
            .store_slice(&mut del1[fwd_m..fwd_e]);
        (v3_hi.reverse() * S::f32s::from_slice(simd, &lw0[rev..rev_m]))
            .store_slice(&mut del0[rev..rev_m]);
        (v3_lo.reverse() * S::f32s::from_slice(simd, &lw0[rev_m..rev_e]))
            .store_slice(&mut del0[rev_m..rev_e]);

        base = base.wrapping_add(w);
    }
}

#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "fused IMDCT kernel takes explicit spectrum, window, overlap, and scratch buffers"
)]
fn post_twiddle_short_fused<S: Simd>(
    simd: S,
    fft_re: &[f32],
    fft_im: &[f32],
    tw_re: &[f32],
    tw_im: &[f32],
    win_first: &[f32; 128],
    win_second_rev: &[f32; 128],
    first_half: &mut [f32],
    second_half: &mut [f32],
    accumulate_first: bool,
) {
    const N2: usize = 64;
    const N4: usize = 32;
    let w = S::f32s::LEN;

    let (f0, f1) = first_half.split_at_mut(N2);
    let (s0, s1) = second_half.split_at_mut(N2);
    let (wf0, wf1) = win_first.split_at(N2);
    let (ws0, ws1) = win_second_rev.split_at(N2);

    let mut base = 0usize;
    while base < N4 {
        let (v1_lo, v1_hi, v3_lo, v3_hi) =
            post_twiddle_block(simd, fft_re, fft_im, tw_re, tw_im, base, N2);

        let fwd = base << 1;
        let fwd_m = fwd.wrapping_add(w);
        let fwd_e = fwd_m.wrapping_add(w);
        let rev = N2.wrapping_sub(fwd_e);
        let rev_m = rev.wrapping_add(w);
        let rev_e = rev_m.wrapping_add(w);

        let v0_lo = -v1_hi.reverse();
        let v0_hi = -v1_lo.reverse();
        let wf1_lo = S::f32s::from_slice(simd, &wf1[fwd..fwd_m]);
        let wf1_hi = S::f32s::from_slice(simd, &wf1[fwd_m..fwd_e]);
        let wf0_lo = S::f32s::from_slice(simd, &wf0[rev..rev_m]);
        let wf0_hi = S::f32s::from_slice(simd, &wf0[rev_m..rev_e]);

        if accumulate_first {
            v1_lo
                .mul_add(wf1_lo, S::f32s::from_slice(simd, &f1[fwd..fwd_m]))
                .store_slice(&mut f1[fwd..fwd_m]);
            v1_hi
                .mul_add(wf1_hi, S::f32s::from_slice(simd, &f1[fwd_m..fwd_e]))
                .store_slice(&mut f1[fwd_m..fwd_e]);
            v0_lo
                .mul_add(wf0_lo, S::f32s::from_slice(simd, &f0[rev..rev_m]))
                .store_slice(&mut f0[rev..rev_m]);
            v0_hi
                .mul_add(wf0_hi, S::f32s::from_slice(simd, &f0[rev_m..rev_e]))
                .store_slice(&mut f0[rev_m..rev_e]);
        } else {
            (v1_lo * wf1_lo).store_slice(&mut f1[fwd..fwd_m]);
            (v1_hi * wf1_hi).store_slice(&mut f1[fwd_m..fwd_e]);
            (v0_lo * wf0_lo).store_slice(&mut f0[rev..rev_m]);
            (v0_hi * wf0_hi).store_slice(&mut f0[rev_m..rev_e]);
        }

        (v3_lo * S::f32s::from_slice(simd, &ws1[fwd..fwd_m])).store_slice(&mut s1[fwd..fwd_m]);
        (v3_hi * S::f32s::from_slice(simd, &ws1[fwd_m..fwd_e])).store_slice(&mut s1[fwd_m..fwd_e]);
        (v3_hi.reverse() * S::f32s::from_slice(simd, &ws0[rev..rev_m]))
            .store_slice(&mut s0[rev..rev_m]);
        (v3_lo.reverse() * S::f32s::from_slice(simd, &ws0[rev_m..rev_e]))
            .store_slice(&mut s0[rev_m..rev_e]);

        base = base.wrapping_add(w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simd::test_levels;
    use std::f64;

    fn imdct_analytical(x: &[f32], y: &mut [f32], scale: f64) {
        assert_eq!(y.len(), 2 * x.len());
        let n_in = x.len();
        let n_out = n_in << 1;
        let pi_2n = f64::consts::PI / (2 * n_out) as f64;

        for (i, item) in y.iter_mut().enumerate().take(n_out) {
            let accum: f64 = x
                .iter()
                .copied()
                .map(f64::from)
                .enumerate()
                .take(n_in)
                .map(|(j, jtem)| jtem * (pi_2n * ((2 * i + 1 + n_in) * (2 * j + 1)) as f64).cos())
                .sum();
            *item = (scale * accum) as f32;
        }
    }

    #[test]
    fn verify_imdct() {
        #[rustfmt::skip]
        const TEST_VECTOR: [f32; 32] = [
             1.0,  2.0,  3.0,  4.0,  5.0,  6.0,  7.0,  8.0,
             9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0,
            17.0, 18.0, 19.0, 20.0, 21.0, 22.0, 23.0, 24.0,
            25.0, 26.0, 27.0, 28.0, 29.0, 30.0, 31.0, 32.0,
        ];

        let mut expected = [0f32; 64];
        let scale = (2.0f64 / 64.0).sqrt();
        imdct_analytical(&TEST_VECTOR, &mut expected, scale);

        for (lvl_name, level) in test_levels() {
            let mut actual = [0f32; 64];
            let mut mdct = Imdct::new_scaled(32, scale);
            mdct.imdct_with_level(level, &TEST_VECTOR, &mut actual);
            for i in 0..64 {
                let delta = (f64::from(actual[i]) - f64::from(expected[i])).abs();
                assert!(
                    delta < 1e-5,
                    "imdct32 level={lvl_name} idx={i}: delta={delta:.3e}"
                );
            }
        }
    }

    #[test]
    fn verify_imdct_aac_sizes_across_simd_levels() {
        for (n, scale) in [(128usize, 1.0 / 256.0), (1024usize, 1.0 / 2048.0)] {
            let input: Vec<f32> = (0..n)
                .map(|i| 0.5f32.mul_add(((i as f32) * 0.73).cos(), ((i as f32) * 0.19).sin()))
                .collect();
            let mut expected = vec![0.0_f32; 2 * n];
            imdct_analytical(&input, &mut expected, scale);

            let mut fallback_out = vec![0.0_f32; 2 * n];
            let mut fb_mdct = Imdct::new_scaled(n, scale);
            fb_mdct.imdct_with_level(fearless_simd::Level::fallback(), &input, &mut fallback_out);

            for (lvl_name, level) in test_levels() {
                let mut actual = vec![0.0_f32; 2 * n];
                let mut mdct = Imdct::new_scaled(n, scale);
                mdct.imdct_with_level(level, &input, &mut actual);

                let max_vs_ref = actual
                    .iter()
                    .zip(expected.iter())
                    .map(|(&a, &e)| (f64::from(a) - f64::from(e)).abs())
                    .fold(0.0_f64, f64::max);
                let max_vs_fb = actual
                    .iter()
                    .zip(fallback_out.iter())
                    .map(|(&a, &f)| (f64::from(a) - f64::from(f)).abs())
                    .fold(0.0_f64, f64::max);

                assert!(
                    max_vs_ref < 1e-5,
                    "imdct n={n} level={lvl_name}: max_vs_ref={max_vs_ref:.3e}"
                );
                assert!(
                    max_vs_fb < 1e-6,
                    "imdct n={n} level={lvl_name}: max_vs_fb={max_vs_fb:.3e}"
                );
            }
        }
    }
}
