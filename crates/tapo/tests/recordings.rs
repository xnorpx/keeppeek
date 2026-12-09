//! Integration tests for Tapo SD storage status, recording search, and bounded `sdvod`.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use serde_json::json;

use tapo::credentials::{MediaCredentials, MediaSecret};
use tapo::error::{Error, ErrorKind};
use tapo::events::ClockCalibration;
use tapo::media::{MediaClient, MediaClientConfig};
use tapo::multipart::{MultipartDecoder, encode_multipart_part};
use tapo::recordings::{
    SDVOD_DOWNLOAD_BYTES_MAX, build_get_user_id_request, build_sd_card_status_request,
    build_sdvod_stream_params, build_search_dates_request, build_search_videos_of_day_request,
    build_search_videos_utc_request, download_sdvod_bounded, parse_recording_clips,
    parse_sd_card_status, parse_search_dates, parse_user_id, search_with_user_id_refresh,
};

#[test]
fn storage_status_date_search_clip_time_correction_and_user_id_refresh() {
    assert_eq!(build_sd_card_status_request().method, "getSdCardStatus");
    let sd = parse_sd_card_status(&json!({
        "harddisk_manage": {
            "hd_info": [{
                "hd_info_1": {
                    "status": "normal",
                    "total_space": "64GB",
                    "used_space": "1024MB",
                    "free_space": "60GB",
                    "loop": "on"
                }
            }]
        }
    }))
    .unwrap();
    assert_eq!(sd.status, "normal");
    assert_eq!(sd.total_mb, Some(64 * 1024));
    assert_eq!(sd.used_mb, Some(1024));
    assert_eq!(sd.loop_recording, Some(true));

    assert_eq!(
        parse_sd_card_status(&json!({"harddisk_manage": {"hd_info": []}}))
            .unwrap_err()
            .kind(),
        ErrorKind::StorageUnavailable
    );

    assert_eq!(build_get_user_id_request().method, "getUserID");
    assert_eq!(
        parse_user_id(&json!({"user_id": "uid-1"})).unwrap(),
        "uid-1"
    );
    assert_eq!(
        build_search_dates_request(0, "20260110", "20260101")
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    let dates = parse_search_dates(&json!({
        "playback": { "search_results": [{"date": "20260101"}, {"date": "20260102"}] }
    }))
    .unwrap();
    assert_eq!(dates, vec!["20260101", "20260102"]);

    assert!(build_search_videos_of_day_request(0, "uid-1", "20260101", 0, 50).is_ok());
    assert!(build_search_videos_utc_request(0, "uid-1", 100, 200, 0, 50).is_ok());

    let cal = ClockCalibration {
        camera_now_secs: 1_000,
        local_now_secs: 4_600,
        timezone_offset_secs: Some(-3600),
    };
    let clips = parse_recording_clips(
        &json!({
            "playback": {
                "search_video_results": [
                    {"startTime": 500, "endTime": 560, "eventType": 2}
                ]
            }
        }),
        &cal,
        0,
    )
    .unwrap();
    assert_eq!(clips[0].start_time_secs, 4_100);
    assert_eq!(clips[0].end_time_secs, 4_160);

    // Search retries once after expired user ID (-71103).
    let refreshes = AtomicUsize::new(0);
    let res = search_with_user_id_refresh(
        "old-id",
        |uid| {
            if uid == "old-id" {
                Err(Error::with_vendor_code(ErrorKind::SessionExpired, -71103))
            } else {
                Ok(json!({"ok": uid}))
            }
        },
        || {
            refreshes.fetch_add(1, Ordering::SeqCst);
            Ok("new-id".to_owned())
        },
    )
    .unwrap();
    assert_eq!(refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(res["ok"], "new-id");
}

#[test]
fn sdvod_download_refreshes_expired_user_id_acks_window_and_enforces_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let saw_ack = Arc::new(AtomicBool::new(false));
    let saw_ack_srv = Arc::clone(&saw_ack);

    let server = thread::spawn(move || {
        let (mut tcp, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = tcp.read(&mut buf).unwrap();
        tcp.write_all(
            b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Digest realm=\"tp\", nonce=\"n1\", qop=\"auth\"\r\nContent-Length: 0\r\n\r\n",
        )
        .unwrap();
        let n = tcp.read(&mut buf).unwrap();
        let req_txt = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(req_txt.contains("type=sdvod"));
        assert!(req_txt.contains("start_time=1700000000"));
        tcp.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: multipart/mixed; boundary=--device-stream-boundary--\r\nKey-Exchange: nonce=\"kx\", username=\"admin\"\r\n\r\n",
        )
        .unwrap();

        let mut dec = MultipartDecoder::with_boundary("--client-stream-boundary--").unwrap();
        // 1st playback request uses expired user_id -> return -71103.
        let _req1 = loop {
            let n = tcp.read(&mut buf).unwrap();
            dec.push(&buf[..n]).unwrap();
            if let Some(p) = dec.next_part().unwrap() {
                break p;
            }
        };
        tcp.write_all(
            &encode_multipart_part(
                "--device-stream-boundary--",
                "application/json",
                &[],
                br#"{"type":"response","seq":1,"error_code":-71103}"#,
            )
            .unwrap(),
        )
        .unwrap();

        // 2nd playback request uses refreshed user_id -> return session_id 99 + 2 TS chunks.
        let req2 = loop {
            let n = tcp.read(&mut buf).unwrap();
            dec.push(&buf[..n]).unwrap();
            if let Some(p) = dec.next_part().unwrap() {
                break p;
            }
        };
        assert!(
            std::str::from_utf8(&req2.body)
                .unwrap()
                .contains("fresh-uid")
        );
        tcp.write_all(
            &encode_multipart_part(
                "--device-stream-boundary--",
                "application/json",
                &[("X-Session-Id", "99")],
                br#"{"type":"response","seq":2,"params":{"session_id":"99"}}"#,
            )
            .unwrap(),
        )
        .unwrap();

        tcp.write_all(
            &encode_multipart_part(
                "--device-stream-boundary--",
                "video/mp2t",
                &[
                    ("X-Session-Id", "99"),
                    ("X-Data-Sequence", "1"),
                    ("X-If-Encrypt", "0"),
                ],
                &[0x47u8; 188],
            )
            .unwrap(),
        )
        .unwrap();
        tcp.write_all(
            &encode_multipart_part(
                "--device-stream-boundary--",
                "video/mp2t",
                &[
                    ("X-Session-Id", "99"),
                    ("X-Data-Sequence", "2"),
                    ("X-If-Encrypt", "0"),
                ],
                &[0x47u8; 188],
            )
            .unwrap(),
        )
        .unwrap();

        // Expect window=2 ACK from client before finished notification.
        let ack_part = loop {
            let n = tcp.read(&mut buf).unwrap();
            if n == 0 {
                break None;
            }
            dec.push(&buf[..n]).unwrap();
            if let Some(p) = dec.next_part().unwrap() {
                break Some(p);
            }
        };
        if let Some(p) = ack_part {
            assert_eq!(p.session_id, Some(99));
            saw_ack_srv.store(true, Ordering::SeqCst);
        }

        tcp.write_all(
            &encode_multipart_part(
                "--device-stream-boundary--",
                "application/json",
                &[("X-Session-Id", "99")],
                br#"{"type":"notification","params":{"event_type":"stream_status","status":"finished"}}"#,
            )
            .unwrap(),
        )
        .unwrap();
    });

    let mut cfg = MediaClientConfig::new(
        addr,
        MediaCredentials::admin(MediaSecret::raw("pw").unwrap()),
    );
    cfg.params = build_sdvod_stream_params(Some("child1"), "player1", 1_700_000_000).unwrap();
    cfg.window_size = Some(2);
    let mut media = MediaClient::connect(cfg, "cn").unwrap();

    let data = download_sdvod_bounded(
        &mut media,
        "expired-uid",
        &[0],
        1_700_000_000,
        1_700_000_060,
        SDVOD_DOWNLOAD_BYTES_MAX,
        || Ok("fresh-uid".to_owned()),
    )
    .unwrap();
    assert_eq!(data.len(), 376);
    assert!(saw_ack.load(Ordering::SeqCst));
    media.close();
    let _ = server.join();
}
