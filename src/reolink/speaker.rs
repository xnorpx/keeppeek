use crate::webrtc::{
    Publisher, TalkbackRoute,
    audio::{AudioCodec, AudioFrame},
};
use reo_proto::{
    header::PacketHeader,
    session::{BcSession, Command, Input},
    stream::{StreamSubscription, StreamType},
    talk::{ImaAdpcmEncoder, TalkAbility, TalkCommand, TalkConfig, TalkEvent},
};
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const MAX_AGE: Duration = Duration::from_millis(250);
const OPEN_TIMEOUT: Duration = Duration::from_secs(10);
const RESET_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TalkbackTelemetry {
    pub blocks_sent: u64,
    pub dropped_samples: u64,
    pub underruns: u64,
    pub reset_timeouts: u64,
    pub duplex: crate::cameras::TalkbackDuplexMode,
}

pub(super) struct Talkback {
    channel: u8,
    stream_id: Option<u32>,
    subscription_pending: bool,
    negotiating_since: Option<Instant>,
    reset_deadline: Option<Instant>,
    route: Option<TalkbackRoute>,
    queued_route: Option<TalkbackRoute>,
    pending: Option<AudioFrame>,
    blocks: Option<SpeakerBlocks>,
    ready: bool,
    sequence: u16,
    telemetry: TalkbackTelemetry,
}

impl Talkback {
    pub(super) const fn new(channel: u8) -> Self {
        Self {
            channel,
            stream_id: None,
            subscription_pending: false,
            negotiating_since: None,
            reset_deadline: None,
            route: None,
            queued_route: None,
            pending: None,
            blocks: None,
            ready: false,
            sequence: 0,
            telemetry: TalkbackTelemetry {
                blocks_sent: 0,
                dropped_samples: 0,
                underruns: 0,
                reset_timeouts: 0,
                duplex: crate::cameras::TalkbackDuplexMode::Unknown,
            },
        }
    }

    pub(super) fn subscribed(
        &mut self,
        id: u32,
        session: &mut BcSession,
    ) -> Result<(), reo_proto::BcError> {
        self.subscription_pending = false;
        tracing::debug!(
            channel = self.channel,
            stream_id = id,
            has_route = self.route.is_some(),
            "reolink talkback stream subscribed"
        );
        if self.route.is_none() {
            return session
                .handle_input(Input::Command(Command::UnsubscribeStream { stream_id: id }));
        }
        self.stream_id = Some(id);
        session.handle_input(Input::Command(Command::Talk(TalkCommand::QueryAbility {
            channel: self.channel,
        })))
    }

    pub(super) fn observe(
        &mut self,
        event: TalkEvent,
        session: &mut BcSession,
        live: Option<&Publisher>,
        source: &str,
    ) -> Result<(), reo_proto::BcError> {
        match event {
            TalkEvent::Ability(ability) if self.stream_id.is_some() => {
                match select_profile(*ability, self.channel) {
                    Ok(config) => {
                        self.telemetry.duplex = if config.is_full_duplex() {
                            crate::cameras::TalkbackDuplexMode::FullDuplex
                        } else if reo_proto::talk::is_half_duplex_mode(&config.duplex) {
                            crate::cameras::TalkbackDuplexMode::HalfDuplex
                        } else {
                            crate::cameras::TalkbackDuplexMode::Unknown
                        };
                        tracing::debug!(
                            channel = self.channel,
                            ?config,
                            duplex = ?self.telemetry.duplex,
                            "selected reolink talkback profile"
                        );
                        self.blocks = Some(SpeakerBlocks::new(&config));
                        session.handle_input(Input::Command(Command::Talk(
                            TalkCommand::Configure(config),
                        )))?;
                    }
                    Err(error) => {
                        tracing::warn!(channel = self.channel, %error, "no compatible Reolink speaker profile");
                        self.fail(session, live, source)?;
                    }
                }
            }
            TalkEvent::Configured => {
                self.ready = self.blocks.is_some();
                self.negotiating_since = None;
                tracing::debug!(
                    channel = self.channel,
                    ready = self.ready,
                    "reolink talkback configured"
                );
            }
            // Reset is a reply to close(), which already discarded that route's audio.
            // A late reply can arrive after a replacement route has been configured.
            TalkEvent::Reset => {
                self.reset_deadline = None;
            }
            TalkEvent::Ability(_) => {}
        }
        Ok(())
    }

    pub(super) const fn has_active_route(&self) -> bool {
        self.route.is_some() || self.stream_id.is_some()
    }

    pub(super) const fn is_subscription_pending(&self) -> bool {
        self.subscription_pending
    }

    pub(super) fn retire_on_disconnect(&mut self, live: Option<&Publisher>, source: &str) {
        self.record_block_telemetry();
        if self.route.is_some() || self.telemetry.blocks_sent > 0 {
            tracing::debug!(
                channel = self.channel,
                blocks_sent = self.telemetry.blocks_sent,
                dropped_samples = self.telemetry.dropped_samples,
                underruns = self.telemetry.underruns,
                reset_timeouts = self.telemetry.reset_timeouts,
                duplex = ?self.telemetry.duplex,
                "retiring reolink talkback on disconnect"
            );
        }
        self.pending = None;
        self.blocks = None;
        self.ready = false;
        self.negotiating_since = None;
        self.reset_deadline = None;
        self.subscription_pending = false;
        self.stream_id = None;
        if let (Some(route), Some(live)) = (self.route.take(), live) {
            live.fail_talkback_route(source, &route);
        }
    }

    pub(super) fn subscription_rejected(
        &mut self,
        session: &mut BcSession,
        live: Option<&Publisher>,
        source: &str,
    ) -> Result<(), reo_proto::BcError> {
        self.subscription_pending = false;
        self.fail(session, live, source)
    }

    pub(super) fn fail(
        &mut self,
        session: &mut BcSession,
        live: Option<&Publisher>,
        source: &str,
    ) -> Result<(), reo_proto::BcError> {
        self.fail_at(session, live, source, Instant::now())
    }

    fn fail_at(
        &mut self,
        session: &mut BcSession,
        live: Option<&Publisher>,
        source: &str,
        now: Instant,
    ) -> Result<(), reo_proto::BcError> {
        if let (Some(route), Some(live)) = (self.route.as_ref(), live) {
            live.fail_talkback_route(source, route);
        }
        self.close_at(session, now)
    }

    fn record_block_telemetry(&mut self) {
        if let Some(blocks) = &mut self.blocks {
            self.telemetry.dropped_samples = self
                .telemetry
                .dropped_samples
                .saturating_add(std::mem::take(&mut blocks.dropped_samples));
            self.telemetry.underruns = self
                .telemetry
                .underruns
                .saturating_add(std::mem::take(&mut blocks.underruns));
        }
    }

    fn close_at(
        &mut self,
        session: &mut BcSession,
        now: Instant,
    ) -> Result<(), reo_proto::BcError> {
        self.record_block_telemetry();
        tracing::debug!(
            channel = self.channel,
            blocks_sent = self.telemetry.blocks_sent,
            dropped_samples = self.telemetry.dropped_samples,
            underruns = self.telemetry.underruns,
            reset_timeouts = self.telemetry.reset_timeouts,
            duplex = ?self.telemetry.duplex,
            "closing reolink talkback session"
        );
        self.pending = None;
        self.blocks = None;
        self.ready = false;
        self.route = None;
        self.negotiating_since = None;
        // Only the pending subscription itself reserves the channel until its ID arrives.
        if let Some(stream_id) = self.stream_id.take() {
            tracing::debug!(
                channel = self.channel,
                stream_id,
                "closing reolink talkback"
            );
            session.handle_input(Input::Command(Command::Talk(TalkCommand::Reset {
                channel: self.channel,
            })))?;
            session.handle_input(Input::Command(Command::UnsubscribeStream { stream_id }))?;
            self.reset_deadline = Some(now + RESET_TIMEOUT);
        }
        Ok(())
    }

    // The actor drains protocol output before drive(), and SendAdpcm queues
    // exactly one packet. poll_output drains sends before events or deadlines.
    // Keep this check before another protocol input can coalesce packets.
    pub(super) fn flush(
        &mut self,
        session: &mut BcSession,
        buffer: &mut [u8],
        wire: &mut dyn super::BaichuanTransport,
        live: &Publisher,
        source: &str,
    ) -> anyhow::Result<()> {
        let Some(route) = self.queued_route.take() else {
            return Ok(());
        };
        let reo_proto::session::Output::TcpSend { data } = session.poll_output(buffer)? else {
            anyhow::bail!("Reolink speaker packet missing from transport output");
        };
        let (header, header_len) = PacketHeader::parse(data)?;
        anyhow::ensure!(
            header.msg_id == reo_proto::COMMAND_TALK
                && data.len() == header_len + header.body_len as usize,
            "Reolink speaker output did not contain exactly one complete packet"
        );
        if live.offer_talkback_packet(source, &route, || wire.offer_speaker_packet(data))?
            && let Some(blocks) = self.blocks.as_mut()
        {
            if tracing::enabled!(tracing::Level::TRACE) {
                tracing::trace!(
                    channel = self.channel,
                    bytes = data.len(),
                    "flushed reolink talkback ADPCM packet"
                );
            }
            self.telemetry.blocks_sent = self.telemetry.blocks_sent.saturating_add(1);
            blocks.record_send(Instant::now());
        }
        Ok(())
    }

    fn check_timeouts_and_route(
        &mut self,
        session: &mut BcSession,
        live: &Publisher,
        source: &str,
        now: Instant,
    ) -> Result<Option<Option<Instant>>, reo_proto::BcError> {
        if let Some(deadline) = self.reset_deadline {
            if now >= deadline {
                self.telemetry.reset_timeouts = self.telemetry.reset_timeouts.saturating_add(1);
                tracing::warn!(
                    channel = self.channel,
                    reset_timeouts = self.telemetry.reset_timeouts,
                    "reolink talkback reset acknowledgement timed out; forcing reconnect"
                );
                // Force transport teardown when the camera fails to acknowledge talkback reset.
                return Err(reo_proto::BcError::Protocol(
                    "talkback reset acknowledgement timed out",
                ));
            }
            return Ok(Some(Some(deadline)));
        }
        if self
            .route
            .as_ref()
            .is_some_and(|route| !live.talkback_route_is_current(source, route))
        {
            self.close_at(session, now)?;
            if let Some(deadline) = self.reset_deadline {
                return Ok(Some(Some(deadline)));
            }
        }
        if !self.subscription_pending
            && self.route.is_none()
            && let Some((route, frame)) = live.take_routed_talkback_audio(source, None)
        {
            self.start_route(session, route, frame, now)?;
        }
        if !self.ready {
            if let Some(started) = self.negotiating_since {
                let open_deadline = started + OPEN_TIMEOUT;
                if now >= open_deadline {
                    self.fail_at(session, Some(live), source, now)?;
                    return Ok(Some(self.reset_deadline));
                }
                return Ok(Some(Some(open_deadline)));
            }
            return Ok(Some(None));
        }
        Ok(None)
    }

    pub(super) fn drive(
        &mut self,
        session: &mut BcSession,
        live: &Publisher,
        source: &str,
        now: Instant,
    ) -> Result<Option<Instant>, reo_proto::BcError> {
        if let Some(next_wake) = self.check_timeouts_and_route(session, live, source, now)? {
            return Ok(next_wake);
        }
        let (Some(blocks), Some(route)) = (&mut self.blocks, &self.route) else {
            return Ok(None);
        };
        for _ in 0..4 {
            let Some(frame) = self.pending.take().or_else(|| {
                live.take_routed_talkback_audio(source, Some(route))
                    .map(|(_, frame)| frame)
            }) else {
                break;
            };
            blocks.push(&frame, now);
        }
        if let Some(data) = blocks.next_block(now)? {
            session.handle_input(Input::Command(Command::Talk(TalkCommand::SendAdpcm {
                channel: self.channel,
                sequence: self.sequence,
                data,
            })))?;
            self.sequence = self.sequence.wrapping_add(1);
            self.queued_route = Some(route.clone());
            return Ok(Some(now));
        }
        Ok(Some(now + Duration::from_millis(20)))
    }

    fn start_route(
        &mut self,
        session: &mut BcSession,
        route: TalkbackRoute,
        frame: AudioFrame,
        now: Instant,
    ) -> Result<(), reo_proto::BcError> {
        self.telemetry.blocks_sent = 0;
        self.telemetry.dropped_samples = 0;
        self.telemetry.underruns = 0;
        self.route = Some(route);
        self.pending = Some(frame);
        self.sequence = 0;
        self.ready = false;
        self.negotiating_since = Some(now);
        session.handle_input(Input::Command(Command::SubscribeStream(
            StreamSubscription {
                channel: self.channel,
                stream_type: StreamType::Extern,
                expected_width: 0,
                expected_height: 0,
            },
        )))?;
        self.subscription_pending = true;
        Ok(())
    }
}

pub(super) fn select_profile(
    mut ability: TalkAbility,
    channel: u8,
) -> Result<TalkConfig, reo_proto::BcError> {
    ability.duplex_modes.retain(|mode| {
        reo_proto::talk::is_full_duplex_mode(mode) || reo_proto::talk::is_half_duplex_mode(mode)
    });
    ability.audio_stream_modes.retain(|mode| {
        mode.eq_ignore_ascii_case("speaker") || mode.eq_ignore_ascii_case("followVideoStream")
    });
    ability.audio_profiles.retain(|profile| {
        matches!(profile.sample_rate, 8_000 | 16_000)
            && profile.sample_precision == 16
            && profile.sound_track.eq_ignore_ascii_case("mono")
            && profile.length_per_encoder <= profile.sample_rate / 4
    });
    ability.select_adpcm(channel)
}

/// Joins short WebRTC microphone packets into one paced camera ADPCM block.
struct SpeakerBlocks {
    rate: u32,
    block_len: usize,
    period: Duration,
    samples: VecDeque<(Instant, i16)>,
    encoder: ImaAdpcmEncoder,
    next_send: Option<Instant>,
    dropped_samples: u64,
    underruns: u64,
}

impl SpeakerBlocks {
    fn new(config: &TalkConfig) -> Self {
        let profile = &config.audio_profile;
        let rate = profile.sample_rate;
        let block_len = profile.length_per_encoder as usize;
        debug_assert!(matches!(rate, 8_000 | 16_000));
        debug_assert!(
            block_len >= 2 && block_len <= rate as usize / 4 && block_len.is_multiple_of(2)
        );
        Self {
            rate,
            block_len,
            period: Duration::from_nanos(
                u64::from(profile.length_per_encoder) * 1_000_000_000 / u64::from(rate),
            ),
            samples: VecDeque::new(),
            encoder: ImaAdpcmEncoder::default(),
            next_send: None,
            dropped_samples: 0,
            underruns: 0,
        }
    }

    fn push(&mut self, frame: &AudioFrame, now: Instant) {
        // The negotiated browser microphone is mono G.711 at 8 kHz. A 16 kHz
        // Reolink profile consumes two output samples per decoded microphone sample.
        if frame.codec != AudioCodec::PcmS16Le
            || frame.channel_count != 1
            || !(frame.sample_rate_hz == self.rate || frame.sample_rate_hz == 8_000)
            || now.saturating_duration_since(frame.received_at) > MAX_AGE
            || !frame.data.len().is_multiple_of(2)
            || frame.data.len() > frame.sample_rate_hz as usize / 2
            || self
                .samples
                .back()
                .is_some_and(|(last, _)| *last > frame.received_at)
        {
            self.dropped_samples = self
                .dropped_samples
                .saturating_add((frame.data.len() / 2) as u64);
            return;
        }
        let repeats = self.rate / frame.sample_rate_hz;
        let incoming = frame.data.len() / 2 * repeats as usize;
        let excess = (self.samples.len() + incoming).saturating_sub(self.rate as usize / 4);
        self.dropped_samples = self.dropped_samples.saturating_add(excess as u64);
        self.samples.drain(..excess);
        for sample in frame.data.as_chunks::<2>().0 {
            let sample = i16::from_le_bytes(*sample);
            self.samples.extend(std::iter::repeat_n(
                (frame.received_at, sample),
                repeats as usize,
            ));
        }
    }

    fn next_block(&mut self, now: Instant) -> Result<Option<Vec<u8>>, reo_proto::BcError> {
        while self
            .samples
            .front()
            .is_some_and(|(received, _)| now.saturating_duration_since(*received) > MAX_AGE)
        {
            self.samples.pop_front();
            self.dropped_samples = self.dropped_samples.saturating_add(1);
        }
        if self.next_send.is_some_and(|next| now < next) {
            return Ok(None);
        }
        if self.samples.len() < self.block_len {
            if self.next_send.is_some() {
                self.underruns = self.underruns.saturating_add(1);
            }
            return Ok(None);
        }
        let pcm: Vec<_> = self
            .samples
            .drain(..self.block_len)
            .map(|(_, sample)| sample)
            .collect();
        let mut block = vec![0; 4 + self.block_len / 2];
        self.encoder.encode_block(&pcm, &mut block)?;
        Ok(Some(block))
    }

    fn record_send(&mut self, at: Instant) {
        self.next_send = Some(at + self.period);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytes::Bytes;
    use reo_proto::talk::TalkAudioProfile;

    #[test]
    fn one_speaker_packet_reaches_tcp_and_normal_camera_io_remains_available() {
        use crate::reolink::{BaichuanTransport, TcpBaichuanTransport};
        use std::{io::Read as _, net::TcpListener};
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut wire = TcpBaichuanTransport::connect(listener.local_addr().unwrap()).unwrap();
        let (mut camera, _) = listener.accept().unwrap();
        camera
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert!(wire.offer_speaker_packet(b"encoded speaker").unwrap());
        wire.send(b" control").unwrap();
        let mut bytes = [0; 23];
        camera.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"encoded speaker control");
    }

    #[test]
    fn partial_speaker_write_closes_tcp_transport_against_reuse() {
        use crate::reolink::{BaichuanTransport, TcpBaichuanTransport};
        use std::{io::Read as _, net::TcpListener};

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut wire = TcpBaichuanTransport::connect(listener.local_addr().unwrap()).unwrap();
        let (mut camera, _) = listener.accept().unwrap();
        camera
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();

        assert!(wire.finish_speaker_write(16, Ok(4)).is_err());
        assert!(wire.send(b"after-partial").is_err());
        assert!(wire.offer_speaker_packet(b"after-partial").is_err());
        let mut buf = [0_u8; 16];
        assert!(
            wire.receive(Instant::now() + Duration::from_millis(50), &mut buf)
                .is_err()
        );
        assert_eq!(camera.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn failed_live_talkback_ability_closes_stream_and_notifies_owner() {
        use crate::webrtc::{ControlDispatch, ControlRequestHandler, SessionId, WebRtc};
        use reo_proto::session::{BcSessionConfig, Event, Output};
        use std::sync::{Arc, Mutex};

        struct FailureHandler {
            failed: Mutex<Vec<(String, SessionId)>>,
        }

        impl ControlRequestHandler for FailureHandler {
            fn handle(&self, _request: crate::api::proto::Request) -> ControlDispatch {
                unreachable!("unused in talkback failure test")
            }

            fn talkback_source_failed(&self, source_id: &str, owner: SessionId) {
                self.failed
                    .lock()
                    .unwrap()
                    .push((source_id.to_owned(), owner));
            }
        }

        let now = Instant::now();
        let webrtc = WebRtc::new();
        let handler = Arc::new(FailureHandler {
            failed: Mutex::new(Vec::new()),
        });
        let trait_handler: Arc<dyn ControlRequestHandler> = handler.clone();
        webrtc.set_control_handler(Arc::downgrade(&trait_handler));
        let owner = SessionId::from_u64(42);
        let live = webrtc.live();
        assert!(live.arm_talkback(owner, &["cam-1".to_owned()]));
        assert!(live.talkback_is_armed("cam-1"));

        let mut session = BcSession::new(BcSessionConfig::default_client(), now);
        let mut transport_output = vec![0; reo_proto::DEFAULT_MEDIA_OUTPUT_BUFFER_SIZE];
        let mut talkback = Talkback::new(2);
        live.route_test_talkback_audio(owner, packet(&[1, 2], now));
        talkback.drive(&mut session, &live, "cam-1", now).unwrap();
        let stream_id = loop {
            match session.poll_output(&mut transport_output).unwrap() {
                Output::Event(Event::StreamSubscribed { stream_id, .. }) => break stream_id,
                Output::TcpSend { .. } => {}
                _ => panic!("expected external speaker subscription"),
            }
        };
        talkback.subscribed(stream_id, &mut session).unwrap();

        talkback
            .observe(
                TalkEvent::Ability(Box::default()),
                &mut session,
                Some(&live),
                "cam-1",
            )
            .unwrap();

        assert!(talkback.route.is_none());
        assert_eq!(talkback.stream_id, None);
        assert!(!talkback.ready);
        assert!(!live.talkback_is_armed("cam-1"));
        assert_eq!(
            handler.failed.lock().unwrap().as_slice(),
            &[("cam-1".to_owned(), owner)]
        );
    }

    fn speaker(rate: u32, len: u32) -> SpeakerBlocks {
        SpeakerBlocks::new(&TalkConfig {
            channel: 0,
            duplex: Default::default(),
            audio_stream_mode: Default::default(),
            audio_profile: TalkAudioProfile {
                sample_rate: rate,
                length_per_encoder: len,
                ..Default::default()
            },
        })
    }

    fn packet(samples: &[i16], at: Instant) -> AudioFrame {
        AudioFrame {
            codec: AudioCodec::PcmS16Le,
            sample_rate_hz: 8_000,
            channel_count: 1,
            timestamp: None,
            duration: None,
            received_at: at,
            data: Bytes::from(
                samples
                    .iter()
                    .flat_map(|sample| sample.to_le_bytes())
                    .collect::<Vec<_>>(),
            ),
        }
    }

    #[test]
    fn late_speaker_subscription_is_removed_when_the_route_was_cancelled() {
        use reo_proto::session::{BcSessionConfig, Event, Output};

        let mut session = BcSession::new(BcSessionConfig::default_client(), Instant::now());
        let mut transport_output = vec![0; reo_proto::DEFAULT_MEDIA_OUTPUT_BUFFER_SIZE];
        let mut talkback = Talkback::new(2);
        session
            .handle_input(Input::Command(Command::SubscribeStream(
                StreamSubscription {
                    channel: 2,
                    stream_type: StreamType::Extern,
                    expected_width: 0,
                    expected_height: 0,
                },
            )))
            .unwrap();
        talkback.subscription_pending = true;
        talkback.close_at(&mut session, Instant::now()).unwrap();
        assert!(talkback.subscription_pending);
        let stream_id = loop {
            match session.poll_output(&mut transport_output).unwrap() {
                Output::Event(Event::StreamSubscribed { stream_id, .. }) => break stream_id,
                Output::TcpSend { .. } => {}
                _ => panic!("expected pending speaker subscription"),
            }
        };
        talkback.subscribed(stream_id, &mut session).unwrap();
        assert!(!talkback.subscription_pending);
        assert_eq!(talkback.stream_id, None);
        assert!(
            session
                .handle_input(Input::Command(Command::Talk(TalkCommand::QueryAbility {
                    channel: 2
                })))
                .is_err(),
            "the external stream must already be withdrawn"
        );
    }

    #[test]
    fn delayed_reset_acknowledgement_cannot_clear_replacement_talkback() {
        use reo_proto::session::{BcSessionConfig, Output};

        let now = Instant::now();
        let mut session = BcSession::new(BcSessionConfig::default_client(), now);
        let mut transport_output = vec![0; reo_proto::DEFAULT_MEDIA_OUTPUT_BUFFER_SIZE];
        let mut talkback = Talkback::new(2);
        talkback.stream_id = Some(2);
        talkback.blocks = Some(speaker(8_000, 320));
        talkback.pending = Some(packet(&[1, 2], now));
        talkback.sequence = 9;
        talkback.ready = true;

        talkback
            .observe(TalkEvent::Reset, &mut session, None, "cam-1")
            .unwrap();

        assert!(talkback.ready);
        assert_eq!(talkback.stream_id, Some(2));
        assert!(talkback.blocks.is_some());
        assert!(talkback.pending.is_some());
        assert_eq!(talkback.sequence, 9);
        assert!(matches!(
            session.poll_output(&mut transport_output).unwrap(),
            Output::Timeout(_)
        ));
    }

    #[test]
    fn rejects_unplayable_talkback_profiles_before_allocating_blocks() {
        let mut ability = TalkAbility::default();
        ability.duplex_modes.push("fullDuplex".try_into().unwrap());
        ability
            .audio_stream_modes
            .push("speaker".try_into().unwrap());
        let valid = TalkAudioProfile {
            audio_type: "adpcm".try_into().unwrap(),
            sample_rate: 16_000,
            sample_precision: 16,
            length_per_encoder: 1_016,
            sound_track: "mono".try_into().unwrap(),
        };
        for invalid in [
            TalkAudioProfile {
                sample_rate: 48_000,
                ..valid.clone()
            },
            TalkAudioProfile {
                length_per_encoder: 4_002,
                ..valid.clone()
            },
            TalkAudioProfile {
                length_per_encoder: 1,
                ..valid.clone()
            },
            TalkAudioProfile {
                length_per_encoder: 3,
                ..valid.clone()
            },
            TalkAudioProfile {
                sample_precision: 8,
                ..valid.clone()
            },
            TalkAudioProfile {
                sound_track: "stereo".try_into().unwrap(),
                ..valid.clone()
            },
        ] {
            ability.audio_profiles.clear();
            ability.audio_profiles.push(invalid);
            assert!(select_profile(ability.clone(), 0).is_err());
            ability.audio_profiles.push(valid.clone());
            assert_eq!(
                select_profile(ability.clone(), 0).unwrap().audio_profile,
                valid
            );
        }
        let mut unknown = ability.clone();
        unknown.duplex_modes.clear();
        unknown.duplex_modes.push("unknown".try_into().unwrap());
        assert!(select_profile(unknown, 0).is_err());
        ability.audio_stream_modes.clear();
        ability
            .audio_stream_modes
            .push("unknown".try_into().unwrap());
        assert!(select_profile(ability, 0).is_err());
    }

    #[test]
    fn reolink_talkback_assembles_short_microphone_packets_in_negotiated_blocks() {
        let now = Instant::now();
        for (rate, len) in [(8_000, 1_016), (16_000, 640), (16_000, 1_016)] {
            let mut output = speaker(rate, len);
            let mut reference = ImaAdpcmEncoder::default();
            let samples: Vec<i16> = (0..1_920).map(|i| ((i * 43) % 24_000) as i16).collect();
            let expected: Vec<_> = samples
                .iter()
                .flat_map(|s| std::iter::repeat_n(*s, (rate / 8_000) as usize))
                .collect();
            let mut sent = 0;
            for (i, pcm) in samples.chunks(160).enumerate() {
                let at = now + Duration::from_millis(20 * i as u64);
                output.push(&packet(pcm, at), at);
                if let Some(block) = output.next_block(at).unwrap() {
                    let mut golden = vec![0; 4 + len as usize / 2];
                    reference
                        .encode_block(&expected[sent..sent + len as usize], &mut golden)
                        .unwrap();
                    assert_eq!(block, golden);
                    sent += len as usize;
                    output.record_send(at);
                    assert!(output.next_block(at).unwrap().is_none());
                }
            }
            assert!(sent >= len as usize);
            assert_eq!(output.samples.len(), expected.len() - sent);
        }
    }

    #[test]
    fn reolink_talkback_bounds_backlog_expires_audio_and_paces_from_actual_send() {
        let now = Instant::now();
        let mut output = speaker(8_000, 640);
        let full = [1_i16; 2_000];
        output.push(&packet(&full, now), now);
        output.push(&packet(&full, now), now);
        assert_eq!(output.samples.len(), 2_000);
        assert!(output.next_block(now).unwrap().is_some());
        assert!(output.next_send.is_none());
        let sent = now + Duration::from_millis(20);
        output.record_send(sent);
        assert!(
            output
                .next_block(sent + Duration::from_millis(79))
                .unwrap()
                .is_none()
        );
        assert!(
            output
                .next_block(now + Duration::from_millis(170))
                .unwrap()
                .is_some()
        );
        output.record_send(now + Duration::from_millis(170));
        assert!(
            output
                .next_block(now + Duration::from_millis(171))
                .unwrap()
                .is_none()
        );
        let late = now + MAX_AGE + Duration::from_millis(1);
        assert!(output.next_block(late).unwrap().is_none());
        output.push(&packet(&full, now), late);
        assert!(output.samples.is_empty());
    }

    #[test]
    fn real_firmware_fdx_follow_video_profile_encodes_1024_sample_blocks() {
        let mut ability = TalkAbility::default();
        ability.duplex_modes.push("FDX".try_into().unwrap());
        ability
            .audio_stream_modes
            .push("followVideoStream".try_into().unwrap());
        ability.audio_profiles.push(TalkAudioProfile {
            audio_type: "adpcm".try_into().unwrap(),
            sample_rate: 16_000,
            sample_precision: 16,
            length_per_encoder: 1_024,
            sound_track: "mono".try_into().unwrap(),
        });

        let config = select_profile(ability, 0).unwrap();
        assert!(config.is_full_duplex());
        assert_eq!(config.audio_stream_mode.as_str(), "followVideoStream");
        let now = Instant::now();
        let mut blocks = SpeakerBlocks::new(&config);
        let samples = [250_i16; 512];
        blocks.push(&packet(&samples, now), now);
        let encoded = blocks.next_block(now).unwrap().unwrap();
        assert_eq!(encoded.len(), 4 + 512);
        blocks.record_send(now);
        blocks.push(
            &packet(&samples, now + Duration::from_millis(20)),
            now + Duration::from_millis(20),
        );
        assert!(
            blocks
                .next_block(now + Duration::from_millis(63))
                .unwrap()
                .is_none()
        );
        assert!(
            blocks
                .next_block(now + Duration::from_millis(64))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn opening_timeout_and_missing_reset_ack_enforce_bounds() {
        use crate::webrtc::{ControlDispatch, ControlRequestHandler, SessionId, WebRtc};
        use reo_proto::session::{BcSessionConfig, Event, Output};
        use std::sync::{Arc, Mutex};

        struct Handler(Mutex<Vec<(String, SessionId)>>);
        impl ControlRequestHandler for Handler {
            fn handle(&self, _: crate::api::proto::Request) -> ControlDispatch {
                unreachable!()
            }
            fn talkback_source_failed(&self, source_id: &str, owner: SessionId) {
                self.0.lock().unwrap().push((source_id.to_owned(), owner));
            }
        }

        let now = Instant::now();
        let webrtc = WebRtc::new();
        let handler = Arc::new(Handler(Mutex::new(Vec::new())));
        let trait_handler: Arc<dyn ControlRequestHandler> = handler.clone();
        webrtc.set_control_handler(Arc::downgrade(&trait_handler));
        let owner = SessionId::from_u64(99);
        let live = webrtc.live();
        assert!(live.arm_talkback(owner, &["cam-1".to_owned()]));

        let mut session = BcSession::new(BcSessionConfig::default_client(), now);
        let mut out = vec![0; reo_proto::DEFAULT_MEDIA_OUTPUT_BUFFER_SIZE];
        let mut talkback = Talkback::new(0);
        live.route_test_talkback_audio(owner, packet(&[1, 2], now));
        let open_dl = talkback
            .drive(&mut session, &live, "cam-1", now)
            .unwrap()
            .unwrap();
        assert_eq!(open_dl, now + OPEN_TIMEOUT);

        let stream_id = loop {
            match session.poll_output(&mut out).unwrap() {
                Output::Event(Event::StreamSubscribed { stream_id, .. }) => break stream_id,
                Output::TcpSend { .. } => {}
                _ => panic!("expected external subscription"),
            }
        };
        talkback.subscribed(stream_id, &mut session).unwrap();

        let reset_dl = talkback
            .drive(&mut session, &live, "cam-1", now + OPEN_TIMEOUT)
            .unwrap()
            .unwrap();
        assert_eq!(reset_dl, now + OPEN_TIMEOUT + RESET_TIMEOUT);
        assert!(!live.talkback_is_armed("cam-1"));
        assert_eq!(handler.0.lock().unwrap().len(), 1);

        assert!(matches!(
            talkback.drive(&mut session, &live, "cam-1", reset_dl),
            Err(reo_proto::BcError::Protocol(_))
        ));

        talkback
            .observe(TalkEvent::Reset, &mut session, Some(&live), "cam-1")
            .unwrap();
        assert!(
            talkback
                .drive(&mut session, &live, "cam-1", reset_dl)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn retire_on_disconnect_notifies_owner_and_clears_route() {
        use crate::webrtc::{ControlDispatch, ControlRequestHandler, SessionId, WebRtc};
        use reo_proto::session::BcSessionConfig;
        use std::sync::{Arc, Mutex};

        struct Handler(Mutex<Vec<(String, SessionId)>>);
        impl ControlRequestHandler for Handler {
            fn handle(&self, _: crate::api::proto::Request) -> ControlDispatch {
                unreachable!()
            }
            fn talkback_source_failed(&self, source_id: &str, owner: SessionId) {
                self.0.lock().unwrap().push((source_id.to_owned(), owner));
            }
        }

        let now = Instant::now();
        let webrtc = WebRtc::new();
        let handler = Arc::new(Handler(Mutex::new(Vec::new())));
        let trait_handler: Arc<dyn ControlRequestHandler> = handler.clone();
        webrtc.set_control_handler(Arc::downgrade(&trait_handler));
        let owner = SessionId::from_u64(77);
        let live = webrtc.live();
        assert!(live.arm_talkback(owner, &["cam-1".to_owned()]));
        live.route_test_talkback_audio(owner, packet(&[3, 4], now));

        let mut session = BcSession::new(BcSessionConfig::default_client(), now);
        let mut talkback = Talkback::new(0);
        talkback.drive(&mut session, &live, "cam-1", now).unwrap();
        talkback.retire_on_disconnect(Some(&live), "cam-1");

        assert!(!talkback.has_active_route());
        assert!(!live.talkback_is_armed("cam-1"));
        assert_eq!(
            handler.0.lock().unwrap().as_slice(),
            &[("cam-1".to_owned(), owner)]
        );
    }
}
