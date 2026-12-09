//! Integration tests for KLAP v1 and v2 handshakes, fallback, and encrypted framing.

use serde_json::json;
use sha2::{Digest, Sha256};

use tapo::credentials::KlapCredentials;
use tapo::crypto::{
    KlapCipherSession, klap_v1_auth_hash, klap_v1_handshake1_server_hash,
    klap_v1_handshake2_client_hash, klap_v2_auth_hash, klap_v2_handshake1_server_hash,
    klap_v2_handshake2_client_hash,
};
use tapo::error::{Error, ErrorKind};
use tapo::klap::{
    KlapVersion, extract_tp_session_cookie, finish_handshake1, finish_handshake2,
    should_fallback_v1_to_v2, start_handshake1,
};

#[test]
fn klap_v1_and_v2_handshake_round_trip() {
    let creds = KlapCredentials::new("user@example.com", "KlapSecret!").unwrap();
    let local_seed = [0x11u8; 16];
    let remote_seed = [0x22u8; 16];

    for version in [KlapVersion::V1, KlapVersion::V2] {
        let (hs1_req, pending1) = start_handshake1(version, local_seed, &creds);
        assert_eq!(hs1_req, local_seed);

        let (server_hash, expected_hs2): ([u8; 32], [u8; 32]) = match version {
            KlapVersion::V1 => {
                let auth = klap_v1_auth_hash(creds.email(), creds.password());
                (
                    klap_v1_handshake1_server_hash(&local_seed, auth.as_slice()),
                    klap_v1_handshake2_client_hash(&remote_seed, auth.as_slice()),
                )
            }
            KlapVersion::V2 => {
                let auth = klap_v2_auth_hash(creds.email(), creds.password());
                (
                    klap_v2_handshake1_server_hash(&local_seed, &remote_seed, auth.as_slice()),
                    klap_v2_handshake2_client_hash(&local_seed, &remote_seed, auth.as_slice()),
                )
            }
        };
        let mut hs1_resp = Vec::with_capacity(48);
        hs1_resp.extend_from_slice(&remote_seed);
        hs1_resp.extend_from_slice(&server_hash);

        let (hs2_req, pending2) =
            finish_handshake1(pending1, &hs1_resp, Some("cookie123".to_owned())).unwrap();
        assert_eq!(hs2_req, expected_hs2);

        let mut session = finish_handshake2(pending2, 200).unwrap();
        assert_eq!(session.session_cookie(), Some("cookie123"));

        let server_cipher = match version {
            KlapVersion::V1 => KlapCipherSession::derive(
                &local_seed,
                &remote_seed,
                klap_v1_auth_hash(creds.email(), creds.password()).as_slice(),
            ),
            KlapVersion::V2 => KlapCipherSession::derive(
                &local_seed,
                &remote_seed,
                klap_v2_auth_hash(creds.email(), creds.password()).as_slice(),
            ),
        };

        let req = json!({"method": "get_device_info"});
        let (seq, req_frame) = session.prepare_request(&req).unwrap();
        let server_plain = server_cipher.decrypt_for_seq(seq, &req_frame).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&server_plain).unwrap(),
            req
        );

        // Simulated response uses the same seq cipher.
        let mut reply_cipher = KlapCipherSession::derive(
            &local_seed,
            &remote_seed,
            match version {
                KlapVersion::V1 => klap_v1_auth_hash(creds.email(), creds.password()).to_vec(),
                KlapVersion::V2 => klap_v2_auth_hash(creds.email(), creds.password()).to_vec(),
            }
            .as_slice(),
        );
        let (_, resp_frame) = reply_cipher
            .encrypt_next(br#"{"error_code":0,"result":{"model":"H100"}}"#)
            .unwrap();
        let decoded = session.decode_response(seq, &resp_frame).unwrap();
        assert_eq!(decoded["result"]["model"], "H100");
    }
}

#[test]
fn rejects_false_positive_http_text_and_tampered_signatures() {
    let creds = KlapCredentials::new("user@example.com", "pw").unwrap();
    let (_hs1, pending1) = start_handshake1(KlapVersion::V1, [0xAA; 16], &creds);
    let html_false_positive = b"<html><body>200 OK</body></html>";
    let err = finish_handshake1(pending1, html_false_positive, None).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::MalformedResponse);
    assert!(!should_fallback_v1_to_v2(Some(200), &err));

    assert!(should_fallback_v1_to_v2(
        Some(400),
        &Error::new(ErrorKind::InvalidAccountSecret)
    ));
    assert!(!should_fallback_v1_to_v2(
        None,
        &Error::new(ErrorKind::Timeout)
    ));

    let auth = klap_v2_auth_hash(creds.email(), creds.password());
    let mut client = KlapCipherSession::derive(&[1; 16], &[2; 16], auth.as_slice());
    let server = KlapCipherSession::derive(&[1; 16], &[2; 16], auth.as_slice());
    let (seq, mut frame) = client.encrypt_next(b"{}").unwrap();
    frame[0] ^= 0x01;
    assert_eq!(
        server.decrypt_for_seq(seq, &frame).unwrap_err().kind(),
        ErrorKind::MalformedResponse
    );

    let cookie =
        extract_tp_session_cookie(["TIMEOUT=86400; Path=/", "TP_SESSIONID=abcDEF; Path=/"]);
    assert_eq!(cookie.as_deref(), Some("abcDEF"));
}

#[test]
fn handshake2_rejects_non_200_and_wrong_auth_hash() {
    let creds = KlapCredentials::new("user@example.com", "pw").unwrap();
    let (_hs1, pending1) = start_handshake1(KlapVersion::V2, [0x55; 16], &creds);
    let mut bad_resp = vec![0x33u8; 16];
    bad_resp.extend_from_slice(&Sha256::digest(b"wrong"));
    assert_eq!(
        finish_handshake1(pending1, &bad_resp, None)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidAccountSecret
    );

    let (_hs1, pending1) = start_handshake1(KlapVersion::V1, [0x55; 16], &creds);
    let auth = klap_v1_auth_hash(creds.email(), creds.password());
    let mut ok_resp = vec![0x77u8; 16];
    ok_resp.extend_from_slice(&klap_v1_handshake1_server_hash(
        &[0x55; 16],
        auth.as_slice(),
    ));
    let (_hs2, pending2) = finish_handshake1(pending1, &ok_resp, None).unwrap();
    assert_eq!(
        finish_handshake2(pending2, 403).unwrap_err().kind(),
        ErrorKind::InvalidAccountSecret
    );
}
