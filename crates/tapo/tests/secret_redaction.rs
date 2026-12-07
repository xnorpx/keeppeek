//! Integration tests proving credentials, tokens, hashes, and keys are redacted and CVE-2022-37255 is rejected.

use zeroize::Zeroizing;

use tapo::blocking::{ControlClient, ControlTransport};
use tapo::credentials::{CameraCredentials, KlapCredentials, MediaCredentials, MediaSecret};
use tapo::crypto::{KlapCipherSession, LegacySessionKeys, MediaSessionKeys, parse_key_exchange};
use tapo::error::{Error, ErrorKind};
use tapo::legacy::LegacySession;

#[test]
fn rejects_cve_2022_37255_none_username_and_invalid_secrets() {
    assert_eq!(
        CameraCredentials::new("none", "pw").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        CameraCredentials::new("NONE", "pw").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        CameraCredentials::new("", "pw").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        KlapCredentials::new("none", "pw").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        MediaCredentials::new("none", MediaSecret::raw("pw").unwrap())
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        parse_key_exchange(r#"nonce="1234", username="none""#)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidMediaSecret
    );
    assert_eq!(
        MediaSessionKeys::derive("none", "1234", "ABCD")
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidMediaSecret
    );

    assert_eq!(
        MediaSecret::md5_hex("too-short").unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        MediaSecret::md5_hex("zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz")
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert!(MediaSecret::md5_hex("0123456789abcdef0123456789ABCDEF").is_ok());

    assert_eq!(
        MediaSecret::sha256_hex("0123456789abcdef0123456789ABCDEF")
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert!(MediaSecret::sha256_hex("a".repeat(64)).is_ok());
}

#[test]
fn debug_and_display_redact_all_secrets_and_session_keys() {
    let cam_secret = "SuperSecretCameraPw_987";
    let cam_creds = CameraCredentials::new("Admin1", cam_secret).unwrap();
    let klap_secret = "SuperSecretCloudPw_654";
    let klap_creds = KlapCredentials::new("owner@example.com", klap_secret).unwrap();
    let md5_hex = "AABBCCDDEEFF00112233445566778899";
    let media_creds =
        MediaCredentials::new("media_user", MediaSecret::md5_hex(md5_hex).unwrap()).unwrap();

    let legacy_keys = LegacySessionKeys::from_bytes([0xAB; 16], [0xCD; 16]);
    let legacy_session = LegacySession::new_secure(
        Zeroizing::new("secret-stok-value".to_owned()),
        7,
        legacy_keys.clone(),
        Zeroizing::new("secret-cnonce".to_owned()),
        tapo::crypto::HashAlgorithm::Sha256,
    );
    let klap_cipher = KlapCipherSession::derive(&[0x11; 16], &[0x22; 16], &[0x33; 32]);
    let media_keys = MediaSessionKeys::derive("admin", "secret-nonce", md5_hex).unwrap();
    let builder = ControlClient::builder(
        "https://127.0.0.1:443",
        ControlTransport::LegacyHttps(cam_creds.clone()),
    );
    let err = Error::with_vendor_code(ErrorKind::InvalidAccountSecret, -40418);

    let snapshots = [
        format!("{cam_creds:?}"),
        format!("{klap_creds:?}"),
        format!("{media_creds:?}"),
        format!("{legacy_keys:?}"),
        format!("{legacy_session:?}"),
        format!("{klap_cipher:?}"),
        format!("{media_keys:?}"),
        format!("{builder:?}"),
        format!("{err:?}"),
        format!("{err}"),
    ];

    for text in snapshots {
        assert!(!text.contains(cam_secret), "leaked camera secret: {text}");
        assert!(!text.contains("Admin1"), "leaked camera username: {text}");
        assert!(!text.contains(klap_secret), "leaked klap secret: {text}");
        assert!(!text.contains("owner@example.com"), "leaked email: {text}");
        assert!(!text.contains(md5_hex), "leaked md5 secret: {text}");
        assert!(!text.contains("secret-stok-value"), "leaked stok: {text}");
        assert!(!text.contains("secret-cnonce"), "leaked cnonce: {text}");
        assert!(!text.contains("secret-nonce"), "leaked nonce: {text}");
    }
}
