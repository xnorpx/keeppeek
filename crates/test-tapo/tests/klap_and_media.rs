use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, TcpStream, UdpSocket};
use std::time::Duration;

use aws_lc_rs::cipher::{
    AES_128, DecryptionContext, EncryptionContext, PaddedBlockDecryptingKey,
    PaddedBlockEncryptingKey, UnboundCipherKey,
};
use digest_auth::{AuthContext, HttpMethod, WwwAuthenticateHeader};
use md5::{Digest as _, Md5};
use serde_json::{Value, json};
use sha1::Sha1;
use sha2::Sha256;
use test_tapo::{
    AudioCodecFixture, ControlTransport, DeviceProfile, FakeTapo, MediaDigestAlg,
    MultipartBoundaryMode, TS_PACKET_SIZE, VideoCodecFixture, emit_doorbell_ring, generate_mpeg_ts,
};

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn md5_bytes(data: &[u8]) -> [u8; 16] {
    Md5::digest(data).into()
}

fn aes_encrypt(key: &[u8; 16], iv: &[u8; 16], plain: &[u8]) -> Vec<u8> {
    let unbound = UnboundCipherKey::new(&AES_128, key).unwrap();
    let enc = PaddedBlockEncryptingKey::cbc_pkcs7(unbound).unwrap();
    let mut buf = plain.to_vec();
    enc.less_safe_encrypt(&mut buf, EncryptionContext::Iv128((*iv).into()))
        .unwrap();
    buf
}

fn aes_decrypt(key: &[u8; 16], iv: &[u8; 16], cipher: &[u8]) -> Vec<u8> {
    let unbound = UnboundCipherKey::new(&AES_128, key).unwrap();
    let dec = PaddedBlockDecryptingKey::cbc_pkcs7(unbound).unwrap();
    let mut buf = cipher.to_vec();
    let out = dec
        .decrypt(&mut buf, DecryptionContext::Iv128((*iv).into()))
        .unwrap();
    out.to_vec()
}

fn http_post_raw(
    addr: std::net::SocketAddr,
    path: &str,
    cookie: Option<&str>,
    body: &[u8],
) -> (u16, Option<String>, Vec<u8>) {
    let mut tcp = TcpStream::connect(addr).unwrap();
    let cookie_hdr = cookie
        .map(|c| format!("Cookie: TP_SESSIONID={c}\r\n"))
        .unwrap_or_default();
    let head = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n{cookie_hdr}Connection: close\r\n\r\n",
        body.len()
    );
    tcp.write_all(head.as_bytes()).unwrap();
    tcp.write_all(body).unwrap();
    tcp.flush().unwrap();

    let mut raw = Vec::new();
    tcp.read_to_end(&mut raw).unwrap();
    let hdr_end = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let hdr_str = String::from_utf8_lossy(&raw[..hdr_end]);
    let status = hdr_str
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let set_cookie = hdr_str.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case("set-cookie").then(|| {
            v.trim()
                .split(';')
                .next()
                .unwrap()
                .strip_prefix("TP_SESSIONID=")
                .unwrap()
                .to_owned()
        })
    });
    (status, set_cookie, raw[hdr_end + 4..].to_vec())
}

#[test]
fn klap_v1_v2_fallback_replay_and_false_positive_text() {
    // KLAP v1
    let v1 = FakeTapo::builder()
        .profile(DeviceProfile::klap_chime().with_control_transport(ControlTransport::KlapV1))
        .klap_credentials("user@example.com", "klap-pass")
        .start()
        .unwrap();
    let local_seed = b"LOCAL_SEED_12345".to_vec();
    let mut v1_hash_in = Vec::new();
    v1_hash_in.extend_from_slice(&md5_bytes(b"user@example.com"));
    v1_hash_in.extend_from_slice(&md5_bytes(b"klap-pass"));
    let v1_auth = md5_bytes(&v1_hash_in);
    let (st, sid, hs1_body) =
        http_post_raw(v1.klap_address(), "/app/handshake1", None, &local_seed);
    assert_eq!(st, 200);
    assert_eq!(hs1_body.len(), 48);
    let remote_seed = &hs1_body[..16];
    let mut hs2_in = remote_seed.to_vec();
    hs2_in.extend_from_slice(&v1_auth);
    let (st2, _, _) = http_post_raw(
        v1.klap_address(),
        "/app/handshake2",
        sid.as_deref(),
        &sha256_bytes(&hs2_in),
    );
    assert_eq!(st2, 200);

    // KLAP v1-reject-to-v2 fallback + encrypted request + replay rejection
    let v2 = FakeTapo::builder()
        .profile(
            DeviceProfile::klap_chime().with_control_transport(ControlTransport::KlapV1RejectToV2),
        )
        .klap_credentials("user@example.com", "klap-pass")
        .start()
        .unwrap();
    let mut v2_in = Vec::new();
    v2_in.extend_from_slice(&Sha1::digest(b"user@example.com"));
    v2_in.extend_from_slice(&Sha1::digest(b"klap-pass"));
    let v2_auth = sha256_bytes(&v2_in);
    let (st, sid, hs1) = http_post_raw(v2.klap_address(), "/app/handshake1", None, &local_seed);
    assert_eq!(st, 200);
    assert_eq!(hs1.len(), 48);
    let r_seed = &hs1[..16];

    // Server rejects wrong (v1) handshake2 proof with 403.
    let (bad_st, _, _) = http_post_raw(
        v2.klap_address(),
        "/app/handshake2",
        sid.as_deref(),
        &md5_bytes(r_seed),
    );
    assert_eq!(bad_st, 403);

    // Valid v2 handshake2 succeeds.
    let mut hs2_v2 = r_seed.to_vec();
    hs2_v2.extend_from_slice(&local_seed);
    hs2_v2.extend_from_slice(&v2_auth);
    let (ok_st, _, _) = http_post_raw(
        v2.klap_address(),
        "/app/handshake2",
        sid.as_deref(),
        &sha256_bytes(&hs2_v2),
    );
    assert_eq!(ok_st, 200);

    // Derive KLAP session cipher and test replay rejection.
    let derive = |label: &[u8]| {
        let mut buf = label.to_vec();
        buf.extend_from_slice(&local_seed);
        buf.extend_from_slice(r_seed);
        buf.extend_from_slice(&v2_auth);
        sha256_bytes(&buf)
    };
    let lsk: [u8; 16] = derive(b"lsk")[..16].try_into().unwrap();
    let iv_full = derive(b"iv");
    let iv_prefix: [u8; 12] = iv_full[..12].try_into().unwrap();
    let init_seq = i32::from_be_bytes(iv_full[28..32].try_into().unwrap());
    let sig: [u8; 28] = derive(b"ldk")[..28].try_into().unwrap();

    let seq = init_seq.wrapping_add(1);
    let mut iv = [0_u8; 16];
    iv[..12].copy_from_slice(&iv_prefix);
    iv[12..16].copy_from_slice(&seq.to_be_bytes());
    let ct = aes_encrypt(&lsk, &iv, br#"{"method":"getDeviceInfo","params":null}"#);
    let mut sig_in = sig.to_vec();
    sig_in.extend_from_slice(&seq.to_be_bytes());
    sig_in.extend_from_slice(&ct);
    let mut frame = sha256_bytes(&sig_in).to_vec();
    frame.extend_from_slice(&ct);

    let req_path = format!("/app/request?seq={seq}");
    let (r_st, _, r_body) = http_post_raw(v2.klap_address(), &req_path, sid.as_deref(), &frame);
    assert_eq!(r_st, 200);
    let resp_plain = aes_decrypt(&lsk, &iv, &r_body[32..]);
    let resp_json: Value = serde_json::from_slice(&resp_plain).unwrap();
    assert_eq!(
        resp_json["result"]["device_info"]["basic_info"]["device_model"],
        "Tapo D100C"
    );

    // Server must reject a replayed sequence number.
    let (replay_st, _, _) = http_post_raw(v2.klap_address(), &req_path, sid.as_deref(), &frame);
    assert_eq!(replay_st, 403);

    // False-positive HTTP text mode returns HTML without TP_SESSIONID.
    let fp = FakeTapo::builder()
        .profile(
            DeviceProfile::klap_chime()
                .with_control_transport(ControlTransport::KlapFalsePositiveText),
        )
        .start()
        .unwrap();
    let (fp_st, fp_sid, fp_body) =
        http_post_raw(fp.klap_address(), "/app/handshake1", None, &local_seed);
    assert_eq!(fp_st, 200);
    assert!(fp_sid.is_none());
    assert!(String::from_utf8_lossy(&fp_body).contains("klap"));
}

fn open_digest_stream(
    fake: &FakeTapo,
    target: &str,
    user: &str,
    pass: &str,
) -> (TcpStream, String, [u8; 16], [u8; 16]) {
    let mut challenge_tcp = TcpStream::connect(fake.media_address()).unwrap();
    challenge_tcp
        .write_all(format!("POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes())
        .unwrap();
    let mut resp = String::new();
    challenge_tcp.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 401"));
    let www = resp
        .lines()
        .find_map(|l| l.strip_prefix("WWW-Authenticate: "))
        .unwrap();
    let mut prompt = WwwAuthenticateHeader::parse(www).unwrap();
    let digest_pw = if www.contains("encrypt_type=\"3\"") {
        let hex: String = sha256_bytes(pass.as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        hex
    } else {
        let hex: String = md5_bytes(pass.as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        hex
    };
    let ctx = AuthContext::new_with_method(
        user,
        digest_pw.as_str(),
        target,
        None::<&[u8]>,
        HttpMethod::POST,
    );
    let auth_hdr = prompt.respond(&ctx).unwrap().to_header_string();

    let mut tcp = TcpStream::connect(fake.media_address()).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    tcp.write_all(
        format!("POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {auth_hdr}\r\nContent-Length: 0\r\n\r\n").as_bytes(),
    )
    .unwrap();
    tcp.flush().unwrap();

    let mut hdr = Vec::new();
    let mut byte = [0_u8; 1];
    while !hdr.ends_with(b"\r\n\r\n") {
        tcp.read_exact(&mut byte).unwrap();
        hdr.push(byte[0]);
    }
    let hdr_str = String::from_utf8_lossy(&hdr);
    assert!(hdr_str.starts_with("HTTP/1.1 200"));
    let kex_raw = hdr_str
        .lines()
        .find_map(|l| l.strip_prefix("Key-Exchange: "))
        .unwrap()
        .trim();
    let kex = kex_raw
        .split(',')
        .find_map(|p| p.trim().strip_prefix("nonce="))
        .map_or(kex_raw, |v| v.trim_matches('"'))
        .to_owned();
    let key = md5_bytes(format!("{kex}:{digest_pw}").as_bytes());
    let iv = md5_bytes(format!("{user}:{kex}").as_bytes());
    (tcp, hdr_str.into_owned(), key, iv)
}

fn read_one_part(reader: &mut BufReader<&mut TcpStream>) -> (String, Vec<u8>) {
    let mut line = String::new();
    loop {
        line.clear();
        let n = std::io::BufRead::read_line(reader, &mut line).unwrap();
        assert!(n > 0);
        if line != "\r\n" {
            break;
        }
    }
    let mut headers = String::new();
    let mut len = 0_usize;
    loop {
        let mut h = String::new();
        std::io::BufRead::read_line(reader, &mut h).unwrap();
        if h == "\r\n" {
            break;
        }
        if let Some(v) = h.strip_prefix("Content-Length: ") {
            len = v.trim().parse::<usize>().unwrap();
        }
        headers.push_str(&h);
    }
    let mut body = vec![0_u8; len];
    reader.read_exact(&mut body).unwrap();
    (headers, body)
}

#[test]
fn tcp_8800_digest_kex_encrypted_battery_talk_contention_and_sdvod() {
    let fake = FakeTapo::builder()
        .profile(
            DeviceProfile::battery()
                .with_media_digest(MediaDigestAlg::Sha256)
                .with_boundary_mode(MultipartBoundaryMode::LegacyUnadvertised),
        )
        .media_credentials("cloud@example.com", "MEDIA_SECRET_HEX")
        .start()
        .unwrap();

    let (mut tcp, resp_hdr, key, iv) =
        open_digest_stream(&fake, "/stream", "cloud@example.com", "MEDIA_SECRET_HEX");
    assert!(!resp_hdr.contains("boundary="));
    let preview_req =
        b"{\"type\":\"request\",\"seq\":1,\"params\":{\"preview\":{\"audio\":true}}}\n";
    tcp.write_all(preview_req).unwrap();
    tcp.flush().unwrap();

    let mut reader = BufReader::new(&mut tcp);
    let (_, ack_body) = read_one_part(&mut reader);
    let ack: Value = serde_json::from_slice(&ack_body).unwrap();
    assert_eq!(ack["params"]["error_code"], 0);
    let (media_hdrs, media_body) = read_one_part(&mut reader);
    assert!(media_hdrs.contains("X-If-Encrypt: 1"));
    assert!(media_hdrs.contains("X-Session-Id: "));
    assert!(media_hdrs.contains("X-Data-Sequence: 1"));
    let plain_ts = aes_decrypt(&key, &iv, &media_body);
    assert_eq!(plain_ts.len() % TS_PACKET_SIZE, 0);
    assert_eq!(plain_ts[0], 0x47);
    drop(reader);
    drop(tcp);

    // Talkback + contention + clean close.
    fake.set_preview_audio_active(true);
    let (mut talk_busy, _, _, _) =
        open_digest_stream(&fake, "/stream", "cloud@example.com", "MEDIA_SECRET_HEX");
    talk_busy
        .write_all(b"{\"type\":\"request\",\"seq\":1,\"params\":{\"talk\":{\"mode\":\"aec\"}}}\n")
        .unwrap();
    let mut r_busy = BufReader::new(&mut talk_busy);
    let (_, busy_body) = read_one_part(&mut r_busy);
    let busy_json: Value = serde_json::from_slice(&busy_body).unwrap();
    assert_eq!(busy_json["params"]["error_code"], -52412);
    drop(r_busy);
    drop(talk_busy);

    fake.set_preview_audio_active(false);
    let (mut talk_ok, _, _, _) =
        open_digest_stream(&fake, "/stream", "cloud@example.com", "MEDIA_SECRET_HEX");
    talk_ok
        .write_all(b"{\"type\":\"request\",\"seq\":1,\"params\":{\"talk\":{\"mode\":\"aec\"}}}\n")
        .unwrap();
    let mut r_talk = BufReader::new(&mut talk_ok);
    let (_, talk_ack_body) = read_one_part(&mut r_talk);
    let talk_ack: Value = serde_json::from_slice(&talk_ack_body).unwrap();
    let sid = talk_ack["params"]["session_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(fake.is_talk_active());

    let upload_frame = generate_mpeg_ts(VideoCodecFixture::None, AudioCodecFixture::Pcma8k);
    let upload_part = format!(
        "--client-stream-boundary--\r\nContent-Type: audio/mp2t\r\nContent-Length: {}\r\nX-Session-Id: {sid}\r\n\r\n",
        upload_frame.len()
    );
    let talk_stream = r_talk.into_inner();
    talk_stream.write_all(upload_part.as_bytes()).unwrap();
    talk_stream.write_all(&upload_frame).unwrap();
    talk_stream.write_all(b"\r\n").unwrap();
    talk_stream.flush().unwrap();
    talk_stream.shutdown(Shutdown::Write).unwrap();
    let _ = talk_stream.read(&mut [0_u8; 8]);
    std::thread::sleep(Duration::from_millis(20));

    let uploads = fake.talk_uploads();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].cleanly_closed);
    assert_eq!(uploads[0].frames[0], upload_frame);
    assert!(!fake.is_talk_active());

    // sdvod expired user_id refresh & window ACK.
    fake.trigger_expired_vod_user_id(1);
    let (mut vod_tcp, _, _, _) = open_digest_stream(
        &fake,
        "/stream?deviceId=root",
        "cloud@example.com",
        "MEDIA_SECRET_HEX",
    );
    vod_tcp
        .write_all(b"{\"type\":\"request\",\"seq\":1,\"params\":{\"playback\":{\"user_id\":\"old-uid\"}}}\n")
        .unwrap();
    let mut r_vod = BufReader::new(&mut vod_tcp);
    let (_, vod_err_body) = read_one_part(&mut r_vod);
    let vod_err: Value = serde_json::from_slice(&vod_err_body).unwrap();
    assert_eq!(vod_err["params"]["error_code"], -71103);
    let new_uid = vod_err["params"]["new_user_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let retry_req = json!({"type":"request","seq":2,"params":{"playback":{"user_id":new_uid}}});
    let vod_stream = r_vod.into_inner();
    vod_stream
        .write_all(
            format!(
                "{retry_req}\n{{\"type\":\"notification\",\"params\":{{\"window_size\":65536}}}}\n"
            )
            .as_bytes(),
        )
        .unwrap();
    let mut r_vod2 = BufReader::new(&mut *vod_stream);
    let (_, vod_ok) = read_one_part(&mut r_vod2);
    assert_eq!(
        serde_json::from_slice::<Value>(&vod_ok).unwrap()["params"]["error_code"],
        0
    );
    let (_, vod_ts) = read_one_part(&mut r_vod2);
    assert_eq!(vod_ts[0], 0x47);
}

#[test]
fn ts_fixtures_and_doorbell_udp_ring_emitter() {
    for video in [
        VideoCodecFixture::H264,
        VideoCodecFixture::H264MissingInitialSpsPps,
        VideoCodecFixture::H265,
    ] {
        for audio in [
            AudioCodecFixture::None,
            AudioCodecFixture::Pcma8k,
            AudioCodecFixture::Pcmu16k,
            AudioCodecFixture::Opus,
            AudioCodecFixture::DigitalSilencePcma8k,
        ] {
            let ts = generate_mpeg_ts(video, audio);
            assert!(!ts.is_empty());
            assert_eq!(ts.len() % TS_PACKET_SIZE, 0);
            assert!(
                ts.as_chunks::<TS_PACKET_SIZE>()
                    .0
                    .iter()
                    .all(|pkt| pkt[0] == 0x47)
            );
        }
    }

    let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
    rx.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let src = emit_doorbell_ring(rx.local_addr().unwrap(), b"RING").unwrap();
    let mut buf = [0_u8; 32];
    let (n, peer) = rx.recv_from(&mut buf).unwrap();
    assert_eq!(peer, src);
    assert_eq!(&buf[..n], b"RING");
}
