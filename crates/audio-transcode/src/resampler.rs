//! Streaming resampler combining a `fearless_simd` Kaiser polyphase FIR with `rubato` fallback.

use crate::TranscodeError;
use crate::fifo::SampleFifo;
use crate::simd::{self, dot_f32, dot_f32_stereo, dot_f32_x4, dot_f32_x4_const, dot_f32_x4_shared};
use fearless_simd::{Level, dispatch, prelude::*};
use rubato::{
    Async, Fft, FixedAsync, FixedSync, Resampler, SincInterpolationParameters,
    SincInterpolationType, WindowFunction, audioadapter_buffers::direct::InterleavedSlice,
};
use std::f64::consts::PI;

const RESAMPLER_CHUNK_FRAMES: usize = 256;
const POLYPHASE_BASE_TAPS: usize = 48;
const POLYPHASE_KAISER_BETA: f64 = 9.5;
const POLYPHASE_CUTOFF_RATIO: f64 = 0.91;
const MAX_POLYPHASE_PHASES: u32 = 640;
const MAX_POLYPHASE_TAPS_PER_PHASE: usize = 512;
const MAX_POLYPHASE_COEFFS: usize = 65_536;
const MAX_RUBATO_QUEUE_SAMPLES: usize = 48_000 * 2;

const _: () = {
    assert!(POLYPHASE_BASE_TAPS.is_multiple_of(16));
    assert!(MAX_POLYPHASE_TAPS_PER_PHASE.is_multiple_of(16));
};

const fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

const fn round_up_16(n: usize) -> usize {
    (n + 15) & !15
}

fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0_f64;
    let mut term = 1.0_f64;
    let half_x = 0.5 * x;
    for k in 1_u32..=40 {
        let r = half_x / f64::from(k);
        term *= r * r;
        sum += term;
        if term <= sum * 1e-16 {
            break;
        }
    }
    sum
}

fn sinc_norm(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        return 1.0;
    }
    let px = PI * x;
    px.sin() / px
}

fn build_polyphase_coeffs(up: u32, down: u32, taps_per_phase: usize) -> Box<[f32]> {
    let down_scale = if down > up {
        f64::from(down) / f64::from(up)
    } else {
        1.0
    };
    let half = (taps_per_phase / 2) as f64;
    let inv_i0_beta = 1.0 / bessel_i0(POLYPHASE_KAISER_BETA);
    let f_c = POLYPHASE_CUTOFF_RATIO * 0.5 / down_scale;

    let mut coeffs = vec![0.0_f32; (up as usize) * taps_per_phase];
    let mut phase_buf = vec![0.0_f64; taps_per_phase];
    for p in 0..up {
        let frac = f64::from(p) / f64::from(up);
        let mut sum = 0.0_f64;
        for (k, slot) in phase_buf.iter_mut().enumerate() {
            let d = ((k as f64) - (half - 1.0)) - frac;
            let u = d / half;
            let w = if u.abs() < 1.0 {
                bessel_i0(POLYPHASE_KAISER_BETA * (-u).mul_add(u, 1.0).sqrt()) * inv_i0_beta
            } else {
                0.0
            };
            let h = 2.0 * f_c * sinc_norm(2.0 * f_c * d) * w;
            *slot = h;
            sum += h;
        }
        let inv_sum = 1.0 / sum;
        let dst = &mut coeffs[(p as usize) * taps_per_phase..(p as usize + 1) * taps_per_phase];
        for (d_slot, &v) in dst.iter_mut().zip(&phase_buf) {
            *d_slot = (v * inv_sum) as f32;
        }
    }
    coeffs.into_boxed_slice()
}

/// Rational Kaiser-windowed polyphase FIR resampler accelerated with `fearless_simd`.
pub struct PolyphaseResampler {
    level: Level,
    channels: usize,
    up: u32,
    down: u32,
    step_whole: usize,
    step_rem: u32,
    taps_per_phase: usize,
    coeffs: Box<[f32]>,
    phase: u32,
    hist_l: SampleFifo,
    hist_r: SampleFifo,
}

impl PolyphaseResampler {
    pub fn try_new(
        in_rate_hz: u32,
        out_rate_hz: u32,
        channels: usize,
        level: Level,
    ) -> Option<Self> {
        assert!(
            channels == 1 || channels == 2,
            "unsupported channel count {channels}"
        );
        let g = gcd_u32(in_rate_hz, out_rate_hz);
        let up = out_rate_hz / g;
        let down = in_rate_hz / g;
        if up == 0 || down == 0 || up > MAX_POLYPHASE_PHASES {
            return None;
        }

        let down_scale = if down > up {
            f64::from(down) / f64::from(up)
        } else {
            1.0
        };
        let taps_per_phase =
            round_up_16(((POLYPHASE_BASE_TAPS as f64) * down_scale).ceil() as usize);
        if taps_per_phase > MAX_POLYPHASE_TAPS_PER_PHASE {
            return None;
        }
        let total_coeffs = (up as usize).checked_mul(taps_per_phase)?;
        if total_coeffs > MAX_POLYPHASE_COEFFS {
            return None;
        }

        let coeffs = build_polyphase_coeffs(up, down, taps_per_phase);
        let pad = taps_per_phase - 1;
        let mut hist_l = SampleFifo::with_capacity(pad + 2_048);
        hist_l.fill_zeros(pad);
        let mut hist_r = if channels == 2 {
            let mut h = SampleFifo::with_capacity(pad + 2_048);
            h.fill_zeros(pad);
            h
        } else {
            SampleFifo::with_capacity(0)
        };
        let _ = &mut hist_r;

        Some(Self {
            level,
            channels,
            up,
            down,
            step_whole: (down / up) as usize,
            step_rem: down % up,
            taps_per_phase,
            coeffs,
            phase: 0,
            hist_l,
            hist_r,
        })
    }

    pub fn reset(&mut self) {
        self.phase = 0;
        let pad = self.taps_per_phase - 1;
        self.hist_l.fill_zeros(pad);
        if self.channels == 2 {
            self.hist_r.fill_zeros(pad);
        }
    }

    pub fn process(&mut self, input: &[f32], output: &mut SampleFifo) {
        if input.is_empty() {
            return;
        }
        if self.channels == 1 {
            self.process_mono(input, output);
        } else {
            self.process_stereo(input, output);
        }
    }

    fn output_frames_for(&self, avail_frames: usize) -> usize {
        if avail_frames < self.taps_per_phase {
            return 0;
        }
        let limit_plus_one = (avail_frames - self.taps_per_phase + 1) as u64;
        let span = limit_plus_one * u64::from(self.up) - 1 - u64::from(self.phase);
        (span / u64::from(self.down)) as usize + 1
    }

    fn process_mono(&mut self, input: &[f32], output: &mut SampleFifo) {
        self.hist_l.push_slice(input);
        let out_frames = self.output_frames_for(self.hist_l.len());
        if out_frames == 0 {
            return;
        }
        let dst = output.extend_zeroed(out_frames);
        let (consumed, next_phase) = run_mono_kernel(
            self.level,
            self.hist_l.as_slice(),
            &self.coeffs,
            dst,
            self.taps_per_phase,
            self.up,
            self.step_whole,
            self.step_rem,
            self.phase,
        );
        self.phase = next_phase;
        self.hist_l.consume(consumed);
    }

    fn process_stereo(&mut self, input: &[f32], output: &mut SampleFifo) {
        let in_frames = input.len() / 2;
        if in_frames == 0 {
            return;
        }
        let l_dst = self.hist_l.extend_zeroed(in_frames);
        let r_dst = self.hist_r.extend_zeroed(in_frames);
        simd::deinterleave_stereo(self.level, &input[..in_frames * 2], l_dst, r_dst);

        let out_frames = self.output_frames_for(self.hist_l.len());
        if out_frames == 0 {
            return;
        }
        let dst = output.extend_zeroed(out_frames * 2);
        let (consumed, next_phase) = run_stereo_kernel(
            self.level,
            self.hist_l.as_slice(),
            self.hist_r.as_slice(),
            &self.coeffs,
            dst,
            self.taps_per_phase,
            self.up,
            self.step_whole,
            self.step_rem,
            self.phase,
        );
        self.phase = next_phase;
        self.hist_l.consume(consumed);
        self.hist_r.consume(consumed);
    }
}

#[expect(clippy::too_many_arguments, reason = "internal SIMD kernel dispatch")]
fn run_mono_kernel(
    level: Level,
    hist: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    taps: usize,
    up: u32,
    step_whole: usize,
    step_rem: u32,
    phase: u32,
) -> (usize, u32) {
    dispatch!(level, simd => mono_polyphase_simd(
        simd, hist, coeffs, out, taps, up, step_whole, step_rem, phase
    ))
}

#[inline(always)]
const fn advance_phase(
    in_pos: &mut usize,
    phase: &mut u32,
    up: u32,
    step_whole: usize,
    step_rem: u32,
) {
    *in_pos += step_whole;
    *phase += step_rem;
    if *phase >= up {
        *phase -= up;
        *in_pos += 1;
    }
}

#[inline(always)]
fn mono_upsample_2x_simd<S: Simd>(
    simd: S,
    hist: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    taps: usize,
) -> usize {
    let w = S::f32s::LEN;
    let h0 = &coeffs[..taps];
    let h1 = &coeffs[taps..2 * taps];
    let mut in_pos = 0_usize;
    let mut out_chunks = out.chunks_exact_mut(2 * w);
    for out_c in out_chunks.by_ref() {
        let mut a0 = S::f32s::splat(simd, 0.0);
        let mut a1 = S::f32s::splat(simd, 0.0);
        let base = &hist[in_pos..in_pos + taps + w - 1];
        for k in 0..taps {
            let xv = S::f32s::from_slice(simd, &base[k..k + w]);
            a0 = xv.mul_add(h0[k], a0);
            a1 = xv.mul_add(h1[k], a1);
        }
        let (lo, hi) = a0.interleave(a1);
        lo.store_slice(&mut out_c[..w]);
        hi.store_slice(&mut out_c[w..]);
        in_pos += w;
    }
    for pair in out_chunks.into_remainder().as_chunks_mut::<2>().0 {
        let x = &hist[in_pos..in_pos + taps];
        pair[0] = dot_f32(simd, x, h0);
        pair[1] = dot_f32(simd, x, h1);
        in_pos += 1;
    }
    in_pos
}

#[inline(always)]
fn mono_upsample_int_simd<S: Simd, const UP: usize>(
    simd: S,
    hist: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    taps: usize,
) -> usize {
    let w = S::f32s::LEN;
    let mut in_pos = 0_usize;
    let mut out_chunks = out.chunks_exact_mut(UP * w);
    for out_c in out_chunks.by_ref() {
        let mut accs = [S::f32s::splat(simd, 0.0); UP];
        let base = &hist[in_pos..in_pos + taps + w - 1];
        for k in 0..taps {
            let xv = S::f32s::from_slice(simd, &base[k..k + w]);
            for p in 0..UP {
                accs[p] = xv.mul_add(coeffs[p * taps + k], accs[p]);
            }
        }
        for lane in 0..w {
            let dst = &mut out_c[lane * UP..(lane + 1) * UP];
            for p in 0..UP {
                dst[p] = accs[p][lane];
            }
        }
        in_pos += w;
    }
    for frame in out_chunks.into_remainder().as_chunks_mut::<UP>().0 {
        let x = &hist[in_pos..in_pos + taps];
        for (p, slot) in frame.iter_mut().enumerate() {
            *slot = dot_f32(simd, x, &coeffs[p * taps..(p + 1) * taps]);
        }
        in_pos += 1;
    }
    in_pos
}

#[inline(always)]
fn mono_decimate_simd<S: Simd>(
    simd: S,
    hist: &[f32],
    h: &[f32],
    out: &mut [f32],
    step_whole: usize,
) -> usize {
    let taps = h.len();
    let mut in_pos = 0_usize;
    let (chunks4, rem) = out.as_chunks_mut::<4>();
    for dst in chunks4 {
        let p0 = in_pos;
        let p1 = p0 + step_whole;
        let p2 = p1 + step_whole;
        let p3 = p2 + step_whole;
        *dst = dot_f32_x4_shared(
            simd,
            &hist[p0..p0 + taps],
            &hist[p1..p1 + taps],
            &hist[p2..p2 + taps],
            &hist[p3..p3 + taps],
            h,
        );
        in_pos = p3 + step_whole;
    }
    for slot in rem {
        *slot = dot_f32(simd, &hist[in_pos..in_pos + taps], h);
        in_pos += step_whole;
    }
    in_pos
}

#[expect(clippy::too_many_arguments, reason = "internal SIMD kernel dispatch")]
#[inline(always)]
fn mono_rational_const_simd<S: Simd, const TAPS: usize>(
    simd: S,
    hist: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    up: u32,
    step_whole: usize,
    step_rem: u32,
    mut phase: u32,
) -> (usize, u32) {
    let mut in_pos = 0_usize;
    let (chunks4, rem) = out.as_chunks_mut::<4>();
    for dst in chunks4 {
        let (p0, c0) = (in_pos, (phase as usize) * TAPS);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
        let (p1, c1) = (in_pos, (phase as usize) * TAPS);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
        let (p2, c2) = (in_pos, (phase as usize) * TAPS);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
        let (p3, c3) = (in_pos, (phase as usize) * TAPS);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);

        let xs: [&[f32; TAPS]; 4] = [
            hist[p0..p0 + TAPS]
                .try_into()
                .expect("history slice length"),
            hist[p1..p1 + TAPS]
                .try_into()
                .expect("history slice length"),
            hist[p2..p2 + TAPS]
                .try_into()
                .expect("history slice length"),
            hist[p3..p3 + TAPS]
                .try_into()
                .expect("history slice length"),
        ];
        let hs: [&[f32; TAPS]; 4] = [
            coeffs[c0..c0 + TAPS]
                .try_into()
                .expect("coeff slice length"),
            coeffs[c1..c1 + TAPS]
                .try_into()
                .expect("coeff slice length"),
            coeffs[c2..c2 + TAPS]
                .try_into()
                .expect("coeff slice length"),
            coeffs[c3..c3 + TAPS]
                .try_into()
                .expect("coeff slice length"),
        ];
        *dst = dot_f32_x4_const(simd, xs, hs);
    }
    for slot in rem {
        let coeff_off = (phase as usize) * TAPS;
        *slot = dot_f32(
            simd,
            &hist[in_pos..in_pos + TAPS],
            &coeffs[coeff_off..coeff_off + TAPS],
        );
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
    }
    (in_pos, phase)
}

#[expect(clippy::too_many_arguments, reason = "internal SIMD kernel dispatch")]
#[inline(always)]
fn mono_rational_general_simd<S: Simd>(
    simd: S,
    hist: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    taps: usize,
    up: u32,
    step_whole: usize,
    step_rem: u32,
    mut phase: u32,
) -> (usize, u32) {
    let mut in_pos = 0_usize;
    let (chunks4, rem) = out.as_chunks_mut::<4>();
    for dst in chunks4 {
        let (p0, c0) = (in_pos, (phase as usize) * taps);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
        let (p1, c1) = (in_pos, (phase as usize) * taps);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
        let (p2, c2) = (in_pos, (phase as usize) * taps);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
        let (p3, c3) = (in_pos, (phase as usize) * taps);
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);

        *dst = dot_f32_x4(
            simd,
            [
                &hist[p0..p0 + taps],
                &hist[p1..p1 + taps],
                &hist[p2..p2 + taps],
                &hist[p3..p3 + taps],
            ],
            [
                &coeffs[c0..c0 + taps],
                &coeffs[c1..c1 + taps],
                &coeffs[c2..c2 + taps],
                &coeffs[c3..c3 + taps],
            ],
        );
    }
    for slot in rem {
        let coeff_off = (phase as usize) * taps;
        *slot = dot_f32(
            simd,
            &hist[in_pos..in_pos + taps],
            &coeffs[coeff_off..coeff_off + taps],
        );
        advance_phase(&mut in_pos, &mut phase, up, step_whole, step_rem);
    }
    (in_pos, phase)
}

#[expect(clippy::too_many_arguments, reason = "internal SIMD kernel dispatch")]
#[inline(always)]
fn mono_polyphase_simd<S: Simd>(
    simd: S,
    hist: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    taps: usize,
    up: u32,
    step_whole: usize,
    step_rem: u32,
    phase: u32,
) -> (usize, u32) {
    if step_whole == 0 && step_rem == 1 && phase == 0 && out.len().is_multiple_of(up as usize) {
        match up {
            2 => return (mono_upsample_2x_simd(simd, hist, coeffs, out, taps), 0),
            3 => {
                return (
                    mono_upsample_int_simd::<S, 3>(simd, hist, coeffs, out, taps),
                    0,
                );
            }
            6 => {
                return (
                    mono_upsample_int_simd::<S, 6>(simd, hist, coeffs, out, taps),
                    0,
                );
            }
            _ => {}
        }
    }
    if up == 1 {
        let consumed = mono_decimate_simd(simd, hist, &coeffs[..taps], out, step_whole);
        return (consumed, 0);
    }
    if taps == POLYPHASE_BASE_TAPS {
        mono_rational_const_simd::<S, POLYPHASE_BASE_TAPS>(
            simd, hist, coeffs, out, up, step_whole, step_rem, phase,
        )
    } else {
        mono_rational_general_simd(
            simd, hist, coeffs, out, taps, up, step_whole, step_rem, phase,
        )
    }
}

#[expect(clippy::too_many_arguments, reason = "internal SIMD kernel dispatch")]
fn run_stereo_kernel(
    level: Level,
    hist_l: &[f32],
    hist_r: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    taps: usize,
    up: u32,
    step_whole: usize,
    step_rem: u32,
    phase: u32,
) -> (usize, u32) {
    dispatch!(level, simd => stereo_polyphase_simd(
        simd, hist_l, hist_r, coeffs, out, taps, up, step_whole, step_rem, phase
    ))
}

#[expect(clippy::too_many_arguments, reason = "internal SIMD kernel dispatch")]
#[inline(always)]
fn stereo_polyphase_simd<S: Simd>(
    simd: S,
    hist_l: &[f32],
    hist_r: &[f32],
    coeffs: &[f32],
    out: &mut [f32],
    taps: usize,
    up: u32,
    step_whole: usize,
    step_rem: u32,
    mut phase: u32,
) -> (usize, u32) {
    let mut in_pos = 0_usize;
    let out_pairs = out.as_chunks_mut::<2>().0;
    if up == 1 {
        let h = &coeffs[..taps];
        let (chunks2, rem) = out_pairs.as_chunks_mut::<2>();
        for two in chunks2 {
            let p0 = in_pos;
            let p1 = p0 + step_whole;
            let [l0, r0, l1, r1] = dot_f32_x4_shared(
                simd,
                &hist_l[p0..p0 + taps],
                &hist_r[p0..p0 + taps],
                &hist_l[p1..p1 + taps],
                &hist_r[p1..p1 + taps],
                h,
            );
            two[0] = [l0, r0];
            two[1] = [l1, r1];
            in_pos = p1 + step_whole;
        }
        for pair in rem {
            let (l, r) = dot_f32_stereo(
                simd,
                &hist_l[in_pos..in_pos + taps],
                &hist_r[in_pos..in_pos + taps],
                h,
            );
            *pair = [l, r];
            in_pos += step_whole;
        }
        return (in_pos, 0);
    }
    for pair in out_pairs {
        let coeff_off = (phase as usize) * taps;
        let (l, r) = dot_f32_stereo(
            simd,
            &hist_l[in_pos..in_pos + taps],
            &hist_r[in_pos..in_pos + taps],
            &coeffs[coeff_off..coeff_off + taps],
        );
        pair[0] = l;
        pair[1] = r;
        in_pos += step_whole;
        phase += step_rem;
        if phase >= up {
            phase -= up;
            in_pos += 1;
        }
    }
    (in_pos, phase)
}

/// Streaming resampler using pass-through, `fearless_simd` polyphase FIR, or `rubato` fallback.
pub enum StreamingResampler {
    PassThrough,
    Polyphase(Box<PolyphaseResampler>),
    Rubato {
        resampler: Box<dyn Resampler<f32>>,
        channels: usize,
        input_fifo: SampleFifo,
        output_chunk: Vec<f32>,
    },
}

impl StreamingResampler {
    pub fn new(
        in_rate_hz: u32,
        out_rate_hz: u32,
        channels: usize,
        level: Level,
    ) -> Result<Self, TranscodeError> {
        if in_rate_hz == out_rate_hz {
            return Ok(Self::PassThrough);
        }
        if let Some(poly) = PolyphaseResampler::try_new(in_rate_hz, out_rate_hz, channels, level) {
            return Ok(Self::Polyphase(Box::new(poly)));
        }

        let resampler: Box<dyn Resampler<f32>> = match Fft::<f32>::new(
            in_rate_hz as usize,
            out_rate_hz as usize,
            RESAMPLER_CHUNK_FRAMES,
            channels,
            FixedSync::Input,
        ) {
            Ok(fft) => Box::new(fft),
            Err(_) => {
                let ratio = f64::from(out_rate_hz) / f64::from(in_rate_hz);
                let params = SincInterpolationParameters::new(128, WindowFunction::Blackman2)
                    .oversampling_factor(128)
                    .interpolation(SincInterpolationType::Linear);
                let sinc = Async::<f32>::new_sinc(
                    ratio,
                    1.1,
                    &params,
                    RESAMPLER_CHUNK_FRAMES,
                    channels,
                    FixedAsync::Input,
                )
                .map_err(|err| {
                    TranscodeError::InvalidConfig(format!("rubato init failed: {err}"))
                })?;
                Box::new(sinc)
            }
        };

        let in_frames = resampler.input_frames_max();
        let out_frames = resampler.output_frames_max();
        Ok(Self::Rubato {
            resampler,
            channels,
            input_fifo: SampleFifo::with_capacity(in_frames * channels * 2),
            output_chunk: vec![0.0_f32; out_frames * channels],
        })
    }

    pub fn reset(&mut self) {
        match self {
            Self::PassThrough => {}
            Self::Polyphase(poly) => poly.reset(),
            Self::Rubato {
                resampler,
                input_fifo,
                ..
            } => {
                resampler.reset();
                input_fifo.clear();
            }
        }
    }

    pub fn process(
        &mut self,
        input: &[f32],
        output: &mut SampleFifo,
    ) -> Result<(), TranscodeError> {
        if input.is_empty() {
            return Ok(());
        }
        match self {
            Self::PassThrough => output.push_slice(input),
            Self::Polyphase(poly) => poly.process(input, output),
            Self::Rubato {
                resampler,
                channels,
                input_fifo,
                output_chunk,
            } => {
                let ch = *channels;
                input_fifo.push_slice(input);
                input_fifo.trim_to_max(MAX_RUBATO_QUEUE_SAMPLES, ch);

                loop {
                    let needed_frames = resampler.input_frames_next();
                    let needed_samples = needed_frames * ch;
                    if input_fifo.len() < needed_samples {
                        break;
                    }
                    let out_cap_frames = resampler.output_frames_max();
                    let out_cap_samples = out_cap_frames * ch;
                    if output_chunk.len() < out_cap_samples {
                        output_chunk.resize(out_cap_samples, 0.0);
                    }

                    let in_adapter = InterleavedSlice::new(
                        &input_fifo.as_slice()[..needed_samples],
                        ch,
                        needed_frames,
                    )
                    .map_err(|err| {
                        TranscodeError::Encode(format!("rubato input adapter: {err}"))
                    })?;
                    let mut out_adapter = InterleavedSlice::new_mut(
                        &mut output_chunk[..out_cap_samples],
                        ch,
                        out_cap_frames,
                    )
                    .map_err(|err| {
                        TranscodeError::Encode(format!("rubato output adapter: {err}"))
                    })?;

                    let (_used_in, produced_out) = resampler
                        .process_into_buffer(&in_adapter, &mut out_adapter, None)
                        .map_err(|err| {
                            TranscodeError::Encode(format!("rubato resample failed: {err}"))
                        })?;
                    input_fifo.consume(needed_samples);
                    output.push_slice(&output_chunk[..produced_out * ch]);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn test_levels() -> Vec<Level> {
        let mut levels = vec![simd::detect_level()];
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            let d = simd::detect_level();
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

    fn fit_tone_snr_db(out: &[f32], freq: f64, sr: f64) -> (f64, f64) {
        let s0 = out.len() / 4;
        let s1 = 3 * out.len() / 4;
        let (mut cc, mut ss, mut cs, mut yc, mut ys) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (i, &sample) in out.iter().enumerate().take(s1).skip(s0) {
            let ph = TAU * freq * (i as f64) / sr;
            let (s, c) = ph.sin_cos();
            let y = f64::from(sample);
            cc = c.mul_add(c, cc);
            ss = s.mul_add(s, ss);
            cs = c.mul_add(s, cs);
            yc = y.mul_add(c, yc);
            ys = y.mul_add(s, ys);
        }
        let det = cc.mul_add(ss, -(cs * cs));
        let a = ss.mul_add(yc, -(cs * ys)) / det;
        let b = cc.mul_add(ys, -(cs * yc)) / det;
        let amp = a.hypot(b);
        let (mut sig_pow, mut err_pow) = (0.0, 0.0);
        for (i, &sample) in out.iter().enumerate().take(s1).skip(s0) {
            let ph = TAU * freq * (i as f64) / sr;
            let (s, c) = ph.sin_cos();
            let est = a.mul_add(c, b * s);
            let err = f64::from(sample) - est;
            sig_pow = est.mul_add(est, sig_pow);
            err_pow = err.mul_add(err, err_pow);
        }
        let snr = if err_pow > 1e-30 {
            10.0 * (sig_pow / err_pow).log10()
        } else {
            200.0
        };
        (20.0 * amp.log10(), snr)
    }

    #[test]
    fn polyphase_achieves_high_snr_flat_passband_and_stopband_rejection() {
        let pairs = [
            (8_000_u32, 16_000_u32),
            (8_000, 24_000),
            (8_000, 48_000),
            (48_000, 16_000),
            (48_000, 8_000),
            (44_100, 48_000),
            (48_000, 44_100),
            (44_100, 16_000),
            (32_000, 48_000),
            (22_050, 24_000),
        ];
        for (in_r, out_r) in pairs {
            let nyq = 0.5 * f64::from(in_r.min(out_r));
            let tone = 0.25 * nyq;
            let n_in = (in_r / 2) as usize;
            let input: Vec<f32> = (0..n_in)
                .map(|i| (TAU * tone * (i as f64) / f64::from(in_r)).sin() as f32)
                .collect();

            let mut resampler = PolyphaseResampler::try_new(in_r, out_r, 1, simd::detect_level())
                .expect("standard ratio supported");
            let mut fifo = SampleFifo::with_capacity(out_r as usize);
            // Feed in odd-sized chunks to test streaming continuity.
            for chunk in input.chunks(137) {
                resampler.process(chunk, &mut fifo);
            }
            let (gain_db, snr_db) = fit_tone_snr_db(fifo.as_slice(), tone, f64::from(out_r));
            assert!(
                gain_db.abs() < 0.02,
                "{in_r}->{out_r} passband gain error {gain_db:.4} dB"
            );
            assert!(snr_db > 92.0, "{in_r}->{out_r} SNR too low: {snr_db:.1} dB");

            if in_r > out_r {
                let stop_freq = 1.15 * nyq;
                if stop_freq < 0.49 * f64::from(in_r) {
                    resampler.reset();
                    fifo.clear();
                    let stop_in: Vec<f32> = (0..n_in)
                        .map(|i| (TAU * stop_freq * (i as f64) / f64::from(in_r)).sin() as f32)
                        .collect();
                    resampler.process(&stop_in, &mut fifo);
                    let out = fifo.as_slice();
                    let mid = &out[out.len() / 4..3 * out.len() / 4];
                    let rms = (mid
                        .iter()
                        .map(|&v| f64::from(v) * f64::from(v))
                        .sum::<f64>()
                        / (mid.len() as f64))
                        .sqrt();
                    let stop_db = 20.0 * (rms / 0.5_f64.sqrt() + 1e-15).log10();
                    assert!(
                        stop_db < -90.0,
                        "{in_r}->{out_r} stopband attenuation {stop_db:.1} dB"
                    );
                }
            }
        }
    }

    #[test]
    fn polyphase_matches_across_simd_levels_and_chunking_for_mono_and_stereo() {
        for &(in_r, out_r, ch) in &[
            (8_000_u32, 16_000_u32, 1_usize),
            (48_000, 16_000, 2),
            (44_100, 48_000, 1),
            (44_100, 16_000, 2),
        ] {
            let frames = (in_r / 10) as usize;
            let mut input = Vec::with_capacity(frames * ch);
            for i in 0..frames {
                let t = (i as f64) / f64::from(in_r);
                input.push((TAU * 440.0 * t).sin() as f32);
                if ch == 2 {
                    input.push((TAU * 880.0 * t).cos() as f32);
                }
            }

            let mut baseline_resampler =
                PolyphaseResampler::try_new(in_r, out_r, ch, Level::baseline()).unwrap();
            let mut baseline_out = SampleFifo::with_capacity(frames * ch * 2);
            baseline_resampler.process(&input, &mut baseline_out);

            for level in test_levels() {
                let mut r = PolyphaseResampler::try_new(in_r, out_r, ch, level).unwrap();
                let mut out = SampleFifo::with_capacity(frames * ch * 2);
                for chunk in input.chunks(73 * ch) {
                    r.process(chunk, &mut out);
                }
                assert_eq!(
                    out.as_slice().len(),
                    baseline_out.as_slice().len(),
                    "length mismatch for {in_r}->{out_r} ch={ch} on {level:?}"
                );
                let max_diff = out
                    .as_slice()
                    .iter()
                    .zip(baseline_out.as_slice())
                    .map(|(&a, &b)| (a - b).abs())
                    .fold(0.0_f32, f32::max);
                assert!(
                    max_diff < 1e-6,
                    "SIMD parity diff {max_diff} for {in_r}->{out_r} ch={ch} on {level:?}"
                );
            }
        }
    }

    #[test]
    fn exotic_ratio_falls_back_to_rubato() {
        let r = StreamingResampler::new(44_100, 47_999, 1, simd::detect_level()).unwrap();
        assert!(matches!(r, StreamingResampler::Rubato { .. }));
    }

    #[test]
    fn polyphase_preserves_unity_dc_gain_and_matches_c_reference() {
        for &(in_r, out_r) in &[(8_000_u32, 16_000_u32), (48_000, 16_000), (44_100, 48_000)] {
            let mut r = PolyphaseResampler::try_new(in_r, out_r, 1, simd::detect_level()).unwrap();
            let dc = vec![1.0_f32; 1_024];
            let mut out = SampleFifo::with_capacity(2_048);
            r.process(&dc, &mut out);
            let s = out.as_slice();
            for &sample in &s[s.len() / 2..] {
                assert!(
                    (sample - 1.0).abs() < 1e-5,
                    "DC gain drift {sample} for {in_r}->{out_r}"
                );
            }
        }

        let Some(ref_path) = std::env::var_os("RESAMPLER_C_REF_BIN") else {
            return;
        };
        let bytes = std::fs::read(&ref_path).expect("read C resampler reference binary");
        let mut cursor = 0_usize;
        let read_u32 = |c: &mut usize| -> u32 {
            let v = u32::from_le_bytes(bytes[*c..*c + 4].try_into().unwrap());
            *c += 4;
            v
        };
        let read_f32s = |c: &mut usize, n: usize| -> Vec<f32> {
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(f32::from_le_bytes(bytes[*c..*c + 4].try_into().unwrap()));
                *c += 4;
            }
            out
        };
        let read_f64s = |c: &mut usize, n: usize| -> Vec<f64> {
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(f64::from_le_bytes(bytes[*c..*c + 8].try_into().unwrap()));
                *c += 8;
            }
            out
        };

        let n_pairs = read_u32(&mut cursor);
        for _ in 0..n_pairs {
            let in_r = read_u32(&mut cursor);
            let out_r = read_u32(&mut cursor);
            let imp_in_len = read_u32(&mut cursor) as usize;
            let imp_out_len = read_u32(&mut cursor) as usize;
            let ref_imp = read_f64s(&mut cursor, imp_out_len);
            let tone_in_len = read_u32(&mut cursor) as usize;
            let tone_out_len = read_u32(&mut cursor) as usize;
            let tone_in = read_f32s(&mut cursor, tone_in_len);
            let ref_tone = read_f64s(&mut cursor, tone_out_len);

            let mut imp_in = vec![0.0_f32; imp_in_len];
            imp_in[64] = 1.0;

            for level in test_levels() {
                let mut r = PolyphaseResampler::try_new(in_r, out_r, 1, level).unwrap();
                let mut got_imp = SampleFifo::with_capacity(imp_out_len);
                r.process(&imp_in, &mut got_imp);
                assert_eq!(got_imp.len(), imp_out_len, "{in_r}->{out_r} impulse len");
                let imp_max_err = got_imp
                    .as_slice()
                    .iter()
                    .zip(&ref_imp)
                    .map(|(&a, &b)| (f64::from(a) - b).abs())
                    .fold(0.0_f64, f64::max);
                assert!(
                    imp_max_err < 1e-6,
                    "{in_r}->{out_r} impulse err {imp_max_err:.3e} on {level:?}"
                );

                r.reset();
                let mut got_tone = SampleFifo::with_capacity(tone_out_len);
                for chunk in tone_in.chunks(113) {
                    r.process(chunk, &mut got_tone);
                }
                assert_eq!(got_tone.len(), tone_out_len, "{in_r}->{out_r} tone len");
                let tone_max_err = got_tone
                    .as_slice()
                    .iter()
                    .zip(&ref_tone)
                    .map(|(&a, &b)| (f64::from(a) - b).abs())
                    .fold(0.0_f64, f64::max);
                assert!(
                    tone_max_err < 1e-6,
                    "{in_r}->{out_r} multi-tone err {tone_max_err:.3e} on {level:?}"
                );
            }
        }
        assert_eq!(cursor, bytes.len());
    }
}
