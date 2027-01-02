use super::*;
use reo_proto::{
    COMMAND_LOGIN, COMMAND_TALK_CAPABILITIES, CameraIdentity, PacketHeader, auth, encryption,
    magic::{
        BC_CLASS_LEGACY, BC_CLASS_MODERN_EXT, HEADER_LEN_EXTENDED, HEADER_LEN_SHORT, make_status,
    },
};
use std::net::TcpListener;
use uuid::Uuid;

const CHANNEL: u8 = 3;

fn take_packet(socket: &mut TcpStream) -> (PacketHeader, Vec<u8>) {
    let mut wire = [0; HEADER_LEN_EXTENDED];
    socket.read_exact(&mut wire[..HEADER_LEN_SHORT]).unwrap();
    let (_, len) = PacketHeader::parse(&wire).unwrap();
    socket.read_exact(&mut wire[HEADER_LEN_SHORT..len]).unwrap();
    let (header, _) = PacketHeader::parse(&wire).unwrap();
    assert!(header.body_len < BUFFER_BYTES as u32);
    let mut body = vec![0; header.body_len as usize];
    socket.read_exact(&mut body).unwrap();
    (header, body)
}

fn send_packet(socket: &mut TcpStream, header: PacketHeader, xml: &mut [u8]) {
    let (extension, payload) = xml.split_at_mut(header.extension.unwrap_or(0) as usize);
    encryption::bc_xor(extension, header.channel_id());
    encryption::bc_xor(payload, header.channel_id());
    let mut wire = [0; HEADER_LEN_EXTENDED];
    let size = header.serialize(&mut wire);
    socket.write_all(&wire[..size]).unwrap();
    socket.write_all(xml).unwrap();
}

fn authenticate(socket: &mut TcpStream, expected_password: &str) {
    let (request, body) = take_packet(socket);
    assert_eq!(request.msg_id, COMMAND_LOGIN);
    assert!(request.is_binary() && body.is_empty());
    let mut xml = [0; reo_proto::MAX_XML_BODY];
    let nonce = Uuid::new_v4().simple().to_string();
    let len = auth::build_nonce_response(&nonce, EncryptionMode::BcEncrypt, &mut xml).unwrap();
    send_packet(
        socket,
        PacketHeader {
            body_len: len as u32,
            encryption_offset: 0,
            status_class: make_status(BC_CLASS_LEGACY, 0xdd01),
            extension: None,
            ..request
        },
        &mut xml[..len],
    );
    let (request, mut body) = take_packet(socket);
    assert_eq!(request.msg_id, COMMAND_LOGIN);
    assert!(request.is_modern());
    encryption::bc_xor(&mut body, 0);
    let (user, password) = auth::parse_modern_login(&body).unwrap();
    assert!(auth::validate_credentials(
        &nonce,
        "viewer",
        expected_password,
        &user,
        &password
    ));
    let len = auth::build_login_confirmation(1, &CameraIdentity::default(), &mut xml).unwrap();
    send_packet(
        socket,
        PacketHeader {
            body_len: len as u32,
            status_class: make_status(BC_CLASS_MODERN_EXT, 0),
            ..request
        },
        &mut xml[..len],
    );
}

#[test]
fn discovery_rejects_unrepresentable_credentials_before_connecting() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let username = "u".repeat(reo_proto::USERNAME_CAP + 1);
    let password = Uuid::new_v4().simple().to_string();
    let oversized_password = format!("{password}{}", "🙂".repeat(reo_proto::PASSWORD_CAP / 4));
    assert!(oversized_password.chars().count() <= reo_proto::PASSWORD_CAP);
    assert!(oversized_password.len() > reo_proto::PASSWORD_CAP);
    assert!(!compatible(address, &username, &password, CHANNEL).unwrap());
    assert!(!compatible(address, "viewer", &oversized_password, CHANNEL).unwrap());
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn standalone_discovery_authenticates_and_never_opens_a_speaker() {
    for (reply, expected) in [
        (Some("adpcm"), true),
        (Some("unknown"), false),
        (None, false),
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let password = Uuid::new_v4().simple().to_string();
        let expected_password = password.clone();
        let camera = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(DEADLINE)).unwrap();
            authenticate(&mut socket, &expected_password);
            let (request, mut extension) = take_packet(&mut socket);
            assert_eq!(request.msg_id, COMMAND_TALK_CAPABILITIES);
            assert_eq!(request.channel_id(), CHANNEL);
            assert_ne!(request.message_number(), 0);
            assert_eq!(request.extension, Some(request.body_len));
            encryption::bc_xor(&mut extension, CHANNEL);
            assert!(
                std::str::from_utf8(&extension)
                    .unwrap()
                    .contains("<channelId>3</channelId>")
            );
            if let Some(codec) = reply {
                let mut xml = extension;
                xml.extend_from_slice(format!(r#"<body><TalkAbility version="1.1"><duplexList><duplex>fullDuplex</duplex></duplexList><audioStreamModeList><audioStreamMode>speaker</audioStreamMode></audioStreamModeList><audioConfigList><audioConfig><audioType>{codec}</audioType><sampleRate>16000</sampleRate><samplePrecision>16</samplePrecision><lengthPerEncoder>640</lengthPerEncoder><soundTrack>mono</soundTrack></audioConfig></audioConfigList></TalkAbility></body>"#).as_bytes());
                send_packet(
                    &mut socket,
                    PacketHeader {
                        body_len: xml.len() as u32,
                        status_class: make_status(BC_CLASS_MODERN_EXT, 200),
                        ..request
                    },
                    &mut xml,
                );
                assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
            }
        });
        let result = compatible(address, "viewer", &password, CHANNEL);
        camera.join().unwrap();
        assert_eq!(result.unwrap(), expected);
    }
}

#[test]
fn discovery_falls_back_to_extern_stream_when_direct_query_is_rejected() {
    use reo_proto::COMMAND_STREAM;

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let password = Uuid::new_v4().simple().to_string();
    let expected_password = password.clone();
    let camera = std::thread::spawn(move || {
        // Attempt 1 rejects ReadTalkAbility without StreamType::Extern by closing the connection.
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(DEADLINE)).unwrap();
        authenticate(&mut socket, &expected_password);
        let (request, _) = take_packet(&mut socket);
        assert_eq!(request.msg_id, COMMAND_TALK_CAPABILITIES);
        drop(socket);

        // Attempt 2 opens StreamType::Extern first and then answers TalkAbility without configuring audio.
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(DEADLINE)).unwrap();
        authenticate(&mut socket, &expected_password);
        let (stream_req, _) = take_packet(&mut socket);
        assert_eq!(stream_req.msg_id, COMMAND_STREAM);
        assert_eq!(stream_req.channel_id(), CHANNEL);
        assert_eq!((stream_req.encryption_offset >> 8) & 0xFF, 2);
        let mut ack = format!(
            "<body><Preview version=\"1.1\"><channelId>{CHANNEL}</channelId><handle>1</handle><streamType>externStream</streamType></Preview></body>"
        )
        .into_bytes();
        send_packet(
            &mut socket,
            PacketHeader {
                body_len: ack.len() as u32,
                status_class: make_status(BC_CLASS_MODERN_EXT, 0),
                extension: Some(0),
                ..stream_req
            },
            &mut ack,
        );
        let (request, mut extension) = take_packet(&mut socket);
        assert_eq!(request.msg_id, COMMAND_TALK_CAPABILITIES);
        encryption::bc_xor(&mut extension, CHANNEL);
        let mut xml = extension;
        xml.extend_from_slice(br#"<body><TalkAbility version="1.1"><duplexList><duplex>fullDuplex</duplex></duplexList><audioStreamModeList><audioStreamMode>speaker</audioStreamMode></audioStreamModeList><audioConfigList><audioConfig><audioType>adpcm</audioType><sampleRate>16000</sampleRate><samplePrecision>16</samplePrecision><lengthPerEncoder>640</lengthPerEncoder><soundTrack>mono</soundTrack></audioConfig></audioConfigList></TalkAbility></body>"#);
        send_packet(
            &mut socket,
            PacketHeader {
                body_len: xml.len() as u32,
                status_class: make_status(BC_CLASS_MODERN_EXT, 200),
                ..request
            },
            &mut xml,
        );
        let (stop_req, _) = take_packet(&mut socket);
        assert_eq!(stop_req.msg_id, reo_proto::COMMAND_PREVIEW_STOP);
        assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
    });
    assert!(compatible(address, "viewer", &password, CHANNEL).unwrap());
    camera.join().unwrap();
}

#[test]
fn channel_zero_discovery_accepts_real_firmware_fdx_with_empty_extension() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let password = Uuid::new_v4().simple().to_string();
    let expected_password = password.clone();
    let camera = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(DEADLINE)).unwrap();
        authenticate(&mut socket, &expected_password);
        let (request, _) = take_packet(&mut socket);
        assert_eq!(request.msg_id, COMMAND_TALK_CAPABILITIES);
        assert_eq!(request.channel_id(), 0);
        let mut xml = br#"<body><TalkAbility version="1.1"><duplexList><duplex>FDX</duplex></duplexList><audioStreamModeList><audioStreamMode>followVideoStream</audioStreamMode></audioStreamModeList><audioConfigList><audioConfig><priority>0</priority><audioType>adpcm</audioType><sampleRate>16000</sampleRate><samplePrecision>16</samplePrecision><lengthPerEncoder>1024</lengthPerEncoder><soundTrack>mono</soundTrack></audioConfig></audioConfigList></TalkAbility></body>"#.to_vec();
        send_packet(
            &mut socket,
            PacketHeader {
                body_len: xml.len() as u32,
                status_class: make_status(BC_CLASS_MODERN_EXT, 200),
                extension: Some(0),
                ..request
            },
            &mut xml,
        );
        assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
    });
    assert!(compatible(address, "viewer", &password, 0).unwrap());
    camera.join().unwrap();
}

#[test]
fn probe_reports_half_duplex_mode_when_only_hdx_is_advertised() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let password = Uuid::new_v4().simple().to_string();
    let expected_password = password.clone();
    let camera = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(DEADLINE)).unwrap();
        authenticate(&mut socket, &expected_password);
        let (request, _) = take_packet(&mut socket);
        let mut xml = br#"<body><TalkAbility version="1.1"><duplexList><duplex>HDX</duplex></duplexList><audioStreamModeList><audioStreamMode>speaker</audioStreamMode></audioStreamModeList><audioConfigList><audioConfig><audioType>adpcm</audioType><sampleRate>16000</sampleRate><samplePrecision>16</samplePrecision><lengthPerEncoder>640</lengthPerEncoder><soundTrack>mono</soundTrack></audioConfig></audioConfigList></TalkAbility></body>"#.to_vec();
        send_packet(
            &mut socket,
            PacketHeader {
                body_len: xml.len() as u32,
                status_class: make_status(BC_CLASS_MODERN_EXT, 200),
                extension: Some(0),
                ..request
            },
            &mut xml,
        );
        assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
    });
    assert_eq!(
        probe(address, "viewer", &password, 0).unwrap(),
        Some(ProbedSpeakerProfile {
            duplex: crate::cameras::TalkbackDuplexMode::HalfDuplex,
            sample_rate_hz: 16_000,
        })
    );
    camera.join().unwrap();
}
