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
    audio::{AudioCodec as WebRtcAudioCodec, AudioFrame as WebRtcAudioFrame},
};

const RECONNECT_MIN: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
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
        Ok(Self {
            camera_ip: camera.config.ip,
            camera_name: camera.config.name.clone(),
            camera_brand: camera.device.manufacturer.clone(),
            media_port,
            child_device_id,
            credentials,
            stream,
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
                    if self.shutdown.wait_timeout(backoff) {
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
        let session_id = client.start_preview(0, resolution, "default", false)?;
        self.on_session_connected(stats, video_timestamps, audio_timestamps);

        let mut session = SessionRuntime {
            meta: self.video_meta.clone(),
            stats,
            previous,
            last_report,
            video_timestamps,
            audio_timestamps,
            audio_codec_label: None,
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
        }
        let avcc = Bytes::from(nal::annexb_to_avcc(&sample.data));
        if avcc.is_empty() {
            return;
        }
        let (storage_codec, encoding) = match video_codec {
            TapoVideoCodec::H264 => (StorageVideoCodec::H264, VideoEncoding::H264),
            TapoVideoCodec::H265 => (StorageVideoCodec::H265, VideoEncoding::H265),
        };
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
        let Some((webrtc_codec, storage_codec, sample_rate_hz)) = map_audio_codec(audio_codec)
        else {
            if !session.reported_opus {
                session.reported_opus = true;
                tracing::debug!(
                    camera_ip = %self.camera_ip,
                    stream = %self.stream,
                    "Tapo Opus audio track demuxed; live/storage Opus ingest is not active"
                );
            }
            return;
        };
        session.audio_codec_label = Some(storage_codec.to_string());
        let received_at = Instant::now();
        let duration = estimate_audio_duration(audio_codec, sample.data.len(), sample_rate_hz);
        let timestamp = sample.pts_90khz.map(|pts| {
            session
                .audio_timestamps
                .normalize(pts_90khz_to_duration(pts))
        });
        let data = Bytes::from(sample.data);
        self.publish_audio_sample(
            webrtc_codec,
            storage_codec,
            sample_rate_hz,
            duration,
            timestamp,
            received_at,
            data,
        );
    }

    #[expect(clippy::too_many_arguments)]
    fn publish_audio_sample(
        &self,
        webrtc_codec: WebRtcAudioCodec,
        storage_codec: StorageAudioCodec,
        sample_rate_hz: u32,
        duration: Duration,
        timestamp: Option<Duration>,
        received_at: Instant,
        data: Bytes,
    ) {
        if let Some(live) = &self.live {
            live.publish_audio(
                Source {
                    camera_ip: self.camera_ip,
                    stream: self.stream,
                },
                WebRtcAudioFrame {
                    codec: webrtc_codec,
                    sample_rate_hz,
                    channel_count: 1,
                    duration: Some(duration),
                    timestamp,
                    received_at,
                    data: data.clone(),
                },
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
                    frame: MediaFrame::Audio(AudioFrame {
                        codec: storage_codec,
                        sample_rate: sample_rate_hz,
                        raw_aac_config: None,
                        duration,
                        data,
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
    reported_opus: bool,
    reported_silence: bool,
}

const fn map_audio_codec(
    codec: TapoAudioCodec,
) -> Option<(WebRtcAudioCodec, StorageAudioCodec, u32)> {
    match codec {
        TapoAudioCodec::Pcma8k => Some((
            WebRtcAudioCodec::G711Alaw,
            StorageAudioCodec::G711Alaw,
            8_000,
        )),
        TapoAudioCodec::Pcmu16k => Some((
            WebRtcAudioCodec::G711Ulaw,
            StorageAudioCodec::G711Ulaw,
            16_000,
        )),
        TapoAudioCodec::Aac => Some((WebRtcAudioCodec::Aac, StorageAudioCodec::Aac, 16_000)),
        TapoAudioCodec::Opus => None,
    }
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
