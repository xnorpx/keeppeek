//! AVX2 short-term prediction and warped noise-shaping filter of the four
//! delayed-decision states (C `NSQ_del_dec_avx2.c`), through fearless_simd's
//! safe kernel API. State k sits in the low half of 64-bit lane k, so
//! `_mm256_mul_epi32` forms each silk_SMULWB product in one step.
#[cfg(target_arch = "x86")]
use core::arch::x86::*;
#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

use fearless_simd::{Avx2, i32x4, prelude::*};

use super::define::NSQ_LPC_BUF_LENGTH;
use super::nsq_del_dec::Lanes;

fearless_simd::kernel!(
    /// Returns the short-term prediction (Q14, shifted as in the scalar
    /// quantizer) and the AR noise-shaping feedback of every state, and
    /// advances `s_ar2_q14` by one sample.
    #[expect(
        clippy::too_many_arguments,
        reason = "SILK delayed-decision NSQ kernel mirrors libopus parameter set"
    )]
    pub(crate) fn short_prediction_and_shaping_avx2(
        simd: Avx2,
        s_lpc_q14: &[Lanes; NSQ_LPC_BUF_LENGTH],
        a_q12: &[i16],
        predict_order: usize,
        s_ar2_q14: &mut [Lanes],
        ar_shp_q13: &[i16],
        diff_q14: &Lanes,
        lf_ar_q14: &Lanes,
        warping_q16: i32,
        tilt_q14: i32,
    ) -> [Lanes; 2] {
        let load = |l: &Lanes| _mm256_cvtepi32_epi64(i32x4::from_slice(simd, l).into());
        let low_halves = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
        let store = |v: __m256i, l: &mut Lanes| {
            let v = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(v, low_halves));
            let v: i32x4<Avx2> = v.simd_into(simd);
            v.store_slice(l);
        };
        let coef = |c: i32| _mm256_set1_epi64x(c as i16 as i64);
        // silk_SMLAWB(a, b, c) of every lane, with c from `coef`.
        let smlawb = |a: __m256i, b: __m256i, c: __m256i| {
            _mm256_add_epi32(a, _mm256_srli_epi64(_mm256_mul_epi32(b, c), 16))
        };
        let mut out = [[0i32; 4]; 2];

        let mut pred = _mm256_set1_epi64x(predict_order as i64 >> 1);
        let lpc = s_lpc_q14[NSQ_LPC_BUF_LENGTH - predict_order..].iter().rev();
        for (s, &a) in lpc.zip(&a_q12[..predict_order]) {
            pred = smlawb(pred, load(s), coef(a as i32));
        }
        store(_mm256_slli_epi32(pred, 4), &mut out[0]);

        let s_ar2 = s_ar2_q14;
        let ar_shp = ar_shp_q13;
        let order = s_ar2.len();
        let w = coef(warping_q16);
        let mut tmp2 = smlawb(load(diff_q14), load(&s_ar2[0]), w);
        let mut tmp1 = smlawb(load(&s_ar2[0]), _mm256_sub_epi32(load(&s_ar2[1]), tmp2), w);
        store(tmp2, &mut s_ar2[0]);
        let mut n_ar = smlawb(
            _mm256_set1_epi64x(order as i64 >> 1),
            tmp2,
            coef(ar_shp[0] as i32),
        );
        for j in (1..order / 2).map(|h| 2 * h) {
            tmp2 = smlawb(
                load(&s_ar2[j - 1]),
                _mm256_sub_epi32(load(&s_ar2[j]), tmp1),
                w,
            );
            store(tmp1, &mut s_ar2[j - 1]);
            n_ar = smlawb(n_ar, tmp1, coef(ar_shp[j - 1] as i32));
            tmp1 = smlawb(
                load(&s_ar2[j]),
                _mm256_sub_epi32(load(&s_ar2[j + 1]), tmp2),
                w,
            );
            store(tmp2, &mut s_ar2[j]);
            n_ar = smlawb(n_ar, tmp2, coef(ar_shp[j] as i32));
        }
        store(tmp1, &mut s_ar2[order - 1]);
        n_ar = smlawb(n_ar, tmp1, coef(ar_shp[order - 1] as i32));
        n_ar = _mm256_slli_epi32(n_ar, 1);
        n_ar = smlawb(n_ar, load(lf_ar_q14), coef(tilt_q14));
        store(_mm256_slli_epi32(n_ar, 2), &mut out[1]);
        out
    }
);

fearless_simd::kernel!(
    /// Fused subframe AVX2 kernel for `silk_noise_shape_quantizer_del_dec`:
    /// pre-broadcasts LPC/shaping coefficients once per subframe and keeps the
    /// 4-state `s_lpc_q14` ring buffer and `s_ar2_q14` delay line in 64-bit
    /// AVX2 lanes across all samples of the subframe.
    #[expect(
        clippy::too_many_arguments,
        reason = "SILK delayed-decision NSQ kernel mirrors libopus parameter set"
    )]
    pub(crate) fn nsq_del_dec_subfr_avx2<const N: usize>(
        simd: Avx2,
        nsq: &mut super::structs::SilkNSQState,
        ps_del_dec: &mut [super::nsq_del_dec::NSQDelDecStruct; N],
        filters: &mut super::nsq_del_dec::NSQDelDecFilters,
        wide_round: bool,
        signal_type: i32,
        x_q10: &[i32],
        pulses: &mut [i8],
        pulses_offset: i32,
        xq_ptr: i32,
        s_ltp_q15: &mut [i32],
        delayed_ga_q10: &mut [i32],
        a_q12: &[i16],
        b_q14: &[i16],
        ar_shp_q13: &[i16],
        lag: i32,
        harm_shape_fir_packed_q14: i32,
        tilt_q14: i32,
        lf_shp_q14: i32,
        gain_q16: i32,
        lambda_q10: i32,
        offset_q10: i32,
        length: i32,
        subfr: i32,
        shaping_lpc_order: i32,
        predict_lpc_order: i32,
        warping_q16: i32,
        smpl_buf_idx: &mut i32,
        decision_delay: i32,
    ) {
        use super::define::*;
        use super::macros::*;
        use super::nsq::silk_quant_levels;
        use super::nsq_del_dec::NSQSampleStruct;

        let load = |l: &Lanes| _mm256_cvtepi32_epi64(i32x4::from_slice(simd, l).into());
        let low_halves = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
        let extract = |v: __m256i| -> Lanes {
            let v = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(v, low_halves));
            let v: i32x4<Avx2> = v.simd_into(simd);
            v.to_array()
        };
        let coef = |c: i32| _mm256_set1_epi64x(c as i16 as i64);
        let smlawb = |a: __m256i, b: __m256i, c: __m256i| {
            _mm256_add_epi32(a, _mm256_srli_epi64(_mm256_mul_epi32(b, c), 16))
        };

        let predict_order = predict_lpc_order as usize;
        let shaping_order = shaping_lpc_order as usize;
        let mut a_v = [_mm256_setzero_si256(); MAX_LPC_ORDER];
        for j in 0..predict_order {
            a_v[j] = coef(a_q12[j] as i32);
        }
        let mut ar_v = [_mm256_setzero_si256(); MAX_SHAPE_LPC_ORDER];
        for j in 0..shaping_order {
            ar_v[j] = coef(ar_shp_q13[j] as i32);
        }
        let w_v = coef(warping_q16);
        let tilt_v = coef(tilt_q14);
        let pred_init = _mm256_set1_epi64x(predict_order as i64 >> 1);
        let nar_init = _mm256_set1_epi64x(shaping_order as i64 >> 1);

        let mut s_lpc_v = [_mm256_setzero_si256(); NSQ_LPC_BUF_LENGTH];
        for (dst, src) in s_lpc_v.iter_mut().zip(&filters.s_lpc_q14) {
            *dst = load(src);
        }
        let mut s_ar2_v = [_mm256_setzero_si256(); MAX_SHAPE_LPC_ORDER];
        for (dst, src) in s_ar2_v[..shaping_order]
            .iter_mut()
            .zip(&filters.s_ar2_q14[..shaping_order])
        {
            *dst = load(src);
        }

        let mut ps_sample_state = [[NSQSampleStruct::default(); 2]; N];
        let gain_q10 = silk_rshift(gain_q16, 6);
        let pred_lag_ptr_base = nsq.s_ltp_buf_idx - lag + LTP_ORDER as i32 / 2;
        let shp_lag_ptr_base = nsq.s_ltp_shp_buf_idx - lag + HARM_SHAPE_FIR_TAPS as i32 / 2;

        for i in 0..length {
            let idx = i as usize;
            let mut ltp_pred_q14 = 0;
            if signal_type == TYPE_VOICED {
                let pred_lag_idx_calc = pred_lag_ptr_base + i;
                if pred_lag_idx_calc >= LTP_ORDER as i32
                    && pred_lag_idx_calc < s_ltp_q15.len() as i32
                {
                    let pred_lag_idx = pred_lag_idx_calc as usize;
                    ltp_pred_q14 = 2;
                    ltp_pred_q14 =
                        silk_smlawb(ltp_pred_q14, s_ltp_q15[pred_lag_idx], b_q14[0] as i32);
                    ltp_pred_q14 =
                        silk_smlawb(ltp_pred_q14, s_ltp_q15[pred_lag_idx - 1], b_q14[1] as i32);
                    ltp_pred_q14 =
                        silk_smlawb(ltp_pred_q14, s_ltp_q15[pred_lag_idx - 2], b_q14[2] as i32);
                    ltp_pred_q14 =
                        silk_smlawb(ltp_pred_q14, s_ltp_q15[pred_lag_idx - 3], b_q14[3] as i32);
                    ltp_pred_q14 =
                        silk_smlawb(ltp_pred_q14, s_ltp_q15[pred_lag_idx - 4], b_q14[4] as i32);
                    ltp_pred_q14 = silk_lshift(ltp_pred_q14, 1);
                }
            }

            let mut n_ltp_q14 = 0;
            if lag > 0 {
                let shp_lag_idx_calc = shp_lag_ptr_base + i;
                if shp_lag_idx_calc >= HARM_SHAPE_FIR_TAPS as i32
                    && shp_lag_idx_calc < nsq.s_ltp_shp_q14.len() as i32
                {
                    let shp_lag_idx = shp_lag_idx_calc as usize;
                    n_ltp_q14 = silk_smulwb(
                        silk_add_sat32(
                            nsq.s_ltp_shp_q14[shp_lag_idx],
                            nsq.s_ltp_shp_q14[shp_lag_idx - 2],
                        ),
                        harm_shape_fir_packed_q14,
                    );
                    n_ltp_q14 = silk_smlawt(
                        n_ltp_q14,
                        nsq.s_ltp_shp_q14[shp_lag_idx - 1],
                        harm_shape_fir_packed_q14,
                    );
                    n_ltp_q14 = silk_sub_lshift32(ltp_pred_q14, n_ltp_q14, 2);
                }
            }

            let mut diff_q14 = [0i32; NSQ_MAX_STATES_OPERATING];
            let mut lf_ar_q14 = [0i32; NSQ_MAX_STATES_OPERATING];
            for k in 0..N {
                let ps_dd = &mut ps_del_dec[k];
                ps_dd.seed = silk_rand(ps_dd.seed);
                diff_q14[k] = ps_dd.diff_q14;
                lf_ar_q14[k] = ps_dd.lf_ar_q14;
            }

            // Short-term LPC prediction from 16-entry circular buffer.
            let mut pred = pred_init;
            let head = idx + NSQ_LPC_BUF_LENGTH - 1;
            for j in 0..predict_order {
                pred = smlawb(pred, s_lpc_v[(head - j) & 15], a_v[j]);
            }
            let lpc_pred_q14 = extract(_mm256_slli_epi32(pred, 4));

            // Warped AR noise-shaping filter kept in 64-bit AVX2 lanes.
            let mut tmp2 = smlawb(load(&diff_q14), s_ar2_v[0], w_v);
            let mut tmp1 = smlawb(s_ar2_v[0], _mm256_sub_epi32(s_ar2_v[1], tmp2), w_v);
            s_ar2_v[0] = tmp2;
            let mut n_ar = smlawb(nar_init, tmp2, ar_v[0]);
            for j in (2..shaping_order).step_by(2) {
                tmp2 = smlawb(s_ar2_v[j - 1], _mm256_sub_epi32(s_ar2_v[j], tmp1), w_v);
                s_ar2_v[j - 1] = tmp1;
                n_ar = smlawb(n_ar, tmp1, ar_v[j - 1]);
                tmp1 = smlawb(s_ar2_v[j], _mm256_sub_epi32(s_ar2_v[j + 1], tmp2), w_v);
                s_ar2_v[j] = tmp2;
                n_ar = smlawb(n_ar, tmp2, ar_v[j]);
            }
            s_ar2_v[shaping_order - 1] = tmp1;
            n_ar = smlawb(n_ar, tmp1, ar_v[shaping_order - 1]);
            n_ar = _mm256_slli_epi32(n_ar, 1);
            n_ar = smlawb(n_ar, load(&lf_ar_q14), tilt_v);
            let n_ar_q14 = extract(_mm256_slli_epi32(n_ar, 2));

            let x_cur = x_q10[idx];
            let x_cur_q14 = silk_lshift(x_cur, 4);
            let smpl_cur = (*smpl_buf_idx as usize).min(DECISION_DELAY - 1);
            for k in 0..N {
                let ps_dd = &mut ps_del_dec[k];
                let ps_ss = &mut ps_sample_state[k];
                let lpc_pred = lpc_pred_q14[k];
                let nar = n_ar_q14[k];

                let mut n_lf_q14 = silk_smulwb(ps_dd.shape_q14[smpl_cur], lf_shp_q14);
                n_lf_q14 = silk_smlawt(n_lf_q14, ps_dd.lf_ar_q14, lf_shp_q14);
                n_lf_q14 = silk_lshift(n_lf_q14, 2);

                let tmp1_val = silk_sub_sat32(
                    silk_add32_ovflw(n_ltp_q14, lpc_pred),
                    silk_add_sat32(nar, n_lf_q14),
                );
                let r_q10 = x_cur - silk_rshift_round(tmp1_val, 4);
                let r_q10_signed = if ps_dd.seed < 0 { -r_q10 } else { r_q10 };
                let r_q10_signed = silk_limit_32(r_q10_signed, -(31 << 10), 30 << 10);

                let (q1_q10_val, q2_q10_val, rd1_q10, rd2_q10) =
                    silk_quant_levels(r_q10_signed, offset_q10, lambda_q10);

                let rr1 = r_q10_signed - q1_q10_val;
                let rd1_final = silk_rshift(silk_smlabb(rd1_q10, rr1, rr1), 10);
                let rr2 = r_q10_signed - q2_q10_val;
                let rd2_final = silk_rshift(silk_smlabb(rd2_q10, rr2, rr2), 10);

                if rd1_final < rd2_final {
                    ps_ss[0].rd_q10 = ps_dd.rd_q10 + rd1_final;
                    ps_ss[1].rd_q10 = ps_dd.rd_q10 + rd2_final;
                    ps_ss[0].q_q10 = q1_q10_val;
                    ps_ss[1].q_q10 = q2_q10_val;
                } else {
                    ps_ss[0].rd_q10 = ps_dd.rd_q10 + rd2_final;
                    ps_ss[1].rd_q10 = ps_dd.rd_q10 + rd1_final;
                    ps_ss[0].q_q10 = q2_q10_val;
                    ps_ss[1].q_q10 = q1_q10_val;
                }

                for ss in ps_ss.iter_mut() {
                    let mut exc_q14 = silk_lshift(ss.q_q10, 4);
                    if ps_dd.seed < 0 {
                        exc_q14 = -exc_q14;
                    }
                    let lpc_exc_q14 = silk_add32(exc_q14, ltp_pred_q14);
                    let xq_q14 = silk_add32_ovflw(lpc_exc_q14, lpc_pred);
                    ss.diff_q14 = silk_sub32_ovflw(xq_q14, x_cur_q14);
                    let s_lf_ar_shp_q14 = silk_sub32_ovflw(ss.diff_q14, nar);
                    ss.s_ltp_shp_q14 = silk_sub_sat32(s_lf_ar_shp_q14, n_lf_q14);
                    ss.lf_ar_q14 = s_lf_ar_shp_q14;
                    ss.lpc_exc_q14 = lpc_exc_q14;
                    ss.xq_q14 = xq_q14;
                }
            }

            *smpl_buf_idx = (*smpl_buf_idx - 1 + DECISION_DELAY as i32) % DECISION_DELAY as i32;
            let last_smple_idx =
                ((*smpl_buf_idx + decision_delay) % DECISION_DELAY as i32) as usize;

            let mut winner_ind = 0;
            let mut rd_min_q10 = ps_sample_state[0][0].rd_q10;
            for (k, state) in ps_sample_state.iter().enumerate().skip(1) {
                if state[0].rd_q10 < rd_min_q10 {
                    rd_min_q10 = state[0].rd_q10;
                    winner_ind = k;
                }
            }

            let winner_rand_state = ps_del_dec[winner_ind].rand_state[last_smple_idx];
            for k in 0..N {
                if ps_del_dec[k].rand_state[last_smple_idx] != winner_rand_state {
                    ps_sample_state[k][0].rd_q10 =
                        ps_sample_state[k][0].rd_q10.saturating_add(i32::MAX >> 4);
                    ps_sample_state[k][1].rd_q10 =
                        ps_sample_state[k][1].rd_q10.saturating_add(i32::MAX >> 4);
                }
            }

            let mut rd_max_q10 = ps_sample_state[0][0].rd_q10;
            let mut rd_max_ind = 0;
            let mut rd_min_q10_2 = ps_sample_state[0][1].rd_q10;
            let mut rd_min_ind = 0;
            for (k, state) in ps_sample_state.iter().enumerate().skip(1) {
                if state[0].rd_q10 > rd_max_q10 {
                    rd_max_q10 = state[0].rd_q10;
                    rd_max_ind = k;
                }
                if state[1].rd_q10 < rd_min_q10_2 {
                    rd_min_q10_2 = state[1].rd_q10;
                    rd_min_ind = k;
                }
            }

            if rd_min_q10_2 < rd_max_q10 {
                if rd_min_ind != rd_max_ind {
                    let (min_state, max_state) = if rd_min_ind < rd_max_ind {
                        let (left, right) = ps_del_dec.split_at_mut(rd_max_ind);
                        (&left[rd_min_ind], &mut right[0])
                    } else {
                        let (left, right) = ps_del_dec.split_at_mut(rd_min_ind);
                        (&right[0], &mut left[rd_max_ind])
                    };
                    let mut perm = [0i32, 1, 2, 3, 4, 5, 6, 7];
                    perm[2 * rd_max_ind] = (2 * rd_min_ind) as i32;
                    perm[2 * rd_max_ind + 1] = (2 * rd_min_ind + 1) as i32;
                    let mask = _mm256_setr_epi32(
                        perm[0], perm[1], perm[2], perm[3], perm[4], perm[5], perm[6], perm[7],
                    );
                    for v in s_lpc_v
                        .iter_mut()
                        .chain(s_ar2_v[..shaping_order].iter_mut())
                    {
                        *v = _mm256_permutevar8x32_epi32(*v, mask);
                    }
                    *max_state = *min_state;
                }
                ps_sample_state[rd_max_ind][0] = ps_sample_state[rd_min_ind][1];
            }

            let ps_dd = &ps_del_dec[winner_ind];
            if subfr > 0 || i >= decision_delay {
                let pulse_idx = (pulses_offset + i - decision_delay) as isize;
                let xq_idx = (xq_ptr + i - decision_delay) as isize;
                let shp_idx = (nsq.s_ltp_shp_buf_idx - decision_delay) as isize;
                let ltp_idx = (nsq.s_ltp_buf_idx - decision_delay) as isize;

                if pulse_idx >= 0 && pulse_idx < pulses.len() as isize {
                    pulses[pulse_idx as usize] =
                        silk_rshift_round(ps_dd.q_q10[last_smple_idx], 10) as i8;
                }
                if xq_idx >= 0 && xq_idx < nsq.xq.len() as isize {
                    nsq.xq[xq_idx as usize] = super::nsq_del_dec::xq_out_pub(
                        ps_dd.xq_q14[last_smple_idx],
                        delayed_ga_q10[last_smple_idx],
                        8,
                        wide_round,
                    );
                }
                if shp_idx >= 0 && shp_idx < nsq.s_ltp_shp_q14.len() as isize {
                    nsq.s_ltp_shp_q14[shp_idx as usize] = ps_dd.shape_q14[last_smple_idx];
                }
                if ltp_idx >= 0 && ltp_idx < s_ltp_q15.len() as isize {
                    s_ltp_q15[ltp_idx as usize] = ps_dd.pred_q15[last_smple_idx];
                }
            }
            nsq.s_ltp_shp_buf_idx += 1;
            nsq.s_ltp_buf_idx += 1;

            let smpl_next = (*smpl_buf_idx as usize).min(DECISION_DELAY - 1);
            let mut next_xq = [0i32; NSQ_MAX_STATES_OPERATING];
            for k in 0..N {
                let ps_ss = &ps_sample_state[k][0];
                let ps_dd = &mut ps_del_dec[k];
                ps_dd.lf_ar_q14 = ps_ss.lf_ar_q14;
                ps_dd.diff_q14 = ps_ss.diff_q14;
                next_xq[k] = ps_ss.xq_q14;
                ps_dd.xq_q14[smpl_next] = ps_ss.xq_q14;
                ps_dd.q_q10[smpl_next] = ps_ss.q_q10;
                ps_dd.pred_q15[smpl_next] = silk_lshift(ps_ss.lpc_exc_q14, 1);
                ps_dd.shape_q14[smpl_next] = ps_ss.s_ltp_shp_q14;
                ps_dd.seed = silk_add32_ovflw(ps_dd.seed, silk_rshift_round(ps_ss.q_q10, 10));
                ps_dd.rand_state[smpl_next] = ps_dd.seed;
                ps_dd.rd_q10 = ps_ss.rd_q10;
            }
            s_lpc_v[idx & 15] = load(&next_xq);
            delayed_ga_q10[smpl_next] = gain_q10;
        }

        let len = length as usize;
        for k in 0..NSQ_LPC_BUF_LENGTH {
            let row = extract(s_lpc_v[(len + k) & 15]);
            filters.s_lpc_q14[k] = row;
            filters.s_lpc_q14[len + k] = row;
        }
        for (dst, &src) in filters.s_ar2_q14[..shaping_order]
            .iter_mut()
            .zip(&s_ar2_v[..shaping_order])
        {
            *dst = extract(src);
        }
    }
);
