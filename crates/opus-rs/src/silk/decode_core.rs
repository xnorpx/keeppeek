use crate::silk::decoder_structs::{SilkDecoderControl, SilkDecoderState};
use crate::silk::define::*;
use crate::silk::macros::*;
use crate::silk::tables::SILK_QUANTIZATION_OFFSETS_Q10;

pub fn silk_decode_core(
    ps_dec: &mut SilkDecoderState,
    ps_dec_ctrl: &mut SilkDecoderControl,
    xq: &mut [i16],
    pulses: &[i16],
) {
    let nlsf_interpolation_flag = if ps_dec.indices.nlsf_interp_coef_q2 < 4 {
        1
    } else {
        0
    };

    let offset_q10 = SILK_QUANTIZATION_OFFSETS_Q10[(ps_dec.indices.signal_type >> 1) as usize]
        [ps_dec.indices.quant_offset_type as usize] as i32;

    let mut rand_seed = ps_dec.indices.seed as i32;
    let frame_len = ps_dec.frame_length as usize;
    for (exc, &pulse) in ps_dec.exc_q14[..frame_len]
        .iter_mut()
        .zip(&pulses[..frame_len])
    {
        rand_seed = silk_rand(rand_seed);
        let mut val = (pulse as i32) << 14;
        if val > 0 {
            val -= QUANT_LEVEL_ADJUST_Q10 << 4;
        } else if val < 0 {
            val += QUANT_LEVEL_ADJUST_Q10 << 4;
        }
        val += offset_q10 << 4;
        if rand_seed < 0 {
            val = -val;
        }
        *exc = val;
        rand_seed = silk_add32_ovflw(rand_seed, pulse as i32);
    }

    let mut s_lpc_q14: [i32; MAX_SUB_FRAME_LENGTH + MAX_LPC_ORDER] =
        [0; MAX_SUB_FRAME_LENGTH + MAX_LPC_ORDER];
    s_lpc_q14[..MAX_LPC_ORDER].copy_from_slice(&ps_dec.s_lpc_q14_buf);

    let mut pexc_q14_idx: usize = 0;
    let mut pxq_idx: usize = 0;
    let mut s_ltp_buf_idx = ps_dec.ltp_mem_length;

    let s_ltp_q15_len = ps_dec.ltp_mem_length as usize + ps_dec.frame_length as usize;
    let s_ltp_len = ps_dec.ltp_mem_length as usize;

    const MAX_S_LTP_Q15: usize = 640;
    const MAX_S_LTP: usize = 320;
    debug_assert!(s_ltp_q15_len <= MAX_S_LTP_Q15);
    debug_assert!(s_ltp_len <= MAX_S_LTP);
    let mut s_ltp_q15_buf = [0i32; MAX_S_LTP_Q15];
    let s_ltp_q15 = &mut s_ltp_q15_buf[..s_ltp_q15_len];
    let mut s_ltp_buf = [0i16; MAX_S_LTP];
    let s_ltp = &mut s_ltp_buf[..s_ltp_len];

    let mut res_q14_buf: [i32; MAX_SUB_FRAME_LENGTH] = [0; MAX_SUB_FRAME_LENGTH];

    for k in 0..ps_dec.nb_subfr as usize {
        let a_q12 = &ps_dec_ctrl.pred_coef_q12[k >> 1];
        let mut b_q14 = [0i16; LTP_ORDER];
        b_q14.copy_from_slice(&ps_dec_ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER]);
        let signal_type = ps_dec.indices.signal_type;

        let mut inv_gain_q31 = silk_inverse32_varq(ps_dec_ctrl.gains_q16[k], 47);

        let gain_adj_q16 = if ps_dec_ctrl.gains_q16[k] != ps_dec.prev_gain_q16 {
            let adj = silk_div32_varq(ps_dec.prev_gain_q16, ps_dec_ctrl.gains_q16[k], 16);

            for slot in &mut s_lpc_q14[..MAX_LPC_ORDER] {
                *slot = silk_smulww(adj, *slot);
            }
            adj
        } else {
            1 << 16
        };

        ps_dec.prev_gain_q16 = ps_dec_ctrl.gains_q16[k];

        let (eff_signal_type, eff_pitch_l) = if ps_dec.loss_cnt > 0
            && ps_dec.prev_signal_type == TYPE_VOICED
            && ps_dec.indices.signal_type as i32 != TYPE_VOICED
            && k < MAX_NB_SUBFR / 2
        {
            // Avoid an abrupt switch from voiced concealment to unvoiced
            // decoding: a weak pitch tap at the last concealed lag.
            b_q14 = [0; LTP_ORDER];
            b_q14[LTP_ORDER / 2] = 4096; // 0.25 in Q14
            // libopus writes the tap and the lag into the decoder control
            // (B_Q14 points into LTPCoef_Q14), where OSCE reads them.
            ps_dec_ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER].copy_from_slice(&b_q14);
            ps_dec_ctrl.pitch_l[k] = ps_dec.lag_prev;
            (TYPE_VOICED, ps_dec.lag_prev)
        } else {
            (signal_type as i32, ps_dec_ctrl.pitch_l[k])
        };

        let mut lag = 0;
        if eff_signal_type == TYPE_VOICED {
            // Clamp the lag to the geometry of the CURRENT frame rate. The
            // loss-recovery path above can surface `lag_prev` from a previous
            // higher-bandwidth frame (e.g. 288 at 16 kHz); without this clamp
            // the LTP rewihiten loop and the pred_lag pointer below index out
            // of bounds after a WB -> NB switch under packet loss
            // (issue #27 deep scan). libopus keeps this invariant via the
            // lagPrev reset in silk_decoder_set_fs.
            lag = eff_pitch_l.clamp(2 * ps_dec.fs_khz, 18 * ps_dec.fs_khz);

            if k == 0 || (k == 2 && nlsf_interpolation_flag != 0) {
                // Guard against a negative start index from corrupted lag state
                // (debug builds asserted this; release must not index OOB,
                // issue #27 deep-scan).
                let start_idx =
                    (ps_dec.ltp_mem_length - lag - ps_dec.lpc_order - (LTP_ORDER / 2) as i32)
                        .max(0);

                if k == 2 {
                    let copy_start = ps_dec.ltp_mem_length as usize;
                    let copy_len = 2 * ps_dec.subfr_length as usize;
                    ps_dec.out_buf[copy_start..copy_start + copy_len]
                        .copy_from_slice(&xq[0..copy_len]);
                }

                let filter_input_offset = start_idx as usize + k * ps_dec.subfr_length as usize;
                let filter_len = (ps_dec.ltp_mem_length - start_idx) as usize;
                silk_lpc_analysis_filter_offset(
                    s_ltp,
                    start_idx as usize,
                    &ps_dec.out_buf,
                    filter_input_offset,
                    a_q12,
                    filter_len,
                    ps_dec.lpc_order as usize,
                );

                if k == 0 {
                    inv_gain_q31 =
                        silk_lshift(silk_smulwb(inv_gain_q31, ps_dec_ctrl.ltp_scale_q14), 2);
                }
                let count = (lag + LTP_ORDER as i32 / 2) as usize;
                let dst_start = s_ltp_buf_idx as usize - count;
                let src_start = ps_dec.ltp_mem_length as usize - count;
                crate::silk::simd_dec::scale_ltp_i16_simd(
                    &mut s_ltp_q15[dst_start..dst_start + count],
                    &s_ltp[src_start..src_start + count],
                    inv_gain_q31,
                );
            } else if gain_adj_q16 != (1 << 16) {
                let count = (lag + LTP_ORDER as i32 / 2) as usize;
                let dst_start = s_ltp_buf_idx as usize - count;
                crate::silk::simd_dec::scale_ltp_i32_simd(
                    &mut s_ltp_q15[dst_start..dst_start + count],
                    gain_adj_q16,
                );
            }
        }

        let subfr_len = ps_dec.subfr_length as usize;
        let res_q14: &[i32] = if eff_signal_type == TYPE_VOICED {
            let pred_lag_ptr_start = (s_ltp_buf_idx - lag + LTP_ORDER as i32 / 2) as usize;
            let (b0, b1, b2, b3, b4) = (
                b_q14[0] as i32,
                b_q14[1] as i32,
                b_q14[2] as i32,
                b_q14[3] as i32,
                b_q14[4] as i32,
            );
            for (i, res) in res_q14_buf[..subfr_len].iter_mut().enumerate() {
                let p = pred_lag_ptr_start + i;
                let mut ltp_pred_q13 = silk_smlawb(2, s_ltp_q15[p], b0);
                ltp_pred_q13 = silk_smlawb(ltp_pred_q13, s_ltp_q15[p - 1], b1);
                ltp_pred_q13 = silk_smlawb(ltp_pred_q13, s_ltp_q15[p - 2], b2);
                ltp_pred_q13 = silk_smlawb(ltp_pred_q13, s_ltp_q15[p - 3], b3);
                ltp_pred_q13 = silk_smlawb(ltp_pred_q13, s_ltp_q15[p - 4], b4);

                *res = silk_add_lshift32(ps_dec.exc_q14[pexc_q14_idx + i], ltp_pred_q13, 1);

                s_ltp_q15[s_ltp_buf_idx as usize] = *res << 1;
                s_ltp_buf_idx += 1;
            }
            &res_q14_buf[..subfr_len]
        } else {
            &ps_dec.exc_q14[pexc_q14_idx..pexc_q14_idx + subfr_len]
        };

        let gain_q10 = ps_dec_ctrl.gains_q16[k] >> 6;
        if !crate::silk::simd_dec::lpc_synth_subfr_simd(
            &mut s_lpc_q14,
            res_q14,
            a_q12,
            ps_dec.lpc_order as usize,
            gain_q10,
            &mut xq[pxq_idx..pxq_idx + subfr_len],
            subfr_len,
        ) {
            for (i, &res) in res_q14.iter().enumerate() {
                let hist: &[i32; MAX_LPC_ORDER] =
                    s_lpc_q14[i..i + MAX_LPC_ORDER].try_into().unwrap();
                let mut lpc_pred_q10: i32 = ps_dec.lpc_order >> 1;
                for (j, &a) in a_q12[..ps_dec.lpc_order as usize].iter().enumerate() {
                    lpc_pred_q10 = silk_smlawb(lpc_pred_q10, hist[MAX_LPC_ORDER - 1 - j], a as i32);
                }

                s_lpc_q14[MAX_LPC_ORDER + i] =
                    silk_add_sat32(res, silk_lshift_sat32(lpc_pred_q10, 4));

                let product = silk_smulww(s_lpc_q14[MAX_LPC_ORDER + i], gain_q10);
                xq[pxq_idx + i] = silk_sat16(silk_rshift_round(product, 8)) as i16;
            }
        }

        for i in 0..MAX_LPC_ORDER {
            s_lpc_q14[i] = s_lpc_q14[ps_dec.subfr_length as usize + i];
        }
        pexc_q14_idx += ps_dec.subfr_length as usize;
        pxq_idx += ps_dec.subfr_length as usize;
    }

    ps_dec
        .s_lpc_q14_buf
        .copy_from_slice(&s_lpc_q14[..MAX_LPC_ORDER]);
}

fn silk_lpc_analysis_filter_offset(
    out: &mut [i16],
    out_offset: usize,
    input: &[i16],
    input_offset: usize,
    b: &[i16],
    len: usize,
    d: usize,
) {
    if crate::silk::simd_dec::lpc_analysis_filter_simd(
        &mut out[out_offset..],
        &input[input_offset..],
        b,
        len,
        d,
    ) {
        return;
    }
    for ix in 0..d {
        out[out_offset + ix] = 0;
    }

    for ix in d..len {
        let hist = &input[input_offset + ix - d..input_offset + ix];
        let out32_q12 = hist.iter().rev().zip(&b[..d]).fold(0i32, |acc, (&x, &c)| {
            acc.wrapping_add(silk_smulbb(x as i32, c as i32))
        });

        let out32_q12 = ((input[input_offset + ix] as i32) << 12).wrapping_sub(out32_q12);

        let out32 = silk_rshift_round(out32_q12, 12);

        out[out_offset + ix] = silk_sat16(out32) as i16;
    }
}
