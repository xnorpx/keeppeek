//! Stockham auto-sort SoA SIMD complex FFT for power-of-two lengths.

use std::f32::consts::FRAC_1_SQRT_2;
use std::sync::LazyLock;

use fearless_simd::{f32x4, f32x8, prelude::*};

pub const MAX_SIZE: usize = 1 << 16;

/// Precomputed SoA twiddle tables for one Stockham radix-4 stage (`s >= 4`).
struct Radix4StageTwiddles {
    s: usize,
    w1_re: Box<[f32]>,
    w1_im: Box<[f32]>,
    w2_re: Box<[f32]>,
    w2_im: Box<[f32]>,
    w3_re: Box<[f32]>,
    w3_im: Box<[f32]>,
}

impl Radix4StageTwiddles {
    fn build(s: usize) -> Self {
        let mut w1_re = Vec::with_capacity(s);
        let mut w1_im = Vec::with_capacity(s);
        let mut w2_re = Vec::with_capacity(s);
        let mut w2_im = Vec::with_capacity(s);
        let mut w3_re = Vec::with_capacity(s);
        let mut w3_im = Vec::with_capacity(s);

        let base = -std::f64::consts::FRAC_PI_2 / s as f64;
        for k in 0..s {
            let a1 = base * k as f64;
            let a2 = 2.0 * a1;
            let a3 = 3.0 * a1;
            w1_re.push(a1.cos() as f32);
            w1_im.push(a1.sin() as f32);
            w2_re.push(a2.cos() as f32);
            w2_im.push(a2.sin() as f32);
            w3_re.push(a3.cos() as f32);
            w3_im.push(a3.sin() as f32);
        }

        Self {
            s,
            w1_re: w1_re.into_boxed_slice(),
            w1_im: w1_im.into_boxed_slice(),
            w2_re: w2_re.into_boxed_slice(),
            w2_im: w2_im.into_boxed_slice(),
            w3_re: w3_re.into_boxed_slice(),
            w3_im: w3_im.into_boxed_slice(),
        }
    }
}

struct FftPlan {
    size: usize,
    leading_radix2: bool,
    stages: Box<[Radix4StageTwiddles]>,
}

impl FftPlan {
    fn build(n: usize) -> Self {
        assert!(n.is_power_of_two(), "fft size {n} must be a power of two");
        assert!(n <= MAX_SIZE, "fft size {n} exceeds MAX_SIZE {MAX_SIZE}");

        let log2_n = n.trailing_zeros();
        let leading_radix2 = (log2_n & 1) != 0;
        let mut stages = Vec::new();
        let mut s = if leading_radix2 { 2 } else { 1 };
        while s < n {
            if s >= 4 {
                stages.push(Radix4StageTwiddles::build(s));
            }
            s <<= 2;
        }
        Self {
            size: n,
            leading_radix2,
            stages: stages.into_boxed_slice(),
        }
    }
}

static PLAN_64: LazyLock<FftPlan> = LazyLock::new(|| FftPlan::build(64));
static PLAN_512: LazyLock<FftPlan> = LazyLock::new(|| FftPlan::build(512));

enum PlanStorage {
    Static(&'static FftPlan),
    Owned(Box<FftPlan>),
}

impl PlanStorage {
    #[inline(always)]
    fn as_ref(&self) -> &FftPlan {
        match self {
            Self::Static(plan) => plan,
            Self::Owned(plan) => plan,
        }
    }
}

/// Complex forward FFT over SoA real and imaginary slices.
pub struct Fft {
    plan: PlanStorage,
}

impl Fft {
    pub fn new(n: usize) -> Self {
        let plan = match n {
            64 => PlanStorage::Static(&PLAN_64),
            512 => PlanStorage::Static(&PLAN_512),
            _ => PlanStorage::Owned(Box::new(FftPlan::build(n))),
        };
        Self { plan }
    }

    #[inline(always)]
    pub fn size(&self) -> usize {
        self.plan.as_ref().size
    }

    /// Runs a Stockham forward FFT, ping-ponging between `(a_re, a_im)` and `(b_re, b_im)`.
    ///
    /// Returns `true` when the transformed output resides in `b`, or `false` when it resides in `a`.
    #[inline(always)]
    pub fn fft_soa<S: Simd>(
        &self,
        simd: S,
        a_re: &mut [f32],
        a_im: &mut [f32],
        b_re: &mut [f32],
        b_im: &mut [f32],
    ) -> bool {
        let plan = self.plan.as_ref();
        let n = plan.size;
        assert_eq!(a_re.len(), n, "a_re length mismatch");
        assert_eq!(a_im.len(), n, "a_im length mismatch");
        assert_eq!(b_re.len(), n, "b_re length mismatch");
        assert_eq!(b_im.len(), n, "b_im length mismatch");

        if n <= 4 {
            fft_small(a_re, a_im, n);
            return false;
        }

        let (mut in_b, mut s) = if plan.leading_radix2 {
            radix2_stage_s1(simd, a_re, a_im, b_re, b_im, n);
            (true, 2usize)
        } else {
            radix4_stage_s1(simd, a_re, a_im, b_re, b_im, n);
            (true, 4usize)
        };

        if s == 2 && s < n {
            if in_b {
                radix4_stage_s2(simd, b_re, b_im, a_re, a_im, n);
            } else {
                radix4_stage_s2(simd, a_re, a_im, b_re, b_im, n);
            }
            in_b = !in_b;
            s = 8;
        }

        let mut stage_idx = 0usize;
        while s < n {
            let tw = &plan.stages[stage_idx];
            debug_assert_eq!(tw.s, s);
            if in_b {
                radix4_stage(simd, b_re, b_im, a_re, a_im, n, tw);
            } else {
                radix4_stage(simd, a_re, a_im, b_re, b_im, n, tw);
            }
            in_b = !in_b;
            stage_idx = stage_idx.wrapping_add(1);
            s <<= 2;
        }

        in_b
    }
}

#[inline(always)]
const fn split_quarters(slice: &[f32], quarter: usize) -> (&[f32], &[f32], &[f32], &[f32]) {
    let (q0, rest) = slice.split_at(quarter);
    let (q1, rest) = rest.split_at(quarter);
    let (q2, q3) = rest.split_at(quarter);
    (q0, q1, q2, q3)
}

#[inline(always)]
fn fft_small(re: &mut [f32], im: &mut [f32], n: usize) {
    match n {
        1 => {}
        2 => {
            let (r0, i0) = (re[0], im[0]);
            let (r1, i1) = (re[1], im[1]);
            re[0] = r0 + r1;
            im[0] = i0 + i1;
            re[1] = r0 - r1;
            im[1] = i0 - i1;
        }
        4 => {
            let (p0r, p0i) = (re[0] + re[2], im[0] + im[2]);
            let (p1r, p1i) = (re[0] - re[2], im[0] - im[2]);
            let (q0r, q0i) = (re[1] + re[3], im[1] + im[3]);
            let (q1r, q1i) = (re[1] - re[3], im[1] - im[3]);
            re[0] = p0r + q0r;
            im[0] = p0i + q0i;
            re[1] = p1r + q1i;
            im[1] = p1i - q1r;
            re[2] = p0r - q0r;
            im[2] = p0i - q0i;
            re[3] = p1r - q1i;
            im[3] = p1i + q1r;
        }
        _ => unreachable!("fft_small expects n <= 4"),
    }
}

#[inline(always)]
fn radix2_stage_s1<S: Simd>(
    simd: S,
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    n: usize,
) {
    let mh = n >> 1;
    let w = S::f32s::LEN;
    if mh < w {
        for j in 0..mh {
            let (ar, ai) = (src_re[j], src_im[j]);
            let (br, bi) = (src_re[j + mh], src_im[j + mh]);
            dst_re[2 * j] = ar + br;
            dst_im[2 * j] = ai + bi;
            dst_re[2 * j + 1] = ar - br;
            dst_im[2 * j + 1] = ai - bi;
        }
        return;
    }

    let (sr0, sr1) = src_re.split_at(mh);
    let (si0, si1) = src_im.split_at(mh);
    for (((((ar, br), ai), bi), dr), di) in sr0
        .chunks_exact(w)
        .zip(sr1.chunks_exact(w))
        .zip(si0.chunks_exact(w))
        .zip(si1.chunks_exact(w))
        .zip(dst_re.chunks_exact_mut(2 * w))
        .zip(dst_im.chunks_exact_mut(2 * w))
    {
        let var = S::f32s::from_slice(simd, ar);
        let vai = S::f32s::from_slice(simd, ai);
        let vbr = S::f32s::from_slice(simd, br);
        let vbi = S::f32s::from_slice(simd, bi);

        let (lo_r, hi_r) = (var + vbr).interleave(var - vbr);
        let (lo_i, hi_i) = (vai + vbi).interleave(vai - vbi);

        let (dr0, dr1) = dr.split_at_mut(w);
        let (di0, di1) = di.split_at_mut(w);
        lo_r.store_slice(dr0);
        hi_r.store_slice(dr1);
        lo_i.store_slice(di0);
        hi_i.store_slice(di1);
    }
}

#[inline(always)]
fn store_interleaved_4<S: Simd>(
    y0: S::f32s,
    y1: S::f32s,
    y2: S::f32s,
    y3: S::f32s,
    dst: &mut [f32],
) {
    let w = S::f32s::LEN;
    let (u0, u1) = y0.interleave(y2);
    let (u2, u3) = y1.interleave(y3);
    let (o0, o1) = u0.interleave(u2);
    let (o2, o3) = u1.interleave(u3);
    let (d0, rest) = dst.split_at_mut(w);
    let (d1, rest) = rest.split_at_mut(w);
    let (d2, d3) = rest.split_at_mut(w);
    o0.store_slice(d0);
    o1.store_slice(d1);
    o2.store_slice(d2);
    o3.store_slice(d3);
}

#[inline(always)]
fn radix4_stage_s1<S: Simd>(
    simd: S,
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    n: usize,
) {
    let mq = n >> 2;
    let w = S::f32s::LEN;
    if mq < w {
        for j in 0..mq {
            let (r0, i0) = (src_re[j], src_im[j]);
            let (r1, i1) = (src_re[j + mq], src_im[j + mq]);
            let (r2, i2) = (src_re[j + 2 * mq], src_im[j + 2 * mq]);
            let (r3, i3) = (src_re[j + 3 * mq], src_im[j + 3 * mq]);
            let (p0r, p0i) = (r0 + r2, i0 + i2);
            let (p1r, p1i) = (r0 - r2, i0 - i2);
            let (q0r, q0i) = (r1 + r3, i1 + i3);
            let (q1r, q1i) = (r1 - r3, i1 - i3);
            let o = j << 2;
            dst_re[o] = p0r + q0r;
            dst_im[o] = p0i + q0i;
            dst_re[o + 1] = p1r + q1i;
            dst_im[o + 1] = p1i - q1r;
            dst_re[o + 2] = p0r - q0r;
            dst_im[o + 2] = p0i - q0i;
            dst_re[o + 3] = p1r - q1i;
            dst_im[o + 3] = p1i + q1r;
        }
        return;
    }

    let (sr0, sr1, sr2, sr3) = split_quarters(src_re, mq);
    let (si0, si1, si2, si3) = split_quarters(src_im, mq);
    let it_r = sr0
        .chunks_exact(w)
        .zip(sr1.chunks_exact(w))
        .zip(sr2.chunks_exact(w))
        .zip(sr3.chunks_exact(w));
    let it_i = si0
        .chunks_exact(w)
        .zip(si1.chunks_exact(w))
        .zip(si2.chunks_exact(w))
        .zip(si3.chunks_exact(w));
    for ((((((r0, r1), r2), r3), (((i0, i1), i2), i3)), dr), di) in it_r
        .zip(it_i)
        .zip(dst_re.chunks_exact_mut(4 * w))
        .zip(dst_im.chunks_exact_mut(4 * w))
    {
        let a0r = S::f32s::from_slice(simd, r0);
        let a0i = S::f32s::from_slice(simd, i0);
        let a1r = S::f32s::from_slice(simd, r1);
        let a1i = S::f32s::from_slice(simd, i1);
        let a2r = S::f32s::from_slice(simd, r2);
        let a2i = S::f32s::from_slice(simd, i2);
        let a3r = S::f32s::from_slice(simd, r3);
        let a3i = S::f32s::from_slice(simd, i3);

        let p0r = a0r + a2r;
        let p0i = a0i + a2i;
        let p1r = a0r - a2r;
        let p1i = a0i - a2i;
        let q0r = a1r + a3r;
        let q0i = a1i + a3i;
        let q1r = a1r - a3r;
        let q1i = a1i - a3i;

        store_interleaved_4::<S>(p0r + q0r, p1r + q1i, p0r - q0r, p1r - q1i, dr);
        store_interleaved_4::<S>(p0i + q0i, p1i - q1r, p0i - q0i, p1i + q1r, di);
    }
}

#[inline(always)]
fn store_interleaved_4_pairs<S: Simd>(
    y0: S::f32s,
    y1: S::f32s,
    y2: S::f32s,
    y3: S::f32s,
    dst: &mut [f32],
) {
    let w = S::f32s::LEN;
    let d0: S::f64s = y0.bitcast();
    let d1: S::f64s = y1.bitcast();
    let d2: S::f64s = y2.bitcast();
    let d3: S::f64s = y3.bitcast();
    let (u0, u1) = d0.interleave(d2);
    let (u2, u3) = d1.interleave(d3);
    let (o0, o1) = u0.interleave(u2);
    let (o2, o3) = u1.interleave(u3);
    let (p0, rest) = dst.split_at_mut(w);
    let (p1, rest) = rest.split_at_mut(w);
    let (p2, p3) = rest.split_at_mut(w);
    o0.bitcast::<S::f32s>().store_slice(p0);
    o1.bitcast::<S::f32s>().store_slice(p1);
    o2.bitcast::<S::f32s>().store_slice(p2);
    o3.bitcast::<S::f32s>().store_slice(p3);
}

#[inline(always)]
fn radix4_stage_s2_scalar(
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    n: usize,
) {
    let quarter = n >> 2;
    let mq = quarter >> 1;
    let w1r = [1.0_f32, FRAC_1_SQRT_2];
    let w1i = [0.0_f32, -FRAC_1_SQRT_2];
    let w2r = [1.0_f32, 0.0];
    let w2i = [0.0_f32, -1.0];
    let w3r = [1.0_f32, -FRAC_1_SQRT_2];
    let w3i = [0.0_f32, -FRAC_1_SQRT_2];

    for j in 0..mq {
        for k in 0..2 {
            let idx = (j << 1) + k;
            let (a0r, a0i) = (src_re[idx], src_im[idx]);
            let (a1r, a1i) = (src_re[idx + quarter], src_im[idx + quarter]);
            let (a2r, a2i) = (src_re[idx + 2 * quarter], src_im[idx + 2 * quarter]);
            let (a3r, a3i) = (src_re[idx + 3 * quarter], src_im[idx + 3 * quarter]);

            let t1r = a1r.mul_add(w1r[k], -(a1i * w1i[k]));
            let t1i = a1r.mul_add(w1i[k], a1i * w1r[k]);
            let t2r = a2r.mul_add(w2r[k], -(a2i * w2i[k]));
            let t2i = a2r.mul_add(w2i[k], a2i * w2r[k]);
            let t3r = a3r.mul_add(w3r[k], -(a3i * w3i[k]));
            let t3i = a3r.mul_add(w3i[k], a3i * w3r[k]);

            let (p0r, p0i) = (a0r + t2r, a0i + t2i);
            let (p1r, p1i) = (a0r - t2r, a0i - t2i);
            let (q0r, q0i) = (t1r + t3r, t1i + t3i);
            let (q1r, q1i) = (t1r - t3r, t1i - t3i);

            let o = (j << 3) + k;
            dst_re[o] = p0r + q0r;
            dst_im[o] = p0i + q0i;
            dst_re[o + 2] = p1r + q1i;
            dst_im[o + 2] = p1i - q1r;
            dst_re[o + 4] = p0r - q0r;
            dst_im[o + 4] = p0i - q0i;
            dst_re[o + 6] = p1r - q1i;
            dst_im[o + 6] = p1i + q1r;
        }
    }
}

#[inline(always)]
#[expect(
    clippy::too_many_arguments,
    reason = "Stockham SoA radix-4 butterfly takes explicit input/output/twiddle planes"
)]
fn radix4_butterfly_twiddled<S: Simd, V: SimdFloat<S, Element = f32>>(
    a0r: V,
    a0i: V,
    a1r: V,
    a1i: V,
    a2r: V,
    a2i: V,
    a3r: V,
    a3i: V,
    w1r: V,
    w1i: V,
    w2r: V,
    w2i: V,
    w3r: V,
    w3i: V,
) -> (V, V, V, V, V, V, V, V) {
    let t1r = a1r.mul_sub(w1r, a1i * w1i);
    let t1i = a1r.mul_add(w1i, a1i * w1r);
    let t2r = a2r.mul_sub(w2r, a2i * w2i);
    let t2i = a2r.mul_add(w2i, a2i * w2r);
    let t3r = a3r.mul_sub(w3r, a3i * w3i);
    let t3i = a3r.mul_add(w3i, a3i * w3r);

    let p0r = a0r + t2r;
    let p0i = a0i + t2i;
    let p1r = a0r - t2r;
    let p1i = a0i - t2i;
    let q0r = t1r + t3r;
    let q0i = t1i + t3i;
    let q1r = t1r - t3r;
    let q1i = t1i - t3i;

    (
        p0r + q0r,
        p0i + q0i,
        p1r + q1i,
        p1i - q1r,
        p0r - q0r,
        p0i - q0i,
        p1r - q1i,
        p1i + q1r,
    )
}

#[inline(always)]
fn radix4_stage_s2<S: Simd>(
    simd: S,
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    n: usize,
) {
    let quarter = n >> 2;
    let w = S::f32s::LEN;
    if quarter < w {
        radix4_stage_s2_scalar(src_re, src_im, dst_re, dst_im, n);
        return;
    }

    let w1r = S::f32s::from_fn(
        simd,
        |lane| if (lane & 1) == 0 { 1.0 } else { FRAC_1_SQRT_2 },
    );
    let w1i = S::f32s::from_fn(
        simd,
        |lane| {
            if (lane & 1) == 0 { 0.0 } else { -FRAC_1_SQRT_2 }
        },
    );
    let w2r = S::f32s::from_fn(simd, |lane| if (lane & 1) == 0 { 1.0 } else { 0.0 });
    let w2i = S::f32s::from_fn(simd, |lane| if (lane & 1) == 0 { 0.0 } else { -1.0 });
    let w3r = S::f32s::from_fn(
        simd,
        |lane| {
            if (lane & 1) == 0 { 1.0 } else { -FRAC_1_SQRT_2 }
        },
    );
    let w3i = w1i;

    let (sr0, sr1, sr2, sr3) = split_quarters(src_re, quarter);
    let (si0, si1, si2, si3) = split_quarters(src_im, quarter);
    let it_r = sr0
        .chunks_exact(w)
        .zip(sr1.chunks_exact(w))
        .zip(sr2.chunks_exact(w))
        .zip(sr3.chunks_exact(w));
    let it_i = si0
        .chunks_exact(w)
        .zip(si1.chunks_exact(w))
        .zip(si2.chunks_exact(w))
        .zip(si3.chunks_exact(w));

    for ((((((r0, r1), r2), r3), (((i0, i1), i2), i3)), dr), di) in it_r
        .zip(it_i)
        .zip(dst_re.chunks_exact_mut(4 * w))
        .zip(dst_im.chunks_exact_mut(4 * w))
    {
        let (y0r, y0i, y1r, y1i, y2r, y2i, y3r, y3i) = radix4_butterfly_twiddled::<S, S::f32s>(
            S::f32s::from_slice(simd, r0),
            S::f32s::from_slice(simd, i0),
            S::f32s::from_slice(simd, r1),
            S::f32s::from_slice(simd, i1),
            S::f32s::from_slice(simd, r2),
            S::f32s::from_slice(simd, i2),
            S::f32s::from_slice(simd, r3),
            S::f32s::from_slice(simd, i3),
            w1r,
            w1i,
            w2r,
            w2i,
            w3r,
            w3i,
        );

        store_interleaved_4_pairs::<S>(y0r, y1r, y2r, y3r, dr);
        store_interleaved_4_pairs::<S>(y0i, y1i, y2i, y3i, di);
    }
}

/// Runs a radix-4 stage whose sub-FFT length `s` matches vector width `V::LEN`.
#[inline(always)]
fn radix4_stage_exact_width<S: Simd, V: SimdFloat<S, Element = f32>>(
    simd: S,
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    n: usize,
    tw: &Radix4StageTwiddles,
) {
    let s = V::LEN;
    let quarter = n >> 2;
    let w1r = V::from_slice(simd, &tw.w1_re[..s]);
    let w1i = V::from_slice(simd, &tw.w1_im[..s]);
    let w2r = V::from_slice(simd, &tw.w2_re[..s]);
    let w2i = V::from_slice(simd, &tw.w2_im[..s]);
    let w3r = V::from_slice(simd, &tw.w3_re[..s]);
    let w3i = V::from_slice(simd, &tw.w3_im[..s]);

    let (sr0, sr1, sr2, sr3) = split_quarters(src_re, quarter);
    let (si0, si1, si2, si3) = split_quarters(src_im, quarter);
    let it_r = sr0
        .chunks_exact(s)
        .zip(sr1.chunks_exact(s))
        .zip(sr2.chunks_exact(s))
        .zip(sr3.chunks_exact(s));
    let it_i = si0
        .chunks_exact(s)
        .zip(si1.chunks_exact(s))
        .zip(si2.chunks_exact(s))
        .zip(si3.chunks_exact(s));

    for ((((((r0, r1), r2), r3), (((i0, i1), i2), i3)), dr), di) in it_r
        .zip(it_i)
        .zip(dst_re.chunks_exact_mut(4 * s))
        .zip(dst_im.chunks_exact_mut(4 * s))
    {
        let (y0r, y0i, y1r, y1i, y2r, y2i, y3r, y3i) = radix4_butterfly_twiddled::<S, V>(
            V::from_slice(simd, r0),
            V::from_slice(simd, i0),
            V::from_slice(simd, r1),
            V::from_slice(simd, i1),
            V::from_slice(simd, r2),
            V::from_slice(simd, i2),
            V::from_slice(simd, r3),
            V::from_slice(simd, i3),
            w1r,
            w1i,
            w2r,
            w2i,
            w3r,
            w3i,
        );

        let (dr0, rem) = dr.split_at_mut(s);
        let (dr1, rem) = rem.split_at_mut(s);
        let (dr2, dr3) = rem.split_at_mut(s);
        let (di0, rem) = di.split_at_mut(s);
        let (di1, rem) = rem.split_at_mut(s);
        let (di2, di3) = rem.split_at_mut(s);

        y0r.store_slice(dr0);
        y0i.store_slice(di0);
        y1r.store_slice(dr1);
        y1i.store_slice(di1);
        y2r.store_slice(dr2);
        y2i.store_slice(di2);
        y3r.store_slice(dr3);
        y3i.store_slice(di3);
    }
}

#[inline(always)]
fn radix4_stage_wide<S: Simd>(
    simd: S,
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    n: usize,
    tw: &Radix4StageTwiddles,
) {
    let s = tw.s;
    let w = S::f32s::LEN;
    let quarter = n >> 2;
    let (sr0, sr1, sr2, sr3) = split_quarters(src_re, quarter);
    let (si0, si1, si2, si3) = split_quarters(src_im, quarter);

    let it_r = sr0
        .chunks_exact(s)
        .zip(sr1.chunks_exact(s))
        .zip(sr2.chunks_exact(s))
        .zip(sr3.chunks_exact(s));
    let it_i = si0
        .chunks_exact(s)
        .zip(si1.chunks_exact(s))
        .zip(si2.chunks_exact(s))
        .zip(si3.chunks_exact(s));

    for ((((((br0, br1), br2), br3), (((bi0, bi1), bi2), bi3)), dr), di) in it_r
        .zip(it_i)
        .zip(dst_re.chunks_exact_mut(4 * s))
        .zip(dst_im.chunks_exact_mut(4 * s))
    {
        let (dr0, rem) = dr.split_at_mut(s);
        let (dr1, rem) = rem.split_at_mut(s);
        let (dr2, dr3) = rem.split_at_mut(s);
        let (di0, rem) = di.split_at_mut(s);
        let (di1, rem) = rem.split_at_mut(s);
        let (di2, di3) = rem.split_at_mut(s);

        let mut k = 0usize;
        while k < s {
            let kn = k.wrapping_add(w);
            let (y0r, y0i, y1r, y1i, y2r, y2i, y3r, y3i) = radix4_butterfly_twiddled::<S, S::f32s>(
                S::f32s::from_slice(simd, &br0[k..kn]),
                S::f32s::from_slice(simd, &bi0[k..kn]),
                S::f32s::from_slice(simd, &br1[k..kn]),
                S::f32s::from_slice(simd, &bi1[k..kn]),
                S::f32s::from_slice(simd, &br2[k..kn]),
                S::f32s::from_slice(simd, &bi2[k..kn]),
                S::f32s::from_slice(simd, &br3[k..kn]),
                S::f32s::from_slice(simd, &bi3[k..kn]),
                S::f32s::from_slice(simd, &tw.w1_re[k..kn]),
                S::f32s::from_slice(simd, &tw.w1_im[k..kn]),
                S::f32s::from_slice(simd, &tw.w2_re[k..kn]),
                S::f32s::from_slice(simd, &tw.w2_im[k..kn]),
                S::f32s::from_slice(simd, &tw.w3_re[k..kn]),
                S::f32s::from_slice(simd, &tw.w3_im[k..kn]),
            );

            y0r.store_slice(&mut dr0[k..kn]);
            y0i.store_slice(&mut di0[k..kn]);
            y1r.store_slice(&mut dr1[k..kn]);
            y1i.store_slice(&mut di1[k..kn]);
            y2r.store_slice(&mut dr2[k..kn]);
            y2i.store_slice(&mut di2[k..kn]);
            y3r.store_slice(&mut dr3[k..kn]);
            y3i.store_slice(&mut di3[k..kn]);
            k = kn;
        }
    }
}

#[inline(always)]
fn radix4_stage<S: Simd>(
    simd: S,
    src_re: &[f32],
    src_im: &[f32],
    dst_re: &mut [f32],
    dst_im: &mut [f32],
    n: usize,
    tw: &Radix4StageTwiddles,
) {
    let s = tw.s;
    let w = S::f32s::LEN;
    if s == w {
        radix4_stage_exact_width::<S, S::f32s>(simd, src_re, src_im, dst_re, dst_im, n, tw);
    } else if s > w {
        radix4_stage_wide(simd, src_re, src_im, dst_re, dst_im, n, tw);
    } else if s == 8 {
        radix4_stage_exact_width::<S, f32x8<S>>(simd, src_re, src_im, dst_re, dst_im, n, tw);
    } else if s == 4 {
        radix4_stage_exact_width::<S, f32x4<S>>(simd, src_re, src_im, dst_re, dst_im, n, tw);
    } else {
        unreachable!("radix4_stage expects s >= 4, got {s}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simd::test_levels;
    use fearless_simd::dispatch;

    fn dft_reference(in_re: &[f32], in_im: &[f32]) -> (Vec<f64>, Vec<f64>) {
        let n = in_re.len();
        let mut out_re = vec![0.0_f64; n];
        let mut out_im = vec![0.0_f64; n];
        let step = -2.0 * std::f64::consts::PI / n as f64;
        for k in 0..n {
            let mut sr = 0.0_f64;
            let mut si = 0.0_f64;
            for t in 0..n {
                let angle = step * (k * t) as f64;
                let c = angle.cos();
                let s = angle.sin();
                let xr = f64::from(in_re[t]);
                let xi = f64::from(in_im[t]);
                sr += xr.mul_add(c, -(xi * s));
                si += xr.mul_add(s, xi * c);
            }
            out_re[k] = sr;
            out_im[k] = si;
        }
        (out_re, out_im)
    }

    #[test]
    fn fft_matches_reference_dft_across_sizes_and_simd_levels() {
        for n in [1usize, 2, 4, 8, 16, 32, 64, 128, 256, 512] {
            let in_re: Vec<f32> = (0..n).map(|i| ((i as f32) * 0.37).sin()).collect();
            let in_im: Vec<f32> = (0..n)
                .map(|i| (i as f32).mul_add(0.61, 0.5).cos())
                .collect();
            let (ref_re, ref_im) = dft_reference(&in_re, &in_im);
            let fft = Fft::new(n);

            for (lvl_name, level) in test_levels() {
                let mut a_re = in_re.clone();
                let mut a_im = in_im.clone();
                let mut b_re = vec![0.0_f32; n];
                let mut b_im = vec![0.0_f32; n];

                let in_b = dispatch!(
                    level,
                    simd => fft.fft_soa(simd, &mut a_re, &mut a_im, &mut b_re, &mut b_im)
                );
                let (got_re, got_im) = if in_b { (&b_re, &b_im) } else { (&a_re, &a_im) };
                let max_err = got_re
                    .iter()
                    .zip(got_im.iter())
                    .zip(ref_re.iter().zip(ref_im.iter()))
                    .map(|((&gr, &gi), (&rr, &ri))| {
                        (f64::from(gr) - rr).abs().max((f64::from(gi) - ri).abs())
                    })
                    .fold(0.0_f64, f64::max);

                assert!(
                    max_err < 1e-4,
                    "FFT n={n} level={lvl_name}: max_err={max_err:.3e}"
                );
            }
        }
    }
}
