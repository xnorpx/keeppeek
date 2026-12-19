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

use crate::errors::{Result, decode_error};
use crate::io::{BitReaderLtr, bit::end_of_bitstream_error};

use crate::mpeg_audio::AudioObjectType;

use crate::aac::codebooks;
use crate::aac::common::*;
use crate::aac::dsp;

macro_rules! debug {
    ($($tt:tt)*) => {};
}

mod gain;
mod ltp;
mod pulse;
mod tns;

const ZERO_HCB: u8 = 0;
const RESERVED_HCB: u8 = 12;
const NOISE_HCB: u8 = 13;
const INTENSITY_HCB2: u8 = 14;
const INTENSITY_HCB: u8 = 15;

const INTENSITY_SCALE_MIN: i16 = -155;
const NORMAL_SCALE_MIN: i16 = -100;

/// The length of the `POW43` table.
const POW43_TABLE_LEN: usize = 8192;

/// Small L1-resident bit patterns of `x^(4/3)` for unsigned codebooks 7..=11 (padded to 16).
const UNSIGNED_POW43_16_BITS: [u32; 16] = [
    0.0_f32.to_bits(),
    1.0_f32.to_bits(),
    2.519_842_1_f32.to_bits(),
    4.326_749_f32.to_bits(),
    6.349_604_f32.to_bits(),
    8.549_88_f32.to_bits(),
    10.902_723_f32.to_bits(),
    13.390_518_f32.to_bits(),
    16.0_f32.to_bits(),
    18.720_755_f32.to_bits(),
    21.544_348_f32.to_bits(),
    24.463_781_f32.to_bits(),
    27.473_143_f32.to_bits(),
    30.567_35_f32.to_bits(),
    33.741_993_f32.to_bits(),
    36.993_18_f32.to_bits(),
];

/// Small L1-resident signed `x^(4/3)` table for codebooks 5..=6 (`-4..=4`, padded to 16).
const SIGNED_POW43_16: [f32; 16] = [
    -6.349_604,
    -4.326_749,
    -2.519_842_1,
    -1.0,
    0.0,
    1.0,
    2.519_842_1,
    4.326_749,
    6.349_604,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
    0.0,
];

lazy_static! {
    /// Pre-computed bit patterns of y = x^(4/3) for branchless GPR sign XOR in CB11 escapes.
    static ref POW43_TABLE_BITS: Box<[u32; POW43_TABLE_LEN]> = {
        let table: Vec<u32> = (0..POW43_TABLE_LEN)
            .map(|i| (i as f32).powf(4.0 / 3.0).to_bits())
            .collect();
        table
            .into_boxed_slice()
            .try_into()
            .expect("vec initialized to correct table length")
    };
}

/// The length of the `NORMAL_SCF_TABLE` table.
const NORMAL_SCF_TABLE_LEN: usize = 256;

lazy_static! {
    /// Pre-computed table of y = 2^(0.25 * (x - 156)) for decoding scale factors for normal bands.
    /// This table is indexed relative to -100, the minimum encoded scale factor value for normal
    /// bands. Therefore, an input of 0 corresponds to -100.
    static ref NORMAL_SCF_TABLE: Box<[f32; NORMAL_SCF_TABLE_LEN]> = {
        let table: Vec<f32> = (0..NORMAL_SCF_TABLE_LEN)
            .map(|i| (0.25 * f32::from(i as i16 - 56 + NORMAL_SCALE_MIN)).exp2())
            .collect();

        table.into_boxed_slice().try_into().expect("vec initialized to correct table length")
    };
}

/// The length of the `INTENSITY_SCF_TABLE` table.
const INTENSITY_SCF_TABLE_LEN: usize = 256;

lazy_static! {
    /// Pre-computed table of y = 0.5^(0.25 * (x - 155)) for decoding scale factors for intensity
    /// coded bands. This table is indexed relative to -155, the minimum encoded scale factor value
    /// for intensity coded bands. Therefore, an input of 0 corresponds to -155.
    static ref INTENSITY_SCF_TABLE: Box<[f32; INTENSITY_SCF_TABLE_LEN]> = {
        let table: Vec<f32> = (0..INTENSITY_SCF_TABLE_LEN)
            .map(|i| 0.5f32.powf(0.25 * f32::from(i as i16 + INTENSITY_SCALE_MIN)))
            .collect();

        table.into_boxed_slice().try_into().expect("vec initialized to correct table length")
    };
}

#[derive(Clone)]
pub struct IcsInfo {
    pub window_sequence: u8,
    pub prev_window_sequence: u8,
    pub window_shape: bool,
    pub prev_window_shape: bool,
    pub scale_factor_grouping: [bool; MAX_WINDOWS],
    pub group_start: [usize; MAX_WINDOWS],
    pub window_groups: usize,
    pub num_windows: usize,
    pub max_sfb: usize,
    pub long_win: bool,
    pub ltp: Option<ltp::LtpData>,
}

impl IcsInfo {
    const fn new() -> Self {
        Self {
            window_sequence: 0,
            prev_window_sequence: 0,
            window_shape: false,
            prev_window_shape: false,
            scale_factor_grouping: [false; MAX_WINDOWS],
            group_start: [0; MAX_WINDOWS],
            num_windows: 0,
            window_groups: 0,
            max_sfb: 0,
            ltp: None,
            long_win: true,
        }
    }

    /// this method should be called from Ics::decode_info() which will perform additional validations for max_sfb
    pub fn decode(&mut self, bs: &mut BitReaderLtr<'_>) -> Result<()> {
        self.prev_window_sequence = self.window_sequence;
        self.prev_window_shape = self.window_shape;

        if bs.read_bool()? {
            return decode_error("aac: ics reserved bit set");
        }

        self.window_sequence = bs.read_bits_leq32(2)? as u8;

        match self.prev_window_sequence {
            ONLY_LONG_SEQUENCE | LONG_STOP_SEQUENCE
                if (self.window_sequence != ONLY_LONG_SEQUENCE)
                    && (self.window_sequence != LONG_START_SEQUENCE) =>
            {
                debug!("previous window is invalid");
            }
            LONG_START_SEQUENCE | EIGHT_SHORT_SEQUENCE
                if (self.window_sequence != EIGHT_SHORT_SEQUENCE)
                    && (self.window_sequence != LONG_STOP_SEQUENCE) =>
            {
                debug!("previous window is invalid");
            }
            _ => (),
        };

        self.window_shape = bs.read_bool()?;
        self.window_groups = 1;

        if self.window_sequence == EIGHT_SHORT_SEQUENCE {
            self.long_win = false;
            self.num_windows = 8;
            self.max_sfb = bs.read_bits_leq32(4)? as usize;

            for i in 0..MAX_WINDOWS - 1 {
                self.scale_factor_grouping[i] = bs.read_bool()?;

                if !self.scale_factor_grouping[i] {
                    self.group_start[self.window_groups] = i + 1;
                    self.window_groups += 1;
                }
            }
        } else {
            self.long_win = true;
            self.num_windows = 1;
            self.max_sfb = bs.read_bits_leq32(6)? as usize;
            self.ltp = ltp::LtpData::read(bs)?;
        }
        Ok(())
    }

    pub fn copy_from_common(&mut self, other: &Self) {
        // Maintain the previous window sequence and shape.
        let prev_window_sequence = self.window_sequence;
        let prev_window_shape = self.window_shape;

        *self = other.clone();

        self.prev_window_sequence = prev_window_sequence;
        self.prev_window_shape = prev_window_shape;
    }

    const fn get_group_start(&self, g: usize) -> usize {
        if g == 0 {
            0
        } else if g >= self.window_groups {
            if self.long_win { 1 } else { 8 }
        } else {
            self.group_start[g]
        }
    }
}

#[derive(Clone)]
pub struct Ics {
    global_gain: u8,
    pub info: IcsInfo,
    pulse: Option<pulse::Pulse>,
    tns: tns::Tns,
    gain: Option<gain::GainControl>,
    has_intensity: bool,
    sfb_cb: [[u8; MAX_SFBS]; MAX_WINDOWS],
    pub scales: [[f32; MAX_SFBS]; MAX_WINDOWS],
    sbinfo: GASubbandInfo,
    pub coeffs: [f32; 1024],
    delay: [f32; 1024],
}

impl Ics {
    pub const fn new(sbinfo: GASubbandInfo) -> Self {
        Self {
            global_gain: 0,
            info: IcsInfo::new(),
            pulse: None,
            tns: tns::Tns::new(),
            gain: None,
            has_intensity: false,
            sfb_cb: [[0; MAX_SFBS]; MAX_WINDOWS],
            scales: [[0.0; MAX_SFBS]; MAX_WINDOWS],
            sbinfo,
            coeffs: [0.0; 1024],
            delay: [0.0; 1024],
        }
    }

    pub const fn reset(&mut self) {
        self.info = IcsInfo::new();
        self.delay = [0.0; 1024];
    }

    fn decode_section_data(&mut self, bs: &mut BitReaderLtr<'_>) -> Result<()> {
        let sect_bits = if self.info.long_win { 5 } else { 3 };
        let sect_esc_val = (1usize << sect_bits) - 1;
        let mut has_intensity = false;

        for g in 0..self.info.window_groups {
            let mut k = 0usize;
            let mut section_count = 0usize;

            while k < self.info.max_sfb {
                // Bound total sections per window group so crafted zero-length sections cannot loop.
                validate!(section_count < MAX_SFBS);

                let cb = bs.read_bits_leq32(4)? as u8;
                if cb == RESERVED_HCB {
                    return decode_error("aac: invalid band type");
                }
                if cb == INTENSITY_HCB || cb == INTENSITY_HCB2 {
                    has_intensity = true;
                }

                let mut len = 0usize;
                loop {
                    let sect_len_incr = bs.read_bits_leq32(sect_bits)? as usize;
                    len = len.wrapping_add(sect_len_incr);
                    if sect_len_incr < sect_esc_val {
                        break;
                    }
                }

                validate!(k + len <= self.info.max_sfb);
                self.sfb_cb[g][k..k + len].fill(cb);

                k += len;
                section_count += 1;
            }
        }
        self.has_intensity = has_intensity;
        Ok(())
    }

    #[inline(always)]
    pub const fn has_intensity(&self) -> bool {
        self.has_intensity
    }

    #[inline(always)]
    pub const fn is_intensity(&self, g: usize, sfb: usize) -> bool {
        (self.sfb_cb[g][sfb] == INTENSITY_HCB) || (self.sfb_cb[g][sfb] == INTENSITY_HCB2)
    }

    #[inline(always)]
    pub const fn is_noise(&self, g: usize, sfb: usize) -> bool {
        self.sfb_cb[g][sfb] == NOISE_HCB
    }

    #[inline(always)]
    pub const fn get_intensity_dir(&self, g: usize, sfb: usize) -> bool {
        self.sfb_cb[g][sfb] == INTENSITY_HCB
    }

    #[cfg(test)]
    pub const fn set_sfb_cb_for_test(&mut self, g: usize, sfb: usize, cb: u8) {
        self.sfb_cb[g][sfb] = cb;
    }

    pub fn decode_info(&mut self, bs: &mut BitReaderLtr<'_>) -> Result<()> {
        self.info.decode(bs)?;

        // validate info.max_sfb - it should not be bigger than bands array len - 1
        if self.info.max_sfb + 1 > self.get_bands().len() {
            return decode_error("aac: ics info max_sfb is too big for the bands size");
        }
        Ok(())
    }

    fn decode_scale_factor_data(&mut self, bs: &mut BitReaderLtr<'_>) -> Result<()> {
        let mut noise_pcm_flag = true;
        let mut scf_intensity = -INTENSITY_SCALE_MIN;
        let mut scf_noise = i16::from(self.global_gain) - 90 - NORMAL_SCALE_MIN;
        let mut scf_normal = i16::from(self.global_gain);

        let scf_cb = &*codebooks::SCALEFACTORS;
        let scf_min_bits = scf_cb.max_code_len();
        let table_normal_scf: &[f32; NORMAL_SCF_TABLE_LEN] = &NORMAL_SCF_TABLE;
        let table_intensity_scf: &[f32; 256] = &INTENSITY_SCF_TABLE;

        let mut bits = bs.get_bits();
        let mut n_bits = bs.num_bits_left();

        for g in 0..self.info.window_groups {
            for sfb in 0..self.info.max_sfb {
                let cb = self.sfb_cb[g][sfb];
                self.scales[g][sfb] = if cb == ZERO_HCB {
                    0.0
                } else if cb == INTENSITY_HCB || cb == INTENSITY_HCB2 {
                    let delta = decode_scf_vlc(bs, scf_cb, scf_min_bits, &mut bits, &mut n_bits)?;
                    scf_intensity = scf_intensity.wrapping_add(delta);
                    validate!((0..256).contains(&scf_intensity));
                    table_intensity_scf[scf_intensity as usize]
                } else if cb == NOISE_HCB {
                    let delta = if noise_pcm_flag {
                        noise_pcm_flag = false;
                        if n_bits < 9 {
                            bs.refill_regs(&mut bits, &mut n_bits);
                            if n_bits < 9 {
                                return Err(end_of_bitstream_error::<()>().unwrap_err().into());
                            }
                        }
                        let raw = (bits >> (64 - 9)) as i16;
                        bits = bits.wrapping_shl(9);
                        n_bits = n_bits.wrapping_sub(9);
                        raw - 256
                    } else {
                        decode_scf_vlc(bs, scf_cb, scf_min_bits, &mut bits, &mut n_bits)?
                    };
                    scf_noise = scf_noise.wrapping_add(delta);
                    validate!((0..256).contains(&scf_noise));
                    table_normal_scf[scf_noise as usize]
                } else {
                    let delta = decode_scf_vlc(bs, scf_cb, scf_min_bits, &mut bits, &mut n_bits)?;
                    scf_normal = scf_normal.wrapping_add(delta);
                    validate!((0..256).contains(&scf_normal));
                    table_normal_scf[scf_normal as usize]
                };
            }
        }
        bs.set_cache(bits, n_bits);
        Ok(())
    }

    pub const fn get_bands(&self) -> &'static [usize] {
        if self.info.long_win {
            self.sbinfo.long_bands
        } else {
            self.sbinfo.short_bands
        }
    }

    fn decode_spectrum(
        &mut self,
        bs: &mut BitReaderLtr<'_>,
        lcg: &mut Lcg,
        level: Level,
    ) -> Result<()> {
        let bands = self.get_bands();
        let max_sfb = self.info.max_sfb;
        let max_bin = bands[max_sfb];
        let mut needs_simd_pass = false;
        let mut bits = bs.get_bits();
        let mut n_bits = bs.num_bits_left();

        for g in 0..self.info.window_groups {
            let cur_w = self.info.get_group_start(g);
            let next_w = self.info.get_group_start(g + 1);
            for sfb in 0..max_sfb {
                let start = bands[sfb];
                let end = bands[sfb + 1];

                let cb_idx = self.sfb_cb[g][sfb];
                let scale = self.scales[g][sfb];

                for w in cur_w..next_w {
                    let dst = &mut self.coeffs[start + w * 128..end + w * 128];

                    // Derived from ISO/IEC-14496-3 Table 4.151.
                    match cb_idx {
                        ZERO_HCB | INTENSITY_HCB2 | INTENSITY_HCB => dst.fill(0.0),
                        RESERVED_HCB => (),
                        NOISE_HCB => needs_simd_pass = true,
                        1 => decode_quads_signed_direct(
                            bs,
                            &mut bits,
                            &mut n_bits,
                            &codebooks::CB1,
                            scale,
                            dst,
                        )?,
                        2 => decode_quads_signed_direct(
                            bs,
                            &mut bits,
                            &mut n_bits,
                            &codebooks::CB2,
                            scale,
                            dst,
                        )?,
                        3 => decode_quads_unsigned_fast(
                            bs,
                            &mut bits,
                            &mut n_bits,
                            &codebooks::CB3,
                            scale,
                            dst,
                        )?,
                        4 => decode_quads_unsigned_direct(
                            bs,
                            &mut bits,
                            &mut n_bits,
                            &codebooks::CB4,
                            scale,
                            dst,
                        )?,
                        5 => {
                            decode_pairs_signed_fast_unscaled(
                                bs,
                                &mut bits,
                                &mut n_bits,
                                &codebooks::CB5,
                                dst,
                            )?;
                            needs_simd_pass = true;
                        }
                        6 => {
                            decode_pairs_signed_direct_unscaled(
                                bs,
                                &mut bits,
                                &mut n_bits,
                                &codebooks::CB6,
                                dst,
                            )?;
                            needs_simd_pass = true;
                        }
                        7 => {
                            decode_pairs_unsigned_direct_unscaled(
                                bs,
                                &mut bits,
                                &mut n_bits,
                                &codebooks::CB7,
                                dst,
                            )?;
                            needs_simd_pass = true;
                        }
                        8 => {
                            decode_pairs_unsigned_direct_unscaled(
                                bs,
                                &mut bits,
                                &mut n_bits,
                                &codebooks::CB8,
                                dst,
                            )?;
                            needs_simd_pass = true;
                        }
                        9 => {
                            decode_pairs_unsigned_fast_unscaled(
                                bs,
                                &mut bits,
                                &mut n_bits,
                                &codebooks::CB9,
                                dst,
                            )?;
                            needs_simd_pass = true;
                        }
                        10 => {
                            decode_pairs_unsigned_direct_unscaled(
                                bs,
                                &mut bits,
                                &mut n_bits,
                                &codebooks::CB10,
                                dst,
                            )?;
                            needs_simd_pass = true;
                        }
                        11 => {
                            decode_pairs_escape_direct_unscaled(
                                bs,
                                &mut bits,
                                &mut n_bits,
                                &codebooks::CB11,
                                dst,
                            )?;
                            needs_simd_pass = true;
                        }
                        _ => unreachable!(),
                    }
                }
            }
        }
        bs.set_cache(bits, n_bits);

        // Zero bins above `max_sfb` without touching already-filled bands.
        if self.info.long_win {
            if max_bin < 1024 {
                self.coeffs[max_bin..1024].fill(0.0);
            }
        } else if max_bin < 128 {
            for w in 0..8 {
                let base = w << 7;
                self.coeffs[base + max_bin..base + 128].fill(0.0);
            }
        }

        if needs_simd_pass {
            dispatch!(level, simd => self.finish_spectrum_simd(simd, lcg));
        }

        Ok(())
    }

    #[inline(always)]
    fn finish_spectrum_simd<S: Simd>(&mut self, simd: S, lcg: &mut Lcg) {
        let bands = self.get_bands();
        let max_sfb = self.info.max_sfb;
        for g in 0..self.info.window_groups {
            let cur_w = self.info.get_group_start(g);
            let next_w = self.info.get_group_start(g + 1);
            for sfb in 0..max_sfb {
                let cb_idx = self.sfb_cb[g][sfb];
                if cb_idx == NOISE_HCB {
                    let start = bands[sfb];
                    let end = bands[sfb + 1];
                    let scale = self.scales[g][sfb];
                    for w in cur_w..next_w {
                        let base = w << 7;
                        decode_noise_simd(
                            simd,
                            lcg,
                            scale,
                            &mut self.coeffs[base + start..base + end],
                        );
                    }
                } else if (5..=11).contains(&cb_idx) {
                    let start = bands[sfb];
                    let end = bands[sfb + 1];
                    let scale = self.scales[g][sfb];
                    for w in cur_w..next_w {
                        let base = w << 7;
                        simd_scale_inplace(simd, &mut self.coeffs[base + start..base + end], scale);
                    }
                }
            }
        }
    }

    pub fn decode(
        &mut self,
        bs: &mut BitReaderLtr<'_>,
        lcg: &mut Lcg,
        aot: AudioObjectType,
        common_window: bool,
        level: Level,
    ) -> Result<()> {
        self.global_gain = bs.read_bits_leq32(8)? as u8;

        // If a common window is used, a common ICS info was decoded previously.
        if !common_window {
            // do not call self.info.decode() as it will skip required validations present in the decode_info()
            self.decode_info(bs)?;
        }

        self.decode_section_data(bs)?;

        self.decode_scale_factor_data(bs)?;

        self.pulse = pulse::Pulse::read(bs)?;

        validate!(self.pulse.is_none() || self.info.long_win);

        let is_aac_lc = aot == AudioObjectType::Lc;

        self.tns.read_into(bs, &self.info, is_aac_lc)?;

        match aot {
            AudioObjectType::Ssr => self.gain = gain::GainControl::read(bs)?,
            _ => {
                let gain_control_data_present = bs.read_bool()?;
                validate!(!gain_control_data_present);
            }
        }

        self.decode_spectrum(bs, lcg, level)?;
        Ok(())
    }

    pub fn synth_channel(&mut self, dsp: &mut dsp::Dsp, rate_idx: usize, dst: &mut [f32]) {
        let bands = self.get_bands();

        if let Some(pulse) = &self.pulse {
            pulse.synth(bands, &self.scales, &mut self.coeffs);
        }

        if self.tns.is_present() {
            self.tns
                .synth(&self.info, bands, rate_idx, &mut self.coeffs);
        }

        dsp.synth(
            &self.coeffs,
            &mut self.delay,
            self.info.window_sequence,
            self.info.window_shape,
            self.info.prev_window_shape,
            dst,
        );
    }
}

#[inline(always)]
fn simd_scale_inplace<S: Simd>(simd: S, dst: &mut [f32], scale: f32) {
    let w = S::f32s::LEN;
    let vs = S::f32s::splat(simd, scale);
    let mut chunks = dst.chunks_exact_mut(w);
    for chunk in &mut chunks {
        (S::f32s::from_slice(simd, chunk) * vs).store_slice(chunk);
    }
    let rem = chunks.into_remainder();
    if !rem.is_empty() {
        let (rem4, tail) = rem.as_chunks_mut::<4>();
        let vs4 = f32x4::splat(simd, scale);
        for chunk in rem4 {
            (f32x4::from_slice(simd, chunk) * vs4).store_slice(chunk);
        }
        for v in tail {
            *v *= scale;
        }
    }
}

/// Perceptual noise substitution decode step. Section 4.6.13.3.
#[inline(always)]
fn decode_noise_simd<S: Simd>(simd: S, lcg: &mut Lcg, sf: f32, dst: &mut [f32]) {
    let w = S::f32s::LEN;
    let mut energy_vec = S::f32s::splat(simd, 0.0);
    let mut chunks = dst.chunks_exact_mut(w);
    for chunk in &mut chunks {
        let vi = S::i32s::from_fn(simd, |_| lcg.next());
        let vf = S::f32s::float_from(vi);
        energy_vec = vf.mul_add(vf, energy_vec);
        vf.store_slice(chunk);
    }
    let mut energy = energy_vec.reduce_sum();
    for spec in chunks.into_remainder() {
        let v = lcg.next() as f32;
        *spec = v;
        energy = v.mul_add(v, energy);
    }

    let scale = sf / energy.sqrt();
    simd_scale_inplace(simd, dst, scale);
}

#[inline(always)]
fn decode_scf_vlc(
    bs: &mut BitReaderLtr<'_>,
    scf_cb: &codebooks::FastVlc,
    scf_min_bits: u32,
    bits: &mut u64,
    n_bits: &mut u32,
) -> Result<i16> {
    if *n_bits < scf_min_bits {
        bs.refill_regs(bits, n_bits);
    }
    let (val, code_len) = scf_cb.lookup(*bits);
    if code_len > *n_bits {
        return Err(end_of_bitstream_error::<()>().unwrap_err().into());
    }
    *bits = bits.wrapping_shl(code_len);
    *n_bits = n_bits.wrapping_sub(code_len);
    Ok((val as i16) - 60)
}

#[inline(always)]
fn apply_quad_unsigned_branchless(
    out: &mut [f32; 4],
    pos_bits: &[u32; 4],
    p: usize,
    mut sign_bits: u64,
) {
    let a = p & 3;
    let b = (p >> 2) & 3;
    let c = (p >> 4) & 3;
    let d = (p >> 6) & 3;

    let sa = ((sign_bits >> 32) as u32) & 0x8000_0000;
    sign_bits = sign_bits.wrapping_shl(u32::from(a != 0));
    let sb = ((sign_bits >> 32) as u32) & 0x8000_0000;
    sign_bits = sign_bits.wrapping_shl(u32::from(b != 0));
    let sc = ((sign_bits >> 32) as u32) & 0x8000_0000;
    sign_bits = sign_bits.wrapping_shl(u32::from(c != 0));
    let sd = ((sign_bits >> 32) as u32) & 0x8000_0000;

    out[0] = f32::from_bits(pos_bits[a] ^ sa);
    out[1] = f32::from_bits(pos_bits[b] ^ sb);
    out[2] = f32::from_bits(pos_bits[c] ^ sc);
    out[3] = f32::from_bits(pos_bits[d] ^ sd);
}

#[inline(always)]
fn apply_pair_unsigned_branchless(out: &mut [f32; 2], a: usize, b: usize, sign_bits: u64) {
    let sa = ((sign_bits >> 32) as u32) & 0x8000_0000;
    let sb = ((sign_bits.wrapping_shl(u32::from(a != 0)) >> 32) as u32) & 0x8000_0000;
    out[0] = f32::from_bits(UNSIGNED_POW43_16_BITS[a] ^ sa);
    out[1] = f32::from_bits(UNSIGNED_POW43_16_BITS[b] ^ sb);
}

fn decode_quads_unsigned_fast(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::FastVlc,
    scale: f32,
    dst: &mut [f32],
) -> Result<()> {
    let pos_bits = [0u32, scale.to_bits(), (2.519_842_1 * scale).to_bits(), 0u32];
    let min_bits = cb.max_code_len().wrapping_add(4);
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<4>().0 {
        if n_bits < min_bits {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let (payload, code_len) = cb.lookup(bits);
        let total = code_len.wrapping_add(payload >> 8);
        if total > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        let sign_bits = bits.wrapping_shl(code_len);
        bits = bits.wrapping_shl(total);
        n_bits = n_bits.wrapping_sub(total);
        apply_quad_unsigned_branchless(out, &pos_bits, payload as usize, sign_bits);
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

fn decode_quads_unsigned_direct<const BITS: u32, const LEN: usize>(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::DirectVlc<BITS, LEN>,
    scale: f32,
    dst: &mut [f32],
) -> Result<()> {
    let pos_bits = [0u32, scale.to_bits(), (2.519_842_1 * scale).to_bits(), 0u32];
    let min_bits = BITS + 4;
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<4>().0 {
        if n_bits < min_bits {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let entry = u32::from(cb.lookup(bits));
        let total = entry & 0x1F;
        if total > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        let code_len = total.wrapping_sub((entry >> 5) & 7);
        let sign_bits = bits.wrapping_shl(code_len);
        bits = bits.wrapping_shl(total);
        n_bits = n_bits.wrapping_sub(total);
        apply_quad_unsigned_branchless(out, &pos_bits, (entry >> 8) as usize, sign_bits);
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

fn decode_quads_signed_direct<const BITS: u32, const LEN: usize>(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::DirectVlc<BITS, LEN>,
    scale: f32,
    dst: &mut [f32],
) -> Result<()> {
    let iquant = [-scale, 0.0, scale, 0.0];
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<4>().0 {
        if n_bits < BITS {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let entry = u32::from(cb.lookup(bits));
        let code_len = entry & 0xF;
        if code_len > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        bits = bits.wrapping_shl(code_len);
        n_bits = n_bits.wrapping_sub(code_len);

        let p = (entry >> 4) as usize;
        out[0] = iquant[p & 3];
        out[1] = iquant[(p >> 2) & 3];
        out[2] = iquant[(p >> 4) & 3];
        out[3] = iquant[(p >> 6) & 3];
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

fn decode_pairs_signed_fast_unscaled(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::FastVlc,
    dst: &mut [f32],
) -> Result<()> {
    let min_bits = cb.max_code_len();
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<2>().0 {
        if n_bits < min_bits {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let (payload, code_len) = cb.lookup(bits);
        if code_len > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        bits = bits.wrapping_shl(code_len);
        n_bits = n_bits.wrapping_sub(code_len);

        let p = payload as usize;
        out[0] = SIGNED_POW43_16[p & 15];
        out[1] = SIGNED_POW43_16[(p >> 4) & 15];
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

fn decode_pairs_signed_direct_unscaled<const BITS: u32, const LEN: usize>(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::DirectVlc<BITS, LEN>,
    dst: &mut [f32],
) -> Result<()> {
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<2>().0 {
        if n_bits < BITS {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let entry = u32::from(cb.lookup(bits));
        let code_len = entry & 0xF;
        if code_len > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        bits = bits.wrapping_shl(code_len);
        n_bits = n_bits.wrapping_sub(code_len);

        let p = (entry >> 4) as usize;
        out[0] = SIGNED_POW43_16[p & 15];
        out[1] = SIGNED_POW43_16[(p >> 4) & 15];
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

fn decode_pairs_unsigned_fast_unscaled(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::FastVlc,
    dst: &mut [f32],
) -> Result<()> {
    let min_bits = cb.max_code_len().wrapping_add(2);
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<2>().0 {
        if n_bits < min_bits {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let (payload, code_len) = cb.lookup(bits);
        let total = code_len.wrapping_add(payload >> 8);
        if total > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        let p = payload as usize;
        let sign_bits = bits.wrapping_shl(code_len);
        bits = bits.wrapping_shl(total);
        n_bits = n_bits.wrapping_sub(total);
        apply_pair_unsigned_branchless(out, p & 15, (p >> 4) & 15, sign_bits);
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

fn decode_pairs_unsigned_direct_unscaled<const BITS: u32, const LEN: usize>(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::DirectVlc<BITS, LEN>,
    dst: &mut [f32],
) -> Result<()> {
    let min_bits = BITS + 2;
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<2>().0 {
        if n_bits < min_bits {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let entry = u32::from(cb.lookup(bits));
        let total = entry & 0xF;
        if total > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        let sign_bits = bits.wrapping_shl((entry >> 4) & 0xF);
        bits = bits.wrapping_shl(total);
        n_bits = n_bits.wrapping_sub(total);
        apply_pair_unsigned_branchless(
            out,
            ((entry >> 8) & 15) as usize,
            (entry >> 12) as usize,
            sign_bits,
        );
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

#[inline(always)]
fn read_escape_local(bs: &mut BitReaderLtr<'_>, bits: &mut u64, n_bits: &mut u32) -> Result<usize> {
    // Longest legal AAC escape sequence is 8 ones + 1 zero + 12 bits = 21 bits.
    if *n_bits < 21 {
        bs.refill_regs(bits, n_bits);
    }
    let n = bits.leading_ones();
    validate!(n < 9);
    let esc_bits = n.wrapping_add(4);
    let total = n.wrapping_add(1).wrapping_add(esc_bits);
    if total > *n_bits {
        return Err(end_of_bitstream_error::<()>().unwrap_err().into());
    }
    let val = (1u32 << esc_bits).wrapping_add(
        bits.wrapping_shl(n.wrapping_add(1))
            .wrapping_shr(64u32.wrapping_sub(esc_bits)) as u32,
    );
    *bits = bits.wrapping_shl(total);
    *n_bits = n_bits.wrapping_sub(total);
    Ok(val as usize)
}

#[cold]
#[inline(never)]
#[expect(
    clippy::too_many_arguments,
    reason = "CB11 escape pair decoder operates directly on bitstream and spectrum state"
)]
fn decode_escape_pair(
    bs: &mut BitReaderLtr<'_>,
    bits: &mut u64,
    n_bits: &mut u32,
    a: usize,
    b: usize,
    sa: u32,
    sb: u32,
    out: &mut [f32; 2],
) -> Result<()> {
    let iquant_bits: &[u32; POW43_TABLE_LEN] = &POW43_TABLE_BITS;
    let ax = if a == 16 {
        read_escape_local(bs, bits, n_bits)?
    } else {
        a
    };
    let bx = if b == 16 {
        read_escape_local(bs, bits, n_bits)?
    } else {
        b
    };
    out[0] = f32::from_bits(iquant_bits[ax] ^ sa);
    out[1] = f32::from_bits(iquant_bits[bx] ^ sb);
    Ok(())
}

fn decode_pairs_escape_direct_unscaled(
    bs: &mut BitReaderLtr<'_>,
    bits_in: &mut u64,
    n_bits_in: &mut u32,
    cb: &codebooks::DirectVlc<12, 4096>,
    dst: &mut [f32],
) -> Result<()> {
    let mut bits = *bits_in;
    let mut n_bits = *n_bits_in;

    for out in dst.as_chunks_mut::<2>().0 {
        if n_bits < 14 {
            bs.refill_regs(&mut bits, &mut n_bits);
        }
        let entry = u32::from(cb.lookup(bits));
        let total = entry & 0xF;
        if total > n_bits {
            return Err(end_of_bitstream_error::<()>().unwrap_err().into());
        }
        let code_len = total.wrapping_sub((entry >> 4) & 3);
        let a = ((entry >> 6) & 31) as usize;
        let b = (entry >> 11) as usize;
        let sign_bits = bits.wrapping_shl(code_len);
        let sa = ((sign_bits >> 32) as u32) & 0x8000_0000;
        let sb = ((sign_bits.wrapping_shl(u32::from(a != 0)) >> 32) as u32) & 0x8000_0000;
        bits = bits.wrapping_shl(total);
        n_bits = n_bits.wrapping_sub(total);

        if (a | b) < 16 {
            out[0] = f32::from_bits(UNSIGNED_POW43_16_BITS[a & 15] ^ sa);
            out[1] = f32::from_bits(UNSIGNED_POW43_16_BITS[b & 15] ^ sb);
        } else {
            decode_escape_pair(bs, &mut bits, &mut n_bits, a, b, sa, sb, out)?;
        }
    }
    *bits_in = bits;
    *n_bits_in = n_bits;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_section_data_rejects_excess_zero_length_sections() {
        // For a long window each section is a 4-bit codebook followed by 5-bit
        // length increments. An all-zero bitstream therefore reads codebook 0
        // and a zero-length section every time, so the band index never reaches
        // `max_sfb` while the section index keeps climbing. More than MAX_SFBS
        // such sections used to run off the end of `sect_cb`; parsing must now
        // fail cleanly instead of panicking. (MAX_SFBS + 1) sections at 9 bits
        // each fit comfortably in this buffer.
        let buf = [0u8; (MAX_SFBS + 1) * 9 / 8 + 1];

        let mut ics = Ics::new(GASubbandInfo::find(44100));
        ics.info.long_win = true;
        ics.info.window_groups = 1;
        ics.info.max_sfb = 1;

        let mut bs = BitReaderLtr::new(&buf);
        assert!(ics.decode_section_data(&mut bs).is_err());
    }

    #[test]
    fn pns_and_scale_match_scalar_across_simd_levels() {
        use crate::simd::test_levels;

        for len in [4usize, 8, 12, 16, 20, 24, 32, 48] {
            let mut lcg_ref = Lcg::new(0x1f2e_3d4c);
            let mut ref_noise = vec![0.0_f32; len];
            let mut energy = 0.0_f32;
            for v in &mut ref_noise {
                let s = lcg_ref.next() as f32;
                *v = s;
                energy = s.mul_add(s, energy);
            }
            let sf = 1.75_f32;
            let norm = sf / energy.sqrt();
            for v in &mut ref_noise {
                *v *= norm;
            }

            let base_vals: Vec<f32> = (0..len).map(|i| ((i as f32) * 0.41).sin() * 9.0).collect();
            let exp_scaled: Vec<f32> = base_vals.iter().map(|&v| v * 0.375).collect();

            for (lvl_name, level) in test_levels() {
                let mut lcg = Lcg::new(0x1f2e_3d4c);
                let mut got_noise = vec![0.0_f32; len];
                dispatch!(level, simd => decode_noise_simd(simd, &mut lcg, sf, &mut got_noise));
                let max_noise = got_noise
                    .iter()
                    .zip(ref_noise.iter())
                    .map(|(&a, &b)| (a - b).abs())
                    .fold(0.0_f32, f32::max);
                assert!(
                    max_noise < 1e-6,
                    "PNS len={len} level={lvl_name}: max_err={max_noise:.3e}"
                );

                let mut got_scaled = base_vals.clone();
                dispatch!(level, simd => simd_scale_inplace(simd, &mut got_scaled, 0.375));
                assert_eq!(
                    got_scaled, exp_scaled,
                    "simd_scale_inplace mismatch len={len} level={lvl_name}"
                );
            }
        }
    }

    #[test]
    fn huffman_tail_boundary_and_truncation_errors() {
        // CB1 codeword 40 (`0`, len 1) decodes quad (0, 0, 0, 0).
        // 1 byte of zeros = 8 codewords = 32 samples exact fit; 36 samples must error.
        let one_byte = [0x00u8; 1];
        let mut dst_ok = [1.0_f32; 32];
        let mut bs = BitReaderLtr::new(&one_byte);
        let (mut bits, mut n_bits) = (bs.get_bits(), bs.num_bits_left());
        decode_quads_signed_direct(
            &mut bs,
            &mut bits,
            &mut n_bits,
            &codebooks::CB1,
            2.0,
            &mut dst_ok,
        )
        .expect("8 CB1 zero-codewords fit in 1 byte");
        assert!(dst_ok.iter().all(|&x| x == 0.0));
        assert_eq!(n_bits, 0);

        let mut dst_short = [0.0_f32; 36];
        let mut bs = BitReaderLtr::new(&one_byte);
        let (mut bits, mut n_bits) = (bs.get_bits(), bs.num_bits_left());
        assert!(
            decode_quads_signed_direct(
                &mut bs,
                &mut bits,
                &mut n_bits,
                &codebooks::CB1,
                2.0,
                &mut dst_short
            )
            .is_err()
        );

        // CB11 escape at the <8-byte tail: codeword (0, 16) = index 16 ->
        // code 0x38e (10 bits) + 1 sign bit (1 = negative) + escape prefix 0 (1 bit)
        // + 4 escape value bits (0b0101 = 5 -> value 16 + 5 = 21) = 16 bits exact (2 bytes).
        let esc_val = 21usize;
        let bit_word: u16 = (0x38eu16 << 6) | (1u16 << 5) | 0b0_0101;
        let esc_bytes = bit_word.to_be_bytes();
        let mut dst_esc = [0.0_f32; 2];
        let mut bs = BitReaderLtr::new(&esc_bytes);
        let (mut bits, mut n_bits) = (bs.get_bits(), bs.num_bits_left());
        decode_pairs_escape_direct_unscaled(
            &mut bs,
            &mut bits,
            &mut n_bits,
            &codebooks::CB11,
            &mut dst_esc,
        )
        .expect("exact 2-byte CB11 escape tail should decode");
        let expected_b = -((esc_val as f32).powf(4.0 / 3.0));
        assert_eq!(dst_esc[0], 0.0);
        assert!((dst_esc[1] - expected_b).abs() < 1e-5);
        assert_eq!(n_bits, 0);

        // CB11 double escape (16, 16) = index 288: code 0x004 (5 bits) + signs 1,0 (2 bits)
        // + esc_a 0_0101 (5 bits -> 21) + esc_b 10_00011 (7 bits -> 35) = 19 bits in 3 bytes.
        let word24: u32 =
            (0x004u32 << 19) | (0b10u32 << 17) | (0b0_0101u32 << 12) | (0b10_00011u32 << 5);
        let dbl_bytes = [(word24 >> 16) as u8, (word24 >> 8) as u8, word24 as u8];
        let mut dst_dbl = [0.0_f32; 2];
        let mut bs = BitReaderLtr::new(&dbl_bytes);
        let (mut bits, mut n_bits) = (bs.get_bits(), bs.num_bits_left());
        decode_pairs_escape_direct_unscaled(
            &mut bs,
            &mut bits,
            &mut n_bits,
            &codebooks::CB11,
            &mut dst_dbl,
        )
        .expect("3-byte CB11 double escape tail should decode");
        assert!((dst_dbl[0] - -((21.0_f32).powf(4.0 / 3.0))).abs() < 1e-5);
        assert!((dst_dbl[1] - (35.0_f32).powf(4.0 / 3.0)).abs() < 1e-4);

        // Truncating to 1 byte must error cleanly without panicking.
        let mut bs = BitReaderLtr::new(&esc_bytes[..1]);
        let (mut bits, mut n_bits) = (bs.get_bits(), bs.num_bits_left());
        assert!(
            decode_pairs_escape_direct_unscaled(
                &mut bs,
                &mut bits,
                &mut n_bits,
                &codebooks::CB11,
                &mut dst_esc
            )
            .is_err()
        );
    }
}
