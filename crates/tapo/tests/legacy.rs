//! Integration tests for Tapo legacy HTTPS login, `securePassthrough`, `multipleRequest`, and `controlChild`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::json;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use tapo::credentials::CameraCredentials;
use tapo::crypto::{
    HashAlgorithm, compute_digest_passwd, compute_tapo_tag, decrypt_secure_passthrough,
    derive_legacy_session_keys, encrypt_secure_passthrough, legacy_old_password_hash,
    legacy_sha256_password_hash, validate_device_confirm,
};
use tapo::error::ErrorKind;
use tapo::legacy::{
    BatchSubRequest, build_multiple_request, build_old_hashed_login, build_secure_login_step1,
    match_multiple_responses, parse_bounded_json, parse_login_step1, parse_login_step2,
    split_audio_config_batch, supports_secure_login_probe, unwrap_control_child,
    wrap_control_child,
};

fn upper_sha256(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    digest.iter().map(|b| format!("{b:02X}")).collect()
}

#[test]
fn old_hashed_login_and_direct_stok() {
    let creds = CameraCredentials::new("admin", "TestPass123").unwrap();
    let req = build_old_hashed_login(&creds);
    assert_eq!(req["method"], "login");
    assert_eq!(req["params"]["hashed"], true);
    assert_eq!(
        req["params"]["password"].as_str().unwrap(),
        legacy_old_password_hash("TestPass123").as_str()
    );

    let reply = br#"{"error_code":0,"result":{"stok":"old-stok-value"}}"#;
    match parse_login_step1(reply, "AABBCCDD", &creds).unwrap() {
        tapo::legacy::LoginStep1Outcome::Authenticated { stok } => {
            assert_eq!(stok.as_str(), "old-stok-value");
        }
        _ => panic!("expected direct authentication"),
    }
}

#[test]
fn secure_login_md5_and_sha256_device_confirm_and_passthrough() {
    let creds = CameraCredentials::new("admin", "CameraSecret!").unwrap();
    let cnonce = "1122334455667788";
    let device_nonce = "AABBCCDDEEFF0011";

    for algo in [HashAlgorithm::Md5, HashAlgorithm::Sha256] {
        let pw_hash = match algo {
            HashAlgorithm::Md5 => legacy_old_password_hash(creds.password()),
            HashAlgorithm::Sha256 => legacy_sha256_password_hash(creds.password()),
        };
        let confirm_prefix =
            upper_sha256(format!("{cnonce}{}{device_nonce}", pw_hash.as_str()).as_bytes());
        let device_confirm = format!("{confirm_prefix}{device_nonce}{cnonce}");

        let detected =
            validate_device_confirm(cnonce, device_nonce, &device_confirm, creds.password())
                .unwrap();
        assert_eq!(detected, algo);

        let step1_body = serde_json::to_vec(&json!({
            "error_code": 0,
            "result": {
                "data": {
                    "nonce": device_nonce,
                    "device_confirm": device_confirm,
                }
            }
        }))
        .unwrap();
        let outcome = parse_login_step1(&step1_body, cnonce, &creds).unwrap();
        let tapo::legacy::LoginStep1Outcome::NeedDigestPasswd {
            request,
            device_nonce: parsed_nonce,
            algorithm,
        } = outcome
        else {
            panic!("expected NeedDigestPasswd");
        };
        assert_eq!(parsed_nonce, device_nonce);
        assert_eq!(algorithm, algo);
        assert_eq!(
            request["params"]["digest_passwd"].as_str().unwrap(),
            compute_digest_passwd(cnonce, device_nonce, creds.password(), algo).as_str()
        );

        let step2_body = serde_json::to_vec(&json!({
            "error_code": 0,
            "result": {
                "stok": "secure-stok-99",
                "start_seq": 42,
                "user_group": "root"
            }
        }))
        .unwrap();
        let mut session = parse_login_step2(
            &step2_body,
            Zeroizing::new(cnonce.to_owned()),
            device_nonce,
            &creds,
            algo,
        )
        .unwrap();
        assert!(session.is_secure());
        assert_eq!(session.current_seq(), Some(42));

        let inner = json!({"method": "getDeviceInfo"});
        let prepared = session.prepare_request(&inner, &creds).unwrap();
        assert_eq!(prepared.seq_header(), Some(42));
        assert_eq!(session.current_seq(), Some(43));

        let wire_str = std::str::from_utf8(prepared.body()).unwrap();
        let expected_tag = compute_tapo_tag(cnonce, creds.password(), algo, wire_str, 42);
        assert_eq!(prepared.tapo_tag(), Some(expected_tag.as_str()));

        let wire_val: serde_json::Value = serde_json::from_str(wire_str).unwrap();
        let encrypted_b64 = wire_val["params"]["request"].as_str().unwrap();
        let keys =
            derive_legacy_session_keys(cnonce, device_nonce, creds.password(), algo).unwrap();
        let decrypted =
            decrypt_secure_passthrough(&keys, &BASE64.decode(encrypted_b64).unwrap()).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&decrypted).unwrap(),
            inner
        );

        let inner_resp = br#"{"error_code":0,"result":{"device_info":{}}}"#;
        let enc_resp = BASE64.encode(encrypt_secure_passthrough(&keys, inner_resp).unwrap());
        let resp_envelope = serde_json::to_vec(&json!({
            "error_code": 0,
            "result": { "response": enc_resp }
        }))
        .unwrap();
        let decoded = session.decode_response(&resp_envelope).unwrap();
        assert_eq!(decoded["error_code"], 0);
    }
}

#[test]
fn rejects_wrong_device_confirm_non_root_group_suspension_and_corrupt_padding() {
    let creds = CameraCredentials::new("admin", "Secret1").unwrap();
    let probe = br#"{"error_code":-40413,"result":{"data":{"encrypt_type":["3"]}}}"#;
    assert!(supports_secure_login_probe(probe).unwrap());
    assert_eq!(
        build_secure_login_step1("admin", "ABCD")["params"]["encrypt_type"],
        "3"
    );

    let bad = validate_device_confirm("1122", "3344", "WRONG", creds.password()).unwrap_err();
    assert_eq!(bad.kind(), ErrorKind::InvalidCameraAccount);

    let suspended_body =
        br#"{"error_code":-40404,"result":{"data":{"time":5,"max_time":5,"sec_left":120}}}"#;
    let err = parse_login_step1(suspended_body, "1122", &creds).unwrap_err();
    assert_eq!(
        err.kind(),
        ErrorKind::Suspended {
            retry_after_secs: 120
        }
    );

    let non_root = br#"{"error_code":0,"result":{"stok":"s","start_seq":1,"user_group":"guest"}}"#;
    let err = parse_login_step2(
        non_root,
        Zeroizing::new("1122".to_owned()),
        "3344",
        &creds,
        HashAlgorithm::Sha256,
    )
    .unwrap_err();
    assert_eq!(err.kind(), ErrorKind::InvalidCameraAccount);

    let keys =
        derive_legacy_session_keys("1122", "3344", creds.password(), HashAlgorithm::Md5).unwrap();
    assert_eq!(
        decrypt_secure_passthrough(&keys, &[]).unwrap_err().kind(),
        ErrorKind::MalformedResponse
    );
    assert_eq!(
        decrypt_secure_passthrough(&keys, &[1, 2, 3])
            .unwrap_err()
            .kind(),
        ErrorKind::MalformedResponse
    );
    let mut ct = encrypt_secure_passthrough(&keys, b"hello").unwrap();
    ct[0] ^= 0xFF;
    ct[15] ^= 0xFF;
    assert_eq!(
        decrypt_secure_passthrough(&keys, &ct).unwrap_err().kind(),
        ErrorKind::MalformedResponse
    );
}

#[test]
fn multiple_request_matching_handles_reordered_missing_duplicated_and_split_audio() {
    let items = vec![
        BatchSubRequest::new("getDeviceInfo", None),
        BatchSubRequest::new("getAudioConfig", None),
        BatchSubRequest::new("getPresetConfig", None),
    ];
    let batch = build_multiple_request(&items).unwrap();
    assert_eq!(batch["method"], "multipleRequest");

    let (rest, audio) = split_audio_config_batch(&items);
    assert_eq!(rest.len(), 2);
    assert_eq!(audio.unwrap().method, "getAudioConfig");

    let reordered_resp = json!({
        "error_code": 0,
        "result": {
            "responses": [
                {"method": "getPresetConfig", "error_code": -40106},
                {"method": "getDeviceInfo", "error_code": 0, "result": {"ok": 1}},
                {"method": "getDeviceInfo", "error_code": 0, "result": {"ok": 2}}
            ]
        }
    });
    let matched = match_multiple_responses(
        &["getDeviceInfo", "getAudioConfig", "getPresetConfig"],
        &reordered_resp,
    )
    .unwrap();
    assert_eq!(
        matched[0].as_ref().unwrap().result.as_ref().unwrap()["ok"],
        1
    );
    assert!(matched[1].is_none());
    assert_eq!(matched[2].as_ref().unwrap().error_code, -40106);
}

#[test]
fn control_child_preserves_per_method_errors_and_bounds_json_depth() {
    let wrapped = wrap_control_child("child-42", json!({"method": "getDeviceInfo"})).unwrap();
    assert_eq!(wrapped["params"]["childControl"]["device_id"], "child-42");

    let child_err_resp = json!({
        "error_code": 0,
        "result": {
            "responses": [{
                "method": "controlChild",
                "error_code": 0,
                "result": {
                    "response_data": {
                        "method": "getPresetConfig",
                        "error_code": -64302
                    }
                }
            }]
        }
    });
    let unwrapped = unwrap_control_child(&child_err_resp).unwrap();
    assert_eq!(unwrapped["error_code"], -64302);

    let child_direct_err = json!({
        "error_code": 0,
        "result": {
            "responses": [{
                "method": "controlChild",
                "error_code": -64324
            }]
        }
    });
    assert_eq!(
        unwrap_control_child(&child_direct_err).unwrap_err().kind(),
        ErrorKind::PrivacyModeActive
    );

    let mut deep = String::new();
    for _ in 0..40 {
        deep.push('[');
    }
    deep.push('1');
    for _ in 0..40 {
        deep.push(']');
    }
    assert_eq!(
        parse_bounded_json(deep.as_bytes()).unwrap_err().kind(),
        ErrorKind::LimitExceeded
    );
}
