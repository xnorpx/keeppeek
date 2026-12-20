// Symphonia
// Copyright (c) 2019-2026 The Project Symphonia Developers.
//
// Previous Author: Kostya Shishkov <kostya.shiskov@gmail.com>
//
// This source file includes code originally written for the NihAV
// project. With the author's permission, it has been relicensed for,
// and ported to the Symphonia project.
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use fearless_simd::{Level, dispatch, f32x4, prelude::*};

use crate::aac::common::*;
use crate::aac::dsp;
use crate::aac::ics;
use crate::audio::AudioBuffer;
use crate::errors::{Result, decode_error};
use crate::io::BitReaderLtr;
use crate::mpeg_audio::AudioObjectType;

#[derive(Clone)]
pub struct ChannelPair {
    pub is_pair: bool,
    pub channel: usize,
    ms_mask_present: u8,
    ms_used: [[bool; MAX_SFBS]; MAX_WINDOWS],
    ics0: ics::Ics,
    ics1: ics::Ics,
    lcg: Lcg,
}

impl ChannelPair {
    pub const fn new(is_pair: bool, channel: usize, sbinfo: GASubbandInfo) -> Self {
        Self {
            is_pair,
            channel,
            ms_mask_present: 0,
            ms_used: [[false; MAX_SFBS]; MAX_WINDOWS],
            ics0: ics::Ics::new(sbinfo),
            ics1: ics::Ics::new(sbinfo),
            lcg: Lcg::new(0x1f2e3d4c), // Use the same seed as ffmpeg for symphonia-check.
        }
    }

    pub const fn reset(&mut self) {
        self.ics0.reset();
        self.ics1.reset();
    }

    pub fn decode_ga_sce(
        &mut self,
        bs: &mut BitReaderLtr<'_>,
        aot: AudioObjectType,
        level: Level,
    ) -> Result<()> {
        self.ics0.decode(bs, &mut self.lcg, aot, false, level)?;
        Ok(())
    }

    pub fn decode_ga_cpe(
        &mut self,
        bs: &mut BitReaderLtr<'_>,
        aot: AudioObjectType,
        level: Level,
    ) -> Result<()> {
        let common_window = bs.read_bool()?;

        if common_window {
            self.ics0.decode_info(bs)?;
            self.ms_mask_present = bs.read_bits_leq32(2)? as u8;

            match self.ms_mask_present {
                0 | 2 => {
                    let is_used = self.ms_mask_present == 2;
                    for g in 0..self.ics0.info.window_groups {
                        self.ms_used[g][..self.ics0.info.max_sfb].fill(is_used);
                    }
                }
                1 => {
                    for g in 0..self.ics0.info.window_groups {
                        for sfb in 0..self.ics0.info.max_sfb {
                            self.ms_used[g][sfb] = bs.read_bool()?;
                        }
                    }
                }
                3 => return decode_error("aac: invalid mid-side mask"),
                _ => unreachable!(),
            }

            self.ics1.info.copy_from_common(&self.ics0.info);
        }

        self.ics0
            .decode(bs, &mut self.lcg, aot, common_window, level)?;
        self.ics1
            .decode(bs, &mut self.lcg, aot, common_window, level)?;

        if common_window && (self.ms_mask_present != 0 || self.ics1.has_intensity()) {
            dispatch!(level, simd => self.apply_joint_stereo_simd(simd));
        }

        Ok(())
    }

    #[inline(always)]
    fn apply_joint_stereo_simd<S: Simd>(&mut self, simd: S) {
        let bands = self.ics0.get_bands();
        let num_windows = self.ics0.info.num_windows;
        let max_sfb = self.ics0.info.max_sfb;
        let mut g = 0usize;

        for w in 0..num_windows {
            if w > 0 && !self.ics0.info.scale_factor_grouping[w - 1] {
                g += 1;
            }
            let win_off = w << 7;

            let mut sfb = 0usize;
            while sfb < max_sfb {
                let start = win_off + bands[sfb];
                let end = win_off + bands[sfb + 1];

                if self.ics1.is_intensity(g, sfb) {
                    let invert = self.ms_mask_present == 1 && self.ms_used[g][sfb];
                    let dir = if self.ics1.get_intensity_dir(g, sfb) {
                        1.0
                    } else {
                        -1.0
                    };
                    let factor = if invert { -1.0 } else { 1.0 };
                    let scale = dir * factor * self.ics1.scales[g][sfb];
                    simd_scale_copy(
                        simd,
                        &self.ics0.coeffs[start..end],
                        &mut self.ics1.coeffs[start..end],
                        scale,
                    );
                    sfb += 1;
                } else if self.ics0.is_noise(g, sfb) || self.ics1.is_noise(g, sfb) {
                    sfb += 1;
                } else if self.ms_used[g][sfb] {
                    // Coalesce adjacent M/S bands so wide SIMD loops run across the full span.
                    let mut run_end_sfb = sfb + 1;
                    while run_end_sfb < max_sfb
                        && self.ms_used[g][run_end_sfb]
                        && !self.ics1.is_intensity(g, run_end_sfb)
                        && !self.ics0.is_noise(g, run_end_sfb)
                        && !self.ics1.is_noise(g, run_end_sfb)
                    {
                        run_end_sfb += 1;
                    }
                    let run_end = win_off + bands[run_end_sfb];
                    simd_mid_side(
                        simd,
                        &mut self.ics0.coeffs[start..run_end],
                        &mut self.ics1.coeffs[start..run_end],
                    );
                    sfb = run_end_sfb;
                } else {
                    sfb += 1;
                }
            }
        }
    }

    pub fn synth_audio(&mut self, dsp: &mut dsp::Dsp, abuf: &mut AudioBuffer, rate_idx: usize) {
        self.ics0.synth_channel(
            dsp,
            rate_idx,
            abuf.plane_mut(self.channel)
                .expect("channel index is valid"),
        );

        if self.is_pair {
            self.ics1.synth_channel(
                dsp,
                rate_idx,
                abuf.plane_mut(self.channel + 1)
                    .expect("channel+1 index is valid"),
            );
        }
    }
}

#[inline(always)]
fn simd_scale_copy<S: Simd>(simd: S, src: &[f32], dst: &mut [f32], scale: f32) {
    debug_assert_eq!(src.len(), dst.len());
    let w = S::f32s::LEN;
    let vs = S::f32s::splat(simd, scale);
    let mut src_chunks = src.chunks_exact(w);
    let mut dst_chunks = dst.chunks_exact_mut(w);
    for (sc, dc) in (&mut src_chunks).zip(&mut dst_chunks) {
        (S::f32s::from_slice(simd, sc) * vs).store_slice(dc);
    }
    let srem = src_chunks.remainder();
    let drem = dst_chunks.into_remainder();
    if !srem.is_empty() {
        let (s4, stail) = srem.as_chunks::<4>();
        let (d4, dtail) = drem.as_chunks_mut::<4>();
        let vs4 = f32x4::splat(simd, scale);
        for (sc, dc) in s4.iter().zip(d4.iter_mut()) {
            (f32x4::from_slice(simd, sc) * vs4).store_slice(dc);
        }
        for (&s, d) in stail.iter().zip(dtail.iter_mut()) {
            *d = s * scale;
        }
    }
}

#[inline(always)]
fn simd_mid_side<S: Simd>(simd: S, mid: &mut [f32], side: &mut [f32]) {
    debug_assert_eq!(mid.len(), side.len());
    let w = S::f32s::LEN;
    let mut m_chunks = mid.chunks_exact_mut(w);
    let mut s_chunks = side.chunks_exact_mut(w);
    for (mc, sc) in (&mut m_chunks).zip(&mut s_chunks) {
        let vm = S::f32s::from_slice(simd, mc);
        let vs = S::f32s::from_slice(simd, sc);
        (vm + vs).store_slice(mc);
        (vm - vs).store_slice(sc);
    }
    let mrem = m_chunks.into_remainder();
    let srem = s_chunks.into_remainder();
    if !mrem.is_empty() {
        let (m4, mtail) = mrem.as_chunks_mut::<4>();
        let (s4, stail) = srem.as_chunks_mut::<4>();
        for (mc, sc) in m4.iter_mut().zip(s4.iter_mut()) {
            let vm = f32x4::from_slice(simd, mc);
            let vs = f32x4::from_slice(simd, sc);
            (vm + vs).store_slice(mc);
            (vm - vs).store_slice(sc);
        }
        for (m, s) in mtail.iter_mut().zip(stail.iter_mut()) {
            let mv = *m;
            let sv = *s;
            *m = mv + sv;
            *s = mv - sv;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simd::test_levels;

    #[test]
    fn joint_stereo_ms_and_is_match_scalar_across_simd_levels() {
        let sbinfo = GASubbandInfo::find(48_000);
        for long_win in [true, false] {
            let bands = if long_win {
                sbinfo.long_bands
            } else {
                sbinfo.short_bands
            };
            let max_sfb = if long_win { 40 } else { 12 };
            let mut base = ChannelPair::new(true, 0, sbinfo);
            base.ms_mask_present = 1;
            base.ics0.info.long_win = long_win;
            base.ics0.info.num_windows = if long_win { 1 } else { 8 };
            base.ics0.info.window_groups = if long_win { 1 } else { 2 };
            base.ics0.info.max_sfb = max_sfb;
            base.ics0.info.scale_factor_grouping =
                [true, true, true, false, true, true, true, false];
            base.ics1.info.copy_from_common(&base.ics0.info);

            for i in 0..1024 {
                base.ics0.coeffs[i] = ((i as f32) * 0.31).sin() * 4.0;
                base.ics1.coeffs[i] = ((i as f32) * 0.47).cos() * 2.0;
            }
            for g in 0..base.ics0.info.window_groups {
                for sfb in 0..max_sfb {
                    let cb1 = match sfb % 7 {
                        0..=2 => 11, // M/S coalesced run
                        3 => 13,     // PNS (skip)
                        4 => 14,     // INTENSITY_HCB2
                        5 => 15,     // INTENSITY_HCB
                        _ => 1,      // plain
                    };
                    base.ms_used[g][sfb] = sfb % 7 <= 2 || sfb % 7 == 4;
                    base.ics0
                        .set_sfb_cb_for_test(g, sfb, if sfb == 6 { 13 } else { 11 });
                    base.ics1.set_sfb_cb_for_test(g, sfb, cb1);
                    base.ics1.scales[g][sfb] = (sfb as f32).mul_add(0.03, 0.25);
                }
            }

            // Compute expected scalar output.
            let mut exp0 = base.ics0.coeffs;
            let mut exp1 = base.ics1.coeffs;
            let mut g = 0usize;
            for w in 0..base.ics0.info.num_windows {
                if w > 0 && !base.ics0.info.scale_factor_grouping[w - 1] {
                    g += 1;
                }
                for sfb in 0..max_sfb {
                    let start = w * 128 + bands[sfb];
                    let end = w * 128 + bands[sfb + 1];
                    if base.ics1.is_intensity(g, sfb) {
                        let inv = if base.ms_used[g][sfb] { -1.0 } else { 1.0 };
                        let dir = if base.ics1.get_intensity_dir(g, sfb) {
                            1.0
                        } else {
                            -1.0
                        };
                        let sc = dir * inv * base.ics1.scales[g][sfb];
                        for i in start..end {
                            exp1[i] = exp0[i] * sc;
                        }
                    } else if !base.ics0.is_noise(g, sfb)
                        && !base.ics1.is_noise(g, sfb)
                        && base.ms_used[g][sfb]
                    {
                        for i in start..end {
                            let m = exp0[i];
                            let s = exp1[i];
                            exp0[i] = m + s;
                            exp1[i] = m - s;
                        }
                    }
                }
            }

            for (lvl_name, level) in test_levels() {
                let mut pair = base.clone();
                dispatch!(level, simd => pair.apply_joint_stereo_simd(simd));
                let max0 = pair
                    .ics0
                    .coeffs
                    .iter()
                    .zip(exp0.iter())
                    .map(|(&a, &b)| (a - b).abs())
                    .fold(0.0_f32, f32::max);
                let max1 = pair
                    .ics1
                    .coeffs
                    .iter()
                    .zip(exp1.iter())
                    .map(|(&a, &b)| (a - b).abs())
                    .fold(0.0_f32, f32::max);
                assert!(
                    max0 < 1e-6 && max1 < 1e-6,
                    "joint stereo long_win={long_win} level={lvl_name}: max0={max0:.3e} max1={max1:.3e}"
                );
            }
        }
    }
}
