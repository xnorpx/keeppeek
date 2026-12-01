use dahua::audio::{
    AUDIO_FRAME_BYTES_MAX, G711Codec, TalkbackSelection, encode_http_chunk, frame_g711,
    negotiate_talkback, post_audio_request_head,
};
use dahua::record::{AudioOutputCaps, EncodeConfig, Record};
use dahua::{Channel, Kind};

#[test]
fn negotiates_talkback_only_with_positive_evidence() {
    let ch1 = Channel::new(1).unwrap();
    let ch2 = Channel::new(2).unwrap();

    let unsupported =
        AudioOutputCaps::from_record(&Record::parse(b"collect=0\r\n").unwrap()).unwrap();
    assert_eq!(
        negotiate_talkback(&unsupported, None, ch1)
            .unwrap_err()
            .kind(),
        Kind::Unsupported
    );

    let caps_with_format = AudioOutputCaps::from_record(
        &Record::parse(
            b"collect=1\r\n\
              table.AudioOutput[0].Support=true\r\n\
              table.AudioOutput[0].Compression=G.711A\r\n\
              table.AudioOutput[0].Frequency=8000\r\n",
        )
        .unwrap(),
    )
    .unwrap();
    let selected = negotiate_talkback(&caps_with_format, None, ch1).unwrap();
    assert_eq!(
        selected,
        TalkbackSelection {
            channel: ch1,
            codec: G711Codec::Pcma,
            sample_rate_hz: 8000,
        }
    );
    assert_eq!(
        negotiate_talkback(&caps_with_format, None, ch2)
            .unwrap_err()
            .kind(),
        Kind::Unsupported
    );

    let caps_collect_only =
        AudioOutputCaps::from_record(&Record::parse(b"collect=1\r\n").unwrap()).unwrap();
    assert_eq!(
        negotiate_talkback(&caps_collect_only, None, ch1)
            .unwrap_err()
            .kind(),
        Kind::Unsupported
    );

    let encode = EncodeConfig::from_record(
        &Record::parse(
            b"table.Encode[0].MainFormat[0].AudioEnable=true\r\n\
              table.Encode[0].MainFormat[0].Audio.Compression=G.711Mu\r\n\
              table.Encode[0].MainFormat[0].Audio.Frequency=8000\r\n",
        )
        .unwrap(),
    )
    .unwrap();
    let selected_from_encode = negotiate_talkback(&caps_collect_only, Some(&encode), ch1).unwrap();
    assert_eq!(selected_from_encode.codec, G711Codec::Pcmu);
    assert_eq!(selected_from_encode.sample_rate_hz, 8000);
}

#[test]
fn g711_framing_and_post_audio_headers_respect_bounds() {
    let ch1 = Channel::new(1).unwrap();
    let padded = frame_g711(G711Codec::Pcmu, &[0x12, 0x34], 4).unwrap();
    assert_eq!(padded, vec![0x12, 0x34, 0xff, 0xff]);

    let padded_a = frame_g711(G711Codec::Pcma, &[0x12], 3).unwrap();
    assert_eq!(padded_a, vec![0x12, 0xd5, 0xd5]);

    assert_eq!(
        encode_http_chunk(&[]).unwrap_err().kind(),
        Kind::InvalidInput
    );
    assert_eq!(
        encode_http_chunk(&vec![0u8; AUDIO_FRAME_BYTES_MAX + 1])
            .unwrap_err()
            .kind(),
        Kind::ResponseTooLarge
    );

    let chunk = encode_http_chunk(b"abcd").unwrap();
    assert_eq!(chunk, b"4\r\nabcd\r\n");

    let head =
        post_audio_request_head("127.0.0.1:80", ch1, G711Codec::Pcma, None, true, None).unwrap();
    assert!(head.starts_with(
        "POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=1 HTTP/1.1\r\n"
    ));
    assert!(head.contains("Content-Type: Audio/G.711A\r\n"));
    assert!(head.contains("Transfer-Encoding: chunked\r\n"));
}

#[cfg(feature = "ureq")]
#[test]
fn speaker_streams_chunks_and_closes_cleanly() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;
    use std::time::Duration;

    use dahua::Credentials;
    use dahua::blocking::Client;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut probe_sock, _) = listener.accept().unwrap();
        let mut buf = [0u8; 2048];
        let _ = probe_sock.read(&mut buf).unwrap();
        probe_sock
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\ncollect=1",
            )
            .unwrap();
        drop(probe_sock);

        let (mut audio_sock, _) = listener.accept().unwrap();
        let mut received = Vec::new();
        loop {
            let n = audio_sock.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            received.extend_from_slice(&buf[..n]);
            if received.windows(5).any(|w| w == b"0\r\n\r\n") {
                audio_sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                    )
                    .unwrap();
                break;
            }
        }
        String::from_utf8_lossy(&received).into_owned()
    });

    let mut client =
        Client::new(format!("http://{addr}"), Credentials::new("admin", "pass")).unwrap();
    let selection = TalkbackSelection {
        channel: Channel::new(1).unwrap(),
        codec: G711Codec::Pcmu,
        sample_rate_hz: 8000,
    };
    let mut speaker = client
        .open_speaker(selection, Duration::from_secs(5))
        .unwrap();
    speaker.send(&[0xff; 160]).unwrap();
    speaker.close().unwrap();

    let raw_request = server.join().unwrap();
    assert!(
        raw_request
            .contains("POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=1")
    );
    assert!(raw_request.contains("a0\r\n"));
    assert!(raw_request.ends_with("0\r\n\r\n"));
}
