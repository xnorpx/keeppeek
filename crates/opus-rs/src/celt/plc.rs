//! CELT packet loss concealment, ported from libopus `celt_decode_lost`
//! (`celt/celt_decoder.c`, float build).
//!
//! The first lost frames after two good ones repeat the last pitch period
//! through an LPC filter, fading with the decay the signal already had
//! ("periodic" concealment). Longer losses, a decoder just reset, and hybrid
//! frames (which conceal only the bands above SILK) fill the bands with noise
//! at the last energies, decaying towards the background ("noise"
//! concealment). The next decoded frame folds the concealed overlap back so it
//! blends with its MDCT.

use super::{
    COMBFILTER_MINPERIOD, CeltDecoder, DECODE_BUFFER_SIZE, PcmLayout, comb_filter,
    comb_filter_inplace,
};
use crate::bands::{celt_lcg_rand, denormalise_bands, log2amp, renormalise_vector};
use crate::celt_lpc::{autocorr, lpc as celt_lpc};
use crate::pitch::{pitch_downsample, pitch_search, xcorr_kernel};

#[cfg(not(feature = "std"))]
use crate::compat::Math;

/// No frame yet, or a reset.
pub(super) const FRAME_NONE: u8 = 0;
/// Last frame decoded normally.
pub(super) const FRAME_NORMAL: u8 = 1;
/// Last frame concealed with noise.
const FRAME_PLC_NOISE: u8 = 2;
/// Last frame concealed by pitch repetition.
const FRAME_PLC_PERIODIC: u8 = 3;

const PLC_PITCH_LAG_MAX: usize = 720;
const PLC_PITCH_LAG_MIN: usize = 100;
const MAX_PERIOD: usize = 1024;
/// Order of the concealment LPC filter (`CELT_LPC_ORDER`).
pub(super) const LPC_ORDER: usize = 24;

impl CeltDecoder {
    /// Conceal one lost frame of `frame_size` samples at the API rate into
    /// planar `pcm` (`celt_decode_lost` plus deemphasis), from band
    /// `start_band` (17 in hybrid mode) to the last decoded frame's end band.
    ///
    /// Returns `frame_size`, or 0 for a frame size CELT does not have.
    pub fn decode_lost(&mut self, frame_size: usize, pcm: &mut [f32], start_band: usize) -> usize {
        self.decode_lost_into(frame_size, pcm, start_band, PcmLayout::Planar, None)
    }

    /// [`Self::decode_lost`] with the output written as `layout` says and
    /// the deep PLC state of the Opus decoder (libopus passes `lpcnet` to
    /// `celt_decode_lost`).
    pub(crate) fn decode_lost_into(
        &mut self,
        frame_size: usize,
        pcm: &mut [f32],
        start_band: usize,
        layout: PcmLayout,
        lpcnet: crate::silk::plc::DeepPlc<'_>,
    ) -> usize {
        let mode = self.mode;
        let n = frame_size * self.downsample;
        let Some(lm) = (0..=mode.max_lm).find(|&lm| mode.short_mdct_size << lm == n) else {
            return 0;
        };
        let cc = self.channels;
        if pcm.len() < frame_size * cc {
            return 0;
        }

        let periodic = self.plc_duration < 40 && start_band == 0 && !self.skip_plc;
        let frame_type = if periodic {
            FRAME_PLC_PERIODIC
        } else {
            FRAME_PLC_NOISE
        };
        if frame_type == FRAME_PLC_NOISE {
            self.conceal_noise(n, lm, start_band, self.end_band);
        } else {
            self.conceal_periodic(n, frame_type, lpcnet);
        }
        self.loss_duration = (self.loss_duration + (1 << lm)).min(10_000);
        self.plc_duration = (self.plc_duration + (1 << lm)).min(10_000);
        self.last_frame_type = frame_type;

        self.deemphasis(n, pcm, layout);
        frame_size
    }

    /// Noise concealment: random spectra at decaying band energies.
    fn conceal_noise(&mut self, n: usize, lm: usize, start: usize, end: usize) {
        let mode = self.mode;
        let nb = mode.nb_ebands;
        let overlap = mode.overlap;
        let cc = self.channels;
        let mem_len = DECODE_BUFFER_SIZE + overlap;
        let end = end.min(nb).max(start);
        let eff_end = end.min(mode.eff_ebands).max(start);
        for c in 0..cc {
            let base = c * mem_len;
            self.decode_mem.copy_within(base + n..base + mem_len, base);
        }
        if self.prefilter_and_fold {
            for c in 0..cc {
                self.fold_overlap(c, n);
            }
        }

        // 3 dB per 20 ms, and on the first noise frame the decay the
        // periodic or neural concealment before it skipped.
        let mut decay = (1 << lm) as f32 * 0.0625;
        if self.last_frame_type != FRAME_PLC_NOISE {
            decay += 1f32.max(self.loss_duration.min(160) as f32 * 0.0625);
        }
        for c in 0..cc {
            for i in start..end {
                let e = &mut self.old_band_e[c * nb + i];
                *e = self.background_log_e[c * nb + i].max(*e - decay);
            }
        }

        let mut seed = self.rng;
        let x = &mut self.w_x[..n * cc];
        x.fill(0.0);
        for c in 0..cc {
            for i in start..eff_end {
                let b0 = n * c + ((mode.e_bands[i] as usize) << lm);
                let blen = ((mode.e_bands[i + 1] - mode.e_bands[i]) as usize) << lm;
                for v in &mut x[b0..b0 + blen] {
                    seed = celt_lcg_rand(seed);
                    *v = ((seed as i32) >> 20) as f32;
                }
                renormalise_vector(&mut x[b0..b0 + blen], blen, 1.0, self.arch);
            }
        }
        self.rng = seed;

        let band_amp = &mut self.w_band_amp[..nb * cc];
        log2amp(mode, nb, band_amp, &self.old_band_e, cc);
        let freq = &mut self.w_freq[..n * cc];
        freq.fill(0.0);
        denormalise_bands(mode, x, freq, band_amp, start, eff_end, cc, 1 << lm);
        if self.downsample > 1 {
            let bound = n / self.downsample;
            for c in 0..cc {
                freq[c * n + bound..(c + 1) * n].fill(0.0);
            }
        }
        let out_syn = DECODE_BUFFER_SIZE - n;
        for c in 0..cc {
            let out = c * mem_len + out_syn;
            mode.mdct.backward(
                &self.w_freq[c * n..],
                &mut self.decode_mem[out..],
                mode.window,
                overlap,
                mode.max_lm - lm,
                1,
            );
        }

        // Run the postfilter with the last parameters.
        self.prefilter_period = self.prefilter_period.max(COMBFILTER_MINPERIOD);
        self.prefilter_period_old = self.prefilter_period_old.max(COMBFILTER_MINPERIOD);
        self.postfilter_pitch = self.postfilter_pitch.max(COMBFILTER_MINPERIOD);
        let short = mode.short_mdct_size;
        for c in 0..cc {
            let mem = &mut self.decode_mem[c * mem_len..(c + 1) * mem_len];
            comb_filter_inplace(
                mem,
                out_syn,
                self.prefilter_period_old,
                self.prefilter_period,
                short,
                self.prefilter_gain_old,
                self.prefilter_gain,
                self.prefilter_tapset_old,
                self.prefilter_tapset,
                mode.window,
                overlap,
                self.arch,
            );
            if lm != 0 {
                comb_filter_inplace(
                    mem,
                    out_syn + short,
                    self.prefilter_period,
                    self.prefilter_period,
                    n - short,
                    self.prefilter_gain,
                    self.prefilter_gain,
                    self.prefilter_tapset,
                    self.prefilter_tapset,
                    mode.window,
                    overlap,
                    self.arch,
                );
            }
        }
        self.prefilter_period_old = self.prefilter_period;
        self.prefilter_gain_old = self.prefilter_gain;
        self.prefilter_tapset_old = self.prefilter_tapset;
        self.prefilter_and_fold = false;
        // Do not repeat the pitch again until two packets arrive in a row.
        self.skip_plc = true;
    }

    /// Periodic concealment: repeat the last pitch period through the LPC
    /// filter of the signal before the loss.
    fn conceal_periodic(
        &mut self,
        n: usize,
        frame_type: u8,
        lpcnet: crate::silk::plc::DeepPlc<'_>,
    ) {
        let mode = self.mode;
        let overlap = mode.overlap;
        let window = mode.window;
        let cc = self.channels;
        let mem_len = DECODE_BUFFER_SIZE + overlap;
        let _ = (frame_type, lpcnet);
        let first = self.last_frame_type != FRAME_PLC_PERIODIC;
        let (pitch_index, fade) = if first {
            let pitch = self.plc_pitch_search();
            self.last_pitch_index = pitch;
            (pitch, 1.0f32)
        } else {
            // Fade once a whole pitch period is concealed.
            let concealed = self.plc_duration as usize * mode.short_mdct_size;
            let fade = if concealed >= self.last_pitch_index {
                0.8
            } else {
                1.0
            };
            (self.last_pitch_index, fade)
        };
        // Excitation of two pitch periods, to see whether the signal
        // decays, and at least MAX_PERIOD to look for pitch multiples.
        let exc_length = MAX_PERIOD.max(2 * pitch_index);
        // sig[i] here is libopus's sig[i - CELT_LPC_ORDER].
        let mut sig = [0.0f32; 2 * PLC_PITCH_LAG_MAX + LPC_ORDER];
        let sig = &mut sig[..exc_length + LPC_ORDER];
        let mut exc = [0.0f32; 2 * PLC_PITCH_LAG_MAX];
        let exc = &mut exc[..exc_length];
        // After a decoded frame, the extrapolation completes its folded
        // right overlap.
        let unfold = self.last_frame_type == FRAME_NORMAL;
        let pf = self.postfilter();

        for c in 0..cc {
            let mut pitch_index = pitch_index;
            let buf = &mut self.decode_mem[c * mem_len..(c + 1) * mem_len];
            let lpc = &mut self.plc_lpc[c * LPC_ORDER..(c + 1) * LPC_ORDER];
            sig.copy_from_slice(
                &buf[DECODE_BUFFER_SIZE - exc_length - LPC_ORDER..DECODE_BUFFER_SIZE],
            );

            if first {
                // LPC of the last MAX_PERIOD samples, to work in the excitation domain.
                let mut ac = [0.0f32; LPC_ORDER + 1];
                autocorr(
                    &sig[LPC_ORDER + exc_length - MAX_PERIOD..],
                    &mut ac,
                    Some(window),
                    overlap,
                    LPC_ORDER,
                    MAX_PERIOD,
                    self.arch,
                );
                // A noise floor of -40 dB, and lag windowing for a stable recursion.
                ac[0] *= 1.0001;
                for (i, a) in ac.iter_mut().enumerate().skip(1) {
                    *a = (*a * (0.008 * 0.008) * i as f32).mul_add(-(i as f32), *a);
                }
                lpc.fill(0.0);
                celt_lpc(lpc, &ac, LPC_ORDER);
            }

            // The excitation: sig whitened (libopus celt_fir with history:
            // xcorr_kernel on groups of four outputs, the rest in order).
            let rnum: [f32; LPC_ORDER] = core::array::from_fn(|j| lpc[LPC_ORDER - 1 - j]);
            let groups = exc.len() & !3;
            for (i, out) in exc[..groups].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let i = 4 * i;
                let sum = core::array::from_fn(|k| sig[LPC_ORDER + i + k]);
                let sum = match self.arch {
                    crate::Arch::Scalar => xcorr_kernel::<4, false>(&rnum, &sig[i..], sum),
                    _ => xcorr_kernel::<4, true>(&rnum, &sig[i..], sum),
                };
                out.copy_from_slice(&sum);
            }
            for (i, out) in exc.iter_mut().enumerate().skip(groups) {
                let mut sum = sig[LPC_ORDER + i];
                for (j, &r) in rnum.iter().enumerate() {
                    sum = f32::mul_add(r, sig[i + j], sum);
                }
                *out = sum;
            }
            // 1 plus the energy of the pitch period of exc at `from`.
            let energy = |from: usize| {
                exc[from..from + pitch_index]
                    .iter()
                    .fold(1.0f32, |e, &x| f32::mul_add(x, x, e))
            };

            // How fast the waveform decays, so concealment adds no energy,
            // measured on the first lost frame and kept for the next ones.
            // (The float build's SHR32 is a no-op: no halving of E1.)
            if first {
                let e1 = energy(exc_length - pitch_index);
                let e2 = energy(exc_length - 2 * pitch_index);
                self.plc_decay[c] = (e1.min(e2) / e2).sqrt();
            }
            let decay = self.plc_decay[c];

            // Repeat the largest multiple of the pitch period whose periods
            // all stay within 6 dB of the last one, so a short period does
            // not repeat many times.
            let e0 = energy(exc_length - pitch_index);
            let k_max = exc_length / pitch_index;
            let k = (2..=k_max)
                .find(|&k| {
                    let ek = energy(exc_length - k * pitch_index);
                    ek < 0.25 * e0 || e0 < 0.25 * ek
                })
                .unwrap_or(k_max + 1);
            pitch_index *= k - 1;

            // Make room for the new frame, keeping the folded overlap.
            let mut old_overlap = [0.0f32; 64];
            if unfold {
                old_overlap[..overlap / 2]
                    .copy_from_slice(&buf[DECODE_BUFFER_SIZE..DECODE_BUFFER_SIZE + overlap / 2]);
            }
            buf.copy_within(n..DECODE_BUFFER_SIZE, 0);

            // Extrapolate one period at a time, each one decayed further.
            let extrapolation_offset = exc_length - pitch_index;
            let extrapolation_len = n + overlap;
            let mut attenuation = fade * decay;
            let mut s1 = 0.0f32;
            let mut j = 0usize;
            for i in 0..extrapolation_len {
                if j >= pitch_index {
                    j -= pitch_index;
                    attenuation *= decay;
                }
                buf[DECODE_BUFFER_SIZE - n + i] = attenuation * exc[extrapolation_offset + j];
                // Expected energy of the attenuated signal whose excitation
                // is copied.
                let tmp = attenuation * sig[LPC_ORDER + extrapolation_offset + j];
                s1 = f32::mul_add(tmp, tmp, s1);
                j += 1;
            }

            // Back to the signal domain, continuing from the last decoded samples.
            let mut lpc_mem = [0.0f32; LPC_ORDER];
            for (i, m) in lpc_mem.iter_mut().enumerate() {
                *m = buf[DECODE_BUFFER_SIZE - n - 1 - i];
            }
            let out = &mut buf[DECODE_BUFFER_SIZE - n..DECODE_BUFFER_SIZE - n + extrapolation_len];
            celt_iir(out, lpc, &lpc_mem, self.arch);

            // Attenuate a synthesis louder than what it copies; drop an
            // explosion (written to also catch a NaN, as libopus does).
            let s2: f32 = out.iter().map(|v| v * v).sum();
            if s1.partial_cmp(&(0.2 * s2)) != Some(core::cmp::Ordering::Greater) {
                out.fill(0.0);
            } else if s1 < s2 {
                let ratio = ((s1 + 1.0) / (s2 + 1.0)).sqrt();
                for (i, v) in out.iter_mut().enumerate() {
                    let g = if i < overlap {
                        window[i].mul_add(-(1.0 - ratio), 1.0)
                    } else {
                        ratio
                    };
                    *v *= g;
                }
            }

            if unfold {
                // Unfold the old overlap with the TDAC complement of the
                // extrapolation, both before the postfilter.
                let x0 = DECODE_BUFFER_SIZE - n;
                let mut etmp = [0.0f32; 128];
                comb_filter(
                    &mut etmp,
                    buf,
                    0,
                    x0,
                    pf.period_old,
                    pf.period_old,
                    overlap,
                    -pf.gain_old,
                    -pf.gain_old,
                    pf.tapset_old,
                    pf.tapset_old,
                    &[],
                    0,
                    self.arch,
                );
                for i in 0..overlap / 2 {
                    let (w1, w2) = (window[i], window[overlap - 1 - i]);
                    let x2 = old_overlap[i];
                    let x1 = f32::mul_add(w1, -etmp[i], w2 * etmp[overlap - 1 - i]);
                    buf[x0 + i] = f32::mul_add(w1, -x1, w2 * x2);
                    buf[x0 + overlap - 1 - i] = f32::mul_add(w2, x1, w1 * x2);
                }
                comb_filter_inplace(
                    buf,
                    x0,
                    pf.period_old,
                    pf.period_old,
                    overlap,
                    pf.gain_old,
                    pf.gain_old,
                    pf.tapset_old,
                    pf.tapset_old,
                    &[],
                    0,
                    self.arch,
                );
            }
        }
        self.prefilter_and_fold = true;
    }

    /// Pitch of the decoded history (`celt_plc_pitch_search`).
    fn plc_pitch_search(&self) -> usize {
        let mem_len = DECODE_BUFFER_SIZE + self.mode.overlap;
        let mut lp = [0.0f32; DECODE_BUFFER_SIZE >> 1];
        let channels: [&[f32]; 2] = [
            &self.decode_mem[..mem_len],
            &self.decode_mem[mem_len.min(self.decode_mem.len())..],
        ];
        // `pitch_downsample` ends with the whitening FIR (libopus
        // pitch.c:192-229), so no extra whitening happens before
        // `pitch_search` (`celt_plc_pitch_search` has none).
        pitch_downsample(
            &channels[..self.channels],
            &mut lp,
            DECODE_BUFFER_SIZE >> 1,
            self.channels,
            2,
            self.arch,
        );
        let pitch = pitch_search(
            &lp[PLC_PITCH_LAG_MAX >> 1..],
            &lp,
            DECODE_BUFFER_SIZE - PLC_PITCH_LAG_MAX,
            PLC_PITCH_LAG_MAX - PLC_PITCH_LAG_MIN,
            self.arch,
        );
        PLC_PITCH_LAG_MAX - pitch
    }

    /// The postfilter parameters, old and current.
    pub(super) const fn postfilter(&self) -> Postfilter {
        Postfilter {
            period_old: self.prefilter_period_old,
            period: self.prefilter_period,
            gain_old: self.prefilter_gain_old,
            gain: self.prefilter_gain,
            tapset_old: self.prefilter_tapset_old,
            tapset: self.prefilter_tapset,
        }
    }

    /// Fold the concealed overlap of channel `c`, whose decode memory is
    /// already shifted by `n` (`prefilter_and_fold`).
    fn fold_overlap(&mut self, c: usize, n: usize) {
        let mem_len = DECODE_BUFFER_SIZE + self.mode.overlap;
        let pf = self.postfilter();
        prefilter_and_fold(
            &mut self.decode_mem[c * mem_len..(c + 1) * mem_len],
            n,
            &pf,
            self.mode.window,
            self.mode.overlap,
            self.arch,
        );
    }

    /// Keep the energy prediction of the first frame after a loss from
    /// jumping up: continue a falling trend, or take the lowest recent energy
    /// (the `loss_duration` branch of `celt_decode_with_ec`).
    pub(super) fn make_energy_prediction_safe(&mut self, start: usize, end: usize, lm: usize) {
        let nb = self.mode.nb_ebands;
        let missing = (self.loss_duration >> lm).min(10) as f32;
        // Shorter frames fluctuate more: play it safe.
        let safety = match lm {
            0 => 1.5,
            1 => 0.5,
            _ => 0.0,
        };
        for c in 0..2 {
            for i in start..end {
                let k = c * nb + i;
                let (e0, e1, e2) = (self.old_band_e[k], self.old_band_e2[k], self.old_band_e3[k]);
                self.old_band_e[k] = if e0 < e1.max(e2) {
                    let slope = (e1 - e0).max(0.5 * (e2 - e0)).min(2.0);
                    (e0 - ((1.0 + missing) * slope).max(0.0)).max(-20.0)
                } else {
                    e0.min(e1).min(e2)
                } - safety;
            }
        }
    }
}

/// Postfilter parameters, old and current (`postfilter_*` in libopus).
#[derive(Clone, Copy)]
pub(super) struct Postfilter {
    period_old: usize,
    period: usize,
    gain_old: f32,
    gain: f32,
    tapset_old: i32,
    tapset: i32,
}

/// Undo the postfilter on a concealed overlap and simulate TDAC on it, so it
/// blends with the next MDCT (`prefilter_and_fold`). `mem` is one channel's
/// decode memory, already shifted by `n`.
pub(super) fn prefilter_and_fold(
    mem: &mut [f32],
    n: usize,
    pf: &Postfilter,
    window: &[f32],
    overlap: usize,
    arch: crate::Arch,
) {
    let x0 = DECODE_BUFFER_SIZE - n;
    let mut etmp = [0.0f32; 128];
    comb_filter(
        &mut etmp,
        mem,
        0,
        x0,
        pf.period_old,
        pf.period,
        overlap,
        -pf.gain_old,
        -pf.gain,
        pf.tapset_old,
        pf.tapset,
        // libopus passes no window and no overlap: every sample is
        // filtered with the current parameters (celt_decoder.c:606-609).
        &[],
        0,
        arch,
    );
    for i in 0..overlap / 2 {
        mem[x0 + i] = window[overlap - i - 1].mul_add(etmp[i], window[i] * etmp[overlap - 1 - i]);
    }
}

/// libopus `celt_iir` (celt/celt_lpc.c:221-276) at `arch`, in place: `x`
/// filtered by 1/A(z) with `den` and the past outputs `mem` (newest first),
/// in libopus's arithmetic. `y` holds the negated outputs. Outputs come four
/// at a time: [`xcorr_kernel`] sums the history known when the group
/// starts, oldest sample first, then the group's own earlier outputs are
/// added, newest first.
fn celt_iir(x: &mut [f32], den: &[f32], mem: &[f32; LPC_ORDER], arch: crate::Arch) {
    const ORD: usize = LPC_ORDER;
    let n = x.len();
    let rden: [f32; ORD] = core::array::from_fn(|i| den[ORD - i - 1]);
    let mut y = [0.0f32; ORD + MAX_PERIOD + 2 * 120];
    for i in 0..ORD {
        y[i] = -mem[ORD - i - 1];
    }
    let mut i = 0;
    while i + 3 < n {
        let sum = [x[i], x[i + 1], x[i + 2], x[i + 3]];
        let mut sum = match arch {
            crate::Arch::Scalar => xcorr_kernel::<4, false>(&rden, &y[i..], sum),
            _ => xcorr_kernel::<4, true>(&rden, &y[i..], sum),
        };
        y[i + ORD] = -sum[0];
        sum[1] = f32::mul_add(y[i + ORD], den[0], sum[1]);
        y[i + ORD + 1] = -sum[1];
        sum[2] = f32::mul_add(y[i + ORD + 1], den[0], sum[2]);
        sum[2] = f32::mul_add(y[i + ORD], den[1], sum[2]);
        y[i + ORD + 2] = -sum[2];
        sum[3] = f32::mul_add(y[i + ORD + 2], den[0], sum[3]);
        sum[3] = f32::mul_add(y[i + ORD + 1], den[1], sum[3]);
        sum[3] = f32::mul_add(y[i + ORD], den[2], sum[3]);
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
