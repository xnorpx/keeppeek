pub fn annexb_to_avcc(annexb: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(annexb.len().saturating_add(16));
    annexb_to_avcc_into(annexb, &mut result);
    result
}

/// Converts Annex-B NAL units into 4-byte length-prefixed AVCC bytes inside `out`.
pub fn annexb_to_avcc_into(annexb: &[u8], out: &mut Vec<u8>) {
    out.clear();
    let Some((mut sc_pos, mut sc_len)) = find_next_start_code(annexb, 0) else {
        return;
    };
    out.reserve(annexb.len().saturating_add(16));

    loop {
        let nalu_start = sc_pos + sc_len;
        let next = find_next_start_code(annexb, nalu_start);
        let nalu_end = next.map_or(annexb.len(), |(pos, _)| pos);
        let nalu = &annexb[nalu_start..nalu_end];
        if !nalu.is_empty() {
            let nalu_len = u32::try_from(nalu.len()).expect("NAL unit length must fit u32");
            out.extend_from_slice(&nalu_len.to_be_bytes());
            out.extend_from_slice(nalu);
        }
        let Some((next_pos, next_len)) = next else {
            break;
        };
        sc_pos = next_pos;
        sc_len = next_len;
    }
}

/// Finds the earliest 3-byte (`00 00 01`) or 4-byte (`00 00 00 01`) Annex-B start code at or after `pos`.
fn find_next_start_code(data: &[u8], pos: usize) -> Option<(usize, usize)> {
    let slice = data.get(pos..)?;
    if slice.len() < 3 {
        return None;
    }
    let scan_len = slice.len() - 2;
    let a_all = &slice[..scan_len];
    let b_all = &slice[1..scan_len + 1];
    let c_all = &slice[2..scan_len + 2];
    let (a_blocks, _) = a_all.as_chunks::<64>();
    let (b_blocks, _) = b_all.as_chunks::<64>();
    let (c_blocks, _) = c_all.as_chunks::<64>();

    // Every 3-byte or 4-byte start code ends with `00 00 01`. Comparing three shifted 64-byte
    // windows lets LLVM auto-vectorize safely and skips isolated `0x01`, `00 00 03`, and zero runs.
    let mut offset = 0usize;
    for ((a, b), c) in a_blocks.iter().zip(b_blocks.iter()).zip(c_blocks.iter()) {
        let mut no_match = 1u8;
        for i in 0..64 {
            no_match &= u8::from((a[i] | b[i] | (c[i] ^ 1)) != 0);
        }
        if no_match == 0 {
            for i in 0..64 {
                if (a[i] | b[i] | (c[i] ^ 1)) == 0 {
                    return Some(start_code_span(data, pos, pos + offset + i));
                }
            }
            unreachable!("64-byte match flag cleared without a 00 00 01 triple at offset {offset}");
        }
        offset += 64;
    }

    for i in offset..scan_len {
        if a_all[i] == 0 && b_all[i] == 0 && c_all[i] == 1 {
            return Some(start_code_span(data, pos, pos + i));
        }
    }
    None
}

#[inline]
fn start_code_span(data: &[u8], pos: usize, three_byte_start: usize) -> (usize, usize) {
    debug_assert!(
        three_byte_start >= pos && three_byte_start + 2 < data.len(),
        "start code index {three_byte_start} out of bounds for len {} from pos {pos}",
        data.len()
    );
    debug_assert_eq!(
        &data[three_byte_start..three_byte_start + 3],
        &[0, 0, 1],
        "matched bytes must equal 00 00 01"
    );
    if three_byte_start > pos && data[three_byte_start - 1] == 0 {
        (three_byte_start - 1, 4)
    } else {
        (three_byte_start, 3)
    }
}

pub fn avcc_to_annexb(avcc: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(avcc.len());
    avcc_to_annexb_into(avcc, &mut result);
    result
}

/// Converts 4-byte length-prefixed AVCC NAL units into Annex-B bytes inside `out`.
pub fn avcc_to_annexb_into(avcc: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(avcc.len());
    for_each_avcc_nalu(avcc, |nalu| {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nalu);
    });
}

/// Borrows the latest H.264 SPS and PPS NAL slices directly from `avcc`.
pub fn extract_h264_sps_pps_slices(avcc: &[u8]) -> (Option<&[u8]>, Option<&[u8]>) {
    let mut sps = None;
    let mut pps = None;
    for_each_avcc_nalu(avcc, |nalu| {
        if nalu.is_empty() {
            return;
        }
        let nal_type = nalu[0] & 0x1F;
        match nal_type {
            7 => sps = Some(nalu),
            8 => pps = Some(nalu),
            _ => {}
        }
    });
    (sps, pps)
}

pub fn extract_h264_sps_pps(avcc: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    let (sps, pps) = extract_h264_sps_pps_slices(avcc);
    (sps.map(<[u8]>::to_vec), pps.map(<[u8]>::to_vec))
}

pub fn has_h264_parameter_sets(avcc: &[u8]) -> bool {
    any_avcc_nalu(avcc, |nalu| {
        nalu.first()
            .is_some_and(|header| matches!(header & 0x1f, 7 | 8))
    })
}

pub fn h264_pixel_dimensions(sps: &[u8], pps: &[u8]) -> Option<(u16, u16)> {
    let parameters = retina::codec::h264::parameters_from_sps_and_pps(
        sps,
        pps,
        retina::codec::h26x::Framing::FourByteLength,
    )
    .ok()?;
    let (width, height) = parameters.pixel_dimensions();
    Some((u16::try_from(width).ok()?, u16::try_from(height).ok()?))
}

pub type H265Params = (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>);
pub type H265ParamSlices<'a> = (Option<&'a [u8]>, Option<&'a [u8]>, Option<&'a [u8]>);

pub fn h265_pixel_dimensions(vps: &[u8], sps: &[u8], pps: &[u8]) -> Option<(u16, u16)> {
    let parameters = retina::codec::h265::parameters_from_vps_sps_pps(
        vps,
        sps,
        pps,
        retina::codec::h26x::Framing::FourByteLength,
    )
    .ok()?;
    let (width, height) = parameters.pixel_dimensions();
    Some((u16::try_from(width).ok()?, u16::try_from(height).ok()?))
}

/// Borrows the latest H.265 VPS, SPS, and PPS NAL slices directly from `avcc`.
pub fn extract_h265_param_slices(avcc: &[u8]) -> H265ParamSlices<'_> {
    let mut vps = None;
    let mut sps = None;
    let mut pps = None;
    for_each_avcc_nalu(avcc, |nalu| {
        if nalu.len() < 2 {
            return;
        }
        let nal_type = (nalu[0] >> 1) & 0x3F;
        match nal_type {
            32 => vps = Some(nalu),
            33 => sps = Some(nalu),
            34 => pps = Some(nalu),
            _ => {}
        }
    });
    (vps, sps, pps)
}

pub fn extract_h265_params(avcc: &[u8]) -> H265Params {
    let (vps, sps, pps) = extract_h265_param_slices(avcc);
    (
        vps.map(<[u8]>::to_vec),
        sps.map(<[u8]>::to_vec),
        pps.map(<[u8]>::to_vec),
    )
}

pub fn has_h265_parameter_sets(avcc: &[u8]) -> bool {
    any_avcc_nalu(avcc, |nalu| {
        nalu.first()
            .is_some_and(|header| matches!((header >> 1) & 0x3f, 32..=34))
    })
}

/// Visits every valid 4-byte length-prefixed AVCC NAL unit slice in `data`.
pub fn for_each_avcc_nalu<'a>(data: &'a [u8], mut f: impl FnMut(&'a [u8])) {
    let mut rest = data;
    while let Some((len_bytes, after_len)) = rest.split_first_chunk::<4>() {
        let nal_len = u32::from_be_bytes(*len_bytes) as usize;
        if nal_len == 0 || nal_len > after_len.len() {
            break;
        }
        let (nalu, next) = after_len.split_at(nal_len);
        f(nalu);
        rest = next;
    }
}

fn any_avcc_nalu(data: &[u8], mut predicate: impl FnMut(&[u8]) -> bool) -> bool {
    let mut rest = data;
    while let Some((len_bytes, after_len)) = rest.split_first_chunk::<4>() {
        let nal_len = u32::from_be_bytes(*len_bytes) as usize;
        if nal_len == 0 || nal_len > after_len.len() {
            break;
        }
        let (nalu, next) = after_len.split_at(nal_len);
        if predicate(nalu) {
            return true;
        }
        rest = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annexb_four_byte_start_codes() {
        let annexb = [0, 0, 0, 1, 0x65, 0, 0, 0, 1, 0x41, 0x01];
        let avcc = annexb_to_avcc(&annexb);
        assert_eq!(avcc, vec![0, 0, 0, 1, 0x65, 0, 0, 0, 2, 0x41, 0x01]);
    }

    #[test]
    fn annexb_three_byte_start_codes() {
        let annexb = [0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0x01];
        let avcc = annexb_to_avcc(&annexb);
        assert_eq!(avcc, vec![0, 0, 0, 2, 0x67, 0x42, 0, 0, 0, 2, 0x68, 0x01]);
    }

    #[test]
    fn annexb_empty() {
        assert!(annexb_to_avcc(&[]).is_empty());
    }

    #[test]
    fn annexb_single_nalu() {
        let annexb = [0, 0, 0, 1, 0x65, 0x88, 0x80];
        let avcc = annexb_to_avcc(&annexb);
        assert_eq!(avcc, vec![0, 0, 0, 3, 0x65, 0x88, 0x80]);
    }

    #[test]
    fn avcc_to_annexb_preserves_nalus() {
        let avcc = [0, 0, 0, 2, 0x67, 0x42, 0, 0, 0, 3, 0x65, 0x88, 0x80];
        assert_eq!(
            avcc_to_annexb(&avcc),
            vec![0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x65, 0x88, 0x80]
        );
    }

    #[test]
    fn extract_h264_params_from_avcc() {
        let sps_bytes = [0x67, 0x42, 0x00, 0x1e];
        let pps_bytes = [0x68, 0xce, 0x38, 0x80];
        let idr_bytes = [0x65, 0x88, 0x80];
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&(sps_bytes.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&sps_bytes);
        avcc.extend_from_slice(&(pps_bytes.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&pps_bytes);
        avcc.extend_from_slice(&(idr_bytes.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&idr_bytes);

        let (sps, pps) = extract_h264_sps_pps(&avcc);
        assert_eq!(sps.unwrap(), sps_bytes);
        assert_eq!(pps.unwrap(), pps_bytes);
    }

    #[test]
    fn h264_dimensions_follow_sps_instead_of_advertised_height() {
        let sps = [0x67, 0x42, 0x00, 0x1e, 0xf4, 0x05, 0x01, 0x6c, 0x80];
        let pps = [0x68, 0xce, 0x3c, 0x80];

        assert_eq!(h264_pixel_dimensions(&sps, &pps), Some((640, 352)));
    }

    #[test]
    fn extract_h265_params_from_avcc() {
        let vps_bytes = [0x40, 0x01, 0x0C];
        let sps_bytes = [0x42, 0x01, 0x01];
        let pps_bytes = [0x44, 0x01];
        let mut avcc = Vec::new();
        avcc.extend_from_slice(&(vps_bytes.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&vps_bytes);
        avcc.extend_from_slice(&(sps_bytes.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&sps_bytes);
        avcc.extend_from_slice(&(pps_bytes.len() as u32).to_be_bytes());
        avcc.extend_from_slice(&pps_bytes);

        let (vps, sps, pps) = extract_h265_params(&avcc);
        assert_eq!(vps.unwrap(), vps_bytes);
        assert_eq!(sps.unwrap(), sps_bytes);
        assert_eq!(pps.unwrap(), pps_bytes);
    }

    #[test]
    fn annexb_to_avcc_roundtrip_extract() {
        let annexb = [
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, // SPS
            0, 0, 0, 1, 0x68, 0xce, 0x38, 0x80, // PPS
            0, 0, 0, 1, 0x65, 0x88, 0x80, // IDR
        ];
        let avcc = annexb_to_avcc(&annexb);
        let (sps, pps) = extract_h264_sps_pps(&avcc);
        assert_eq!(sps.unwrap(), [0x67, 0x42, 0x00, 0x1e]);
        assert_eq!(pps.unwrap(), [0x68, 0xce, 0x38, 0x80]);
    }

    #[test]
    fn h265_dimensions_parse_from_vps_sps_pps() {
        let vps = [
            0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0xb0, 0x00,
            0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x5a, 0xac, 0x09,
        ];
        let sps = [
            0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0xb0, 0x00, 0x00, 0x03, 0x00,
            0x00, 0x03, 0x00, 0x5a, 0xa0, 0x05, 0x82, 0x01, 0xe1, 0x63, 0x6b, 0x92, 0x45, 0x2f,
            0xcd, 0xc1, 0x41, 0x81, 0x41, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x00, 0x03, 0x00,
            0x0c, 0xa1,
        ];
        let pps = [0x44, 0x01, 0xc1, 0x72, 0xb4, 0x62, 0x40];
        let dims = h265_pixel_dimensions(&vps, &sps, &pps).unwrap();
        assert!(dims.0 > 0 && dims.1 > 0);
    }

    #[test]
    fn into_helpers_and_slice_extractors_reuse_caller_buffers() {
        let mut scratch = Vec::with_capacity(64);
        let ptr = scratch.as_ptr();
        let annexb = [0, 0, 1, 0x67, 0x42, 0, 0, 1, 0x68, 0x01];
        annexb_to_avcc_into(&annexb, &mut scratch);
        assert_eq!(scratch, [0, 0, 0, 2, 0x67, 0x42, 0, 0, 0, 2, 0x68, 0x01]);
        assert_eq!(scratch.as_ptr(), ptr);

        let (sps, pps) = extract_h264_sps_pps_slices(&scratch);
        assert_eq!(sps.unwrap(), [0x67, 0x42]);
        assert_eq!(pps.unwrap(), [0x68, 0x01]);

        let mut annexb_scratch = Vec::with_capacity(64);
        let annexb_ptr = annexb_scratch.as_ptr();
        avcc_to_annexb_into(&scratch, &mut annexb_scratch);
        assert_eq!(
            annexb_scratch,
            [0, 0, 0, 1, 0x67, 0x42, 0, 0, 0, 1, 0x68, 0x01]
        );
        assert_eq!(annexb_scratch.as_ptr(), annexb_ptr);
    }

    #[test]
    fn annexb_swar_scanner_handles_every_alignment_and_zero_padding() {
        for pad in 0..24usize {
            let mut input = vec![0x55u8; pad];
            input.extend_from_slice(&[0, 0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1f]);
            input.extend(std::iter::repeat_n(0xAA, 19 + pad));
            input.extend_from_slice(&[0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
            input.extend(std::iter::repeat_n(0xBB, 17));
            input.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x00, 0x01, 0x99]);

            let avcc = annexb_to_avcc(&input);
            let mut nalus = Vec::new();
            for_each_avcc_nalu(&avcc, |nalu| nalus.push(nalu.to_vec()));
            assert_eq!(nalus.len(), 3, "pad={pad}");
            assert_eq!(nalus[0][0], 0x67);
            assert_eq!(nalus[1][0], 0x68);
            assert_eq!(nalus[2], vec![0x65, 0x00, 0x01, 0x99]);
        }
    }

    #[test]
    fn start_code_scanner_matches_scalar_oracle_across_alignments_and_false_ones() {
        fn scalar_oracle(data: &[u8], pos: usize) -> Option<(usize, usize)> {
            let mut i = pos;
            while i + 2 < data.len() {
                if data[i] == 0 && data[i + 1] == 0 {
                    if data[i + 2] == 1 {
                        return Some((i, 3));
                    }
                    if data[i + 2] == 0 && i + 3 < data.len() && data[i + 3] == 1 {
                        return Some((i, 4));
                    }
                }
                i += 1;
            }
            None
        }

        let patterns: &[&[u8]] = &[
            &[],
            &[0],
            &[0, 0],
            &[0, 0, 0],
            &[0, 0, 0, 0],
            &[0, 0, 1],
            &[0, 0, 0, 1],
            &[0, 0, 0, 0, 1],
            &[0, 0, 0, 0, 0, 1],
            &[0, 1, 0, 0, 1],
            &[1, 0, 1, 0, 0, 1],
            &[0, 0, 2, 0, 0, 1],
            &[0, 0, 2, 0, 0, 0, 1],
            &[0, 0, 3, 1, 0, 0, 1],
            &[0, 0, 3, 1, 0, 0, 0, 1],
            &[0, 0, 3, 0, 0, 3, 0, 0, 1],
            &[0, 0, 0, 3, 0, 0, 1],
            &[0, 0, 1, 0, 0, 1],
            &[0, 0, 1, 0, 0, 0, 1],
            &[0, 0, 1, 0, 0],
            &[0, 0, 0, 1, 0, 0, 0],
        ];
        for fill in [0x01u8, 0x00u8, 0x55u8] {
            for &pattern in patterns {
                for pad in 0..=64usize {
                    let mut buf = vec![fill; pad];
                    buf.extend_from_slice(pattern);
                    for start in 0..=buf.len() {
                        assert_eq!(
                            find_next_start_code(&buf, start),
                            scalar_oracle(&buf, start),
                            "fill={fill:#x} pattern={pattern:?} pad={pad} start={start}"
                        );
                    }
                    assert_eq!(find_next_start_code(&buf, buf.len() + 1), None);
                    assert_eq!(find_next_start_code(&buf, usize::MAX), None);
                }
            }
        }
    }

    #[test]
    fn start_code_scanner_handles_word_and_block_boundary_straddles() {
        fn scalar_oracle(data: &[u8], pos: usize) -> Option<(usize, usize)> {
            let mut i = pos;
            while i + 2 < data.len() {
                if data[i] == 0 && data[i + 1] == 0 {
                    if data[i + 2] == 1 {
                        return Some((i, 3));
                    }
                    if data[i + 2] == 0 && i + 3 < data.len() && data[i + 3] == 1 {
                        return Some((i, 4));
                    }
                }
                i += 1;
            }
            None
        }

        let cases: &[&[u8]] = &[
            &[0, 0, 1],
            &[0, 0, 0, 1],
            &[0, 0, 0, 0, 1],
            &[0, 0, 3, 0, 0, 0, 1],
            &[0, 0, 2, 0, 0, 1],
            &[0, 0, 0],
        ];
        // Sweep across 8-byte, 32-byte, 64-byte, and 128-byte boundaries with trailing zero traps.
        for tail in [&[][..], &[0], &[0, 0], &[0, 0, 0], &[0, 0, 3], &[0xAA; 11]] {
            for &seq in cases {
                for offset in [
                    0usize, 5, 6, 7, 8, 29, 30, 31, 32, 61, 62, 63, 64, 65, 126, 127, 128,
                ] {
                    let mut buf = vec![0x7Au8; offset];
                    buf.extend_from_slice(seq);
                    buf.extend_from_slice(tail);
                    for start in [0, offset.saturating_sub(4), offset, offset + 1] {
                        if start <= buf.len() {
                            assert_eq!(
                                find_next_start_code(&buf, start),
                                scalar_oracle(&buf, start),
                                "seq={seq:?} tail={tail:?} offset={offset} start={start}"
                            );
                        }
                    }
                }
            }
        }
    }
}
