//! Integration tests for Tapo control builders, TLS pinning, and serialized `ControlClient`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use rcgen::generate_simple_self_signed;
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use tapo::blocking::{ControlClient, ControlTransport, RequestIdempotency};
use tapo::control::{
    cruise_stop, goto_preset, motor_move_step, motor_stop, set_alarm_enabled,
    set_microphone_volume, set_motion_detection, set_night_vision_mode, set_privacy_mode,
    set_speaker_volume, set_white_lamp,
};
use tapo::credentials::{CameraCredentials, KlapCredentials};
use tapo::crypto::{
    HashAlgorithm, KlapCipherSession, compute_digest_passwd, derive_legacy_session_keys,
    encrypt_secure_passthrough, klap_v2_auth_hash, klap_v2_handshake1_server_hash,
    legacy_sha256_password_hash,
};
use tapo::error::ErrorKind;
use tapo::model::{AlarmConfig, MotionConfig, NightVisionMode, WhiteLampConfig};
use tapo::tls::{TlsPolicy, leaf_cert_sha256};

fn make_tls_server_config() -> (Arc<ServerConfig>, [u8; 32]) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cert = generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).unwrap();
    let der = cert.cert.der().clone();
    let pin = leaf_cert_sha256(der.as_ref());
    let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let cfg = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![der], key.into())
        .unwrap();
    (Arc::new(cfg), pin)
}

fn read_http_request(
    stream: &mut impl Read,
) -> (String, std::collections::BTreeMap<String, String>, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 1024];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).unwrap();
        assert!(n > 0, "unexpected EOF reading HTTP request");
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let head = std::str::from_utf8(&buf[..header_end]).unwrap().to_owned();
    let mut lines = head.split("\r\n");
    let req_line = lines.next().unwrap().to_owned();
    let mut headers = std::collections::BTreeMap::new();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key == "content-length" {
                content_len = val.parse().unwrap();
            }
            headers.insert(key, val);
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let n = stream.read(&mut tmp).unwrap();
        assert!(n > 0);
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    (req_line, headers, body)
}

fn write_http_response(stream: &mut impl Write, status: u16, extra: &[(&str, &str)], body: &[u8]) {
    let mut head = format!(
        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    stream.flush().unwrap();
}

#[test]
fn control_builders_preserve_unknown_fields_and_validate_bounds() {
    assert_eq!(
        motor_move_step(360).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        motor_move_step(90).unwrap()["motor"]["movestep"]["direction"],
        "90"
    );
    assert_eq!(motor_stop()["motor"]["stop"], "null");
    assert_eq!(cruise_stop().method, "cruiseStop");
    assert_eq!(goto_preset("").unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(goto_preset("1").unwrap().method, "motorMoveToPreset");

    let motion_json = json!({
        "motion_detection": {
            "motion_det": {
                "enabled": "on",
                "digital_sensitivity": "65",
                "custom_vendor_flag": "keep_me"
            }
        }
    });
    let motion = MotionConfig::from_json(&motion_json, None).unwrap();
    let updated = set_motion_detection(&motion, false, Some(1));
    let chn_obj = &updated.params.unwrap()["motion_detection"]["motion_det_chn"]["1"];
    assert_eq!(chn_obj["enabled"], "off");
    assert_eq!(chn_obj["digital_sensitivity"], "65");
    assert_eq!(chn_obj["custom_vendor_flag"], "keep_me");

    assert_eq!(set_privacy_mode(true).method, "setLensMaskConfig");

    let lamp_json = json!({
        "image": {
            "switch": {
                "force_wtl_state": "off",
                "wtl_intensity_level": "40",
                "extra": 12
            }
        }
    });
    let lamp = WhiteLampConfig::from_json(&lamp_json, None).unwrap();
    let lamp_set = set_white_lamp(&lamp, true, Some(80), None).unwrap();
    assert_eq!(
        lamp_set.params.as_ref().unwrap()["image"]["switch"]["extra"],
        12
    );
    assert_eq!(
        set_white_lamp(&lamp, true, Some(101), None)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );

    assert_eq!(
        set_night_vision_mode(NightVisionMode::FullColor, None)
            .params
            .unwrap()["image"]["switch"]["night_vision_mode"],
        "wtl"
    );

    let alarm = AlarmConfig::from_json(&json!({
        "msg_alarm": { "chn1_msg_alarm_info": { "enabled": "on", "alarm_mode": ["sound", "light"], "alarm_type": "0" } }
    }))
    .unwrap();
    let alarm_req = set_alarm_enabled(&alarm, false, true).unwrap();
    assert_eq!(
        alarm_req["params"]["msg_alarm"]["alarm_mode"],
        json!(["sound", "light"])
    );

    assert_eq!(
        set_speaker_volume(101).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        set_microphone_volume(101).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert!(set_speaker_volume(80).is_ok());

    let ai_json = json!({
        "people_detection": { "detection": { "enabled": "on", "sensitivity": "50", "preserve_me": "yes" } }
    });
    let ai_cfg = tapo::control::AiDetectorKind::People
        .parse_response(&ai_json, None)
        .unwrap();
    let ai_req = tapo::control::set_ai_detector(
        tapo::control::AiDetectorKind::People,
        &ai_cfg,
        false,
        Some("80"),
        None,
    )
    .unwrap();
    assert_eq!(
        ai_req.params.as_ref().unwrap()["people_detection"]["detection"]["enabled"],
        "off"
    );
    assert_eq!(
        ai_req.params.as_ref().unwrap()["people_detection"]["detection"]["sensitivity"],
        "80"
    );
    assert_eq!(
        ai_req.params.as_ref().unwrap()["people_detection"]["detection"]["preserve_me"],
        "yes"
    );
    assert_eq!(
        tapo::control::set_ai_detector(
            tapo::control::AiDetectorKind::People,
            &ai_cfg,
            true,
            Some(" "),
            None,
        )
        .unwrap_err()
        .kind(),
        ErrorKind::InvalidInput
    );
}

#[test]
fn tls_pinning_strict_and_insecure_policies_enforced() {
    let (server_cfg, pin) = make_tls_server_config();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        for _ in 0..3 {
            let (tcp, _) = listener.accept().unwrap();
            let cfg = Arc::clone(&server_cfg);
            thread::spawn(move || {
                let conn = ServerConnection::new(cfg).unwrap();
                let mut tls = StreamOwned::new(conn, tcp);
                let mut tmp = [0u8; 64];
                let _ = tls.read(&mut tmp);
            });
        }
    });

    let creds = CameraCredentials::new("admin", "pw").unwrap();
    let origin = format!("https://{addr}");

    // Strict rejects self-signed cert.
    let strict_client =
        ControlClient::builder(&origin, ControlTransport::LegacyHttps(creds.clone()))
            .tls_policy(TlsPolicy::Strict)
            .build()
            .unwrap();
    let err = strict_client
        .execute_json(
            json!({"method": "getDeviceInfo"}),
            RequestIdempotency::IdempotentRead,
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TlsMismatch);
    strict_client.close();

    // Wrong pin fails closed with TlsMismatch.
    let bad_pin = [0xFFu8; 32];
    let bad_pin_client =
        ControlClient::builder(&origin, ControlTransport::LegacyHttps(creds.clone()))
            .tls_policy(TlsPolicy::PinnedSha256(bad_pin))
            .build()
            .unwrap();
    let err = bad_pin_client
        .execute_json(
            json!({"method": "getDeviceInfo"}),
            RequestIdempotency::IdempotentRead,
        )
        .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::TlsMismatch);
    bad_pin_client.close();

    // Matching pin passes TLS handshake (fails on EOF after server drops, NOT TlsMismatch).
    let good_pin_client = ControlClient::builder(&origin, ControlTransport::LegacyHttps(creds))
        .tls_policy(TlsPolicy::PinnedSha256(pin))
        .build()
        .unwrap();
    let err = good_pin_client
        .execute_json(
            json!({"method": "getDeviceInfo"}),
            RequestIdempotency::IdempotentRead,
        )
        .unwrap_err();
    assert_ne!(err.kind(), ErrorKind::TlsMismatch);
    good_pin_client.close();

    let _ = server.join();
}

#[test]
fn serialized_client_enforces_monotonic_seq_idempotency_and_suspension() {
    let (server_cfg, pin) = make_tls_server_config();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let observed_seqs = Arc::new(Mutex::new(Vec::<u64>::new()));
    let seqs_clone = Arc::clone(&observed_seqs);
    let expire_next = Arc::new(AtomicBool::new(false));
    let expire_clone = Arc::clone(&expire_next);
    let suspend_next = Arc::new(AtomicBool::new(false));
    let suspend_clone = Arc::clone(&suspend_next);
    let login_count = Arc::new(AtomicUsize::new(0));
    let login_count_clone = Arc::clone(&login_count);

    let handle = thread::spawn(move || {
        let mut active_keys: Option<(tapo::crypto::LegacySessionKeys, u64)> = None;
        let pw = "Pass123!";
        let dev_nonce = "DEVNONCE01";
        let mut last_cnonce = String::new();

        loop {
            let Ok((tcp, _)) = listener.accept() else {
                break;
            };
            let conn = ServerConnection::new(Arc::clone(&server_cfg)).unwrap();
            let mut tls = StreamOwned::new(conn, tcp);
            let (_line, headers, body) = read_http_request(&mut tls);
            if body.is_empty() {
                break;
            }
            let val: Value = serde_json::from_slice(&body).unwrap();
            if val["method"] == "login" {
                if suspend_clone.load(Ordering::SeqCst) {
                    let body = serde_json::to_vec(&json!({
                        "error_code": -40404,
                        "result": {"data": {"time": 5, "max_time": 5, "sec_left": 30}}
                    }))
                    .unwrap();
                    write_http_response(&mut tls, 200, &[], &body);
                    continue;
                }
                if let Some(digest) = val["params"]["digest_passwd"].as_str() {
                    let expected =
                        compute_digest_passwd(&last_cnonce, dev_nonce, pw, HashAlgorithm::Sha256);
                    assert_eq!(digest, expected.as_str());
                    let keys = derive_legacy_session_keys(
                        &last_cnonce,
                        dev_nonce,
                        pw,
                        HashAlgorithm::Sha256,
                    )
                    .unwrap();
                    let start_seq =
                        100u64 + (login_count_clone.fetch_add(1, Ordering::SeqCst) as u64) * 100;
                    active_keys = Some((keys, start_seq));
                    let resp = serde_json::to_vec(&json!({
                        "error_code": 0,
                        "result": {"stok": "stok-ok", "start_seq": start_seq, "user_group": "root"}
                    }))
                    .unwrap();
                    write_http_response(&mut tls, 200, &[], &resp);
                } else {
                    last_cnonce = val["params"]["cnonce"].as_str().unwrap().to_owned();
                    let pw_hash = legacy_sha256_password_hash(pw);
                    let prefix: String = Sha256::digest(
                        format!("{last_cnonce}{}{dev_nonce}", pw_hash.as_str()).as_bytes(),
                    )
                    .iter()
                    .map(|b| format!("{b:02X}"))
                    .collect();
                    let resp = serde_json::to_vec(&json!({
                        "error_code": -40413,
                        "result": {
                            "data": {
                                "encrypt_type": ["3"],
                                "nonce": dev_nonce,
                                "device_confirm": format!("{prefix}{dev_nonce}{last_cnonce}")
                            }
                        }
                    }))
                    .unwrap();
                    write_http_response(&mut tls, 200, &[], &resp);
                }
            } else if val["method"] == "securePassthrough" {
                if expire_clone.swap(false, Ordering::SeqCst) {
                    let resp = serde_json::to_vec(&json!({"error_code": -40401})).unwrap();
                    write_http_response(&mut tls, 200, &[], &resp);
                    continue;
                }
                let seq: u64 = headers["seq"].parse().unwrap();
                let (keys, expected_seq) = active_keys.as_mut().unwrap();
                assert_eq!(seq, *expected_seq, "non-monotonic seq on wire");
                *expected_seq += 1;
                seqs_clone.lock().unwrap().push(seq);

                let inner_resp = serde_json::to_vec(&json!({
                    "error_code": 0,
                    "result": {
                        "responses": [{
                            "method": "getDeviceInfo",
                            "error_code": 0,
                            "result": {"device_info": {"basic_info": {"device_model": "C200"}}}
                        }]
                    }
                }))
                .unwrap();
                let ct = encrypt_secure_passthrough(keys, &inner_resp).unwrap();
                let resp = serde_json::to_vec(&json!({
                    "error_code": 0,
                    "result": {"response": BASE64.encode(ct)}
                }))
                .unwrap();
                write_http_response(&mut tls, 200, &[], &resp);
            }
        }
    });

    let creds = CameraCredentials::new("admin", "Pass123!").unwrap();
    let client = Arc::new(
        ControlClient::builder(
            format!("https://{addr}"),
            ControlTransport::LegacyHttps(creds),
        )
        .tls_policy(TlsPolicy::PinnedSha256(pin))
        .build()
        .unwrap(),
    );

    // Concurrent callers get serialized with strictly monotonic seqs.
    let mut joins = Vec::new();
    for _ in 0..4 {
        let c = Arc::clone(&client);
        joins.push(thread::spawn(move || c.device_info(false).unwrap()));
    }
    for j in joins {
        assert_eq!(j.join().unwrap().model.as_deref(), Some("C200"));
    }
    assert_eq!(*observed_seqs.lock().unwrap(), vec![100, 101, 102, 103]);

    // Idempotent read retries once after -40401 session expiry.
    expire_next.store(true, Ordering::SeqCst);
    assert_eq!(
        client.device_info(false).unwrap().model.as_deref(),
        Some("C200")
    );

    // Non-idempotent write does NOT replay after -40401 session expiry.
    expire_next.store(true, Ordering::SeqCst);
    let write_err = client.motor_move_step(90).unwrap_err();
    assert_eq!(write_err.kind(), ErrorKind::SessionExpired);

    // Suspension sets deadline and subsequent call fails immediately without hitting network.
    suspend_next.store(true, Ordering::SeqCst);
    let susp1 = client.device_info(false).unwrap_err();
    assert_eq!(
        susp1.kind(),
        ErrorKind::Suspended {
            retry_after_secs: 30
        }
    );
    let logins_before = login_count.load(Ordering::SeqCst);
    let susp2 = client.device_info(false).unwrap_err();
    assert!(susp2.is_suspended());
    assert_eq!(login_count.load(Ordering::SeqCst), logins_before);

    drop(client);
    let _ = TcpStream::connect(addr);
    let _ = handle.join();
}

#[test]
fn klap_auto_falls_back_from_v1_to_v2_over_http() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let creds = KlapCredentials::new("user@example.com", "KlapPw!").unwrap();
    let auth_v2 = klap_v2_auth_hash(creds.email(), creds.password());

    let server = thread::spawn(move || {
        let mut v1_rejected = false;
        let mut session_cipher: Option<KlapCipherSession> = None;
        for _ in 0..4 {
            let (mut tcp, _) = listener.accept().unwrap();
            let (req_line, _headers, body) = read_http_request(&mut tcp);
            if req_line.starts_with("POST /app/handshake1") {
                if !v1_rejected {
                    v1_rejected = true;
                    write_http_response(&mut tcp, 400, &[], b"bad v1");
                    continue;
                }
                let local_seed: [u8; 16] = body.try_into().unwrap();
                let remote_seed = [0x44u8; 16];
                let hash =
                    klap_v2_handshake1_server_hash(&local_seed, &remote_seed, auth_v2.as_slice());
                let mut reply = Vec::with_capacity(48);
                reply.extend_from_slice(&remote_seed);
                reply.extend_from_slice(&hash);
                session_cipher = Some(KlapCipherSession::derive(
                    &local_seed,
                    &remote_seed,
                    auth_v2.as_slice(),
                ));
                write_http_response(
                    &mut tcp,
                    200,
                    &[("Set-Cookie", "TP_SESSIONID=klap123; Path=/")],
                    &reply,
                );
            } else if req_line.starts_with("POST /app/handshake2") {
                write_http_response(&mut tcp, 200, &[], &[]);
            } else if req_line.starts_with("POST /app/request") {
                let cipher = session_cipher.as_mut().unwrap();
                let seq = cipher.current_seq() + 1;
                let (enc_seq, resp_frame) = cipher
                    .encrypt_next(br#"{"error_code":0,"result":{"model":"H100"}}"#)
                    .unwrap();
                assert_eq!(enc_seq, seq);
                write_http_response(&mut tcp, 200, &[], &resp_frame);
            }
        }
    });

    let client =
        ControlClient::builder(format!("http://{addr}"), ControlTransport::KlapAuto(creds))
            .build()
            .unwrap();
    let info = client.device_info(true).unwrap();
    assert_eq!(info.model.as_deref(), Some("H100"));
    client.close();
    let _ = server.join();
}

fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + body.len());
    out.push(tag);
    if body.len() < 0x80 {
        out.push(u8::try_from(body.len()).unwrap());
    } else if body.len() <= usize::from(u8::MAX) {
        out.extend_from_slice(&[0x81, u8::try_from(body.len()).unwrap()]);
    } else {
        let len_u16 = u16::try_from(body.len()).unwrap();
        out.push(0x82);
        out.extend_from_slice(&len_u16.to_be_bytes());
    }
    out.extend_from_slice(body);
    out
}

fn make_tls12_x509_v1_server_config() -> (Arc<ServerConfig>, [u8; 32]) {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
    let key_pair =
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref()).unwrap();

    // ecdsa-with-SHA256 (1.2.840.10045.4.3.2)
    let sig_alg = [
        0x30_u8, 0x0a, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02,
    ];
    // CN=C225
    let name = [
        0x30_u8, 0x0f, 0x31, 0x0d, 0x30, 0x0b, 0x06, 0x03, 0x55, 0x04, 0x03, 0x0c, 0x04, b'C',
        b'2', b'2', b'5',
    ];
    let validity = [
        0x30_u8, 0x1e, 0x17, 0x0d, b'2', b'4', b'0', b'1', b'0', b'1', b'0', b'0', b'0', b'0',
        b'0', b'0', b'Z', 0x17, 0x0d, b'3', b'5', b'0', b'1', b'0', b'1', b'0', b'0', b'0', b'0',
        b'0', b'0', b'Z',
    ];
    // ecPublicKey + prime256v1
    let spki_alg = [
        0x30_u8, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
        0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07,
    ];
    let mut spki_bits = Vec::with_capacity(1 + key_pair.public_key().as_ref().len());
    spki_bits.push(0x00);
    spki_bits.extend_from_slice(key_pair.public_key().as_ref());
    let mut spki_body = spki_alg.to_vec();
    spki_body.extend_from_slice(&der_tlv(0x03, &spki_bits));
    let spki = der_tlv(0x30, &spki_body);

    // X.509 v1 TBSCertificate omits `[0] EXPLICIT version`.
    let mut tbs_body = vec![0x02, 0x01, 0x01];
    tbs_body.extend_from_slice(&sig_alg);
    tbs_body.extend_from_slice(&name);
    tbs_body.extend_from_slice(&validity);
    tbs_body.extend_from_slice(&name);
    tbs_body.extend_from_slice(&spki);
    let tbs = der_tlv(0x30, &tbs_body);

    let sig = key_pair.sign(&rng, &tbs).unwrap();
    let mut sig_bits = Vec::with_capacity(1 + sig.as_ref().len());
    sig_bits.push(0x00);
    sig_bits.extend_from_slice(sig.as_ref());
    let mut cert_body = tbs;
    cert_body.extend_from_slice(&sig_alg);
    cert_body.extend_from_slice(&der_tlv(0x03, &sig_bits));
    let cert_der = CertificateDer::from(der_tlv(0x30, &cert_body));
    let pin = leaf_cert_sha256(cert_der.as_ref());

    let signing_key = rustls::crypto::aws_lc_rs::default_provider()
        .key_provider
        .load_private_key(PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec()).into())
        .unwrap();
    let certified_key = CertifiedKey::new(vec![cert_der], signing_key);
    let cfg = ServerConfig::builder_with_protocol_versions(&[&rustls::version::TLS12])
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(certified_key)));
    (Arc::new(cfg), pin)
}

#[test]
fn tls12_x509_v1_cert_supported_by_pin_and_insecure_local() {
    let (server_cfg, pin) = make_tls12_x509_v1_server_config();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        for _ in 0..6 {
            let (tcp, _) = listener.accept().unwrap();
            let cfg = Arc::clone(&server_cfg);
            thread::spawn(move || {
                let conn = ServerConnection::new(cfg).unwrap();
                let mut tls = StreamOwned::new(conn, tcp);
                let mut tmp = [0u8; 64];
                let _ = tls.read(&mut tmp);
            });
        }
    });

    let creds = CameraCredentials::new("admin", "pw").unwrap();
    let origin = format!("https://{addr}");

    for policy in [TlsPolicy::PinnedSha256(pin), TlsPolicy::InsecureLocal] {
        let client = ControlClient::builder(&origin, ControlTransport::LegacyHttps(creds.clone()))
            .tls_policy(policy)
            .build()
            .unwrap();
        let err = client
            .execute_json(
                json!({"method": "getDeviceInfo"}),
                RequestIdempotency::IdempotentRead,
            )
            .unwrap_err();
        assert_ne!(
            err.kind(),
            ErrorKind::TlsMismatch,
            "X.509 v1 over TLS 1.2 must pass handshake verification for {policy:?}"
        );
        client.close();
    }

    for policy in [TlsPolicy::Strict, TlsPolicy::PinnedSha256([0x11u8; 32])] {
        let client = ControlClient::builder(&origin, ControlTransport::LegacyHttps(creds.clone()))
            .tls_policy(policy)
            .build()
            .unwrap();
        let err = client
            .execute_json(
                json!({"method": "getDeviceInfo"}),
                RequestIdempotency::IdempotentRead,
            )
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::TlsMismatch);
        client.close();
    }

    let _ = server.join();
}
