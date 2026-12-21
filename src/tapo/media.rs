//! Explicit TCP 8800 Tapo live media producer and MPEG-TS ingest worker.
//!
//! Active only when `tapo.media_backend = "tapo-8800"` or when a Tapo camera has no
//! RTSP URL. Demuxes H.264/H.265 video and PCMA/PCMU/Opus/AAC audio via `tapo::media`
//! and `tapo::ts` into KeepPeek's live WebRTC and recording storage pipelines.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

use bytes::Bytes;
use tapo::credentials::MediaCredentials;
use tapo::error::{Error as TapoError, ErrorKind as TapoErrorKind};
use tapo::media::{MediaClient, MediaClientConfig, MediaStreamParams};
use tapo::ts::{
    AudioCodec as TapoAudioCodec, DemuxedSample, SampleCodec, VideoCodec as TapoVideoCodec,
};

use crate::cameras::{Camera, SessionTimestampNormalizer, VideoEncoding};
use crate::keeppeek::{KeepPeekEvent, StreamKind, VideoMeta};
use crate::shutdown::Shutdown;
use crate::stats::{
    CameraReport, HealthRegistry, IngressSnapshot, IngressStats, REPORT_INTERVAL, audio_report,
    log_camera_report, video_report,
};
use crate::storage::{
    AudioCodec as StorageAudioCodec, AudioFrame, MediaFrame, RecordingFrame,
    RecordingStreamIdentity, StorageHandle, VideoCodec as StorageVideoCodec, VideoFrame, nal,
};
use crate::webrtc::{
    Publisher, Source,
    audio::{
        AudioCodec as WebRtcAudioCodec, AudioFrame as WebRtcAudioFrame, decode_g711, encode_g711,
    },
};

const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
const AUTH_FAILURE_COOLDOWN: Duration = Duration::from_secs(60);
const SUSPENDED_MAX_WAIT: Duration = Duration::from_secs(300);
const MEDIA_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CLOCK_90KHZ_NS_NUM: u64 = 100_000;
const CLOCK_90KHZ_NS_DEN: u64 = 9;

const _: () = {
    assert!(RECONNECT_MIN.as_secs() > 0 && RECONNECT_MIN.as_secs() <= RECONNECT_MAX.as_secs());
    assert!(MEDIA_CONNECT_TIMEOUT.as_secs() > 0);
};

/// Blocking TCP 8800 live stream loop for non-RTSP or `tapo-8800` Tapo cameras.
pub struct TapoMediaLoop {
    /// Camera IPv4 or IPv6 address.
    pub camera_ip: IpAddr,
    /// Optional configured camera name for recording identity and logs.
    pub camera_name: Option<String>,
    /// Optional manufacturer label for health reports.
    pub camera_brand: Option<String>,
    /// TCP 8800 (or overridden) media port.
    pub media_port: u16,
    /// Optional H200 hub child `device_id`.
    pub child_device_id: Option<String>,
    /// Validated Digest credentials for TCP 8800.
    pub credentials: MediaCredentials,
    /// KeepPeek stream role (`main` maps to `"HD"`, `sub` maps to `"VGA"`).
    pub stream: StreamKind,
    /// Preview channel index (`0..=15`) sent on TCP 8800 (`tapo.media_channel`).
    pub channel: u32,
    /// Initial video metadata hints.
    pub video_meta: VideoMeta,
    /// Optional recording storage handle.
    pub storage: Option<StorageHandle>,
    /// Optional live WebRTC publisher.
    pub live: Option<Publisher>,
    /// Shared ingress health registry.
    pub health: HealthRegistry,
    /// KeepPeek control-loop event channel.
    pub tx: SyncSender<KeepPeekEvent>,
    /// Cooperative shutdown token.
    pub shutdown: Shutdown,
}

impl std::fmt::Debug for TapoMediaLoop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TapoMediaLoop")
            .field("camera_ip", &self.camera_ip)
            .field("media_port", &self.media_port)
            .field("child_device_id", &self.child_device_id)
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

/// Output pipelines and control channels wired into [`TapoMediaLoop`].
#[derive(Clone)]
pub struct TapoMediaSinks {
    /// Optional recording storage handle.
    pub storage: Option<StorageHandle>,
    /// Optional live WebRTC publisher.
    pub live: Option<Publisher>,
    /// Shared ingress health registry.
    pub health: HealthRegistry,
    /// KeepPeek control-loop event channel.
    pub tx: SyncSender<KeepPeekEvent>,
    /// Cooperative shutdown token.
    pub shutdown: Shutdown,
}

impl TapoMediaLoop {
    /// Builds a [`TapoMediaLoop`] from a configured [`Camera`] when credentials are valid.
    ///
    /// # Errors
    /// Returns an error if the camera is not eligible for TCP 8800 media or lacks credentials.
    pub fn from_camera(
        camera: &Camera,
        stream: StreamKind,
        video_meta: VideoMeta,
        sinks: TapoMediaSinks,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            super::uses_tapo_8800_media(camera),
            "camera is configured for RTSP rather than Tapo TCP 8800 media"
        );
        let credentials = super::media_credentials(&camera.config)?;
        let media_port = super::effective_media_port(camera);
        let child_device_id = camera
            .config
            .tapo
            .as_ref()
            .and_then(|cfg| cfg.child_device_id.clone());
        let channel = camera
            .config
            .tapo
            .as_ref()
            .and_then(|cfg| cfg.media_channel)
            .unwrap_or(0);
        Ok(Self {
            camera_ip: camera.config.ip,
            camera_name: camera.config.name.clone(),
            camera_brand: camera.device.manufacturer.clone(),
            media_port,
            child_device_id,
            credentials,
            stream,
            channel,
            video_meta,
            storage: sinks.storage,
            live: sinks.live,
            health: sinks.health,
            tx: sinks.tx,
            shutdown: sinks.shutdown,
        })
    }

    /// Runs the TCP 8800 preview ingest loop until `shutdown` is cancelled.
    pub fn run(self) {
        let camera_id = self
            .camera_name
            .as_deref()
            .map_or_else(|| self.camera_ip.to_string(), str::to_owned);
        let span = tracing::info_span!(
            "tapo_8800_session",
            camera_id = %camera_id,
            camera_ip = %self.camera_ip,
            stream = %self.stream,
        );
        let _guard = span.enter();
        let mut stats = IngressStats::new();
        let mut previous = stats.snapshot();
        let mut last_report = Instant::now();
        let mut video_timestamps = SessionTimestampNormalizer::new();
        let mut audio_timestamps = SessionTimestampNormalizer::new();
        let mut backoff = RECONNECT_MIN;

        while !self.shutdown.is_cancelled() {
            let frames_before = stats.video_frames;
            match self.run_session(
                &mut stats,
                &mut previous,
                &mut last_report,
                &mut video_timestamps,
                &mut audio_timestamps,
            ) {
                Ok(()) => break,
                Err(err) => {
                    if stats.video_frames > frames_before {
                        backoff = RECONNECT_MIN;
                    }
                    self.emit_session_error(&mut stats, &err);
                    let wait = match err.kind() {
                        TapoErrorKind::Suspended { retry_after_secs } => Duration::from_secs(
                            retry_after_secs.clamp(1, SUSPENDED_MAX_WAIT.as_secs()),
                        ),
                        TapoErrorKind::InvalidMediaSecret => {
                            backoff = backoff.max(AUTH_FAILURE_COOLDOWN);
                            backoff
                        }
                        _ => backoff,
                    };
                    if self.shutdown.wait_timeout(wait) {
                        break;
                    }
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
            }
        }
    }

    fn run_session(
        &self,
        stats: &mut IngressStats,
        previous: &mut IngressSnapshot,
        last_report: &mut Instant,
        video_timestamps: &mut SessionTimestampNormalizer,
        audio_timestamps: &mut SessionTimestampNormalizer,
    ) -> Result<(), TapoError> {
        let mut client = self.connect_client()?;
        let resolution = match self.stream {
            StreamKind::Main => "HD",
            StreamKind::Sub => "VGA",
        };
        let session_id = client.start_preview(self.channel, resolution, "default", false)?;
        self.on_session_connected(stats, video_timestamps, audio_timestamps);

        let mut session = SessionRuntime {
            meta: self.video_meta.clone(),
            stats,
            previous,
            last_report,
            video_timestamps,
            audio_timestamps,
            audio_codec_label: None,
            has_established_keyframe: false,
            reported_missing_params: false,
            reported_opus: false,
            reported_silence: false,
        };

        while !self.shutdown.is_cancelled() {
            let Some(sample) = client.next_demuxed_sample(session_id)? else {
                break;
            };
            self.handle_sample(sample, &mut session);
            if !session.reported_silence && client.ts_diagnostics().audio_present_but_silent() {
                session.reported_silence = true;
                tracing::warn!(
                    camera_ip = %self.camera_ip,
                    stream = %self.stream,
                    "Tapo TCP 8800 audio track contains only digital silence"
                );
            }
            self.report_if_due(&mut session);
        }

        client.close();
        if self.shutdown.is_cancelled() {
            Ok(())
        } else {
            Err(TapoError::new(TapoErrorKind::Transport))
        }
    }

    fn connect_client(&self) -> Result<MediaClient, TapoError> {
        let addr = SocketAddr::new(self.camera_ip, self.media_port);
        let mut cfg = MediaClientConfig::new(addr, self.credentials.clone());
        cfg.timeout = MEDIA_CONNECT_TIMEOUT;
        let stop = self.shutdown.clone();
        cfg.cancelled = Arc::new(move || stop.is_cancelled());
        cfg.params = MediaStreamParams {
            device_id: self.child_device_id.clone(),
            player_id: Some(uuid::Uuid::new_v4().to_string()),
            stream_type: self.child_device_id.as_ref().map(|_| "video".to_owned()),
            talk_mode: None,
            start_time: None,
        };
        let cnonce = super::random_cnonce_hex();
        MediaClient::connect(cfg, &cnonce)
    }

    fn on_session_connected(
        &self,
        stats: &mut IngressStats,
        video_timestamps: &mut SessionTimestampNormalizer,
        audio_timestamps: &mut SessionTimestampNormalizer,
    ) {
        let _ = self.tx.send(KeepPeekEvent::StreamConnected {
            camera_ip: self.camera_ip,
            stream: self.stream,
        });
        if let Some(storage) = &self.storage {
            storage.reset_event_recording(&self.camera_ip.to_string());
        }
        if let Some(live) = &self.live {
            live.reset_stream_timing(Source {
                camera_ip: self.camera_ip,
                stream: self.stream,
            });
        }
        stats.on_connect();
        stats.set_stream_info(
            self.video_meta.encoding.clone(),
            self.video_meta.width,
            self.video_meta.height,
            self.video_meta.framerate,
        );
        video_timestamps.begin_session();
        audio_timestamps.begin_session();
        tracing::info!(
            ip = %self.camera_ip,
            port = self.media_port,
            stream = %self.stream,
            "Tapo TCP 8800 media stream connected"
        );
    }

    fn handle_sample(&self, sample: DemuxedSample, session: &mut SessionRuntime<'_>) {
        match sample.codec {
            SampleCodec::Video(video_codec) => {
                self.ingest_video_sample(video_codec, sample, session);
            }
            SampleCodec::Audio(audio_codec) => {
                self.ingest_audio_sample(audio_codec, sample, session);
            }
        }
    }

    fn ingest_video_sample(
        &self,
        video_codec: TapoVideoCodec,
        sample: DemuxedSample,
        session: &mut SessionRuntime<'_>,
    ) {
        if sample.discontinuity {
            session.video_timestamps.begin_session();
            session.has_established_keyframe = false;
        }
        if sample.missing_parameter_sets {
            if !session.reported_missing_params {
                session.reported_missing_params = true;
                tracing::debug!(
                    camera_ip = %self.camera_ip,
                    stream = %self.stream,
                    "skipping Tapo TCP 8800 frame without parameter sets"
                );
            }
            return;
        }
        if !session.has_established_keyframe {
            if !sample.is_keyframe {
                return;
            }
            session.has_established_keyframe = true;
        }
        let mut avcc_buf = crate::buffer_pool::take(sample.data.len().saturating_add(16));
        nal::annexb_to_avcc_into(&sample.data, &mut avcc_buf);
        let avcc = avcc_buf.into_bytes();
        if avcc.is_empty() {
            return;
        }
        let (storage_codec, encoding) = match video_codec {
            TapoVideoCodec::H264 => (StorageVideoCodec::H264, VideoEncoding::H264),
            TapoVideoCodec::H265 => (StorageVideoCodec::H265, VideoEncoding::H265),
        };
        if let Some((w, h)) = resolve_inband_dimensions(video_codec, &avcc)
            && w > 0
            && h > 0
        {
            session.meta.width = u32::from(w);
            session.meta.height = u32::from(h);
        }
        session.meta.encoding = encoding.clone();
        session.stats.set_stream_info(
            encoding,
            session.meta.width,
            session.meta.height,
            session.meta.framerate,
        );
        session.stats.on_video_frame(sample.is_keyframe, avcc.len());
        let received_at = Instant::now();
        let timestamp = sample.pts_90khz.map(|pts| {
            session
                .video_timestamps
                .normalize(pts_90khz_to_duration(pts))
        });
        if let Some(live) = &self.live {
            live.publish(
                Source {
                    camera_ip: self.camera_ip,
                    stream: self.stream,
                },
                storage_codec,
                sample.is_keyframe,
                received_at,
                timestamp,
                avcc.clone(),
            );
        }
        if let Some(storage) = &self.storage {
            storage.ingest_stream(
                RecordingStreamIdentity::new(
                    self.camera_ip.to_string(),
                    self.stream.to_string(),
                    &self.storage_label(),
                ),
                RecordingFrame {
                    source_rtp: None,
                    received_at,
                    timestamp,
                    frame: MediaFrame::Video(VideoFrame {
                        codec: storage_codec,
                        is_keyframe: sample.is_keyframe,
                        width: session.meta.width,
                        height: session.meta.height,
                        data: avcc,
                    }),
                },
            );
        }
    }

    fn ingest_audio_sample(
        &self,
        audio_codec: TapoAudioCodec,
        sample: DemuxedSample,
        session: &mut SessionRuntime<'_>,
    ) {
        if sample.data.is_empty() {
            return;
        }
        if sample.discontinuity {
            session.audio_timestamps.begin_session();
        }
        session.stats.on_audio_frame(sample.data.len());
        let Some(prepared) = self.prepare_audio_sample(audio_codec, &sample.data, session) else {
            return;
        };
        session.audio_codec_label = Some(prepared.storage_codec.to_string());
        let received_at = Instant::now();
        let duration =
            estimate_audio_duration(audio_codec, prepared.data.len(), prepared.sample_rate_hz);
        let timestamp = sample.pts_90khz.map(|pts| {
            session
                .audio_timestamps
                .normalize(pts_90khz_to_duration(pts))
        });
        self.publish_audio_sample(AudioPublishParams {
            webrtc_codec: prepared.webrtc_codec,
            storage_codec: prepared.storage_codec,
            sample_rate_hz: prepared.sample_rate_hz,
            channel_count: prepared.channel_count,
            raw_aac_config: prepared.raw_aac_config,
            duration,
            timestamp,
            received_at,
            data: prepared.data,
        });
    }

    fn prepare_audio_sample(
        &self,
        audio_codec: TapoAudioCodec,
        raw: &[u8],
        session: &mut SessionRuntime<'_>,
    ) -> Option<PreparedAudioSample> {
        match audio_codec {
            TapoAudioCodec::Pcma8k => Some(PreparedAudioSample {
                webrtc_codec: WebRtcAudioCodec::G711Alaw,
                storage_codec: StorageAudioCodec::G711Alaw,
                sample_rate_hz: 8_000,
                channel_count: 1,
                raw_aac_config: None,
                data: crate::buffer_pool::copy_bytes(raw),
            }),
            TapoAudioCodec::Pcmu16k => Some(PreparedAudioSample {
                webrtc_codec: WebRtcAudioCodec::G711Ulaw,
                storage_codec: StorageAudioCodec::G711Ulaw,
                sample_rate_hz: 8_000,
                channel_count: 1,
                raw_aac_config: None,
                data: downsample_pcmu_16k_to_8k(raw)?,
            }),
            TapoAudioCodec::Aac => {
                let (rate, channels, asc, payload) = parse_adts_frame(raw)?;
                Some(PreparedAudioSample {
                    webrtc_codec: WebRtcAudioCodec::Aac,
                    storage_codec: StorageAudioCodec::Aac,
                    sample_rate_hz: rate,
                    channel_count: channels,
                    raw_aac_config: Some(asc),
                    data: crate::buffer_pool::copy_bytes(payload),
                })
            }
            TapoAudioCodec::Opus => {
                if !session.reported_opus {
                    session.reported_opus = true;
                    tracing::debug!(
                        camera_ip = %self.camera_ip,
                        stream = %self.stream,
                        "Tapo Opus audio track demuxed; live/storage Opus ingest is not active"
                    );
                }
                None
            }
        }
    }

    fn publish_audio_sample(&self, params: AudioPublishParams) {
        if let Some(live) = &self.live {
            let frame = WebRtcAudioFrame {
                codec: params.webrtc_codec,
                sample_rate_hz: params.sample_rate_hz,
                channel_count: params.channel_count,
                duration: Some(params.duration),
                timestamp: params.timestamp,
                received_at: params.received_at,
                data: params.data.clone(),
            };
            if let Some(asc) = params.raw_aac_config.as_ref() {
                live.publish_audio_with_config(
                    Source {
                        camera_ip: self.camera_ip,
                        stream: self.stream,
                    },
                    frame,
                    asc,
                );
            } else {
                live.publish_audio(
                    Source {
                        camera_ip: self.camera_ip,
                        stream: self.stream,
                    },
                    frame,
                );
            }
        }
        if let Some(storage) = &self.storage {
            storage.ingest_stream(
                RecordingStreamIdentity::new(
                    self.camera_ip.to_string(),
                    self.stream.to_string(),
                    &self.storage_label(),
                ),
                RecordingFrame {
                    source_rtp: None,
                    received_at: params.received_at,
                    timestamp: params.timestamp,
                    frame: MediaFrame::Audio(AudioFrame {
                        codec: params.storage_codec,
                        sample_rate: params.sample_rate_hz,
                        raw_aac_config: params.raw_aac_config.and_then(asc_to_mp4_aac_config),
                        duration: params.duration,
                        data: params.data,
                    }),
                },
            );
        }
    }

    fn emit_session_error(&self, stats: &mut IngressStats, err: &TapoError) {
        stats.on_error();
        if matches!(err.kind(), TapoErrorKind::AsleepOrOffline) {
            let _ = self.tx.send(KeepPeekEvent::BatterySleeping {
                camera_ip: self.camera_ip,
            });
            tracing::debug!(ip = %self.camera_ip, stream = %self.stream, "Tapo camera sleeping");
            return;
        }
        if matches!(err.kind(), TapoErrorKind::InvalidMediaSecret) {
            tracing::warn!(
                ip = %self.camera_ip,
                stream = %self.stream,
                error = %err,
                "Tapo TCP 8800 authentication rejected; verify tapo.cloud_password and enable Third-Party Compatibility in the Tapo app"
            );
        }
        let _ = self.tx.send(KeepPeekEvent::StreamError {
            camera_ip: self.camera_ip,
            stream: self.stream,
            error: err.to_string(),
        });
        tracing::info!(
            ip = %self.camera_ip,
            stream = %self.stream,
            error = %err,
            "reconnecting Tapo TCP 8800 stream"
        );
    }

    fn report_if_due(&self, session: &mut SessionRuntime<'_>) {
        if session.last_report.elapsed() < REPORT_INTERVAL {
            return;
        }
        *session.last_report = Instant::now();
        let snapshot = session.stats.snapshot();
        let rates = snapshot.rates_since(session.previous);
        let mut streams = vec![video_report(
            self.stream,
            &snapshot,
            &rates,
            session.stats.codec.as_ref(),
            session.stats.width,
            session.stats.height,
            session.stats.expected_fps,
        )];
        if let Some(audio) = audio_report(&snapshot, &rates, session.audio_codec_label.as_deref()) {
            streams.push(audio);
        }
        let report = CameraReport {
            ip: self.camera_ip,
            name: self.camera_name.clone(),
            brand: self.camera_brand.clone(),
            port: self.media_port,
            streams,
        };
        log_camera_report(&report);
        self.health.publish_from(report, self.stream);
        *session.previous = snapshot;
    }

    fn storage_label(&self) -> String {
        self.camera_name
            .as_deref()
            .unwrap_or(&self.camera_ip.to_string())
            .to_owned()
    }
}

struct SessionRuntime<'a> {
    meta: VideoMeta,
    stats: &'a mut IngressStats,
    previous: &'a mut IngressSnapshot,
    last_report: &'a mut Instant,
    video_timestamps: &'a mut SessionTimestampNormalizer,
    audio_timestamps: &'a mut SessionTimestampNormalizer,
    audio_codec_label: Option<String>,
    has_established_keyframe: bool,
    reported_missing_params: bool,
    reported_opus: bool,
    reported_silence: bool,
}

struct PreparedAudioSample {
    webrtc_codec: WebRtcAudioCodec,
    storage_codec: StorageAudioCodec,
    sample_rate_hz: u32,
    channel_count: u8,
    raw_aac_config: Option<[u8; 2]>,
    data: Bytes,
}

struct AudioPublishParams {
    webrtc_codec: WebRtcAudioCodec,
    storage_codec: StorageAudioCodec,
    sample_rate_hz: u32,
    channel_count: u8,
    raw_aac_config: Option<[u8; 2]>,
    duration: Duration,
    timestamp: Option<Duration>,
    received_at: Instant,
    data: Bytes,
}

fn resolve_inband_dimensions(codec: TapoVideoCodec, avcc: &[u8]) -> Option<(u16, u16)> {
    match codec {
        TapoVideoCodec::H264 => {
            let (Some(sps), Some(pps)) = nal::extract_h264_sps_pps_slices(avcc) else {
                return None;
            };
            nal::h264_pixel_dimensions(sps, pps)
        }
        TapoVideoCodec::H265 => {
            let (Some(vps), Some(sps), Some(pps)) = nal::extract_h265_param_slices(avcc) else {
                return None;
            };
            nal::h265_pixel_dimensions(vps, sps, pps)
        }
    }
}

/// Decimates 16 kHz G.711 mu-law (from newer Tapo firmware, e.g. C120) to 8 kHz for WebRTC/MP4.
#[must_use]
pub fn downsample_pcmu_16k_to_8k(ulaw_16k: &[u8]) -> Option<Bytes> {
    if ulaw_16k.is_empty() {
        return None;
    }
    let pcm_16k = decode_g711(WebRtcAudioCodec::G711Ulaw, ulaw_16k)?;
    let mut pcm_8k = Vec::with_capacity(pcm_16k.len() / 2 + 2);
    for &[a_lo, a_hi, b_lo, b_hi] in pcm_16k.as_chunks::<4>().0 {
        let a = i32::from(i16::from_le_bytes([a_lo, a_hi]));
        let b = i32::from(i16::from_le_bytes([b_lo, b_hi]));
        pcm_8k.extend_from_slice(&(((a + b) / 2) as i16).to_le_bytes());
    }
    if pcm_8k.is_empty() && pcm_16k.len() >= 2 {
        pcm_8k.extend_from_slice(&pcm_16k[..2]);
    }
    encode_g711(WebRtcAudioCodec::G711Ulaw, &pcm_8k)
}

const ADTS_SAMPLE_RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

fn parse_adts_frame(raw: &[u8]) -> Option<(u32, u8, [u8; 2], &[u8])> {
    if raw.len() < 7 || raw[0] != 0xFF || (raw[1] & 0xF0) != 0xF0 {
        return None;
    }
    let protection_absent = (raw[1] & 0x01) != 0;
    let hdr_len = if protection_absent { 7 } else { 9 };
    if raw.len() <= hdr_len {
        return None;
    }
    let profile = (raw[2] >> 6) & 0x03;
    let sf_idx = (raw[2] >> 2) & 0x0F;
    let sample_rate_hz = *ADTS_SAMPLE_RATES.get(usize::from(sf_idx))?;
    let channels = ((raw[2] & 0x01) << 2) | ((raw[3] >> 6) & 0x03);
    if channels == 0 {
        return None;
    }
    let frame_len =
        (usize::from(raw[3] & 0x03) << 11) | (usize::from(raw[4]) << 3) | usize::from(raw[5] >> 5);
    let end = if frame_len > hdr_len && frame_len <= raw.len() {
        frame_len
    } else {
        raw.len()
    };
    let asc =
        ((u16::from(profile + 1) << 11) | (u16::from(sf_idx) << 7) | (u16::from(channels) << 3))
            .to_be_bytes();
    Some((sample_rate_hz, channels, asc, &raw[hdr_len..end]))
}

fn asc_to_mp4_aac_config(asc: [u8; 2]) -> Option<mp4::AacConfig> {
    let [first, second] = asc;
    let object_type = first >> 3;
    let freq_index = mp4::SampleFreqIndex::try_from(((first & 7) << 1) | (second >> 7)).ok()?;
    let chan_conf = mp4::ChannelConfig::try_from((second >> 3) & 15).ok()?;
    Some(mp4::AacConfig {
        profile: mp4::AudioObjectType::try_from(object_type).ok()?,
        freq_index,
        chan_conf,
        bitrate: 64_000,
    })
}

const fn pts_90khz_to_duration(pts: u64) -> Duration {
    let nanos = pts.saturating_mul(CLOCK_90KHZ_NS_NUM) / CLOCK_90KHZ_NS_DEN;
    Duration::from_nanos(nanos)
}

fn estimate_audio_duration(
    codec: TapoAudioCodec,
    byte_len: usize,
    sample_rate_hz: u32,
) -> Duration {
    match codec {
        TapoAudioCodec::Pcma8k | TapoAudioCodec::Pcmu16k if sample_rate_hz > 0 => {
            let nanos =
                (byte_len as u128).saturating_mul(1_000_000_000) / u128::from(sample_rate_hz);
            Duration::from_nanos(u64::try_from(nanos).unwrap_or(20_000_000))
        }
        _ => Duration::from_millis(20),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_inband_dimensions_parses_h264_and_h265_avcc() {
        let mut h264_annexb = Vec::new();
        h264_annexb.extend_from_slice(&[
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e, 0xf4, 0x05, 0x01, 0x6c, 0x80,
        ]);
        h264_annexb.extend_from_slice(&[0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        h264_annexb.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x21, 0xa0]);
        let h264_avcc = nal::annexb_to_avcc(&h264_annexb);
        assert_eq!(
            resolve_inband_dimensions(TapoVideoCodec::H264, &h264_avcc),
            Some((640, 352))
        );

        let mut h265_annexb = Vec::new();
        h265_annexb.extend_from_slice(&[
            0, 0, 0, 1, 0x40, 0x01, 0x0c, 0x01, 0xff, 0xff, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00,
            0xb0, 0x00, 0x00, 0x03, 0x00, 0x00, 0x03, 0x00, 0x5a, 0xac, 0x09,
        ]);
        h265_annexb.extend_from_slice(&[
            0, 0, 0, 1, 0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0xb0, 0x00, 0x00,
            0x03, 0x00, 0x00, 0x03, 0x00, 0x5a, 0xa0, 0x05, 0x82, 0x01, 0xe1, 0x63, 0x6b, 0x92,
            0x45, 0x2f, 0xcd, 0xc1, 0x41, 0x81, 0x41, 0x00, 0x00, 0x03, 0x00, 0x01, 0x00, 0x00,
            0x03, 0x00, 0x0c, 0xa1,
        ]);
        h265_annexb.extend_from_slice(&[0, 0, 0, 1, 0x44, 0x01, 0xc1, 0x72, 0xb4, 0x62, 0x40]);
        let h265_avcc = nal::annexb_to_avcc(&h265_annexb);
        assert!(resolve_inband_dimensions(TapoVideoCodec::H265, &h265_avcc).is_some());
        assert_eq!(resolve_inband_dimensions(TapoVideoCodec::H264, &[]), None);
    }

    #[test]
    fn parse_adts_frame_extracts_asc_and_rejects_invalid_headers() {
        let frame = [0xff, 0xf1, 0x60, 0x40, 0x01, 0x5f, 0xfc, 0xde, 0xad, 0xbe];
        let (rate, channels, asc, payload) = parse_adts_frame(&frame).expect("valid ADTS");
        assert_eq!(rate, 16_000);
        assert_eq!(channels, 1);
        assert_eq!(asc, [0x14, 0x08]);
        assert_eq!(payload, &[0xde, 0xad, 0xbe]);

        assert_eq!(
            parse_adts_frame(&[0x00, 0xf1, 0x60, 0x40, 0x01, 0x3f, 0xfc, 0x01]),
            None
        );
        assert_eq!(parse_adts_frame(&[0xff, 0xf1, 0x60]), None);
    }

    #[test]
    fn downsample_pcmu_16k_to_8k_halves_sample_count() {
        assert!(downsample_pcmu_16k_to_8k(&[]).is_none());
        let input = [0xff_u8; 320];
        let output = downsample_pcmu_16k_to_8k(&input).expect("valid 16k PCMU");
        assert_eq!(output.len(), 160);
    }
}
