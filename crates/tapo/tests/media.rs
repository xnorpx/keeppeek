//! Integration tests for TCP 8800 multipart framing, Digest auth, Key-Exchange, and preview.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use md5::{Digest as _, Md5};
use serde_json::json;

use tapo::credentials::{MediaCredentials, MediaSecret};
use tapo::crypto::{HashAlgorithm, MediaSessionKeys, encrypt_media_payload, media_password_digest};
use tapo::error::ErrorKind;
use tapo::media::{MediaClient, MediaClientConfig, MediaStreamParams};
use tapo::multipart::{MultipartDecoder, encode_multipart_part};
use tapo::ts::{SampleCodec, TS_PACKET_LEN, VideoCodec};

#[test]
fn multipart_decoder_handles_byte_by_byte_splits_and_invalid_frames() {
    let mut wire = Vec::new();
    wire.extend_from_slice(
        &encode_multipart_part(
            "--device-stream-boundary--",
            "application/json",
            &[
                ("X-Session-Id", "7"),
                ("X-Data-Sequence", "1"),
                ("X-If-Encrypt", "0"),
            ],
            br#"{"seq":1}"#,
        )
        .unwrap(),
    );
    wire.extend_from_slice(
        &encode_multipart_part(
            "--device-stream-boundary--",
            "video/mp2t",
            &[
                ("X-Session-Id", "7"),
                ("X-Data-Sequence", "2"),
                ("X-If-Encrypt", "1"),
            ],
            &[0xAA; 32],
        )
        .unwrap(),
    );
    wire.extend_from_slice(b"----device-stream-boundary----");

    // Feed split at every single byte position!
    let mut decoder = MultipartDecoder::from_content_type(Some(
        "multipart/mixed; boundary=--device-stream-boundary--",
    ))
    .unwrap();
    let mut parts = Vec::new();
    for byte in wire.chunks(1) {
        decoder.push(byte).unwrap();
        while let Some(part) = decoder.next_part().unwrap() {
            parts.push(part);
        }
    }
    assert!(decoder.is_finished());
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].content_type, "application/json");
    assert!(!parts[0].encrypted);
    assert_eq!(parts[0].session_id, Some(7));
    assert_eq!(parts[1].content_type, "video/mp2t");
    assert!(parts[1].encrypted);
    assert_eq!(parts[1].data_sequence, Some(2));

    // Reject oversized Content-Length (> 1 MiB) and duplicate headers.
    let mut bad_len = MultipartDecoder::with_boundary("--device-stream-boundary--").unwrap();
    bad_len
        .push(b"--device-stream-boundary--\r\nContent-Type: video/mp2t\r\nContent-Length: 2000000\r\n\r\n")
        .unwrap();
    assert_eq!(
        bad_len.next_part().unwrap_err().kind(),
        ErrorKind::LimitExceeded
    );

    let mut dup_hdr = MultipartDecoder::with_boundary("--device-stream-boundary--").unwrap();
    dup_hdr
        .push(b"--device-stream-boundary--\r\nContent-Type: video/mp2t\r\nContent-Type: application/json\r\nContent-Length: 2\r\n\r\nhi")
        .unwrap();
    assert_eq!(
        dup_hdr.next_part().unwrap_err().kind(),
        ErrorKind::MalformedResponse
    );
}

fn md5_hex(s: &str) -> String {
    Md5::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn verify_digest_auth(
    auth_hdr: &str,
    username: &str,
    realm: &str,
    digest_pw: &str,
    nonce: &str,
    uri: &str,
) -> bool {
    let ha1 = md5_hex(&format!("{username}:{realm}:{digest_pw}"));
    let ha2 = md5_hex(&format!("POST:{uri}"));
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
    let nc = get_field("nc");
    let cnonce = get_field("cnonce");
    let qop = get_field("qop");
    let expected = md5_hex(&format!("{ha1}:{nonce}:{nc}:{cnonce}:{qop}:{ha2}"));
    get_field("response") == expected
}

fn minimal_h264_ts() -> Vec<u8> {
    let mut pat = [0xFFu8; TS_PACKET_LEN];
    pat[0..5].copy_from_slice(&[0x47, 0x40, 0x00, 0x10, 0x00]);
    pat[5..21].copy_from_slice(&[
        0x00, 0xB0, 0x0D, 0, 1, 0xC1, 0, 0, 0, 1, 0xF0, 0, 0, 0, 0, 0,
    ]);
    let mut pmt = [0xFFu8; TS_PACKET_LEN];
    pmt[0..5].copy_from_slice(&[0x47, 0x50, 0x00, 0x10, 0x00]);
    pmt[5..26].copy_from_slice(&[
        0x02, 0xB0, 0x12, 0, 1, 0xC1, 0, 0, 0xE1, 0, 0xF0, 0, 0x1B, 0xE1, 0x00, 0xF0, 0, 0, 0, 0, 0,
    ]);
    let mut pes_pkt = [0xFFu8; TS_PACKET_LEN];
    let nal = [
        0, 0, 0, 1, 0x67, 0x42, 0, 0x1E, 0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80, 0, 0, 0, 1, 0x65, 0x88,
    ];
    let mut pes = vec![0, 0, 1, 0xE0, 0, (3 + nal.len()) as u8, 0x80, 0x00, 0x00];
    pes.extend_from_slice(&nal);
    let stuff = 184 - pes.len();
    pes_pkt[0..5].copy_from_slice(&[0x47, 0x41, 0x00, 0x30, u8::try_from(stuff - 1).unwrap()]);
    pes_pkt[5] = 0x00;
    pes_pkt[4 + stuff..188].copy_from_slice(&pes);

    let mut out = Vec::with_capacity(TS_PACKET_LEN * 3);
    out.extend_from_slice(&pat);
    out.extend_from_slice(&pmt);
    out.extend_from_slice(&pes_pkt);
    out
}

#[test]
fn media_client_digest_key_exchange_encrypted_preview_and_cancellation() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let secret = MediaSecret::raw("CloudSecret!").unwrap();
    let digest_pw = media_password_digest(&secret, HashAlgorithm::Sha256).unwrap();

    let server = thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let mut buf = [0u8; 2048];
        let _ = tcp.read(&mut buf).unwrap();
        let challenge = concat!(
            "HTTP/1.1 401 Unauthorized\r\n",
            "WWW-Authenticate: Digest realm=\"tp-cam\", nonce=\"srvnonce1\", qop=\"auth\", opaque=\"op123\", encrypt_type=\"3\"\r\n",
            "Content-Length: 0\r\n\r\n"
        );
        tcp.write_all(challenge.as_bytes()).unwrap();

        let n = tcp.read(&mut buf).unwrap();
        let req2 = std::str::from_utf8(&buf[..n]).unwrap();
        let auth_line = req2
            .lines()
            .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
            .unwrap();
        let auth_val = auth_line.split_once(':').unwrap().1.trim();
        assert!(verify_digest_auth(
            auth_val,
            "admin",
            "tp-cam",
            digest_pw.as_str(),
            "srvnonce1",
            "/stream?deviceId=child1&playerId=p1&type=video"
        ));

        let ok_hdr = concat!(
            "HTTP/1.1 200 OK\r\n",
            "Content-Type: multipart/mixed; boundary=--device-stream-boundary--\r\n",
            "Key-Exchange: nonce=\"kxnonce9\", username=\"admin\", encrypt_type=\"3\"\r\n\r\n"
        );
        tcp.write_all(ok_hdr.as_bytes()).unwrap();

        let keys = MediaSessionKeys::derive("admin", "kxnonce9", digest_pw.as_str()).unwrap();
        let _ = tcp.read(&mut buf).unwrap();
        let json_reply = encode_multipart_part(
            "--device-stream-boundary--",
            "application/json",
            &[("X-Session-Id", "55")],
            serde_json::to_string(
                &json!({"type": "response", "seq": 1, "params": {"session_id": "55"}}),
            )
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        tcp.write_all(&json_reply).unwrap();

        let enc_ts = encrypt_media_payload(&keys, &minimal_h264_ts()).unwrap();
        let ts_part = encode_multipart_part(
            "--device-stream-boundary--",
            "video/mp2t",
            &[
                ("X-Session-Id", "55"),
                ("X-Data-Sequence", "1"),
                ("X-If-Encrypt", "1"),
            ],
            &enc_ts,
        )
        .unwrap();
        tcp.write_all(&ts_part).unwrap();

        let done_part = encode_multipart_part(
            "--device-stream-boundary--",
            "application/json",
            &[("X-Session-Id", "55")],
            br#"{"type":"notification","params":{"event_type":"stream_status","status":"finished"}}"#,
        )
        .unwrap();
        tcp.write_all(&done_part).unwrap();
        tcp.write_all(b"----device-stream-boundary----").unwrap();
    });

    let mut cfg = MediaClientConfig::new(addr, MediaCredentials::admin(secret));
    cfg.params = MediaStreamParams {
        device_id: Some("child1".to_owned()),
        player_id: Some("p1".to_owned()),
        stream_type: Some("video".to_owned()),
        start_time: None,
    };
    let mut client = MediaClient::connect(cfg, "cnonce123").unwrap();
    let sid = client.start_preview(0, "HD", "default", false).unwrap();
    assert_eq!(sid, 55);

    let sample = client.next_demuxed_sample(sid).unwrap().unwrap();
    assert_eq!(sample.codec, SampleCodec::Video(VideoCodec::H264));
    assert!(sample.is_keyframe);
    assert!(client.next_demuxed_sample(sid).unwrap().is_none());
    client.close();
    let _ = server.join();

    // Cancellation stops before connecting.
    let cancel_flag = Arc::new(AtomicBool::new(true));
    let mut cancel_cfg = MediaClientConfig::new(
        addr,
        MediaCredentials::admin(MediaSecret::raw("x").unwrap()),
    );
    cancel_cfg.cancelled = Arc::new(move || cancel_flag.load(Ordering::SeqCst));
    assert_eq!(
        MediaClient::connect(cancel_cfg, "cn").unwrap_err().kind(),
        ErrorKind::Cancelled
    );
}
