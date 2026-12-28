//! AOM Dependency Descriptor RTP header extension and Annex-B video RTP packetizer.

use keeppeek_media_core::{VideoCodec, nal};
use std::fmt::Debug;
use std::ops::Range;
use std::sync::Arc;
use str0m::rtp::{ExtensionSerializer, ExtensionValues};

/// RTP header extension URI for the AOM Dependency Descriptor.
pub const DD_EXTENSION_URI: &str =
    "https://aomediacodec.github.io/av1-rtp-spec/#dependency-descriptor-rtp-header-extension";

/// One-byte RFC 8285 header extension ID reserved for the Dependency Descriptor.
///
/// `str0m::rtp::ExtensionMap::standard()` occupies IDs 1, 2, 3, 4, 10, 11, and 13.
/// ID 12 stays free within the 1..=14 one-byte header range.
pub const DD_EXTENSION_ID: u8 = 12;

/// Conservative RTP payload ceiling leaving headroom for IP/UDP/SRTP/header-extension overhead.
pub const MAX_RTP_VIDEO_PAYLOAD_BYTES: usize = 1_180;

const TEMPLATE_KEYFRAME: u8 = 0;
const TEMPLATE_DELTA: u8 = 1;
const MANDATORY_HEADER_BYTES: usize = 3;
const KEYFRAME_HEADER_BYTES: usize = 8;

/// Extended descriptor and template structure for 1 decode target and 2 templates.
/// Template 0 is a keyframe (0 fdiffs), template 1 is a delta (fdiff 1), 0 chains,
/// and no resolutions.
const KEYFRAME_TEMPLATE_STRUCTURE: [u8; 5] = [0x80, 0x00, 0x3F, 0x40, 0x00];

/// Per-packet AOM Dependency Descriptor carrying the stream-wide wrapping video frame number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DependencyDescriptor {
    pub start_of_frame: bool,
    pub end_of_frame: bool,
    pub is_keyframe: bool,
    pub frame_number: u16,
}

/// `str0m` RTP header extension serializer/parser for [`DependencyDescriptor`].
#[derive(Debug, Default)]
pub struct DependencyDescriptorSerializer;

impl ExtensionSerializer for DependencyDescriptorSerializer {
    fn write_to(&self, buf: &mut [u8], ev: &ExtensionValues) -> usize {
        let Some(dd) = ev.user_values.get::<DependencyDescriptor>() else {
            return 0;
        };
        let include_template_structure = dd.start_of_frame && dd.is_keyframe;
        let needed = if include_template_structure {
            KEYFRAME_HEADER_BYTES
        } else {
            MANDATORY_HEADER_BYTES
        };
        if buf.len() < needed {
            return 0;
        }
        let template_id = if dd.is_keyframe {
            TEMPLATE_KEYFRAME
        } else {
            TEMPLATE_DELTA
        };
        buf[0] =
            (u8::from(dd.start_of_frame) << 7) | (u8::from(dd.end_of_frame) << 6) | template_id;
        buf[1..3].copy_from_slice(&dd.frame_number.to_be_bytes());
        if include_template_structure {
            buf[3..8].copy_from_slice(&KEYFRAME_TEMPLATE_STRUCTURE);
        }
        needed
    }

    fn parse_value(&self, buf: &[u8], ev: &mut ExtensionValues) -> bool {
        if buf.len() < MANDATORY_HEADER_BYTES {
            return false;
        }
        let template_id = buf[0] & 0x3F;
        let dd = DependencyDescriptor {
            start_of_frame: (buf[0] & 0x80) != 0,
            end_of_frame: (buf[0] & 0x40) != 0,
            is_keyframe: template_id == TEMPLATE_KEYFRAME,
            frame_number: u16::from_be_bytes([buf[1], buf[2]]),
        };
        ev.user_values.set(dd);
        true
    }

    fn is_video(&self) -> bool {
        true
    }

    fn is_audio(&self) -> bool {
        false
    }

    fn requires_two_byte_form(&self, _ev: &ExtensionValues) -> bool {
        false
    }
}

/// Packetizes an AVCC/HVCC (4-byte length-prefixed) video frame directly into shared RFC 6184
/// (H.264) or RFC 7798 (H.265) RTP payloads capped at `max_payload` bytes each.
///
/// Sharing `Arc<[u8]>` payloads across viewers avoids both AVCC→Annex-B conversion and per-viewer
/// packetization copies (`str0m::rtp::RtpWrite` stores `Arc<[u8]>` natively).
pub fn packetize_avcc(codec: VideoCodec, avcc: &[u8], max_payload: usize) -> Vec<Arc<[u8]>> {
    assert!(
        max_payload >= 4,
        "RTP video payload ceiling must accommodate FU headers"
    );
    let est_packets = avcc.len() / max_payload.saturating_sub(3).max(1) + 4;
    let mut packets = Vec::with_capacity(est_packets);
    nal::for_each_avcc_nalu(avcc, |nal| {
        assert!(!nal.is_empty(), "AVCC walker yields only non-empty NALs");
        if nal.len() <= max_payload {
            packets.push(Arc::<[u8]>::from(nal));
            return;
        }
        let nal_range = avcc
            .subslice_range(nal)
            .expect("AVCC walker yields subslices of its input");
        fragment_fu_arc(codec, avcc, nal_range.into(), max_payload, &mut packets);
    });
    packets
}

/// Packetizes an Annex-B encoded video frame into RFC 6184 (H.264) or RFC 7798 (H.265) RTP
/// payloads capped at `max_payload` bytes each.
#[cfg(test)]
pub fn packetize_annexb(codec: VideoCodec, annexb: &[u8], max_payload: usize) -> Vec<Vec<u8>> {
    // ponytail: Direct Annex-B packetization replaces str0m's private internal packetizer so
    // StreamTx::write_rtp can attach per-packet DependencyDescriptor values (start_of_frame /
    // end_of_frame / frame_number) accurately across fragmented NALs.
    assert!(
        max_payload >= 4,
        "RTP video payload ceiling must accommodate FU headers"
    );
    let mut packets = Vec::new();
    for nal in annexb_nals(annexb) {
        if nal.is_empty() {
            continue;
        }
        if nal.len() <= max_payload {
            packets.push(nal.to_vec());
            continue;
        }
        match codec {
            VideoCodec::H264 => fragment_h264_fua(nal, max_payload, &mut packets),
            VideoCodec::H265 => fragment_h265_fu(nal, max_payload, &mut packets),
        }
    }
    packets
}

#[cfg(test)]
fn annexb_nals(annexb: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut pos = 0;
    let len = annexb.len();
    std::iter::from_fn(move || {
        while pos < len {
            let sc_len = if pos + 3 < len
                && annexb[pos] == 0
                && annexb[pos + 1] == 0
                && annexb[pos + 2] == 0
                && annexb[pos + 3] == 1
            {
                4
            } else if pos + 2 < len
                && annexb[pos] == 0
                && annexb[pos + 1] == 0
                && annexb[pos + 2] == 1
            {
                3
            } else {
                pos += 1;
                continue;
            };
            let nal_start = pos + sc_len;
            let mut nal_end = len;
            let mut cursor = nal_start;
            while cursor + 2 < len {
                if annexb[cursor] == 0
                    && annexb[cursor + 1] == 0
                    && (annexb[cursor + 2] == 1
                        || (cursor + 3 < len && annexb[cursor + 2] == 0 && annexb[cursor + 3] == 1))
                {
                    nal_end = cursor;
                    break;
                }
                cursor += 1;
            }
            pos = nal_end;
            let nal = &annexb[nal_start..nal_end];
            if !nal.is_empty() {
                return Some(nal);
            }
        }
        None
    })
}

/// Splits `avcc[nal_range]` into RFC 6184 FU-A (H.264) or RFC 7798 FU (H.265) payloads.
///
/// Each payload copies its prefix slot and body chunk from `avcc` in one pass and then
/// overwrites the prefix slot. The AVCC length prefix fills the slot of the first chunk. The
/// previous chunk fills the slot of each later chunk.
fn fragment_fu_arc(
    codec: VideoCodec,
    avcc: &[u8],
    nal_range: Range<usize>,
    max_payload: usize,
    out: &mut Vec<Arc<[u8]>>,
) {
    let nal = &avcc[nal_range.start..nal_range.end];
    // Payload prefix: payload header (1 byte for H.264, 2 for H.265), then the FU header.
    let (prefix, prefix_len) = match codec {
        VideoCodec::H264 => ([(nal[0] & 0xE0) | 28, nal[0] & 0x1F, 0], 2),
        VideoCodec::H265 => (
            [(nal[0] & 0x81) | (49 << 1), nal[1], (nal[0] >> 1) & 0x3F],
            3,
        ),
    };
    assert!(nal.len() > max_payload && max_payload > prefix_len);
    assert!(
        nal_range.start >= prefix_len,
        "AVCC length prefix must precede the NAL"
    );
    let chunk_size = max_payload - prefix_len;
    let body_start = nal_range.start + prefix_len - 1;
    let mut chunk_start = body_start;
    while chunk_start < nal_range.end {
        let chunk_end = nal_range.end.min(chunk_start + chunk_size);
        let mut packet = Arc::<[u8]>::from(&avcc[chunk_start - prefix_len..chunk_end]);
        let payload = Arc::get_mut(&mut packet).expect("new Arc has one owner");
        payload[..prefix_len].copy_from_slice(&prefix[..prefix_len]);
        payload[prefix_len - 1] |= (u8::from(chunk_start == body_start) << 7)
            | (u8::from(chunk_end == nal_range.end) << 6);
        assert!(payload.len() <= max_payload);
        out.push(packet);
        chunk_start = chunk_end;
    }
}

#[cfg(test)]
fn fragment_h264_fua(nal: &[u8], max_payload: usize, out: &mut Vec<Vec<u8>>) {
    if nal.len() < 2 {
        return;
    }
    let header = nal[0];
    let fu_indicator = (header & 0xE0) | 28;
    let nal_type = header & 0x1F;
    let body = &nal[1..];
    let chunk_size = max_payload - 2;
    let total_chunks = body.len().div_ceil(chunk_size);
    for (idx, chunk) in body.chunks(chunk_size).enumerate() {
        let start = u8::from(idx == 0) << 7;
        let end = u8::from(idx + 1 == total_chunks) << 6;
        let fu_header = start | end | nal_type;
        let mut packet = Vec::with_capacity(2 + chunk.len());
        packet.push(fu_indicator);
        packet.push(fu_header);
        packet.extend_from_slice(chunk);
        out.push(packet);
    }
}

#[cfg(test)]
fn fragment_h265_fu(nal: &[u8], max_payload: usize, out: &mut Vec<Vec<u8>>) {
    if nal.len() < 3 {
        return;
    }
    let header_0 = nal[0];
    let header_1 = nal[1];
    let payload_hdr_0 = (header_0 & 0x81) | (49 << 1);
    let nal_type = (header_0 >> 1) & 0x3F;
    let body = &nal[2..];
    let chunk_size = max_payload - 3;
    let total_chunks = body.len().div_ceil(chunk_size);
    for (idx, chunk) in body.chunks(chunk_size).enumerate() {
        let start = u8::from(idx == 0) << 7;
        let end = u8::from(idx + 1 == total_chunks) << 6;
        let fu_header = start | end | nal_type;
        let mut packet = Vec::with_capacity(3 + chunk.len());
        packet.push(payload_hdr_0);
        packet.push(header_1);
        packet.push(fu_header);
        packet.extend_from_slice(chunk);
        out.push(packet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dependency_descriptor_round_trips_keyframe_delta_and_wraparound() {
        let serializer = DependencyDescriptorSerializer;
        let cases = [
            (
                DependencyDescriptor {
                    start_of_frame: true,
                    end_of_frame: true,
                    is_keyframe: true,
                    frame_number: 0,
                },
                KEYFRAME_HEADER_BYTES,
            ),
            (
                DependencyDescriptor {
                    start_of_frame: true,
                    end_of_frame: false,
                    is_keyframe: true,
                    frame_number: u16::MAX,
                },
                KEYFRAME_HEADER_BYTES,
            ),
            (
                DependencyDescriptor {
                    start_of_frame: false,
                    end_of_frame: false,
                    is_keyframe: true,
                    frame_number: 42,
                },
                MANDATORY_HEADER_BYTES,
            ),
            (
                DependencyDescriptor {
                    start_of_frame: true,
                    end_of_frame: true,
                    is_keyframe: false,
                    frame_number: 1_234,
                },
                MANDATORY_HEADER_BYTES,
            ),
            (
                DependencyDescriptor {
                    start_of_frame: false,
                    end_of_frame: true,
                    is_keyframe: false,
                    frame_number: u16::MAX.wrapping_add(1),
                },
                MANDATORY_HEADER_BYTES,
            ),
        ];

        for (expected, expected_len) in cases {
            let mut tx_ev = ExtensionValues::default();
            tx_ev.user_values.set(expected);
            let mut buf = [0u8; 16];
            let written = serializer.write_to(&mut buf, &tx_ev);
            assert_eq!(written, expected_len);

            let mut rx_ev = ExtensionValues::default();
            assert!(serializer.parse_value(&buf[..written], &mut rx_ev));
            let parsed = rx_ev
                .user_values
                .get::<DependencyDescriptor>()
                .copied()
                .expect("parsed DD value");
            assert_eq!(parsed, expected);
        }

        let mut short_ev = ExtensionValues::default();
        assert!(!serializer.parse_value(&[0xC0, 0x00], &mut short_ev));
    }

    #[test]
    fn packetizes_h264_single_and_fua_nals_with_exact_reassembly() {
        let sps = [0x67, 0x42, 0x00, 0x1F];
        let mut idr = vec![0x65];
        idr.extend((0..30).map(|i| (i % 251) as u8));
        let mut annexb = Vec::new();
        annexb.extend_from_slice(&[0, 0, 1]);
        annexb.extend_from_slice(&sps);
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&idr);

        let packets = packetize_annexb(VideoCodec::H264, &annexb, 12);
        assert_eq!(packets.len(), 4);
        assert_eq!(packets[0], sps);
        assert_eq!(packets[1][0], 0x60 | 28);
        assert_eq!(packets[1][1], 0x80 | 5);
        assert_eq!(packets[2][1], 5);
        assert_eq!(packets[3][1], 0x40 | 5);

        let mut reassembled_idr = vec![(packets[1][0] & 0xE0) | (packets[1][1] & 0x1F)];
        for frag in &packets[1..] {
            assert!(frag.len() <= 12);
            reassembled_idr.extend_from_slice(&frag[2..]);
        }
        assert_eq!(reassembled_idr, idr);
    }

    #[test]
    fn packetizes_h265_single_and_fu_nals_with_exact_reassembly() {
        let vps = [0x40, 0x01, 0x0C];
        let mut idr = vec![0x26, 0x01]; // NAL type 19 (IDR_W_RADL), layer=0, tid=1
        idr.extend((0..28).map(|i| (i * 3) as u8));
        let mut annexb = Vec::new();
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&vps);
        annexb.extend_from_slice(&[0, 0, 0, 1]);
        annexb.extend_from_slice(&idr);

        let packets = packetize_annexb(VideoCodec::H265, &annexb, 12);
        assert_eq!(packets.len(), 5);
        assert_eq!(packets[0], vps);
        assert_eq!(packets[1][0], (49 << 1));
        assert_eq!(packets[1][1], 0x01);
        assert_eq!(packets[1][2], 0x80 | 19);
        assert_eq!(packets[2][2], 19);
        assert_eq!(packets[4][2], 0x40 | 19);

        let first = &packets[1];
        let hdr0 = (first[0] & 0x81) | ((first[2] & 0x3F) << 1);
        let mut reassembled_idr = vec![hdr0, first[1]];
        for frag in &packets[1..] {
            assert!(frag.len() <= 12);
            reassembled_idr.extend_from_slice(&frag[3..]);
        }
        assert_eq!(reassembled_idr, idr);
    }

    #[test]
    fn packetize_avcc_matches_packetize_annexb_for_h264_and_h265() {
        let mut h264_avcc = Vec::new();
        let sps = [0x67, 0x42, 0x00, 0x1F];
        let mut idr = vec![0x65];
        idr.extend((0..40).map(|i| (i * 7) as u8));
        for nalu in [&sps[..], &idr[..]] {
            h264_avcc.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
            h264_avcc.extend_from_slice(nalu);
        }
        let h264_annexb = nal::avcc_to_annexb(&h264_avcc);
        let expected_h264 = packetize_annexb(VideoCodec::H264, &h264_annexb, 12);
        let actual_h264: Vec<Vec<u8>> = packetize_avcc(VideoCodec::H264, &h264_avcc, 12)
            .into_iter()
            .map(|pkt| pkt.to_vec())
            .collect();
        assert_eq!(actual_h264, expected_h264);

        let mut h265_avcc = Vec::new();
        let vps = [0x40, 0x01, 0x0C];
        let mut hevc_idr = vec![0x26, 0x01];
        hevc_idr.extend((0..36).map(|i| (i * 5) as u8));
        for nalu in [&vps[..], &hevc_idr[..]] {
            h265_avcc.extend_from_slice(&(nalu.len() as u32).to_be_bytes());
            h265_avcc.extend_from_slice(nalu);
        }
        let h265_annexb = nal::avcc_to_annexb(&h265_avcc);
        let expected_h265 = packetize_annexb(VideoCodec::H265, &h265_annexb, 12);
        let actual_h265: Vec<Vec<u8>> = packetize_avcc(VideoCodec::H265, &h265_avcc, 12)
            .into_iter()
            .map(|pkt| pkt.to_vec())
            .collect();
        assert_eq!(actual_h265, expected_h265);
    }

    #[test]
    fn packetize_avcc_fragments_leading_nal_at_every_chunk_boundary() {
        for (codec, header) in [
            (VideoCodec::H264, &[0x65][..]),
            (VideoCodec::H265, &[0x26, 0x01][..]),
        ] {
            for body_len in 18..=30 {
                let mut nalu = header.to_vec();
                nalu.extend((0..body_len).map(|i| (i * 11 + 3) as u8));
                let mut avcc = (nalu.len() as u32).to_be_bytes().to_vec();
                avcc.extend_from_slice(&nalu);
                let expected = packetize_annexb(codec, &nal::avcc_to_annexb(&avcc), 10);
                let actual: Vec<Vec<u8>> = packetize_avcc(codec, &avcc, 10)
                    .iter()
                    .map(|pkt| pkt.to_vec())
                    .collect();
                assert!(actual.len() >= 3);
                assert_eq!(actual, expected, "{codec:?} body_len={body_len}");
            }
        }
    }
}
