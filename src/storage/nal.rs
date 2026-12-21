pub fn annexb_to_avcc(annexb: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(annexb.len().saturating_add(16));
    annexb_to_avcc_into(annexb, &mut result);
    result
}

/// Converts Annex-B NAL units into 4-byte length-prefixed AVCC bytes inside `out`.
pub fn annexb_to_avcc_into(annexb: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(annexb.len().saturating_add(16));
    let Some((mut sc_pos, mut sc_len)) = find_next_start_code(annexb, 0) else {
        return;
    };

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
fn find_next_start_code(data: &[u8], mut pos: usize) -> Option<(usize, usize)> {
    const LO_BITS: u64 = 0x0101_0101_0101_0101;
    const HI_BITS: u64 = 0x8080_8080_8080_8080;
    let len = data.len();

    while pos + 2 < len {
        // Fast-skip 8-byte words that contain no zero byte at all.
        while pos + 10 <= len {
            let word = u64::from_ne_bytes(data[pos..pos + 8].try_into().unwrap());
            let has_zero = word.wrapping_sub(LO_BITS) & !word & HI_BITS;
            if has_zero != 0 {
                break;
            }
            pos += 8;
        }
        if pos + 2 >= len {
            break;
        }
        let b2 = data[pos + 2];
        if b2 > 1 {
            pos += 3;
            continue;
        }
        if b2 == 1 {
            if data[pos] == 0 && data[pos + 1] == 0 {
                return Some((pos, 3));
            }
            pos += 3;
            continue;
        }
        if data[pos] == 0 && data[pos + 1] == 0 && pos + 3 < len && data[pos + 3] == 1 {
            return Some((pos, 4));
        }
        pos += 1;
    }
    None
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
    let mut pos = 0;
    while pos + 4 <= data.len() {
        let nal_len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if nal_len == 0 || pos + nal_len > data.len() {
            break;
        }
        f(&data[pos..pos + nal_len]);
        pos += nal_len;
    }
}

fn any_avcc_nalu(data: &[u8], mut predicate: impl FnMut(&[u8]) -> bool) -> bool {
    let mut pos = 0;
    while pos + 4 <= data.len() {
        let nal_len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        pos += 4;
        if nal_len == 0 || pos + nal_len > data.len() {
            break;
        }
        if predicate(&data[pos..pos + nal_len]) {
            return true;
        }
        pos += nal_len;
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
}
