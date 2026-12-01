use dahua::events::{Decoder, Event, EventAction, EventCode, PartKind};
use dahua::{Channel, Kind};

#[test]
fn decodes_multipart_with_quoted_boundary_and_one_byte_reads() {
    let stream = b"--myboundary\r\n\
        Content-Type: text/plain\r\n\
        Content-Length: 40\r\n\
        \r\n\
        Code=VideoMotion;action=Start;index=0\r\n\
        \r\n--myboundary--\r\n";

    let mut decoder = Decoder::new("multipart/x-mixed-replace; boundary=\"myboundary\"")
        .expect("quoted boundary accepted");
    let mut parts = Vec::new();
    for byte in stream.iter().copied() {
        decoder.push([byte]).expect("push 1 byte");
        while let Some(part) = decoder.next_part().expect("next_part") {
            parts.push(part);
        }
    }
    decoder.finish().expect("clean finish");
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].kind(), PartKind::Text);
    let events = parts[0].events().expect("event parsing");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].code, EventCode::VideoMotion);
    assert_eq!(events[0].action, Some(EventAction::Start));
    assert_eq!(events[0].channel(), Some(Channel::new(1).unwrap()));
}

#[test]
fn handles_omitted_blank_line_between_headers_and_code_payload() {
    let payload = b"Code=SmartMotionHuman;action=Start;index=1\r\n";
    let stream = format!(
        "--myboundary\r\n\
         Content-Type: text/plain\r\n\
         Content-Length: {}\r\n\
         {}--myboundary--\r\n",
        payload.len(),
        std::str::from_utf8(payload).unwrap()
    );

    let mut decoder = Decoder::new("multipart/x-mixed-replace; boundary=myboundary").unwrap();
    let mut parts = Vec::new();
    for byte in stream.as_bytes().iter().copied() {
        decoder.push([byte]).unwrap();
        while let Some(part) = decoder.next_part().unwrap() {
            parts.push(part);
        }
    }
    decoder.finish().unwrap();
    assert_eq!(parts.len(), 1);
    let event = &parts[0].events().unwrap()[0];
    assert_eq!(event.code, EventCode::SmartMotionHuman);
    assert_eq!(event.channel(), Some(Channel::new(2).unwrap()));
}

#[test]
fn handles_injected_midstream_http_200_blocks() {
    let stream = b"--myboundary\r\n\
        Content-Type: text/plain\r\n\
        Content-Length: 39\r\n\
        \r\n\
        Code=VideoMotion;action=Start;index=0\r\n\
        \r\n\
        HTTP/1.1 200 OK\r\n\
        Content-Type: multipart/x-mixed-replace; boundary=nextbound\r\n\
        \r\n\
        --nextbound\r\n\
        HTTP/1.0 200 OK\r\n\
        Content-Type: text/plain\r\n\
        Content-Length: 34\r\n\
        \r\n\
        Code=Invite;action=Pulse;index=0\r\n\
        \r\n--nextbound--\r\n";

    let mut decoder = Decoder::new("multipart/x-mixed-replace; boundary=myboundary").unwrap();
    let mut events = Vec::new();
    for byte in stream.iter().copied() {
        decoder.push([byte]).unwrap();
        while let Some(part) = decoder.next_part().unwrap() {
            events.extend(part.events().unwrap());
        }
    }
    decoder.finish().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].code, EventCode::VideoMotion);
    assert_eq!(events[1].code, EventCode::Invite);
    assert_eq!(events[1].action, Some(EventAction::Pulse));
}

#[test]
fn parses_multiline_data_json_and_preserves_unknown_codes() {
    let body = br#"Code=CrossLineDetection;action=Start;index=0;data={
  "Class" : "Normal",
  "Note" : "semi;colon;inside",
  "UTC" : 1705322096
}
Code=VendorCustomXYZ;action=Notify;index=2"#;

    let events = Event::parse_all(body).expect("multi-record parse");
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].code, EventCode::CrossLineDetection);
    assert_eq!(
        events[0]
            .data
            .as_ref()
            .and_then(|v| v.get("Note"))
            .and_then(|v| v.as_str()),
        Some("semi;colon;inside")
    );
    assert_eq!(
        events[1].code,
        EventCode::Other("VendorCustomXYZ".to_owned())
    );
    assert_eq!(
        events[1].action,
        Some(EventAction::Other("Notify".to_owned()))
    );
    assert_eq!(events[1].channel(), Some(Channel::new(3).unwrap()));
}

#[test]
fn normalizes_all_documented_event_codes() {
    let expected = [
        ("VideoMotion", EventCode::VideoMotion),
        ("VideoMotionInfo", EventCode::VideoMotionInfo),
        ("AudioMutation", EventCode::AudioMutation),
        ("SmartMotionHuman", EventCode::SmartMotionHuman),
        ("SmartMotionVehicle", EventCode::SmartMotionVehicle),
        ("CrossLineDetection", EventCode::CrossLineDetection),
        ("CrossRegionDetection", EventCode::CrossRegionDetection),
        ("FaceDetection", EventCode::FaceDetection),
        ("VideoBlind", EventCode::VideoBlind),
        ("VideoLoss", EventCode::VideoLoss),
        ("AlarmLocal", EventCode::AlarmLocal),
        ("Invite", EventCode::Invite),
        ("CallNoAnswered", EventCode::CallNoAnswered),
        ("Hangup", EventCode::Hangup),
        ("BackKeyLight", EventCode::BackKeyLight),
        ("AccessControl", EventCode::AccessControl),
    ];
    for (wire, normalized) in expected {
        assert_eq!(EventCode::from_code(wire), normalized);
        assert_eq!(normalized.as_str(), wire);
    }
}

#[test]
fn rejects_non_200_injected_http_block_and_unterminated_stream() {
    let bad = b"HTTP/1.1 500 Internal Server Error\r\nContent-Type: text/plain\r\n\r\n";
    let mut decoder = Decoder::new("multipart/x-mixed-replace; boundary=b").unwrap();
    decoder.push(bad).unwrap();
    assert_eq!(decoder.next_part().unwrap_err().kind(), Kind::Protocol);

    let mut incomplete = Decoder::new("multipart/x-mixed-replace; boundary=b").unwrap();
    incomplete
        .push(b"--b\r\nContent-Type: text/plain\r\n\r\nCode=VideoMotion")
        .unwrap();
    assert!(incomplete.next_part().unwrap().is_none());
    assert_eq!(incomplete.finish().unwrap_err().kind(), Kind::Protocol);
}
