//! A deterministic RTSP camera for end-to-end client tests.

use crate::{client::core::RtspFramer, rtsp::msg};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use bytes::Bytes;
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    num::NonZeroU32,
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use url::Url;
#[cfg(windows)]
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};

const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(10);
const READ_POLL_INTERVAL: Duration = Duration::from_millis(100);
const INBAND_POLL_INTERVAL: Duration = Duration::from_millis(10);
const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(5);
const FAKE_SESSION_ID: &str = "fake-session";
const FAKE_SSRC: u32 = 0x0102_0304;
const RTP_CLOCK_RATE: u32 = 90_000;
const RTP_PAYLOAD_TYPE: u8 = 96;
const RTP_MAX_PAYLOAD_SIZE: u16 = 1_200;
const TRANSCRIPT_REQUESTS_MAX: usize = 1_024;

/// Controls how an MP4-backed RTSP profile is replayed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mp4Playback {
    start_at: Duration,
    realtime: bool,
    looping: bool,
}

impl Mp4Playback {
    /// Starts on the latest sync sample at or before `start_at` and follows MP4 timestamps.
    pub const fn realtime(start_at: Duration) -> Self {
        Self {
            start_at,
            realtime: true,
            looping: false,
        }
    }

    /// Repeats real-time playback while preserving a continuous RTP timeline.
    pub const fn realtime_looping(start_at: Duration) -> Self {
        Self {
            start_at,
            realtime: true,
            looping: true,
        }
    }
}

#[cfg(windows)]
struct WindowsTimerResolution(u32);

#[cfg(windows)]
impl WindowsTimerResolution {
    fn request(period_ms: u32) -> Option<Self> {
        // SAFETY: timeBeginPeriod accepts any u32 period and has no pointer or lifetime requirements.
        let result = unsafe { timeBeginPeriod(period_ms) };
        if result == 0 {
            Some(Self(period_ms))
        } else {
            None
        }
    }
}

#[cfg(windows)]
impl Drop for WindowsTimerResolution {
    fn drop(&mut self) {
        // SAFETY: this exactly balances a successful timeBeginPeriod call from request.
        unsafe {
            timeEndPeriod(self.0);
        }
    }
}

const DEFAULT_DESCRIBE_BODY: &[u8] = b"v=0\r\n\
o=- 1 1 IN IP4 127.0.0.1\r\n\
s=Retina Fake Camera\r\n\
t=0 0\r\n\
a=control:*\r\n\
m=video 0 RTP/AVP 96\r\n\
a=rtpmap:96 H264/90000\r\n\
a=fmtp:96 profile-level-id=420029; packetization-mode=1; sprop-parameter-sets=Z00AKZpkA8ARPyzUBAQFAAADA+gAAOpgBA==,aO48gA==\r\n\
a=control:trackID=0\r\n";

/// Errors produced by [`FakeRtspCamera`].
#[derive(Debug)]
pub enum FakeRtspCameraError {
    /// The fake camera's local transport failed.
    Io(io::Error),
    /// The client did not follow the supported RTSP interaction.
    Protocol(String),
    /// The configured MP4 media source could not be streamed.
    Mp4(String),
    /// The server worker panicked.
    WorkerPanicked,
    /// The fake camera was dropped before its interaction completed.
    Stopped,
}

impl std::fmt::Display for FakeRtspCameraError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(err) => write!(f, "fake RTSP camera I/O error: {err}"),
            Self::Protocol(msg) => write!(f, "fake RTSP camera protocol error: {msg}"),
            Self::Mp4(msg) => write!(f, "fake RTSP camera MP4 source error: {msg}"),
            Self::WorkerPanicked => f.write_str("fake RTSP camera worker panicked"),
            Self::Stopped => f.write_str("fake RTSP camera was stopped"),
        }
    }
}

impl std::error::Error for FakeRtspCameraError {}

impl From<io::Error> for FakeRtspCameraError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The client requests observed during a [`FakeRtspCamera`] interaction.
#[derive(Debug)]
pub struct FakeRtspCameraTranscript {
    requests: Vec<msg::Request>,
}

impl FakeRtspCameraTranscript {
    /// Returns the complete RTSP request heads received from the client.
    pub fn requests(&self) -> &[msg::Request] {
        &self.requests
    }

    fn record(&mut self, request: msg::Request) {
        if self.requests.len() < TRANSCRIPT_REQUESTS_MAX {
            self.requests.push(request);
        }
    }

    fn extend_bounded(&mut self, requests: Vec<msg::Request>) {
        let remaining = TRANSCRIPT_REQUESTS_MAX.saturating_sub(self.requests.len());
        self.requests.extend(requests.into_iter().take(remaining));
    }
}

/// A deterministic RTSP camera that serves H.264 or H.265 profiles over TCP or UDP.
///
/// Each profile expects `DESCRIBE`, `SETUP`, and `PLAY` in that order. The
/// camera echoes request CSeq values, accepts TCP interleaved or UDP unicast
/// RTP transport, and emits its configured RTP packets. UDP sessions keep the
/// RTSP control connection open until the client closes it.
pub struct FakeRtspCamera {
    address: SocketAddr,
    stream_paths: Vec<Box<str>>,
    stop: Sender<()>,
    worker: Option<JoinHandle<Result<FakeRtspCameraTranscript, FakeRtspCameraError>>>,
    #[cfg(windows)]
    _timer_resolution: Option<WindowsTimerResolution>,
}

impl FakeRtspCamera {
    /// Starts a camera listener on an ephemeral loopback port.
    pub fn start() -> Result<Self, FakeRtspCameraError> {
        Self::start_with_sources(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            vec![NamedMediaSource {
                path: "stream".into(),
                source: MediaSource::default(),
            }],
        )
    }

    /// Starts a camera that holds its RTSP connection open after one RTP packet.
    pub fn start_stalled_after_first_packet() -> Result<Self, FakeRtspCameraError> {
        Self::start_with_sources(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            vec![NamedMediaSource {
                path: "stream".into(),
                source: MediaSource {
                    hold_after_media: true,
                    ..MediaSource::default()
                },
            }],
        )
    }

    /// Starts a camera that emits the first H.264 or H.265 track from an MP4 source.
    ///
    /// Samples are sent in file order without wall-clock pacing. Their RTP
    /// timestamps retain the MP4 track timing so client tests can verify media
    /// ordering without sleeping.
    pub fn from_mp4(path: impl AsRef<Path>) -> Result<Self, FakeRtspCameraError> {
        Self::from_mp4_on(SocketAddr::from(([127, 0, 0, 1], 0)), path)
    }

    /// Starts a camera at `address` that emits the first H.264 or H.265 MP4 track.
    pub fn from_mp4_on(
        address: SocketAddr,
        path: impl AsRef<Path>,
    ) -> Result<Self, FakeRtspCameraError> {
        Self::from_mp4_on_with_playback(address, path, Mp4Playback::default())
    }

    /// Starts an MP4-backed camera at `address` with explicit playback behavior.
    pub fn from_mp4_on_with_playback(
        address: SocketAddr,
        path: impl AsRef<Path>,
        playback: Mp4Playback,
    ) -> Result<Self, FakeRtspCameraError> {
        Self::start_with_sources_mode(
            address,
            vec![NamedMediaSource {
                path: "stream".into(),
                source: MediaSource::from_mp4_with_playback(path.as_ref(), playback)?,
            }],
            playback.looping,
        )
    }

    /// Starts a camera with separate H.264 or H.265 MP4 sources for high and low profiles.
    ///
    /// The profiles are available through [`Self::high_resolution_url`] and
    /// [`Self::low_resolution_url`]. Each URL creates an independent RTSP
    /// session using its corresponding MP4 source.
    pub fn from_mp4_streams(
        high_resolution: impl AsRef<Path>,
        low_resolution: impl AsRef<Path>,
    ) -> Result<Self, FakeRtspCameraError> {
        Self::from_mp4_streams_on(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            high_resolution,
            low_resolution,
        )
    }

    /// Starts a camera at `address` with separate H.264 or H.265 MP4 sources.
    pub fn from_mp4_streams_on(
        address: SocketAddr,
        high_resolution: impl AsRef<Path>,
        low_resolution: impl AsRef<Path>,
    ) -> Result<Self, FakeRtspCameraError> {
        Self::start_with_sources(
            address,
            vec![
                NamedMediaSource {
                    path: "high".into(),
                    source: MediaSource::from_mp4(high_resolution.as_ref())?,
                },
                NamedMediaSource {
                    path: "low".into(),
                    source: MediaSource::from_mp4(low_resolution.as_ref())?,
                },
            ],
        )
    }

    /// Starts a camera at `address` serving named RTSP paths from MP4 sources.
    pub fn from_named_mp4_streams_on<'a>(
        address: SocketAddr,
        streams: impl IntoIterator<Item = (&'a str, &'a Path)>,
    ) -> Result<Self, FakeRtspCameraError> {
        Self::from_named_mp4_streams_with_tplink_sdp(address, streams, false)
    }

    /// Starts a camera serving named RTSP paths with optional TP-Link mixed-case SDP quirk.
    pub fn from_named_mp4_streams_with_tplink_sdp<'a>(
        address: SocketAddr,
        streams: impl IntoIterator<Item = (&'a str, &'a Path)>,
        tplink_quirk_sdp: bool,
    ) -> Result<Self, FakeRtspCameraError> {
        Self::from_named_mp4_streams_with_playback(
            address,
            streams,
            Mp4Playback::default(),
            tplink_quirk_sdp,
        )
    }

    /// Starts a camera serving named RTSP paths with explicit playback and optional TP-Link SDP.
    pub fn from_named_mp4_streams_with_playback<'a>(
        address: SocketAddr,
        streams: impl IntoIterator<Item = (&'a str, &'a Path)>,
        playback: Mp4Playback,
        tplink_quirk_sdp: bool,
    ) -> Result<Self, FakeRtspCameraError> {
        let mut sources = Vec::new();
        for (path, mp4_path) in streams {
            let mut source = MediaSource::from_mp4_with_playback(mp4_path, playback)?;
            if tplink_quirk_sdp {
                let sdp = String::from_utf8_lossy(&source.describe_body).replace(
                    "o=- 1 1 IN IP4 127.0.0.1\r\ns=Retina Fake Camera\r\n",
                    "o=- 14665860 31787219 1 IN IP4 127.0.0.1\r\ns=Session streamed by \"TP-Link RTSP Server\"\r\n",
                );
                source.describe_body = Bytes::from(sdp);
            }
            sources.push(NamedMediaSource {
                path: path.into(),
                source,
            });
        }
        Self::start_with_sources_mode(address, sources, playback.looping)
    }

    fn start_with_sources(
        address: SocketAddr,
        sources: Vec<NamedMediaSource>,
    ) -> Result<Self, FakeRtspCameraError> {
        Self::start_with_sources_mode(address, sources, false)
    }

    fn start_with_sources_mode(
        address: SocketAddr,
        sources: Vec<NamedMediaSource>,
        concurrent: bool,
    ) -> Result<Self, FakeRtspCameraError> {
        #[cfg(windows)]
        let timer_resolution = WindowsTimerResolution::request(1);

        if sources.is_empty() {
            return Err(FakeRtspCameraError::Protocol(
                "fake camera needs at least one media source".to_string(),
            ));
        }
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let stream_paths = sources.iter().map(|source| source.path.clone()).collect();
        let (stop, stopped) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("fake-rtsp-camera".to_string())
            .spawn(move || {
                if concurrent {
                    serve_concurrent(listener, stopped, sources)
                } else {
                    serve(listener, stopped, sources)
                }
            })?;

        Ok(Self {
            address,
            stream_paths,
            stop,
            worker: Some(worker),
            #[cfg(windows)]
            _timer_resolution: timer_resolution,
        })
    }

    /// Returns the loopback address on which the fake camera accepts RTSP.
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    /// Returns the first configured fake camera profile URL.
    pub fn url(&self) -> Url {
        self.profile_url(
            self.stream_paths
                .first()
                .expect("fake camera has at least one profile"),
        )
    }

    /// Returns the RTSP URL for a configured profile path.
    pub fn stream_url(&self, profile: &str) -> Option<Url> {
        self.stream_paths
            .iter()
            .any(|path| path.as_ref() == profile)
            .then(|| self.profile_url(profile))
    }

    /// Returns the high-resolution profile URL created by [`Self::from_mp4_streams`].
    pub fn high_resolution_url(&self) -> Url {
        self.stream_url("high")
            .expect("multi-profile fake camera has a high profile")
    }

    /// Returns the low-resolution profile URL created by [`Self::from_mp4_streams`].
    pub fn low_resolution_url(&self) -> Url {
        self.stream_url("low")
            .expect("multi-profile fake camera has a low profile")
    }

    /// Waits for the expected client interaction and returns its request transcript.
    pub fn finish(mut self) -> Result<FakeRtspCameraTranscript, FakeRtspCameraError> {
        let worker = self.worker.take().expect("fake camera worker is present");
        let _ = self.stop.send(());
        worker
            .join()
            .map_err(|_| FakeRtspCameraError::WorkerPanicked)?
    }

    fn profile_url(&self, profile: &str) -> Url {
        Url::parse(&format!("rtsp://{}/{profile}", self.address))
            .expect("loopback RTSP URL is valid")
    }
}

// MP4 samples are transmitted in decode order. Their RTP timestamps identify
// presentation and may move backward or coincide for adjacent access units.
#[derive(Clone, Default)]
struct DecodeSchedule {
    origin: Option<u64>,
    runs: Vec<(usize, u64)>,
    duration_ticks: u64,
}

impl DecodeSchedule {
    fn add(
        &mut self,
        dts: u64,
        duration: u32,
        timescale: u32,
        packets: usize,
    ) -> Result<(), FakeRtspCameraError> {
        if packets == 0 {
            return Ok(());
        }
        let origin = *self.origin.get_or_insert(dts);
        let delta = dts.checked_sub(origin).ok_or_else(|| {
            FakeRtspCameraError::Mp4("MP4 decode time moved before its origin".into())
        })?;
        let scale = |value: u128| {
            u64::try_from(value * u128::from(RTP_CLOCK_RATE) / u128::from(timescale))
                .map_err(|_| FakeRtspCameraError::Mp4("MP4 decode duration overflowed".into()))
        };
        let ticks = scale(u128::from(delta))?;
        if self.runs.last().is_some_and(|&(_, last)| last > ticks) {
            return Err(FakeRtspCameraError::Mp4(
                "MP4 decode times are out of order".into(),
            ));
        }
        self.runs.push((packets, ticks));
        self.duration_ticks = scale(u128::from(delta) + u128::from(duration))?;
        Ok(())
    }
}

#[derive(Clone)]
struct MediaSource {
    describe_body: Bytes,
    rtp_packets: Vec<Bytes>,
    decode_schedule: Option<DecodeSchedule>,
    initial_sequence_number: u16,
    initial_timestamp: u32,
    hold_after_media: bool,
    playback: Mp4Playback,
}

#[derive(Clone)]
struct NamedMediaSource {
    path: Box<str>,
    source: MediaSource,
}

impl Default for MediaSource {
    fn default() -> Self {
        Self {
            describe_body: Bytes::from_static(DEFAULT_DESCRIBE_BODY),
            rtp_packets: vec![Bytes::from_static(&[
                0x80, 0xe0, 0x00, 0x01, 0x00, 0x01, 0x5f, 0x90, 0x01, 0x02, 0x03, 0x04, 0x65, 0x88,
                0x84, 0x21,
            ])],
            decode_schedule: None,
            initial_sequence_number: 1,
            initial_timestamp: 90_000,
            hold_after_media: false,
            playback: Mp4Playback::default(),
        }
    }
}

impl MediaSource {
    fn from_mp4(path: &Path) -> Result<Self, FakeRtspCameraError> {
        Self::from_mp4_with_playback(path, Mp4Playback::default())
    }

    fn from_mp4_with_playback(
        path: &Path,
        playback: Mp4Playback,
    ) -> Result<Self, FakeRtspCameraError> {
        let reader = mp4::read_mp4(File::open(path)?)
            .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?;
        let media_type = reader
            .tracks()
            .values()
            .filter_map(|track| {
                track
                    .media_type()
                    .ok()
                    .filter(|media_type| {
                        matches!(media_type, mp4::MediaType::H264 | mp4::MediaType::H265)
                    })
                    .map(|media_type| (track.track_id(), media_type))
            })
            .min_by_key(|(track_id, _)| *track_id)
            .map(|(_, media_type)| media_type)
            .ok_or_else(|| {
                FakeRtspCameraError::Mp4("MP4 source has no H.264 or H.265 video track".to_string())
            })?;
        match media_type {
            mp4::MediaType::H264 => Self::from_h264_mp4(path, playback),
            mp4::MediaType::H265 => Self::from_h265_mp4(path, playback),
            _ => unreachable!("video track selection only returns H.264 or H.265"),
        }
    }

    fn from_h264_mp4(path: &Path, playback: Mp4Playback) -> Result<Self, FakeRtspCameraError> {
        let mut reader = mp4::read_mp4(File::open(path)?)
            .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?;
        let mut h264_track = None;
        for track in reader.tracks().values() {
            if !matches!(track.media_type(), Ok(mp4::MediaType::H264)) {
                continue;
            }
            let avcc = track.trak.mdia.minf.stbl.stsd.avc1().ok_or_else(|| {
                FakeRtspCameraError::Mp4("H.264 track has no avc1 sample entry".to_string())
            })?;
            let nal_length_size =
                avcc.avcc
                    .length_size_minus_one
                    .checked_add(1)
                    .ok_or_else(|| {
                        FakeRtspCameraError::Mp4("H.264 NAL length size overflowed".to_string())
                    })?;
            let sps = track
                .sequence_parameter_set()
                .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?
                .to_vec();
            let pps = track
                .picture_parameter_set()
                .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?
                .to_vec();
            h264_track = Some((
                track.track_id(),
                track.timescale(),
                track.width(),
                track.height(),
                nal_length_size,
                sps,
                pps,
            ));
            break;
        }
        let Some((track_id, timescale, width, height, nal_length_size, sps, pps)) = h264_track
        else {
            return Err(FakeRtspCameraError::Mp4(
                "MP4 source has no H.264 video track".to_string(),
            ));
        };
        if timescale == 0 {
            return Err(FakeRtspCameraError::Mp4(
                "H.264 track has a zero timescale".to_string(),
            ));
        }
        if !(1..=4).contains(&nal_length_size) {
            return Err(FakeRtspCameraError::Mp4(format!(
                "H.264 track uses unsupported NAL length size {nal_length_size}"
            )));
        }

        let sample_count = reader
            .sample_count(track_id)
            .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?;
        if sample_count == 0 {
            return Err(FakeRtspCameraError::Mp4(
                "H.264 track has no samples".to_string(),
            ));
        }
        let first_sample = select_start_sample(
            &mut reader,
            track_id,
            sample_count,
            timescale,
            playback.start_at,
            "H.264",
        )?;

        let clock_rate = NonZeroU32::new(RTP_CLOCK_RATE).expect("RTP clock rate is non-zero");
        let mut packetizer = crate::codec::h264::Packetizer::new(
            RTP_MAX_PAYLOAD_SIZE,
            0,
            1,
            RTP_PAYLOAD_TYPE,
            FAKE_SSRC,
        )
        .map_err(FakeRtspCameraError::Mp4)?;
        let mut first_timestamp = None;
        let mut first_packet = None;
        let mut rtp_packets = Vec::new();
        let mut decode_schedule = DecodeSchedule::default();

        for sample_id in first_sample..=sample_count {
            let sample = reader
                .read_sample(track_id, sample_id)
                .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?
                .ok_or_else(|| {
                    FakeRtspCameraError::Mp4(format!(
                        "H.264 sample {sample_id} is missing from the MP4 source"
                    ))
                })?;
            let dts = sample.start_time;
            let duration = sample.duration;
            let packet_start = rtp_packets.len();
            let rtp_timestamp = presentation_timestamp(&sample, timescale);
            let start = *first_timestamp.get_or_insert(rtp_timestamp);
            let timestamp = crate::Timestamp::new(i64::from(rtp_timestamp), clock_rate, start)
                .ok_or_else(|| {
                    FakeRtspCameraError::Mp4(
                        "MP4 sample timestamp underflowed the RTP timeline".to_string(),
                    )
                })?;
            let sample = normalize_avcc_sample(sample.bytes, nal_length_size)?;
            packetizer
                .push(timestamp, sample)
                .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?;
            while let Some(packet) = packetizer.pull().map_err(FakeRtspCameraError::Mp4)? {
                if first_packet.is_none() {
                    let timestamp =
                        u32::try_from(packet.timestamp().timestamp()).map_err(|_| {
                            FakeRtspCameraError::Mp4(
                                "packetizer emitted an RTP timestamp outside u32".to_string(),
                            )
                        })?;
                    first_packet = Some((packet.sequence_number(), timestamp));
                }
                rtp_packets.push(Bytes::copy_from_slice(packet.raw()));
            }
            decode_schedule.add(dts, duration, timescale, rtp_packets.len() - packet_start)?;
        }

        let Some((initial_sequence_number, initial_timestamp)) = first_packet else {
            return Err(FakeRtspCameraError::Mp4(
                "H.264 MP4 source did not produce RTP packets".to_string(),
            ));
        };
        Ok(Self {
            describe_body: h264_describe_body(&sps, &pps, width, height)?,
            rtp_packets,
            decode_schedule: Some(decode_schedule),
            initial_sequence_number,
            initial_timestamp,
            hold_after_media: false,
            playback,
        })
    }

    #[cfg(feature = "h265")]
    fn from_h265_mp4(path: &Path, playback: Mp4Playback) -> Result<Self, FakeRtspCameraError> {
        let mut reader = mp4::read_mp4(File::open(path)?)
            .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?;
        let mut h265_track = None;
        for track in reader.tracks().values() {
            if !matches!(track.media_type(), Ok(mp4::MediaType::H265)) {
                continue;
            }
            let hev1 = track
                .trak
                .mdia
                .minf
                .stbl
                .stsd
                .hev1()
                .or_else(|| track.trak.mdia.minf.stbl.stsd.hvc1())
                .ok_or_else(|| {
                    FakeRtspCameraError::Mp4("H.265 track has no HEVC sample entry".to_string())
                })?;
            let configuration = hev1
                .hvcc
                .configuration()
                .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?;
            let vps = configuration.vps.into_iter().next().ok_or_else(|| {
                FakeRtspCameraError::Mp4("H.265 hvcC record has no VPS".to_string())
            })?;
            let sps = configuration.sps.into_iter().next().ok_or_else(|| {
                FakeRtspCameraError::Mp4("H.265 hvcC record has no SPS".to_string())
            })?;
            let pps = configuration.pps.into_iter().next().ok_or_else(|| {
                FakeRtspCameraError::Mp4("H.265 hvcC record has no PPS".to_string())
            })?;
            h265_track = Some((
                track.track_id(),
                track.timescale(),
                track.width(),
                track.height(),
                configuration.nal_length_size,
                vps,
                sps,
                pps,
            ));
            break;
        }
        let Some((track_id, timescale, width, height, nal_length_size, vps, sps, pps)) = h265_track
        else {
            return Err(FakeRtspCameraError::Mp4(
                "MP4 source has no H.265 video track".to_string(),
            ));
        };
        if timescale == 0 {
            return Err(FakeRtspCameraError::Mp4(
                "H.265 track has a zero timescale".to_string(),
            ));
        }
        if !(1..=4).contains(&nal_length_size) {
            return Err(FakeRtspCameraError::Mp4(format!(
                "H.265 track uses unsupported NAL length size {nal_length_size}"
            )));
        }

        let sample_count = reader
            .sample_count(track_id)
            .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?;
        if sample_count == 0 {
            return Err(FakeRtspCameraError::Mp4(
                "H.265 track has no samples".to_string(),
            ));
        }
        let first_sample = select_start_sample(
            &mut reader,
            track_id,
            sample_count,
            timescale,
            playback.start_at,
            "H.265",
        )?;

        let mut initial_timestamp = None;
        let mut rtp_packets = Vec::new();
        let mut decode_schedule = DecodeSchedule::default();
        let mut next_sequence_number = 1;
        for sample_id in first_sample..=sample_count {
            let sample = reader
                .read_sample(track_id, sample_id)
                .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?
                .ok_or_else(|| {
                    FakeRtspCameraError::Mp4(format!(
                        "H.265 sample {sample_id} is missing from the MP4 source"
                    ))
                })?;
            let timestamp = presentation_timestamp(&sample, timescale);
            let packet_count = rtp_packets.len();
            packetize_h265_sample(
                &sample.bytes,
                nal_length_size,
                timestamp,
                &mut next_sequence_number,
                &mut rtp_packets,
            )?;
            decode_schedule.add(
                sample.start_time,
                sample.duration,
                timescale,
                rtp_packets.len() - packet_count,
            )?;
            if packet_count != rtp_packets.len() && initial_timestamp.is_none() {
                initial_timestamp = Some(timestamp);
            }
        }

        let Some(initial_timestamp) = initial_timestamp else {
            return Err(FakeRtspCameraError::Mp4(
                "H.265 MP4 source did not produce RTP packets".to_string(),
            ));
        };
        Ok(Self {
            describe_body: h265_describe_body(&vps, &sps, &pps, width, height),
            rtp_packets,
            decode_schedule: Some(decode_schedule),
            initial_sequence_number: 1,
            initial_timestamp,
            hold_after_media: false,
            playback,
        })
    }

    #[cfg(not(feature = "h265"))]
    fn from_h265_mp4(_path: &Path, _playback: Mp4Playback) -> Result<Self, FakeRtspCameraError> {
        Err(FakeRtspCameraError::Mp4(
            "H.265 MP4 sources require Retina's h265 feature".to_string(),
        ))
    }
}

impl Drop for FakeRtspCamera {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let _ = self.stop.send(());
        let _ = worker.join();
    }
}

struct Connection<'a> {
    stream: TcpStream,
    framer: RtspFramer,
    messages: VecDeque<msg::Message>,
    stop: &'a Receiver<()>,
}

impl Connection<'_> {
    fn next_request(&mut self) -> Result<msg::Request, FakeRtspCameraError> {
        let mut buffer = [0_u8; 16 * 1024];

        loop {
            if let Some(message) = self.messages.pop_front() {
                return match message {
                    msg::Message::Request(request) => Ok(request),
                    message => Err(FakeRtspCameraError::Protocol(format!(
                        "expected RTSP request, got {message:?}"
                    ))),
                };
            }

            match self.stream.read(&mut buffer) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionReset,
                        "client closed the TCP connection before completing RTSP setup",
                    )
                    .into());
                }
                Ok(read) => {
                    let messages = self
                        .framer
                        .push(&buffer[..read])
                        .map_err(|error| FakeRtspCameraError::Protocol(error.to_string()))?;
                    self.messages
                        .extend(messages.into_iter().map(|message| message.message));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    if stopped(self.stop) {
                        return Err(FakeRtspCameraError::Stopped);
                    }
                }
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn service_inband_requests(
        &mut self,
        transcript: &mut FakeRtspCameraTranscript,
    ) -> Result<bool, FakeRtspCameraError> {
        let mut buffer = [0_u8; 4096];
        loop {
            while let Some(message) = self.messages.pop_front() {
                if !self.handle_inband_message(message, transcript)? {
                    return Ok(false);
                }
            }
            match self.stream.read(&mut buffer) {
                Ok(0) => return Ok(false),
                Ok(read) => {
                    let messages = self
                        .framer
                        .push(&buffer[..read])
                        .map_err(|error| FakeRtspCameraError::Protocol(error.to_string()))?;
                    self.messages
                        .extend(messages.into_iter().map(|message| message.message));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(true);
                }
                Err(error) if client_disconnected(&error) => return Ok(false),
                Err(error) => return Err(error.into()),
            }
        }
    }

    fn handle_inband_message(
        &mut self,
        message: msg::Message,
        transcript: &mut FakeRtspCameraTranscript,
    ) -> Result<bool, FakeRtspCameraError> {
        let msg::Message::Request(request) = message else {
            return Ok(true);
        };
        if request.method == msg::Method::OPTIONS || request.method == msg::Method::GET_PARAMETER {
            let mut headers = response_headers(&cseq(&request)?)?;
            headers.insert(msg::HeaderName::SESSION, header_value(FAKE_SESSION_ID)?);
            headers.insert(
                msg::HeaderName::PUBLIC,
                header_value("OPTIONS, DESCRIBE, SETUP, PLAY, GET_PARAMETER, TEARDOWN")?,
            );
            send_response_nonblocking(&mut self.stream, headers, Bytes::new(), self.stop)?;
            transcript.record(request);
            return Ok(true);
        }
        if request.method == msg::Method::TEARDOWN {
            let mut headers = response_headers(&cseq(&request)?)?;
            headers.insert(msg::HeaderName::SESSION, header_value(FAKE_SESSION_ID)?);
            send_response_nonblocking(&mut self.stream, headers, Bytes::new(), self.stop)?;
            transcript.record(request);
            return Ok(false);
        }
        Ok(true)
    }

    fn wait_for_client_close(&mut self) -> Result<(), FakeRtspCameraError> {
        let mut buffer = [0_u8; 16 * 1024];

        loop {
            match self.stream.read(&mut buffer) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                    ) =>
                {
                    if stopped(self.stop) {
                        return Err(FakeRtspCameraError::Stopped);
                    }
                }
                Err(error) if client_disconnected(&error) => {
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
}

fn client_disconnected(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::NotConnected
    )
}

fn recoverable_session_error(error: &FakeRtspCameraError) -> bool {
    matches!(
        error,
        FakeRtspCameraError::Io(io_error)
            if client_disconnected(io_error)
                || matches!(
                    io_error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                )
    )
}

const CONCURRENT_SESSIONS_MAX: usize = 16;

fn serve_concurrent(
    listener: TcpListener,
    stop: Receiver<()>,
    sources: Vec<NamedMediaSource>,
) -> Result<FakeRtspCameraTranscript, FakeRtspCameraError> {
    let sources = std::sync::Arc::new(sources);
    let mut transcript = FakeRtspCameraTranscript {
        requests: Vec::new(),
    };
    let mut workers: Vec<(Sender<()>, JoinHandle<Vec<msg::Request>>)> =
        Vec::with_capacity(CONCURRENT_SESSIONS_MAX);

    loop {
        for index in (0..workers.len()).rev() {
            if workers[index].1.is_finished() {
                let (_, handle) = workers.remove(index);
                if let Ok(requests) = handle.join() {
                    transcript.extend_bounded(requests);
                }
            }
        }
        let stream = match accept_one(&listener, &stop) {
            Ok(stream) => stream,
            Err(FakeRtspCameraError::Stopped) => break,
            Err(error) => {
                for (tx, _) in &workers {
                    let _ = tx.send(());
                }
                for (_, handle) in workers {
                    let _ = handle.join();
                }
                return Err(error);
            }
        };
        if workers.len() >= CONCURRENT_SESSIONS_MAX {
            drop(stream);
            continue;
        }
        let (worker_stop_tx, worker_stop_rx) = mpsc::channel();
        let worker_sources = std::sync::Arc::clone(&sources);
        if let Ok(handle) = thread::Builder::new()
            .name("fake-rtsp-session".to_string())
            .spawn(move || serve_single_stream(stream, &worker_stop_rx, &worker_sources))
        {
            workers.push((worker_stop_tx, handle));
        }
    }

    for (tx, _) in &workers {
        let _ = tx.send(());
    }
    for (_, handle) in workers {
        if let Ok(requests) = handle.join() {
            transcript.extend_bounded(requests);
        }
    }
    Ok(transcript)
}

fn serve_single_stream(
    stream: TcpStream,
    stop: &Receiver<()>,
    sources: &[NamedMediaSource],
) -> Vec<msg::Request> {
    let mut transcript = FakeRtspCameraTranscript {
        requests: Vec::new(),
    };
    let _ = serve_single_stream_inner(stream, stop, sources, &mut transcript);
    transcript.requests
}

fn serve_single_stream_inner(
    stream: TcpStream,
    stop: &Receiver<()>,
    sources: &[NamedMediaSource],
    transcript: &mut FakeRtspCameraTranscript,
) -> Result<(), FakeRtspCameraError> {
    stream.set_nodelay(true).ok();
    stream.set_read_timeout(Some(READ_POLL_INTERVAL))?;
    stream.set_write_timeout(Some(WRITE_STALL_TIMEOUT))?;
    let mut connection = Connection {
        stream,
        framer: RtspFramer::default(),
        messages: VecDeque::new(),
        stop,
    };
    let describe = expect_request(&mut connection, msg::Method::DESCRIBE, transcript)?;
    expect_header(&describe, "Accept", "application/sdp")?;
    let presentation_url = request_url(&describe)?;
    let source = source_for(sources, &presentation_url)?;
    serve_presentation(
        &mut connection,
        describe,
        presentation_url,
        source,
        transcript,
    )
}

fn serve(
    listener: TcpListener,
    stop: Receiver<()>,
    sources: Vec<NamedMediaSource>,
) -> Result<FakeRtspCameraTranscript, FakeRtspCameraError> {
    let mut transcript = FakeRtspCameraTranscript {
        requests: Vec::new(),
    };

    loop {
        let stream = match accept_one(&listener, &stop) {
            Ok(stream) => stream,
            Err(FakeRtspCameraError::Stopped) => return Ok(transcript),
            Err(error) => return Err(error),
        };
        stream.set_nodelay(true).ok();
        stream.set_read_timeout(Some(READ_POLL_INTERVAL))?;
        stream.set_write_timeout(Some(WRITE_STALL_TIMEOUT))?;
        let mut connection = Connection {
            stream,
            framer: RtspFramer::default(),
            messages: VecDeque::new(),
            stop: &stop,
        };
        let describe = match expect_request(&mut connection, msg::Method::DESCRIBE, &mut transcript)
        {
            Ok(describe) => describe,
            Err(FakeRtspCameraError::Stopped) => return Ok(transcript),
            Err(error) if recoverable_session_error(&error) => continue,
            Err(error) => return Err(error),
        };
        expect_header(&describe, "Accept", "application/sdp")?;
        let presentation_url = request_url(&describe)?;
        let source = source_for(&sources, &presentation_url)?;
        match serve_presentation(
            &mut connection,
            describe,
            presentation_url,
            source,
            &mut transcript,
        ) {
            Ok(()) => {}
            Err(FakeRtspCameraError::Stopped) => return Ok(transcript),
            Err(error) if recoverable_session_error(&error) => continue,
            Err(error) => return Err(error),
        }
    }
}

fn source_for(
    sources: &[NamedMediaSource],
    presentation_url: &Url,
) -> Result<MediaSource, FakeRtspCameraError> {
    let requested_path = presentation_url.path().trim_matches('/');
    sources
        .iter()
        .find(|source| source.path.as_ref() == requested_path)
        .map(|source| source.source.clone())
        .ok_or_else(|| {
            FakeRtspCameraError::Protocol(format!("no fake camera profile for {presentation_url}"))
        })
}

fn serve_presentation(
    connection: &mut Connection<'_>,
    describe: msg::Request,
    presentation_url: Url,
    source: MediaSource,
    transcript: &mut FakeRtspCameraTranscript,
) -> Result<(), FakeRtspCameraError> {
    let stream_url = track_url(&presentation_url)?;
    send_describe(
        &mut connection.stream,
        &cseq(&describe)?,
        &source.describe_body,
    )?;

    let setup = expect_request(connection, msg::Method::SETUP, transcript)?;
    if setup.request_uri.as_ref() != Some(&stream_url) {
        return Err(FakeRtspCameraError::Protocol(format!(
            "expected SETUP for {stream_url}, got {:?}",
            setup.request_uri
        )));
    }
    let transport = setup_transport(&setup, &connection.stream)?;
    send_setup(&mut connection.stream, &cseq(&setup)?, &transport)?;

    let play = expect_request(connection, msg::Method::PLAY, transcript)?;
    if play.request_uri.as_ref() != Some(&presentation_url) {
        return Err(FakeRtspCameraError::Protocol(format!(
            "expected PLAY for {presentation_url}, got {:?}",
            play.request_uri
        )));
    }
    expect_header(&play, "Session", FAKE_SESSION_ID)?;
    send_play(&mut connection.stream, &cseq(&play)?, &stream_url, &source)?;
    connection.stream.set_nonblocking(true)?;
    let source_playback = source.playback;
    let hold_after_media = source.hold_after_media;
    let stop = connection.stop;
    send_rtp_packets_with_stream(
        RtpStream::Managed {
            connection,
            transcript,
        },
        &transport,
        &source.rtp_packets,
        source.decode_schedule.as_ref(),
        source_playback,
        stop,
    )?;
    if hold_after_media {
        loop {
            if stopped(stop) {
                return Err(FakeRtspCameraError::Stopped);
            }
            thread::sleep(READ_POLL_INTERVAL);
        }
    }
    if matches!(&transport, SessionTransport::Udp { .. }) {
        let _ = connection.stream.set_nonblocking(false);
        connection.wait_for_client_close()?;
    }
    Ok(())
}

fn accept_one(
    listener: &TcpListener,
    stop: &Receiver<()>,
) -> Result<TcpStream, FakeRtspCameraError> {
    loop {
        match listener.accept() {
            Ok((stream, _)) => return Ok(stream),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                match stop.recv_timeout(ACCEPT_POLL_INTERVAL) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                        return Err(FakeRtspCameraError::Stopped);
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
            Err(error) => return Err(error.into()),
        }
    }
}

fn stopped(stop: &Receiver<()>) -> bool {
    matches!(stop.try_recv(), Ok(()) | Err(TryRecvError::Disconnected))
}

fn expect_request(
    connection: &mut Connection,
    method: msg::Method,
    transcript: &mut FakeRtspCameraTranscript,
) -> Result<msg::Request, FakeRtspCameraError> {
    loop {
        let request = connection.next_request()?;
        if request.method == msg::Method::OPTIONS {
            send_options(&mut connection.stream, &cseq(&request)?)?;
            transcript.record(request);
            continue;
        }
        if request.method != method {
            return Err(FakeRtspCameraError::Protocol(format!(
                "expected {method} request, got {}",
                request.method
            )));
        }
        transcript.record(request.clone());
        return Ok(request);
    }
}

fn request_url(request: &msg::Request) -> Result<Url, FakeRtspCameraError> {
    request
        .request_uri
        .clone()
        .ok_or_else(|| FakeRtspCameraError::Protocol("RTSP request URI must not be *".to_string()))
}

fn track_url(presentation_url: &Url) -> Result<Url, FakeRtspCameraError> {
    Url::parse(&format!(
        "{}/trackID=0",
        presentation_url.as_str().trim_end_matches('/')
    ))
    .map_err(|error| FakeRtspCameraError::Protocol(error.to_string()))
}

fn cseq(request: &msg::Request) -> Result<String, FakeRtspCameraError> {
    request
        .headers
        .get("CSeq")
        .map(ToString::to_string)
        .ok_or_else(|| FakeRtspCameraError::Protocol("request has no CSeq header".to_string()))
}

fn expect_header(
    request: &msg::Request,
    name: &str,
    expected: &str,
) -> Result<(), FakeRtspCameraError> {
    match request.headers.get(name).map(ToString::to_string) {
        Some(value) if value == expected => Ok(()),
        Some(value) => Err(FakeRtspCameraError::Protocol(format!(
            "expected {name}: {expected}, got {value}"
        ))),
        None => Err(FakeRtspCameraError::Protocol(format!(
            "request has no {name} header"
        ))),
    }
}

enum SessionTransport {
    Tcp {
        channel: u8,
    },
    Udp {
        rtp: UdpSocket,
        _rtcp: UdpSocket,
        client_rtp: SocketAddr,
    },
}

fn setup_transport(
    request: &msg::Request,
    stream: &TcpStream,
) -> Result<SessionTransport, FakeRtspCameraError> {
    let transport = request.headers.get("Transport").ok_or_else(|| {
        FakeRtspCameraError::Protocol("SETUP request has no Transport header".to_string())
    })?;
    if let Some(channels) = transport
        .split(';')
        .find_map(|part| part.trim().strip_prefix("interleaved="))
    {
        let (rtp, rtcp) = channels.split_once('-').ok_or_else(|| {
            FakeRtspCameraError::Protocol("invalid interleaved channel range".to_string())
        })?;
        let rtp = rtp.parse::<u8>().map_err(|error| {
            FakeRtspCameraError::Protocol(format!("invalid RTP interleaved channel: {error}"))
        })?;
        let rtcp = rtcp.parse::<u8>().map_err(|error| {
            FakeRtspCameraError::Protocol(format!("invalid RTCP interleaved channel: {error}"))
        })?;
        if rtp.checked_add(1) != Some(rtcp) {
            return Err(FakeRtspCameraError::Protocol(format!(
                "expected adjacent interleaved channels, got {rtp}-{rtcp}"
            )));
        }
        return Ok(SessionTransport::Tcp { channel: rtp });
    }

    let client_ports = transport
        .split(';')
        .find_map(|part| part.trim().strip_prefix("client_port="))
        .ok_or_else(|| {
            FakeRtspCameraError::Protocol(
                "SETUP request has neither interleaved nor client_port transport".to_string(),
            )
        })?;
    let (client_rtp_port, client_rtcp_port) = parse_port_pair(client_ports, "client")?;
    let peer_ip = stream.peer_addr()?.ip();
    let local_ip = stream.local_addr()?.ip();
    let (rtp, rtcp) = bind_udp_pair(local_ip)?;
    let client_rtp = SocketAddr::new(peer_ip, client_rtp_port);
    let client_rtcp = SocketAddr::new(peer_ip, client_rtcp_port);
    let _ = client_rtcp;
    Ok(SessionTransport::Udp {
        rtp,
        _rtcp: rtcp,
        client_rtp,
    })
}

fn parse_port_pair(ports: &str, side: &str) -> Result<(u16, u16), FakeRtspCameraError> {
    let (rtp, rtcp) = ports
        .split_once('-')
        .ok_or_else(|| FakeRtspCameraError::Protocol(format!("invalid {side}_port range")))?;
    let rtp = rtp.parse::<u16>().map_err(|error| {
        FakeRtspCameraError::Protocol(format!("invalid {side} RTP port: {error}"))
    })?;
    let rtcp = rtcp.parse::<u16>().map_err(|error| {
        FakeRtspCameraError::Protocol(format!("invalid {side} RTCP port: {error}"))
    })?;
    if rtp.checked_add(1) != Some(rtcp) {
        return Err(FakeRtspCameraError::Protocol(format!(
            "expected adjacent {side} RTP/RTCP ports, got {rtp}-{rtcp}"
        )));
    }
    Ok((rtp, rtcp))
}

fn bind_udp_pair(
    local_ip: std::net::IpAddr,
) -> Result<(UdpSocket, UdpSocket), FakeRtspCameraError> {
    for _ in 0..100 {
        let rtp = UdpSocket::bind(SocketAddr::new(local_ip, 0))?;
        let rtp_port = rtp.local_addr()?.port();
        let Some(rtcp_port) = rtp_port.checked_add(1) else {
            continue;
        };
        if let Ok(rtcp) = UdpSocket::bind(SocketAddr::new(local_ip, rtcp_port)) {
            return Ok((rtp, rtcp));
        }
    }
    Err(FakeRtspCameraError::Protocol(
        "unable to allocate an adjacent UDP RTP/RTCP port pair".to_string(),
    ))
}

fn send_describe(
    stream: &mut TcpStream,
    cseq: &str,
    body: &Bytes,
) -> Result<(), FakeRtspCameraError> {
    let mut headers = response_headers(cseq)?;
    headers.insert(
        msg::HeaderName::CONTENT_TYPE,
        header_value("application/sdp")?,
    );
    headers.insert(
        header_name("Content-Length")?,
        header_value(body.len().to_string())?,
    );
    send_response(stream, headers, body.clone())
}

fn send_options(stream: &mut TcpStream, cseq: &str) -> Result<(), FakeRtspCameraError> {
    let mut headers = response_headers(cseq)?;
    headers.insert(
        msg::HeaderName::PUBLIC,
        header_value("OPTIONS, DESCRIBE, SETUP, PLAY")?,
    );
    send_response(stream, headers, Bytes::new())
}

fn send_setup(
    stream: &mut TcpStream,
    cseq: &str,
    transport: &SessionTransport,
) -> Result<(), FakeRtspCameraError> {
    let mut headers = response_headers(cseq)?;
    headers.insert(msg::HeaderName::SESSION, header_value(FAKE_SESSION_ID)?);
    let transport_header = match transport {
        SessionTransport::Tcp { channel } => format!(
            "RTP/AVP/TCP;unicast;interleaved={channel}-{};ssrc={FAKE_SSRC:08x}",
            channel + 1
        ),
        SessionTransport::Udp {
            rtp, client_rtp, ..
        } => {
            let server_port = rtp.local_addr()?.port();
            format!(
                "RTP/AVP/UDP;unicast;client_port={}-{};server_port={server_port}-{};source={};ssrc={FAKE_SSRC:08x}",
                client_rtp.port(),
                client_rtp.port() + 1,
                server_port + 1,
                rtp.local_addr()?.ip(),
            )
        }
    };
    headers.insert(msg::HeaderName::TRANSPORT, header_value(transport_header)?);
    send_response(stream, headers, Bytes::new())
}

fn send_play(
    stream: &mut TcpStream,
    cseq: &str,
    stream_url: &Url,
    source: &MediaSource,
) -> Result<(), FakeRtspCameraError> {
    let mut headers = response_headers(cseq)?;
    headers.insert(msg::HeaderName::SESSION, header_value(FAKE_SESSION_ID)?);
    headers.insert(
        msg::HeaderName::RTP_INFO,
        header_value(format!(
            "url={stream_url};seq={};rtptime={}",
            source.initial_sequence_number, source.initial_timestamp
        ))?,
    );
    send_response(stream, headers, Bytes::new())
}

enum RtpStream<'a, 'stop> {
    Blocking(&'a mut TcpStream),
    Managed {
        connection: &'a mut Connection<'stop>,
        transcript: &'a mut FakeRtspCameraTranscript,
    },
}

impl RtpStream<'_, '_> {
    const fn is_nonblocking(&self) -> bool {
        matches!(self, Self::Managed { .. })
    }

    const fn tcp_mut(&mut self) -> &mut TcpStream {
        match self {
            Self::Blocking(stream) => stream,
            Self::Managed { connection, .. } => &mut connection.stream,
        }
    }

    fn service_inband(&mut self) -> Result<bool, FakeRtspCameraError> {
        match self {
            Self::Blocking(_) => Ok(true),
            Self::Managed {
                connection,
                transcript,
            } => connection.service_inband_requests(transcript),
        }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn send_rtp_packets(
    stream: &mut TcpStream,
    transport: &SessionTransport,
    packets: &[Bytes],
    schedule: Option<&DecodeSchedule>,
    playback: Mp4Playback,
    stop: &Receiver<()>,
) -> Result<(), FakeRtspCameraError> {
    send_rtp_packets_with_stream(
        RtpStream::Blocking(stream),
        transport,
        packets,
        schedule,
        playback,
        stop,
    )
}

fn send_rtp_packets_with_stream(
    mut stream: RtpStream<'_, '_>,
    transport: &SessionTransport,
    packets: &[Bytes],
    schedule: Option<&DecodeSchedule>,
    playback: Mp4Playback,
    stop: &Receiver<()>,
) -> Result<(), FakeRtspCameraError> {
    let accepts_client_close = matches!(transport, SessionTransport::Tcp { .. });
    let first_timestamp = packets
        .first()
        .map(|packet| rtp_timestamp(packet))
        .transpose()?;
    let loop_duration_ticks = playback
        .looping
        .then(|| match schedule {
            Some(clock) if clock.duration_ticks > 0 => Ok(clock.duration_ticks),
            Some(_) => Err(FakeRtspCameraError::Mp4(
                "looping MP4 requires a positive decode duration".into(),
            )),
            None => rtp_loop_duration(packets).map(u64::from),
        })
        .transpose()?;
    let packet_count = u64::try_from(packets.len()).map_err(|_| {
        FakeRtspCameraError::Protocol("RTP packet count does not fit u64".to_string())
    })?;
    let playback_started = Instant::now();
    let mut loop_index = 0_u64;
    let mut write_buf = Vec::new();
    let mut last_inband_poll = Instant::now();
    loop {
        let loop_elapsed_ticks = match loop_duration_ticks {
            Some(duration) => loop_index.checked_mul(duration).ok_or_else(|| {
                FakeRtspCameraError::Protocol("RTP playback timeline overflowed".to_string())
            })?,
            None => 0,
        };
        let sequence_offset =
            u16::try_from(loop_index.wrapping_mul(packet_count) % (u64::from(u16::MAX) + 1))
                .expect("sequence offset is reduced to u16 range");
        let timestamp_offset = u32::try_from(loop_elapsed_ticks % (u64::from(u32::MAX) + 1))
            .expect("timestamp offset is reduced to u32 range");

        let mut send_times = schedule.into_iter().flat_map(|clock| {
            clock
                .runs
                .iter()
                .flat_map(|&(count, time)| std::iter::repeat_n(time, count))
        });
        for packet in packets {
            if playback.realtime {
                let send_ticks = if schedule.is_some() {
                    send_times.next().ok_or_else(|| {
                        FakeRtspCameraError::Mp4("missing MP4 decode schedule".into())
                    })?
                } else {
                    u64::from(
                        rtp_timestamp(packet)?
                            .wrapping_sub(first_timestamp.expect("non-empty RTP packet sequence")),
                    )
                };
                let elapsed_ticks =
                    loop_elapsed_ticks.checked_add(send_ticks).ok_or_else(|| {
                        FakeRtspCameraError::Protocol(
                            "RTP playback timeline overflowed".to_string(),
                        )
                    })?;
                if !wait_for_media_time_with_inband(
                    playback_started,
                    elapsed_ticks,
                    stop,
                    &mut stream,
                )? {
                    return Ok(());
                }
            } else if stream.is_nonblocking() && last_inband_poll.elapsed() >= INBAND_POLL_INTERVAL
            {
                last_inband_poll = Instant::now();
                if !stream.service_inband()? {
                    return Ok(());
                }
            }
            let packet = if loop_index == 0 {
                packet.clone()
            } else {
                shifted_rtp_packet(packet, sequence_offset, timestamp_offset)?
            };
            let result: Result<(), FakeRtspCameraError> = match transport {
                SessionTransport::Tcp { channel } => {
                    if stream.is_nonblocking() {
                        write_buf.clear();
                        msg::OwnedMessage::Data {
                            channel_id: *channel,
                            body: packet,
                        }
                        .write(&mut write_buf)
                        .map_err(FakeRtspCameraError::from)
                        .and_then(|()| write_nonblocking(stream.tcp_mut(), &write_buf, stop))
                    } else {
                        msg::OwnedMessage::Data {
                            channel_id: *channel,
                            body: packet,
                        }
                        .write(stream.tcp_mut())
                        .map_err(FakeRtspCameraError::from)
                    }
                }
                SessionTransport::Udp {
                    rtp, client_rtp, ..
                } => rtp
                    .send_to(&packet, client_rtp)
                    .map(|_| ())
                    .map_err(FakeRtspCameraError::from),
            };
            if let Err(error) = result {
                if accepts_client_close
                    && matches!(
                        &error,
                        FakeRtspCameraError::Io(io_error) if client_disconnected(io_error)
                    )
                {
                    return Ok(());
                }
                return Err(error);
            }
        }
        if !playback.looping {
            break;
        }
        loop_index = loop_index.checked_add(1).ok_or_else(|| {
            FakeRtspCameraError::Protocol("RTP playback loop count overflowed".to_string())
        })?;
    }
    match stream.tcp_mut().flush() {
        Ok(()) => Ok(()),
        Err(error) if accepts_client_close && client_disconnected(&error) => Ok(()),
        Err(error) if stream.is_nonblocking() && error.kind() == io::ErrorKind::WouldBlock => {
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn wait_for_media_time_with_inband(
    playback_started: Instant,
    elapsed_ticks: u64,
    stop: &Receiver<()>,
    stream: &mut RtpStream<'_, '_>,
) -> Result<bool, FakeRtspCameraError> {
    let elapsed_nanos = elapsed_ticks.checked_mul(1_000_000_000).ok_or_else(|| {
        FakeRtspCameraError::Protocol("RTP playback duration overflowed".to_string())
    })? / u64::from(RTP_CLOCK_RATE);
    let deadline = playback_started + Duration::from_nanos(elapsed_nanos);
    loop {
        if !stream.service_inband()? {
            return Ok(false);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Ok(true);
        };
        let poll_step = if stream.is_nonblocking() {
            INBAND_POLL_INTERVAL
        } else {
            READ_POLL_INTERVAL
        };
        match stop.recv_timeout(remaining.min(poll_step)) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                return Err(FakeRtspCameraError::Stopped);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn rtp_timestamp(packet: &[u8]) -> Result<u32, FakeRtspCameraError> {
    let timestamp = packet.get(4..8).ok_or_else(|| {
        FakeRtspCameraError::Protocol("RTP packet is too short for a timestamp".to_string())
    })?;
    Ok(u32::from_be_bytes(
        timestamp.try_into().expect("four-byte RTP timestamp slice"),
    ))
}

fn rtp_loop_duration(packets: &[Bytes]) -> Result<u32, FakeRtspCameraError> {
    let first_timestamp = packets
        .first()
        .ok_or_else(|| {
            FakeRtspCameraError::Protocol(
                "looping playback requires at least one RTP packet".to_string(),
            )
        })
        .and_then(|packet| rtp_timestamp(packet))?;
    let mut previous_timestamp = first_timestamp;
    let mut final_step = None;
    for packet in packets.iter().skip(1) {
        let timestamp = rtp_timestamp(packet)?;
        if timestamp == previous_timestamp {
            continue;
        }
        let step = timestamp.wrapping_sub(previous_timestamp);
        if step > i32::MAX as u32 {
            return Err(FakeRtspCameraError::Protocol(
                "looping playback requires ordered RTP timestamps".to_string(),
            ));
        }
        final_step = Some(step);
        previous_timestamp = timestamp;
    }
    previous_timestamp
        .wrapping_sub(first_timestamp)
        .checked_add(final_step.ok_or_else(|| {
            FakeRtspCameraError::Protocol(
                "looping playback requires at least two RTP timestamps".to_string(),
            )
        })?)
        .ok_or_else(|| FakeRtspCameraError::Protocol("RTP loop duration overflowed".to_string()))
}

fn shifted_rtp_packet(
    packet: &Bytes,
    sequence_offset: u16,
    timestamp_offset: u32,
) -> Result<Bytes, FakeRtspCameraError> {
    let sequence = packet.get(2..4).ok_or_else(|| {
        FakeRtspCameraError::Protocol("RTP packet is too short for a sequence number".to_string())
    })?;
    let sequence = u16::from_be_bytes(
        sequence
            .try_into()
            .expect("two-byte RTP sequence number slice"),
    );
    let timestamp = rtp_timestamp(packet)?;
    let mut shifted = packet.to_vec();
    shifted[2..4].copy_from_slice(&sequence.wrapping_add(sequence_offset).to_be_bytes());
    shifted[4..8].copy_from_slice(&timestamp.wrapping_add(timestamp_offset).to_be_bytes());
    Ok(Bytes::from(shifted))
}

fn h264_describe_body(
    sps: &[u8],
    pps: &[u8],
    width: u16,
    height: u16,
) -> Result<Bytes, FakeRtspCameraError> {
    let [_, profile, compatibility, level, ..] = sps else {
        return Err(FakeRtspCameraError::Mp4(
            "H.264 SPS is too short to derive profile-level-id".to_string(),
        ));
    };
    Ok(Bytes::from(format!(
        "v=0\r\n\
o=- 1 1 IN IP4 127.0.0.1\r\n\
s=Retina Fake Camera\r\n\
t=0 0\r\n\
a=control:*\r\n\
m=video 0 RTP/AVP {RTP_PAYLOAD_TYPE}\r\n\
a=rtpmap:{RTP_PAYLOAD_TYPE} H264/{RTP_CLOCK_RATE}\r\n\
a=x-dimensions:{width},{height}\r\n\
a=fmtp:{RTP_PAYLOAD_TYPE} profile-level-id={profile:02x}{compatibility:02x}{level:02x}; packetization-mode=1; sprop-parameter-sets={},{}\r\n\
a=control:trackID=0\r\n",
        STANDARD.encode(sps),
        STANDARD.encode(pps),
    )))
}

#[cfg(feature = "h265")]
fn h265_describe_body(vps: &[u8], sps: &[u8], pps: &[u8], width: u16, height: u16) -> Bytes {
    Bytes::from(format!(
        "v=0\r\n\
o=- 1 1 IN IP4 127.0.0.1\r\n\
s=Retina Fake Camera\r\n\
t=0 0\r\n\
a=control:*\r\n\
m=video 0 RTP/AVP {RTP_PAYLOAD_TYPE}\r\n\
a=rtpmap:{RTP_PAYLOAD_TYPE} H265/{RTP_CLOCK_RATE}\r\n\
a=x-dimensions:{width},{height}\r\n\
a=fmtp:{RTP_PAYLOAD_TYPE} tx-mode=SRST; sprop-vps={}; sprop-sps={}; sprop-pps={}\r\n\
a=control:trackID=0\r\n",
        STANDARD.encode(vps),
        STANDARD.encode(sps),
        STANDARD.encode(pps),
    ))
}

fn normalize_avcc_sample(sample: Bytes, nal_length_size: u8) -> Result<Bytes, FakeRtspCameraError> {
    let mut input = sample.as_ref();
    let mut output = Vec::with_capacity(sample.len());
    while !input.is_empty() {
        if input.len() < usize::from(nal_length_size) {
            return Err(FakeRtspCameraError::Mp4(
                "H.264 sample ends inside an AVCC NAL length".to_string(),
            ));
        }
        let (length, remaining) = input.split_at(usize::from(nal_length_size));
        let nal_length = length
            .iter()
            .fold(0_usize, |length, byte| (length << 8) | usize::from(*byte));
        if nal_length == 0 || remaining.len() < nal_length {
            return Err(FakeRtspCameraError::Mp4(
                "H.264 sample has an invalid AVCC NAL length".to_string(),
            ));
        }
        output.extend_from_slice(
            &u32::try_from(nal_length)
                .map_err(|_| {
                    FakeRtspCameraError::Mp4(
                        "H.264 NAL exceeds the RTP packetizer limit".to_string(),
                    )
                })?
                .to_be_bytes(),
        );
        output.extend_from_slice(&remaining[..nal_length]);
        input = &remaining[nal_length..];
    }
    Ok(Bytes::from(output))
}

#[cfg(feature = "h265")]
fn packetize_h265_sample(
    sample: &[u8],
    nal_length_size: u8,
    timestamp: u32,
    next_sequence_number: &mut u16,
    packets: &mut Vec<Bytes>,
) -> Result<(), FakeRtspCameraError> {
    let nals = length_prefixed_nals(sample, nal_length_size, "H.265")?;
    for (index, nal) in nals.iter().enumerate() {
        packetize_h265_nal(
            nal,
            index + 1 == nals.len(),
            timestamp,
            next_sequence_number,
            packets,
        )?;
    }
    Ok(())
}

#[cfg(feature = "h265")]
fn length_prefixed_nals<'a>(
    sample: &'a [u8],
    nal_length_size: u8,
    codec: &str,
) -> Result<Vec<&'a [u8]>, FakeRtspCameraError> {
    let mut input = sample;
    let mut nals = Vec::new();
    while !input.is_empty() {
        if input.len() < usize::from(nal_length_size) {
            return Err(FakeRtspCameraError::Mp4(format!(
                "{codec} sample ends inside an AVCC NAL length"
            )));
        }
        let (length, remaining) = input.split_at(usize::from(nal_length_size));
        let nal_length = length
            .iter()
            .fold(0_usize, |length, byte| (length << 8) | usize::from(*byte));
        if nal_length == 0 || remaining.len() < nal_length {
            return Err(FakeRtspCameraError::Mp4(format!(
                "{codec} sample has an invalid AVCC NAL length"
            )));
        }
        nals.push(&remaining[..nal_length]);
        input = &remaining[nal_length..];
    }
    if nals.is_empty() {
        return Err(FakeRtspCameraError::Mp4(format!(
            "{codec} sample has no NAL units"
        )));
    }
    Ok(nals)
}

#[cfg(feature = "h265")]
fn packetize_h265_nal(
    nal: &[u8],
    mark: bool,
    timestamp: u32,
    next_sequence_number: &mut u16,
    packets: &mut Vec<Bytes>,
) -> Result<(), FakeRtspCameraError> {
    let Some((&first, rest)) = nal.split_first() else {
        return Err(FakeRtspCameraError::Mp4(
            "H.265 sample has an empty NAL unit".to_string(),
        ));
    };
    let Some((&second, payload)) = rest.split_first() else {
        return Err(FakeRtspCameraError::Mp4(
            "H.265 NAL is missing its second header byte".to_string(),
        ));
    };
    if (first & 0x80) != 0 || (second & 0x07) == 0 {
        return Err(FakeRtspCameraError::Mp4(
            "H.265 NAL has an invalid header".to_string(),
        ));
    }
    let nal_type = (first >> 1) & 0x3f;
    if nal_type >= 48 {
        return Err(FakeRtspCameraError::Mp4(
            "H.265 MP4 sample contains an RTP packetization NAL".to_string(),
        ));
    }
    if nal.len() <= usize::from(RTP_MAX_PAYLOAD_SIZE) {
        push_rtp_packet(nal, mark, timestamp, next_sequence_number, packets);
        return Ok(());
    }

    let fragment_capacity = usize::from(RTP_MAX_PAYLOAD_SIZE) - 3;
    let payload_header = [(first & 0x81) | (49 << 1), second];
    let mut offset = 0;
    while offset < payload.len() {
        let end = (offset + fragment_capacity).min(payload.len());
        let start = offset == 0;
        let final_fragment = end == payload.len();
        let mut fragment = Vec::with_capacity(3 + end - offset);
        fragment.extend_from_slice(&payload_header);
        fragment.push((u8::from(start) << 7) | (u8::from(final_fragment) << 6) | nal_type);
        fragment.extend_from_slice(&payload[offset..end]);
        push_rtp_packet(
            &fragment,
            mark && final_fragment,
            timestamp,
            next_sequence_number,
            packets,
        );
        offset = end;
    }
    Ok(())
}

#[cfg(feature = "h265")]
fn push_rtp_packet(
    payload: &[u8],
    mark: bool,
    timestamp: u32,
    next_sequence_number: &mut u16,
    packets: &mut Vec<Bytes>,
) {
    let mut packet = Vec::with_capacity(12 + payload.len());
    packet.extend_from_slice(&[
        0x80,
        (u8::from(mark) << 7) | RTP_PAYLOAD_TYPE,
        (*next_sequence_number >> 8) as u8,
        *next_sequence_number as u8,
    ]);
    packet.extend_from_slice(&timestamp.to_be_bytes());
    packet.extend_from_slice(&FAKE_SSRC.to_be_bytes());
    packet.extend_from_slice(payload);
    *next_sequence_number = next_sequence_number.wrapping_add(1);
    packets.push(Bytes::from(packet));
}

fn presentation_timestamp(sample: &mp4::Mp4Sample, timescale: u32) -> u32 {
    let pts = i128::from(sample.start_time) + i128::from(sample.rendering_offset);
    let ticks = (pts * i128::from(RTP_CLOCK_RATE)).div_euclid(i128::from(timescale));
    u32::try_from(ticks.rem_euclid(1_i128 << 32)).expect("wire RTP timestamp is reduced to 32 bits")
}

fn select_start_sample<R: Read + std::io::Seek>(
    reader: &mut mp4::Mp4Reader<R>,
    track_id: u32,
    sample_count: u32,
    timescale: u32,
    start_at: Duration,
    codec: &str,
) -> Result<u32, FakeRtspCameraError> {
    let target = u128::from(start_at.as_secs())
        .checked_mul(u128::from(timescale))
        .and_then(|ticks| {
            ticks.checked_add(
                u128::from(start_at.subsec_nanos()) * u128::from(timescale) / 1_000_000_000,
            )
        })
        .and_then(|ticks| u64::try_from(ticks).ok())
        .ok_or_else(|| FakeRtspCameraError::Mp4("MP4 start time overflowed".to_string()))?;
    let mut sync_before = None;
    let mut sync_after = None;
    for sample_id in 1..=sample_count {
        let sample = reader
            .read_sample(track_id, sample_id)
            .map_err(|error| FakeRtspCameraError::Mp4(error.to_string()))?
            .ok_or_else(|| {
                FakeRtspCameraError::Mp4(format!(
                    "{codec} sample {sample_id} is missing from the MP4 source"
                ))
            })?;
        if !sample.is_sync {
            continue;
        }
        if sample.start_time <= target {
            sync_before = Some(sample_id);
        } else {
            sync_after = Some(sample_id);
            break;
        }
    }
    sync_before
        .or(sync_after)
        .ok_or_else(|| FakeRtspCameraError::Mp4(format!("{codec} track has no sync samples")))
}

fn response_headers(cseq: &str) -> Result<msg::Headers, FakeRtspCameraError> {
    Ok([(msg::HeaderName::CSEQ, header_value(cseq)?)].into())
}

fn header_name(name: &str) -> Result<msg::HeaderName, FakeRtspCameraError> {
    msg::HeaderName::try_from(name)
        .map_err(|error| FakeRtspCameraError::Protocol(error.to_string()))
}

fn header_value(value: impl Into<String>) -> Result<msg::HeaderValue, FakeRtspCameraError> {
    msg::HeaderValue::try_from(value.into())
        .map_err(|error| FakeRtspCameraError::Protocol(error.to_string()))
}

fn send_response(
    stream: &mut TcpStream,
    headers: msg::Headers,
    body: Bytes,
) -> Result<(), FakeRtspCameraError> {
    msg::OwnedMessage::Response {
        head: msg::Response {
            status_code: msg::StatusCode::OK,
            reason_phrase: "OK".to_string(),
            headers,
        },
        body,
    }
    .write(stream)?;
    stream.flush()?;
    Ok(())
}

fn send_response_nonblocking(
    stream: &mut TcpStream,
    headers: msg::Headers,
    body: Bytes,
    stop: &Receiver<()>,
) -> Result<(), FakeRtspCameraError> {
    let mut encoded = Vec::new();
    msg::OwnedMessage::Response {
        head: msg::Response {
            status_code: msg::StatusCode::OK,
            reason_phrase: "OK".to_string(),
            headers,
        },
        body,
    }
    .write(&mut encoded)?;
    write_nonblocking(stream, &encoded, stop)
}

fn write_nonblocking(
    stream: &mut TcpStream,
    mut bytes: &[u8],
    stop: &Receiver<()>,
) -> Result<(), FakeRtspCameraError> {
    let mut blocked_since: Option<Instant> = None;
    while !bytes.is_empty() {
        if stopped(stop) {
            return Err(FakeRtspCameraError::Stopped);
        }
        match stream.write(bytes) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::WriteZero).into()),
            Ok(written) => {
                bytes = &bytes[written..];
                blocked_since = None;
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                let start = *blocked_since.get_or_insert_with(Instant::now);
                if start.elapsed() >= WRITE_STALL_TIMEOUT {
                    return Err(error.into());
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mp4_camera_sends_duplicate_and_reordered_rtp_times_on_the_decode_schedule() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/exact_frame_step/duplicate-pts.mp4");
        let playback = Mp4Playback::realtime_looping(Duration::ZERO);
        let source = MediaSource::from_mp4_with_playback(&path, playback).unwrap();
        let schedule = source.decode_schedule.as_ref().unwrap();
        assert_eq!(schedule.duration_ticks, 720 * 90);
        let offsets: Vec<_> = schedule.runs.iter().map(|&(_, when)| when).collect();
        let dts_ms = [0, 40, 80, 120, 240, 280, 320, 440, 480, 520, 640, 680];
        assert_eq!(offsets, dts_ms.map(|ms| ms * 90));
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let (stop, stopped) = mpsc::channel();
        let sender = thread::spawn(move || {
            send_rtp_packets(
                &mut server,
                &SessionTransport::Tcp { channel: 0 },
                &source.rtp_packets,
                source.decode_schedule.as_ref(),
                playback,
                &stopped,
            )
        });
        let pts_ms = [0, 200, 40, 40, 280, 240, 400, 600, 440, 480, 640, 640];
        for cycle in [0, 720] {
            for ms in pts_ms {
                loop {
                    let packet = read_interleaved_rtp(&mut client);
                    assert_eq!(
                        u32::from_be_bytes(packet[4..8].try_into().unwrap()),
                        (ms + cycle) * 90
                    );
                    if packet[1] & 0x80 != 0 {
                        break;
                    }
                }
            }
        }
        stop.send(()).unwrap();
        assert!(matches!(
            sender.join().unwrap(),
            Err(FakeRtspCameraError::Stopped)
        ));
    }

    #[test]
    fn paced_rtp_delivery_follows_media_timestamps() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let (_stop, stopped) = mpsc::channel();
        let packets = [rtp_packet(1, 0), rtp_packet(2, 9_000)];
        let started = Instant::now();

        let sender = thread::spawn(move || {
            send_rtp_packets(
                &mut server,
                &SessionTransport::Tcp { channel: 0 },
                &packets,
                None,
                Mp4Playback::realtime(Duration::ZERO),
                &stopped,
            )
            .unwrap();
        });
        let mut frame = [0_u8; 4 + 12];
        client.read_exact(&mut frame).unwrap();
        client.read_exact(&mut frame).unwrap();

        assert!(started.elapsed() >= Duration::from_millis(80));
        sender.join().unwrap();
    }

    #[test]
    fn looping_rtp_delivery_keeps_timeline_monotonic() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let (stop, stopped) = mpsc::channel();
        let packets = [rtp_packet(1, 0), rtp_packet(2, 900)];

        let sender = thread::spawn(move || {
            assert!(matches!(
                send_rtp_packets(
                    &mut server,
                    &SessionTransport::Tcp { channel: 0 },
                    &packets,
                    None,
                    Mp4Playback::realtime_looping(Duration::ZERO),
                    &stopped,
                ),
                Err(FakeRtspCameraError::Stopped)
            ));
        });
        let received = (0..6)
            .map(|_| read_interleaved_rtp(&mut client))
            .collect::<Vec<_>>();

        assert_eq!(
            received
                .iter()
                .map(|packet| u16::from_be_bytes(packet[2..4].try_into().unwrap()))
                .collect::<Vec<_>>(),
            [1, 2, 3, 4, 5, 6]
        );
        assert_eq!(
            received
                .iter()
                .map(|packet| u32::from_be_bytes(packet[4..8].try_into().unwrap()))
                .collect::<Vec<_>>(),
            [0, 900, 1_800, 2_700, 3_600, 4_500]
        );
        stop.send(()).unwrap();
        sender.join().unwrap();
    }

    fn rtp_packet(sequence: u16, timestamp: u32) -> Bytes {
        let mut packet = [0_u8; 12];
        packet[0] = 0x80;
        packet[1] = RTP_PAYLOAD_TYPE;
        packet[2..4].copy_from_slice(&sequence.to_be_bytes());
        packet[4..8].copy_from_slice(&timestamp.to_be_bytes());
        Bytes::copy_from_slice(&packet)
    }

    fn read_interleaved_rtp(stream: &mut TcpStream) -> Vec<u8> {
        let mut header = [0_u8; 4];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(&header[..2], &[b'$', 0]);
        let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
        assert!(length >= 12);
        let mut packet = vec![0; length];
        stream.read_exact(&mut packet).unwrap();
        packet
    }

    fn read_next_rtsp_response(stream: &mut TcpStream, framer: &mut RtspFramer) -> String {
        let mut buf = [0_u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0, "unexpected EOF waiting for RTSP response");
            for message in framer.push(&buf[..n]).unwrap() {
                if let msg::Message::Response(response) = message.message {
                    return format!(
                        "{} CSeq={}",
                        u16::from(response.status_code),
                        response.headers.get("CSeq").map_or("", |value| &**value)
                    );
                }
            }
        }
    }

    #[test]
    fn answers_inband_options_and_reconnects_after_aborted_handshake() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/exact_frame_step/duplicate-pts.mp4");
        let server = FakeRtspCamera::from_mp4_on_with_playback(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            &path,
            Mp4Playback::realtime_looping(Duration::ZERO),
        )
        .unwrap();
        let url = server.stream_url("stream").unwrap();
        let addr = server.address();

        // Aborted connection before DESCRIBE must not terminate the listener.
        let aborted = TcpStream::connect(addr).unwrap();
        drop(aborted);

        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut framer = RtspFramer::default();
        write!(
            client,
            "DESCRIBE {url} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=1"
        );

        write!(
            client,
            "SETUP {url}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=2"
        );

        write!(
            client,
            "PLAY {url} RTSP/1.0\r\nCSeq: 3\r\nSession: {FAKE_SESSION_ID}\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=3"
        );

        write!(
            client,
            "OPTIONS {url} RTSP/1.0\r\nCSeq: 4\r\nSession: {FAKE_SESSION_ID}\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=4"
        );

        write!(
            client,
            "TEARDOWN {url} RTSP/1.0\r\nCSeq: 5\r\nSession: {FAKE_SESSION_ID}\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=5"
        );
        drop(client);

        // Listener remains alive for a subsequent session.
        let mut second = TcpStream::connect(addr).unwrap();
        second
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut second_framer = RtspFramer::default();
        write!(
            second,
            "DESCRIBE {url} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut second, &mut second_framer),
            "200 CSeq=1"
        );
        drop(second);

        let transcript = server.finish().unwrap();
        assert!(
            transcript
                .requests()
                .iter()
                .any(|req| req.method == msg::Method::OPTIONS)
        );
    }

    fn start_interleaved_play(addr: SocketAddr, url: &Url) -> TcpStream {
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut framer = RtspFramer::default();
        write!(
            client,
            "DESCRIBE {url} RTSP/1.0\r\nCSeq: 1\r\nAccept: application/sdp\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=1"
        );
        write!(
            client,
            "SETUP {url}/trackID=0 RTSP/1.0\r\nCSeq: 2\r\nTransport: RTP/AVP/TCP;unicast;interleaved=0-1\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=2"
        );
        write!(
            client,
            "PLAY {url} RTSP/1.0\r\nCSeq: 3\r\nSession: {FAKE_SESSION_ID}\r\n\r\n"
        )
        .unwrap();
        assert_eq!(
            read_next_rtsp_response(&mut client, &mut framer),
            "200 CSeq=3"
        );
        client
    }

    #[test]
    fn looping_mp4_camera_serves_two_concurrent_clients_without_deadlock() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/exact_frame_step/duplicate-pts.mp4");
        let server = FakeRtspCamera::from_mp4_on_with_playback(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            &path,
            Mp4Playback::realtime_looping(Duration::ZERO),
        )
        .unwrap();
        let url = server.stream_url("stream").unwrap();
        let addr = server.address();

        let mut client1 = start_interleaved_play(addr, &url);
        assert!(!read_interleaved_rtp(&mut client1).is_empty());

        let mut client2 = start_interleaved_play(addr, &url);
        assert!(!read_interleaved_rtp(&mut client2).is_empty());

        drop(client2);
        drop(client1);

        let transcript = server.finish().unwrap();
        let play_count = transcript
            .requests()
            .iter()
            .filter(|req| req.method == msg::Method::PLAY)
            .count();
        assert!(
            play_count >= 2,
            "expected at least 2 PLAY requests, got {play_count}"
        );
    }
}
