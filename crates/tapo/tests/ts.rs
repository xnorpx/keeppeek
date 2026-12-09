//! Integration tests for bounded MPEG-TS demuxing, codec detection, SPS/PPS, silence, and muxing.

use tapo::error::ErrorKind;
use tapo::ts::{AudioCodec, SampleCodec, TS_PACKET_LEN, TsDemuxer, TsMuxer, VideoCodec};

fn make_ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; TS_PACKET_LEN] {
    let mut pkt = [0xFFu8; TS_PACKET_LEN];
    pkt[0] = 0x47;
    pkt[1] = if pusi { 0x40 } else { 0x00 } | ((pid >> 8) as u8 & 0x1F);
    pkt[2] = (pid & 0xFF) as u8;
    let take = payload.len().min(184);
    if take == 184 {
        pkt[3] = 0x10 | (cc & 0x0F);
        pkt[4..188].copy_from_slice(&payload[..184]);
    } else {
        let stuff = 184 - take;
        pkt[3] = 0x30 | (cc & 0x0F);
        pkt[4] = u8::try_from(stuff - 1).unwrap();
        if stuff >= 2 {
            pkt[5] = 0x00;
        }
        pkt[4 + stuff..188].copy_from_slice(&payload[..take]);
    }
    pkt
}

fn build_pat_pmt(streams: &[(u8, u16, &[u8])]) -> Vec<u8> {
    let pat_payload = [
        0x00, // pointer
        0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xF0,
        0x00, // prog 1 -> PID 0x1000
        0x00, 0x00, 0x00, 0x00, // CRC placeholder (not validated)
    ];
    let mut pmt = vec![
        0x00, 0x02, 0xB0, 0x00, 0x00, 0x01, 0xC1, 0x00, 0x00, 0xE1, 0x00, 0xF0, 0x00,
    ];
    for &(st, pid, desc) in streams {
        pmt.push(st);
        pmt.push(0xE0 | ((pid >> 8) as u8 & 0x1F));
        pmt.push((pid & 0xFF) as u8);
        pmt.push(0xF0);
        pmt.push(u8::try_from(desc.len()).unwrap());
        pmt.extend_from_slice(desc);
    }
    pmt.extend_from_slice(&[0, 0, 0, 0]);
    let sec_len = u16::try_from(pmt.len() - 4).unwrap();
    pmt[2] = 0xB0 | ((sec_len >> 8) as u8 & 0x0F);
    pmt[3] = (sec_len & 0xFF) as u8;

    let mut out = Vec::new();
    out.extend_from_slice(&make_ts_packet(0x0000, true, 0, &pat_payload));
    out.extend_from_slice(&make_ts_packet(0x1000, true, 0, &pmt));
    out
}

fn build_pes(stream_id: u8, pts_33: Option<u64>, payload: &[u8]) -> Vec<u8> {
    let opt_len = if pts_33.is_some() { 5usize } else { 0 };
    let pes_len = u16::try_from(3 + opt_len + payload.len()).unwrap_or(0);
    let mut pes = vec![0x00, 0x00, 0x01, stream_id];
    pes.extend_from_slice(&pes_len.to_be_bytes());
    pes.push(0x80);
    pes.push(if pts_33.is_some() { 0x80 } else { 0x00 });
    pes.push(u8::try_from(opt_len).unwrap());
    if let Some(p) = pts_33 {
        pes.extend_from_slice(&[
            0x21 | (((p >> 29) as u8) & 0x0E),
            ((p >> 22) & 0xFF) as u8,
            0x01 | (((p >> 14) as u8) & 0xFE),
            ((p >> 7) & 0xFF) as u8,
            0x01 | (((p << 1) as u8) & 0xFE),
        ]);
    }
    pes.extend_from_slice(payload);
    pes
}

#[test]
fn detects_h264_sps_pps_injection_and_pcmu_16k_without_relabeling() {
    let mut stream = build_pat_pmt(&[(0x1B, 0x0100, &[]), (0x91, 0x0101, &[])]);
    let sps_pps_idr = [
        0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E, // SPS
        0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80, // PPS
        0, 0, 0, 1, 0x65, 0x88, 0x84, // IDR
    ];
    let idr_without_sps = [0, 0, 0, 1, 0x65, 0x99, 0xAA];
    let pcmu_audio = [0x12u8; 32];

    let pes1 = build_pes(0xE0, Some(90_000), &sps_pps_idr);
    let pes2 = build_pes(0xE0, Some(93_000), &idr_without_sps);
    let pes_a = build_pes(0xC0, Some(90_000), &pcmu_audio);
    stream.extend_from_slice(&make_ts_packet(0x0100, true, 0, &pes1));
    stream.extend_from_slice(&make_ts_packet(0x0100, true, 1, &pes2));
    stream.extend_from_slice(&make_ts_packet(0x0101, true, 0, &pes_a));

    let mut demux = TsDemuxer::new();
    for byte in stream.chunks(7) {
        demux.push(byte).unwrap();
    }
    let mut samples = demux.drain_samples().unwrap();
    samples.extend(demux.finish());

    assert_eq!(demux.diagnostics().video_codec, Some(VideoCodec::H264));
    assert_eq!(demux.diagnostics().audio_codec, Some(AudioCodec::Pcmu16k));

    let v_samples: Vec<_> = samples
        .iter()
        .filter(|s| matches!(s.codec, SampleCodec::Video(VideoCodec::H264)))
        .collect();
    assert_eq!(v_samples.len(), 2);
    assert!(v_samples[0].is_keyframe);
    assert!(!v_samples[0].missing_parameter_sets);
    // Second keyframe omitted SPS/PPS, so demuxer injected cached SPS/PPS.
    assert!(v_samples[1].is_keyframe);
    assert!(!v_samples[1].missing_parameter_sets);
    assert!(
        v_samples[1]
            .data
            .windows(4)
            .any(|w| w == [0x67, 0x42, 0x00, 0x1E])
    );

    let a_samples: Vec<_> = samples
        .iter()
        .filter(|s| matches!(s.codec, SampleCodec::Audio(AudioCodec::Pcmu16k)))
        .collect();
    assert_eq!(a_samples.len(), 1);
    assert!(!a_samples[0].is_digital_silence);
}

#[test]
fn detects_missing_initial_sps_pps_h265_opus_and_digital_silence() {
    // Reproduces go2rtc #2202: IDR frame before any SPS/PPS.
    let mut stream = build_pat_pmt(&[
        (0x24, 0x0100, &[]),
        (0x06, 0x0101, &[0x05, 0x04, b'O', b'p', b'u', b's']),
    ]);
    let irap_only = [0, 0, 0, 1, 0x26, 0x01, 0xAA, 0xBB]; // H.265 IDR_W_RADL (NAL 19)
    let pes_v = build_pes(0xE0, Some((1 << 33) - 10), &irap_only);
    let pes_v2 = build_pes(0xE0, Some(50), &irap_only); // 33-bit wrap!
    let pes_a = build_pes(0xBD, Some(100), &[0x00; 20]);
    stream.extend_from_slice(&make_ts_packet(0x0100, true, 0, &pes_v));
    stream.extend_from_slice(&make_ts_packet(0x0100, true, 1, &pes_v2));
    stream.extend_from_slice(&make_ts_packet(0x0101, true, 0, &pes_a));

    let mut demux = TsDemuxer::new();
    demux.push(&stream).unwrap();
    let samples = demux.drain_samples().unwrap();

    assert_eq!(demux.diagnostics().video_codec, Some(VideoCodec::H265));
    assert_eq!(demux.diagnostics().audio_codec, Some(AudioCodec::Opus));
    assert!(demux.diagnostics().audio_present_but_silent());
    assert_eq!(demux.diagnostics().missing_parameter_set_frames, 2);

    let v0 = &samples[0];
    let v1 = &samples[1];
    assert!(v0.missing_parameter_sets);
    assert!(v1.pts_90khz.unwrap() > v0.pts_90khz.unwrap());
    assert!(!v1.discontinuity);
}

#[test]
fn resync_bounds_corrupt_bytes_and_muxer_round_trips() {
    let mut demux = TsDemuxer::new();
    demux.push(&vec![0xAA; 5000]).unwrap();
    assert_eq!(
        demux.drain_samples().unwrap_err().kind(),
        ErrorKind::MalformedResponse
    );

    let mut muxer = TsMuxer::new(AudioCodec::Pcma8k);
    let mut ts = muxer.header_packets();
    ts.extend_from_slice(
        &muxer
            .mux_audio_frame(Some(180_000), &[0x11, 0x22, 0x33, 0x44])
            .unwrap(),
    );

    let mut round = TsDemuxer::new();
    round.push(&ts).unwrap();
    let samples = round.drain_samples().unwrap();
    assert_eq!(samples.len(), 1);
    assert_eq!(samples[0].codec, SampleCodec::Audio(AudioCodec::Pcma8k));
    assert_eq!(samples[0].pts_90khz, Some(180_000));
    assert_eq!(samples[0].data, vec![0x11, 0x22, 0x33, 0x44]);
}

#[test]
fn recovers_from_isolated_corrupt_adaptation_and_handles_alternating_silence_and_opus_au() {
    // Reproduces go2rtc #383, #2347, #2140, and #1914.
    let mut stream = build_pat_pmt(&[
        (0x24, 0x0100, &[]),
        (0x06, 0x0101, &[0x05, 0x04, b'O', b'p', b'u', b's']),
    ]);

    // 1. Corrupt TS packet (adaptation_field_length = 220 > 183): skipped, does not abort stream!
    let mut bad_adapt = [0xFFu8; TS_PACKET_LEN];
    bad_adapt[0..5].copy_from_slice(&[0x47, 0x01, 0x00, 0x30, 220]);
    stream.extend_from_slice(&bad_adapt);

    // 2. Valid H.265 keyframe containing an empty PREFIX_SEI_NUT (NAL 39, length 2) that must be stripped (#1914).
    let mut h265_au = Vec::new();
    h265_au.extend_from_slice(&[0, 0, 0, 1, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60]);
    h265_au.extend_from_slice(&[0, 0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03]);
    h265_au.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xc1, 0x72, 0xb4, 0x62, 0x40]);
    h265_au.extend_from_slice(&[0, 0, 0, 1, 0x4e, 0x01]); // empty NALU type 39
    h265_au.extend_from_slice(&[0, 0, 0, 1, 0x26, 0x01, 0xaf, 0x06]);
    let pes_v = build_pes(0xE0, Some(90_000), &h265_au);
    stream.extend_from_slice(&make_ts_packet(0x0100, true, 0, &pes_v));

    // 3. ETSI TS 103 441 Opus AU header (0x7FE0, size = 4, raw Opus = [0xF8, 0xAA, 0xBB, 0xCC]).
    let opus_au = [0x7F, 0xE0, 0x04, 0xF8, 0xAA, 0xBB, 0xCC];
    let pes_o = build_pes(0xBD, Some(90_000), &opus_au);
    stream.extend_from_slice(&make_ts_packet(0x0101, true, 0, &pes_o));

    let mut demux = TsDemuxer::new();
    demux.push(&stream).unwrap();
    let mut samples = demux.drain_samples().unwrap();
    samples.extend(demux.finish());

    assert_eq!(demux.diagnostics().corrupt_packets, 1);
    let h265 = samples
        .iter()
        .find(|s| matches!(s.codec, SampleCodec::Video(_)))
        .unwrap();
    assert!(!h265.data.windows(6).any(|w| w == [0, 0, 0, 1, 0x4e, 0x01]));
    let opus = samples
        .iter()
        .find(|s| matches!(s.codec, SampleCodec::Audio(AudioCodec::Opus)))
        .unwrap();
    assert_eq!(opus.data, vec![0xF8, 0xAA, 0xBB, 0xCC]);

    // Alternating 0xD5/0x55 PCMA idle fill is detected as digital silence (#2347).
    let mut silence_stream = build_pat_pmt(&[(0x90, 0x0101, &[])]);
    let alt: Vec<u8> = (0..64)
        .map(|i| if i % 2 == 0 { 0xD5 } else { 0x55 })
        .collect();
    silence_stream.extend_from_slice(&make_ts_packet(
        0x0101,
        true,
        0,
        &build_pes(0xC0, Some(100), &alt),
    ));
    let mut sil_demux = TsDemuxer::new();
    sil_demux.push(&silence_stream).unwrap();
    let sil_samples = sil_demux.drain_samples().unwrap();
    assert_eq!(sil_samples.len(), 1);
    assert!(sil_samples[0].is_digital_silence);
    assert!(sil_demux.diagnostics().audio_present_but_silent());
}

#[test]
fn fails_closed_after_repeated_corrupt_ts_packets() {
    let mut stream = build_pat_pmt(&[(0x1B, 0x0100, &[])]);
    let mut bad_adapt = [0xFFu8; TS_PACKET_LEN];
    bad_adapt[0..5].copy_from_slice(&[0x47, 0x01, 0x00, 0x30, 220]);
    for _ in 0..17 {
        stream.extend_from_slice(&bad_adapt);
    }
    let mut demux = TsDemuxer::new();
    demux.push(&stream).unwrap();
    assert_eq!(
        demux.drain_samples().unwrap_err().kind(),
        ErrorKind::MalformedResponse
    );
}
