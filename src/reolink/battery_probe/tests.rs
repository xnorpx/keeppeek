use super::*;
use reo_proto::{
    COMMAND_AI_ALARM_READ, COMMAND_BATTERY_INFO, COMMAND_EMAIL_READ, COMMAND_EMAIL_TASK_READ,
    COMMAND_FIRMWARE_DETAILS, COMMAND_HA_CFG_READ, COMMAND_LOGIN, COMMAND_LOGOUT,
    COMMAND_MOTION_DETECT_READ, COMMAND_PIR_READ, COMMAND_PUSH_INFO, COMMAND_PUSH_TASK_READ,
    COMMAND_STREAM_CATALOG, COMMAND_SUPPORT, CameraIdentity, PacketHeader, auth, encryption,
    magic::{
        BC_CLASS_LEGACY, BC_CLASS_MODERN_EXT, HEADER_LEN_EXTENDED, HEADER_LEN_SHORT, make_status,
    },
};
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
};
use uuid::Uuid;

const TEST_BUFFER_BYTES: usize = 16 * 1024;
const TEST_DEADLINE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
enum HaCfgReply {
    Supported,
    EmptyBody,
    Error(u16),
}

fn take_packet(socket: &mut TcpStream) -> (PacketHeader, Vec<u8>) {
    let mut wire = [0u8; HEADER_LEN_EXTENDED];
    socket.read_exact(&mut wire[..HEADER_LEN_SHORT]).unwrap();
    let (_, len) = PacketHeader::parse(&wire).unwrap();
    socket.read_exact(&mut wire[HEADER_LEN_SHORT..len]).unwrap();
    let (header, _) = PacketHeader::parse(&wire).unwrap();
    assert!(header.body_len < TEST_BUFFER_BYTES as u32);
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
    let mut identity = CameraIdentity::default();
    identity.model.push_str("Argus 3 Pro");
    identity.firmware.push_str("v3.0.0.1");
    let len = auth::build_login_confirmation(1, &identity, &mut xml).unwrap();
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

fn serve_probe_peer(listener: TcpListener, password: String, ha_reply: HaCfgReply) {
    let (mut socket, _) = listener.accept().unwrap();
    socket.set_read_timeout(Some(TEST_DEADLINE)).unwrap();
    authenticate(&mut socket, &password);

    for _ in 0..12 {
        let (request, _) = take_packet(&mut socket);
        match request.msg_id {
            COMMAND_FIRMWARE_DETAILS => {
                let mut xml = br#"<body><DeviceInfo version="1.1"><type>Argus 3 Pro</type><hardwareVersion>BIPC_523MIX16M35C10E4MP</hardwareVersion><firmwareVersion>v3.0.0.1</firmwareVersion><itemNo>Argus3Pro</itemNo><name>FrontYard</name><buildDay>20240101</buildDay></DeviceInfo></body>"#.to_vec();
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
            }
            COMMAND_SUPPORT => {
                let mut xml = br#"<body><Support version="1.1"><ftp>0</ftp><email>1</email><item><chnID>0</chnID><ftp>2</ftp><battery>1</battery></item></Support></body>"#.to_vec();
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
            }
            COMMAND_HA_CFG_READ => send_ha_cfg_reply(&mut socket, request, ha_reply),
            COMMAND_BATTERY_INFO => {
                let mut xml = br#"<body><BatteryInfo version="1.1"><channelId>0</channelId><batteryPercent>84</batteryPercent><temperature>23</temperature><chargeStatus>1</chargeStatus></BatteryInfo></body>"#.to_vec();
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
            }
            COMMAND_STREAM_CATALOG => {
                let mut xml = br#"<body><StreamInfoList version="1.1"><StreamInfo><encodeTable><type>mainStream</type><resolution><width>2560</width><height>1440</height></resolution><defaultFramerate>15</defaultFramerate><framerateTable>15,10</framerateTable></encodeTable><encodeTable><type>subStream</type><resolution><width>640</width><height>360</height></resolution><defaultFramerate>10</defaultFramerate><framerateTable>10,7</framerateTable></encodeTable></StreamInfo></StreamInfoList></body>"#.to_vec();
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
            }
            COMMAND_PIR_READ => {
                let mut xml = br#"<body><PirInfo version="1.1"><channelId>0</channelId><enable>1</enable><sensitivity>80</sensitivity></PirInfo></body>"#.to_vec();
                send_xml_ok(&mut socket, request, &mut xml);
            }
            COMMAND_AI_ALARM_READ => {
                let mut xml = br#"<body><AiAlarm version="1.1"><channelId>0</channelId><person>1</person><vehicle>0</vehicle><dogCat>0</dogCat><face>0</face><package>0</package></AiAlarm></body>"#.to_vec();
                send_xml_ok(&mut socket, request, &mut xml);
            }
            COMMAND_MOTION_DETECT_READ => {
                let mut xml = br#"<body><MotionDetect version="1.1"><channelId>0</channelId><enable>1</enable><sensitivity>60</sensitivity></MotionDetect></body>"#.to_vec();
                send_xml_ok(&mut socket, request, &mut xml);
            }
            COMMAND_EMAIL_READ => {
                let mut xml = br#"<body><Email version="1.1"><channelId>0</channelId><enable>1</enable><smtpServer>192.168.92.193</smtpServer><smtpPort>2525</smtpPort><sender>argus@keeppeek.local</sender><ssl>0</ssl></Email></body>"#.to_vec();
                send_xml_ok(&mut socket, request, &mut xml);
            }
            COMMAND_EMAIL_TASK_READ => {
                let mut xml = br#"<body><EmailTask version="1.1"><channelId>0</channelId><enable>1</enable></EmailTask></body>"#.to_vec();
                send_xml_ok(&mut socket, request, &mut xml);
            }
            COMMAND_PUSH_INFO => {
                let mut xml = br#"<body><PushInfo version="1.1"><channelId>0</channelId><enable>1</enable></PushInfo></body>"#.to_vec();
                send_xml_ok(&mut socket, request, &mut xml);
            }
            COMMAND_PUSH_TASK_READ => {
                let mut xml = br#"<body><PushTask version="1.1"><channelId>0</channelId><enable>1</enable></PushTask></body>"#.to_vec();
                send_xml_ok(&mut socket, request, &mut xml);
            }
            other => panic!("unexpected probe command {other}"),
        }
    }

    let (logout_req, _) = take_packet(&mut socket);
    assert_eq!(logout_req.msg_id, COMMAND_LOGOUT);
}

fn send_xml_ok(socket: &mut TcpStream, request: PacketHeader, xml: &mut [u8]) {
    send_packet(
        socket,
        PacketHeader {
            body_len: xml.len() as u32,
            status_class: make_status(BC_CLASS_MODERN_EXT, 200),
            extension: Some(0),
            ..request
        },
        xml,
    );
}

fn send_ha_cfg_reply(socket: &mut TcpStream, request: PacketHeader, ha_reply: HaCfgReply) {
    match ha_reply {
        HaCfgReply::Supported => {
            let mut xml = br#"<body><HaCfg version="1.1"><enable>1</enable><url>https://user:secret@192.168.6.10:8443/hook/cam1?token=secret-tok#frag</url><verify_cert>0</verify_cert></HaCfg></body>"#.to_vec();
            send_packet(
                socket,
                PacketHeader {
                    body_len: xml.len() as u32,
                    status_class: make_status(BC_CLASS_MODERN_EXT, 200),
                    extension: Some(0),
                    ..request
                },
                &mut xml,
            );
        }
        HaCfgReply::EmptyBody => {
            send_packet(
                socket,
                PacketHeader {
                    body_len: 0,
                    status_class: make_status(BC_CLASS_MODERN_EXT, 200),
                    extension: Some(0),
                    ..request
                },
                &mut [],
            );
        }
        HaCfgReply::Error(code) => {
            send_packet(
                socket,
                PacketHeader {
                    body_len: 0,
                    status_class: make_status(BC_CLASS_MODERN_EXT, code),
                    extension: Some(0),
                    ..request
                },
                &mut [],
            );
        }
    }
}

#[test]
fn redact_webhook_url_strips_credentials_query_and_fragment() {
    assert_eq!(redact_webhook_url(""), None);
    assert_eq!(redact_webhook_url("   "), None);
    assert_eq!(
        redact_webhook_url("not a url"),
        Some(UNPARSEABLE_URL_PLACEHOLDER.to_owned())
    );
    assert_eq!(
        redact_webhook_url("http://user:pass@192.168.6.50:8081/webhook/cam?token=abc#sec"),
        Some("http://192.168.6.50:8081/webhook/cam".to_owned())
    );
}

#[test]
fn probe_handles_supported_empty_and_rejected_ha_cfg_modes() {
    for (mode, expected_supported, expected_url, expected_error) in [
        (
            HaCfgReply::Supported,
            true,
            Some("https://192.168.6.10:8443/hook/cam1".to_owned()),
            None,
        ),
        (HaCfgReply::EmptyBody, false, None, None),
        (HaCfgReply::Error(400), false, None, Some(400)),
    ] {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let password = Uuid::new_v4().simple().to_string();
        let peer_pw = password.clone();
        let peer = std::thread::spawn(move || serve_probe_peer(listener, peer_pw, mode));

        let mut options = ReolinkProbeOptions::new(
            addr.ip(),
            CameraTransport::Tcp,
            "viewer".to_owned(),
            password,
        );
        options.port = addr.port();
        let report = probe_baichuan_capabilities(&options, &Shutdown::new()).unwrap();
        peer.join().unwrap();

        assert_eq!(report.model, "Argus 3 Pro");
        assert_eq!(report.firmware, "v3.0.0.1");
        assert_eq!(
            report.device_info,
            Some(DeviceInfoReport {
                model: "Argus 3 Pro".to_owned(),
                hardware_version: "BIPC_523MIX16M35C10E4MP".to_owned(),
                firmware_version: "v3.0.0.1".to_owned(),
                item_no: "Argus3Pro".to_owned(),
                device_name: "FrontYard".to_owned(),
                build_day: "20240101".to_owned(),
                error_status: None,
            })
        );
        let support = report.support.unwrap();
        assert_eq!(support.error_status, None);
        assert_eq!(
            support.capabilities.get("ftp").map(String::as_str),
            Some("2")
        );
        assert_eq!(
            support.capabilities.get("email").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            support.capabilities.get("battery").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            report.ha_cfg,
            Some(HaCfgProbeReport {
                supported: expected_supported,
                enabled: expected_supported.then_some(true),
                verify_cert: expected_supported.then_some(false),
                url_redacted: expected_url,
                error_status: expected_error,
            })
        );
        assert_eq!(
            report.battery,
            Some(BatteryInfoReport {
                capacity: Some(84),
                temperature: Some(23),
                charging: Some(true),
                error_status: None,
            })
        );
        let catalog = report.stream_catalog.unwrap();
        assert_eq!((catalog.main_width, catalog.main_height), (2560, 1440));
        assert_eq!(catalog.main_framerates, vec![15, 10]);
        assert_eq!((catalog.sub_width, catalog.sub_height), (640, 360));
        assert_eq!(catalog.sub_framerates, vec![10, 7]);
        assert_eq!(
            report.pir,
            Some(PirReport {
                enabled: Some(true),
                sensitivity: Some(80),
                error_status: None,
            })
        );
        assert_eq!(
            report.ai_alarm,
            Some(AiAlarmReport {
                person: Some(true),
                vehicle: Some(false),
                dog_cat: Some(false),
                face: Some(false),
                package: Some(false),
                error_status: None,
            })
        );
        assert_eq!(
            report.email,
            Some(EmailReport {
                enabled: Some(true),
                smtp_server: Some("192.168.92.193".to_owned()),
                smtp_port: Some(2525),
                sender_configured: Some(true),
                ssl: Some(false),
                error_status: None,
            })
        );
        assert_eq!(
            report.email_task,
            Some(ToggleReport {
                enabled: Some(true),
                error_status: None,
            })
        );
    }
}
