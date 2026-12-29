//! Exercises the negotiated socket boundary with two in-memory ICE/DTLS peers.
use super::*;
use str0m::media::Direction;

struct NegotiatedPeers {
    server: Rtc,
    browser: Rtc,
    channels: SessionChannels,
    audio_mid: Mid,
    video_mid: Mid,
    answer_sdp: String,
    now: Instant,
    events: Vec<Event>,
}

impl NegotiatedPeers {
    fn new() -> Self {
        Self::new_with_client_config(rtc_config())
    }

    fn new_with_client_config(browser_config: RtcConfig) -> Self {
        let now = Instant::now();
        let mut browser = browser_config.build(now);
        let mut server = rtc_config().set_ice_lite(true).build(now);
        for (rtc, port) in [(&mut browser, 12001), (&mut server, 12002)] {
            rtc.add_local_candidate(
                Candidate::host(SocketAddr::from(([127, 0, 0, 1], port)), "udp").unwrap(),
            )
            .unwrap();
        }
        let channels = configure_session_channels(&mut server);
        let mut changes = browser.sdp_api();
        let audio_mid = changes.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let video_mid = changes.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        for config in session_channel_configs() {
            changes.add_channel_with_config(config);
        }
        let (offer, pending) = changes.apply().unwrap();
        let answer = server.sdp_api().accept_offer(offer).unwrap();
        let answer_sdp = answer.to_sdp_string();
        browser.sdp_api().accept_answer(pending, answer).unwrap();
        let mut pair = Self {
            server,
            browser,
            channels,
            audio_mid,
            video_mid,
            answer_sdp,
            now,
            events: Vec::new(),
        };
        for _ in 0..1000 {
            pair.step();
            if pair.server.channel(channels.reliable_data).is_some()
                && pair.server.is_connected()
                && pair.browser.is_connected()
            {
                return pair;
            }
        }
        panic!("negotiated RTC fixture timed out");
    }

    fn step(&mut self) {
        self.now += Duration::from_millis(5);
        self.server.handle_input(Input::Timeout(self.now)).unwrap();
        drain_peer(&mut self.server, &mut self.browser, self.now, None);
        self.browser.handle_input(Input::Timeout(self.now)).unwrap();
        drain_peer(
            &mut self.browser,
            &mut self.server,
            self.now,
            Some(&mut self.events),
        );
    }

    fn admit(
        &mut self,
        path: CameraPath,
        permit: Option<MediaPermit>,
        media: &mut ApiMediaRuntime,
    ) {
        match path {
            CameraPath::RtpAudio => self.admit_audio(permit, media),
            CameraPath::RtpVideo => self.admit_video(permit, media),
            CameraPath::EventNotification => self.admit_event(permit, media),
            CameraPath::Reliable => self.admit_data(DataChannelTarget::Reliable, permit, media),
            CameraPath::Unreliable => self.admit_data(DataChannelTarget::Unreliable, permit, media),
        }
    }

    fn admit_audio(&mut self, permit: Option<MediaPermit>, media: &mut ApiMediaRuntime) {
        let (tx, rx) = bounded(1);
        tx.send(GuardedMedia {
            timing: None,
            value: WebRtcAudioFrame {
                codec: WebRtcAudioCodec::G711Alaw,
                sample_rate_hz: 8000,
                channel_count: 1,
                duration: Some(Duration::from_millis(20)),
                timestamp: Some(Duration::from_secs(1)),
                received_at: self.now,
                data: Bytes::copy_from_slice(&[0xd5; 160]),
            },
            permit,
        })
        .unwrap();
        let mut track = AudioTrackRuntime {
            track_id: TrackId::parse("audio".into()).unwrap(),
            rx,
            source: Source {
                camera_ip: std::net::Ipv4Addr::LOCALHOST.into(),
                stream: StreamKind::Main,
            },
            timing: live_timing::Queue::new(Arc::default()),
            clock: live_timing::AudioClock::default(),
            delivery: TrackDelivery::Rtp(self.audio_mid),
            aac_specific_config: None,
            aac_to_opus: None,
        };
        assert!(
            drive_audio_track_runtime(
                &mut self.server,
                &mut track,
                true,
                self.now,
                &mut media.permits
            )
            .unwrap()
            .wrote_media
        );
    }

    fn admit_video(&mut self, permit: Option<MediaPermit>, media: &mut ApiMediaRuntime) {
        let frame = MediaFrame {
            codec: VideoCodec::H264,
            is_keyframe: true,
            timestamp: Some(Duration::from_secs(1)),
            received_at: self.now,
            data: test_media_frame_data(MediaFrameData {
                permit,
                ..MediaFrameData::new(Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]))
            }),
        };
        assert!(
            write_frame(
                &mut self.server,
                Some(self.video_mid),
                &frame,
                &mut MediaClock::default(),
                None,
                &mut media.permits
            )
            .unwrap()
        );
    }

    fn admit_event(&mut self, permit: Option<MediaPermit>, media: &mut ApiMediaRuntime) {
        media
            .enqueue_event(OutboundEventDelivery {
                permit,
                event: keeppeek_proto::Event {
                    subscription_id: Some("events".into()),
                    source_id: "front".into(),
                    ..Default::default()
                },
                attachment_target: None,
                attachment_bytes: None,
                additional_attachments: Vec::new(),
                guard: EventDeliveryGuard::default(),
            })
            .unwrap();
        media
            .flush_control_notifications(|bytes| {
                Ok(self
                    .server
                    .channel(self.channels.control)
                    .unwrap()
                    .write(true, bytes)?)
            })
            .unwrap();
        assert!(media.control_notifications.is_empty());
    }

    fn admit_data(
        &mut self,
        target: DataChannelTarget,
        permit: Option<MediaPermit>,
        media: &mut ApiMediaRuntime,
    ) {
        media
            .outbound
            .push_back(QueuedApiData::Message(QueuedDataMessage {
                group: "camera".into(),
                target,
                lifetime: None,
                payload: GuardedMedia {
                    value: keeppeek_media_core::buffer_pool::adopt(
                        b"authorized fixture audio".to_vec(),
                    ),
                    timing: None,
                    permit,
                },
            }));
        media
            .flush_outbound(&mut self.server, self.channels, Instant::now())
            .unwrap();
        assert!(media.outbound.is_empty());
    }
}

#[derive(Clone, Copy, Debug)]
enum CameraPath {
    RtpAudio,
    RtpVideo,
    Reliable,
    Unreliable,
    EventNotification,
}

fn drain_peer(from: &mut Rtc, to: &mut Rtc, now: Instant, mut events: Option<&mut Vec<Event>>) {
    for _ in 0..256 {
        match from.poll_output().unwrap() {
            Output::Timeout(_) => return,
            Output::Event(event) => {
                if let Some(target) = events.as_deref_mut() {
                    target.push(event);
                }
            }
            Output::Transmit(tx) => {
                to.handle_input(Input::Receive(
                    now,
                    Receive {
                        proto: tx.proto,
                        source: tx.source,
                        destination: tx.destination,
                        contents: (&tx.contents[..]).try_into().unwrap(),
                    },
                ))
                .unwrap();
                from.recycle(tx);
            }
        }
    }
    panic!("negotiated RTC output exceeded fixture bounds");
}

#[test]
fn negotiated_audio_video_and_reliable_payloads_reach_the_other_peer() {
    let mut pair = NegotiatedPeers::new();
    let payload = b"authorized fixture audio";
    let mut media = ApiMediaRuntime::default();
    for path in [
        CameraPath::RtpAudio,
        CameraPath::RtpVideo,
        CameraPath::Reliable,
    ] {
        pair.admit(path, None, &mut media);
    }
    for _ in 0..250 {
        pair.step();
        let audio = pair.events.iter().any(
            |e| matches!(e,Event::MediaData(m) if m.mid==pair.audio_mid && m.data.as_ref()==[0xd5;160]),
        );
        let data = pair
            .events
            .iter()
            .any(|e| matches!(e,Event::ChannelData(m) if m.data==payload));
        let video = pair.events.iter().any(|e| matches!(e,Event::MediaData(m) if m.mid==pair.video_mid && m.data.ends_with(&[0x65,0x88,0x84,0x21])));
        if audio && video && data {
            return;
        }
    }
    panic!("all admitted transport paths should deliver");
}

#[test]
fn negotiated_camera_paths_require_their_original_epoch_at_udp_handoff() {
    for path in [
        CameraPath::RtpAudio,
        CameraPath::RtpVideo,
        CameraPath::Reliable,
        CameraPath::Unreliable,
        CameraPath::EventNotification,
    ] {
        let registry = Arc::new(PrivacyRegistry::new(Default::default()).unwrap());
        let mut pair = NegotiatedPeers::new();
        let mut media = ApiMediaRuntime::default();
        pair.admit(path, registry.media_permit("front".into()), &mut media);
        // The RTC now owns the accepted media. A zero-length or absent datagram is insufficient evidence.
        for _ in 0..250 {
            pair.now += Duration::from_millis(5);
            pair.server.handle_input(Input::Timeout(pair.now)).unwrap();
            let mut tx = None;
            loop {
                match pair.server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(_) => {}
                    Output::Transmit(packet) => {
                        tx = Some(packet);
                        break;
                    }
                }
            }
            let Some(packet) = tx else {
                continue;
            };
            assert!(!packet.contents.is_empty());
            let mut other = TransportPermits::default();
            other
                .remember(registry.media_permit("back".into()).as_ref())
                .unwrap();
            registry
                .replace_profile_overrides([("front".into(), true)].into())
                .unwrap();
            let receiver = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let destination = receiver.local_addr().unwrap();
            assert_blocked_datagram(&media.permits, &sender, &receiver, &packet.contents, path);
            let mut buf = [0; 2048];
            receiver
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            send_datagram(&other, &sender, &packet.contents, destination).unwrap();
            let length = receiver.recv(&mut buf).unwrap();
            assert_eq!(&buf[..length], &packet.contents[..]);
            registry
                .replace_profile_overrides(Default::default())
                .unwrap();
            assert_blocked_datagram(&media.permits, &sender, &receiver, &packet.contents, path);
            break;
        }
        assert!(registry.media_permit("front".into()).is_some());
        // Verify that at least one actual datagram reached the test above, even if it was denied.
        assert!(
            media.permits.send(|| Ok(())).is_err(),
            "{path:?} did not exercise UDP handoff"
        );
    }
}

fn assert_blocked_datagram(
    permits: &TransportPermits,
    sender: &UdpSocket,
    receiver: &UdpSocket,
    packet: &[u8],
    path: CameraPath,
) {
    let destination = receiver.local_addr().unwrap();
    assert!(
        send_datagram(permits, sender, packet, destination).is_err(),
        "{path:?}"
    );
    let mut buf = [0; 2048];
    receiver
        .set_read_timeout(Some(Duration::from_millis(25)))
        .unwrap();
    let outcome = receiver.recv(&mut buf);
    assert!(
        matches!(outcome, Err(ref e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)),
        "{path:?} should leave the UDP socket quiet, received {outcome:?}"
    );
}

#[test]
fn independent_historical_delivery_remains_available_under_its_existing_access_policy() {
    let registry = Arc::new(PrivacyRegistry::default());
    registry
        .replace_profile_overrides([("front".into(), true)].into())
        .unwrap();
    let mut pair = NegotiatedPeers::new();
    let mut media = ApiMediaRuntime::default();
    pair.admit(CameraPath::Reliable, None, &mut media);
    for _ in 0..250 {
        pair.step();
        if pair.events.iter().any(|event| matches!(event,Event::ChannelData(data) if data.data==b"authorized fixture audio")) {
            assert!(media.permits.send(||Ok(())).is_ok());
            return;
        }
    }
    panic!("independently authorized stored data did not reach the viewer");
}

#[test]
fn negotiated_rtp_carries_dd_motion_and_rfc6464_audio_level() {
    let mut pair = NegotiatedPeers::new();
    assert!(
        pair.answer_sdp.contains(motion::MOTION_EXTENSION_URI),
        "expected str0m-to-str0m answer SDP to negotiate {}",
        motion::MOTION_EXTENSION_URI
    );
    let mut media = ApiMediaRuntime::default();
    let frame = MediaFrame {
        codec: VideoCodec::H264,
        is_keyframe: true,
        timestamp: Some(Duration::from_secs(1)),
        received_at: pair.now,
        data: test_media_frame_data(MediaFrameData {
            permit: None,
            ..MediaFrameData::new(Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]))
        }),
    };
    let expected_motion = motion::MotionExtension::from_label("person").unwrap();
    assert!(
        write_frame_with_motion(
            &mut pair.server,
            Some(pair.video_mid),
            &frame,
            &mut MediaClock::default(),
            None,
            &mut media.permits,
            Some(expected_motion),
        )
        .unwrap()
    );
    // Loud G.711 A-law sample (0x00) produces non-silent RFC 6464 audio level.
    let (audio_tx, audio_rx) = bounded(1);
    audio_tx
        .send(GuardedMedia {
            timing: None,
            value: WebRtcAudioFrame {
                codec: WebRtcAudioCodec::G711Alaw,
                sample_rate_hz: 8000,
                channel_count: 1,
                duration: Some(Duration::from_millis(20)),
                timestamp: Some(Duration::from_secs(1)),
                received_at: pair.now,
                data: Bytes::copy_from_slice(&[0x00; 160]),
            },
            permit: None,
        })
        .unwrap();
    let mut audio_track = AudioTrackRuntime {
        track_id: TrackId::parse("audio".into()).unwrap(),
        rx: audio_rx,
        source: Source {
            camera_ip: Ipv4Addr::LOCALHOST.into(),
            stream: StreamKind::Main,
        },
        timing: live_timing::Queue::new(Arc::default()),
        clock: live_timing::AudioClock::default(),
        delivery: TrackDelivery::Rtp(pair.audio_mid),
        aac_specific_config: None,
        aac_to_opus: None,
    };
    assert!(
        drive_audio_track_runtime(
            &mut pair.server,
            &mut audio_track,
            true,
            pair.now,
            &mut media.permits,
        )
        .unwrap()
        .wrote_media
    );

    let mut saw_video_exts = false;
    let mut saw_audio_level = false;
    for _ in 0..250 {
        pair.step();
        for event in &pair.events {
            if let Event::MediaData(media) = event {
                let has_dd = media
                    .ext_vals
                    .user_values
                    .get::<dependency_descriptor::DependencyDescriptor>()
                    .is_some();
                let motion_ext = media
                    .ext_vals
                    .user_values
                    .get::<motion::MotionExtension>()
                    .copied();
                if media.mid == pair.video_mid && has_dd && motion_ext == Some(expected_motion) {
                    saw_video_exts = true;
                }
                if media.mid == pair.audio_mid && media.ext_vals.audio_level.is_some() {
                    saw_audio_level = true;
                }
            }
        }
        if saw_video_exts && saw_audio_level {
            return;
        }
    }
    panic!(
        "expected DD + motion on video ({saw_video_exts}) and RFC 6464 audio level on audio ({saw_audio_level})"
    );
}

#[test]
fn browser_offer_without_motion_ext_negotiates_and_streams_video_cleanly() {
    let (provider, cert) = shared_dtls_identity();
    let mut browser_config = RtcConfig::new()
        .set_crypto_provider(provider)
        .set_snap_enabled(true)
        .set_dtls_version(DtlsVersion::Auto)
        .set_sctp_max_buffered_amount(SCTP_MAX_BUFFERED_AMOUNT_BYTES)
        .clear_codecs()
        .enable_pcma(true, false)
        .enable_pcmu(true, false)
        .enable_opus(true, false)
        .enable_h264(true)
        .enable_h265(true)
        .set_extension(
            dependency_descriptor::DD_EXTENSION_ID,
            Extension::with_serializer(
                dependency_descriptor::DD_EXTENSION_URI,
                dependency_descriptor::DependencyDescriptorSerializer,
            ),
        );
    if let Some(cert) = cert {
        browser_config = browser_config.set_dtls_cert(cert);
    }

    let mut pair = NegotiatedPeers::new_with_client_config(browser_config);
    assert!(
        !pair.answer_sdp.contains(motion::MOTION_EXTENSION_URI),
        "server must omit {} when browser offer does not advertise it",
        motion::MOTION_EXTENSION_URI
    );

    let mut media = ApiMediaRuntime::default();
    let frame = MediaFrame {
        codec: VideoCodec::H264,
        is_keyframe: true,
        timestamp: Some(Duration::from_secs(1)),
        received_at: pair.now,
        data: test_media_frame_data(MediaFrameData {
            permit: None,
            ..MediaFrameData::new(Bytes::from_static(&[0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21]))
        }),
    };
    assert!(
        write_frame_with_motion(
            &mut pair.server,
            Some(pair.video_mid),
            &frame,
            &mut MediaClock::default(),
            None,
            &mut media.permits,
            Some(motion::MotionExtension::from_label("person").unwrap()),
        )
        .unwrap()
    );

    for _ in 0..250 {
        pair.step();
        for event in &pair.events {
            if let Event::MediaData(media) = event
                && media.mid == pair.video_mid
            {
                assert!(
                    media
                        .ext_vals
                        .user_values
                        .get::<dependency_descriptor::DependencyDescriptor>()
                        .is_some(),
                    "expected DD extension on video even without motion-v1"
                );
                assert_eq!(
                    media.ext_vals.user_values.get::<motion::MotionExtension>(),
                    None
                );
                return;
            }
        }
    }
    panic!("expected video frame with DD and without motion-v1 extension");
}

#[test]
fn live_metadata_privacy_mode_and_clear_zero_fail_closed() {
    let store = stream_metadata::LiveMetadataStore::default();
    let ip: IpAddr = "192.0.2.90".parse().unwrap();
    let now = Instant::now();
    store.set_camera_hints(
        ip,
        stream_metadata::HINT_MOTION | stream_metadata::HINT_PERSON,
        now,
    );
    store.record_audio_level(ip, 22, true, now);
    store.record_motion_object(ip, "dog", true, now);

    let allowed = store.snapshot_for_notification(ip, "cam-90", true, now, 123);
    assert_eq!(allowed.active_hints, vec!["motion", "person"]);
    assert!(allowed.audio_present);
    assert_eq!(
        store.snapshot_motion_for_rtp(ip, true, now),
        motion::MotionExtension(18)
    );

    assert_eq!(
        store.snapshot_motion_for_rtp(ip, false, now),
        motion::MotionExtension::NONE
    );
    let masked_notif = store.snapshot_for_notification(ip, "cam-90", false, now, 123);
    assert!(masked_notif.active_hints.is_empty());
    assert!(!masked_notif.audio_present);
    assert!(!masked_notif.sound_activity);
    assert_eq!(
        masked_notif.audio_level_dbov,
        u32::from(stream_metadata::AUDIO_LEVEL_SILENCE_DBOV)
    );

    store.clear_camera(ip);
    let cleared = store.snapshot_for_notification(ip, "cam-90", true, now, 123);
    assert!(cleared.active_hints.is_empty());
    assert!(!cleared.audio_present);
    assert_eq!(
        store.snapshot_motion_for_rtp(ip, true, now),
        motion::MotionExtension::NONE
    );
}
