//! End-to-end in-process HAP controller integration tests for KeepPeek HomeKit export.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use hap_video::{
    crypto,
    model::iids,
    rtp::parse_rtcp_packet,
    srtp::{SrtcpSession, SrtpSession},
    tlv8::{Tlv8Map, Tlv8Writer},
};
use keeppeek::{
    homekit::{
        HomeKitAccessoryState, HomeKitCameraTarget, HomeKitService,
        config::{CameraHomeKitConfig, HomeKitConfig},
        connection::SnapshotError,
        mdns::SentMdnsPacket,
    },
    keeppeek::StreamKind,
    privacy::PrivacyRegistry,
    shutdown::Shutdown,
    storage::VideoCodec,
    webrtc::{Source, WebRtc},
};
use sha2::{Digest as _, Sha512};
use std::{
    io::{Read as _, Write as _},
    net::{IpAddr, SocketAddr, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const MODULUS_BYTES: &[u8; 384] = include_bytes!("../crates/hap-video/src/srp_3072.bin");
const SRP_LIMBS: usize = 48;
const SRP_GENERATOR: u8 = 5;
const SRP_USERNAME: &[u8] = b"Pair-Setup";

const TLV_METHOD: u8 = 0x00;
const TLV_IDENTIFIER: u8 = 0x01;
const TLV_SALT: u8 = 0x02;
const TLV_PUBLIC_KEY: u8 = 0x03;
const TLV_PROOF: u8 = 0x04;
const TLV_ENCRYPTED_DATA: u8 = 0x05;
const TLV_STATE: u8 = 0x06;
const TLV_ERROR: u8 = 0x07;
const TLV_SIGNATURE: u8 = 0x0a;
const TLV_PERMISSIONS: u8 = 0x0b;

const ACCESSORY_READ_INFO: &[u8] = b"Control-Read-Encryption-Key";
const ACCESSORY_WRITE_INFO: &[u8] = b"Control-Write-Encryption-Key";
const CONTROL_SALT: &[u8] = b"Control-Salt";

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }

    fn db_path(&self) -> PathBuf {
        self.path.join("homekit.db")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn allocate_free_port_pool() -> (u16, u16) {
    // Use an unclamped single ephemeral port so parallel test processes on Windows (whose
    // ephemeral range 49152..=65535 previously clamped >= 60_000 to 60_000) never collide.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    assert!(port >= 1024, "ephemeral port {port} below MIN_HOMEKIT_PORT");
    (port, port)
}

fn running_camera_port(cameras: &[keeppeek::homekit::HomeKitCameraStatus]) -> u16 {
    let cam = &cameras[0];
    assert_eq!(
        cam.state,
        HomeKitAccessoryState::Running,
        "HomeKit camera failed to start on port {:?}: {:?}",
        cam.port,
        cam.last_error
    );
    cam.port.unwrap()
}

fn camera_target(profile_identity: &str, ip: &str, name: &str) -> HomeKitCameraTarget {
    HomeKitCameraTarget {
        profile_identity: profile_identity.to_owned(),
        camera_id: ip.to_owned(),
        camera_ip: ip.parse().unwrap(),
        camera_name: name.to_owned(),
        manufacturer: "KeepPeek".to_owned(),
        model: "TestCam".to_owned(),
        serial_number: format!("SN-{profile_identity}"),
        firmware_revision: "1.0.0".to_owned(),
    }
}

fn sample_jpeg_bytes() -> Vec<u8> {
    let img = image::RgbImage::from_fn(320, 240, |x, y| {
        image::Rgb([(x & 0xff) as u8, (y & 0xff) as u8, 0x80])
    });
    let mut out = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut out);
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut cursor, image::ImageFormat::Jpeg)
        .unwrap();
    out
}

fn avcc_from_nals(nals: &[&[u8]]) -> Bytes {
    let mut out = Vec::new();
    for nal in nals {
        out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
        out.extend_from_slice(nal);
    }
    Bytes::from(out)
}

fn drain_mdns_packets(
    rx: &crossbeam_channel::Receiver<SentMdnsPacket>,
    wait: Duration,
) -> Vec<SentMdnsPacket> {
    let deadline = Instant::now() + wait;
    let mut packets = Vec::new();
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(pkt) => packets.push(pkt),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if !packets.is_empty() {
                    break;
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    packets
}

fn mdns_contains_txt(packets: &[SentMdnsPacket], needle: &[u8]) -> bool {
    packets
        .iter()
        .any(|pkt| pkt.payload.windows(needle.len()).any(|w| w == needle))
}

#[derive(Debug)]
struct HttpResponse {
    is_event: bool,
    status_code: u16,
    content_type: Option<String>,
    body: Vec<u8>,
}

struct ControllerTransport {
    stream: TcpStream,
    tx_key: Option<[u8; 32]>,
    rx_key: Option<[u8; 32]>,
    tx_counter: u64,
    rx_counter: u64,
    cipher_buf: Vec<u8>,
    plain_buf: Vec<u8>,
}

impl ControllerTransport {
    fn connect(port: u16) -> Self {
        let stream = TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.set_nodelay(true).unwrap();
        Self {
            stream,
            tx_key: None,
            rx_key: None,
            tx_counter: 0,
            rx_counter: 0,
            cipher_buf: Vec::new(),
            plain_buf: Vec::new(),
        }
    }

    fn enable_encryption(&mut self, shared_secret: &[u8; 32]) {
        let tx = crypto::derive::<32>(shared_secret, CONTROL_SALT, ACCESSORY_WRITE_INFO).unwrap();
        let rx = crypto::derive::<32>(shared_secret, CONTROL_SALT, ACCESSORY_READ_INFO).unwrap();
        self.tx_key = Some(*tx);
        self.rx_key = Some(*rx);
        self.tx_counter = 0;
        self.rx_counter = 0;
    }

    fn send_request(
        &mut self,
        method: &str,
        target: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> std::io::Result<HttpResponse> {
        let mut raw = format!("{method} {target} HTTP/1.1\r\nHost: keeppeek.local\r\n");
        if let Some(ct) = content_type {
            raw.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        if !body.is_empty() || method != "GET" {
            raw.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        raw.push_str("\r\n");
        let mut plaintext = raw.into_bytes();
        plaintext.extend_from_slice(body);
        self.write_bytes(&plaintext)?;
        self.read_message()
    }

    fn write_bytes(&mut self, plaintext: &[u8]) -> std::io::Result<()> {
        let Some(tx_key) = self.tx_key else {
            self.stream.write_all(plaintext)?;
            return self.stream.flush();
        };
        for chunk in plaintext.chunks(1024) {
            let aad = (chunk.len() as u16).to_le_bytes();
            let nonce = crypto::counter_nonce(self.tx_counter);
            self.tx_counter += 1;
            let sealed = crypto::seal(&tx_key, &nonce, &aad, chunk).unwrap();
            self.stream.write_all(&aad)?;
            self.stream.write_all(&sealed)?;
        }
        self.stream.flush()
    }

    fn read_message(&mut self) -> std::io::Result<HttpResponse> {
        loop {
            if let Some(parsed) = try_parse_response(&mut self.plain_buf) {
                return Ok(parsed);
            }
            let mut chunk = [0_u8; 4096];
            let n = self.stream.read(&mut chunk)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "connection closed by accessory",
                ));
            }
            if let Some(rx_key) = self.rx_key {
                self.cipher_buf.extend_from_slice(&chunk[..n]);
                loop {
                    if self.cipher_buf.len() < 2 {
                        break;
                    }
                    let len = u16::from_le_bytes([self.cipher_buf[0], self.cipher_buf[1]]) as usize;
                    let total = 2 + len + 16;
                    if self.cipher_buf.len() < total {
                        break;
                    }
                    let nonce = crypto::counter_nonce(self.rx_counter);
                    self.rx_counter += 1;
                    let plain = crypto::open(
                        &rx_key,
                        &nonce,
                        &self.cipher_buf[..2],
                        &self.cipher_buf[2..total],
                    )
                    .map_err(|_| {
                        std::io::Error::new(std::io::ErrorKind::InvalidData, "HAP decrypt failed")
                    })?;
                    self.cipher_buf.drain(..total);
                    self.plain_buf.extend_from_slice(&plain);
                }
            } else {
                self.plain_buf.extend_from_slice(&chunk[..n]);
            }
        }
    }

    fn pair_setup(
        &mut self,
        setup_code: &str,
        controller_id: &[u8],
        controller_seed: &[u8; 32],
    ) -> [u8; 32] {
        // M1
        let mut m1 = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut m1);
            w.push_u8(TLV_STATE, 1);
            w.push_u8(TLV_METHOD, 0);
        }
        let r2 = self
            .send_request("POST", "/pair-setup", Some("application/pairing+tlv8"), &m1)
            .unwrap();
        assert_eq!(r2.status_code, 200);
        let m2 = Tlv8Map::parse_bounded(&r2.body, 4096, 32).unwrap();
        assert_eq!(m2.get_u8(TLV_STATE).unwrap(), Some(2));
        assert_eq!(m2.get_u8(TLV_ERROR).unwrap(), None);
        let salt: [u8; 16] = m2
            .get_unique(TLV_SALT)
            .unwrap()
            .unwrap()
            .try_into()
            .unwrap();
        let accessory_srp_pub = m2.get_unique(TLV_PUBLIC_KEY).unwrap().unwrap();

        let (ctrl_pub, ctrl_proof, srp_session_key) =
            srp_controller_exchange(setup_code.as_bytes(), &salt, &[0x37; 32], accessory_srp_pub);

        // M3
        let mut m3 = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut m3);
            w.push_u8(TLV_STATE, 3);
            w.push(TLV_PUBLIC_KEY, &ctrl_pub);
            w.push(TLV_PROOF, &ctrl_proof);
        }
        let r4 = self
            .send_request("POST", "/pair-setup", Some("application/pairing+tlv8"), &m3)
            .unwrap();
        assert_eq!(r4.status_code, 200);
        let m4 = Tlv8Map::parse_bounded(&r4.body, 4096, 32).unwrap();
        assert_eq!(m4.get_u8(TLV_STATE).unwrap(), Some(4));
        assert_eq!(m4.get_u8(TLV_ERROR).unwrap(), None);

        // M5
        let controller_x = crypto::derive::<32>(
            &srp_session_key,
            b"Pair-Setup-Controller-Sign-Salt",
            b"Pair-Setup-Controller-Sign-Info",
        )
        .unwrap();
        let controller_ltpk = crypto::ed25519_public_key(controller_seed).unwrap();
        let mut signed = Vec::new();
        signed.extend_from_slice(&*controller_x);
        signed.extend_from_slice(controller_id);
        signed.extend_from_slice(&controller_ltpk);
        let signature = crypto::ed25519_sign(controller_seed, &signed).unwrap();

        let mut sub_tlv = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut sub_tlv);
            w.push(TLV_IDENTIFIER, controller_id);
            w.push(TLV_PUBLIC_KEY, &controller_ltpk);
            w.push(TLV_SIGNATURE, &signature);
        }
        let enc_key = crypto::derive::<32>(
            &srp_session_key,
            b"Pair-Setup-Encrypt-Salt",
            b"Pair-Setup-Encrypt-Info",
        )
        .unwrap();
        let encrypted =
            crypto::seal(&enc_key, &crypto::label_nonce(b"PS-Msg05"), &[], &sub_tlv).unwrap();

        let mut m5 = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut m5);
            w.push_u8(TLV_STATE, 5);
            w.push(TLV_ENCRYPTED_DATA, &encrypted);
        }
        let r6 = self
            .send_request("POST", "/pair-setup", Some("application/pairing+tlv8"), &m5)
            .unwrap();
        assert_eq!(r6.status_code, 200);
        let m6 = Tlv8Map::parse_bounded(&r6.body, 4096, 32).unwrap();
        assert_eq!(m6.get_u8(TLV_STATE).unwrap(), Some(6));
        assert_eq!(m6.get_u8(TLV_ERROR).unwrap(), None);

        let dec_m6 = crypto::open(
            &enc_key,
            &crypto::label_nonce(b"PS-Msg06"),
            &[],
            m6.get_unique(TLV_ENCRYPTED_DATA).unwrap().unwrap(),
        )
        .unwrap();
        let acc_tlv = Tlv8Map::parse_bounded(&dec_m6, 4096, 16).unwrap();
        let accessory_ltpk: [u8; 32] = acc_tlv
            .get_unique(TLV_PUBLIC_KEY)
            .unwrap()
            .unwrap()
            .try_into()
            .unwrap();
        accessory_ltpk
    }

    fn pair_verify(
        &mut self,
        controller_id: &[u8],
        controller_seed: &[u8; 32],
        ephemeral_secret: [u8; 32],
    ) -> Result<(), u8> {
        let ctrl_ephemeral_pub = crypto::x25519_public_key(&ephemeral_secret).unwrap();
        let mut m1 = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut m1);
            w.push_u8(TLV_STATE, 1);
            w.push(TLV_PUBLIC_KEY, &ctrl_ephemeral_pub);
        }
        let r2 = self
            .send_request(
                "POST",
                "/pair-verify",
                Some("application/pairing+tlv8"),
                &m1,
            )
            .unwrap();
        assert_eq!(r2.status_code, 200);
        let m2 = Tlv8Map::parse_bounded(&r2.body, 4096, 32).unwrap();
        if let Some(err) = m2.get_u8(TLV_ERROR).unwrap() {
            return Err(err);
        }
        let acc_ephemeral_pub: [u8; 32] = m2
            .get_unique(TLV_PUBLIC_KEY)
            .unwrap()
            .unwrap()
            .try_into()
            .unwrap();
        let shared_secret =
            crypto::x25519_diffie_hellman(&ephemeral_secret, &acc_ephemeral_pub).unwrap();
        let pv_key = crypto::derive::<32>(
            &*shared_secret,
            b"Pair-Verify-Encrypt-Salt",
            b"Pair-Verify-Encrypt-Info",
        )
        .unwrap();

        let mut signed = Vec::new();
        signed.extend_from_slice(&ctrl_ephemeral_pub);
        signed.extend_from_slice(controller_id);
        signed.extend_from_slice(&acc_ephemeral_pub);
        let signature = crypto::ed25519_sign(controller_seed, &signed).unwrap();

        let mut sub_tlv = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut sub_tlv);
            w.push(TLV_IDENTIFIER, controller_id);
            w.push(TLV_SIGNATURE, &signature);
        }
        let encrypted =
            crypto::seal(&pv_key, &crypto::label_nonce(b"PV-Msg03"), &[], &sub_tlv).unwrap();
        let mut m3 = Vec::new();
        {
            let mut w = Tlv8Writer::new(&mut m3);
            w.push_u8(TLV_STATE, 3);
            w.push(TLV_ENCRYPTED_DATA, &encrypted);
        }
        let r4 = self
            .send_request(
                "POST",
                "/pair-verify",
                Some("application/pairing+tlv8"),
                &m3,
            )
            .unwrap();
        assert_eq!(r4.status_code, 200);
        let m4 = Tlv8Map::parse_bounded(&r4.body, 4096, 32).unwrap();
        if let Some(err) = m4.get_u8(TLV_ERROR).unwrap() {
            return Err(err);
        }
        assert_eq!(m4.get_u8(TLV_STATE).unwrap(), Some(4));
        self.enable_encryption(&shared_secret);
        Ok(())
    }
}

fn try_parse_response(buf: &mut Vec<u8>) -> Option<HttpResponse> {
    let header_end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_str = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines.next()?;
    let is_event = status_line.starts_with("EVENT/1.0 ");
    let status_code = status_line.split_whitespace().nth(1)?.parse::<u16>().ok()?;
    let mut content_length = 0_usize;
    let mut content_type = None;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = val.trim().parse::<usize>().ok()?;
            } else if name.eq_ignore_ascii_case("content-type") {
                content_type = Some(val.trim().to_owned());
            }
        }
    }
    let total = header_end + 4 + content_length;
    if buf.len() < total {
        return None;
    }
    let body = buf[header_end + 4..total].to_vec();
    buf.drain(..total);
    Some(HttpResponse {
        is_event,
        status_code,
        content_type,
        body,
    })
}

fn build_setup_endpoints_tlv(
    session_id: [u8; 16],
    ctrl_ip: IpAddr,
    video_port: u16,
    audio_port: u16,
    video_srtp: ([u8; 16], [u8; 14]),
    audio_srtp: ([u8; 16], [u8; 14]),
) -> Vec<u8> {
    let mut address = Vec::new();
    {
        let mut w = Tlv8Writer::new(&mut address);
        w.push_u8(1, u8::from(ctrl_ip.is_ipv6()));
        w.push_str(2, &ctrl_ip.to_string());
        w.push_u16(3, video_port);
        w.push_u16(4, audio_port);
    }
    let encode_srtp = |key: &[u8; 16], salt: &[u8; 14]| {
        let mut out = Vec::new();
        let mut w = Tlv8Writer::new(&mut out);
        w.push_u8(1, 0);
        w.push(2, key);
        w.push(3, salt);
        out
    };
    let mut tlv = Vec::new();
    {
        let mut w = Tlv8Writer::new(&mut tlv);
        w.push(1, &session_id);
        w.push(3, &address);
        w.push(4, &encode_srtp(&video_srtp.0, &video_srtp.1));
        w.push(5, &encode_srtp(&audio_srtp.0, &audio_srtp.1));
    }
    tlv
}

fn build_selected_stream_tlv(
    session_id: [u8; 16],
    command: u8,
    include_video: bool,
    width: u16,
    height: u16,
    fps: u8,
    payload_type: u8,
) -> Vec<u8> {
    let mut control = Vec::new();
    {
        let mut w = Tlv8Writer::new(&mut control);
        w.push(1, &session_id);
        w.push_u8(2, command);
    }
    let mut root = Vec::new();
    let mut w = Tlv8Writer::new(&mut root);
    w.push(1, &control);
    if include_video {
        let mut codec_params = Vec::new();
        {
            let mut cw = Tlv8Writer::new(&mut codec_params);
            cw.push_u8(1, 1); // Main
            cw.push_u8(2, 2); // Level 4.0
            cw.push_u8(3, 0); // Non-interleaved
        }
        let mut attrs = Vec::new();
        {
            let mut aw = Tlv8Writer::new(&mut attrs);
            aw.push_u16(1, width);
            aw.push_u16(2, height);
            aw.push_u8(3, fps);
        }
        let mut rtp = Vec::new();
        {
            let mut rw = Tlv8Writer::new(&mut rtp);
            rw.push_u8(1, payload_type);
            rw.push_u32(2, 0x1122_3344);
            rw.push_u16(3, 1_500);
            rw.push(4, &0.5_f32.to_le_bytes());
            rw.push_u16(5, 1_378);
        }
        let mut video = Vec::new();
        {
            let mut vw = Tlv8Writer::new(&mut video);
            vw.push_u8(1, 0); // H.264
            vw.push(2, &codec_params);
            vw.push(3, &attrs);
            vw.push(4, &rtp);
        }
        w.push(2, &video);
    }
    root
}

fn start_test_service(
    db_path: &Path,
    config: HomeKitConfig,
    targets: Vec<HomeKitCameraTarget>,
    webrtc: WebRtc,
    snapshot_available: Arc<AtomicBool>,
    shutdown: Shutdown,
) -> HomeKitService {
    let jpeg = sample_jpeg_bytes();
    HomeKitService::start_with_offline_mdns(
        db_path,
        config,
        targets,
        webrtc,
        Arc::new(PrivacyRegistry::default()),
        Arc::new(move |_camera_id, _w, _h| {
            if snapshot_available.load(Ordering::Acquire) {
                Ok(jpeg.clone())
            } else {
                Err(SnapshotError::Unavailable)
            }
        }),
        shutdown,
    )
    .unwrap()
}

#[test]
fn disabled_by_default_exports_nothing_and_only_opted_in_camera_starts() {
    let tmp = TempDir::new("hk-disabled");
    let shutdown = Shutdown::new();
    let targets = vec![
        camera_target(
            "00000000-0000-4000-8000-000000000001",
            "192.0.2.11",
            "Front",
        ),
        camera_target("00000000-0000-4000-8000-000000000002", "192.0.2.12", "Back"),
    ];
    let service = start_test_service(
        &tmp.db_path(),
        HomeKitConfig::default(),
        targets,
        WebRtc::default(),
        Arc::new(AtomicBool::new(true)),
        shutdown.clone(),
    );
    let handle = service.handle();

    assert!(service.take_offline_mdns_rx().is_none());
    let status = handle.status();
    assert!(!status.enabled);
    assert_eq!(status.cameras.len(), 2);
    assert!(
        status
            .cameras
            .iter()
            .all(|cam| cam.state == HomeKitAccessoryState::Disabled && cam.port.is_none())
    );

    // Enable globally and opt in ONLY camera 1.
    let (port_start, port_end) = allocate_free_port_pool();
    let mut next_cfg = HomeKitConfig {
        enabled: true,
        bind: "127.0.0.1".to_owned(),
        port_start,
        port_end,
        ..HomeKitConfig::default()
    };
    next_cfg.cameras.insert(
        "00000000-0000-4000-8000-000000000001".to_owned(),
        CameraHomeKitConfig {
            enabled: true,
            ..CameraHomeKitConfig::default()
        },
    );
    handle.apply_config(next_cfg, None).unwrap();

    let updated = handle.status();
    assert!(updated.enabled);
    assert!(updated.mdns_healthy);
    let cam1 = updated
        .cameras
        .iter()
        .find(|c| c.profile_identity.ends_with("0001"))
        .unwrap();
    let cam2 = updated
        .cameras
        .iter()
        .find(|c| c.profile_identity.ends_with("0002"))
        .unwrap();
    assert_eq!(cam1.state, HomeKitAccessoryState::Running);
    let cam1_port = cam1.port.unwrap();
    assert_eq!(cam2.state, HomeKitAccessoryState::Disabled);
    assert!(cam2.port.is_none());

    // Shutdown cleanly closes listener so connecting fails.
    service.shutdown();
    shutdown.cancel();
    assert!(TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], cam1_port))).is_err());
}

#[test]
fn full_hap_lifecycle_pairing_events_snapshots_restart_pairings_and_factory_reset() {
    let tmp = TempDir::new("hk-lifecycle");
    let shutdown = Shutdown::new();
    let profile_id = "00000000-0000-4000-8000-000000000010";
    let camera_ip: IpAddr = "192.0.2.20".parse().unwrap();
    let (port_start, port_end) = allocate_free_port_pool();

    let mut cfg = HomeKitConfig {
        enabled: true,
        bind: "127.0.0.1".to_owned(),
        port_start,
        port_end,
        ..HomeKitConfig::default()
    };
    cfg.cameras.insert(
        profile_id.to_owned(),
        CameraHomeKitConfig {
            enabled: true,
            name: Some("Driveway".to_owned()),
            ..CameraHomeKitConfig::default()
        },
    );

    let snapshot_ok = Arc::new(AtomicBool::new(true));
    let targets = vec![camera_target(profile_id, "192.0.2.20", "Driveway")];
    let service = start_test_service(
        &tmp.db_path(),
        cfg.clone(),
        targets.clone(),
        WebRtc::default(),
        Arc::clone(&snapshot_ok),
        shutdown.clone(),
    );
    let handle = service.handle();
    let mdns_rx = service.take_offline_mdns_rx().unwrap();

    let initial_mdns = drain_mdns_packets(&mdns_rx, Duration::from_millis(200));
    assert!(mdns_contains_txt(&initial_mdns, b"sf=1"));

    let port = running_camera_port(&handle.status().cameras);
    let revealed = handle.reveal_setup_payload(profile_id).unwrap();
    assert!(!revealed.paired);
    assert!(revealed.setup_uri.starts_with("X-HM://"));
    assert!(revealed.qr_svg.starts_with("<svg "));

    // Unverified access to /accessories must be rejected with 470.
    let mut unverified = ControllerTransport::connect(port);
    let unauth = unverified
        .send_request("GET", "/accessories", None, &[])
        .unwrap();
    assert_eq!(unauth.status_code, 470);
    drop(unverified);

    // Pair Setup (M1-M6) -> mDNS immediately updates to sf=0.
    let admin_id = b"admin-controller-1";
    let admin_seed = [0x41_u8; 32];
    let mut c1 = ControllerTransport::connect(port);
    let _acc_ltpk = c1.pair_setup(&revealed.setup_code, admin_id, &admin_seed);
    let after_pair_mdns = drain_mdns_packets(&mdns_rx, Duration::from_millis(250));
    assert!(mdns_contains_txt(&after_pair_mdns, b"sf=0"));
    assert!(handle.status().cameras[0].paired);

    // Pair Verify (M1-M4) -> encrypted GET /accessories & PUT /characteristics.
    c1.pair_verify(admin_id, &admin_seed, [0x51_u8; 32])
        .unwrap();
    let acc_resp = c1.send_request("GET", "/accessories", None, &[]).unwrap();
    assert_eq!(acc_resp.status_code, 200);
    let acc_json: serde_json::Value = serde_json::from_slice(&acc_resp.body).unwrap();
    assert_eq!(acc_json["accessories"][0]["aid"], 1);
    assert_eq!(
        acc_json["accessories"][0]["services"]
            .as_array()
            .unwrap()
            .len(),
        6
    );

    // Ordinary PUT /characteristics returns 204 No Content.
    let put_204 = c1
        .send_request(
            "PUT",
            "/characteristics",
            Some("application/hap+json"),
            br#"{"characteristics":[{"aid":1,"iid":52,"value":true}]}"#,
        )
        .unwrap();
    assert_eq!(put_204.status_code, 204);

    // GET /characteristics with an invalid IID returns 207 Multi-Status + meta/perms/type/ev.
    let get_207 = c1
        .send_request(
            "GET",
            "/characteristics?id=1.41,1.9999&meta=1&perms=1&type=1&ev=1",
            None,
            &[],
        )
        .unwrap();
    assert_eq!(get_207.status_code, 207);
    let get_json: serde_json::Value = serde_json::from_slice(&get_207.body).unwrap();
    assert_eq!(get_json["characteristics"][0]["status"], 0);
    assert_eq!(get_json["characteristics"][0]["format"], "bool");
    assert_eq!(get_json["characteristics"][1]["status"], -70409);

    // Subscribe to MotionDetected (1.41) events and verify EVENT/1.0 200 OK delivery.
    let sub_resp = c1
        .send_request(
            "PUT",
            "/characteristics",
            Some("application/hap+json"),
            br#"{"characteristics":[{"aid":1,"iid":41,"ev":true}]}"#,
        )
        .unwrap();
    assert_eq!(sub_resp.status_code, 204);

    handle.handle_motion_event(camera_ip, true);
    let evt_true = c1.read_message().unwrap();
    assert!(evt_true.is_event);
    assert_eq!(evt_true.status_code, 200);
    let evt_true_json: serde_json::Value = serde_json::from_slice(&evt_true.body).unwrap();
    assert_eq!(
        evt_true_json["characteristics"][0]["iid"],
        iids::MOTION_DETECTED
    );
    assert_eq!(evt_true_json["characteristics"][0]["value"], true);

    handle.handle_motion_event(camera_ip, false);
    let evt_false = c1.read_message().unwrap();
    assert!(evt_false.is_event);
    let evt_false_json: serde_json::Value = serde_json::from_slice(&evt_false.body).unwrap();
    assert_eq!(evt_false_json["characteristics"][0]["value"], false);

    // /resource returns real JPEG when available, and 503 when unavailable (never black placeholder).
    let snap_ok = c1
        .send_request(
            "POST",
            "/resource",
            Some("application/hap+json"),
            br#"{"resource-type":"image","image-width":640,"image-height":360}"#,
        )
        .unwrap();
    assert_eq!(snap_ok.status_code, 200);
    assert_eq!(snap_ok.content_type.as_deref(), Some("image/jpeg"));
    assert!(snap_ok.body.starts_with(&[0xFF, 0xD8]));

    snapshot_ok.store(false, Ordering::Release);
    let snap_err = c1
        .send_request(
            "POST",
            "/resource",
            Some("application/hap+json"),
            br#"{"resource-type":"image","image-width":640,"image-height":360}"#,
        )
        .unwrap();
    assert_eq!(snap_err.status_code, 503);
    assert!(snap_err.body.is_empty());

    // /pairings: admin adds non-admin C2, verifies LTPK mismatch error, non-admin rejection, and live disconnect on removal.
    let c2_id = b"guest-controller-2";
    let c2_seed = [0x42_u8; 32];
    let c2_ltpk = crypto::ed25519_public_key(&c2_seed).unwrap();
    let add_c2 = encode_pairings_add(c2_id, &c2_ltpk, 0);
    let add_resp = c1
        .send_request(
            "POST",
            "/pairings",
            Some("application/pairing+tlv8"),
            &add_c2,
        )
        .unwrap();
    let add_tlv = Tlv8Map::parse_bounded(&add_resp.body, 512, 16).unwrap();
    assert_eq!(add_tlv.get_u8(TLV_ERROR).unwrap(), None);

    // LTPK mismatch for existing C2 returns ERROR_AUTHENTICATION (0x02).
    let bad_c2_add = encode_pairings_add(c2_id, &[0x99; 32], 0);
    let bad_add_resp = c1
        .send_request(
            "POST",
            "/pairings",
            Some("application/pairing+tlv8"),
            &bad_c2_add,
        )
        .unwrap();
    let bad_add_tlv = Tlv8Map::parse_bounded(&bad_add_resp.body, 512, 16).unwrap();
    assert_eq!(bad_add_tlv.get_u8(TLV_ERROR).unwrap(), Some(0x02));

    // List pairings returns both C1 and C2.
    let list_req = encode_pairings_list();
    let list_resp = c1
        .send_request(
            "POST",
            "/pairings",
            Some("application/pairing+tlv8"),
            &list_req,
        )
        .unwrap();
    let list_tlv = Tlv8Map::parse_bounded(&list_resp.body, 2048, 32).unwrap();
    assert_eq!(list_tlv.split_delimited().len(), 2);

    // C2 connects via Pair Verify; non-admin /pairings list is rejected with ERROR_AUTHENTICATION.
    let mut c2 = ControllerTransport::connect(port);
    c2.pair_verify(c2_id, &c2_seed, [0x52_u8; 32]).unwrap();
    let c2_list_resp = c2
        .send_request(
            "POST",
            "/pairings",
            Some("application/pairing+tlv8"),
            &list_req,
        )
        .unwrap();
    let c2_list_tlv = Tlv8Map::parse_bounded(&c2_list_resp.body, 512, 16).unwrap();
    assert_eq!(c2_list_tlv.get_u8(TLV_ERROR).unwrap(), Some(0x02));

    // Admin removes C2 -> C2's active TCP connection is terminated immediately.
    let rem_c2 = encode_pairings_remove(c2_id);
    let rem_resp = c1
        .send_request(
            "POST",
            "/pairings",
            Some("application/pairing+tlv8"),
            &rem_c2,
        )
        .unwrap();
    assert_eq!(
        Tlv8Map::parse_bounded(&rem_resp.body, 512, 16)
            .unwrap()
            .get_u8(TLV_ERROR)
            .unwrap(),
        None
    );
    assert!(c2.send_request("GET", "/accessories", None, &[]).is_err());
    drop(c2);
    drop(c1);

    // Service restart preserves identity, port, and pairings -> Pair Verify succeeds without re-pairing.
    service.shutdown();
    let service2 = start_test_service(
        &tmp.db_path(),
        cfg,
        targets,
        WebRtc::default(),
        snapshot_ok,
        shutdown.clone(),
    );
    let handle2 = service2.handle();
    let mdns_rx2 = service2.take_offline_mdns_rx().unwrap();
    assert_eq!(running_camera_port(&handle2.status().cameras), port);

    let mut c1_reconnected = ControllerTransport::connect(port);
    c1_reconnected
        .pair_verify(admin_id, &admin_seed, [0x53_u8; 32])
        .unwrap();
    let acc_after_restart = c1_reconnected
        .send_request("GET", "/accessories", None, &[])
        .unwrap();
    assert_eq!(acc_after_restart.status_code, 200);

    // Add guest C3, then remove final admin C1 -> clears all pairings and restores mDNS sf=1.
    let c3_id = b"guest-controller-3";
    let c3_seed = [0x43_u8; 32];
    let c3_ltpk = crypto::ed25519_public_key(&c3_seed).unwrap();
    c1_reconnected
        .send_request(
            "POST",
            "/pairings",
            Some("application/pairing+tlv8"),
            &encode_pairings_add(c3_id, &c3_ltpk, 0),
        )
        .unwrap();
    let mut c3 = ControllerTransport::connect(port);
    c3.pair_verify(c3_id, &c3_seed, [0x54_u8; 32]).unwrap();

    let _ = drain_mdns_packets(&mdns_rx2, Duration::from_millis(50));
    let rem_admin_resp = c1_reconnected
        .send_request(
            "POST",
            "/pairings",
            Some("application/pairing+tlv8"),
            &encode_pairings_remove(admin_id),
        )
        .unwrap();
    assert_eq!(
        Tlv8Map::parse_bounded(&rem_admin_resp.body, 512, 16)
            .unwrap()
            .get_u8(TLV_ERROR)
            .unwrap(),
        None
    );
    let sf1_mdns = drain_mdns_packets(&mdns_rx2, Duration::from_millis(300));
    assert!(mdns_contains_txt(&sf1_mdns, b"sf=1"));
    assert!(!handle2.status().cameras[0].paired);
    assert_eq!(handle2.status().cameras[0].pairing_count, 0);
    assert!(c3.send_request("GET", "/accessories", None, &[]).is_err());
    drop(c3);
    drop(c1_reconnected);

    // Re-pair, then test factory reset: disconnects active connection & rotates setup code.
    let old_code = handle2.reveal_setup_payload(profile_id).unwrap().setup_code;
    let mut c4 = ControllerTransport::connect(port);
    let _ = c4.pair_setup(&old_code, admin_id, &admin_seed);
    c4.pair_verify(admin_id, &admin_seed, [0x55_u8; 32])
        .unwrap();
    assert!(handle2.status().cameras[0].paired);

    handle2.reset_pairings(profile_id).unwrap();
    assert!(!handle2.status().cameras[0].paired);
    let new_code = handle2.reveal_setup_payload(profile_id).unwrap().setup_code;
    assert_ne!(new_code, old_code);
    assert!(c4.send_request("GET", "/accessories", None, &[]).is_err());

    // Old controller cannot Pair Verify after factory reset.
    let mut c4_retry = ControllerTransport::connect(port);
    assert_eq!(
        c4_retry.pair_verify(admin_id, &admin_seed, [0x56_u8; 32]),
        Err(0x02)
    );

    service2.shutdown();
    shutdown.cancel();
    assert!(TcpStream::connect(SocketAddr::from(([127, 0, 0, 1], port))).is_err());
}

#[test]
fn legacy_rtp_srtp_streaming_delivers_stap_a_idr_rtcp_sr_and_preserves_state_across_suspend_resume()
{
    let tmp = TempDir::new("hk-rtp");
    let shutdown = Shutdown::new();
    let profile_id = "00000000-0000-4000-8000-000000000020";
    let camera_ip: IpAddr = "192.0.2.30".parse().unwrap();
    let (port_start, port_end) = allocate_free_port_pool();

    let mut cfg = HomeKitConfig {
        enabled: true,
        bind: "127.0.0.1".to_owned(),
        port_start,
        port_end,
        ..HomeKitConfig::default()
    };
    cfg.cameras.insert(
        profile_id.to_owned(),
        CameraHomeKitConfig {
            enabled: true,
            audio_enabled: false,
            ..CameraHomeKitConfig::default()
        },
    );

    let webrtc = WebRtc::default();
    let publisher = webrtc.live();
    let source = Source {
        camera_ip,
        stream: StreamKind::Main,
    };

    // Publish an initial H.264 AVCC keyframe (SPS + PPS + IDR) into KeepPeek's shared Publisher.
    let sps = [0x67, 0x42, 0xE0, 0x1F, 0x9A, 0x74];
    let pps = [0x68, 0xCE, 0x38, 0x80];
    let idr = [0x65, 0x88, 0x84, 0x21, 0xAA, 0xBB, 0xCC, 0xDD];
    let t0 = Instant::now();
    publisher.publish(
        source,
        VideoCodec::H264,
        true,
        t0,
        Some(Duration::from_millis(0)),
        avcc_from_nals(&[&sps, &pps, &idr]),
    );

    let service = start_test_service(
        &tmp.db_path(),
        cfg,
        vec![camera_target(profile_id, "192.0.2.30", "Patio")],
        webrtc,
        Arc::new(AtomicBool::new(true)),
        shutdown.clone(),
    );
    let handle = service.handle();
    let port = running_camera_port(&handle.status().cameras);
    let setup_code = handle.reveal_setup_payload(profile_id).unwrap().setup_code;

    let admin_id = b"rtp-controller";
    let admin_seed = [0x61_u8; 32];
    let mut ctrl = ControllerTransport::connect(port);
    let _ = ctrl.pair_setup(&setup_code, admin_id, &admin_seed);
    ctrl.pair_verify(admin_id, &admin_seed, [0x62_u8; 32])
        .unwrap();

    // Bind controller video & audio UDP sockets on loopback.
    let ctrl_video_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    ctrl_video_udp
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let ctrl_video_port = ctrl_video_udp.local_addr().unwrap().port();
    let ctrl_audio_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    let ctrl_audio_port = ctrl_audio_udp.local_addr().unwrap().port();

    // SetupEndpoints with r: true -> 207 Multi-Status containing accessory SRTP keys & SSRC.
    let session_id = [0x77_u8; 16];
    let setup_tlv = build_setup_endpoints_tlv(
        session_id,
        IpAddr::from([127, 0, 0, 1]),
        ctrl_video_port,
        ctrl_audio_port,
        ([0x11; 16], [0x12; 14]),
        ([0x13; 16], [0x14; 14]),
    );
    let setup_body = serde_json::json!({
        "characteristics": [{
            "aid": 1,
            "iid": iids::SLOT0_SETUP_ENDPOINTS,
            "value": STANDARD.encode(&setup_tlv),
            "r": true
        }]
    })
    .to_string();
    let setup_resp = ctrl
        .send_request(
            "PUT",
            "/characteristics",
            Some("application/hap+json"),
            setup_body.as_bytes(),
        )
        .unwrap();
    assert_eq!(setup_resp.status_code, 207);
    let setup_json: serde_json::Value = serde_json::from_slice(&setup_resp.body).unwrap();
    assert_eq!(setup_json["characteristics"][0]["status"], 0);
    let resp_tlv_bytes = STANDARD
        .decode(setup_json["characteristics"][0]["value"].as_str().unwrap())
        .unwrap();
    let resp_map = Tlv8Map::parse_bounded(&resp_tlv_bytes, 2048, 32).unwrap();
    assert_eq!(resp_map.get_u8(2).unwrap(), Some(0)); // Status = Success
    let acc_video_ssrc = resp_map.get_u32(6).unwrap().unwrap();
    let video_crypto =
        Tlv8Map::parse_bounded(resp_map.get_unique(4).unwrap().unwrap(), 256, 16).unwrap();
    let acc_video_key: [u8; 16] = video_crypto
        .get_unique(2)
        .unwrap()
        .unwrap()
        .try_into()
        .unwrap();
    let acc_video_salt: [u8; 14] = video_crypto
        .get_unique(3)
        .unwrap()
        .unwrap()
        .try_into()
        .unwrap();

    let mut srtp_rx = SrtpSession::new(&acc_video_key, &acc_video_salt).unwrap();
    let mut srtcp_rx = SrtcpSession::new(&acc_video_key, &acc_video_salt).unwrap();

    // Start stream -> immediately receives STAP-A [SPS, PPS], IDR, and initial RTCP SR!
    let start_tlv = build_selected_stream_tlv(session_id, 1, true, 1280, 720, 30, 99);
    let start_body = serde_json::json!({
        "characteristics": [{
            "aid": 1,
            "iid": iids::SLOT0_SELECTED_RTP,
            "value": STANDARD.encode(&start_tlv),
        }]
    })
    .to_string();
    let start_resp = ctrl
        .send_request(
            "PUT",
            "/characteristics",
            Some("application/hap+json"),
            start_body.as_bytes(),
        )
        .unwrap();
    assert_eq!(start_resp.status_code, 204);

    let mut rtp_packets = Vec::new();
    let mut rtcp_packets = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut udp_buf = [0_u8; 2_048];
    while (rtp_packets.len() < 2 || rtcp_packets.is_empty()) && Instant::now() < deadline {
        let Ok((len, _)) = ctrl_video_udp.recv_from(&mut udp_buf) else {
            break;
        };
        let pt = udp_buf[1];
        let mut pkt = udp_buf[..len].to_vec();
        if (192..=223).contains(&pt) {
            srtcp_rx.unprotect(&mut pkt).unwrap();
            rtcp_packets.push(pkt);
        } else {
            srtp_rx.unprotect(&mut pkt).unwrap();
            rtp_packets.push(pkt);
        }
    }

    assert!(
        rtp_packets.len() >= 2,
        "expected STAP-A + IDR SRTP packets from cached keyframe"
    );
    assert!(
        !rtcp_packets.is_empty(),
        "expected initial SRTCP Sender Report after first video packet"
    );

    // Packet 0: STAP-A [SPS, PPS], Marker = false, SSRC = acc_video_ssrc.
    let pkt0 = &rtp_packets[0];
    assert_eq!(pkt0[1] & 0x7F, 99);
    assert_eq!(pkt0[1] & 0x80, 0);
    assert_eq!(
        u32::from_be_bytes([pkt0[8], pkt0[9], pkt0[10], pkt0[11]]),
        acc_video_ssrc
    );
    assert_eq!(pkt0[12], 0x18); // STAP-A

    // Packet 1: IDR slice, Marker = true.
    let pkt1 = &rtp_packets[1];
    assert_eq!(pkt1[1] & 0x80, 0x80);
    assert_eq!(&pkt1[12..], &idr);
    let seq_before_suspend = u16::from_be_bytes([pkt1[2], pkt1[3]]);

    // Validate RTCP SR.
    let rtcp_summary = parse_rtcp_packet(&rtcp_packets[0]).unwrap();
    assert_eq!(rtcp_summary.ssrc, acc_video_ssrc);
    assert_eq!(rtcp_summary.packet_types[0], 200); // SR

    // Suspend -> Resume -> Reconfigure -> End while preserving RTP sequence & SRTP state!
    for cmd_code in [2_u8, 3_u8] {
        let tlv = build_selected_stream_tlv(session_id, cmd_code, false, 1280, 720, 30, 99);
        let body = serde_json::json!({
            "characteristics": [{
                "aid": 1,
                "iid": iids::SLOT0_SELECTED_RTP,
                "value": STANDARD.encode(&tlv),
            }]
        })
        .to_string();
        let resp = ctrl
            .send_request(
                "PUT",
                "/characteristics",
                Some("application/hap+json"),
                body.as_bytes(),
            )
            .unwrap();
        assert_eq!(resp.status_code, 204);
    }

    // Publish another keyframe after Resume and verify SRTP decrypts & sequence continues monotonically.
    publisher.publish(
        source,
        VideoCodec::H264,
        true,
        Instant::now(),
        Some(Duration::from_millis(66)),
        avcc_from_nals(&[&sps, &pps, &idr]),
    );
    let mut resumed_rtp = None;
    let resume_deadline = Instant::now() + Duration::from_secs(3);
    while resumed_rtp.is_none() && Instant::now() < resume_deadline {
        let Ok((len, _)) = ctrl_video_udp.recv_from(&mut udp_buf) else {
            break;
        };
        if (192..=223).contains(&udp_buf[1]) {
            continue;
        }
        let mut pkt = udp_buf[..len].to_vec();
        srtp_rx.unprotect(&mut pkt).unwrap();
        resumed_rtp = Some(pkt);
    }
    let resumed_pkt = resumed_rtp.expect("expected SRTP video packet after Resume");
    let seq_after_resume = u16::from_be_bytes([resumed_pkt[2], resumed_pkt[3]]);
    assert!(
        seq_after_resume.wrapping_sub(seq_before_suspend) > 0
            && seq_after_resume.wrapping_sub(seq_before_suspend) < 100,
        "RTP sequence must continue monotonically across Suspend->Resume"
    );

    // Reconfigure (4) and End (0).
    let reconf_tlv = build_selected_stream_tlv(session_id, 4, true, 640, 360, 15, 99);
    let reconf_body = serde_json::json!({
        "characteristics": [{
            "aid": 1,
            "iid": iids::SLOT0_SELECTED_RTP,
            "value": STANDARD.encode(&reconf_tlv),
        }]
    })
    .to_string();
    assert_eq!(
        ctrl.send_request(
            "PUT",
            "/characteristics",
            Some("application/hap+json"),
            reconf_body.as_bytes()
        )
        .unwrap()
        .status_code,
        204
    );

    let end_tlv = build_selected_stream_tlv(session_id, 0, false, 640, 360, 15, 99);
    let end_body = serde_json::json!({
        "characteristics": [{
            "aid": 1,
            "iid": iids::SLOT0_SELECTED_RTP,
            "value": STANDARD.encode(&end_tlv),
        }]
    })
    .to_string();
    assert_eq!(
        ctrl.send_request(
            "PUT",
            "/characteristics",
            Some("application/hap+json"),
            end_body.as_bytes()
        )
        .unwrap()
        .status_code,
        204
    );
    assert_eq!(handle.status().cameras[0].active_streams, 0);

    drop(ctrl);
    service.shutdown();
    shutdown.cancel();
}

fn encode_pairings_add(id: &[u8], ltpk: &[u8; 32], permissions: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut w = Tlv8Writer::new(&mut out);
    w.push_u8(TLV_STATE, 1);
    w.push_u8(TLV_METHOD, 3);
    w.push(TLV_IDENTIFIER, id);
    w.push(TLV_PUBLIC_KEY, ltpk);
    w.push_u8(TLV_PERMISSIONS, permissions);
    out
}

fn encode_pairings_remove(id: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut w = Tlv8Writer::new(&mut out);
    w.push_u8(TLV_STATE, 1);
    w.push_u8(TLV_METHOD, 4);
    w.push(TLV_IDENTIFIER, id);
    out
}

fn encode_pairings_list() -> Vec<u8> {
    let mut out = Vec::new();
    let mut w = Tlv8Writer::new(&mut out);
    w.push_u8(TLV_STATE, 1);
    w.push_u8(TLV_METHOD, 5);
    out
}

// Client-side RFC 5054 3072-bit SRP-6a arithmetic for the in-process HAP test controller.
#[derive(Clone, PartialEq, Eq)]
struct Big3072([u64; SRP_LIMBS]);

impl Big3072 {
    const ZERO: Self = Self([0; SRP_LIMBS]);

    const fn from_u64(value: u64) -> Self {
        let mut limbs = [0_u64; SRP_LIMBS];
        limbs[0] = value;
        Self(limbs)
    }

    fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut padded = [0_u8; SRP_LIMBS * 8];
        let start = padded.len() - bytes.len();
        padded[start..].copy_from_slice(bytes);
        let mut limbs = [0_u64; SRP_LIMBS];
        for (i, limb) in limbs.iter_mut().enumerate() {
            let offset = (SRP_LIMBS - 1 - i) * 8;
            *limb = u64::from_be_bytes(padded[offset..offset + 8].try_into().unwrap());
        }
        Self(limbs)
    }

    fn to_be_bytes(&self) -> [u8; 384] {
        let mut out = [0_u8; 384];
        for (i, limb) in self.0.iter().enumerate() {
            let offset = (SRP_LIMBS - 1 - i) * 8;
            out[offset..offset + 8].copy_from_slice(&limb.to_be_bytes());
        }
        out
    }

    fn ge(&self, other: &Self) -> bool {
        for i in (0..SRP_LIMBS).rev() {
            if self.0[i] != other.0[i] {
                return self.0[i] > other.0[i];
            }
        }
        true
    }

    fn add_with_carry(&self, other: &Self) -> (Self, bool) {
        let mut out = [0_u64; SRP_LIMBS];
        let mut carry = 0_u128;
        for (slot, (&lhs, &rhs)) in out.iter_mut().zip(self.0.iter().zip(other.0.iter())) {
            let sum = u128::from(lhs) + u128::from(rhs) + carry;
            *slot = sum as u64;
            carry = sum >> 64;
        }
        (Self(out), carry != 0)
    }

    fn sub_with_borrow(&self, other: &Self) -> (Self, bool) {
        let mut out = [0_u64; SRP_LIMBS];
        let mut borrow = 0_u64;
        for (slot, (&lhs, &rhs)) in out.iter_mut().zip(self.0.iter().zip(other.0.iter())) {
            let (d1, b1) = lhs.overflowing_sub(rhs);
            let (d2, b2) = d1.overflowing_sub(borrow);
            *slot = d2;
            borrow = u64::from(b1 || b2);
        }
        (Self(out), borrow != 0)
    }
}

struct MontCtx {
    modulus: Big3072,
    n0_inv: u64,
    r1: Big3072,
    r2: Big3072,
}

impl MontCtx {
    fn new(modulus: Big3072) -> Self {
        let mut inv = 1_u64;
        for _ in 0..6 {
            inv = inv.wrapping_mul(2_u64.wrapping_sub(modulus.0[0].wrapping_mul(inv)));
        }
        let n0_inv = inv.wrapping_neg();
        let (r1, _) = Big3072::ZERO.sub_with_borrow(&modulus);
        let mut ctx = Self {
            modulus,
            n0_inv,
            r1: r1.clone(),
            r2: Big3072::ZERO,
        };
        let mut r2 = r1;
        for _ in 0..(SRP_LIMBS * 64) {
            r2 = ctx.add_mod(&r2, &r2);
        }
        ctx.r2 = r2;
        ctx
    }

    fn reduce_once(&self, value: &Big3072) -> Big3072 {
        if value.ge(&self.modulus) {
            value.sub_with_borrow(&self.modulus).0
        } else {
            value.clone()
        }
    }

    fn add_mod(&self, a: &Big3072, b: &Big3072) -> Big3072 {
        let (sum, carry) = a.add_with_carry(b);
        if carry || sum.ge(&self.modulus) {
            sum.sub_with_borrow(&self.modulus).0
        } else {
            sum
        }
    }

    fn sub_mod(&self, a: &Big3072, b: &Big3072) -> Big3072 {
        let (diff, borrow) = a.sub_with_borrow(b);
        if borrow {
            diff.add_with_carry(&self.modulus).0
        } else {
            diff
        }
    }

    fn mont_mul(&self, a: &Big3072, b: &Big3072) -> Big3072 {
        let mut t = [0_u64; SRP_LIMBS + 2];
        for &limb in &a.0 {
            let ai = u128::from(limb);
            let mut carry = 0_u128;
            for (slot, &b_limb) in t[..SRP_LIMBS].iter_mut().zip(&b.0) {
                let prod = u128::from(*slot) + ai * u128::from(b_limb) + carry;
                *slot = prod as u64;
                carry = prod >> 64;
            }
            let sum = u128::from(t[SRP_LIMBS]) + carry;
            t[SRP_LIMBS] = sum as u64;
            t[SRP_LIMBS + 1] = (sum >> 64) as u64;

            let m = u128::from(t[0].wrapping_mul(self.n0_inv));
            let mut red_carry = (u128::from(t[0]) + m * u128::from(self.modulus.0[0])) >> 64;
            for j in 1..SRP_LIMBS {
                let prod = u128::from(t[j]) + m * u128::from(self.modulus.0[j]) + red_carry;
                t[j - 1] = prod as u64;
                red_carry = prod >> 64;
            }
            let hi = u128::from(t[SRP_LIMBS]) + red_carry;
            t[SRP_LIMBS - 1] = hi as u64;
            t[SRP_LIMBS] = t[SRP_LIMBS + 1] + (hi >> 64) as u64;
            t[SRP_LIMBS + 1] = 0;
        }
        let mut result = Big3072([0_u64; SRP_LIMBS]);
        result.0.copy_from_slice(&t[..SRP_LIMBS]);
        if t[SRP_LIMBS] != 0 || result.ge(&self.modulus) {
            result.sub_with_borrow(&self.modulus).0
        } else {
            result
        }
    }

    fn mod_mul(&self, a: &Big3072, b: &Big3072) -> Big3072 {
        let a_m = self.mont_mul(a, &self.r2);
        let b_m = self.mont_mul(b, &self.r2);
        let prod = self.mont_mul(&a_m, &b_m);
        self.mont_mul(&prod, &Big3072::from_u64(1))
    }

    fn mod_pow(&self, base: &Big3072, exp_be: &[u8]) -> Big3072 {
        let base_m = self.mont_mul(&self.reduce_once(base), &self.r2);
        let mut acc = self.r1.clone();
        for &byte in exp_be {
            for bit in (0..8).rev() {
                acc = self.mont_mul(&acc, &acc);
                if (byte >> bit) & 1 == 1 {
                    acc = self.mont_mul(&acc, &base_m);
                }
            }
        }
        self.mont_mul(&acc, &Big3072::from_u64(1))
    }
}

fn add_mul_be(a: &[u8], u: &[u8; 64], x: &[u8; 64]) -> Vec<u8> {
    let mut prod = vec![0_u8; 129];
    for i in (0..64).rev() {
        let mut carry = 0_u32;
        for j in (0..64).rev() {
            let idx = i + j + 2;
            let val = u32::from(prod[idx]) + u32::from(u[i]) * u32::from(x[j]) + carry;
            prod[idx] = (val & 0xFF) as u8;
            carry = val >> 8;
        }
        let mut idx = i + 1;
        while carry > 0 {
            let val = u32::from(prod[idx]) + carry;
            prod[idx] = (val & 0xFF) as u8;
            carry = val >> 8;
            if idx == 0 {
                break;
            }
            idx -= 1;
        }
    }
    let mut carry = 0_u16;
    for (offset, &byte) in a.iter().rev().enumerate() {
        let idx = prod.len() - 1 - offset;
        let sum = u16::from(prod[idx]) + u16::from(byte) + carry;
        prod[idx] = (sum & 0xFF) as u8;
        carry = sum >> 8;
    }
    let mut idx = prod.len() - a.len();
    while carry > 0 && idx > 0 {
        idx -= 1;
        let sum = u16::from(prod[idx]) + carry;
        prod[idx] = (sum & 0xFF) as u8;
        carry = sum >> 8;
    }
    prod
}

fn srp_controller_exchange(
    password: &[u8],
    salt: &[u8; 16],
    private: &[u8; 32],
    accessory_public_bytes: &[u8],
) -> ([u8; 384], [u8; 64], [u8; 64]) {
    let ctx = MontCtx::new(Big3072::from_be_bytes(MODULUS_BYTES));
    let generator = Big3072::from_u64(u64::from(SRP_GENERATOR));
    let a_pub = ctx.mod_pow(&generator, private);
    let b_pub = ctx.reduce_once(&Big3072::from_be_bytes(accessory_public_bytes));
    let a_padded = a_pub.to_be_bytes();
    let b_padded = b_pub.to_be_bytes();

    let mut padded_g = [0_u8; 384];
    padded_g[383] = SRP_GENERATOR;
    let mut k_hash = Sha512::new();
    k_hash.update(MODULUS_BYTES);
    k_hash.update(padded_g);
    let multiplier = Big3072::from_be_bytes(&k_hash.finalize());

    let mut id_hash = Sha512::new();
    id_hash.update(SRP_USERNAME);
    id_hash.update(b":");
    id_hash.update(password);
    let mut x_hash = Sha512::new();
    x_hash.update(salt);
    x_hash.update(id_hash.finalize());
    let mut x = [0_u8; 64];
    x.copy_from_slice(&x_hash.finalize());

    let mut u_hash = Sha512::new();
    u_hash.update(a_padded);
    u_hash.update(b_padded);
    let mut u = [0_u8; 64];
    u.copy_from_slice(&u_hash.finalize());

    let gx = ctx.mod_pow(&generator, &x);
    let kgx = ctx.mod_mul(&multiplier, &gx);
    let base = ctx.sub_mod(&b_pub, &kgx);
    let exponent = add_mul_be(private, &u, &x);
    let premaster = ctx.mod_pow(&base, &exponent).to_be_bytes();
    let mut session_key = [0_u8; 64];
    session_key.copy_from_slice(&Sha512::digest(premaster));

    let n_hash = Sha512::digest(MODULUS_BYTES);
    let g_hash = Sha512::digest([SRP_GENERATOR]);
    let mut xor_hash = [0_u8; 64];
    for i in 0..64 {
        xor_hash[i] = n_hash[i] ^ g_hash[i];
    }
    let mut m1_hash = Sha512::new();
    m1_hash.update(xor_hash);
    m1_hash.update(Sha512::digest(SRP_USERNAME));
    m1_hash.update(salt);
    m1_hash.update(a_padded);
    m1_hash.update(b_padded);
    m1_hash.update(session_key);
    let mut proof = [0_u8; 64];
    proof.copy_from_slice(&m1_hash.finalize());

    (a_padded, proof, session_key)
}
