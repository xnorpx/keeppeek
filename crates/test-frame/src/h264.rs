//! Synthesizes ITU-T H.264 Constrained Baseline Annex-B byte streams without native encoders.

// ponytail: Precompute flat Constrained Baseline IDR + P-Skip templates (plus optional H.264
// Filler Data NALs for bitrate sizing) in pure Rust instead of compiling C++ `openh264-sys2`.
// Reintroduce a real pixel encoder only if a caller decodes and inspects visual test patterns.

pub const DIMENSION_MIN: u32 = 2;
pub const DIMENSION_MAX: u32 = 4_096;
pub const FPS_MAX: u32 = 1_000;

const ANNEX_B_START_CODE: [u8; 4] = [0x00, 0x00, 0x00, 0x01];
const NAL_HEADER_SPS: u8 = 0x67;
const NAL_HEADER_PPS: u8 = 0x68;
const NAL_HEADER_IDR: u8 = 0x65;
const NAL_HEADER_NON_IDR_REF: u8 = 0x41;
const NAL_HEADER_FILLER_DATA: u8 = 0x0C;
const PROFILE_BASELINE: u32 = 66;
const CONSTRAINT_SET0_SET1_FLAGS: u32 = 0xC0;
const FRAME_TARGET_BYTES_MAX: usize = 65_536;
const FILLER_MIN_OVERHEAD_BYTES: usize = 7;

#[derive(Debug)]
pub struct H264Templates {
    idr_frames: [Vec<u8>; 2],
    p_frames: [Vec<u8>; 16],
}

impl H264Templates {
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Self {
        assert!(
            (DIMENSION_MIN..=DIMENSION_MAX).contains(&width) && width.is_multiple_of(2),
            "width must be an even integer in {DIMENSION_MIN}..={DIMENSION_MAX}, got {width}"
        );
        assert!(
            (DIMENSION_MIN..=DIMENSION_MAX).contains(&height) && height.is_multiple_of(2),
            "height must be an even integer in {DIMENSION_MIN}..={DIMENSION_MAX}, got {height}"
        );
        assert!(
            (1..=FPS_MAX).contains(&fps),
            "fps must be in 1..={FPS_MAX}, got {fps}"
        );

        let mb_width = width.div_ceil(16);
        let mb_height = height.div_ceil(16);
        let mb_count = mb_width * mb_height;
        let target_bytes = target_frame_bytes(bitrate_bps, fps);

        let sps_nal = encode_sps_nal(width, height, mb_width, mb_height, mb_count);
        let pps_nal = encode_pps_nal();
        let idr_frames = [
            build_idr_access_unit(&sps_nal, &pps_nal, mb_count, 0, target_bytes),
            build_idr_access_unit(&sps_nal, &pps_nal, mb_count, 1, target_bytes),
        ];
        let p_frames = std::array::from_fn(|index| {
            let frame_num = u32::try_from(index).expect("array index 0..16 fits u32");
            build_p_skip_access_unit(mb_count, frame_num, target_bytes)
        });

        Self {
            idr_frames,
            p_frames,
        }
    }

    pub fn encode_access_unit(&self, frame_index: u64, keyframe_interval: u32) -> (Vec<u8>, bool) {
        assert!(keyframe_interval > 0, "keyframe_interval must be positive");
        let interval = u64::from(keyframe_interval);
        let gop_offset = frame_index % interval;
        if gop_offset == 0 {
            let gop_index = frame_index / interval;
            let slot = usize::try_from(gop_index & 1).expect("single bit fits usize");
            (self.idr_frames[slot].clone(), true)
        } else {
            let slot = usize::try_from(gop_offset & 0x0F).expect("4-bit frame_num fits usize");
            (self.p_frames[slot].clone(), false)
        }
    }
}

const fn target_frame_bytes(bitrate_bps: u32, fps: u32) -> usize {
    if bitrate_bps == 0 || fps == 0 {
        return 0;
    }
    let raw = (bitrate_bps as u64) / (16 * (fps as u64));
    if raw > FRAME_TARGET_BYTES_MAX as u64 {
        FRAME_TARGET_BYTES_MAX
    } else {
        raw as usize
    }
}

const fn select_level_idc(mb_count: u32) -> u32 {
    if mb_count <= 1_620 {
        30
    } else if mb_count <= 3_600 {
        31
    } else if mb_count <= 8_192 {
        40
    } else {
        52
    }
}

fn encode_sps_nal(
    width: u32,
    height: u32,
    mb_width: u32,
    mb_height: u32,
    mb_count: u32,
) -> Vec<u8> {
    let mut writer = RbspWriter::with_capacity(32);
    writer.write_bits(PROFILE_BASELINE, 8);
    writer.write_bits(CONSTRAINT_SET0_SET1_FLAGS, 8);
    writer.write_bits(select_level_idc(mb_count), 8);
    writer.write_ue(0); // seq_parameter_set_id
    writer.write_ue(0); // log2_max_frame_num_minus4 (MaxFrameNum = 16)
    writer.write_ue(2); // pic_order_cnt_type = 2
    writer.write_ue(1); // max_num_ref_frames = 1
    writer.write_bit(false); // gaps_in_frame_num_value_allowed_flag
    writer.write_ue(mb_width - 1);
    writer.write_ue(mb_height - 1);
    writer.write_bit(true); // frame_mbs_only_flag
    writer.write_bit(true); // direct_8x8_inference_flag

    let crop_right = (mb_width * 16 - width) / 2;
    let crop_bottom = (mb_height * 16 - height) / 2;
    if crop_right > 0 || crop_bottom > 0 {
        writer.write_bit(true);
        writer.write_ue(0);
        writer.write_ue(crop_right);
        writer.write_ue(0);
        writer.write_ue(crop_bottom);
    } else {
        writer.write_bit(false);
    }
    writer.write_bit(false); // vui_parameters_present_flag
    writer.finish_nal(NAL_HEADER_SPS)
}

fn encode_pps_nal() -> Vec<u8> {
    let mut writer = RbspWriter::with_capacity(16);
    writer.write_ue(0); // pic_parameter_set_id
    writer.write_ue(0); // seq_parameter_set_id
    writer.write_bit(false); // entropy_coding_mode_flag (CAVLC)
    writer.write_bit(false); // bottom_field_pic_order_in_frame_present_flag
    writer.write_ue(0); // num_slice_groups_minus1
    writer.write_ue(0); // num_ref_idx_l0_default_active_minus1
    writer.write_ue(0); // num_ref_idx_l1_default_active_minus1
    writer.write_bit(false); // weighted_pred_flag
    writer.write_bits(0, 2); // weighted_bipred_idc
    writer.write_se(0); // pic_init_qp_minus26
    writer.write_se(0); // pic_init_qs_minus26
    writer.write_se(0); // chroma_qp_index_offset
    writer.write_bit(false); // deblocking_filter_control_present_flag
    writer.write_bit(false); // constrained_intra_pred_flag
    writer.write_bit(false); // redundant_pic_cnt_present_flag
    writer.finish_nal(NAL_HEADER_PPS)
}

fn build_idr_access_unit(
    sps_nal: &[u8],
    pps_nal: &[u8],
    mb_count: u32,
    idr_pic_id: u32,
    target_bytes: usize,
) -> Vec<u8> {
    let mb_capacity = usize::try_from(mb_count).expect("macroblock count fits usize");
    let mut writer = RbspWriter::with_capacity(mb_capacity + 16);
    writer.write_ue(0); // first_mb_in_slice
    writer.write_ue(7); // slice_type = I (all macroblocks)
    writer.write_ue(0); // pic_parameter_set_id
    writer.write_bits(0, 4); // frame_num = 0
    writer.write_ue(idr_pic_id);
    writer.write_bit(false); // no_output_of_prior_pics_flag
    writer.write_bit(false); // long_term_reference_flag
    writer.write_se(0); // slice_qp_delta

    for _ in 0..mb_count {
        // I_16x16_2_0_0 (DC luma, cbp = 0), DC chroma, zero qp delta, zero DC coeff_token (nC = 0).
        writer.write_ue(3);
        writer.write_ue(0);
        writer.write_se(0);
        writer.write_bit(true);
    }
    let idr_nal = writer.finish_nal(NAL_HEADER_IDR);

    let base_len = 12 + sps_nal.len() + pps_nal.len() + idr_nal.len();
    let mut out = Vec::with_capacity(base_len.max(target_bytes));
    append_annex_b_nal(&mut out, sps_nal);
    append_annex_b_nal(&mut out, pps_nal);
    append_annex_b_nal(&mut out, &idr_nal);
    append_filler_if_needed(&mut out, target_bytes);
    out
}

fn build_p_skip_access_unit(mb_count: u32, frame_num: u32, target_bytes: usize) -> Vec<u8> {
    assert!(
        frame_num < 16,
        "4-bit frame_num must be < 16, got {frame_num}"
    );
    let mut writer = RbspWriter::with_capacity(16);
    writer.write_ue(0); // first_mb_in_slice
    writer.write_ue(5); // slice_type = P (all macroblocks)
    writer.write_ue(0); // pic_parameter_set_id
    writer.write_bits(frame_num, 4);
    writer.write_bit(false); // num_ref_idx_active_override_flag
    writer.write_bit(false); // ref_pic_list_modification_flag_l0
    writer.write_bit(false); // adaptive_ref_pic_marking_mode_flag
    writer.write_se(0); // slice_qp_delta
    writer.write_ue(mb_count); // mb_skip_run skips the entire frame
    let p_nal = writer.finish_nal(NAL_HEADER_NON_IDR_REF);

    let base_len = 4 + p_nal.len();
    let mut out = Vec::with_capacity(base_len.max(target_bytes));
    append_annex_b_nal(&mut out, &p_nal);
    append_filler_if_needed(&mut out, target_bytes);
    out
}

fn append_annex_b_nal(out: &mut Vec<u8>, nal: &[u8]) {
    assert!(!nal.is_empty(), "NAL unit must not be empty");
    assert_ne!(
        *nal.last().expect("NAL unit checked non-empty"),
        0,
        "ITU-T H.264 7.4.1 forbids trailing 0x00 byte in a NAL unit"
    );
    out.extend_from_slice(&ANNEX_B_START_CODE);
    out.extend_from_slice(nal);
}

fn append_filler_if_needed(out: &mut Vec<u8>, target_bytes: usize) {
    if out.len() + FILLER_MIN_OVERHEAD_BYTES > target_bytes {
        return;
    }
    let ff_count = target_bytes - out.len() - (FILLER_MIN_OVERHEAD_BYTES - 1);
    out.extend_from_slice(&ANNEX_B_START_CODE);
    out.push(NAL_HEADER_FILLER_DATA);
    out.resize(out.len() + ff_count, 0xFF);
    out.push(0x80);
}

struct RbspWriter {
    bytes: Vec<u8>,
    current_byte: u8,
    bits_used: u8,
}

impl RbspWriter {
    fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
            current_byte: 0,
            bits_used: 0,
        }
    }

    fn write_bit(&mut self, bit: bool) {
        self.current_byte = (self.current_byte << 1) | u8::from(bit);
        self.bits_used += 1;
        if self.bits_used == 8 {
            self.bytes.push(self.current_byte);
            self.current_byte = 0;
            self.bits_used = 0;
        }
    }

    fn write_bits(&mut self, value: u32, bit_count: u8) {
        assert!(bit_count <= 32, "bit_count must be <= 32, got {bit_count}");
        for shift in (0..bit_count).rev() {
            self.write_bit(((value >> shift) & 1) != 0);
        }
    }

    fn write_ue(&mut self, value: u32) {
        let code_num = u64::from(value) + 1;
        let leading_zeros = u8::try_from(63 - code_num.leading_zeros())
            .expect("leading zero count for u32+1 fits u8");
        for _ in 0..leading_zeros {
            self.write_bit(false);
        }
        for shift in (0..=leading_zeros).rev() {
            self.write_bit(((code_num >> shift) & 1) != 0);
        }
    }

    fn write_se(&mut self, value: i32) {
        let mapped = if value == 0 {
            0
        } else if value > 0 {
            value.unsigned_abs().saturating_mul(2) - 1
        } else {
            value.unsigned_abs().saturating_mul(2)
        };
        self.write_ue(mapped);
    }

    fn finish_nal(mut self, nal_header: u8) -> Vec<u8> {
        assert_eq!(nal_header & 0x80, 0, "forbidden_zero_bit must be 0");
        self.write_bit(true);
        while self.bits_used != 0 {
            self.write_bit(false);
        }

        let mut nal = Vec::with_capacity(self.bytes.len() + 4);
        nal.push(nal_header);
        let mut zero_run = 0usize;
        for byte in self.bytes {
            if zero_run == 2 && byte <= 0x03 {
                nal.push(0x03);
                zero_run = 0;
            }
            nal.push(byte);
            if byte == 0x00 {
                zero_run += 1;
            } else {
                zero_run = 0;
            }
        }
        nal
    }
}
