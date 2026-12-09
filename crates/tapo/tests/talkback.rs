//! Integration tests for backchannel-only TCP 8800 talkback lifecycle and busy handling.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

use md5::{Digest as _, Md5};
use serde_json::{Value, json};

use tapo::credentials::{MediaCredentials, MediaSecret};
use tapo::crypto::{HashAlgorithm, MediaSessionKeys, decrypt_media_payload, media_password_digest};
use tapo::error::ErrorKind;
use tapo::media::{MediaClient, MediaClientConfig, MediaStreamParams};
use tapo::multipart::{MultipartDecoder, encode_multipart_part};
use tapo::ts::{
    AudioCodec, HUB_CHILD_TALKBACK_FRAME_BYTES, HUB_CHILD_TALKBACK_GROUP_BYTES,
    HUB_CHILD_TALKBACK_PTS_STEP_90KHZ, SampleCodec, TS_PACKET_LEN, TsDemuxer, TsMuxer,
};
use test_tapo::{DeviceProfile, FakeTapo};

fn md5_hex(s: &str) -> String {
    Md5::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn digest_response(
    auth_hdr: &str,
    username: &str,
    realm: &str,
    digest_pw: &str,
    nonce: &str,
) -> String {
    let ha1 = md5_hex(&format!("{username}:{realm}:{digest_pw}"));
    let ha2 = md5_hex("POST:/stream");
    let get_field = |name: &str| -> String {
        for part in auth_hdr.split(',') {
            let part = part.trim().trim_start_matches("Digest ");
            if let Some((k, v)) = part.split_once('=')
                && k.trim() == name
            {
                return v.trim().trim_matches('"').to_owned();
            }
        }
        String::new()
    };
    md5_hex(&format!(
        "{ha1}:{nonce}:{}:{}:{}:{ha2}",
        get_field("nc"),
        get_field("cnonce"),
        get_field("qop")
    ))
}

#[test]
fn backchannel_only_talkback_sends_aec_no_preview_and_encrypted_audio_mp2t() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let secret = MediaSecret::raw("TalkSecret").unwrap();
    let digest_pw = media_password_digest(&secret, HashAlgorithm::Md5).unwrap();

    let server = thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = tcp.read(&mut buf).unwrap();
        tcp.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"tp\", nonce=\"n1\", qop=\"auth\"\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();

        let n = tcp.read(&mut buf).unwrap();
        let head = std::str::from_utf8(&buf[..n]).unwrap();
        let auth = head
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
            .unwrap();
        assert!(head.contains("POST /stream HTTP/1.1"));
        let _ = digest_response(auth, "admin", "tp", digest_pw.as_str(), "n1");

        tcp.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: multipart/mixed; boundary=--device-stream-boundary--\r\nKey-Exchange: nonce=\"kx1\", username=\"admin\"\r\n\r\n",
        )
        .unwrap();

        let mut req_decoder =
            MultipartDecoder::with_boundary("--client-stream-boundary--").unwrap();
        let setup_part = loop {
            let n = tcp.read(&mut buf).unwrap();
            req_decoder.push(&buf[..n]).unwrap();
            if let Some(p) = req_decoder.next_part().unwrap() {
                break p;
            }
        };
        let setup_json: Value = serde_json::from_slice(&setup_part.body).unwrap();
        // Verify backchannel-only mode did NOT open a preview stream.
        assert!(setup_json["params"].get("preview").is_none());
        assert_eq!(setup_json["params"]["talk"]["mode"], "aec");

        let reply = encode_multipart_part(
            "--device-stream-boundary--",
            "application/json",
            &[("X-Session-Id", "88")],
            serde_json::to_string(
                &json!({"type": "response", "seq": 1, "params": {"session_id": "88"}}),
            )
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        tcp.write_all(&reply).unwrap();

        let keys = MediaSessionKeys::derive("admin", "kx1", digest_pw.as_str()).unwrap();
        let mut received_parts = Vec::new();
        while received_parts.len() < 2 {
            let n = tcp.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            req_decoder.push(&buf[..n]).unwrap();
            while let Some(p) = req_decoder.next_part().unwrap() {
                received_parts.push(p);
            }
        }
        assert_eq!(received_parts[0].content_type, "audio/mp2t");
        assert_eq!(received_parts[0].session_id, Some(88));
        assert!(received_parts[0].encrypted);

        let mut demux = TsDemuxer::new();
        for p in received_parts {
            let plain = decrypt_media_payload(&keys, &p.body).unwrap();
            demux.push(&plain).unwrap();
        }
        let samples = demux.drain_samples().unwrap();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].codec, SampleCodec::Audio(AudioCodec::Pcma8k));
        assert_eq!(samples[0].data, vec![0x2A; 160]);
    });

    let cfg = MediaClientConfig::new(addr, MediaCredentials::admin(secret));
    let client = MediaClient::connect(cfg, "cnonce1").unwrap();
    let mut talk = client.into_talkback(AudioCodec::Pcma8k, true).unwrap();
    assert_eq!(talk.session_id(), 88);
    talk.send_audio_frame(Some(90_000), &[0x2A; 160]).unwrap();
    talk.close();

    let _ = server.join();
}

#[test]
fn talkback_maps_busy_52411_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let mut buf = [0u8; 2048];
        let _ = tcp.read(&mut buf).unwrap();
        tcp.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"tp\", nonce=\"n2\", qop=\"auth\"\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();
        let _ = tcp.read(&mut buf).unwrap();
        tcp.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: multipart/mixed; boundary=--device-stream-boundary--\r\nKey-Exchange: nonce=\"kx2\", username=\"admin\"\r\n\r\n",
        )
        .unwrap();
        let _ = tcp.read(&mut buf).unwrap();
        let busy = encode_multipart_part(
            "--device-stream-boundary--",
            "application/json",
            &[],
            br#"{"type":"response","seq":1,"error_code":-52411}"#,
        )
        .unwrap();
        tcp.write_all(&busy).unwrap();
    });

    let cfg = MediaClientConfig::new(
        addr,
        MediaCredentials::admin(MediaSecret::raw("pw").unwrap()),
    );
    let client = MediaClient::connect(cfg, "cn").unwrap();
    let err = client.into_talkback(AudioCodec::Pcma8k, false).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TalkbackBusy);
    let _ = server.join();
}

#[test]
fn hub_child_talkback_uses_talk_query_encrypts_and_emits_1504_byte_groups() {
    // Reproduces go2rtc #2013: D230/C420 behind H200 hub requires type=talk&mode=aec in URL,
    // AES encryption, repeated PAT+PMT (PMT=66, ES=68, PCR=0x100), CC=0 reset, 960B payload/group.
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::h200_hub())
        .media_credentials("admin", "HubSecret!")
        .start()
        .unwrap();
    let child_id = fake.profile().children()[0].device_id.clone();

    let mut cfg = MediaClientConfig::new(
        fake.media_address(),
        MediaCredentials::admin(MediaSecret::raw("HubSecret!").unwrap()),
    );
    cfg.params = MediaStreamParams {
        device_id: Some(child_id.clone()),
        player_id: Some("player-hub-1".to_owned()),
        stream_type: Some("talk".to_owned()),
        talk_mode: Some("aec".to_owned()),
        start_time: None,
    };

    let client = MediaClient::connect(cfg, "cn-hub").unwrap();
    let mut talk = client
        .into_hub_child_talkback(AudioCodec::Pcma8k, true)
        .unwrap();
    talk.send_audio_frame(Some(0), &vec![0x2A; HUB_CHILD_TALKBACK_FRAME_BYTES])
        .unwrap();
    talk.send_audio_frame(None, &[0x33; 100]).unwrap();
    talk.close();

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while fake.talk_uploads().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }

    let reqs = fake.requests();
    let media_req = reqs
        .iter()
        .rfind(|r| r.server() == "media" && r.authenticated())
        .unwrap();
    assert!(media_req.target().contains("type=talk"));
    assert!(media_req.target().contains("mode=aec"));
    assert!(media_req.target().contains(&child_id));

    let uploads = fake.talk_uploads();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].cleanly_closed);
    // 1st full 960B group + 1 flushed padded 960B tail group on close().
    assert_eq!(uploads[0].frames.len(), 2);
    for (idx, group) in uploads[0].frames.iter().enumerate() {
        assert_eq!(group.len(), HUB_CHILD_TALKBACK_GROUP_BYTES);
        // PAT maps to PMT PID 66.
        assert_eq!(u16::from_be_bytes([group[15], group[16]]) & 0x1FFF, 66);
        // PMT packet PID == 66, PCR PID == 0x100, stream_type == 0x90, ES PID == 68.
        let pmt = &group[TS_PACKET_LEN..TS_PACKET_LEN * 2];
        assert_eq!(u16::from_be_bytes([pmt[1], pmt[2]]) & 0x1FFF, 66);
        assert_eq!(u16::from_be_bytes([pmt[13], pmt[14]]) & 0x1FFF, 0x0100);
        assert_eq!(pmt[17], 0x90);
        assert_eq!(u16::from_be_bytes([pmt[18], pmt[19]]) & 0x1FFF, 68);
        // PES header in 3rd packet: ES PID 68, CC == 0, PES_packet_length == 960, PTS += 10800.
        let pes_pkt = &group[TS_PACKET_LEN * 2..TS_PACKET_LEN * 3];
        assert_eq!(u16::from_be_bytes([pes_pkt[1], pes_pkt[2]]) & 0x1FFF, 68);
        assert_eq!(pes_pkt[3] & 0x0F, 0);
        assert_eq!(u16::from_be_bytes([pes_pkt[8], pes_pkt[9]]), 960);
        let b = &pes_pkt[13..18];
        let pts = (u64::from(b[0] & 0x0E) << 29)
            | (u64::from(b[1]) << 22)
            | (u64::from(b[2] & 0xFE) << 14)
            | (u64::from(b[3]) << 7)
            | (u64::from(b[4]) >> 1);
        assert_eq!(pts, (idx as u64) * HUB_CHILD_TALKBACK_PTS_STEP_90KHZ);
    }
}

#[test]
fn direct_talkback_20ms_frame_fits_single_ts_packet_and_reopens_cleanly() {
    // Reproduces go2rtc #2645 and #1836/#547.
    let mut muxer = TsMuxer::new(AudioCodec::Pcma8k);
    let one_packet = muxer.mux_audio_frame(Some(1_800), &[0x44; 160]).unwrap();
    assert_eq!(one_packet.len(), TS_PACKET_LEN);

    let fake = FakeTapo::builder()
        .profile(DeviceProfile::direct_fixed())
        .media_credentials("admin", "TalkAgain1")
        .start()
        .unwrap();
    for i in 0..2 {
        let cfg = MediaClientConfig::new(
            fake.media_address(),
            MediaCredentials::admin(MediaSecret::raw("TalkAgain1").unwrap()),
        );
        let client = MediaClient::connect(cfg, &format!("cn-reopen-{i}")).unwrap();
        let mut talk = client.into_talkback(AudioCodec::Pcma8k, true).unwrap();
        talk.send_audio_frame(Some(0), &[0x11; 160]).unwrap();
        talk.close();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while fake.is_talk_active() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let uploads = fake.talk_uploads();
    assert_eq!(uploads.len(), 2);
    assert!(uploads.iter().all(|u| u.cleanly_closed));
}
