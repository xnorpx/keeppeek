/// MPEG-TS transport packet size in bytes.
pub const TS_PACKET_SIZE: usize = 188;

const TS_SYNC_BYTE: u8 = 0x47;
const PAT_PID: u16 = 0x0000;
const PMT_PID: u16 = 0x1000;
const VIDEO_PID: u16 = 0x0100;
const AUDIO_PID: u16 = 0x0101;
const MAX_VIDEO_FRAMES: usize = 16;

/// Video codec fixture emitted in synthetic MPEG-TS payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VideoCodecFixture {
    /// Omit video elementary stream from PMT and packets.
    None,
    /// H.264/AVC Annex-B stream starting with SPS, PPS, and IDR.
    #[default]
    H264,
    /// H.264/AVC stream whose first IDR omits SPS/PPS (reproduces go2rtc #2202).
    H264MissingInitialSpsPps,
    /// H.265/HEVC Annex-B stream starting with VPS, SPS, PPS, and IDR_W_RADL.
    H265,
}

/// Audio codec fixture emitted in synthetic MPEG-TS payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AudioCodecFixture {
    /// Omit audio elementary stream from PMT and packets.
    None,
    /// G.711 A-law at 8 kHz with alternating non-silent samples.
    #[default]
    Pcma8k,
    /// G.711 mu-law at 16 kHz with non-silent samples.
    Pcmu16k,
    /// Opus audio elementary stream (`0x06` + `Opus` descriptor).
    Opus,
    /// AAC ADTS 16 kHz mono elementary stream (`0x0F`).
    AacAdts,
    /// Valid audio track whose samples are constant digital silence (`0xD5`).
    DigitalSilencePcma8k,
    /// Valid audio track alternating `0xD5`/`0x55` idle PCMA fill bytes.
    AlternatingSilencePcma8k,
}

/// Generates a deterministic, valid synthetic MPEG-TS byte stream for the requested codecs.
pub fn generate_mpeg_ts(video: VideoCodecFixture, audio: AudioCodecFixture) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cc_pat = 0_u8;
    let mut cc_pmt = 0_u8;
    let mut cc_video = 0_u8;
    let mut cc_audio = 0_u8;

    push_pat(&mut out, &mut cc_pat);
    push_pmt(&mut out, &mut cc_pmt, video, audio);

    let frames = 2_usize.min(MAX_VIDEO_FRAMES);
    for frame_index in 0..frames {
        let pts = 90_000_u64 + (frame_index as u64) * 3_000;
        let video_au = build_video_access_unit(video, frame_index);
        if !video_au.is_empty() {
            push_pes_packets(&mut out, VIDEO_PID, 0xE0, &mut cc_video, pts, &video_au);
        }
        let audio_au = build_audio_access_unit(audio);
        if !audio_au.is_empty() {
            push_pes_packets(&mut out, AUDIO_PID, 0xBD, &mut cc_audio, pts, &audio_au);
        }
    }
    out
}

fn build_video_access_unit(video: VideoCodecFixture, frame_index: usize) -> Vec<u8> {
    match video {
        VideoCodecFixture::None => Vec::new(),
        VideoCodecFixture::H264 => {
            if frame_index == 0 {
                let mut au = Vec::new();
                au.extend_from_slice(&[
                    0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0xf4, 0x05, 0x01, 0x6c, 0x80,
                ]);
                au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
                au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0]);
                au
            } else {
                vec![0, 0, 0, 1, 0x41, 0x9a, 0x24, 0x6c, 0x41]
            }
        }
        VideoCodecFixture::H264MissingInitialSpsPps => {
            if frame_index == 0 {
                vec![0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0]
            } else {
                let mut au = Vec::new();
                au.extend_from_slice(&[
                    0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0xf4, 0x05, 0x01, 0x6c, 0x80,
                ]);
                au.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
                au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0]);
                au
            }
        }
        VideoCodecFixture::H265 => {
            if frame_index == 0 {
                let mut au = Vec::new();
                au.extend_from_slice(&[0, 0, 0, 1, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60]);
                au.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03]);
                au.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xc1, 0x72, 0xb4, 0x62, 0x40]);
                au.extend_from_slice(&[0, 0, 0, 1, 0x26, 0x01, 0xaf, 0x06, 0x80]);
                au
            } else {
                vec![0, 0, 0, 1, 0x02, 0x01, 0xd0, 0x12, 0x80]
            }
        }
    }
}

fn build_audio_access_unit(audio: AudioCodecFixture) -> Vec<u8> {
    match audio {
        AudioCodecFixture::None => Vec::new(),
        AudioCodecFixture::Pcma8k => {
            // Non-constant G.711 A-law samples representing a synthetic tone.
            (0_u8..160).map(|idx| 0x55 ^ (idx & 0x1f)).collect()
        }
        AudioCodecFixture::Pcmu16k => {
            // Non-constant G.711 mu-law samples at 16 kHz cadence (320 samples / 20 ms).
            (0_u16..320)
                .map(|idx| 0x7f ^ ((idx as u8) & 0x1f))
                .collect()
        }
        AudioCodecFixture::Opus => {
            // Minimal valid Opus packet (config 31 CELT FB 20ms, 1 frame) with non-zero payload.
            vec![0xf8, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde]
        }
        AudioCodecFixture::AacAdts => {
            // 7-byte ADTS header (AAC-LC, 16 kHz, mono, frame_len = 15) + 8 payload bytes.
            vec![
                0xff, 0xf1, 0x60, 0x40, 0x01, 0xff, 0xfc, 0x21, 0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc,
                0xde,
            ]
        }
        AudioCodecFixture::DigitalSilencePcma8k => {
            // Digital silence in A-law (`0xD5` represents PCM 0).
            vec![0xD5; 160]
        }
        AudioCodecFixture::AlternatingSilencePcma8k => (0_usize..160)
            .map(|i| if i % 2 == 0 { 0xD5 } else { 0x55 })
            .collect(),
    }
}

fn push_pat(out: &mut Vec<u8>, cc: &mut u8) {
    let mut section = vec![
        0x00, // pointer_field
        0x00, // table_id = PAT
        0xb0,
        0x0d, // section_syntax_indicator=1, length=13
        0x00,
        0x01, // transport_stream_id = 1
        0xc1, // version=0, current_next=1
        0x00, // section_number
        0x00, // last_section_number
        0x00,
        0x01, // program_number = 1
        0xe0 | ((PMT_PID >> 8) as u8 & 0x1f),
        (PMT_PID & 0xff) as u8,
    ];
    let crc = mpeg2_crc32(&section[1..]);
    section.extend_from_slice(&crc.to_be_bytes());
    push_psi_packet(out, PAT_PID, cc, &section);
}

fn push_pmt(out: &mut Vec<u8>, cc: &mut u8, video: VideoCodecFixture, audio: AudioCodecFixture) {
    let mut streams = Vec::new();
    match video {
        VideoCodecFixture::None => {}
        VideoCodecFixture::H264 | VideoCodecFixture::H264MissingInitialSpsPps => {
            append_pmt_entry(&mut streams, 0x1b, VIDEO_PID, &[]);
        }
        VideoCodecFixture::H265 => {
            append_pmt_entry(&mut streams, 0x24, VIDEO_PID, &[]);
        }
    }
    match audio {
        AudioCodecFixture::None => {}
        AudioCodecFixture::Pcma8k
        | AudioCodecFixture::DigitalSilencePcma8k
        | AudioCodecFixture::AlternatingSilencePcma8k => {
            let desc = [0x05, 0x04, b'P', b'C', b'M', b'A'];
            append_pmt_entry(&mut streams, 0x90, AUDIO_PID, &desc);
        }
        AudioCodecFixture::Pcmu16k => {
            let desc = [0x05, 0x06, b'P', b'C', b'M', b'U', 0x3e, 0x80];
            append_pmt_entry(&mut streams, 0x91, AUDIO_PID, &desc);
        }
        AudioCodecFixture::Opus => {
            let desc = [0x05, 0x04, b'O', b'p', b'u', b's', 0x7f, 0x02, 0x80, 0x02];
            append_pmt_entry(&mut streams, 0x06, AUDIO_PID, &desc);
        }
        AudioCodecFixture::AacAdts => {
            append_pmt_entry(&mut streams, 0x0f, AUDIO_PID, &[]);
        }
    }
    let pcr_pid = if video == VideoCodecFixture::None {
        AUDIO_PID
    } else {
        VIDEO_PID
    };
    let section_len = 9 + streams.len() + 4;
    let mut section = Vec::with_capacity(1 + 3 + section_len);
    section.push(0x00); // pointer_field
    section.push(0x02); // table_id = PMT
    section.push(0xb0 | (((section_len >> 8) as u8) & 0x0f));
    section.push((section_len & 0xff) as u8);
    section.extend_from_slice(&[0x00, 0x01]); // program_number = 1
    section.push(0xc1);
    section.push(0x00);
    section.push(0x00);
    section.push(0xe0 | ((pcr_pid >> 8) as u8 & 0x1f));
    section.push((pcr_pid & 0xff) as u8);
    section.extend_from_slice(&[0xf0, 0x00]); // program_info_length = 0
    section.extend_from_slice(&streams);
    let crc = mpeg2_crc32(&section[1..]);
    section.extend_from_slice(&crc.to_be_bytes());
    push_psi_packet(out, PMT_PID, cc, &section);
}

fn append_pmt_entry(out: &mut Vec<u8>, stream_type: u8, pid: u16, descriptors: &[u8]) {
    out.push(stream_type);
    out.push(0xe0 | ((pid >> 8) as u8 & 0x1f));
    out.push((pid & 0xff) as u8);
    out.push(0xf0 | (((descriptors.len() >> 8) as u8) & 0x0f));
    out.push((descriptors.len() & 0xff) as u8);
    out.extend_from_slice(descriptors);
}

fn push_psi_packet(out: &mut Vec<u8>, pid: u16, cc: &mut u8, payload: &[u8]) {
    let mut pkt = [0xff_u8; TS_PACKET_SIZE];
    pkt[0] = TS_SYNC_BYTE;
    pkt[1] = 0x40 | ((pid >> 8) as u8 & 0x1f);
    pkt[2] = (pid & 0xff) as u8;
    pkt[3] = 0x10 | (*cc & 0x0f);
    *cc = (*cc + 1) & 0x0f;
    let copy_len = payload.len().min(TS_PACKET_SIZE - 4);
    pkt[4..4 + copy_len].copy_from_slice(&payload[..copy_len]);
    out.extend_from_slice(&pkt);
}

fn push_pes_packets(
    out: &mut Vec<u8>,
    pid: u16,
    stream_id: u8,
    cc: &mut u8,
    pts: u64,
    payload: &[u8],
) {
    let pes_header = build_pes_header(stream_id, pts, payload.len());
    let mut pes = Vec::with_capacity(pes_header.len() + payload.len());
    pes.extend_from_slice(&pes_header);
    pes.extend_from_slice(payload);

    let mut offset = 0_usize;
    let mut first = true;
    while offset < pes.len() {
        let mut pkt = [0xff_u8; TS_PACKET_SIZE];
        pkt[0] = TS_SYNC_BYTE;
        pkt[1] = if first { 0x40 } else { 0x00 } | ((pid >> 8) as u8 & 0x1f);
        pkt[2] = (pid & 0xff) as u8;
        let remaining = pes.len() - offset;
        if remaining >= TS_PACKET_SIZE - 4 {
            pkt[3] = 0x10 | (*cc & 0x0f);
            pkt[4..TS_PACKET_SIZE].copy_from_slice(&pes[offset..offset + TS_PACKET_SIZE - 4]);
            offset += TS_PACKET_SIZE - 4;
        } else {
            let stuffing = (TS_PACKET_SIZE - 4) - remaining;
            pkt[3] = 0x30 | (*cc & 0x0f);
            if stuffing == 1 {
                pkt[4] = 0;
                pkt[5..5 + remaining].copy_from_slice(&pes[offset..]);
            } else {
                pkt[4] = (stuffing - 1) as u8;
                pkt[5] = 0x00;
                pkt[6..4 + stuffing].fill(0xff);
                pkt[4 + stuffing..TS_PACKET_SIZE].copy_from_slice(&pes[offset..]);
            }
            offset = pes.len();
        }
        *cc = (*cc + 1) & 0x0f;
        first = false;
        out.extend_from_slice(&pkt);
    }
}

fn build_pes_header(stream_id: u8, pts: u64, payload_len: usize) -> Vec<u8> {
    let total_len = payload_len + 8;
    let pes_len = if total_len <= u16::MAX as usize {
        total_len as u16
    } else {
        0
    };
    let mut header = Vec::with_capacity(14);
    header.extend_from_slice(&[0x00, 0x00, 0x01, stream_id]);
    header.extend_from_slice(&pes_len.to_be_bytes());
    header.extend_from_slice(&[0x80, 0x80, 0x05]);
    header.push(0x21 | (((pts >> 29) as u8) & 0x0e));
    header.push(((pts >> 22) & 0xff) as u8);
    header.push(0x01 | (((pts >> 14) as u8) & 0xfe));
    header.push(((pts >> 7) & 0xff) as u8);
    header.push(0x01 | (((pts << 1) as u8) & 0xfe));
    header
}

fn mpeg2_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &byte in data {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            if crc & 0x8000_0000 != 0 {
                crc = (crc << 1) ^ 0x04c1_1db7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}
