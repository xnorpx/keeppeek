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

use std::sync::LazyLock;

use fearless_simd::{Level, dispatch, prelude::*};

use crate::aac::common::*;
use crate::aac::window::*;
use crate::dsp::mdct::Imdct;

const SHORT_WIN_POINT0: usize = 512 - 64;
const SHORT_WIN_POINT1: usize = 512 + 64;

struct WindowTables {
    kbd_long: [f32; 1024],
    kbd_long_rev: [f32; 1024],
    sine_long: [f32; 1024],
    sine_long_rev: [f32; 1024],
    kbd_short: [f32; 128],
    kbd_short_rev: [f32; 128],
    sine_short: [f32; 128],
    sine_short_rev: [f32; 128],
}

fn reverse_array<const N: usize>(src: &[f32; N]) -> [f32; N] {
    let mut rev = [0.0_f32; N];
    for i in 0..N {
        rev[i] = src[N - 1 - i];
    }
    rev
}

static WINDOWS: LazyLock<Box<WindowTables>> = LazyLock::new(|| {
    let mut kbd_long = [0.0_f32; 1024];
    let mut kbd_short = [0.0_f32; 128];
    let mut sine_long = [0.0_f32; 1024];
    let mut sine_short = [0.0_f32; 128];

    generate_window(
        WindowType::KaiserBessel(4.0),
        1.0,
        1024,
        true,
        &mut kbd_long,
    );
    generate_window(
        WindowType::KaiserBessel(6.0),
        1.0,
        128,
        true,
        &mut kbd_short,
    );
    generate_window(WindowType::Sine, 1.0, 1024, true, &mut sine_long);
    generate_window(WindowType::Sine, 1.0, 128, true, &mut sine_short);

    Box::new(WindowTables {
        kbd_long_rev: reverse_array(&kbd_long),
        sine_long_rev: reverse_array(&sine_long),
        kbd_short_rev: reverse_array(&kbd_short),
        sine_short_rev: reverse_array(&sine_short),
        kbd_long,
        sine_long,
        kbd_short,
        sine_short,
    })
});

pub struct Dsp {
    windows: &'static WindowTables,
    imdct_long: Imdct,
    imdct_short: Imdct,
    pcm_long: Box<[f32; 2048]>,
    pcm_short: Box<[f32; 1152]>,
    level: Level,
}

impl Dsp {
    pub fn new_with_level(level: Level) -> Self {
        Self {
            windows: &WINDOWS,
            imdct_long: Imdct::new_scaled(1024, 1.0 / 2048.0),
            imdct_short: Imdct::new_scaled(128, 1.0 / 256.0),
            pcm_long: Box::new([0.0_f32; 2048]),
            pcm_short: Box::new([0.0_f32; 1152]),
            level,
        }
    }

    #[inline(always)]
    pub const fn level(&self) -> Level {
        self.level
    }

    pub fn synth(
        &mut self,
        coeffs: &[f32; 1024],
        delay: &mut [f32; 1024],
        seq: u8,
        window_shape: bool,
        prev_window_shape: bool,
        dst: &mut [f32],
    ) {
        assert!(
            dst.len() >= 1024,
            "synth destination too small: got {}, need 1024",
            dst.len()
        );
        let level = self.level;
        let dst = &mut dst[..1024];
        if seq != EIGHT_SHORT_SEQUENCE {
            dispatch!(
                level,
                simd => self.synth_long_simd(simd, coeffs, delay, seq, window_shape, prev_window_shape, dst)
            );
        } else {
            dispatch!(
                level,
                simd => self.synth_short_simd(simd, coeffs, delay, window_shape, prev_window_shape, dst)
            );
        }
    }

    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "short-window IMDCT synthesis passes explicit window buffers without heap allocation"
    )]
    fn synth_long_simd<S: Simd>(
        &mut self,
        simd: S,
        coeffs: &[f32; 1024],
        delay: &mut [f32; 1024],
        seq: u8,
        window_shape: bool,
        prev_window_shape: bool,
        dst: &mut [f32],
    ) {
        let (long_win_rev, short_win_rev) = if window_shape {
            (&self.windows.kbd_long_rev, &self.windows.kbd_short_rev)
        } else {
            (&self.windows.sine_long_rev, &self.windows.sine_short_rev)
        };
        let (prev_long_win, prev_short_win) = if prev_window_shape {
            (&self.windows.kbd_long, &self.windows.kbd_short)
        } else {
            (&self.windows.sine_long, &self.windows.sine_short)
        };

        if seq == ONLY_LONG_SEQUENCE {
            self.imdct_long.imdct_only_long_fused(
                simd,
                coeffs,
                prev_long_win,
                long_win_rev,
                delay,
                dst,
            );
            return;
        }

        self.imdct_long
            .imdct_with_simd(simd, coeffs, &mut self.pcm_long[..]);

        match seq {
            LONG_START_SEQUENCE => {
                simd_mul_add(simd, dst, &self.pcm_long[..1024], prev_long_win, delay);
                delay[..SHORT_WIN_POINT0]
                    .copy_from_slice(&self.pcm_long[1024..1024 + SHORT_WIN_POINT0]);
                simd_mul(
                    simd,
                    &mut delay[SHORT_WIN_POINT0..SHORT_WIN_POINT1],
                    &self.pcm_long[1024 + SHORT_WIN_POINT0..1024 + SHORT_WIN_POINT1],
                    short_win_rev,
                );
                delay[SHORT_WIN_POINT1..].fill(0.0);
            }
            LONG_STOP_SEQUENCE => {
                dst[..SHORT_WIN_POINT0].copy_from_slice(&delay[..SHORT_WIN_POINT0]);
                simd_mul_add(
                    simd,
                    &mut dst[SHORT_WIN_POINT0..SHORT_WIN_POINT1],
                    &self.pcm_long[SHORT_WIN_POINT0..SHORT_WIN_POINT1],
                    prev_short_win,
                    &delay[SHORT_WIN_POINT0..SHORT_WIN_POINT1],
                );
                simd_add(
                    simd,
                    &mut dst[SHORT_WIN_POINT1..1024],
                    &delay[SHORT_WIN_POINT1..1024],
                    &self.pcm_long[SHORT_WIN_POINT1..1024],
                );
                simd_mul(simd, delay, &self.pcm_long[1024..], long_win_rev);
            }
            _ => unreachable!("invalid long window sequence {seq}"),
        }
    }

    #[inline(always)]
    fn synth_short_simd<S: Simd>(
        &mut self,
        simd: S,
        coeffs: &[f32; 1024],
        delay: &mut [f32; 1024],
        window_shape: bool,
        prev_window_shape: bool,
        dst: &mut [f32],
    ) {
        let (short_win, short_win_rev) = if window_shape {
            (&self.windows.kbd_short, &self.windows.kbd_short_rev)
        } else {
            (&self.windows.sine_short, &self.windows.sine_short_rev)
        };
        let prev_short_win = if prev_window_shape {
            &self.windows.kbd_short
        } else {
            &self.windows.sine_short
        };

        for (w, spec_w) in coeffs.as_chunks::<128>().0.iter().enumerate() {
            let off = w << 7;
            let (first_half, second_half) = self.pcm_short[off..off + 256].split_at_mut(128);
            let win_first = if w == 0 { prev_short_win } else { short_win };
            self.imdct_short.imdct_short_fused(
                simd,
                spec_w,
                win_first,
                short_win_rev,
                first_half,
                second_half,
                w > 0,
            );
        }

        dst[..SHORT_WIN_POINT0].copy_from_slice(&delay[..SHORT_WIN_POINT0]);
        simd_add(
            simd,
            &mut dst[SHORT_WIN_POINT0..1024],
            &delay[SHORT_WIN_POINT0..1024],
            &self.pcm_short[..1024 - SHORT_WIN_POINT0],
        );
        delay[..SHORT_WIN_POINT1]
            .copy_from_slice(&self.pcm_short[SHORT_WIN_POINT1..2 * SHORT_WIN_POINT1]);
        delay[SHORT_WIN_POINT1..].fill(0.0);
    }
}

#[inline(always)]
fn simd_mul<S: Simd>(simd: S, dst: &mut [f32], a: &[f32], b: &[f32]) {
    let w = S::f32s::LEN;
    debug_assert_eq!(dst.len(), a.len());
    debug_assert_eq!(dst.len(), b.len());
    debug_assert_eq!(dst.len() % w, 0);

    for ((dc, ac), bc) in dst
        .chunks_exact_mut(w)
        .zip(a.chunks_exact(w))
        .zip(b.chunks_exact(w))
    {
        let va = S::f32s::from_slice(simd, ac);
        let vb = S::f32s::from_slice(simd, bc);
        (va * vb).store_slice(dc);
    }
}

#[inline(always)]
fn simd_add<S: Simd>(simd: S, dst: &mut [f32], a: &[f32], b: &[f32]) {
    let w = S::f32s::LEN;
    debug_assert_eq!(dst.len(), a.len());
    debug_assert_eq!(dst.len(), b.len());
    debug_assert_eq!(dst.len() % w, 0);

    for ((dc, ac), bc) in dst
        .chunks_exact_mut(w)
        .zip(a.chunks_exact(w))
        .zip(b.chunks_exact(w))
    {
        let va = S::f32s::from_slice(simd, ac);
        let vb = S::f32s::from_slice(simd, bc);
        (va + vb).store_slice(dc);
    }
}

#[inline(always)]
fn simd_mul_add<S: Simd>(simd: S, dst: &mut [f32], a: &[f32], b: &[f32], c: &[f32]) {
    let w = S::f32s::LEN;
    debug_assert_eq!(dst.len(), a.len());
    debug_assert_eq!(dst.len(), b.len());
    debug_assert_eq!(dst.len(), c.len());
    debug_assert_eq!(dst.len() % w, 0);

    for (((dc, ac), bc), cc) in dst
        .chunks_exact_mut(w)
        .zip(a.chunks_exact(w))
        .zip(b.chunks_exact(w))
        .zip(c.chunks_exact(w))
    {
        let va = S::f32s::from_slice(simd, ac);
        let vb = S::f32s::from_slice(simd, bc);
        let vc = S::f32s::from_slice(simd, cc);
        va.mul_add(vb, vc).store_slice(dc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simd::test_levels;

    fn synth_scalar_ref(
        coeffs: &[f32; 1024],
        delay: &mut [f32; 1024],
        seq: u8,
        window_shape: bool,
        prev_window_shape: bool,
        dst: &mut [f32; 1024],
    ) {
        let w = &*WINDOWS;
        let long_win = if window_shape {
            &w.kbd_long
        } else {
            &w.sine_long
        };
        let short_win = if window_shape {
            &w.kbd_short
        } else {
            &w.sine_short
        };
        let prev_long = if prev_window_shape {
            &w.kbd_long
        } else {
            &w.sine_long
        };
        let prev_short = if prev_window_shape {
            &w.kbd_short
        } else {
            &w.sine_short
        };

        if seq != EIGHT_SHORT_SEQUENCE {
            let mut pcm = [0.0_f32; 2048];
            let mut imdct = Imdct::new_scaled(1024, 1.0 / 2048.0);
            imdct.imdct_with_level(Level::fallback(), coeffs, &mut pcm);
            match seq {
                ONLY_LONG_SEQUENCE => {
                    for i in 0..1024 {
                        dst[i] = pcm[i].mul_add(prev_long[i], delay[i]);
                        delay[i] = pcm[1024 + i] * long_win[1023 - i];
                    }
                }
                LONG_START_SEQUENCE => {
                    for i in 0..1024 {
                        dst[i] = pcm[i].mul_add(prev_long[i], delay[i]);
                    }
                    delay[..SHORT_WIN_POINT0].copy_from_slice(&pcm[1024..1024 + SHORT_WIN_POINT0]);
                    for i in 0..128 {
                        delay[SHORT_WIN_POINT0 + i] =
                            pcm[1024 + SHORT_WIN_POINT0 + i] * short_win[127 - i];
                    }
                    delay[SHORT_WIN_POINT1..].fill(0.0);
                }
                LONG_STOP_SEQUENCE => {
                    dst[..SHORT_WIN_POINT0].copy_from_slice(&delay[..SHORT_WIN_POINT0]);
                    for i in 0..128 {
                        dst[SHORT_WIN_POINT0 + i] = pcm[SHORT_WIN_POINT0 + i]
                            .mul_add(prev_short[i], delay[SHORT_WIN_POINT0 + i]);
                    }
                    for i in SHORT_WIN_POINT1..1024 {
                        dst[i] = delay[i] + pcm[i];
                    }
                    for i in 0..1024 {
                        delay[i] = pcm[1024 + i] * long_win[1023 - i];
                    }
                }
                _ => unreachable!(),
            }
        } else {
            let mut imdct = Imdct::new_scaled(128, 1.0 / 256.0);
            let mut acc = [0.0_f32; 1152];
            let mut tmp = [0.0_f32; 256];
            for win_idx in 0..8 {
                imdct.imdct_with_level(
                    Level::fallback(),
                    &coeffs[win_idx * 128..(win_idx + 1) * 128],
                    &mut tmp,
                );
                let wf = if win_idx == 0 { prev_short } else { short_win };
                for i in 0..128 {
                    let a = win_idx * 128 + i;
                    acc[a] = tmp[i].mul_add(wf[i], acc[a]);
                    let b = a + 128;
                    acc[b] = tmp[128 + i].mul_add(short_win[127 - i], acc[b]);
                }
            }
            dst[..SHORT_WIN_POINT0].copy_from_slice(&delay[..SHORT_WIN_POINT0]);
            for i in SHORT_WIN_POINT0..1024 {
                dst[i] = delay[i] + acc[i - SHORT_WIN_POINT0];
            }
            delay[..SHORT_WIN_POINT1].copy_from_slice(&acc[SHORT_WIN_POINT1..2 * SHORT_WIN_POINT1]);
            delay[SHORT_WIN_POINT1..].fill(0.0);
        }
    }

    #[test]
    fn synth_all_window_sequences_and_shapes_match_scalar_and_fallback() {
        let coeffs: [f32; 1024] = std::array::from_fn(|i| {
            ((i as f32) * 0.71)
                .cos()
                .mul_add(-1.1, ((i as f32) * 0.23).sin() * 2.5)
        });
        let init_delay: [f32; 1024] = std::array::from_fn(|i| ((i as f32) * 0.13).cos() * 0.8);

        for seq in [
            ONLY_LONG_SEQUENCE,
            LONG_START_SEQUENCE,
            EIGHT_SHORT_SEQUENCE,
            LONG_STOP_SEQUENCE,
        ] {
            for shape in [false, true] {
                for prev_shape in [false, true] {
                    let mut ref_delay = init_delay;
                    let mut ref_dst = [0.0_f32; 1024];
                    synth_scalar_ref(
                        &coeffs,
                        &mut ref_delay,
                        seq,
                        shape,
                        prev_shape,
                        &mut ref_dst,
                    );

                    for (lvl_name, level) in test_levels() {
                        let mut dsp = Dsp::new_with_level(level);
                        let mut delay = init_delay;
                        let mut dst = [0.0_f32; 1024];
                        dsp.synth(&coeffs, &mut delay, seq, shape, prev_shape, &mut dst);

                        let max_dst = dst
                            .iter()
                            .zip(ref_dst.iter())
                            .map(|(&a, &b)| (a - b).abs())
                            .fold(0.0_f32, f32::max);
                        let max_del = delay
                            .iter()
                            .zip(ref_delay.iter())
                            .map(|(&a, &b)| (a - b).abs())
                            .fold(0.0_f32, f32::max);
                        assert!(
                            max_dst < 1e-6 && max_del < 1e-6,
                            "synth seq={seq} shape={shape} prev={prev_shape} level={lvl_name}: dst={max_dst:.3e} delay={max_del:.3e}"
                        );
                    }
                }
            }
        }
    }
}
