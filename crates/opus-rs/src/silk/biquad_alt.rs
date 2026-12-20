use crate::silk::macros::*;

/// `input` is read through `sample`, which yields the 16-bit input value.
pub fn silk_biquad_alt_stride1<T: Copy>(
    input: &[T],
    sample: impl Fn(T) -> i16,
    b_q28: &[i32; 3],
    a_q28: &[i32; 2],
    s: &mut [i32; 2],
    output: &mut [i16],
) {
    let len = input.len().min(output.len());

    let a0_l_q28 = (-a_q28[0]) & 0x00003FFF;
    let a0_u_q28 = (-a_q28[0]) >> 14;
    let a1_l_q28 = (-a_q28[1]) & 0x00003FFF;
    let a1_u_q28 = (-a_q28[1]) >> 14;

    let (mut s0, mut s1) = (s[0], s[1]);
    let (b0, b1, b2) = (b_q28[0], b_q28[1], b_q28[2]);
    for (&inp, out) in input[..len].iter().zip(&mut output[..len]) {
        let inval = sample(inp) as i32;
        let out32_q14 = silk_smlawb(s0, b0, inval) << 2;

        s0 = s1 + silk_rshift_round(silk_smulwb(out32_q14, a0_l_q28), 14);
        s0 = silk_smlawb(s0, out32_q14, a0_u_q28);
        s0 = silk_smlawb(s0, b1, inval);

        s1 = silk_rshift_round(silk_smulwb(out32_q14, a1_l_q28), 14);
        s1 = silk_smlawb(s1, out32_q14, a1_u_q28);
        s1 = silk_smlawb(s1, b2, inval);

        *out = silk_sat16(silk_rshift(out32_q14 + (1 << 14) - 1, 14)) as i16;
    }
    s[0] = s0;
    s[1] = s1;
}

/// `input` is read through `sample`, which yields the 16-bit input value.
pub fn silk_biquad_alt_stride2<T: Copy>(
    input: &[T],
    sample: impl Fn(T) -> i16,
    b_q28: &[i32; 3],
    a_q28: &[i32; 2],
    s: &mut [i32; 4],
    output: &mut [i16],
    len: usize,
) {
    let a0_l_q28 = (-a_q28[0]) & 0x00003FFF;
    let a0_u_q28 = (-a_q28[0]) >> 14;
    let a1_l_q28 = (-a_q28[1]) & 0x00003FFF;
    let a1_u_q28 = (-a_q28[1]) >> 14;
    let (mut s0, mut s1, mut s2, mut s3) = (s[0], s[1], s[2], s[3]);
    let (b0, b1, b2) = (b_q28[0], b_q28[1], b_q28[2]);

    for (inp, out) in input[..2 * len]
        .as_chunks::<2>()
        .0
        .iter()
        .zip(output[..2 * len].as_chunks_mut::<2>().0)
    {
        let in0 = sample(inp[0]) as i32;
        let in1 = sample(inp[1]) as i32;
        let out32_q14_0 = silk_smlawb(s0, b0, in0) << 2;
        let out32_q14_1 = silk_smlawb(s2, b0, in1) << 2;

        s0 = s1 + silk_rshift_round(silk_smulwb(out32_q14_0, a0_l_q28), 14);
        s2 = s3 + silk_rshift_round(silk_smulwb(out32_q14_1, a0_l_q28), 14);
        s0 = silk_smlawb(s0, out32_q14_0, a0_u_q28);
        s2 = silk_smlawb(s2, out32_q14_1, a0_u_q28);
        s0 = silk_smlawb(s0, b1, in0);
        s2 = silk_smlawb(s2, b1, in1);

        s1 = silk_rshift_round(silk_smulwb(out32_q14_0, a1_l_q28), 14);
        s3 = silk_rshift_round(silk_smulwb(out32_q14_1, a1_l_q28), 14);
        s1 = silk_smlawb(s1, out32_q14_0, a1_u_q28);
        s3 = silk_smlawb(s3, out32_q14_1, a1_u_q28);
        s1 = silk_smlawb(s1, b2, in0);
        s3 = silk_smlawb(s3, b2, in1);

        out[0] = silk_sat16(silk_rshift(out32_q14_0 + (1 << 14) - 1, 14)) as i16;
        out[1] = silk_sat16(silk_rshift(out32_q14_1 + (1 << 14) - 1, 14)) as i16;
    }
    s[0] = s0;
    s[1] = s1;
    s[2] = s2;
    s[3] = s3;
}
