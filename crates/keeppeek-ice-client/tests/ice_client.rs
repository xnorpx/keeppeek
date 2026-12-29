// SPDX-License-Identifier: MIT OR Apache-2.0

use keeppeek_ice_client::{
    ATTR_DATA, ATTR_ERROR_CODE, ATTR_LIFETIME, ATTR_MESSAGE_INTEGRITY,
    ATTR_MESSAGE_INTEGRITY_SHA256, ATTR_NONCE, ATTR_PASSWORD_ALGORITHMS, ATTR_REALM,
    ATTR_XOR_MAPPED_ADDRESS, ATTR_XOR_PEER_ADDRESS, ATTR_XOR_RELAYED_ADDRESS,
    METHOD_ALLOCATE_ERROR, METHOD_ALLOCATE_REQUEST, METHOD_ALLOCATE_SUCCESS,
    METHOD_BINDING_REQUEST, METHOD_BINDING_SUCCESS, METHOD_CHANNEL_BIND_REQUEST,
    METHOD_CHANNEL_BIND_SUCCESS, METHOD_CREATE_PERMISSION_REQUEST,
    METHOD_CREATE_PERMISSION_SUCCESS, METHOD_DATA_INDICATION, METHOD_REFRESH_ERROR,
    METHOD_REFRESH_REQUEST, METHOD_REFRESH_SUCCESS, METHOD_SEND_INDICATION, PASSWORD_ALG_SHA256,
    StunDiscoveryClient, StunDiscoveryState, StunMessage, TcpFrame, TcpFramer, TcpFramerError,
    TurnClient, TurnConfig, TurnInputResult, TurnIntegrityAlg, TurnState, TurnTransport,
    compute_ha1_md5, compute_ha1_sha256, crc32_ieee, decode_xor_address, derive_rest_password,
    encode_xor_address, frame_tcp_channel_data, is_channel_data, is_stun_message,
    stun::StunEncoder,
};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

fn addr(s: &str) -> SocketAddr {
    s.parse().expect("valid test socket address")
}

fn build_error_response(
    msg_type: u16,
    tx_id: [u8; 12],
    code: u16,
    reason: &str,
    realm: Option<&str>,
    nonce: Option<&str>,
    advertise_sha256: bool,
) -> Vec<u8> {
    let mut enc = StunEncoder::new(msg_type, tx_id);
    let mut err = vec![0, 0, (code / 100) as u8, (code % 100) as u8];
    err.extend_from_slice(reason.as_bytes());
    enc.add_attr(ATTR_ERROR_CODE, &err);
    if let Some(r) = realm {
        enc.add_text(ATTR_REALM, r);
    }
    if let Some(n) = nonce {
        enc.add_text(ATTR_NONCE, n);
    }
    if advertise_sha256 {
        enc.add_attr(
            ATTR_PASSWORD_ALGORITHMS,
            &[
                (PASSWORD_ALG_SHA256 >> 8) as u8,
                PASSWORD_ALG_SHA256 as u8,
                0,
                0,
            ],
        );
    }
    enc.add_fingerprint();
    enc.finish()
}

#[test]
fn rest_password_derivation_is_deterministic_base64_hmac_sha1() {
    let secret = b"test-turn-secret-v1";
    let username = "1765682500:k1:a8f3c91b2e4d0f12";
    let password = derive_rest_password(secret, username);
    // RFC 2104 / draft-uberti-behave-turn-rest Base64(HMAC-SHA1(secret, username)).
    assert_eq!(password.len(), 28);
    assert!(password.ends_with('='));
    assert_eq!(password, derive_rest_password(secret, username));
}

#[test]
fn turn_credential_and_ha1_match_cross_repo_golden_vectors() {
    let user = "1765682500:k1:a8f3c91b2e4d0f12";
    let secret = b"keeppeek-turn-golden-secret-v1!!";
    let realm = "turn.keeppeek.app";
    let pass = derive_rest_password(secret, user);
    assert_eq!(pass, "97ofi3hukQwEQo0yu/cISivgDzI=");

    let ha1_md5 = compute_ha1_md5(user, realm, &pass);
    let ha1_sha256 = compute_ha1_sha256(user, realm, &pass);
    let to_hex = |bytes: &[u8]| -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() };
    assert_eq!(to_hex(&ha1_md5), "06eb8dce718db44fd063c0b1267eafdb");
    assert_eq!(
        to_hex(&ha1_sha256),
        "3ec3cca426834f6f8e1e4bae6eedd61b0242ae07fe2b689c135cdb2330fea28d"
    );
}

#[test]
fn xor_address_roundtrip_ipv4_and_ipv6() {
    let tx_id = [
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C,
    ];
    let mut buf = [0u8; 20];

    let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)), 51_234);
    let len = encode_xor_address(v4, &tx_id, &mut buf);
    assert_eq!(len, 8);
    assert_eq!(decode_xor_address(&buf[..len], &tx_id).unwrap(), v4);

    let v6 = SocketAddr::new(
        IpAddr::V6("2001:db8::1234:5678".parse::<Ipv6Addr>().unwrap()),
        40_001,
    );
    let len = encode_xor_address(v6, &tx_id, &mut buf);
    assert_eq!(len, 20);
    assert_eq!(decode_xor_address(&buf[..len], &tx_id).unwrap(), v6);
}

#[test]
fn stun_rfc5389_crc32_and_message_integrity_verify() {
    assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);

    let tx_id = [
        0xB7, 0xE7, 0xA7, 0x01, 0xBC, 0x34, 0xD6, 0x86, 0xFA, 0x87, 0xDF, 0xAE,
    ];
    let ha1_md5 = compute_ha1_md5("user", "realm", "pass");
    let ha1_sha256 = compute_ha1_sha256("user", "realm", "pass");

    let mut enc1 = StunEncoder::new(METHOD_ALLOCATE_REQUEST, tx_id);
    enc1.add_message_integrity_sha1(&ha1_md5);
    enc1.add_fingerprint();
    let msg1_bytes = enc1.finish();
    let msg1 = StunMessage::decode(&msg1_bytes).unwrap();
    assert!(msg1.verify_integrity_sha1(&ha1_md5));
    assert!(!msg1.verify_integrity_sha1(&[0u8; 16]));

    let mut enc2 = StunEncoder::new(METHOD_ALLOCATE_REQUEST, tx_id);
    enc2.add_message_integrity_sha256(&ha1_sha256);
    enc2.add_fingerprint();
    let msg2_bytes = enc2.finish();
    let msg2 = StunMessage::decode(&msg2_bytes).unwrap();
    assert!(msg2.verify_integrity_sha256(&ha1_sha256));
    assert!(!msg2.verify_integrity_sha256(&[0u8; 32]));
}

#[test]
fn stun_discovery_exponential_backoff_and_resolve() {
    let t0 = Instant::now();
    let server = addr("198.51.100.10:3478");
    let tx_id = [0xAA; 12];
    let mut client = StunDiscoveryClient::new(server, tx_id);

    client.start(t0);
    assert_eq!(client.state(), StunDiscoveryState::Pending);
    let out1 = client.poll_output().expect("initial binding request");
    assert_eq!(out1.destination, server);
    assert!(is_stun_message(&out1.data));
    assert_eq!(
        StunMessage::decode(&out1.data).unwrap().msg_type,
        METHOD_BINDING_REQUEST
    );

    // Expect RTO 250ms, 500ms, 1000ms, 2000ms across 4 attempts.
    assert_eq!(client.poll_timeout(), Some(t0 + Duration::from_millis(250)));
    client.handle_timeout(t0 + Duration::from_millis(250));
    assert!(client.poll_output().is_some());
    assert_eq!(client.poll_timeout(), Some(t0 + Duration::from_millis(750)));

    let srflx = addr("203.0.113.7:54321");
    let mut resp = StunEncoder::new(METHOD_BINDING_SUCCESS, tx_id);
    resp.add_xor_addr(ATTR_XOR_MAPPED_ADDRESS, srflx, &tx_id);
    resp.add_fingerprint();
    assert!(client.handle_packet(&resp.finish()));
    assert_eq!(client.mapped_address(), Some(srflx));
    assert_eq!(client.poll_timeout(), None);

    // Verify failure after 4 unanswered attempts.
    let mut failing = StunDiscoveryClient::new(server, [0xBB; 12]);
    let mut now = t0;
    failing.start(now);
    let _ = failing.poll_output();
    for rto in [250u64, 500, 1000, 2000] {
        now += Duration::from_millis(rto);
        failing.handle_timeout(now);
        let _ = failing.poll_output();
    }
    assert_eq!(failing.state(), StunDiscoveryState::Failed);
}

#[test]
fn turn_udp_allocate_sha1_438_channel_data_refresh_and_close() {
    let t0 = Instant::now();
    let server = addr("198.51.100.20:3478");
    let relay = addr("198.51.100.20:49152");
    let peer = addr("203.0.113.55:12345");
    let user = "1765682500:k1:a8f3c91b2e4d0f12";
    let pass = derive_rest_password(b"secret", user);
    let ha1 = compute_ha1_md5(user, "keeppeek", &pass);

    let mut client = TurnClient::new(
        TurnConfig {
            server_addr: server,
            transport: TurnTransport::Udp,
            username: user.to_owned(),
            password: pass,
            allow_sha256: false,
        },
        [1, 2, 3, 4],
    );

    client.start(t0);
    let req1 = client.poll_output().unwrap();
    let m1 = StunMessage::decode(&req1.data).unwrap();
    assert_eq!(m1.msg_type, METHOD_ALLOCATE_REQUEST);

    // 401 challenge.
    let err401 = build_error_response(
        METHOD_ALLOCATE_ERROR,
        m1.transaction_id,
        401,
        "Unauthorized",
        Some("keeppeek"),
        Some("nonce-1"),
        false,
    );
    assert_eq!(client.handle_packet(t0, &err401), TurnInputResult::Handled);
    let req2 = client.poll_output().unwrap();
    let m2 = StunMessage::decode(&req2.data).unwrap();
    assert!(m2.verify_integrity_sha1(&ha1));
    assert_eq!(m2.text_attr(ATTR_NONCE), Some("nonce-1"));

    // 438 stale nonce retry.
    let err438 = build_error_response(
        METHOD_ALLOCATE_ERROR,
        m2.transaction_id,
        438,
        "Stale Nonce",
        Some("keeppeek"),
        Some("nonce-2"),
        false,
    );
    assert_eq!(client.handle_packet(t0, &err438), TurnInputResult::Handled);
    let req3 = client.poll_output().unwrap();
    let m3 = StunMessage::decode(&req3.data).unwrap();
    assert!(m3.verify_integrity_sha1(&ha1));
    assert_eq!(m3.text_attr(ATTR_NONCE), Some("nonce-2"));

    // Allocate success (600s lifetime -> refresh at 450s).
    let mut ok = StunEncoder::new(METHOD_ALLOCATE_SUCCESS, m3.transaction_id);
    ok.add_xor_addr(ATTR_XOR_RELAYED_ADDRESS, relay, &m3.transaction_id);
    ok.add_xor_addr(ATTR_XOR_MAPPED_ADDRESS, peer, &m3.transaction_id);
    ok.add_u32(ATTR_LIFETIME, 600);
    let alloc_res = client.handle_packet(t0, &ok.finish());
    assert_eq!(
        alloc_res,
        TurnInputResult::Allocated {
            relay_addr: relay,
            mapped_addr: Some(peer),
            lifetime_secs: 600,
        }
    );
    assert_eq!(client.state(), TurnState::Ready);

    // First send emits CreatePermission, ChannelBind, and SendIndication.
    client.send_to_peer(t0, peer, b"hello").unwrap();
    let p_out = client.poll_output().unwrap();
    let p_req = StunMessage::decode(&p_out.data).unwrap();
    let ch_out_req = client.poll_output().unwrap();
    let ch_req = StunMessage::decode(&ch_out_req.data).unwrap();
    let send_out = client.poll_output().unwrap();
    let send_ind = StunMessage::decode(&send_out.data).unwrap();
    assert_eq!(p_req.msg_type, METHOD_CREATE_PERMISSION_REQUEST);
    assert_eq!(ch_req.msg_type, METHOD_CHANNEL_BIND_REQUEST);
    assert_eq!(send_ind.msg_type, METHOD_SEND_INDICATION);

    let p_ok = StunEncoder::new(METHOD_CREATE_PERMISSION_SUCCESS, p_req.transaction_id).finish();
    assert_eq!(
        client.handle_packet(t0, &p_ok),
        TurnInputResult::PermissionReady { peer }
    );
    let ch_ok = StunEncoder::new(METHOD_CHANNEL_BIND_SUCCESS, ch_req.transaction_id).finish();
    assert_eq!(
        client.handle_packet(t0, &ch_ok),
        TurnInputResult::ChannelBound {
            peer,
            channel: 0x4000,
        }
    );

    // Hot path now uses 4-byte ChannelData.
    client.send_to_peer(t0, peer, b"rtp-payload").unwrap();
    let ch_out = client.poll_output().unwrap();
    assert!(is_channel_data(ch_out.data[0]));
    assert_eq!(&ch_out.data[..4], &[0x40, 0x00, 0x00, 11]);
    assert_eq!(&ch_out.data[4..], b"rtp-payload");

    // Inbound ChannelData and DataIndication both yield peer payload.
    assert_eq!(
        client.handle_packet(t0, &ch_out.data),
        TurnInputResult::Data {
            peer,
            payload: b"rtp-payload".to_vec(),
        }
    );
    let ind_tx = [0x55; 12];
    let mut ind = StunEncoder::new(METHOD_DATA_INDICATION, ind_tx);
    ind.add_xor_addr(ATTR_XOR_PEER_ADDRESS, peer, &ind_tx);
    ind.add_attr(ATTR_DATA, b"ind-pkt");
    assert_eq!(
        client.handle_packet(t0, &ind.finish()),
        TurnInputResult::Data {
            peer,
            payload: b"ind-pkt".to_vec(),
        }
    );

    // Refresh fires at 0.75 * 600 = 450s (alongside 240s permission refresh).
    client.handle_timeout(t0 + Duration::from_secs(450));
    let mut saw_refresh = false;
    while let Some(out) = client.poll_output() {
        let msg = StunMessage::decode(&out.data).unwrap();
        if msg.msg_type == METHOD_REFRESH_REQUEST {
            saw_refresh = true;
            let mut ref_ok = StunEncoder::new(METHOD_REFRESH_SUCCESS, msg.transaction_id);
            ref_ok.add_u32(ATTR_LIFETIME, 600);
            let _ = client.handle_packet(t0 + Duration::from_secs(450), &ref_ok.finish());
        } else if msg.msg_type == METHOD_CREATE_PERMISSION_REQUEST {
            let p_ok =
                StunEncoder::new(METHOD_CREATE_PERMISSION_SUCCESS, msg.transaction_id).finish();
            let _ = client.handle_packet(t0 + Duration::from_secs(450), &p_ok);
        }
    }
    assert!(saw_refresh);

    // Graceful close sends Refresh(0).
    client.close(t0 + Duration::from_secs(451));
    assert_eq!(client.state(), TurnState::Closing);
    let close_out = client.poll_output().unwrap();
    let close_req = StunMessage::decode(&close_out.data).unwrap();
    assert_eq!(close_req.msg_type, METHOD_REFRESH_REQUEST);
    assert_eq!(close_req.u32_attr(ATTR_LIFETIME), Some(0));
    let close_ok = StunEncoder::new(METHOD_REFRESH_SUCCESS, close_req.transaction_id).finish();
    assert_eq!(
        client.handle_packet(t0 + Duration::from_secs(451), &close_ok),
        TurnInputResult::Closed
    );
    assert_eq!(client.state(), TurnState::Closed);
}

#[test]
fn turn_rfc8489_sha256_integrity_negotiated_when_advertised() {
    let t0 = Instant::now();
    let user = "1765682500:k1:a8f3c91b2e4d0f12";
    let pass = derive_rest_password(b"secret", user);
    let ha1_256 = compute_ha1_sha256(user, "keeppeek", &pass);

    let mut client = TurnClient::new(
        TurnConfig {
            server_addr: addr("198.51.100.20:3478"),
            transport: TurnTransport::Tcp,
            username: user.to_owned(),
            password: pass,
            allow_sha256: true,
        },
        [9, 8, 7, 6],
    );
    client.start(t0);
    let out1 = client.poll_output().unwrap();
    let m1 = StunMessage::decode(&out1.data).unwrap();
    let err401 = build_error_response(
        METHOD_ALLOCATE_ERROR,
        m1.transaction_id,
        401,
        "Unauthorized",
        Some("keeppeek"),
        Some("n-sha256"),
        true,
    );
    assert_eq!(client.handle_packet(t0, &err401), TurnInputResult::Handled);
    assert_eq!(client.integrity_alg(), TurnIntegrityAlg::Sha256);

    let req2 = client.poll_output().unwrap();
    let m2 = StunMessage::decode(&req2.data).unwrap();
    assert!(m2.find_attr(ATTR_MESSAGE_INTEGRITY_SHA256).is_some());
    assert!(m2.find_attr(ATTR_MESSAGE_INTEGRITY).is_none());
    assert!(m2.verify_integrity_sha256(&ha1_256));
}

#[test]
fn tcp_framer_handles_splits_coalescing_padding_and_errors() {
    let tx_id = [0x11; 12];
    let mut enc = StunEncoder::new(METHOD_BINDING_SUCCESS, tx_id);
    enc.add_fingerprint();
    let stun_bytes = enc.finish();
    let ch_bytes = frame_tcp_channel_data(0x4001, b"abc"); // 3 bytes -> 1 pad byte
    assert_eq!(ch_bytes.len(), 8);
    assert_eq!(ch_bytes[7], 0);

    let mut stream = Vec::new();
    stream.extend_from_slice(&stun_bytes);
    stream.extend_from_slice(&ch_bytes);

    // Feed 1 byte at a time to exercise every split boundary.
    let mut framer = TcpFramer::new();
    let mut frames = Vec::new();
    for chunk in stream.chunks(1) {
        framer.push(chunk).unwrap();
        while let Some(frame) = framer.next_frame().unwrap() {
            frames.push(frame);
        }
    }
    assert_eq!(framer.buffered_len(), 0);
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0], TcpFrame::Stun(stun_bytes));
    assert_eq!(
        frames[1],
        TcpFrame::ChannelData {
            channel: 0x4001,
            payload: b"abc".to_vec(),
        }
    );

    let mut bad = TcpFramer::new();
    bad.push(&[0x80, 0x00, 0x00, 0x00]).unwrap();
    assert_eq!(
        bad.next_frame(),
        Err(TcpFramerError::InvalidLeadingByte(0x80))
    );
}

#[test]
fn turn_close_retries_on_438_stale_nonce_and_retransmits_on_timeout() {
    let t0 = Instant::now();
    let user = "1765682500:k1:0011223344556677";
    let pass = derive_rest_password(b"test-secret", user);
    let mut client = TurnClient::new(
        TurnConfig {
            server_addr: addr("20.42.8.10:3478"),
            transport: TurnTransport::Udp,
            username: user.to_owned(),
            password: pass,
            allow_sha256: false,
        },
        [4, 3, 2, 1],
    );
    client.start(t0);
    let req1 = client.poll_output().unwrap();
    let m1 = StunMessage::decode(&req1.data).unwrap();
    let err401 = build_error_response(
        METHOD_ALLOCATE_ERROR,
        m1.transaction_id,
        401,
        "Unauthorized",
        Some("keeppeek"),
        Some("n1"),
        false,
    );
    assert_eq!(client.handle_packet(t0, &err401), TurnInputResult::Handled);
    let req2 = client.poll_output().unwrap();
    let m2 = StunMessage::decode(&req2.data).unwrap();
    let mut ok = StunEncoder::new(METHOD_ALLOCATE_SUCCESS, m2.transaction_id);
    ok.add_xor_addr(
        ATTR_XOR_RELAYED_ADDRESS,
        addr("20.42.8.10:49152"),
        &m2.transaction_id,
    );
    ok.add_u32(ATTR_LIFETIME, 600);
    let ok_bytes = ok.finish();
    assert!(matches!(
        client.handle_packet(t0, &ok_bytes),
        TurnInputResult::Allocated { .. }
    ));

    // Close sends Refresh(0); simulate drop for 500 ms and confirm retransmit.
    client.close(t0);
    assert_eq!(client.state(), TurnState::Closing);
    let c1 = client.poll_output().unwrap();
    assert_eq!(
        StunMessage::decode(&c1.data).unwrap().msg_type,
        METHOD_REFRESH_REQUEST
    );
    client.handle_timeout(t0 + Duration::from_millis(500));
    let c2 = client.poll_output().unwrap();
    let m_c2 = StunMessage::decode(&c2.data).unwrap();
    assert_eq!(m_c2.msg_type, METHOD_REFRESH_REQUEST);
    assert_eq!(client.state(), TurnState::Closing);

    // Server returns 438 Stale Nonce -> must retry Refresh(0) instead of closing prematurely.
    let err438 = build_error_response(
        METHOD_REFRESH_ERROR,
        m_c2.transaction_id,
        438,
        "Stale Nonce",
        Some("keeppeek"),
        Some("n2"),
        false,
    );
    assert_eq!(
        client.handle_packet(t0 + Duration::from_millis(520), &err438),
        TurnInputResult::Handled
    );
    assert_eq!(client.state(), TurnState::Closing);
    let c3 = client.poll_output().unwrap();
    let m_c3 = StunMessage::decode(&c3.data).unwrap();
    assert_eq!(m_c3.msg_type, METHOD_REFRESH_REQUEST);

    let mut ok_close = StunEncoder::new(METHOD_REFRESH_SUCCESS, m_c3.transaction_id);
    ok_close.add_u32(ATTR_LIFETIME, 0);
    let ok_close_bytes = ok_close.finish();
    assert_eq!(
        client.handle_packet(t0 + Duration::from_millis(540), &ok_close_bytes),
        TurnInputResult::Closed
    );
    assert_eq!(client.state(), TurnState::Closed);
}
