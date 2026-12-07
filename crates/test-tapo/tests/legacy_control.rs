use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;

use aws_lc_rs::cipher::{
    AES_128, DecryptionContext, EncryptionContext, PaddedBlockDecryptingKey,
    PaddedBlockEncryptingKey, UnboundCipherKey,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use md5::{Digest as _, Md5};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde_json::{Value, json};
use sha2::Sha256;
use test_tapo::{BatchAnomaly, DeviceProfile, FakeTapo, LegacyHashAlg, LegacyLoginMode};

#[derive(Debug)]
struct PinnedCertVerifier {
    expected_sha256: String,
}

impl ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let digest = hex_upper(&Sha256::digest(end_entity.as_ref()));
        if digest == self.expected_sha256 {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General("pin mismatch".to_owned()))
        }
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}

fn hex_upper(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

fn sha256_upper(data: &[u8]) -> String {
    hex_upper(&Sha256::digest(data))
}

fn md5_upper(data: &[u8]) -> String {
    hex_upper(&Md5::digest(data))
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

fn tls_post(fake: &FakeTapo, path: &str, headers: &[(&str, &str)], body: &[u8]) -> (u16, Value) {
    let verifier = Arc::new(PinnedCertVerifier {
        expected_sha256: fake.tls_cert().sha256_hex.clone(),
    });
    let cfg = Arc::new(
        ClientConfig::builder_with_provider(
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        )
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth(),
    );
    let tcp = TcpStream::connect(fake.legacy_address()).unwrap();
    let conn = ClientConnection::new(cfg, ServerName::try_from("127.0.0.1").unwrap()).unwrap();
    let mut tls = StreamOwned::new(conn, tcp);

    let mut req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    tls.write_all(req.as_bytes()).unwrap();
    tls.write_all(body).unwrap();
    tls.flush().unwrap();

    let mut raw = Vec::new();
    let _ = tls.read_to_end(&mut raw);
    let text = String::from_utf8_lossy(&raw);
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap();
    let status = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let json = serde_json::from_str(resp_body).unwrap_or_else(|_| json!({"raw": resp_body}));
    (status, json)
}

struct LegacyClient {
    stok: String,
    cnonce: String,
    hashed_pw: String,
    lsk: [u8; 16],
    ivb: [u8; 16],
    seq: u64,
}

impl LegacyClient {
    fn login_secure(fake: &FakeTapo, user: &str, pass: &str, hash: LegacyHashAlg) -> Self {
        let cnonce = "AABBCCDDEEFF0011".to_owned();
        let step1 =
            json!({"method":"login","params":{"encrypt_type":"3","username":user,"cnonce":cnonce}});
        let (status, r1) = tls_post(fake, "/", &[], step1.to_string().as_bytes());
        assert_eq!(status, 200);
        assert_eq!(r1["error_code"], -40413);
        let data = &r1["result"]["data"];
        assert_eq!(data["code"], -40401);
        assert_eq!(data["max_time"], 10);
        let nonce = data["nonce"].as_str().unwrap();
        let hashed_pw = match hash {
            LegacyHashAlg::Md5 => md5_upper(pass.as_bytes()),
            LegacyHashAlg::Sha256 => sha256_upper(pass.as_bytes()),
        };
        let expected_confirm = format!(
            "{}{nonce}{cnonce}",
            sha256_upper(format!("{cnonce}{hashed_pw}{nonce}").as_bytes())
        );
        assert_eq!(data["device_confirm"].as_str().unwrap(), expected_confirm);

        let digest_passwd = format!(
            "{}{cnonce}{nonce}",
            sha256_upper(format!("{hashed_pw}{cnonce}{nonce}").as_bytes())
        );
        let step2 = json!({"method":"login","params":{"encrypt_type":"3","username":user,"cnonce":cnonce,"digest_passwd":digest_passwd}});
        let (status2, r2) = tls_post(fake, "/", &[], step2.to_string().as_bytes());
        assert_eq!(status2, 200);
        assert_eq!(r2["error_code"], 0);
        let stok = r2["result"]["stok"].as_str().unwrap().to_owned();
        let start_seq = r2["result"]["start_seq"].as_u64().unwrap();

        let hashed_key = sha256_upper(format!("{cnonce}{hashed_pw}{nonce}").as_bytes());
        let lsk_full = Sha256::digest(format!("lsk{cnonce}{nonce}{hashed_key}").as_bytes());
        let ivb_full = Sha256::digest(format!("ivb{cnonce}{nonce}{hashed_key}").as_bytes());
        let mut lsk = [0_u8; 16];
        let mut ivb = [0_u8; 16];
        lsk.copy_from_slice(&lsk_full[..16]);
        ivb.copy_from_slice(&ivb_full[..16]);

        Self {
            stok,
            cnonce,
            hashed_pw,
            lsk,
            ivb,
            seq: start_seq,
        }
    }

    fn call(&mut self, fake: &FakeTapo, inner: &Value) -> (u16, Value) {
        let plain = serde_json::to_vec(inner).unwrap();
        let enc_b64 = BASE64.encode(aes_encrypt(&self.lsk, &self.ivb, &plain));
        let outer = json!({"method":"securePassthrough","params":{"request":enc_b64}});
        let outer_text = outer.to_string();
        let pwd_cnonce = sha256_upper(format!("{}{}", self.hashed_pw, self.cnonce).as_bytes());
        let tag = sha256_upper(format!("{pwd_cnonce}{outer_text}{}", self.seq).as_bytes());
        let path = format!("/stok={}/ds", self.stok);
        let seq_str = self.seq.to_string();
        let (status, resp) = tls_post(
            fake,
            &path,
            &[("Seq", &seq_str), ("Tapo_tag", &tag)],
            outer_text.as_bytes(),
        );
        if status == 200 && resp["error_code"] == 0 {
            self.seq += 1;
            let resp_b64 = resp["result"]["response"].as_str().unwrap();
            let dec = aes_decrypt(&self.lsk, &self.ivb, &BASE64.decode(resp_b64).unwrap());
            let inner_val = serde_json::from_slice(&dec).unwrap_or_else(
                |_| json!({"malformed": String::from_utf8_lossy(&dec).into_owned()}),
            );
            return (status, inner_val);
        }
        (status, resp)
    }
}

#[test]
fn legacy_old_hashed_and_secure_encrypt_type3_md5_sha256_and_seq_enforcement() {
    let old_fake = FakeTapo::builder()
        .profile(DeviceProfile::direct_fixed().with_legacy_login(LegacyLoginMode::OldHashed))
        .credentials("admin", "pass-old")
        .start()
        .unwrap();
    let pw_md5 = md5_upper(b"pass-old");
    let (_, login_resp) = tls_post(
        &old_fake,
        "/",
        &[],
        json!({"method":"login","params":{"hashed":true,"username":"admin","password":pw_md5}})
            .to_string()
            .as_bytes(),
    );
    assert_eq!(login_resp["error_code"], 0);
    let stok = login_resp["result"]["stok"].as_str().unwrap();
    let (_, info) = tls_post(
        &old_fake,
        &format!("/stok={stok}/ds"),
        &[],
        json!({"method":"getDeviceInfo","params":null})
            .to_string()
            .as_bytes(),
    );
    assert_eq!(
        info["result"]["device_info"]["basic_info"]["device_model"],
        "Tapo C120"
    );

    for hash in [LegacyHashAlg::Md5, LegacyHashAlg::Sha256] {
        let fake = FakeTapo::builder()
            .profile(
                DeviceProfile::ptz()
                    .with_legacy_login(LegacyLoginMode::SecureEncryptType3 { hash }),
            )
            .credentials("Admin1", "pass-sec-3")
            .start()
            .unwrap();
        let mut client = LegacyClient::login_secure(&fake, "Admin1", "pass-sec-3", hash);
        let (status, info) = client.call(&fake, &json!({"method":"getDeviceInfo","params":null}));
        assert_eq!(status, 200);
        assert_eq!(
            info["result"]["device_info"]["basic_info"]["device_model"],
            "Tapo C520WS"
        );

        // Out-of-order seq must return HTTP 401.
        client.seq += 5;
        let (bad_status, _) = client.call(&fake, &json!({"method":"getDeviceInfo","params":null}));
        assert_eq!(bad_status, 401);
    }
}

#[test]
fn legacy_lockout_stale_stok_poisoned_conn_and_batch_anomalies() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::h200_hub())
        .credentials("Admin1", "hub-secret")
        .lockout_retry_after(45)
        .start()
        .unwrap();
    let (_, locked) = tls_post(
        &fake,
        "/",
        &[],
        json!({"method":"login","params":{"encrypt_type":"3","username":"Admin1","cnonce":"0011"}})
            .to_string()
            .as_bytes(),
    );
    assert_eq!(locked["error_code"], -40404);
    assert_eq!(locked["result"]["data"]["retry_after"], 45);

    fake.set_lockout_retry_after(None);
    let mut client =
        LegacyClient::login_secure(&fake, "Admin1", "hub-secret", LegacyHashAlg::Sha256);

    // Malformed getAudioConfig batch requires split probe.
    fake.set_batch_anomaly(BatchAnomaly::EncryptedHubMalformedAudioConfig);
    let batch = json!({
        "method": "multipleRequest",
        "params": {
            "requests": [
                {"method": "getDeviceInfo", "params": null},
                {"method": "getAudioConfig", "params": null}
            ]
        }
    });
    let (_, malformed) = client.call(&fake, &batch);
    assert!(malformed.get("malformed").is_some());

    // Standalone getAudioConfig succeeds after split.
    let (_, audio_ok) = client.call(&fake, &json!({"method":"getAudioConfig","params":null}));
    assert_eq!(audio_ok["error_code"], 0);

    // OutOfOrder batch flips subresponses.
    fake.set_batch_anomaly(BatchAnomaly::OutOfOrder);
    let (_, reversed) = client.call(&fake, &batch);
    assert_eq!(
        reversed["result"]["responses"][0]["method"],
        "getAudioConfig"
    );
    assert_eq!(
        reversed["result"]["responses"][1]["method"],
        "getDeviceInfo"
    );

    // Stale STOK returns -40401.
    fake.expire_stok();
    let (_, expired) = client.call(&fake, &json!({"method":"getDeviceInfo","params":null}));
    assert_eq!(expired["error_code"], -40401);

    // Poisoned connection breaks TCP/TLS stream on next request without panicking server.
    fake.poison_next_legacy_connection();
    let mut tcp = TcpStream::connect(fake.legacy_address()).unwrap();
    let _ = tcp.write_all(b"invalid");
}

#[test]
fn ptz_controls_hub_children_reorder_and_sensitivity_preservation() {
    let fake = FakeTapo::builder()
        .profile(DeviceProfile::ptz())
        .credentials("Admin1", "ptz-secret")
        .start()
        .unwrap();
    let mut client =
        LegacyClient::login_secure(&fake, "Admin1", "ptz-secret", LegacyHashAlg::Sha256);

    for req in [
        json!({"method":"motor.move","params":{"x_coord":"10","y_coord":"0"}}),
        json!({"method":"motor.stop","params":{}}),
        json!({"method":"cruiseStop","params":{}}),
        json!({"method":"goto_preset","params":{"id":"1"}}),
        json!({"method":"setLensMaskConfig","params":{"enabled":"on"}}),
        json!({"method":"setWhiteLampConfig","params":{"enabled":"on","intensity":75}}),
        json!({"method":"setNightVisionModeConfig","params":{"night_vision_mode":"on"}}),
        json!({"method":"startManualAlarm","params":{}}),
        json!({"method":"setSpeakerVolume","params":{"volume":65}}),
        json!({"method":"setMicrophoneVolume","params":{"volume":55}}),
    ] {
        let (status, resp) = client.call(&fake, &req);
        assert_eq!(status, 200);
        assert_eq!(resp["error_code"], 0);
    }
    assert_eq!(fake.mutations().len(), 10);

    // Hub children reorder preserves stable device_id and enforces child digital_sensitivity.
    let hub = FakeTapo::builder()
        .profile(DeviceProfile::h200_hub())
        .credentials("Admin1", "hub-secret")
        .start()
        .unwrap();
    let mut hub_client =
        LegacyClient::login_secure(&hub, "Admin1", "hub-secret", LegacyHashAlg::Sha256);
    let (_, c1) = hub_client.call(&hub, &json!({"method":"getChildDeviceList","params":null}));
    assert_eq!(
        c1["result"]["child_device_list"][0]["device_id"],
        "CHILD_D230_0001"
    );
    hub.reverse_children_order();
    let (_, c2) = hub_client.call(&hub, &json!({"method":"getChildDeviceList","params":null}));
    assert_eq!(
        c2["result"]["child_device_list"][0]["device_id"],
        "CHILD_C420_0002"
    );

    let missing_sens = json!({
        "method": "controlChild",
        "params": {
            "device_id": "CHILD_D230_0001",
            "requestData": {"method":"setDetectionConfig","params":{"motion_detection":{"motion_det":{"enabled":"off"}}}}
        }
    });
    let (_, err_resp) = hub_client.call(&hub, &missing_sens);
    assert_eq!(err_resp["result"]["responseData"]["error_code"], -40210);

    let with_sens = json!({
        "method": "controlChild",
        "params": {
            "device_id": "CHILD_D230_0001",
            "requestData": {"method":"setDetectionConfig","params":{"motion_detection":{"motion_det":{"enabled":"off","digital_sensitivity":"50"}}}}
        }
    });
    let (_, ok_resp) = hub_client.call(&hub, &with_sens);
    assert_eq!(ok_resp["result"]["responseData"]["error_code"], 0);
}
