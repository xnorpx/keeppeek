mod client;
mod reolink_fake;

use std::{
    net::SocketAddr,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use keeppeek::{
    api::proto,
    webrtc::audio::{AudioCodec as WebRtcAudioCodec, decode_g711},
};
use retina::server::{Mp4Playback, RtspServer};
use serde_json::{Map, Value, json};
use tapo::ts::{HUB_CHILD_TALKBACK_GROUP_BYTES, TS_PACKET_LEN};
use test_dahua::{DeviceProfile as DahuaProfile, FakeDahua, Reply as DahuaReply};
use test_hikvision::{
    FakeHikvision,
    onvif::{FakeOnvif, OnvifDeviceMedia, OnvifMediaProfile},
};
use test_tapo::{DeviceProfile as TapoProfile, FakeTapo};

use client::{
    CAMERA_PASS, CAMERA_USER, ClientAudioOffer, TalkbackPeer, TalkbackTestServer, upsert_camera,
    wait_for_camera_model, wait_for_main_stream_connected, wait_for_mcp_talkback_resolved,
};
use reolink_fake::{FakeReolinkDevice, ReolinkTalkProfile, decode_reolink_adpcm_packets};

const STREAM_TIMEOUT: Duration = Duration::from_secs(10);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(5);
const SEND_FRAMES_COUNT: usize = 16;

fn mp4_fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4")
}

fn start_rtsp_server() -> RtspServer {
    let mp4 = mp4_fixture_path();
    RtspServer::from_mp4_on_with_playback(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        &mp4,
        Mp4Playback::realtime_looping(Duration::ZERO),
    )
    .unwrap()
}

fn start_fake_onvif(manufacturer: &str, model: &str, rtsp: &RtspServer) -> FakeOnvif {
    let url = rtsp.url().to_string();
    FakeOnvif::builder()
        .credentials(CAMERA_USER, CAMERA_PASS)
        .device_media(OnvifDeviceMedia {
            manufacturer: manufacturer.to_owned(),
            model: model.to_owned(),
            firmware: "test-1.0".to_owned(),
            serial: "ONVIF-TB-0001".to_owned(),
            main: OnvifMediaProfile {
                token: "main".to_owned(),
                name: "Main".to_owned(),
                encoding: "H264".to_owned(),
                width: 640,
                height: 360,
                fps: 15,
                stream_url: url.clone(),
            },
            sub: OnvifMediaProfile {
                token: "sub".to_owned(),
                name: "Sub".to_owned(),
                encoding: "H264".to_owned(),
                width: 640,
                height: 360,
                fps: 15,
                stream_url: url,
            },
        })
        .start()
        .unwrap()
}

fn assert_ok_response(resp: &proto::Response, label: &str) {
    assert!(
        matches!(resp.result, Some(proto::response::Result::Ok(_))),
        "{label} expected Ok response, got {resp:?}"
    );
}

fn assert_audible_pcm_samples(samples: &[i16], min_samples: usize, label: &str) {
    assert!(
        samples.len() >= min_samples,
        "{label}: expected at least {min_samples} PCM samples, got {}",
        samples.len()
    );
    let peak = samples
        .iter()
        .map(|&s| i32::from(s).abs())
        .max()
        .unwrap_or(0);
    assert!(
        peak > 4_000,
        "{label}: decoded peak amplitude {peak} looks silent"
    );
    let mut crossings = 0_usize;
    let mut prev_pos: Option<bool> = None;
    for &sample in samples {
        if sample.abs() < 256 {
            continue;
        }
        let pos = sample > 0;
        if prev_pos.is_some_and(|prev| prev != pos) {
            crossings += 1;
        }
        prev_pos = Some(pos);
    }
    assert!(
        crossings >= 20,
        "{label}: expected oscillating 1 kHz tone, saw only {crossings} zero crossings"
    );
}

fn assert_audible_g711(codec: WebRtcAudioCodec, bytes: &[u8], label: &str) {
    assert!(
        bytes.len() >= 320,
        "{label}: expected at least 320 G.711 bytes, got {}",
        bytes.len()
    );
    let pcm_bytes = decode_g711(codec, bytes).expect("valid G.711 codec");
    let samples: Vec<i16> = pcm_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| i16::from_le_bytes(pair))
        .collect();
    assert_audible_pcm_samples(&samples, 320, label);
}

fn run_peer_talkback_session(base_url: &str, offer: ClientAudioOffer, frames: usize) {
    let mut peer = TalkbackPeer::connect(base_url, offer);
    peer.wait_for_two_way_audio("127.0.0.1", STREAM_TIMEOUT);
    assert_ok_response(&peer.start_talkback("127.0.0.1"), "start_talkback");
    peer.send_tone_frames(frames);
    assert_ok_response(&peer.stop_talkback(), "stop_talkback");
    peer.delete();
}

fn assert_talkback_evaluation(
    base_url: &str,
    mcp: &keeppeek::mcp::stdio::McpHttpClient,
    expected_status: proto::TalkbackStatus,
    expected_method: proto::TalkbackMethod,
    expected_label: &str,
    reason_substring: &str,
) {
    let mcp_tb = wait_for_mcp_talkback_resolved(mcp, STREAM_TIMEOUT);
    let expected_status_str = match expected_status {
        proto::TalkbackStatus::Supported => "supported",
        proto::TalkbackStatus::Unsupported => "unsupported",
        _ => "pending",
    };
    assert_eq!(
        mcp_tb["status"], expected_status_str,
        "MCP talkback status mismatch: {mcp_tb}"
    );
    assert_eq!(
        mcp_tb["label"], expected_label,
        "MCP talkback label mismatch: {mcp_tb}"
    );
    assert!(
        mcp_tb["reason"]
            .as_str()
            .is_some_and(|r| r.contains(reason_substring)),
        "MCP talkback reason {mcp_tb} did not contain {reason_substring:?}"
    );

    let mut peer = TalkbackPeer::connect(base_url, ClientAudioOffer::BrowserDefault);
    let proto_tb = peer.wait_for_talkback_resolved("127.0.0.1", STREAM_TIMEOUT);
    assert_eq!(proto_tb.status, expected_status as i32);
    assert_eq!(proto_tb.method, expected_method as i32);
    assert_eq!(proto_tb.label, expected_label);
    assert!(
        proto_tb.reason.contains(reason_substring),
        "proto talkback reason {:?} did not contain {reason_substring:?}",
        proto_tb.reason
    );
    peer.delete();
}

fn assert_no_speaker_rejects_start(base_url: &str) {
    let mut peer = TalkbackPeer::connect(base_url, ClientAudioOffer::BrowserDefault);
    thread::sleep(Duration::from_millis(200));
    peer.step();
    assert!(!peer.has_two_way_audio("127.0.0.1"));
    let rejected = peer.start_talkback("127.0.0.1");
    assert!(
        matches!(rejected.result, Some(proto::response::Result::Error(_))),
        "expected StartTalkback rejection, got {rejected:?}"
    );
    peer.delete();
}

fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        thread::sleep(Duration::from_millis(15));
    }
    pred()
}

fn json_map(pairs: Vec<(&str, Value)>) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn tapo_config_json(fake: &FakeTapo, child_device_id: Option<&str>) -> Value {
    let mut map = json_map(vec![
        ("protocol", json!("legacy_https")),
        ("control_port", json!(fake.legacy_address().port())),
        ("media_port", json!(fake.media_address().port())),
        ("account_username", json!("{secret:CAMERA_USER}")),
        ("account_password", json!("{secret:CAMERA_PASS}")),
        ("tls_mode", json!("pinned_sha256")),
        ("tls_sha256", json!(fake.tls_cert().sha256_hex)),
    ]);
    if let Some(child_id) = child_device_id {
        map.insert("child_device_id".to_owned(), json!(child_id));
    }
    Value::Object(map)
}

#[test]
fn hikvision_talkback_all_client_and_camera_g711_codec_combinations() {
    for (isapi_codec, expected_codec) in [
        ("G.711ulaw", WebRtcAudioCodec::G711Ulaw),
        ("G.711alaw", WebRtcAudioCodec::G711Alaw),
    ] {
        let rtsp = start_rtsp_server();
        let fake = FakeHikvision::builder()
            .credentials(CAMERA_USER, CAMERA_PASS)
            .observe_upload_closure(true)
            .start()
            .unwrap();
        fake.set_resource(
            "/ISAPI/System/TwoWayAudio/channels/1",
            format!(
                "<TwoWayAudioChannel><id>1</id><enabled>true</enabled><audioCompressionType>{isapi_codec}</audioCompressionType><speakerVolume>50</speakerVolume><lineOutForbidden>false</lineOutForbidden><micInForbidden>false</micInForbidden></TwoWayAudioChannel>"
            ),
        )
        .unwrap();

        let (server, mcp) = TalkbackTestServer::start(None);
        upsert_camera(
            &mcp,
            json_map(vec![
                ("manufacturer", json!("Hikvision")),
                ("http_port", json!(fake.address().port())),
                ("main_rtsp_url", json!(rtsp.url().to_string())),
            ]),
        );
        wait_for_camera_model(&mcp, STREAM_TIMEOUT);
        wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);
        let expected_label = if expected_codec == WebRtcAudioCodec::G711Ulaw {
            "Talkback · Hikvision ISAPI (G.711u)"
        } else {
            "Talkback · Hikvision ISAPI (G.711A)"
        };
        assert_talkback_evaluation(
            &server.base_url(),
            &mcp,
            proto::TalkbackStatus::Supported,
            proto::TalkbackMethod::HikvisionIsapi,
            expected_label,
            "ISAPI TwoWayAudio channel 1",
        );

        let mut expected_closures = 0_u64;
        for offer in [
            ClientAudioOffer::BrowserDefault,
            ClientAudioOffer::PcmaOnly,
            ClientAudioOffer::PcmuOnly,
        ] {
            run_peer_talkback_session(&server.base_url(), offer, SEND_FRAMES_COUNT);
            expected_closures += 1;
            assert!(wait_until(UPLOAD_TIMEOUT, || {
                let obs = fake.speaker_observation();
                !obs.active && obs.peer_closed_uploads >= expected_closures
            }));
            assert_audible_g711(
                expected_codec,
                &fake.audio_output(),
                &format!("Hikvision({isapi_codec}) <- {offer:?}"),
            );
        }

        let bytes_before = fake.audio_output().len();
        run_peer_talkback_session(&server.base_url(), ClientAudioOffer::OpusOnly, 8);
        assert!(wait_until(UPLOAD_TIMEOUT, || !fake.audio_active()));
        assert_eq!(fake.audio_output().len(), bytes_before);
        assert_eq!(
            fake.speaker_observation().peer_closed_uploads,
            expected_closures
        );
    }
}

#[test]
fn hikvision_onvif_discovery_routes_associated_audio_channel() {
    let rtsp = start_rtsp_server();
    let onvif = start_fake_onvif("Hikvision", "DS-2CD2387G2-LU", &rtsp);
    let fake = FakeHikvision::builder()
        .credentials(CAMERA_USER, CAMERA_PASS)
        .observe_upload_closure(true)
        .start()
        .unwrap();
    fake.set_resource(
        "/ISAPI/System/TwoWayAudio/channels/1",
        "<TwoWayAudioChannel><id>1</id><enabled>false</enabled><audioCompressionType>G.711ulaw</audioCompressionType><lineOutForbidden>true</lineOutForbidden></TwoWayAudioChannel>",
    )
    .unwrap();
    fake.set_resource(
        "/ISAPI/System/TwoWayAudio/channels/3",
        "<TwoWayAudioChannel><id>3</id><enabled>true</enabled><audioCompressionType>G.711alaw</audioCompressionType><associateVideoInputs><enabled>true</enabled><videoInputChannelList><videoInputChannelID>1</videoInputChannelID></videoInputChannelList></associateVideoInputs><lineOutForbidden>false</lineOutForbidden></TwoWayAudioChannel>",
    )
    .unwrap();

    let (server, mcp) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp,
        json_map(vec![
            ("http_port", json!(fake.address().port())),
            ("onvif_port", json!(onvif.address().port())),
        ]),
    );
    let mut peer = TalkbackPeer::connect(&server.base_url(), ClientAudioOffer::PcmuOnly);
    wait_for_camera_model(&mcp, STREAM_TIMEOUT);
    wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);

    peer.wait_for_two_way_audio("127.0.0.1", STREAM_TIMEOUT);
    let proto_tb = peer.talkback_capability("127.0.0.1").unwrap();
    assert_eq!(
        proto_tb.method,
        proto::TalkbackMethod::HikvisionIsapi as i32
    );
    assert_eq!(proto_tb.label, "Talkback · Hikvision ISAPI (G.711A)");
    assert!(proto_tb.reason.contains("channel 3"));
    assert_ok_response(&peer.start_talkback("127.0.0.1"), "start associated ch3");
    peer.send_tone_frames(SEND_FRAMES_COUNT);
    assert_ok_response(&peer.stop_talkback(), "stop associated ch3");
    peer.delete();

    assert!(wait_until(UPLOAD_TIMEOUT, || {
        let obs = fake.speaker_observation();
        !obs.active && obs.peer_closed_uploads >= 1
    }));
    assert_audible_g711(
        WebRtcAudioCodec::G711Alaw,
        &fake.audio_output(),
        "Hikvision ONVIF + associated ch3",
    );
    assert!(fake.requests().iter().any(|req| {
        req.target()
            .starts_with("/ISAPI/System/TwoWayAudio/channels/3/open")
    }));
}

#[test]
fn hikvision_disabled_speaker_rejects_talkback() {
    let rtsp = start_rtsp_server();
    let fake = FakeHikvision::builder()
        .credentials(CAMERA_USER, CAMERA_PASS)
        .start()
        .unwrap();
    fake.set_resource(
        "/ISAPI/System/TwoWayAudio/channels/1",
        "<TwoWayAudioChannel><id>1</id><enabled>true</enabled><audioCompressionType>G.711ulaw</audioCompressionType><lineOutForbidden>true</lineOutForbidden></TwoWayAudioChannel>",
    )
    .unwrap();
    let (server, mcp) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp,
        json_map(vec![
            ("manufacturer", json!("Hikvision")),
            ("http_port", json!(fake.address().port())),
            ("main_rtsp_url", json!(rtsp.url().to_string())),
        ]),
    );
    wait_for_camera_model(&mcp, STREAM_TIMEOUT);
    assert_talkback_evaluation(
        &server.base_url(),
        &mcp,
        proto::TalkbackStatus::Unsupported,
        proto::TalkbackMethod::Unspecified,
        "No talkback",
        "lineOutForbidden",
    );
    assert_no_speaker_rejects_start(&server.base_url());
}

#[test]
fn dahua_ipc_talkback_all_client_codecs_for_g711a_and_g711mu() {
    for (codec_name, content_type, expected_codec, override_output) in [
        ("G.711A", "Audio/G.711A", WebRtcAudioCodec::G711Alaw, false),
        ("G.711Mu", "Audio/G.711Mu", WebRtcAudioCodec::G711Ulaw, true),
    ] {
        let rtsp = start_rtsp_server();
        let mut builder = FakeDahua::builder()
            .profile(DahuaProfile::ipc())
            .credentials(CAMERA_USER, CAMERA_PASS);
        if override_output {
            builder = builder.endpoint_reply(
                "/cgi-bin/devAudioOutput.cgi",
                DahuaReply::http(
                    200,
                    "text/plain",
                    "collect=1\r\ntable.AudioOutput[0].Support=true\r\ntable.AudioOutput[0].Compression=G.711Mu\r\ntable.AudioOutput[0].Frequency=8000\r\n",
                ),
            );
        }
        let fake = builder.start().unwrap();
        let (server, mcp) = TalkbackTestServer::start(None);
        upsert_camera(
            &mcp,
            json_map(vec![
                ("manufacturer", json!("Dahua")),
                ("http_port", json!(fake.address().port())),
                ("main_rtsp_url", json!(rtsp.url().to_string())),
            ]),
        );
        wait_for_camera_model(&mcp, STREAM_TIMEOUT);
        wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);
        let expected_label = if expected_codec == WebRtcAudioCodec::G711Alaw {
            "Talkback · Dahua CGI (G.711A)"
        } else {
            "Talkback · Dahua CGI (G.711u)"
        };
        assert_talkback_evaluation(
            &server.base_url(),
            &mcp,
            proto::TalkbackStatus::Supported,
            proto::TalkbackMethod::DahuaCgi,
            expected_label,
            "Dahua devAudioOutput.cgi channel 1",
        );

        for (idx, offer) in [
            ClientAudioOffer::BrowserDefault,
            ClientAudioOffer::PcmaOnly,
            ClientAudioOffer::PcmuOnly,
        ]
        .into_iter()
        .enumerate()
        {
            run_peer_talkback_session(&server.base_url(), offer, SEND_FRAMES_COUNT);
            let want = (idx + 1) as u64;
            assert!(wait_until(UPLOAD_TIMEOUT, || {
                fake.audio_upload_closed_count() >= want
            }));
            let uploads = fake.audio_uploads();
            let upload = &uploads[idx];
            assert!(upload.cleanly_closed);
            assert_eq!(upload.channel, 1);
            assert_eq!(upload.content_type.as_deref(), Some(content_type));
            assert_audible_g711(
                expected_codec,
                &upload.bytes,
                &format!("Dahua IPC({codec_name}) <- {offer:?}"),
            );
        }

        run_peer_talkback_session(&server.base_url(), ClientAudioOffer::OpusOnly, 8);
        thread::sleep(Duration::from_millis(150));
        assert_eq!(fake.audio_uploads().len(), 3);
    }
}

#[test]
fn dahua_vto_onvif_discovery_and_no_speaker_profile() {
    let rtsp = start_rtsp_server();
    let onvif = start_fake_onvif("Dahua", "VTO2202F-P", &rtsp);
    let fake = FakeDahua::builder()
        .profile(DahuaProfile::vto())
        .credentials(CAMERA_USER, CAMERA_PASS)
        .start()
        .unwrap();
    let (server, mcp) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp,
        json_map(vec![
            ("http_port", json!(fake.address().port())),
            ("onvif_port", json!(onvif.address().port())),
        ]),
    );
    wait_for_camera_model(&mcp, STREAM_TIMEOUT);
    wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);

    run_peer_talkback_session(
        &server.base_url(),
        ClientAudioOffer::BrowserDefault,
        SEND_FRAMES_COUNT,
    );
    assert!(wait_until(UPLOAD_TIMEOUT, || {
        fake.audio_upload_closed_count() >= 1
    }));
    let uploads = fake.audio_uploads();
    assert_eq!(uploads.len(), 1);
    assert!(uploads[0].cleanly_closed);
    assert_audible_g711(
        WebRtcAudioCodec::G711Alaw,
        &uploads[0].bytes,
        "Dahua VTO via ONVIF",
    );

    let rtsp_no_spk = start_rtsp_server();
    let fake_no_spk = FakeDahua::builder()
        .profile(DahuaProfile::ipc_t54ir_ze_s3())
        .credentials(CAMERA_USER, CAMERA_PASS)
        .start()
        .unwrap();
    let (server2, mcp2) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp2,
        json_map(vec![
            ("manufacturer", json!("Dahua")),
            ("http_port", json!(fake_no_spk.address().port())),
            ("main_rtsp_url", json!(rtsp_no_spk.url().to_string())),
        ]),
    );
    wait_for_camera_model(&mcp2, STREAM_TIMEOUT);
    assert_talkback_evaluation(
        &server2.base_url(),
        &mcp2,
        proto::TalkbackStatus::Unsupported,
        proto::TalkbackMethod::Unspecified,
        "No talkback",
        "no speaker output",
    );
    assert_no_speaker_rejects_start(&server2.base_url());
}

#[test]
fn tapo_doorbell_talkback_all_client_codecs() {
    let rtsp = start_rtsp_server();
    let fake = FakeTapo::builder()
        .profile(TapoProfile::doorbell())
        .credentials(CAMERA_USER, CAMERA_PASS)
        .media_credentials(CAMERA_USER, CAMERA_PASS)
        .start()
        .unwrap();
    let (server, mcp) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp,
        json_map(vec![
            ("manufacturer", json!("TP-Link")),
            ("main_rtsp_url", json!(rtsp.url().to_string())),
            ("tapo", tapo_config_json(&fake, None)),
        ]),
    );
    wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);
    assert_talkback_evaluation(
        &server.base_url(),
        &mcp,
        proto::TalkbackStatus::Supported,
        proto::TalkbackMethod::Tapo8800,
        "Talkback · Tapo 8800 (PCMA, half-duplex)",
        "Tapo TCP 8800",
    );

    for (idx, offer) in [
        ClientAudioOffer::BrowserDefault,
        ClientAudioOffer::PcmaOnly,
        ClientAudioOffer::PcmuOnly,
    ]
    .into_iter()
    .enumerate()
    {
        run_peer_talkback_session(&server.base_url(), offer, SEND_FRAMES_COUNT);
        let want = idx + 1;
        assert!(wait_until(UPLOAD_TIMEOUT, || {
            !fake.is_talk_active() && fake.talk_uploads().len() >= want
        }));
        let uploads = fake.talk_uploads();
        let upload = &uploads[idx];
        assert!(upload.frames.len() >= 3);
        assert!(
            upload.frames[1..]
                .iter()
                .all(|frame| frame.len() == TS_PACKET_LEN)
        );
    }

    run_peer_talkback_session(&server.base_url(), ClientAudioOffer::OpusOnly, 8);
    thread::sleep(Duration::from_millis(150));
    assert_eq!(fake.talk_uploads().len(), 3);
}

#[test]
fn tapo_direct_onvif_and_h200_hub_child_talkback() {
    let rtsp = start_rtsp_server();
    let onvif = start_fake_onvif("TP-Link", "Tapo C210", &rtsp);
    let fake_direct = FakeTapo::builder()
        .profile(TapoProfile::direct_fixed())
        .credentials(CAMERA_USER, CAMERA_PASS)
        .media_credentials(CAMERA_USER, CAMERA_PASS)
        .start()
        .unwrap();
    let (server, mcp) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp,
        json_map(vec![
            ("onvif_port", json!(onvif.address().port())),
            ("tapo", tapo_config_json(&fake_direct, None)),
        ]),
    );
    wait_for_camera_model(&mcp, STREAM_TIMEOUT);
    wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);

    run_peer_talkback_session(
        &server.base_url(),
        ClientAudioOffer::PcmuOnly,
        SEND_FRAMES_COUNT,
    );
    assert!(wait_until(UPLOAD_TIMEOUT, || {
        !fake_direct.is_talk_active() && !fake_direct.talk_uploads().is_empty()
    }));
    assert!(fake_direct.talk_uploads()[0].frames.len() >= 3);

    let rtsp_hub = start_rtsp_server();
    let fake_hub = FakeTapo::builder()
        .profile(TapoProfile::h200_hub())
        .credentials(CAMERA_USER, CAMERA_PASS)
        .media_credentials(CAMERA_USER, CAMERA_PASS)
        .start()
        .unwrap();
    let child_id = fake_hub.profile().children()[0].device_id.clone();
    let (server2, mcp2) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp2,
        json_map(vec![
            ("manufacturer", json!("TP-Link")),
            ("main_rtsp_url", json!(rtsp_hub.url().to_string())),
            ("tapo", tapo_config_json(&fake_hub, Some(&child_id))),
        ]),
    );
    wait_for_main_stream_connected(&mcp2, STREAM_TIMEOUT);
    assert_talkback_evaluation(
        &server2.base_url(),
        &mcp2,
        proto::TalkbackStatus::Supported,
        proto::TalkbackMethod::TapoHub8800,
        "Talkback · Tapo H200 hub (PCMA, half-duplex)",
        "Tapo H200 hub",
    );

    // Hub child batches 960 bytes (6x 20ms G.711 frames) per 1504-byte AES-encrypted TS group.
    run_peer_talkback_session(&server2.base_url(), ClientAudioOffer::PcmuOnly, 18);
    assert!(wait_until(UPLOAD_TIMEOUT, || {
        !fake_hub.is_talk_active() && !fake_hub.talk_uploads().is_empty()
    }));
    let uploads = fake_hub.talk_uploads();
    assert_eq!(uploads.len(), 1);
    assert!(!uploads[0].frames.is_empty());
    assert!(
        uploads[0]
            .frames
            .iter()
            .all(|frame| frame.len() == HUB_CHILD_TALKBACK_GROUP_BYTES)
    );
}

#[test]
fn reolink_baichuan_talkback_all_codec_combinations_full_and_half_duplex() {
    for (profile, expected_duplex, offers) in [
        (
            ReolinkTalkProfile::FULL_DUPLEX_16K,
            proto::TalkbackDuplexMode::FullDuplex as i32,
            vec![
                ClientAudioOffer::BrowserDefault,
                ClientAudioOffer::PcmaOnly,
                ClientAudioOffer::PcmuOnly,
            ],
        ),
        (
            ReolinkTalkProfile::HALF_DUPLEX_8K,
            proto::TalkbackDuplexMode::HalfDuplex as i32,
            vec![ClientAudioOffer::PcmuOnly, ClientAudioOffer::PcmaOnly],
        ),
    ] {
        let fake = FakeReolinkDevice::start(CAMERA_USER, CAMERA_PASS, profile);
        let (server, mcp) = TalkbackTestServer::start(Some(fake.baichuan_port()));
        upsert_camera(
            &mcp,
            json_map(vec![
                ("manufacturer", json!("Reolink")),
                ("backend", json!("reo-proto")),
                ("transport", json!("tcp")),
                ("http_port", json!(fake.http_port())),
            ]),
        );
        wait_for_camera_model(&mcp, STREAM_TIMEOUT);
        wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);
        let expected_label = if expected_duplex == proto::TalkbackDuplexMode::FullDuplex as i32 {
            "Talkback · Reolink Baichuan (ADPCM 16 kHz, full-duplex)"
        } else {
            "Talkback · Reolink Baichuan (ADPCM 8 kHz, half-duplex)"
        };
        assert_talkback_evaluation(
            &server.base_url(),
            &mcp,
            proto::TalkbackStatus::Supported,
            proto::TalkbackMethod::ReolinkBaichuan,
            expected_label,
            "Reolink Baichuan",
        );

        for offer in offers {
            fake.clear_talk_capture();
            let mut peer = TalkbackPeer::connect(&server.base_url(), offer);
            peer.wait_for_two_way_audio("127.0.0.1", STREAM_TIMEOUT);
            assert_eq!(peer.talkback_duplex("127.0.0.1"), Some(expected_duplex));
            assert_ok_response(&peer.start_talkback("127.0.0.1"), "start reolink talkback");
            peer.send_tone_frames(SEND_FRAMES_COUNT);
            assert!(fake.wait_for_talk_packets(2, UPLOAD_TIMEOUT));
            assert_ok_response(&peer.stop_talkback(), "stop reolink talkback");
            assert!(fake.wait_for_reset(1, UPLOAD_TIMEOUT));
            let decoded = decode_reolink_adpcm_packets(&fake.talk_packets());
            assert_audible_pcm_samples(
                &decoded,
                320,
                &format!(
                    "Reolink({} {}Hz) <- {offer:?}",
                    profile.duplex, profile.sample_rate_hz
                ),
            );
            peer.delete();
        }

        fake.clear_talk_capture();
        run_peer_talkback_session(&server.base_url(), ClientAudioOffer::OpusOnly, 8);
        thread::sleep(Duration::from_millis(150));
        assert!(fake.talk_packets().is_empty());
    }
}

#[test]
fn generic_onvif_camera_reports_no_talkback_and_rejects_start() {
    let rtsp = start_rtsp_server();
    let onvif = start_fake_onvif("GenericVendor", "ONVIF-IPC-100", &rtsp);
    let (server, mcp) = TalkbackTestServer::start(None);
    upsert_camera(
        &mcp,
        json_map(vec![("onvif_port", json!(onvif.address().port()))]),
    );
    let cam = wait_for_camera_model(&mcp, STREAM_TIMEOUT);
    assert_eq!(cam["model"], "ONVIF-IPC-100");
    wait_for_main_stream_connected(&mcp, STREAM_TIMEOUT);
    assert_talkback_evaluation(
        &server.base_url(),
        &mcp,
        proto::TalkbackStatus::Unsupported,
        proto::TalkbackMethod::Unspecified,
        "No talkback",
        "ONVIF/RTSP",
    );
    assert_no_speaker_rejects_start(&server.base_url());
}
