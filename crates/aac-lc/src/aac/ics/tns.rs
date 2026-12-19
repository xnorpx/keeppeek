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

use std::f32::consts;
use std::sync::LazyLock;

use crate::aac::common::*;
use crate::aac::ics::IcsInfo;
use crate::errors::Result;
use crate::io::BitReaderLtr;

const TNS_MAX_ORDER: usize = 20;
const TNS_MAX_LONG_BANDS: [usize; 12] = [31, 31, 34, 40, 42, 51, 46, 46, 42, 42, 42, 39];
const TNS_MAX_SHORT_BANDS: [usize; 12] = [9, 9, 10, 14, 14, 14, 14, 14, 14, 14, 14, 14];

struct TnsSinTables {
    bits3: [f32; 8],
    bits4: [f32; 16],
}

static TNS_SIN_TABLES: LazyLock<TnsSinTables> = LazyLock::new(|| {
    let mut bits3 = [0.0_f32; 8];
    let iqfac3 = (4.0 - 0.5) / consts::FRAC_PI_2;
    let iqfac3_m = (4.0 + 0.5) / consts::FRAC_PI_2;
    for (idx, slot) in bits3.iter_mut().enumerate() {
        let c = (idx as i8 - 4) as f32;
        *slot = (if c >= 0.0 { c / iqfac3 } else { c / iqfac3_m }).sin();
    }

    let mut bits4 = [0.0_f32; 16];
    let iqfac4 = (8.0 - 0.5) / consts::FRAC_PI_2;
    let iqfac4_m = (8.0 + 0.5) / consts::FRAC_PI_2;
    for (idx, slot) in bits4.iter_mut().enumerate() {
        let c = (idx as i8 - 8) as f32;
        *slot = (if c >= 0.0 { c / iqfac4 } else { c / iqfac4_m }).sin();
    }

    TnsSinTables { bits3, bits4 }
});

#[derive(Copy, Clone)]
struct TnsCoeffs {
    length: usize,
    order: usize,
    direction: bool,
    coef: [f32; TNS_MAX_ORDER + 1],
}

impl TnsCoeffs {
    const fn new() -> Self {
        Self {
            length: 0,
            order: 0,
            direction: false,
            coef: [0.0; TNS_MAX_ORDER + 1],
        }
    }

    fn read(
        &mut self,
        bs: &mut BitReaderLtr<'_>,
        long_win: bool,
        coef_res: bool,
        max_order: usize,
    ) -> Result<()> {
        self.length = bs.read_bits_leq32(if long_win { 6 } else { 4 })? as usize;
        self.order = bs.read_bits_leq32(if long_win { 5 } else { 3 })? as usize;

        validate!(self.order <= max_order);

        if self.order > 0 {
            self.direction = bs.read_bool()?;
            let coef_compress = bs.read_bool()?;

            let mut coef_res_bits = if coef_res { 4 } else { 3 };
            if coef_compress {
                coef_res_bits -= 1;
            }

            let sign_mask = 1u8 << (coef_res_bits - 1);
            let neg_mask = !((1u8 << coef_res_bits) - 1);
            let tables = &*TNS_SIN_TABLES;

            let mut tmp = [0.0_f32; TNS_MAX_ORDER];
            for el in &mut tmp[..self.order] {
                let val = bs.read_bits_leq32(coef_res_bits)? as u8;
                let signed = if (val & sign_mask) != 0 {
                    (val | neg_mask) as i8
                } else {
                    val as i8
                };
                *el = if coef_res {
                    tables.bits4[(signed + 8) as usize]
                } else {
                    tables.bits3[(signed + 4) as usize]
                };
            }

            // Convert reflection coefficients to LPC filter taps.
            let mut b = [0.0_f32; TNS_MAX_ORDER + 1];
            for m in 1..=self.order {
                let km = tmp[m - 1];
                for (i, slot) in b.iter_mut().enumerate().take(m).skip(1) {
                    *slot = km.mul_add(self.coef[m - i - 1], self.coef[i - 1]);
                }
                self.coef[..(m - 1)].copy_from_slice(&b[1..m]);
                self.coef[m - 1] = km;
            }
        }

        Ok(())
    }
}

#[derive(Copy, Clone)]
pub struct Tns {
    present: bool,
    n_filt: [usize; MAX_WINDOWS],
    coeffs: [[TnsCoeffs; 4]; MAX_WINDOWS],
}

impl Tns {
    pub const fn new() -> Self {
        Self {
            present: false,
            n_filt: [0; MAX_WINDOWS],
            coeffs: [[TnsCoeffs::new(); 4]; MAX_WINDOWS],
        }
    }

    #[inline(always)]
    pub const fn is_present(&self) -> bool {
        self.present
    }

    /// Reads TNS side information in place without zeroing unused filter slots.
    pub fn read_into(
        &mut self,
        bs: &mut BitReaderLtr<'_>,
        info: &IcsInfo,
        is_lc: bool,
    ) -> Result<()> {
        let tns_data_present = bs.read_bool()?;
        self.present = tns_data_present;
        if !tns_data_present {
            return Ok(());
        }

        let max_order = if !info.long_win {
            7
        } else if is_lc {
            12
        } else {
            TNS_MAX_ORDER
        };

        for w in 0..info.num_windows {
            let n_filt = bs.read_bits_leq32(if info.long_win { 2 } else { 1 })? as usize;
            self.n_filt[w] = n_filt;
            if n_filt == 0 {
                continue;
            }
            let coef_res = bs.read_bool()?;
            for coeff in &mut self.coeffs[w][..n_filt] {
                coeff.read(bs, info.long_win, coef_res, max_order)?;
            }
        }

        Ok(())
    }

    pub fn synth(
        &self,
        info: &IcsInfo,
        bands: &[usize],
        rate_idx: usize,
        coeffs: &mut [f32; 1024],
    ) {
        if !self.present {
            return;
        }
        let tns_max_bands = (if info.long_win {
            TNS_MAX_LONG_BANDS[rate_idx]
        } else {
            TNS_MAX_SHORT_BANDS[rate_idx]
        })
        .min(info.max_sfb);

        for w in 0..info.num_windows {
            let mut bottom = bands.len() - 1;
            for coeff in &self.coeffs[w][..self.n_filt[w]] {
                let top = bottom;
                bottom = top.saturating_sub(coeff.length);
                let order = coeff.order;
                if order == 0 {
                    continue;
                }
                let start = w * 128 + bands[bottom.min(tns_max_bands)];
                let end = w * 128 + bands[top.min(tns_max_bands)];
                if end <= start + 1 {
                    continue;
                }
                filter_slice(
                    &mut coeffs[start..end],
                    &coeff.coef[..order],
                    coeff.direction,
                );
            }
        }
    }
}

fn filter_slice(slice: &mut [f32], lpc: &[f32], direction: bool) {
    let order = lpc.len();
    let len = slice.len();
    debug_assert!(order > 0 && order <= TNS_MAX_ORDER);

    let mut neg_lpc = [0.0_f32; TNS_MAX_ORDER];
    for (dst, &c) in neg_lpc[..order].iter_mut().zip(lpc.iter()) {
        *dst = -c;
    }

    if !direction {
        let mut rev = [0.0_f32; TNS_MAX_ORDER];
        for j in 0..order {
            rev[j] = neg_lpc[order - 1 - j];
        }
        let warm = order.min(len);
        for i in 1..warm {
            let mut acc = slice[i];
            for j in 0..i {
                acc = slice[i - 1 - j].mul_add(neg_lpc[j], acc);
            }
            slice[i] = acc;
        }
        let rev = &rev[..order];
        for i in warm..len {
            let win = &slice[i - order..i];
            slice[i] = dot_add_unrolled4(slice[i], win, rev);
        }
    } else {
        let warm = order.min(len);
        for m in 1..warm {
            let i = len - 1 - m;
            let mut acc = slice[i];
            for j in 0..m {
                acc = slice[i + 1 + j].mul_add(neg_lpc[j], acc);
            }
            slice[i] = acc;
        }
        let neg = &neg_lpc[..order];
        for m in warm..len {
            let i = len - 1 - m;
            let win = &slice[i + 1..i + 1 + order];
            slice[i] = dot_add_unrolled4(slice[i], win, neg);
        }
    }
}

#[inline(always)]
fn dot_add_unrolled4(mut acc: f32, a: &[f32], b: &[f32]) -> f32 {
    debug_assert_eq!(a.len(), b.len());
    let (a4, a_rem) = a.as_chunks::<4>();
    let (b4, b_rem) = b.as_chunks::<4>();
    for (ca, cb) in a4.iter().zip(b4.iter()) {
        acc = ca[0].mul_add(cb[0], acc);
        acc = ca[1].mul_add(cb[1], acc);
        acc = ca[2].mul_add(cb[2], acc);
        acc = ca[3].mul_add(cb[3], acc);
    }
    for (&va, &vb) in a_rem.iter().zip(b_rem.iter()) {
        acc = va.mul_add(vb, acc);
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_tns_filter(slice: &mut [f32], lpc: &[f32], direction: bool) {
        let len = slice.len();
        let order = lpc.len();
        for m in 0..len {
            let idx = if direction { len - 1 - m } else { m };
            let mut acc = slice[idx];
            for (j, &tap) in lpc.iter().enumerate().take(order.min(m)) {
                let prev = if direction { idx + 1 + j } else { idx - 1 - j };
                acc = slice[prev].mul_add(-tap, acc);
            }
            slice[idx] = acc;
        }
    }

    #[test]
    fn tns_filter_both_directions_matches_naive_iir() {
        for direction in [false, true] {
            for order in [1usize, 2, 3, 4, 5, 7, 8, 12, 20] {
                let lpc: Vec<f32> = (0..order)
                    .map(|i| 0.04 * ((i as f32) * 0.7).sin() / (1.0 + i as f32))
                    .collect();
                for len in [2usize, 3, 5, 16, 128] {
                    let input: Vec<f32> = (0..len).map(|i| ((i as f32) * 0.29).sin()).collect();
                    let mut expected = input.clone();
                    let mut actual = input;
                    naive_tns_filter(&mut expected, &lpc, direction);
                    filter_slice(&mut actual, &lpc, direction);
                    let max_err = actual
                        .iter()
                        .zip(expected.iter())
                        .map(|(&a, &b)| (a - b).abs())
                        .fold(0.0_f32, f32::max);
                    assert!(
                        max_err < 1e-6,
                        "TNS dir={direction} order={order} len={len}: max_err={max_err:.3e}"
                    );
                }
            }
        }
    }
}
