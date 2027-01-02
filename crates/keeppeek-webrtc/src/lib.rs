//! Provides thread-based WebRTC delivery for encoded camera frames.

use bytes::Bytes;
use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded};
use keeppeek_media_core::{
    StreamKind, VideoCodec,
    demand::{RecordingDemand, RecordingDemandGuard},
    media_time::duration_to_ticks,
    nal,
    privacy::{MediaPermit, PrivacyRegistry, TransportPermits},
};
use keeppeek_proto::{
    ControlEnvelope, Error as ControlError, ErrorCode, Response as ControlResponse,
    control_envelope, response as control_response,
};
use network_interface::{Addr, NetworkInterface, NetworkInterfaceConfig};
use polling::{Event as PollEvent, Events, PollMode, Poller};
use prost::Message;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::{
        Arc, Condvar, Mutex, OnceLock, RwLock, Weak,
        atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub use str0m::Candidate;
pub use str0m::change::SdpOffer;

pub mod audio;
pub mod interactive_ice;
use audio::{
    AudioCodec as WebRtcAudioCodec, AudioFrame as WebRtcAudioFrame, AudioQueue, decode_g711,
};
use str0m::{
    Event, IceConnectionState, Input, Output, Rtc, RtcConfig,
    bwe::{Bitrate, BweKind},
    change::SdpAnswer,
    channel::{ChannelConfig, ChannelId, Reliability},
    crypto::dtls::DtlsVersion,
    format::Codec,
    media::{Frequency, KeyframeRequest, MediaKind, MediaTime, Mid},
    net::{Protocol, Receive},
    rtp::{Extension, ExtensionValues, RtpWrite, SeqNo},
};

mod background;
mod bandwidth;
mod camera_updates;
#[doc(hidden)]
pub mod dependency_descriptor;
mod live_timing;
#[doc(hidden)]
pub mod motion;
mod nat_mapping;
mod session_registry;
pub mod stream_metadata;
mod subscriptions;
#[cfg(test)]
mod transport_privacy_tests;
mod udp_mux;

#[cfg(any(test, feature = "test-support"))]
pub mod test_queue;

use session_registry::SessionRegistry;

const fn audio_codec_name(codec: WebRtcAudioCodec) -> &'static str {
    match codec {
        WebRtcAudioCodec::Aac => "aac",
        WebRtcAudioCodec::G711Alaw => "pcma",
        WebRtcAudioCodec::G711Ulaw => "pcmu",
        WebRtcAudioCodec::PcmS16Le => "pcm_s16le",
    }
}

const FRAME_QUEUE_CAPACITY: usize = 1_000;
const RAW_VIDEO_SUBSCRIPTION_CAPACITY: usize = 64;
const RAW_AUDIO_SUBSCRIPTION_CAPACITY: usize = 64;

const _: () = {
    assert!(RAW_VIDEO_SUBSCRIPTION_CAPACITY > 0);
    assert!(RAW_AUDIO_SUBSCRIPTION_CAPACITY > 0);
};
const API_SESSION_THREAD_STACK_BYTES: usize = 4 * 1024 * 1024;
const API_DATA_QUEUE_CAPACITY: usize = 64;
const API_BACKGROUND_OUTBOUND_MAX_BYTES: usize = 8 * 1_024 * 1_024;
const API_BACKGROUND_OUTBOUND_MAX_MESSAGES: usize = 512;
const API_OUTBOUND_MAX_BYTES: usize = 520 * 1_024 * 1_024;
const API_OUTBOUND_MAX_MESSAGES: usize = 20_000;
const API_EVENT_ATTACHMENT_CHUNK_BYTES: usize = 32 * 1_024;
const API_EVENT_ATTACHMENT_MAX_BYTES: usize = 8 * 1_024 * 1_024;
const API_PENDING_EVENT_MAX_BYTES: usize =
    API_EVENT_ATTACHMENT_MAX_BYTES + MAX_CONTROL_MESSAGE_BYTES;
const API_CONTROL_NOTIFICATION_MAX_BYTES: usize = 2 * 1_024 * 1_024;
const API_CONTROL_NOTIFICATION_MAX_MESSAGES: usize = 512;
#[cfg(test)]
const UDP_PACKET_CAPACITY: usize = 2_048;
const MAX_UDP_DATAGRAMS_PER_WAKE: usize = 256;
// ICE peers send from a few candidate addresses. Each cache miss costs a probe socket.
const MAX_PEER_DESTINATIONS: usize = 16;
const DEFAULT_FRAME_TICKS: u64 = 3_000;
const INITIAL_EGRESS_BITRATE: Bitrate = Bitrate::mbps(12);
const DEFAULT_MAIN_BITRATE: Bitrate = Bitrate::mbps(8);
const DEFAULT_SUB_BITRATE: Bitrate = Bitrate::mbps(1);
const MAX_DESIRED_BITRATE: Bitrate = Bitrate::mbps(100);
const MAX_PROBE_PADDING_BITRATE: Bitrate = Bitrate::mbps(25);
const KEYFRAME_ONLY_MIN_INTERVAL: Duration = Duration::from_secs(1);
const KEYFRAME_ONLY_BITRATE_DIVISOR: u64 = 5;
const KEYFRAME_ONLY_MIN_BITRATE_BPS: u64 = 128_000;
const SOURCE_BITRATE_WINDOW: Duration = Duration::from_secs(1);
const TARGET_FRAME_DELIVERY: Duration = Duration::from_millis(100);
const DESIRED_BITRATE_REFRESH: Duration = Duration::from_secs(1);
const UPGRADE_HOLD: Duration = Duration::from_secs(1);
const DOWNGRADE_HOLD: Duration = Duration::from_secs(1);
/// Bounds an HTTP close request while the poller wakes and the session thread releases resources.
const SESSION_CLOSE_WAIT: Duration = Duration::from_secs(1);
/// Bounds initial ICE and DTLS handshake before closing an unconnected WebRTC session.
// ICE-lite sessions with trickle offers stay in Checking until a client sends STUN.
const ICE_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Bounds transient ICE disconnection before terminating a WebRTC session.
// str0m/is-0.11.1 emits Disconnected intermittently and can recover back to Connected.
const ICE_DISCONNECT_GRACE: Duration = Duration::from_secs(10);
const _: () = assert!(!ICE_CONNECT_TIMEOUT.is_zero());
/// Limits client-generated track identifiers kept in server session state.
const MAX_TRACK_ID_BYTES: usize = 64;
const CONTROL_CHANNEL_LABEL: &str = "control-channel";
const RELIABLE_DATA_CHANNEL_LABEL: &str = "reliable-data";
const UNRELIABLE_DATA_CHANNEL_LABEL: &str = "unreliable-data";
const STORED_MEDIA_CHANNEL_LABEL: &str = "stored-media";
const STORED_MEDIA_SCRUB_CHANNEL_LABEL: &str = "stored-media-scrub";
const STORED_MEDIA_SCRUB_MAX_RETRANSMITS: u16 = 2;
/// Global SCTP send-buffer ceiling configured on str0m (must exceed both stored-media caps plus
/// headroom so streams 0..=2 never starve behind stored-media bursts).
const SCTP_MAX_BUFFERED_AMOUNT_BYTES: usize = 1024 * 1_024;
/// Caps in-flight SCTP bytes per stored-media channel so seeks drop stale queued chunks locally.
const STORED_MEDIA_SCTP_BUFFER_CAP_BYTES: usize = 256 * 1_024;
const STORED_MEDIA_SCTP_LOW_WATERMARK_BYTES: usize = 64 * 1_024;
const _: () = assert!(
    STORED_MEDIA_SCTP_BUFFER_CAP_BYTES * 2 < SCTP_MAX_BUFFERED_AMOUNT_BYTES,
    "stored-media channel caps must leave SCTP headroom for control and reliable-data"
);
const _: () = assert!(
    STORED_MEDIA_SCTP_LOW_WATERMARK_BYTES < STORED_MEDIA_SCTP_BUFFER_CAP_BYTES,
    "low watermark must sit below stored-media buffer cap"
);
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 64 * 1_024;
const MAX_DATA_MESSAGE_BYTES: usize = 64 * 1_024;
const API_MEDIA_FRAME_CHUNK_BYTES: usize = 48 * 1_024;

#[derive(Debug, Clone, Copy)]
struct SessionChannels {
    control: ChannelId,
    reliable_data: ChannelId,
    unreliable_data: ChannelId,
    stored_media: ChannelId,
    stored_media_scrub: ChannelId,
}

fn session_channel_configs() -> [ChannelConfig; 5] {
    [
        ChannelConfig {
            label: CONTROL_CHANNEL_LABEL.to_owned(),
            negotiated: Some(0),
            ..ChannelConfig::default()
        },
        ChannelConfig {
            label: RELIABLE_DATA_CHANNEL_LABEL.to_owned(),
            negotiated: Some(1),
            ..ChannelConfig::default()
        },
        ChannelConfig {
            label: UNRELIABLE_DATA_CHANNEL_LABEL.to_owned(),
            ordered: false,
            reliability: Reliability::MaxRetransmits { retransmits: 0 },
            negotiated: Some(2),
            ..ChannelConfig::default()
        },
        ChannelConfig {
            label: STORED_MEDIA_CHANNEL_LABEL.to_owned(),
            ordered: false,
            reliability: Reliability::Reliable,
            negotiated: Some(3),
            ..ChannelConfig::default()
        },
        ChannelConfig {
            label: STORED_MEDIA_SCRUB_CHANNEL_LABEL.to_owned(),
            ordered: false,
            reliability: Reliability::MaxRetransmits {
                retransmits: STORED_MEDIA_SCRUB_MAX_RETRANSMITS,
            },
            negotiated: Some(4),
            ..ChannelConfig::default()
        },
    ]
}

fn configure_session_channels(rtc: &mut Rtc) -> SessionChannels {
    let mut direct = rtc.direct_api();
    let [
        control_config,
        reliable_config,
        unreliable_config,
        stored_media_config,
        stored_media_scrub_config,
    ] = session_channel_configs();
    let control = direct.create_data_channel(control_config);
    let reliable_data = direct.create_data_channel(reliable_config);
    let unreliable_data = direct.create_data_channel(unreliable_config);
    let stored_media = direct.create_data_channel(stored_media_config);
    let stored_media_scrub = direct.create_data_channel(stored_media_scrub_config);
    SessionChannels {
        control,
        reliable_data,
        unreliable_data,
        stored_media,
        stored_media_scrub,
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn test_api_offer() -> SdpOffer {
    let mut offerer = rtc_config().build(Instant::now());
    let mut changes = offerer.sdp_api();
    for config in session_channel_configs() {
        changes.add_channel_with_config(config);
    }
    changes
        .apply()
        .expect("documented API channel offer must be valid")
        .0
}

#[cfg(any(test, feature = "test-support"))]
pub mod authorization_test_support;

pub trait ControlRequestHandler: Send + Sync {
    fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch;

    fn authorize_session_command(
        &self,
        _session_id: SessionId,
        _request: &keeppeek_proto::Request,
    ) -> Result<(), ControlHandlerError> {
        Ok(())
    }

    fn handle_for_session(
        &self,
        _session_id: SessionId,
        request: keeppeek_proto::Request,
    ) -> ControlDispatch {
        self.handle(request)
    }

    fn handle_data_for_session(
        &self,
        _session_id: SessionId,
        _channel: keeppeek_proto::DataChannelKind,
        _message: keeppeek_proto::Message,
    ) -> Result<(), ControlHandlerError> {
        Err(ControlHandlerError::new(
            ErrorCode::UnsupportedRequest,
            "data messages are not implemented by this server",
        ))
    }

    fn unsubscribe_for_session(&self, _session_id: SessionId, _subscription_ids: &[String]) {}

    fn has_event_subscription(&self, _session_id: SessionId, _subscription_id: &str) -> bool {
        false
    }

    fn source_reset(&self, _camera_ip: IpAddr) {}

    fn session_closed(&self, _session_id: SessionId) {}

    fn session_privacy_retired(&self, session_id: SessionId) {
        self.session_closed(session_id);
    }

    fn talkback_source_failed(&self, _source_id: &str, _owner: SessionId) {}

    fn resolve_media_subscription(
        &self,
        _request: &keeppeek_proto::SubscribeMedia,
    ) -> Result<MediaSubscriptionPlan, ControlHandlerError> {
        Err(ControlHandlerError::new(
            ErrorCode::UnsupportedRequest,
            "media subscriptions are not implemented by this server",
        ))
    }

    fn camera_capability(
        &self,
        _session_id: SessionId,
        _source_id: &str,
    ) -> Option<keeppeek_proto::CameraInfo> {
        None
    }

    fn initial_capabilities(
        &self,
        _session_id: SessionId,
    ) -> Option<keeppeek_proto::ServerCapabilities> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct MediaSubscriptionPlan {
    pub media_kind: keeppeek_proto::MediaKind,
    pub source_session_id: String,
    pub camera_ip: IpAddr,
    pub has_main_stream: bool,
    pub has_sub_stream: bool,
    pub recording_label: String,
    pub quality: StreamQuality,
    pub delivery_transport: keeppeek_proto::DeliveryTransport,
    pub codec: keeppeek_proto::CodecDescriptor,
    pub format: keeppeek_proto::MediaDataFormat,
    pub selected_variant_id: String,
}

#[derive(Debug)]
pub struct ControlHandlerError {
    pub code: ErrorCode,
    pub message: String,
    pub close_session: bool,
}

impl ControlHandlerError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            close_session: false,
        }
    }
}

pub type PostSendAction = Box<dyn FnOnce() + Send>;

pub struct ControlDispatch {
    pub response: ControlResponse,
    pub after_send: Option<PostSendAction>,
    pub data_messages: Vec<OutboundDataMessage>,
    pub notifications: Vec<keeppeek_proto::Notification>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataChannelTarget {
    Reliable,
    Unreliable,
    StoredMedia,
    StoredMediaScrub,
}

impl DataChannelTarget {
    const fn bit(self) -> u8 {
        match self {
            Self::Reliable => 1 << 0,
            Self::Unreliable => 1 << 1,
            Self::StoredMedia => 1 << 2,
            Self::StoredMediaScrub => 1 << 3,
        }
    }

    const fn is_stored_media_paced(self) -> bool {
        matches!(self, Self::StoredMedia | Self::StoredMediaScrub)
    }
}

#[derive(Debug)]
pub struct OutboundDataMessage {
    pub permit: Option<MediaPermit>,
    pub target: DataChannelTarget,
    pub group: String,
    pub message: keeppeek_proto::Message,
}

pub struct OutboundEventDelivery {
    pub permit: Option<MediaPermit>,
    pub event: keeppeek_proto::Event,
    pub attachment_target: Option<DataChannelTarget>,
    pub attachment_bytes: Option<Arc<[u8]>>,
    pub additional_attachments: Vec<(String, Arc<[u8]>)>,
    pub guard: EventDeliveryGuard,
}

#[derive(Clone, Debug)]
pub struct EventDeliveryGuard {
    active: Arc<AtomicBool>,
}

impl Default for EventDeliveryGuard {
    fn default() -> Self {
        Self {
            active: Arc::new(AtomicBool::new(true)),
        }
    }
}

impl EventDeliveryGuard {
    pub fn cancel(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

struct EnvelopeDispatch {
    envelope: ControlEnvelope,
    after_send: Option<PostSendAction>,
    data_messages: Vec<OutboundDataMessage>,
    notifications: Vec<keeppeek_proto::Notification>,
}

struct ControlDecodeError {
    request_id: u64,
    message: &'static str,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamQuality {
    #[default]
    Auto,
    High,
    Low,
    KeyframeOnly,
}

impl StreamQuality {
    const fn as_u8(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::High => 1,
            Self::Low => 2,
            Self::KeyframeOnly => 3,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::High,
            2 => Self::Low,
            3 => Self::KeyframeOnly,
            _ => Self::Auto,
        }
    }

    const fn is_keyframe_only(self) -> bool {
        matches!(self, Self::KeyframeOnly)
    }
}

impl std::fmt::Display for StreamQuality {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Auto => formatter.write_str("auto"),
            Self::High => formatter.write_str("high"),
            Self::Low => formatter.write_str("low"),
            Self::KeyframeOnly => formatter.write_str("keyframe_only"),
        }
    }
}

fn keyframe_only_bitrate_bps(source_bps: u64) -> u64 {
    (source_bps / KEYFRAME_ONLY_BITRATE_DIVISOR)
        .max(KEYFRAME_ONLY_MIN_BITRATE_BPS)
        .min(source_bps)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct SessionId(u64);

impl SessionId {
    pub const fn from_u64(value: u64) -> Self {
        Self(value)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for SessionId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(formatter)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct TrackId(String);

impl TrackId {
    pub fn parse(value: String) -> anyhow::Result<Self> {
        if value.is_empty()
            || value.len() > MAX_TRACK_ID_BYTES
            || !value.bytes().all(|byte| byte.is_ascii_graphic())
        {
            anyhow::bail!("live track ID must contain 1 to 64 visible ASCII characters");
        }
        Ok(Self(value))
    }
}

impl std::fmt::Display for TrackId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[cfg(any(test, feature = "test-support"))]
pub struct Session {
    pub id: SessionId,
    pub answer: SdpAnswer,
}

pub struct PreparedApiSession {
    inner: Arc<Inner>,
    session_id: SessionId,
    io: Option<SessionIo>,
    channels: SessionChannels,
    control: Arc<ApiSessionControl>,
    shutdown: Arc<AtomicBool>,
    data_rx: Option<Receiver<ApiSessionCommand>>,
    registered: bool,
}

impl PreparedApiSession {
    pub const fn id(&self) -> SessionId {
        self.session_id
    }

    pub const fn answer(&self) -> &SdpAnswer {
        &self
            .io
            .as_ref()
            .expect("prepared API session has not been started")
            .answer
    }

    pub fn register_control(&mut self) {
        if !self.registered {
            self.inner
                .sessions
                .insert_api(self.session_id, self.control.clone());
            self.registered = true;
        }
    }

    pub fn start(mut self) -> anyhow::Result<SdpAnswer> {
        self.register_control();
        let SessionIo {
            rtc,
            socket,
            answer,
            interactive_ice,
        } = self
            .io
            .take()
            .expect("prepared API session has not been started");
        let data_rx = self
            .data_rx
            .take()
            .expect("prepared API session has not been started");
        let session_id = self.session_id;
        let control = self.control.clone();
        let shutdown = self.shutdown.clone();
        if shutdown.load(Ordering::Acquire) {
            drop(socket);
            notify_api_session_exit(&control, session_id, None);
            self.inner.sessions.remove_api(session_id);
            self.inner.sessions.release_id(session_id);
            control.finish();
            return Ok(answer);
        }
        let channels = self.channels;
        let thread_inner = self.inner.clone();
        let thread_control = control.clone();
        let thread = match std::thread::Builder::new()
            .name(format!("webrtc-api-{session_id}"))
            .stack_size(API_SESSION_THREAD_STACK_BYTES)
            .spawn(move || {
                let result = run_api_session(
                    rtc,
                    socket,
                    interactive_ice,
                    channels,
                    thread_control.clone(),
                    shutdown,
                    data_rx,
                );
                if let Err(error) = &result {
                    tracing::debug!(%error, "API WebRTC session stopped with error");
                }
                notify_api_session_exit(&thread_control, session_id, result.as_ref().err());
                thread_inner.sessions.remove_api(session_id);
                thread_control.finish();
            }) {
            Ok(thread) => thread,
            Err(error) => {
                self.inner.sessions.remove_api(session_id);
                self.inner.sessions.release_id(session_id);
                control.finish();
                return Err(error.into());
            }
        };
        self.inner.sessions.push_thread(session_id, thread);
        Ok(answer)
    }
}

impl Drop for PreparedApiSession {
    fn drop(&mut self) {
        if let Some(io) = self.io.take() {
            drop(io);
            if self.registered {
                self.inner.sessions.remove_api(self.session_id);
            }
            self.inner.sessions.release_id(self.session_id);
            if self.registered {
                self.control.finish();
            }
        }
    }
}

fn notify_api_session_exit(
    control: &ApiSessionControl,
    session_id: SessionId,
    error: Option<&anyhow::Error>,
) {
    if let Some(handler) = control
        .control_handler
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(Weak::upgrade)
    {
        if error.is_some_and(|error| {
            error.is::<keeppeek_media_core::privacy::PrivacyTransportRetired>()
        }) {
            handler.session_privacy_retired(session_id);
        } else {
            handler.session_closed(session_id);
        }
    }
}

#[derive(Debug, Clone)]
pub struct TrackPlan {
    pub track_id: TrackId,
    pub camera_ip: IpAddr,
    pub has_main_stream: bool,
    pub has_sub_stream: bool,
    pub selected_stream: StreamKind,
    pub recording_label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Source {
    pub camera_ip: IpAddr,
    pub stream: StreamKind,
}

#[derive(Debug, Clone)]
struct MediaFrame {
    codec: VideoCodec,
    is_keyframe: bool,
    received_at: Instant,
    timestamp: Option<Duration>,
    data: plurality::Arc<MediaFrameData>,
}

#[cfg(test)]
fn test_media_frame_data(data: MediaFrameData) -> plurality::Arc<MediaFrameData> {
    static TEST_FRAME_POOL: std::sync::LazyLock<FrameDataPool> =
        std::sync::LazyLock::new(FrameDataPool::default);
    TEST_FRAME_POOL.alloc(data)
}

#[derive(Debug)]
struct MediaFrameData {
    permit: Option<MediaPermit>,
    avcc: Bytes,
    rtp_packets: OnceLock<Vec<Arc<[u8]>>>,
    #[cfg(any(test, feature = "test-support"))]
    annexb: OnceLock<Arc<[u8]>>,
    h264_profile_level_id: OnceLock<Option<u32>>,
}

impl MediaFrameData {
    const fn new(avcc: Bytes) -> Self {
        Self {
            avcc,
            permit: None,
            rtp_packets: OnceLock::new(),
            #[cfg(any(test, feature = "test-support"))]
            annexb: OnceLock::new(),
            h264_profile_level_id: OnceLock::new(),
        }
    }

    fn rtp_packets(&self, codec: VideoCodec) -> &[Arc<[u8]>] {
        self.rtp_packets.get_or_init(|| {
            dependency_descriptor::packetize_avcc(
                codec,
                &self.avcc,
                dependency_descriptor::MAX_RTP_VIDEO_PAYLOAD_BYTES,
            )
        })
    }

    fn to_annexb_arc(&self) -> Arc<[u8]> {
        let mut scratch = keeppeek_media_core::buffer_pool::take(self.avcc.len());
        nal::avcc_to_annexb_into(&self.avcc, &mut scratch);
        Arc::<[u8]>::from(scratch.as_slice())
    }

    #[cfg(any(test, feature = "test-support"))]
    fn init_annexb(&self) -> &Arc<[u8]> {
        self.annexb.get_or_init(|| self.to_annexb_arc())
    }

    #[cfg(any(test, feature = "test-support"))]
    fn annexb(&self) -> &[u8] {
        self.init_annexb().as_ref()
    }

    fn h264_profile_level_id(&self) -> Option<u32> {
        *self.h264_profile_level_id.get_or_init(|| {
            let (sps, _) = nal::extract_h264_sps_pps_slices(&self.avcc);
            let sps = sps?;
            let [_, profile_idc, profile_iop, level_idc, ..] = sps else {
                return None;
            };
            Some(u32::from_be_bytes([
                0,
                *profile_idc,
                *profile_iop,
                *level_idc,
            ]))
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum H264Profile {
    ConstrainedBaseline,
    Baseline,
    Main,
    Extended,
    High,
    ConstrainedHigh,
    High10,
    High422,
    High444Predictive,
    High10Intra,
    High422Intra,
    High444Intra,
    Cavlc444Intra,
}

const fn h264_profile(profile_level_id: u32) -> Option<H264Profile> {
    let [_, profile_idc, profile_iop, _] = profile_level_id.to_be_bytes();
    match (profile_idc, profile_iop) {
        (0x42, profile_iop) if profile_iop & 0x4f == 0x40 => Some(H264Profile::ConstrainedBaseline),
        (0x4d, profile_iop) if profile_iop & 0x8f == 0x80 => Some(H264Profile::ConstrainedBaseline),
        (0x58, profile_iop) if profile_iop & 0xcf == 0xc0 => Some(H264Profile::ConstrainedBaseline),
        (0x42, profile_iop) if profile_iop & 0x4f == 0 => Some(H264Profile::Baseline),
        (0x58, profile_iop) if profile_iop & 0xcf == 0x80 => Some(H264Profile::Baseline),
        (0x4d, profile_iop) if profile_iop & 0xaf == 0 => Some(H264Profile::Main),
        (0x58, profile_iop) if profile_iop & 0xcf == 0 => Some(H264Profile::Extended),
        (0x64, 0) => Some(H264Profile::High),
        (0x64, 0x0c) => Some(H264Profile::ConstrainedHigh),
        (0x6e, 0) => Some(H264Profile::High10),
        (0x7a, 0) => Some(H264Profile::High422),
        (0xf4, 0) => Some(H264Profile::High444Predictive),
        (0x6e, 0x10) => Some(H264Profile::High10Intra),
        (0x7a, 0x10) => Some(H264Profile::High422Intra),
        (0xf4, 0x10) => Some(H264Profile::High444Intra),
        (0x2c, 0x10) => Some(H264Profile::Cavlc444Intra),
        _ => None,
    }
}

fn h264_profiles_match(source: u32, payload: u32) -> bool {
    h264_profile(source).is_some_and(|source_profile| h264_profile(payload) == Some(source_profile))
}

const fn h264_payload_accepts_source_profile(source: u32, payload: u32) -> bool {
    matches!(
        (h264_profile(source), h264_profile(payload)),
        (
            Some(
                H264Profile::ConstrainedBaseline
                    | H264Profile::Baseline
                    | H264Profile::Main
                    | H264Profile::High
                    | H264Profile::ConstrainedHigh
            ),
            Some(H264Profile::High444Predictive)
        )
    )
}

#[derive(Debug)]
enum SessionCommand {
    Frame {
        sequence: u64,
        source: Source,
        frame: MediaFrame,
    },
}

enum ApiSessionCommand {
    Data {
        message: Box<OutboundDataMessage>,
        lifetime: ApiDataLifetime,
    },
    Complete {
        group: String,
        completion: ApiDataCompletion,
    },
    Notification(Box<keeppeek_proto::Notification>),
    Capabilities {
        notification: Box<keeppeek_proto::Notification>,
        control: Weak<ApiSessionControl>,
    },
    Event {
        delivery: Box<OutboundEventDelivery>,
        reservation: PendingEventReservation,
        control: Weak<ApiSessionControl>,
    },
    RemoteCandidate(Candidate),
    RemoteCandidatesEnd,
}

struct PendingEventReservation {
    bytes: usize,
    pending_bytes: Arc<AtomicUsize>,
    pending_count: Arc<AtomicUsize>,
}

impl Drop for PendingEventReservation {
    fn drop(&mut self) {
        self.pending_bytes
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_sub(self.bytes)
            })
            .expect("pending event byte reservation must balance exactly");
        self.pending_count
            .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_sub(1)
            })
            .expect("pending event count reservation must balance exactly");
    }
}

struct ApiDataCompletion(Option<PostSendAction>);

impl ApiDataCompletion {
    const fn new(action: PostSendAction) -> Self {
        Self(Some(action))
    }

    fn finish(mut self) {
        if let Some(action) = self.0.take() {
            action();
        }
    }
}

impl Drop for ApiDataCompletion {
    fn drop(&mut self) {
        if let Some(action) = self.0.take() {
            action();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameOrigin {
    Cached,
    Live,
}

#[derive(Debug)]
struct KeyframeGate {
    waiting: bool,
    cached_preview_written: bool,
}

impl KeyframeGate {
    const fn new() -> Self {
        Self {
            waiting: true,
            cached_preview_written: false,
        }
    }

    const fn allows(&self, origin: FrameOrigin, is_keyframe: bool) -> bool {
        match origin {
            FrameOrigin::Cached => self.waiting && !self.cached_preview_written,
            FrameOrigin::Live => !self.waiting || is_keyframe,
        }
    }

    const fn mark_written(&mut self, origin: FrameOrigin) {
        match origin {
            FrameOrigin::Cached => self.cached_preview_written = true,
            FrameOrigin::Live => self.waiting = false,
        }
    }

    const fn reset(&mut self) {
        self.waiting = true;
        self.cached_preview_written = false;
    }

    const fn wait_for_live_keyframe(&mut self) {
        self.waiting = true;
        self.cached_preview_written = true;
    }

    const fn has_live_gop(&self) -> bool {
        !self.waiting
    }

    fn observe_sequence(&mut self, last_sequence: &mut Option<u64>, sequence: u64) -> bool {
        let contiguous = last_sequence.is_none_or(|last| sequence == last.wrapping_add(1));
        *last_sequence = Some(sequence);
        if !contiguous {
            self.wait_for_live_keyframe();
        }
        contiguous
    }
}

#[derive(Default)]
struct SessionQueueStats {
    high_water: AtomicUsize,
    written_frames: AtomicU64,
    full_drops: AtomicU64,
    discarded_frames: AtomicU64,
    recovery_drops: AtomicU64,
}

#[derive(Clone)]
struct SessionSender {
    id: SessionId,
    track_id: Option<TrackId>,
    tx: Sender<SessionCommand>,
    queue_stats: Arc<SessionQueueStats>,
    queue_high_water: Arc<AtomicUsize>,
    latest_keyframe: Arc<Mutex<Option<MediaFrame>>>,
    control: Option<Arc<SessionControl>>,
    poller: Arc<Poller>,
    shutdown: Arc<AtomicBool>,
}

impl SessionSender {
    fn is_same_subscriber(&self, other: &Self) -> bool {
        self.id == other.id && self.track_id == other.track_id
    }
}

struct SessionControl {
    requested_quality: AtomicU8,
    active_stream: AtomicU8,
    estimated_bitrate_bps: AtomicU64,
    has_estimated_bitrate: AtomicBool,
}

impl SessionControl {
    const fn new(quality: StreamQuality, active_stream: StreamKind) -> Self {
        Self {
            requested_quality: AtomicU8::new(quality.as_u8()),
            active_stream: AtomicU8::new(stream_as_u8(active_stream)),
            estimated_bitrate_bps: AtomicU64::new(0),
            has_estimated_bitrate: AtomicBool::new(false),
        }
    }
}

const MAX_CONCURRENT_TIMELAPSE_FETCHES: usize = 4;
const MAX_CONCURRENT_SNAPSHOTS: usize = 16;
const MAX_BACKGROUND_CONTROL_DISPATCHES: usize =
    3 + MAX_CONCURRENT_TIMELAPSE_FETCHES + MAX_CONCURRENT_SNAPSHOTS;

const _: () = {
    assert!(
        MAX_BACKGROUND_CONTROL_DISPATCHES
            == 3 + MAX_CONCURRENT_TIMELAPSE_FETCHES + MAX_CONCURRENT_SNAPSHOTS
    );
};

#[derive(Default)]
struct ApiSessionTelemetry {
    timelapse_fetch_slots: [Arc<AtomicBool>; MAX_CONCURRENT_TIMELAPSE_FETCHES],
    snapshot_slots: [Arc<AtomicBool>; MAX_CONCURRENT_SNAPSHOTS],
    camera_control_in_flight: Arc<AtomicBool>,
    transport_estimate_bps: AtomicU64,
    has_transport_estimate: AtomicBool,
}

struct HealthSourcesSummary {
    sources: Vec<WebRtcSourceHealth>,
    session_ids: HashSet<SessionId>,
    adaptive_session_ids: HashSet<SessionId>,
    active_main: usize,
    active_sub: usize,
    requested_auto: usize,
    requested_high: usize,
    requested_low: usize,
    source_bitrate_bps: u64,
    session_queues: Vec<WebRtcSessionQueueHealth>,
}

#[derive(Default)]
struct SessionCompletion {
    finished: Mutex<bool>,
    wake: Condvar,
}

impl SessionCompletion {
    fn finish(&self) {
        *self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.wake.notify_all();
    }

    fn wait_for_finish(&self) -> bool {
        let finished = self
            .finished
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *finished {
            return true;
        }
        let (finished, _) = self
            .wake
            .wait_timeout(finished, SESSION_CLOSE_WAIT)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *finished
    }
}

struct ApiSessionControl {
    session_id: SessionId,
    inner: Arc<Inner>,
    recording_demand: Option<RecordingDemand>,
    poller: Arc<Poller>,
    shutdown: Arc<AtomicBool>,
    completion: SessionCompletion,
    control_handler: Arc<RwLock<Option<Weak<dyn ControlRequestHandler>>>>,
    data_tx: Sender<ApiSessionCommand>,
    pending_event_bytes: Arc<AtomicUsize>,
    pending_event_count: Arc<AtomicUsize>,
    camera_updates: camera_updates::CameraUpdates,
    media_camera_ips: Mutex<HashSet<IpAddr>>,
    background_operation_in_flight: Arc<AtomicBool>,
    share_inspection_in_flight: Arc<AtomicBool>,
    telemetry: ApiSessionTelemetry,
}

struct ApiControlRuntime {
    selection: background::Selection,
    dispatch_tx: Sender<BackgroundControlDispatch>,
    dispatch_rx: Receiver<BackgroundControlDispatch>,
    control_output_ready: bool,
    outbound: VecDeque<QueuedControlOutput>,
    outbound_bytes: usize,
    outbound_messages: usize,
    after_send: Vec<PostSendAction>,
}

struct BackgroundControlDispatch {
    dispatch: ControlDispatch,
    data_group: Option<String>,
    operation_in_flight: Arc<AtomicBool>,
}

enum QueuedControlOutput {
    Payload(keeppeek_media_core::buffer_pool::PooledVec),
    Data {
        messages: Vec<OutboundDataMessage>,
        byte_len: usize,
    },
    Action(PostSendAction),
}

impl ApiControlRuntime {
    fn enqueue(&mut self, dispatch: EnvelopeDispatch) -> anyhow::Result<()> {
        let EnvelopeDispatch {
            envelope,
            after_send,
            data_messages,
            notifications,
        } = dispatch;
        let response_payload = keeppeek_media_core::buffer_pool::encode_prost(&envelope);
        let notification_payloads = notifications
            .into_iter()
            .map(|notification| {
                keeppeek_media_core::buffer_pool::encode_prost(&ControlEnvelope {
                    message: Some(control_envelope::Message::Notification(notification)),
                })
            })
            .collect::<Vec<_>>();
        let data_bytes = data_messages.iter().try_fold(0usize, |total, message| {
            total
                .checked_add(message.message.encoded_len())
                .ok_or_else(|| anyhow::anyhow!("API control queue byte count overflowed"))
        })?;
        let added_bytes = notification_payloads
            .iter()
            .try_fold(response_payload.len(), |total, payload| {
                total
                    .checked_add(payload.len())
                    .ok_or_else(|| anyhow::anyhow!("API control queue byte count overflowed"))
            })?
            .checked_add(data_bytes)
            .ok_or_else(|| anyhow::anyhow!("API control queue byte count overflowed"))?;
        let added_messages = 1usize
            .checked_add(notification_payloads.len())
            .and_then(|total| total.checked_add(data_messages.len()))
            .ok_or_else(|| anyhow::anyhow!("API control queue message count overflowed"))?;
        let total_bytes = self
            .outbound_bytes
            .checked_add(added_bytes)
            .ok_or_else(|| anyhow::anyhow!("API control queue byte count overflowed"))?;
        let total_messages = self
            .outbound_messages
            .checked_add(added_messages)
            .ok_or_else(|| anyhow::anyhow!("API control queue message count overflowed"))?;
        if total_bytes > API_OUTBOUND_MAX_BYTES || total_messages > API_OUTBOUND_MAX_MESSAGES {
            anyhow::bail!("API control queue limit exceeded");
        }

        self.outbound_bytes = total_bytes;
        self.outbound_messages = total_messages;
        self.outbound
            .push_back(QueuedControlOutput::Payload(response_payload));
        if !data_messages.is_empty() {
            self.outbound.push_back(QueuedControlOutput::Data {
                messages: data_messages,
                byte_len: data_bytes,
            });
        }
        self.outbound.extend(
            notification_payloads
                .into_iter()
                .map(QueuedControlOutput::Payload),
        );
        if let Some(action) = after_send {
            self.outbound.push_back(QueuedControlOutput::Action(action));
        }
        Ok(())
    }
}

struct ApiMediaTrack {
    source_session_id: String,
    runtime: TrackRuntime,
}

struct ApiAudioTrack {
    source_session_id: String,
    reported_timing: Option<keeppeek_proto::LiveAudioTiming>,
    runtime: AudioTrackRuntime,
    reserved_bitrate_bps: u64,
}

enum TrackDelivery {
    Rtp(Mid),
    ReliableData(Box<DataMediaBinding>),
}

struct DataMediaBinding {
    stream_binding_id: String,
    codec: keeppeek_proto::CodecDescriptor,
    format: keeppeek_proto::MediaDataFormat,
    configuration_revision: u64,
    next_frame_id: u64,
    source_clock: Option<SourceDataClock>,
    pending_configuration: Option<keeppeek_proto::MediaDataConfiguration>,
}

struct SourceDataClock {
    source_timestamp: Duration,
    system_time: SystemTime,
}

impl TrackDelivery {
    const fn mid(&self) -> Option<Mid> {
        match self {
            Self::Rtp(mid) => Some(*mid),
            Self::ReliableData(_) => None,
        }
    }

    const fn reset_source(&mut self) {
        if let Self::ReliableData(binding) = self {
            binding.source_clock = None;
        }
    }

    fn take_configuration_notification(&mut self) -> Option<keeppeek_proto::Notification> {
        let Self::ReliableData(binding) = self else {
            return None;
        };
        binding
            .pending_configuration
            .take()
            .map(|configuration| keeppeek_proto::Notification {
                event: Some(keeppeek_proto::notification::Event::MediaDataConfiguration(
                    configuration,
                )),
            })
    }

    fn result(&self) -> keeppeek_proto::subscription_result::Delivery {
        match self {
            Self::Rtp(mid) => {
                keeppeek_proto::subscription_result::Delivery::Rtp(keeppeek_proto::RtpDelivery {
                    mid: mid.to_string(),
                })
            }
            Self::ReliableData(binding) => {
                keeppeek_proto::subscription_result::Delivery::MediaData(
                    keeppeek_proto::MediaDataDelivery {
                        stream_binding_id: binding.stream_binding_id.clone(),
                        channel: keeppeek_proto::DataChannelKind::ReliableData as i32,
                        codec: Some(binding.codec.clone()),
                        format: Some(binding.format.clone()),
                        configuration_revision: binding.configuration_revision,
                    },
                )
            }
        }
    }
}

#[derive(Default)]
struct ApiMediaRuntime {
    permits: TransportPermits,
    bandwidth: bandwidth::SessionBandwidth,
    available_video_mids: Vec<Mid>,
    available_audio_mids: Vec<Mid>,
    video_clocks_by_mid: HashMap<Mid, MediaClock>,
    audio_clocks_by_mid: HashMap<Mid, live_timing::AudioClock>,
    tracks: Vec<ApiMediaTrack>,
    audio_tracks: Vec<ApiAudioTrack>,
    outbound: VecDeque<QueuedApiData>,
    outbound_bytes: usize,
    control_notifications: VecDeque<GuardedMedia<keeppeek_proto::Notification>>,
    control_notification_bytes: usize,
    interactive_ice: Option<interactive_ice::InteractiveIceRuntime>,
    pending_remote_candidates: Vec<Candidate>,
}

enum QueuedApiData {
    Message(QueuedDataMessage),
    Complete {
        group: String,
        completion: ApiDataCompletion,
    },
}

impl QueuedApiData {
    fn group(&self) -> &str {
        match self {
            Self::Message(message) => &message.group,
            Self::Complete { group, .. } => group,
        }
    }

    fn byte_len(&self) -> usize {
        match self {
            Self::Message(message) => message.payload.value.len(),
            Self::Complete { .. } => 0,
        }
    }
}

/// Carries the original privacy epoch across a bounded media queue.
#[derive(Clone)]
struct GuardedMedia<T> {
    timing: Option<live_timing::DeliveryPermit>,
    value: T,
    permit: Option<MediaPermit>,
}

impl<T> GuardedMedia<T> {
    fn deliver<R>(&self, write: impl FnOnce(&T) -> R) -> Option<R> {
        let deliver = || {
            self.timing
                .as_ref()
                .is_none_or(|permit| permit.current(Instant::now()))
                .then(|| write(&self.value))
        };
        match &self.permit {
            Some(permit) => permit.deliver(deliver).flatten(),
            None => deliver(),
        }
    }
}

struct ApiDataLifetime {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl ApiDataLifetime {
    fn current(&self, now: Instant) -> bool {
        !self.cancelled.load(Ordering::Acquire) && self.deadline.is_none_or(|end| now < end)
    }
}

struct QueuedDataMessage {
    target: DataChannelTarget,
    group: String,
    lifetime: Option<ApiDataLifetime>,
    payload: GuardedMedia<keeppeek_media_core::buffer_pool::PooledVec>,
}

const CONTROL_ENVELOPE_NOTIFICATION_TAG: u32 = 3;

pub fn control_notification_encoded_len(notification: &keeppeek_proto::Notification) -> usize {
    prost::encoding::message::encoded_len(CONTROL_ENVELOPE_NOTIFICATION_TAG, notification)
}

impl ApiMediaRuntime {
    fn has_subscription(&self, subscription_id: &str) -> bool {
        self.tracks
            .iter()
            .any(|track| track.runtime.track_id.0 == subscription_id)
            || self
                .audio_tracks
                .iter()
                .any(|track| track.runtime.track_id.0 == subscription_id)
    }

    fn enqueue(&mut self, messages: Vec<OutboundDataMessage>) -> anyhow::Result<()> {
        self.enqueue_with_permit(messages, None, None)
    }

    fn enqueue_with_permit(
        &mut self,
        messages: Vec<OutboundDataMessage>,
        permit: Option<&MediaPermit>,
        timing: Option<&live_timing::DeliveryPermit>,
    ) -> anyhow::Result<()> {
        let mut queued = Vec::with_capacity(messages.len());
        let mut added_bytes = 0usize;
        for message in messages {
            let payload = keeppeek_media_core::buffer_pool::encode_prost(&message.message);
            added_bytes = added_bytes
                .checked_add(payload.len())
                .ok_or_else(|| anyhow::anyhow!("API data queue byte count overflowed"))?;
            queued.push(QueuedApiData::Message(QueuedDataMessage {
                target: message.target,
                group: message.group,
                lifetime: None,
                payload: GuardedMedia {
                    value: payload,
                    permit: message.permit.or_else(|| permit.cloned()),
                    timing: timing.cloned(),
                },
            }));
        }
        let total_bytes = self
            .outbound_bytes
            .checked_add(added_bytes)
            .ok_or_else(|| anyhow::anyhow!("API data queue byte count overflowed"))?;
        let total_messages = self
            .outbound
            .len()
            .checked_add(queued.len())
            .ok_or_else(|| anyhow::anyhow!("API data queue message count overflowed"))?;
        if total_bytes > API_OUTBOUND_MAX_BYTES || total_messages > API_OUTBOUND_MAX_MESSAGES {
            anyhow::bail!("API data queue limit exceeded");
        }
        self.outbound_bytes = total_bytes;
        self.outbound.extend(queued);
        Ok(())
    }

    fn enqueue_background(&mut self, message: OutboundDataMessage, lifetime: ApiDataLifetime) {
        let payload = keeppeek_media_core::buffer_pool::encode_prost(&message.message);
        self.outbound_bytes = self.outbound_bytes.saturating_add(payload.len());
        self.outbound
            .push_back(QueuedApiData::Message(QueuedDataMessage {
                target: message.target,
                group: message.group,
                lifetime: Some(lifetime),
                payload: GuardedMedia {
                    value: payload,
                    permit: message.permit,
                    timing: None,
                },
            }));
    }

    fn can_drain_background(&self) -> bool {
        self.outbound_bytes < API_BACKGROUND_OUTBOUND_MAX_BYTES
            && self.outbound.len() < API_BACKGROUND_OUTBOUND_MAX_MESSAGES
            && self.control_notification_bytes < API_CONTROL_NOTIFICATION_MAX_BYTES
            && self.control_notifications.len() < API_CONTROL_NOTIFICATION_MAX_MESSAGES
    }

    fn cancel_group(&mut self, group: &str) {
        let mut removed_bytes = 0usize;
        self.outbound.retain(|message| {
            if message.group() == group {
                removed_bytes = removed_bytes.saturating_add(message.byte_len());
                false
            } else {
                true
            }
        });
        self.outbound_bytes = self.outbound_bytes.saturating_sub(removed_bytes);
    }

    fn cancel_control_group(&mut self, group: &str) {
        // Replacing a whole cursor invalidates the step and playback transfers.
        // Replacing a step must leave the player's queued MP4 fragments intact.
        if let Some(cursor) = group.strip_prefix("stored:") {
            self.cancel_group(&frame_step_group(cursor));
        }
        self.cancel_group(group);
    }

    fn cancel_event_subscription(&mut self, subscription_id: &str) {
        let group_prefix = format!("event:{subscription_id}:");
        let mut removed_bytes = 0usize;
        self.outbound.retain(|message| {
            if message.group().starts_with(&group_prefix) {
                removed_bytes = removed_bytes.saturating_add(message.byte_len());
                false
            } else {
                true
            }
        });
        self.outbound_bytes = self.outbound_bytes.saturating_sub(removed_bytes);
        let mut removed_notification_bytes = 0usize;
        self.control_notifications.retain(|guarded| {
            let notification = &guarded.value;
            let remove = matches!(
                notification.event.as_ref(),
                Some(keeppeek_proto::notification::Event::LiveEvent(event))
                    if event.subscription_id.as_deref() == Some(subscription_id)
            );
            if remove {
                removed_notification_bytes = removed_notification_bytes
                    .saturating_add(control_notification_encoded_len(notification));
            }
            !remove
        });
        self.control_notification_bytes = self
            .control_notification_bytes
            .saturating_sub(removed_notification_bytes);
    }

    fn enqueue_event(&mut self, delivery: OutboundEventDelivery) -> anyhow::Result<()> {
        let OutboundEventDelivery {
            permit,
            event,
            attachment_target,
            attachment_bytes,
            additional_attachments,
            guard: _,
        } = delivery;
        let subscription_id = event
            .subscription_id
            .clone()
            .ok_or_else(|| anyhow::anyhow!("live event delivery has no subscription ID"))?;
        let group = format!(
            "event:{subscription_id}:{}:{}",
            event.event_id, event.revision
        );
        let mut attachments = additional_attachments;
        if let Some(bytes) = attachment_bytes {
            let id = event
                .canonical_attachment_id
                .clone()
                .ok_or_else(|| anyhow::anyhow!("live event canonical attachment is missing"))?;
            attachments.insert(0, (id, bytes));
        }
        let data_messages = Self::event_attachments(
            &event,
            attachment_target,
            attachments,
            &group,
            &subscription_id,
        )?;
        let notification = keeppeek_proto::Notification {
            event: Some(keeppeek_proto::notification::Event::LiveEvent(event)),
        };
        let notification_bytes = self.validate_control_notification(&notification)?;
        self.enqueue_with_permit(data_messages, permit.as_ref(), None)?;
        self.control_notification_bytes = self
            .control_notification_bytes
            .checked_add(notification_bytes)
            .expect("validated control notification byte sum must fit");
        self.control_notifications.push_back(GuardedMedia {
            value: notification,
            timing: None,
            permit,
        });
        Ok(())
    }

    fn event_attachments(
        event: &keeppeek_proto::Event,
        target: Option<DataChannelTarget>,
        attachments: Vec<(String, Arc<[u8]>)>,
        group: &str,
        subscription: &str,
    ) -> anyhow::Result<Vec<OutboundDataMessage>> {
        anyhow::ensure!(
            attachments.len() <= 32 && (target.is_some() == !attachments.is_empty()),
            "live event attachment route and bytes are inconsistent"
        );
        let mut remaining = API_EVENT_ATTACHMENT_MAX_BYTES;
        let mut ids = std::collections::BTreeSet::new();
        let mut messages = Vec::new();
        for (id, bytes) in attachments {
            anyhow::ensure!(
                !bytes.is_empty() && bytes.len() <= remaining && ids.insert(id.clone()),
                "live event attachments exceed bounds or repeat an ID"
            );
            remaining -= bytes.len();
            let mut descriptors = event
                .attachments
                .iter()
                .filter(|descriptor| descriptor.attachment_id == id);
            let descriptor = descriptors
                .next()
                .ok_or_else(|| anyhow::anyhow!("live event attachment descriptor is missing"))?;
            anyhow::ensure!(
                descriptors.next().is_none() && descriptor.byte_len == Some(bytes.len() as u64),
                "live event image bytes do not match their descriptor"
            );
            messages.extend(Self::event_image_chunks(
                event,
                descriptor,
                &bytes,
                target.expect("image route was validated"),
                group,
                subscription,
            )?);
        }
        Ok(messages)
    }

    fn event_image_chunks(
        event: &keeppeek_proto::Event,
        descriptor: &keeppeek_proto::EventAttachmentDescriptor,
        bytes: &[u8],
        target: DataChannelTarget,
        group: &str,
        subscription: &str,
    ) -> anyhow::Result<Vec<OutboundDataMessage>> {
        let chunk_count = u32::try_from(bytes.len().div_ceil(API_EVENT_ATTACHMENT_CHUNK_BYTES))?;
        Ok(bytes.chunks(API_EVENT_ATTACHMENT_CHUNK_BYTES).enumerate().map(|(chunk_index, payload)| OutboundDataMessage {
            permit: None,
            target,
            group: group.to_owned(),
            message: keeppeek_proto::Message {
                message: Some(keeppeek_proto::message::Message::Event(keeppeek_proto::EventMessage {
                    message: Some(keeppeek_proto::event_message::Message::Attachment(keeppeek_proto::EventAttachmentChunk {
                        context: Some(keeppeek_proto::event_attachment_chunk::Context::SubscriptionId(subscription.to_owned())),
                        event_id: event.event_id.clone(), revision: event.revision,
                        attachment_id: descriptor.attachment_id.clone(), attachment_type: descriptor.attachment_type.clone(), content_type: descriptor.content_type.clone(), ordinal: descriptor.ordinal, timestamp: descriptor.timestamp,
                        sequence: 1, chunk_index: u32::try_from(chunk_index).expect("bounded image chunk count fits u32"), chunk_count, payload: payload.to_vec(),
                    })),
                })),
            },
        }).collect())
    }

    fn validate_control_notification(
        &self,
        notification: &keeppeek_proto::Notification,
    ) -> anyhow::Result<usize> {
        let notification_bytes = control_notification_encoded_len(notification);
        let total_bytes = self
            .control_notification_bytes
            .checked_add(notification_bytes)
            .ok_or_else(|| anyhow::anyhow!("API notification queue byte count overflowed"))?;
        let total_messages = self
            .control_notifications
            .len()
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("API notification queue count overflowed"))?;
        if total_bytes > API_CONTROL_NOTIFICATION_MAX_BYTES
            || total_messages > API_CONTROL_NOTIFICATION_MAX_MESSAGES
        {
            anyhow::bail!("API notification queue limit exceeded");
        }
        Ok(notification_bytes)
    }

    fn enqueue_control_notification(
        &mut self,
        notification: keeppeek_proto::Notification,
    ) -> anyhow::Result<()> {
        let notification_bytes = self.validate_control_notification(&notification)?;
        self.control_notification_bytes = self
            .control_notification_bytes
            .checked_add(notification_bytes)
            .expect("validated control notification byte sum must fit");
        self.control_notifications.push_back(GuardedMedia {
            value: notification,
            timing: None,
            permit: None,
        });
        Ok(())
    }

    fn flush_outbound(
        &mut self,
        rtc: &mut Rtc,
        channels: SessionChannels,
        now: Instant,
    ) -> anyhow::Result<()> {
        self.flush_data_queue(
            || now,
            |target, payload| {
                let channel_id = match target {
                    DataChannelTarget::Reliable => channels.reliable_data,
                    DataChannelTarget::Unreliable => channels.unreliable_data,
                    DataChannelTarget::StoredMedia => channels.stored_media,
                    DataChannelTarget::StoredMediaScrub => channels.stored_media_scrub,
                };
                let Some(mut channel) = rtc.channel(channel_id) else {
                    anyhow::bail!("WebRTC data channel disappeared before queued delivery");
                };
                if target.is_stored_media_paced()
                    && channel.buffered_amount() >= STORED_MEDIA_SCTP_BUFFER_CAP_BYTES
                {
                    return Ok(false);
                }
                Ok(channel.write(true, payload)?)
            },
        )
    }

    fn flush_data_queue(
        &mut self,
        now: impl Fn() -> Instant,
        mut write: impl FnMut(DataChannelTarget, &[u8]) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        let mut blocked_targets: u8 = 0;
        let queued_count = self.outbound.len();
        let mut deferred_count = 0usize;
        for _ in 0..queued_count {
            let Some(queued) = self.outbound.pop_front() else {
                break;
            };
            let message = match queued {
                QueuedApiData::Complete { group, completion } => {
                    let deferred_start = self.outbound.len().saturating_sub(deferred_count);
                    let group_deferred = self
                        .outbound
                        .iter()
                        .skip(deferred_start)
                        .any(|item| item.group() == group);
                    if group_deferred {
                        self.outbound
                            .push_back(QueuedApiData::Complete { group, completion });
                        deferred_count += 1;
                    } else {
                        completion.finish();
                    }
                    continue;
                }
                QueuedApiData::Message(message) => message,
            };
            if message
                .lifetime
                .as_ref()
                .is_some_and(|lifetime| !lifetime.current(now()))
            {
                self.outbound_bytes = self
                    .outbound_bytes
                    .saturating_sub(message.payload.value.len());
                continue;
            }
            if blocked_targets & message.target.bit() != 0 {
                self.outbound.push_back(QueuedApiData::Message(message));
                deferred_count += 1;
                continue;
            }
            let wrote = message
                .payload
                .deliver(|payload| write(message.target, payload))
                .transpose()?;
            if wrote == Some(true) {
                self.permits.remember(message.payload.permit.as_ref())?;
            }
            if wrote == Some(false) {
                blocked_targets |= message.target.bit();
                self.outbound.push_back(QueuedApiData::Message(message));
                deferred_count += 1;
                continue;
            }
            self.outbound_bytes = self
                .outbound_bytes
                .saturating_sub(message.payload.value.len());
        }
        Ok(())
    }

    fn handle_keyframe_request(&mut self, request: KeyframeRequest) {
        if let Some(track) = self
            .tracks
            .iter_mut()
            .find(|track| track.runtime.delivery.mid() == Some(request.mid))
        {
            track.runtime.keyframe_gate.wait_for_live_keyframe();
            tracing::debug!(
                mid = %request.mid,
                track_id = %track.runtime.track_id.0,
                kind = ?request.kind,
                "browser requested video keyframe; re-gating track on next IDR"
            );
        }
    }

    fn enqueue_stream_state(&mut self, track_id: &TrackId, stream: StreamKind) {
        self.enqueue_live_state(track_id, stream);
    }

    fn flush_control_notifications(
        &mut self,
        mut write: impl FnMut(&[u8]) -> anyhow::Result<bool>,
    ) -> anyhow::Result<()> {
        if self.control_notifications.is_empty() {
            return Ok(());
        }
        let mut payload = keeppeek_media_core::buffer_pool::take(256);
        while let Some(notification) = self.control_notifications.pop_front() {
            payload.clear();
            let encoded_len = prost::encoding::message::encoded_len(
                CONTROL_ENVELOPE_NOTIFICATION_TAG,
                &notification.value,
            );
            payload.reserve(encoded_len);
            prost::encoding::message::encode(
                CONTROL_ENVELOPE_NOTIFICATION_TAG,
                &notification.value,
                &mut payload,
            );
            let wrote = notification.deliver(|_| write(&payload)).transpose()?;
            if wrote == Some(true) {
                self.permits.remember(notification.permit.as_ref())?;
            }
            if wrote == Some(false) {
                self.control_notifications.push_front(notification);
                break;
            }
            self.control_notification_bytes = self
                .control_notification_bytes
                .saturating_sub(payload.len());
        }
        Ok(())
    }

    fn unsubscribe(&mut self, session: &ApiSessionControl, subscription_ids: &[String]) {
        self.bandwidth.dirty = true;
        for subscription_id in subscription_ids {
            if let Some(index) = self
                .tracks
                .iter()
                .position(|track| track.runtime.track_id.0 == *subscription_id)
            {
                let track = self.tracks.swap_remove(index);
                self.discard_queued_stream_states(&track.runtime.track_id);
                match track.runtime.delivery {
                    TrackDelivery::Rtp(mid) => {
                        self.video_clocks_by_mid
                            .insert(mid, track.runtime.media_clock);
                        self.available_video_mids.push(mid);
                    }
                    TrackDelivery::ReliableData(binding) => {
                        self.cancel_group(&binding.stream_binding_id);
                    }
                }
            } else if let Some(index) = self
                .audio_tracks
                .iter()
                .position(|track| track.runtime.track_id.0 == *subscription_id)
            {
                let track = self.audio_tracks.swap_remove(index);
                Publisher {
                    inner: session.inner.clone(),
                }
                .unsubscribe_audio(session.session_id, &track.runtime.track_id);
                self.discard_queued_stream_states(&track.runtime.track_id);
                match track.runtime.delivery {
                    TrackDelivery::Rtp(mid) => {
                        self.audio_clocks_by_mid.insert(mid, track.runtime.clock);
                        self.available_audio_mids.push(mid);
                    }
                    TrackDelivery::ReliableData(binding) => {
                        self.cancel_group(&binding.stream_binding_id);
                    }
                }
            }
        }
        let camera_ips = self
            .tracks
            .iter()
            .map(|track| track.runtime.subscription.active_source.camera_ip)
            .chain(
                self.audio_tracks
                    .iter()
                    .map(|track| track.runtime.source.camera_ip),
            )
            .collect();
        *session
            .media_camera_ips
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = camera_ips;
    }
}

fn subscription_result(
    subscription_id: String,
    delivery: &TrackDelivery,
    selected_variant_id: String,
) -> keeppeek_proto::SubscriptionResult {
    keeppeek_proto::SubscriptionResult {
        subscription_id,
        delivery: Some(delivery.result()),
        selected_variant_id,
        selected_lineage: Vec::new(),
        live_quality: None,
        live_audio: None,
    }
}

impl ApiSessionControl {
    fn handle_data_message(
        &self,
        binary: bool,
        payload: &[u8],
        handler: Option<&dyn ControlRequestHandler>,
        channel: keeppeek_proto::DataChannelKind,
    ) -> Result<(), ControlHandlerError> {
        let result = api_data_message(binary, payload, handler, self.session_id, channel);
        if result.as_ref().is_err_and(|error| error.close_session) {
            // Data messages have no response to flush before closing the transport.
            self.close();
        }
        result
    }

    fn close_after_send(&self) -> PostSendAction {
        let inner = self.inner.clone();
        let session_id = self.session_id;
        Box::new(move || {
            if let Some(control) = inner.sessions.remove_api(session_id) {
                control.close();
            }
        })
    }

    fn close(&self) {
        self.shutdown.store(true, Ordering::Release);
        if let Err(error) = self.poller.notify() {
            tracing::debug!(%error, "unable to wake API WebRTC session for shutdown");
        }
    }

    pub(crate) fn add_remote_candidate(&self, candidate: Candidate) -> bool {
        if self.shutdown.load(Ordering::Acquire) {
            return false;
        }
        let ok = self
            .data_tx
            .try_send(ApiSessionCommand::RemoteCandidate(candidate))
            .is_ok();
        if ok {
            let _ = self.poller.notify();
        }
        ok
    }

    pub(crate) fn end_remote_candidates(&self) -> bool {
        if self.shutdown.load(Ordering::Acquire) {
            return false;
        }
        let ok = self
            .data_tx
            .try_send(ApiSessionCommand::RemoteCandidatesEnd)
            .is_ok();
        if ok {
            let _ = self.poller.notify();
        }
        ok
    }

    fn finish(&self) {
        self.completion.finish();
    }

    fn record_transport_estimate(&self, bitrate_bps: u64) {
        self.telemetry
            .transport_estimate_bps
            .store(bitrate_bps, Ordering::Release);
        self.telemetry
            .has_transport_estimate
            .store(true, Ordering::Release);
    }

    fn transport_estimate(&self) -> Option<u64> {
        self.telemetry
            .has_transport_estimate
            .load(Ordering::Acquire)
            .then(|| {
                self.telemetry
                    .transport_estimate_bps
                    .load(Ordering::Acquire)
            })
    }

    fn wait_for_finish(&self) -> bool {
        self.completion.wait_for_finish()
    }
}

const fn stream_as_u8(stream: StreamKind) -> u8 {
    match stream {
        StreamKind::Main => 0,
        StreamKind::Sub => 1,
    }
}

impl SessionSender {
    fn try_send_without_notify(
        &self,
        sequence: u64,
        source: Source,
        frame: MediaFrame,
    ) -> Result<(), TrySendError<SessionCommand>> {
        if frame.is_keyframe {
            *self
                .latest_keyframe
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(frame.clone());
        }
        let command = SessionCommand::Frame {
            sequence,
            source,
            frame,
        };
        let result = self.tx.try_send(command);
        match &result {
            Ok(()) => {
                let depth = self.tx.len();
                self.queue_stats
                    .high_water
                    .fetch_max(depth, Ordering::Relaxed);
                self.queue_high_water.fetch_max(depth, Ordering::Relaxed);
            }
            Err(TrySendError::Full(_)) => {
                let full_drops = self.queue_stats.full_drops.fetch_add(1, Ordering::Relaxed) + 1;
                if full_drops == 1 || full_drops.is_power_of_two() {
                    tracing::warn!(
                        session_id = %self.id,
                        queue_depth = self.tx.len(),
                        queue_capacity = self.tx.capacity(),
                        full_drops,
                        "WebRTC session frame queue full"
                    );
                }
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
        result
    }

    #[cfg(test)]
    fn try_send(
        &self,
        sequence: u64,
        source: Source,
        frame: MediaFrame,
    ) -> Result<(), TrySendError<SessionCommand>> {
        let result = self.try_send_without_notify(sequence, source, frame);
        if !matches!(result, Err(TrySendError::Disconnected(_)))
            && let Err(error) = self.poller.notify()
        {
            tracing::debug!(%error, "unable to wake WebRTC session");
        }
        result
    }
}

struct RawVideoSubscriber {
    id: u64,
    sender: Sender<LiveVideoFrame>,
}

struct RawAudioSubscriber {
    id: u64,
    source: Source,
    sender: Sender<WebRtcAudioFrame>,
}

/// Encoded video frame delivered to an internal raw-media subscriber.
#[derive(Debug, Clone)]
pub struct LiveVideoFrame {
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub timestamp: Option<Duration>,
    pub received_at: Instant,
    pub avcc: Bytes,
    pub epoch: u64,
    data: plurality::Arc<MediaFrameData>,
}

impl LiveVideoFrame {
    fn from_media_frame(frame: &MediaFrame, epoch: u64) -> Self {
        Self {
            codec: frame.codec,
            is_keyframe: frame.is_keyframe,
            timestamp: frame.timestamp,
            received_at: frame.received_at,
            avcc: frame.data.avcc.clone(),
            epoch,
            data: plurality::Arc::clone(&frame.data),
        }
    }

    /// Returns Annex-B NAL units lazily converted from AVCC and shared across subscribers.
    #[cfg(any(test, feature = "test-support"))]
    pub fn annexb(&self) -> &[u8] {
        self.data.annexb()
    }

    /// Returns the H.264 `profile-level-id` parsed from SPS when present.
    #[cfg(any(test, feature = "test-support"))]
    pub fn h264_profile_level_id(&self) -> Option<u32> {
        self.data.h264_profile_level_id()
    }

    /// Returns `true` when the captured privacy permit still allows local delivery.
    pub fn is_permitted(&self) -> bool {
        self.data
            .permit
            .as_ref()
            .is_none_or(|permit| permit.deliver(|| ()).is_some())
    }
}

/// Bounded encoded video subscription registered on a `Publisher` source.
pub struct VideoSubscription {
    id: u64,
    source: Source,
    epoch: u64,
    pub initial_keyframe: Option<LiveVideoFrame>,
    pub rx: Receiver<LiveVideoFrame>,
    inner: Arc<Inner>,
}

impl VideoSubscription {
    /// Returns and clears the cached keyframe captured when the subscription opened.
    pub const fn take_initial_keyframe(&mut self) -> Option<LiveVideoFrame> {
        self.initial_keyframe.take()
    }

    /// Returns the source attached to this subscription.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn source(&self) -> Source {
        self.source
    }

    /// Returns the camera reset epoch captured when the subscription opened.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns `true` while the camera epoch is unchanged and privacy permits delivery.
    pub fn is_current(&self) -> bool {
        let publisher = Publisher {
            inner: Arc::clone(&self.inner),
        };
        publisher.camera_epoch(self.source.camera_ip) == self.epoch
            && publisher.is_camera_privacy_allowed(self.source.camera_ip)
    }
}

impl Drop for VideoSubscription {
    fn drop(&mut self) {
        let mut sources = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = sources.get_mut(&self.source) {
            state
                .raw_subscribers
                .retain(|subscriber| subscriber.id != self.id);
        }
    }
}

/// Bounded encoded audio subscription registered on a `Publisher` source.
pub struct AudioSubscription {
    id: u64,
    source: Source,
    epoch: u64,
    pub rx: Receiver<WebRtcAudioFrame>,
    inner: Arc<Inner>,
}

impl AudioSubscription {
    /// Returns the source attached to this subscription.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn source(&self) -> Source {
        self.source
    }

    /// Returns the camera reset epoch captured when the subscription opened.
    #[cfg(any(test, feature = "test-support"))]
    pub const fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns `true` while the camera epoch is unchanged and privacy permits delivery.
    pub fn is_current(&self) -> bool {
        let publisher = Publisher {
            inner: Arc::clone(&self.inner),
        };
        publisher.camera_epoch(self.source.camera_ip) == self.epoch
            && publisher.is_camera_privacy_allowed(self.source.camera_ip)
    }
}

impl Drop for AudioSubscription {
    fn drop(&mut self) {
        self.inner
            .raw_audio_subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|subscriber| subscriber.id != self.id);
    }
}

struct SourceBitrateAtomic {
    /// `u64::MAX` means no estimate observed yet.
    estimate_bps: AtomicU64,
    max_frame_bytes: AtomicUsize,
}

impl Default for SourceBitrateAtomic {
    fn default() -> Self {
        Self {
            estimate_bps: AtomicU64::new(u64::MAX),
            max_frame_bytes: AtomicUsize::new(0),
        }
    }
}

impl SourceBitrateAtomic {
    fn estimate_bps(&self) -> Option<u64> {
        let raw = self.estimate_bps.load(Ordering::Relaxed);
        (raw != u64::MAX).then_some(raw)
    }

    fn set_estimate_bps(&self, estimate_bps: Option<u64>) {
        let raw = estimate_bps.map_or(u64::MAX, |bps| bps.min(u64::MAX - 1));
        self.estimate_bps.store(raw, Ordering::Relaxed);
    }

    fn max_frame_bytes(&self) -> usize {
        self.max_frame_bytes.load(Ordering::Relaxed)
    }

    fn set_max_frame_bytes(&self, bytes: usize) {
        self.max_frame_bytes.store(bytes, Ordering::Relaxed);
    }
}

const MAX_CACHED_GOP_FRAMES: usize = 180;
const MAX_CACHED_GOP_BYTES: usize = 1_536 * 1024;
const MAX_CACHED_GOP_AGE: Duration = Duration::from_secs(8);
const MAX_SPARE_GOP_CAPACITY: usize = MAX_CACHED_GOP_FRAMES * 2;

#[derive(Clone)]
struct CachedGopFrame {
    sequence: u64,
    frame: MediaFrame,
}

thread_local! {
    static SPARE_GOP_VEC: std::cell::RefCell<Vec<CachedGopFrame>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

fn take_spare_gop_vec() -> Vec<CachedGopFrame> {
    SPARE_GOP_VEC
        .try_with(|spare| std::mem::take(&mut *spare.borrow_mut()))
        .unwrap_or_default()
}

fn return_spare_gop_vec(spare: Vec<CachedGopFrame>) {
    assert!(spare.is_empty());
    if spare.capacity() == 0 || spare.capacity() > MAX_SPARE_GOP_CAPACITY {
        return;
    }
    let _ = SPARE_GOP_VEC.try_with(|slot| {
        let mut slot = slot.borrow_mut();
        if spare.capacity() > slot.capacity() {
            *slot = spare;
        }
    });
}

/// Holds evicted frames until the caller releases `Inner::sources`.
///
/// Clears `gop_frames` on drop and returns its empty buffer to the calling thread's
/// TLS slot so steady-state GOP resets avoid allocation.
#[derive(Default)]
struct DeferredFrameDrops {
    keyframe: Option<MediaFrame>,
    gop_frames: Vec<CachedGopFrame>,
    extra_frames: Vec<MediaFrame>,
    extra_gops: Vec<Vec<CachedGopFrame>>,
}

impl DeferredFrameDrops {
    fn defer_frame(&mut self, frame: MediaFrame) {
        if self.keyframe.is_none() {
            self.keyframe = Some(frame);
        } else {
            self.extra_frames.push(frame);
        }
    }

    fn defer_frame_opt(&mut self, frame: Option<MediaFrame>) {
        if let Some(frame) = frame {
            self.defer_frame(frame);
        }
    }

    fn defer_gop_frames(&mut self, frames: Vec<CachedGopFrame>) {
        if frames.is_empty() {
            return;
        }
        if self.gop_frames.is_empty() {
            self.gop_frames = frames;
        } else {
            self.extra_gops.push(frames);
        }
    }
}

impl Drop for DeferredFrameDrops {
    fn drop(&mut self) {
        self.keyframe = None;
        self.extra_frames.clear();
        self.extra_gops.clear();
        if self.gop_frames.capacity() > 0 {
            self.gop_frames.clear();
            let spare = std::mem::take(&mut self.gop_frames);
            return_spare_gop_vec(spare);
        }
    }
}

#[derive(Default)]
struct CachedGop {
    frames: Vec<CachedGopFrame>,
    total_bytes: usize,
    overflowed: bool,
}

impl CachedGop {
    fn take_frames_for_drop(&mut self, deferred: &mut DeferredFrameDrops) {
        if self.frames.is_empty() {
            return;
        }
        let evicted = std::mem::replace(&mut self.frames, take_spare_gop_vec());
        deferred.defer_gop_frames(evicted);
    }

    fn clear(&mut self, deferred: &mut DeferredFrameDrops) {
        self.take_frames_for_drop(deferred);
        self.total_bytes = 0;
        self.overflowed = false;
    }

    fn mark_overflowed(&mut self, deferred: &mut DeferredFrameDrops) {
        self.take_frames_for_drop(deferred);
        self.total_bytes = 0;
        self.overflowed = true;
    }

    const fn can_accept_delta(&self, frame_bytes: usize) -> bool {
        !self.overflowed
            && !self.frames.is_empty()
            && self.frames.len() < MAX_CACHED_GOP_FRAMES
            && self.total_bytes.saturating_add(frame_bytes) <= MAX_CACHED_GOP_BYTES
    }

    fn push(&mut self, sequence: u64, frame: MediaFrame, deferred: &mut DeferredFrameDrops) {
        let frame_bytes = frame.data.avcc.len();
        if frame.is_keyframe {
            self.clear(deferred);
            if frame_bytes <= MAX_CACHED_GOP_BYTES {
                self.total_bytes = frame_bytes;
                self.frames.push(CachedGopFrame { sequence, frame });
            } else {
                self.overflowed = true;
                deferred.defer_frame(frame);
            }
            return;
        }
        if self.overflowed {
            deferred.defer_frame(frame);
            return;
        }
        let Some(last) = self.frames.last() else {
            deferred.defer_frame(frame);
            return;
        };
        if sequence != last.sequence.wrapping_add(1)
            || self.frames.len() >= MAX_CACHED_GOP_FRAMES
            || self.total_bytes.saturating_add(frame_bytes) > MAX_CACHED_GOP_BYTES
        {
            self.mark_overflowed(deferred);
            deferred.defer_frame(frame);
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(frame_bytes);
        self.frames.push(CachedGopFrame { sequence, frame });
    }

    fn snapshot(&self, next_sequence: u64, now: Instant) -> Option<Vec<CachedGopFrame>> {
        let first = self.frames.first()?;
        let last = self.frames.last()?;
        if !first.frame.is_keyframe
            || last.sequence.wrapping_add(1) != next_sequence
            || now.saturating_duration_since(first.frame.received_at) > MAX_CACHED_GOP_AGE
        {
            return None;
        }
        Some(self.frames.clone())
    }
}

struct SourceState {
    subscribers: Vec<SessionSender>,
    raw_subscribers: Vec<RawVideoSubscriber>,
    keyframe: Option<MediaFrame>,
    current_gop: CachedGop,
    next_sequence: u64,
    bitrate: SourceBitrate,
}

#[derive(Clone)]
struct CameraPreviewKeyframe {
    frame: MediaFrame,
}

impl Default for SourceState {
    fn default() -> Self {
        Self {
            subscribers: Vec::new(),
            raw_subscribers: Vec::new(),
            keyframe: None,
            current_gop: CachedGop::default(),
            next_sequence: 0,
            bitrate: SourceBitrate::new(),
        }
    }
}

struct SourceBitrate {
    window_started: Instant,
    window_bytes: u64,
    shared: Arc<SourceBitrateAtomic>,
}

impl SourceBitrate {
    fn new() -> Self {
        Self {
            window_started: Instant::now(),
            window_bytes: 0,
            shared: Arc::new(SourceBitrateAtomic::default()),
        }
    }

    fn shared(&self) -> Arc<SourceBitrateAtomic> {
        Arc::clone(&self.shared)
    }

    fn reset(&mut self) {
        self.window_started = Instant::now();
        self.window_bytes = 0;
        self.shared.set_estimate_bps(None);
        self.shared.set_max_frame_bytes(0);
    }

    fn estimate_bps(&self) -> Option<u64> {
        self.shared.estimate_bps()
    }

    fn max_frame_bytes(&self) -> usize {
        self.shared.max_frame_bytes()
    }

    #[cfg(test)]
    fn set_estimate_bps(&self, estimate_bps: Option<u64>) {
        self.shared.set_estimate_bps(estimate_bps);
    }

    #[cfg(test)]
    fn set_max_frame_bytes(&self, bytes: usize) {
        self.shared.set_max_frame_bytes(bytes);
    }

    fn observe(&mut self, received_at: Instant, bytes: usize) {
        self.window_bytes = self.window_bytes.saturating_add(bytes as u64);
        if bytes > self.shared.max_frame_bytes() {
            self.shared.set_max_frame_bytes(bytes);
        }
        let elapsed = received_at.saturating_duration_since(self.window_started);
        if elapsed < SOURCE_BITRATE_WINDOW {
            return;
        }
        let sample_bps = (self.window_bytes as f64 * 8.0 / elapsed.as_secs_f64()) as u64;
        let next = self.shared.estimate_bps().map_or(sample_bps, |estimate| {
            estimate.saturating_mul(3).saturating_add(sample_bps) / 4
        });
        self.shared.set_estimate_bps(Some(next));
        self.window_started = received_at;
        self.window_bytes = 0;
    }
}

#[derive(Clone)]
pub struct TalkbackRoute(Arc<()>);

impl TalkbackRoute {
    pub fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test() -> Self {
        Self(Arc::new(()))
    }
}

struct TalkbackSink {
    route: TalkbackRoute,
    owner: SessionId,
    audio: AudioQueue,
}

// Pooled MediaFrameData slots never exceed FRAME_QUEUE_CAPACITY per subscriber plus one cached
// keyframe and up to MAX_CACHED_GOP_FRAMES per source.
struct FrameDataPool(Mutex<plurality::Pool<MediaFrameData>>);

impl Default for FrameDataPool {
    fn default() -> Self {
        Self(Mutex::new(
            plurality::Pool::builder().chunk_size(128).build(),
        ))
    }
}

impl FrameDataPool {
    fn alloc(&self, data: MediaFrameData) -> plurality::Arc<MediaFrameData> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .alloc_arc(data)
    }
}

/// Network transport settings for the shared WebRTC UDP socket and router NAT mapping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebRtcNetworkConfig {
    /// Single UDP port multiplexed across all WebRTC sessions. `0` binds an ephemeral port.
    pub udp_port: u16,
    /// Enables automatic router port mapping (`PCP -> NAT-PMP -> UPnP IGD`).
    pub nat_mapping: bool,
    /// Optional static public IPv4 address advertised with the bound UDP port for manual forwarding.
    pub public_ip: Option<Ipv4Addr>,
}

#[derive(Default)]
struct Inner {
    frame_pool: FrameDataPool,
    sources: Mutex<HashMap<Source, SourceState>>,
    audio_capabilities: Mutex<HashMap<Source, LiveAudioSourceCapability>>,
    audio_subscribers: Mutex<Vec<AudioSubscriber>>,
    raw_audio_subscribers: Mutex<Vec<RawAudioSubscriber>>,
    next_raw_subscriber_id: AtomicU64,
    talkback_sinks: Mutex<HashMap<String, TalkbackSink>>,
    camera_generations: Mutex<HashMap<IpAddr, u64>>,
    live_timing: Mutex<HashMap<IpAddr, Arc<live_timing::CameraTiming>>>,
    camera_preview_keyframes: Mutex<HashMap<IpAddr, CameraPreviewKeyframe>>,
    live_metadata: stream_metadata::LiveMetadataStore,
    privacy_enabled: AtomicBool,
    privacy: RwLock<Option<Arc<PrivacyRegistry>>>,
    privacy_epochs: Mutex<HashMap<IpAddr, u64>>,
    camera_ids: RwLock<HashMap<IpAddr, Arc<str>>>,
    sessions: SessionRegistry,
    udp_mux: Mutex<Option<Arc<udp_mux::UdpMux>>>,
    nat_mapper: Mutex<Option<nat_mapping::NatMappingService>>,
    mapped_external_addr: Arc<RwLock<Option<SocketAddr>>>,
    public_ip: RwLock<Option<Ipv4Addr>>,
    control_handler: Arc<RwLock<Option<Weak<dyn ControlRequestHandler>>>>,
    published_frames: AtomicU64,
    published_bytes: AtomicU64,
    delivered_frames: AtomicU64,
    written_frames: AtomicU64,
    queue_drops: AtomicU64,
    queue_high_water: Arc<AtomicUsize>,
    queue_discarded_frames: AtomicU64,
    queue_recovery_drops: AtomicU64,
    event_deliveries_queued: AtomicU64,
    event_delivery_drops: AtomicU64,
    event_delivery_queue_high_water: AtomicUsize,
    event_delivery_pending_bytes_high_water: AtomicUsize,
}

#[derive(Debug, Serialize)]
pub struct WebRtcHealth {
    pub active_sessions: usize,
    pub adaptive_sessions: usize,
    pub multi_track_sessions: usize,
    pub multi_tracks: usize,
    pub fixed_sessions: usize,
    pub active_main: usize,
    pub active_sub: usize,
    pub requested_auto: usize,
    pub requested_high: usize,
    pub requested_low: usize,
    pub estimated_bitrate_min_bps: Option<u64>,
    pub estimated_bitrate_avg_bps: Option<u64>,
    pub estimated_bitrate_max_bps: Option<u64>,
    pub source_bitrate_bps: u64,
    pub published_frames: u64,
    pub published_bytes: u64,
    pub delivered_frames: u64,
    pub written_frames: u64,
    pub queue_capacity: usize,
    pub queued_frames: usize,
    pub queue_depth_max: usize,
    pub queue_high_water: usize,
    pub queue_drops: u64,
    pub queue_discarded_frames: u64,
    pub queue_recovery_drops: u64,
    pub session_queues: Vec<WebRtcSessionQueueHealth>,
    pub sources: Vec<WebRtcSourceHealth>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApiEventQueueMetricsSnapshot {
    pub sessions_active: u64,
    pub queue_depth: u64,
    pub queue_depth_high_water: u64,
    pub pending_bytes: u64,
    pub pending_bytes_high_water: u64,
    pub deliveries_queued: u64,
    pub delivery_drops: u64,
}

#[derive(Debug, Serialize)]
pub struct WebRtcSessionQueueHealth {
    pub session_id: SessionId,
    pub track_id: Option<TrackId>,
    pub camera_ip: IpAddr,
    pub stream: StreamKind,
    pub depth: usize,
    pub high_water: usize,
    pub written_frames: u64,
    pub full_drops: u64,
    pub discarded_frames: u64,
    pub recovery_drops: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveVideoSourceCapability {
    pub stream: StreamKind,
    pub codec: &'static str,
    pub width: u32,
    pub height: u32,
    pub decoder_config: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveAudioSourceCapability {
    pub stream: StreamKind,
    pub codec: &'static str,
    pub sample_rate_hz: u32,
    pub channel_count: u8,
    pub decoder_config: Vec<u8>,
}

struct AudioSubscriber {
    session_id: SessionId,
    track_id: TrackId,
    source: Source,
    sender: Sender<GuardedMedia<WebRtcAudioFrame>>,
    poller: Option<Arc<Poller>>,
}

#[derive(Debug, Serialize)]
pub struct WebRtcSourceHealth {
    #[serde(skip)]
    pub live_audio: keeppeek_proto::LiveAudioTiming,
    pub camera_ip: IpAddr,
    pub stream: StreamKind,
    pub subscribers: usize,
    pub bitrate_bps: Option<u64>,
    pub has_keyframe: bool,
    pub keyframe_age_ms: Option<u64>,
}

struct SourceSubscription {
    inner: Arc<Inner>,
    sender: SessionSender,
    active_source: Source,
    pending_source: Option<Source>,
    variant_unavailable: bool,
    high_source: Source,
    low_source: Option<Source>,
    high_bitrate: Arc<SourceBitrateAtomic>,
    low_bitrate: Option<Arc<SourceBitrateAtomic>>,
    control: Option<Arc<SessionControl>>,
    recording_demand: Option<RecordingDemand>,
    recording_label: Option<String>,
    demand_guard: Option<RecordingDemandGuard>,
    upgrade_since: Option<Instant>,
    downgrade_since: Option<Instant>,
}

impl SourceSubscription {
    fn preview_keyframe(&self) -> Option<MediaFrame> {
        if self.control.is_some() {
            let preview = self
                .inner
                .camera_preview_keyframes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&self.high_source.camera_ip)
                .map(|preview| preview.frame.clone());
            return preview.or_else(|| {
                self.low_source
                    .is_none()
                    .then(|| self.source_keyframe(self.active_source))
                    .flatten()
            });
        }
        self.source_keyframe(self.active_source)
    }

    fn record_written_frame(&self) {
        self.sender
            .queue_stats
            .written_frames
            .fetch_add(1, Ordering::Relaxed);
        self.inner.written_frames.fetch_add(1, Ordering::Relaxed);
    }

    fn record_discarded_frames(&self, count: u64) {
        if count == 0 {
            return;
        }
        self.sender
            .queue_stats
            .discarded_frames
            .fetch_add(count, Ordering::Relaxed);
        self.inner
            .queue_discarded_frames
            .fetch_add(count, Ordering::Relaxed);
    }

    fn discard_queued_frames(&self, rx: &Receiver<SessionCommand>) -> u64 {
        let mut discarded = 0u64;
        while rx.try_recv().is_ok() {
            discarded = discarded.saturating_add(1);
        }
        self.record_discarded_frames(discarded);
        discarded
    }

    fn fixed(
        inner: Arc<Inner>,
        sender: SessionSender,
        source: Source,
        demand_guard: Option<RecordingDemandGuard>,
    ) -> Self {
        let high_bitrate = inner.source_bitrate_atomic(source);
        let subscription = Self {
            inner,
            sender,
            active_source: source,
            pending_source: None,
            variant_unavailable: false,
            high_source: source,
            low_source: None,
            high_bitrate,
            low_bitrate: None,
            control: None,
            recording_demand: None,
            recording_label: None,
            demand_guard,
            upgrade_since: None,
            downgrade_since: None,
        };
        subscription.subscribe();
        subscription
    }

    fn adaptive(
        inner: Arc<Inner>,
        mut sender: SessionSender,
        high_source: Source,
        low_source: Option<Source>,
        control: Arc<SessionControl>,
        recording_demand: Option<RecordingDemand>,
        recording_label: String,
    ) -> Self {
        let active_source = low_source.unwrap_or(high_source);
        control
            .active_stream
            .store(stream_as_u8(active_source.stream), Ordering::Release);
        sender.control = Some(Arc::clone(&control));
        let demand_guard = recording_demand
            .as_ref()
            .map(|demand| demand.acquire(format!("{recording_label}/{}", active_source.stream)));
        let high_bitrate = inner.source_bitrate_atomic(high_source);
        let low_bitrate = low_source.map(|source| inner.source_bitrate_atomic(source));
        let subscription = Self {
            inner,
            sender,
            active_source,
            pending_source: None,
            variant_unavailable: false,
            high_source,
            low_source,
            high_bitrate,
            low_bitrate,
            control: Some(control),
            recording_demand,
            recording_label: Some(recording_label),
            demand_guard,
            upgrade_since: None,
            downgrade_since: None,
        };
        subscription.subscribe();
        subscription
    }

    fn subscribe(&self) {
        {
            let mut sources = self
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = sources.entry(self.active_source).or_default();
            state.subscribers.push(self.sender.clone());
        }
        let keyframe = self.preview_keyframe();
        *self
            .sender
            .latest_keyframe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = keyframe;
    }

    fn prepare_keyframe(&self, rx: &Receiver<SessionCommand>) {
        self.discard_queued_frames(rx);
        let keyframe = self.preview_keyframe();
        *self
            .sender
            .latest_keyframe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = keyframe;
    }

    fn prepare_startup_gop(
        &self,
        rx: &Receiver<SessionCommand>,
        now: Instant,
    ) -> Option<Vec<CachedGopFrame>> {
        let gop = {
            let sources = self
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.discard_queued_frames(rx);
            sources
                .get(&self.active_source)
                .and_then(|state| state.current_gop.snapshot(state.next_sequence, now))
        };
        if gop.is_some() {
            *self
                .sender
                .latest_keyframe
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        }
        gop
    }

    fn requested_quality(&self) -> Option<StreamQuality> {
        self.control.as_ref().map(|control| {
            StreamQuality::from_u8(control.requested_quality.load(Ordering::Acquire))
        })
    }

    fn set_requested_quality(&mut self, quality: StreamQuality) {
        if let Some(control) = &self.control
            && control.requested_quality.load(Ordering::Acquire) != quality.as_u8()
        {
            control
                .requested_quality
                .store(quality.as_u8(), Ordering::Release);
            self.upgrade_since = None;
            self.downgrade_since = None;
        }
    }

    fn native_sources(
        camera_ip: IpAddr,
        has_main_stream: bool,
        has_sub_stream: bool,
    ) -> (Source, Option<Source>) {
        assert!(
            has_main_stream || has_sub_stream,
            "a native video variant is required"
        );
        let high_source = Source {
            camera_ip,
            stream: if has_main_stream {
                StreamKind::Main
            } else {
                StreamKind::Sub
            },
        };
        let low_source = (has_main_stream && has_sub_stream).then_some(Source {
            camera_ip,
            stream: StreamKind::Sub,
        });
        (high_source, low_source)
    }

    fn set_available_sources(&mut self, has_main_stream: bool, has_sub_stream: bool) {
        let (high_source, low_source) =
            Self::native_sources(self.high_source.camera_ip, has_main_stream, has_sub_stream);
        if self.high_source != high_source || self.low_source != low_source {
            self.cancel_pending_switch();
            self.high_source = high_source;
            self.low_source = low_source;
            self.high_bitrate = self.inner.source_bitrate_atomic(high_source);
            self.low_bitrate = low_source.map(|source| self.inner.source_bitrate_atomic(source));
            self.variant_unavailable = false;
            self.upgrade_since = None;
            self.downgrade_since = None;
        }
    }

    fn is_keyframe_only(&self) -> bool {
        self.requested_quality()
            .is_some_and(StreamQuality::is_keyframe_only)
    }

    fn desired_bitrate(&self, quality: StreamQuality) -> Bitrate {
        if quality == StreamQuality::KeyframeOnly {
            let source = self.low_source.unwrap_or(self.high_source);
            let source_bps = self.source_bitrate(source).as_u64();
            return Bitrate::bps(keyframe_only_bitrate_bps(source_bps));
        }
        let source = match quality {
            StreamQuality::Auto | StreamQuality::High => self.high_source,
            StreamQuality::Low | StreamQuality::KeyframeOnly => {
                self.low_source.unwrap_or(self.high_source)
            }
        };
        self.desired_source_bitrate(source)
    }

    fn desired_source_bitrate(&self, source: Source) -> Bitrate {
        let (average_bps, max_frame_bytes) = self.source_delivery_requirements(source);
        desired_egress_bitrate(average_bps, max_frame_bytes)
    }

    fn bitrate_atomic_for(&self, source: Source) -> Option<&SourceBitrateAtomic> {
        if source == self.high_source {
            Some(self.high_bitrate.as_ref())
        } else if self.low_source == Some(source) {
            self.low_bitrate.as_deref()
        } else {
            None
        }
    }

    fn source_delivery_requirements(&self, source: Source) -> (u64, usize) {
        let default_bps = match source.stream {
            StreamKind::Main => DEFAULT_MAIN_BITRATE.as_u64(),
            StreamKind::Sub => DEFAULT_SUB_BITRATE.as_u64(),
        };
        if let Some(atomic) = self.bitrate_atomic_for(source) {
            return (
                atomic.estimate_bps().unwrap_or(default_bps),
                atomic.max_frame_bytes(),
            );
        }
        let sources = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let state = sources.get(&source);
        let average_bps = state
            .and_then(|state| state.bitrate.estimate_bps())
            .unwrap_or(default_bps);
        let max_frame_bytes = state.map_or(0, |state| state.bitrate.max_frame_bytes());
        (average_bps, max_frame_bytes)
    }

    fn source_bitrate(&self, source: Source) -> Bitrate {
        let default_bitrate = match source.stream {
            StreamKind::Main => DEFAULT_MAIN_BITRATE,
            StreamKind::Sub => DEFAULT_SUB_BITRATE,
        };
        if let Some(atomic) = self.bitrate_atomic_for(source) {
            return atomic.estimate_bps().map_or(default_bitrate, Bitrate::bps);
        }
        self.inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&source)
            .and_then(|state| state.bitrate.estimate_bps())
            .map_or(default_bitrate, Bitrate::bps)
    }

    fn source_keyframe(&self, source: Source) -> Option<MediaFrame> {
        self.inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&source)
            .and_then(|state| state.keyframe.as_ref())
            .cloned()
    }

    fn update_estimate(&self, bitrate: Bitrate) {
        if let Some(control) = &self.control {
            control
                .estimated_bitrate_bps
                .store(bitrate.as_u64(), Ordering::Release);
            control.has_estimated_bitrate.store(true, Ordering::Release);
        }
    }

    fn select_source(&mut self, rtc: &mut Rtc, video_mid: Option<Mid>, now: Instant) {
        let Some(control) = &self.control else {
            return;
        };
        let requested = StreamQuality::from_u8(control.requested_quality.load(Ordering::Acquire));
        if requested != StreamQuality::Auto {
            self.upgrade_since = None;
            self.downgrade_since = None;
        }
        let target = match requested {
            StreamQuality::Low | StreamQuality::KeyframeOnly => {
                self.low_source.unwrap_or(self.high_source)
            }
            StreamQuality::High => self.high_source,
            StreamQuality::Auto => self.automatic_source(now),
        };
        self.variant_unavailable =
            target != self.active_source && !self.codec_is_negotiated(rtc, video_mid, target);
        if target == self.active_source || self.variant_unavailable {
            self.cancel_pending_switch();
            return;
        }
        self.begin_switch(target);
    }

    fn arm_startup_fallback(&mut self, rtc: &mut Rtc, video_mid: Option<Mid>) {
        let active_codec_negotiated = self.codec_is_negotiated(rtc, video_mid, self.active_source);
        if let Some(target) = self.startup_fallback(active_codec_negotiated) {
            self.begin_switch(target);
        }
    }

    fn startup_fallback(&self, active_codec_negotiated: bool) -> Option<Source> {
        (self.requested_quality() == Some(StreamQuality::High)
            && self.active_source != self.high_source
            && self.source_keyframe(self.active_source).is_some()
            && !active_codec_negotiated)
            .then_some(self.high_source)
    }

    fn automatic_source(&mut self, now: Instant) -> Source {
        let Some(low_source) = self.low_source else {
            return self.high_source;
        };
        let estimate = self
            .control
            .as_ref()
            .map(|control| control.estimated_bitrate_bps.load(Ordering::Acquire))
            .unwrap_or(0);
        if estimate == 0 {
            self.upgrade_since = None;
            return low_source;
        }
        let required = self.source_bitrate(self.high_source).as_u64();
        if self.active_source == self.high_source {
            self.upgrade_since = None;
            if estimate.saturating_mul(100) < required.saturating_mul(105) {
                let since = self.downgrade_since.get_or_insert(now);
                if now.saturating_duration_since(*since) >= DOWNGRADE_HOLD {
                    return low_source;
                }
            } else {
                self.downgrade_since = None;
            }
            return self.high_source;
        }

        self.downgrade_since = None;
        if estimate.saturating_mul(100) >= required.saturating_mul(125) {
            let since = self.upgrade_since.get_or_insert(now);
            if now.saturating_duration_since(*since) >= UPGRADE_HOLD {
                return self.high_source;
            }
        } else {
            self.upgrade_since = None;
        }
        low_source
    }

    fn codec_is_negotiated(&self, rtc: &mut Rtc, video_mid: Option<Mid>, source: Source) -> bool {
        self.source_keyframe(source)
            .is_some_and(|frame| self.frame_is_negotiated(rtc, video_mid, source, &frame))
    }

    fn frame_is_negotiated(
        &self,
        rtc: &mut Rtc,
        video_mid: Option<Mid>,
        source: Source,
        frame: &MediaFrame,
    ) -> bool {
        let profile = frame.data.h264_profile_level_id();
        if source != self.active_source
            && self.requested_quality() == Some(StreamQuality::Auto)
            && frame.codec == VideoCodec::H264
            && profile.is_none()
        {
            return false;
        }
        negotiated_video_payload_type(rtc, video_mid, frame.codec, profile).is_some()
    }

    fn begin_switch(&mut self, target: Source) {
        if self.pending_source == Some(target) {
            return;
        }
        self.cancel_pending_switch();
        {
            let mut sources = self
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = sources.entry(target).or_default();
            if !state
                .subscribers
                .iter()
                .any(|subscriber| subscriber.is_same_subscriber(&self.sender))
            {
                state.subscribers.push(self.sender.clone());
            }
        }
        self.pending_source = Some(target);
        tracing::debug!(
            session_id = %self.sender.id,
            stream = %target.stream,
            "WebRTC source switch armed"
        );
    }

    fn finish_switch(&mut self, target: Source) -> bool {
        if self.pending_source != Some(target) {
            return false;
        }
        let mut sources = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = sources.get_mut(&self.active_source) {
            state
                .subscribers
                .retain(|subscriber| !subscriber.is_same_subscriber(&self.sender));
        }
        drop(sources);
        self.active_source = target;
        self.pending_source = None;
        self.upgrade_since = None;
        self.downgrade_since = None;
        if let Some(control) = &self.control {
            control
                .active_stream
                .store(stream_as_u8(target.stream), Ordering::Release);
        }
        self.demand_guard = self.recording_demand.as_ref().and_then(|demand| {
            self.recording_label
                .as_ref()
                .map(|label| demand.acquire(format!("{label}/{}", target.stream)))
        });
        tracing::debug!(
            session_id = %self.sender.id,
            stream = %target.stream,
            "WebRTC source switched"
        );
        true
    }

    fn finish_negotiated_switch(
        &mut self,
        rtc: &mut Rtc,
        video_mid: Option<Mid>,
        source: Source,
        frame: &MediaFrame,
    ) -> bool {
        if self.pending_source != Some(source) || !frame.is_keyframe {
            return false;
        }
        if !self.frame_is_negotiated(rtc, video_mid, source, frame) {
            self.variant_unavailable = true;
            self.cancel_pending_switch();
            return false;
        }
        self.variant_unavailable = false;
        self.finish_switch_on_frame(source, frame.is_keyframe)
    }

    fn finish_switch_on_frame(&mut self, source: Source, is_keyframe: bool) -> bool {
        is_keyframe && self.finish_switch(source)
    }

    fn cancel_pending_switch(&mut self) {
        let Some(pending) = self.pending_source.take() else {
            return;
        };
        let mut sources = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = sources.get_mut(&pending) {
            state
                .subscribers
                .retain(|subscriber| !subscriber.is_same_subscriber(&self.sender));
        }
    }
}

fn desired_egress_bitrate(average_bps: u64, max_frame_bytes: usize) -> Bitrate {
    let average_with_headroom = average_bps.saturating_mul(5) / 4;
    let burst_bps = u64::try_from(max_frame_bytes)
        .unwrap_or(u64::MAX)
        .saturating_mul(8)
        .saturating_mul(1_000)
        / u64::try_from(TARGET_FRAME_DELIVERY.as_millis()).unwrap_or(1);
    Bitrate::bps(
        average_with_headroom
            .max(burst_bps)
            .min(MAX_DESIRED_BITRATE.as_u64()),
    )
}

impl Drop for SourceSubscription {
    fn drop(&mut self) {
        let mut sources = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = sources.get_mut(&self.active_source) {
            state
                .subscribers
                .retain(|subscriber| !subscriber.is_same_subscriber(&self.sender));
        }
        if let Some(pending) = self.pending_source
            && let Some(state) = sources.get_mut(&pending)
        {
            state
                .subscribers
                .retain(|subscriber| !subscriber.is_same_subscriber(&self.sender));
        }
    }
}

impl Inner {
    fn broadcast_live_metadata(&self, camera_ip: IpAddr) {
        let privacy_allowed = self.privacy_registry().is_none_or(|reg| {
            matches!(
                reg.decision_for_ip(camera_ip, chrono::Utc::now()),
                Ok((false, _))
            )
        });
        let source_id = self.camera_id(camera_ip);
        let now = Instant::now();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let payload = self.live_metadata.snapshot_for_notification(
            camera_ip,
            &source_id,
            privacy_allowed,
            now,
            now_ms,
        );
        let notification = keeppeek_proto::Notification {
            event: Some(keeppeek_proto::notification::Event::LiveStreamMetadata(
                payload,
            )),
        };
        for control in self.sessions.api_controls() {
            if !control.camera_updates.contains(&source_id) {
                continue;
            }
            let _ = control
                .data_tx
                .try_send(ApiSessionCommand::Notification(Box::new(
                    notification.clone(),
                )));
        }
    }

    fn privacy_registry(&self) -> Option<Arc<PrivacyRegistry>> {
        if !self.privacy_enabled.load(Ordering::Acquire) {
            return None;
        }
        self.privacy
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn source_bitrate_atomic(&self, source: Source) -> Arc<SourceBitrateAtomic> {
        let mut sources = self
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sources.entry(source).or_default().bitrate.shared()
    }

    fn camera_id(&self, ip: IpAddr) -> Arc<str> {
        if let Some(id) = self
            .camera_ids
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&ip)
        {
            return Arc::clone(id);
        }
        let mut ids = self
            .camera_ids
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(ids.entry(ip).or_insert_with(|| Arc::from(ip.to_string())))
    }

    fn refresh_camera_capabilities(&self, source_id: &str) {
        for control in self.sessions.api_controls() {
            if control.camera_updates.mark(source_id) {
                let _ = control.poller.notify();
            }
        }
    }

    fn camera_timing(&self, ip: IpAddr) -> Arc<live_timing::CameraTiming> {
        self.live_timing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(ip)
            .or_default()
            .clone()
    }
}

struct TrackDeps {
    inner: Arc<Inner>,
    session_id: SessionId,
    control: Arc<SessionControl>,
    poller: Arc<Poller>,
    shutdown: Arc<AtomicBool>,
    recording_demand: Option<RecordingDemand>,
}

struct TrackRuntime {
    timing: live_timing::Queue<SessionCommand>,
    receiver_limit_bps: Option<u64>,
    reported_quality: Option<bandwidth::QualitySnapshot>,
    reported_timing: Option<keeppeek_proto::LiveAudioTiming>,
    track_id: TrackId,
    delivery: TrackDelivery,
    rx: Receiver<SessionCommand>,
    subscription: SourceSubscription,
    keyframe_gate: KeyframeGate,
    media_clock: MediaClock,
    last_frame_sequence: Option<u64>,
    recovering_queue_gap: bool,
    received_source_frame: bool,
    keyframe_prepared: bool,
    skipped_interframes_in_keyframe_only: bool,
    last_keyframe_only_sent_at: Option<Instant>,
}

impl TrackRuntime {
    fn new(plan: TrackPlan, delivery: TrackDelivery, deps: TrackDeps) -> Self {
        let TrackDeps {
            inner,
            session_id,
            control,
            poller,
            shutdown,
            recording_demand,
        } = deps;
        let (tx, rx) = bounded(FRAME_QUEUE_CAPACITY);
        let sender = SessionSender {
            id: session_id,
            track_id: Some(plan.track_id.clone()),
            tx,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: inner.queue_high_water.clone(),
            latest_keyframe: Arc::new(Mutex::new(None)),
            control: Some(Arc::clone(&control)),
            poller,
            shutdown,
        };
        let (high_source, low_source) = SourceSubscription::native_sources(
            plan.camera_ip,
            plan.has_main_stream,
            plan.has_sub_stream,
        );
        let timing = live_timing::Queue::new(inner.camera_timing(plan.camera_ip));
        let subscription = match &delivery {
            TrackDelivery::ReliableData(_) => {
                let source = Source {
                    camera_ip: plan.camera_ip,
                    stream: plan.selected_stream,
                };
                let demand_guard = recording_demand.as_ref().map(|demand| {
                    demand.acquire(format!("{}/{}", plan.recording_label, source.stream))
                });
                SourceSubscription::fixed(inner, sender, source, demand_guard)
            }
            TrackDelivery::Rtp(_) => SourceSubscription::adaptive(
                inner,
                sender,
                high_source,
                low_source,
                control,
                recording_demand,
                plan.recording_label,
            ),
        };
        Self {
            timing,
            receiver_limit_bps: None,
            reported_quality: None,
            reported_timing: None,
            track_id: plan.track_id,
            delivery,
            rx,
            subscription,
            keyframe_gate: KeyframeGate::new(),
            media_clock: MediaClock::default(),
            last_frame_sequence: None,
            recovering_queue_gap: false,
            received_source_frame: false,
            keyframe_prepared: false,
            skipped_interframes_in_keyframe_only: false,
            last_keyframe_only_sent_at: None,
        }
    }

    fn reset_source_state(&mut self) {
        self.media_clock.reset_source();
        self.delivery.reset_source();
        self.last_frame_sequence = None;
        self.recovering_queue_gap = false;
        self.received_source_frame = false;
        self.keyframe_gate.reset();
        self.skipped_interframes_in_keyframe_only = false;
        self.last_keyframe_only_sent_at = None;
    }

    fn update_subscription(&mut self, plan: &MediaSubscriptionPlan) {
        self.reported_quality = None;
        self.subscription.variant_unavailable = false;
        self.subscription.set_requested_quality(plan.quality);
        if self.delivery.mid().is_some() {
            self.subscription
                .set_available_sources(plan.has_main_stream, plan.has_sub_stream);
        }
    }
}

const WEBRTC_OPUS_CLOCK_RATE_HZ: u32 = 48_000;
const WEBRTC_OPUS_FRAME_DURATION_MS: u16 = 20;
const WEBRTC_OPUS_FRAME_TICKS: u64 =
    (WEBRTC_OPUS_CLOCK_RATE_HZ as u64 * WEBRTC_OPUS_FRAME_DURATION_MS as u64) / 1_000;
const WEBRTC_OPUS_MONO_BITRATE_KBPS: u16 = 64;
const WEBRTC_OPUS_STEREO_BITRATE_KBPS: u16 = 96;
const WEBRTC_OPUS_MAX_GAP_TICKS: u64 = WEBRTC_OPUS_CLOCK_RATE_HZ as u64 / 4; // 250 ms

struct AacToOpusRtpTranscoder {
    transcoder: audio_transcode::AudioTranscoder,
    input_sample_rate_hz: u32,
    input_channels: u8,
    output_packets: Vec<Vec<u8>>,
    next_rtp_ticks: Option<u64>,
    last_frame_received_at: Option<Instant>,
}

impl AacToOpusRtpTranscoder {
    fn new(
        input_sample_rate_hz: u32,
        input_channels: u8,
        aac_specific_config: Option<&[u8]>,
    ) -> Result<Self, audio_transcode::TranscodeError> {
        let channels = input_channels.clamp(1, 2);
        let sample_rate_hz = if input_sample_rate_hz == 0 {
            WEBRTC_OPUS_CLOCK_RATE_HZ
        } else {
            input_sample_rate_hz
        };
        let bitrate_kbps = if channels >= 2 {
            WEBRTC_OPUS_STEREO_BITRATE_KBPS
        } else {
            WEBRTC_OPUS_MONO_BITRATE_KBPS
        };
        let output = audio_transcode::OutputAudioConfig::opus_for_input_rate(
            sample_rate_hz,
            channels,
            bitrate_kbps,
        );
        let input_with_asc = audio_transcode::InputAudioConfig {
            codec: audio_transcode::InputCodec::AacLc,
            sample_rate_hz,
            channels,
            aac_specific_config: aac_specific_config
                .filter(|asc| asc.len() >= 2)
                .map(ToOwned::to_owned),
        };
        let transcoder = match audio_transcode::AudioTranscoder::new(input_with_asc, output) {
            Ok(transcoder) => transcoder,
            Err(_) if aac_specific_config.is_some() => audio_transcode::AudioTranscoder::new(
                audio_transcode::InputAudioConfig {
                    codec: audio_transcode::InputCodec::AacLc,
                    sample_rate_hz,
                    channels,
                    aac_specific_config: None,
                },
                output,
            )?,
            Err(error) => return Err(error),
        };
        Ok(Self {
            transcoder,
            input_sample_rate_hz: sample_rate_hz,
            input_channels: channels,
            output_packets: Vec::with_capacity(4),
            next_rtp_ticks: None,
            last_frame_received_at: None,
        })
    }

    fn matches(&self, sample_rate_hz: u32, channels: u8) -> bool {
        let effective_rate = if sample_rate_hz == 0 {
            WEBRTC_OPUS_CLOCK_RATE_HZ
        } else {
            sample_rate_hz
        };
        self.input_sample_rate_hz == effective_rate && self.input_channels == channels.clamp(1, 2)
    }

    fn reset(&mut self) {
        self.transcoder.reset();
        self.output_packets.clear();
        self.last_frame_received_at = None;
    }
}

struct AudioTrackRuntime {
    clock: live_timing::AudioClock,
    timing: live_timing::Queue<GuardedMedia<WebRtcAudioFrame>>,
    source: Source,
    track_id: TrackId,
    delivery: TrackDelivery,
    rx: Receiver<GuardedMedia<WebRtcAudioFrame>>,
    aac_specific_config: Option<Vec<u8>>,
    aac_to_opus: Option<AacToOpusRtpTranscoder>,
}

impl AudioTrackRuntime {
    fn retime_frame(&mut self, frame: &mut WebRtcAudioFrame, due: Instant) {
        let received = frame.received_at;
        let delay = due.saturating_duration_since(received);
        let duration = frame.encoded_duration();
        let timestamp = match &self.delivery {
            // Reliable AAC carries presentation timestamps directly. Apply the new
            // hold to the source timeline even when RTP timestamps were missing.
            TrackDelivery::ReliableData(_) => self
                .clock
                .map(received, frame.timestamp, frame.sample_rate_hz, duration)
                .saturating_add(delay),
            // A negotiated RTP sender must retain its monotonic clock across updates.
            TrackDelivery::Rtp(_) => self.clock.map(
                due,
                frame
                    .timestamp
                    .map(|timestamp| timestamp.saturating_add(delay)),
                frame.sample_rate_hz,
                duration,
            ),
        };
        frame.received_at = due;
        frame.timestamp = Some(timestamp);
    }

    fn new(
        session: &ApiSessionControl,
        track_id: TrackId,
        source: Source,
        delivery: TrackDelivery,
        aac_specific_config: Option<Vec<u8>>,
    ) -> Self {
        let rx = Publisher {
            inner: session.inner.clone(),
        }
        .subscribe_session_audio(
            session.session_id,
            track_id.clone(),
            source,
            Some(session.poller.clone()),
        );
        Self {
            clock: live_timing::AudioClock::default(),
            timing: live_timing::Queue::new(session.inner.camera_timing(source.camera_ip)),
            source,
            track_id,
            delivery,
            rx,
            aac_specific_config,
            aac_to_opus: None,
        }
    }
}

#[derive(Clone, Default)]
pub struct Publisher {
    inner: Arc<Inner>,
}

#[derive(Clone)]
pub struct CachedPreviewKeyframe {
    pub codec: VideoCodec,
    pub annex_b: Arc<[u8]>,
    pub age: Duration,
}

impl Publisher {
    pub fn cached_preview_keyframe(&self, camera_ip: IpAddr) -> Option<CachedPreviewKeyframe> {
        let frame = {
            let preview = self
                .inner
                .camera_preview_keyframes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&camera_ip)
                .map(|entry| entry.frame.clone());
            preview.or_else(|| {
                let sources = self
                    .inner
                    .sources
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                sources
                    .get(&Source {
                        camera_ip,
                        stream: StreamKind::Sub,
                    })
                    .and_then(|state| state.keyframe.clone())
                    .or_else(|| {
                        sources
                            .get(&Source {
                                camera_ip,
                                stream: StreamKind::Main,
                            })
                            .and_then(|state| state.keyframe.clone())
                    })
            })
        }?;
        if let Some(permit) = &frame.data.permit {
            permit.deliver(|| ())?;
        }
        let annex_b = frame.data.to_annexb_arc();
        if annex_b.is_empty() {
            return None;
        }
        Some(CachedPreviewKeyframe {
            codec: frame.codec,
            annex_b,
            age: frame.received_at.elapsed(),
        })
    }

    pub fn set_privacy_registry(&self, privacy: Arc<PrivacyRegistry>) {
        *self
            .inner
            .privacy
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(privacy);
        self.inner.privacy_enabled.store(true, Ordering::Release);
    }

    pub fn arm_talkback(&self, session_id: SessionId, source_ids: &[String]) -> bool {
        let mut sinks = self
            .inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if source_ids
            .iter()
            .any(|id| sinks.get(id).is_some_and(|sink| sink.owner != session_id))
        {
            return false;
        }
        sinks.retain(|_, sink| sink.owner != session_id);
        for id in source_ids {
            sinks.insert(
                id.clone(),
                TalkbackSink {
                    route: TalkbackRoute(Arc::new(())),
                    owner: session_id,
                    audio: AudioQueue::default(),
                },
            );
        }
        true
    }

    pub fn disarm_talkback(&self, session_id: SessionId) {
        self.inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, sink| sink.owner != session_id);
    }

    pub fn talkback_is_armed(&self, source_id: &str) -> bool {
        self.inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(source_id)
    }

    pub fn retire_talkback_source(&self, source_id: &str, owner: SessionId) {
        let mut sinks = self
            .inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sinks.get(source_id).is_some_and(|sink| sink.owner == owner) {
            sinks.remove(source_id);
        }
    }

    pub fn fail_talkback_route(&self, source_id: &str, route: &TalkbackRoute) {
        let owner = {
            let mut sinks = self
                .inner
                .talkback_sinks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if sinks
                .get(source_id)
                .is_some_and(|sink| sink.route.matches(route))
            {
                sinks.remove(source_id).map(|sink| sink.owner)
            } else {
                None
            }
        };
        let Some(owner) = owner else {
            return;
        };
        let handler = self
            .inner
            .control_handler
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(handler) = handler {
            handler.talkback_source_failed(source_id, owner);
        }
    }

    /// Serialize one nonblocking local transport handoff with removal of its source lease.
    pub fn offer_talkback_packet(
        &self,
        source_id: &str,
        route: &TalkbackRoute,
        offer: impl FnOnce() -> anyhow::Result<bool>,
    ) -> anyhow::Result<bool> {
        let sinks = self
            .inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if sinks
            .get(source_id)
            .is_some_and(|sink| sink.route.matches(route))
        {
            offer()
        } else {
            Ok(false)
        }
    }

    fn route_talkback_audio(&self, session_id: SessionId, frame: WebRtcAudioFrame) {
        let mut sinks = self
            .inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        for sink in sinks.values_mut().filter(|sink| sink.owner == session_id) {
            sink.audio.push(frame.clone(), now);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn route_test_talkback_audio(&self, session_id: SessionId, frame: WebRtcAudioFrame) {
        self.route_talkback_audio(session_id, frame);
    }

    pub fn talkback_route_is_current(&self, source_id: &str, route: &TalkbackRoute) -> bool {
        self.inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(source_id)
            .is_some_and(|sink| sink.route.matches(route))
    }

    pub fn take_routed_talkback_audio(
        &self,
        source_id: &str,
        expected: Option<&TalkbackRoute>,
    ) -> Option<(TalkbackRoute, WebRtcAudioFrame)> {
        let mut sinks = self
            .inner
            .talkback_sinks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sink = sinks.get_mut(source_id)?;
        if expected.is_some_and(|route| !route.matches(&sink.route)) {
            return None;
        }
        Some((sink.route.clone(), sink.audio.pop(Instant::now())?))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn take_talkback_audio(&self, source_id: &str) -> Option<WebRtcAudioFrame> {
        self.take_routed_talkback_audio(source_id, None)
            .map(|(_, frame)| frame)
    }

    pub fn publish_audio(&self, source: Source, frame: WebRtcAudioFrame) {
        self.publish_audio_with_config(source, frame, &[]);
    }

    pub fn publish_audio_with_config(
        &self,
        source: Source,
        frame: WebRtcAudioFrame,
        decoder_config: &[u8],
    ) {
        if frame.sample_rate_hz == 0 || frame.channel_count == 0 || frame.data.is_empty() {
            return;
        }
        let registry = self.inner.privacy_registry();
        if let Some(registry) = registry.as_ref() {
            let (active, _epoch) = registry
                .decision_for_ip(source.camera_ip, chrono::Utc::now())
                .unwrap_or((true, u64::MAX));
            if active {
                return;
            }
        }
        self.update_audio_capabilities(source, &frame, decoder_config);
        if let Some((level_dbov, sound_activity)) =
            stream_metadata::compute_audio_level_for_frame(frame.codec, frame.data.as_ref())
        {
            self.inner.live_metadata.record_audio_level(
                source.camera_ip,
                level_dbov,
                sound_activity,
                frame.received_at,
            );
        }
        let has_subscribers = {
            let mut subscribers = self
                .inner
                .audio_subscribers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if registry.is_none() {
                let wakes = Self::send_audio_to_subscribers(
                    &mut subscribers,
                    source,
                    &GuardedMedia {
                        timing: None,
                        value: frame.clone(),
                        permit: None,
                    },
                );
                drop(subscribers);
                wakes.notify_all();
                let mut raw_subscribers = self
                    .inner
                    .raw_audio_subscribers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Self::send_audio_to_raw_subscribers(&mut raw_subscribers, source, &frame);
                return;
            }
            let has_session_audio = subscribers
                .iter()
                .any(|subscriber| subscriber.source == source);
            drop(subscribers);
            has_session_audio
                || self
                    .inner
                    .raw_audio_subscribers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .any(|subscriber| subscriber.source == source)
        };
        // ponytail: Skip camera_id + media_permit when no listener subscribes to source.
        if !has_subscribers {
            return;
        }
        let camera_id = self.inner.camera_id(source.camera_ip);
        let Some(permit) = registry.and_then(|reg| reg.media_permit(camera_id)) else {
            return;
        };
        let guarded = GuardedMedia {
            timing: None,
            value: frame,
            permit: Some(permit),
        };
        guarded.deliver(|delivered_frame| {
            let wakes = {
                let mut subscribers = self
                    .inner
                    .audio_subscribers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                Self::send_audio_to_subscribers(&mut subscribers, source, &guarded)
            };
            wakes.notify_all();
            let mut raw_subscribers = self
                .inner
                .raw_audio_subscribers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Self::send_audio_to_raw_subscribers(&mut raw_subscribers, source, delivered_frame);
        });
    }

    fn update_audio_capabilities(
        &self,
        source: Source,
        frame: &WebRtcAudioFrame,
        decoder_config: &[u8],
    ) {
        let mut capabilities = self
            .inner
            .audio_capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let codec = audio_codec_name(frame.codec);
        let capability_changed = capabilities.get(&source).is_none_or(|capability| {
            capability.codec != codec
                || capability.sample_rate_hz != frame.sample_rate_hz
                || capability.channel_count != frame.channel_count
                || capability.decoder_config != decoder_config
        });
        if capability_changed {
            capabilities.insert(
                source,
                LiveAudioSourceCapability {
                    stream: source.stream,
                    codec,
                    sample_rate_hz: frame.sample_rate_hz,
                    channel_count: frame.channel_count,
                    decoder_config: decoder_config.to_vec(),
                },
            );
        }
        drop(capabilities);
        if capability_changed {
            let camera_id = self.inner.camera_id(source.camera_ip);
            self.inner.refresh_camera_capabilities(&camera_id);
        }
    }

    fn send_audio_to_subscribers(
        subscribers: &mut Vec<AudioSubscriber>,
        source: Source,
        guarded: &GuardedMedia<WebRtcAudioFrame>,
    ) -> WakeBatch {
        let mut wakes = WakeBatch::default();
        subscribers.retain(|subscriber| {
            if subscriber.source != source {
                return true;
            }
            match subscriber.sender.try_send(guarded.clone()) {
                Ok(()) => {
                    if let Some(poller) = &subscriber.poller {
                        wakes.push(Arc::clone(poller));
                    }
                    true
                }
                Err(TrySendError::Full(_)) => true,
                Err(TrySendError::Disconnected(_)) => false,
            }
        });
        wakes
    }

    fn send_audio_to_raw_subscribers(
        subscribers: &mut Vec<RawAudioSubscriber>,
        source: Source,
        frame: &WebRtcAudioFrame,
    ) {
        subscribers.retain(|subscriber| {
            if subscriber.source != source {
                return true;
            }
            !matches!(
                subscriber.sender.try_send(frame.clone()),
                Err(TrySendError::Disconnected(_))
            )
        });
    }

    /// Returns the current camera reset epoch incremented by `reset_camera`.
    pub fn camera_epoch(&self, camera_ip: IpAddr) -> u64 {
        self.inner
            .camera_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&camera_ip)
            .copied()
            .unwrap_or(0)
    }

    fn is_camera_privacy_allowed(&self, camera_ip: IpAddr) -> bool {
        let Some(registry) = self.inner.privacy_registry() else {
            return true;
        };
        if !matches!(
            registry.decision_for_ip(camera_ip, chrono::Utc::now()),
            Ok((false, _))
        ) {
            return false;
        }
        registry
            .media_permit(camera_ip.to_string().into())
            .is_some()
    }

    /// Subscribes an internal consumer to encoded video frames from `source`.
    ///
    /// Returns `None` when camera privacy is active or privacy state fails verification.
    pub fn subscribe_video(&self, source: Source) -> Option<VideoSubscription> {
        if !self.is_camera_privacy_allowed(source.camera_ip) {
            return None;
        }
        let epoch = self.camera_epoch(source.camera_ip);
        let id = self
            .inner
            .next_raw_subscriber_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (sender, rx) = bounded(RAW_VIDEO_SUBSCRIPTION_CAPACITY);
        let initial_keyframe = {
            let mut sources = self
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = sources.entry(source).or_default();
            state
                .raw_subscribers
                .push(RawVideoSubscriber { id, sender });
            state
                .keyframe
                .as_ref()
                .map(|frame| LiveVideoFrame::from_media_frame(frame, epoch))
                .filter(LiveVideoFrame::is_permitted)
        };
        let subscription = VideoSubscription {
            id,
            source,
            epoch,
            initial_keyframe,
            rx,
            inner: Arc::clone(&self.inner),
        };
        subscription.is_current().then_some(subscription)
    }

    /// Subscribes an internal consumer to encoded audio frames from `source`.
    ///
    /// Returns `None` when camera privacy is active or privacy state fails verification.
    pub fn subscribe_audio(&self, source: Source) -> Option<AudioSubscription> {
        if !self.is_camera_privacy_allowed(source.camera_ip) {
            return None;
        }
        let epoch = self.camera_epoch(source.camera_ip);
        let id = self
            .inner
            .next_raw_subscriber_id
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        let (sender, rx) = bounded(RAW_AUDIO_SUBSCRIPTION_CAPACITY);
        self.inner
            .raw_audio_subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RawAudioSubscriber { id, source, sender });
        let subscription = AudioSubscription {
            id,
            source,
            epoch,
            rx,
            inner: Arc::clone(&self.inner),
        };
        subscription.is_current().then_some(subscription)
    }

    fn subscribe_session_audio(
        &self,
        session_id: SessionId,
        track_id: TrackId,
        source: Source,
        poller: Option<Arc<Poller>>,
    ) -> Receiver<GuardedMedia<WebRtcAudioFrame>> {
        let (sender, receiver) = bounded(128);
        self.inner
            .audio_subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(AudioSubscriber {
                session_id,
                track_id,
                source,
                sender,
                poller,
            });
        receiver
    }

    fn unsubscribe_audio(&self, session_id: SessionId, track_id: &TrackId) {
        self.inner
            .audio_subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|subscriber| {
                subscriber.session_id != session_id || &subscriber.track_id != track_id
            });
    }

    fn invalidate_source_streams(&self, matches: impl Fn(&Source) -> bool, reset_bitrate: bool) {
        let mut deferred = DeferredFrameDrops::default();
        let mut sources = self
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (source, state) in sources.iter_mut() {
            if matches(source) {
                deferred.defer_frame_opt(state.keyframe.take());
                state.current_gop.clear(&mut deferred);
                if reset_bitrate {
                    state.bitrate.reset();
                }
                state.next_sequence = state.next_sequence.wrapping_add(1);
                for subscriber in &state.subscribers {
                    let evicted = subscriber
                        .latest_keyframe
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    deferred.defer_frame_opt(evicted);
                }
            }
        }
        drop(sources);
        drop(deferred);
    }

    pub fn reset_stream_timing(&self, source: Source) {
        let timing = self
            .inner
            .live_timing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&source.camera_ip)
            .cloned();
        if let Some(timing) = timing {
            timing.reset_stream(source.stream);
        }
        self.invalidate_source_streams(|candidate| *candidate == source, false);
    }

    fn reset_live_timing_for_camera(&self, camera_ip: IpAddr) {
        let timing = self
            .inner
            .live_timing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&camera_ip)
            .cloned();
        if let Some(timing) = timing {
            timing.reset();
        }
    }

    pub fn reset_camera_timing(&self, camera_ip: IpAddr) {
        self.reset_live_timing_for_camera(camera_ip);
        self.invalidate_source_streams(|candidate| candidate.camera_ip == camera_ip, false);
    }

    pub fn reset_camera(&self, camera_ip: IpAddr) {
        self.reset_live_timing_for_camera(camera_ip);
        let mut generations = self
            .inner
            .camera_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let generation = generations.entry(camera_ip).or_default();
        *generation = generation.saturating_add(1);
        drop(generations);
        let evicted_preview = self
            .inner
            .camera_preview_keyframes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&camera_ip);
        drop(evicted_preview);
        self.inner.live_metadata.clear_camera(camera_ip);
        self.invalidate_source_streams(|candidate| candidate.camera_ip == camera_ip, true);
        {
            let mut sources = self
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (source, state) in sources.iter_mut() {
                if source.camera_ip == camera_ip {
                    state.raw_subscribers.clear();
                }
            }
        }
        self.inner
            .raw_audio_subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|subscriber| subscriber.source.camera_ip != camera_ip);
        for control in self.inner.sessions.api_controls() {
            let affected = control
                .media_camera_ips
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains(&camera_ip);
            if affected {
                control.close();
            }
        }
        let handler = self
            .inner
            .control_handler
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(handler) = handler {
            handler.source_reset(camera_ip);
        }
    }

    pub fn publish(
        &self,
        source: Source,
        codec: VideoCodec,
        is_keyframe: bool,
        received_at: Instant,
        timestamp: Option<Duration>,
        avcc: Bytes,
    ) {
        let privacy = self.inner.privacy_registry();
        if let Some(privacy) = privacy.as_ref() {
            let (active, epoch) = privacy
                .decision_for_ip(source.camera_ip, chrono::Utc::now())
                .unwrap_or((true, u64::MAX));
            let transition = self
                .inner
                .privacy_epochs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(source.camera_ip, epoch)
                .is_none_or(|previous| previous != epoch);
            if active {
                if transition {
                    self.reset_camera(source.camera_ip);
                }
                return;
            }
        }
        let frame_bytes = avcc.len();
        self.inner.published_frames.fetch_add(1, Ordering::Relaxed);
        self.inner
            .published_bytes
            .fetch_add(frame_bytes as u64, Ordering::Relaxed);
        let needs_raw_epoch;
        {
            let mut deferred = DeferredFrameDrops::default();
            let mut sources = self
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = sources.entry(source).or_default();
            state.bitrate.observe(received_at, frame_bytes);
            // Retain the active GOP even while idle so new subscribers can catch up to live
            // motion immediately; short-circuit allocations once no keyframe is cached or the
            // GOP exceeds its cache bounds.
            if state.subscribers.is_empty()
                && state.raw_subscribers.is_empty()
                && !is_keyframe
                && !state.current_gop.can_accept_delta(frame_bytes)
            {
                if !state.current_gop.frames.is_empty() {
                    state.current_gop.mark_overflowed(&mut deferred);
                }
                return;
            }
            needs_raw_epoch = !state.raw_subscribers.is_empty();
            if privacy.is_none() {
                let epoch = if needs_raw_epoch {
                    self.camera_epoch(source.camera_ip)
                } else {
                    0
                };
                let frame = MediaFrame {
                    codec,
                    is_keyframe,
                    received_at,
                    timestamp,
                    data: self.inner.frame_pool.alloc(MediaFrameData::new(avcc)),
                };
                let preview_frame =
                    (is_keyframe && source.stream == StreamKind::Sub).then(|| frame.clone());
                let wakes = self.deliver_video_frame(source, state, frame, epoch, &mut deferred);
                drop(sources);
                wakes.notify_all();
                drop(deferred);
                if let Some(preview_frame) = preview_frame {
                    let evicted_preview = self
                        .inner
                        .camera_preview_keyframes
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(
                            source.camera_ip,
                            CameraPreviewKeyframe {
                                frame: preview_frame,
                            },
                        );
                    drop(evicted_preview);
                }
                return;
            }
        }
        let permit = if let Some(privacy) = privacy {
            let camera_id = self.inner.camera_id(source.camera_ip);
            let Some(permit) = privacy.media_permit(camera_id) else {
                let mut deferred = DeferredFrameDrops::default();
                let mut sources = self
                    .inner
                    .sources
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(state) = sources.get_mut(&source) {
                    state.current_gop.mark_overflowed(&mut deferred);
                }
                return;
            };
            Some(permit)
        } else {
            None
        };
        let frame = MediaFrame {
            codec,
            is_keyframe,
            received_at,
            timestamp,
            data: self.inner.frame_pool.alloc(MediaFrameData {
                permit,
                ..MediaFrameData::new(avcc)
            }),
        };
        if is_keyframe && source.stream == StreamKind::Sub {
            let evicted_preview = self
                .inner
                .camera_preview_keyframes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    source.camera_ip,
                    CameraPreviewKeyframe {
                        frame: frame.clone(),
                    },
                );
            drop(evicted_preview);
        }
        let epoch = if needs_raw_epoch {
            self.camera_epoch(source.camera_ip)
        } else {
            0
        };
        let mut deferred = DeferredFrameDrops::default();
        let wakes = {
            let mut sources = self
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let state = sources.entry(source).or_default();
            let epoch = if !needs_raw_epoch && !state.raw_subscribers.is_empty() {
                self.camera_epoch(source.camera_ip)
            } else {
                epoch
            };
            self.deliver_video_frame(source, state, frame, epoch, &mut deferred)
        };
        wakes.notify_all();
        drop(deferred);
    }

    fn deliver_video_frame(
        &self,
        source: Source,
        state: &mut SourceState,
        frame: MediaFrame,
        epoch: u64,
        deferred: &mut DeferredFrameDrops,
    ) -> WakeBatch {
        let sequence = state.next_sequence;
        state.next_sequence = state.next_sequence.wrapping_add(1);
        if frame.is_keyframe {
            deferred.defer_frame_opt(state.keyframe.replace(frame.clone()));
        }

        if !state.raw_subscribers.is_empty() {
            let live_frame = LiveVideoFrame::from_media_frame(&frame, epoch);
            state.raw_subscribers.retain(|subscriber| {
                !matches!(
                    subscriber.sender.try_send(live_frame.clone()),
                    Err(TrySendError::Disconnected(_))
                )
            });
        }

        let mut wakes = WakeBatch::default();
        if !state.subscribers.is_empty() {
            state.subscribers.retain(|subscriber| {
                match subscriber.try_send_without_notify(sequence, source, frame.clone()) {
                    Ok(()) => {
                        self.inner.delivered_frames.fetch_add(1, Ordering::Relaxed);
                        wakes.push(Arc::clone(&subscriber.poller));
                        true
                    }
                    Err(TrySendError::Full(_)) => {
                        self.inner.queue_drops.fetch_add(1, Ordering::Relaxed);
                        wakes.push(Arc::clone(&subscriber.poller));
                        true
                    }
                    Err(TrySendError::Disconnected(_)) => false,
                }
            });
        }
        state.current_gop.push(sequence, frame, deferred);
        wakes
    }
}

/// Inline wake list that avoids heap allocation for up to 8 concurrent sessions per camera.
#[derive(Default)]
struct WakeBatch {
    inline: [Option<Arc<Poller>>; 8],
    len: usize,
    overflow: Vec<Arc<Poller>>,
}

impl WakeBatch {
    fn push(&mut self, poller: Arc<Poller>) {
        // Deduplicate sibling tracks belonging to the same WebRTC session before storing.
        if self.inline[..self.len]
            .iter()
            .flatten()
            .any(|existing| Arc::ptr_eq(existing, &poller))
            || self
                .overflow
                .iter()
                .any(|existing| Arc::ptr_eq(existing, &poller))
        {
            return;
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = Some(poller);
            self.len += 1;
        } else {
            self.overflow.push(poller);
        }
    }

    fn notify_all(self) {
        for poller in self.inline[..self.len]
            .iter()
            .flatten()
            .chain(&self.overflow)
        {
            if let Err(error) = poller.notify() {
                tracing::debug!(%error, "unable to wake WebRTC session");
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct WebRtc {
    live: Publisher,
    recording_demand: Option<RecordingDemand>,
}

fn try_reserve_bytes(counter: &AtomicUsize, bytes: usize, maximum: usize) -> bool {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        let Some(next) = current.checked_add(bytes) else {
            return false;
        };
        if next > maximum {
            return false;
        }
        match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

impl WebRtc {
    pub fn remove_live_audio(&self, ip: IpAddr) {
        let timing = self
            .live
            .inner
            .live_timing
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&ip);
        if let Some(timing) = timing {
            timing.reset();
        }
    }

    pub fn configure_live_audio(
        &self,
        ip: IpAddr,
        settings: keeppeek_media_core::recorded_audio::LiveAudioSettings,
    ) {
        self.live.inner.camera_timing(ip).configure(settings);
    }

    pub fn new() -> Self {
        let webrtc = Self::default();
        let weak = Arc::downgrade(&webrtc.live.inner);
        webrtc.live.inner.live_metadata.set_notifier(move |ip| {
            if let Some(inner) = weak.upgrade() {
                inner.broadcast_live_metadata(ip);
            }
        });
        webrtc
    }

    pub fn live_metadata(&self) -> stream_metadata::LiveMetadataStore {
        self.live.inner.live_metadata.clone()
    }

    pub fn set_privacy_registry(&self, privacy: Arc<PrivacyRegistry>) {
        self.live.set_privacy_registry(privacy);
    }

    /// Returns an in-RAM cached preview keyframe (sub-stream preferred) for instant bootstrap
    /// rendering without decoding or waking sleeping cameras. Respects active privacy permits.
    pub fn cached_preview_keyframe(&self, camera_ip: IpAddr) -> Option<CachedPreviewKeyframe> {
        self.live.cached_preview_keyframe(camera_ip)
    }

    pub fn arm_talkback(&self, session_id: SessionId, source_ids: &[String]) -> bool {
        self.live.arm_talkback(session_id, source_ids)
    }

    pub fn disarm_talkback(&self, session_id: SessionId) {
        self.live.disarm_talkback(session_id);
    }

    pub fn set_control_handler(&self, handler: Weak<dyn ControlRequestHandler>) {
        *self
            .live
            .inner
            .control_handler
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handler);
    }

    pub fn refresh_camera_capabilities(&self, source_id: &str) {
        self.live.inner.refresh_camera_capabilities(source_id);
    }

    pub fn has_api_session(&self, session_id: SessionId) -> bool {
        self.live.inner.sessions.contains_api(session_id)
    }

    pub fn enqueue_api_data(
        &self,
        session_id: SessionId,
        message: OutboundDataMessage,
        cancelled: Arc<AtomicBool>,
    ) -> anyhow::Result<()> {
        self.enqueue_api_data_with_deadline(session_id, message, cancelled, None)
    }

    pub fn enqueue_api_data_with_deadline(
        &self,
        session_id: SessionId,
        message: OutboundDataMessage,
        cancelled: Arc<AtomicBool>,
        deadline: Option<Instant>,
    ) -> anyhow::Result<()> {
        let control = self
            .live
            .inner
            .sessions
            .api_control(session_id)
            .ok_or_else(|| anyhow::anyhow!("API WebRTC session is unavailable"))?;
        let command = ApiSessionCommand::Data {
            message: Box::new(message),
            lifetime: ApiDataLifetime {
                cancelled,
                deadline,
            },
        };
        if let Some(deadline) = deadline {
            control
                .data_tx
                .send_deadline(command, deadline)
                .map_err(|_| {
                    anyhow::anyhow!("API WebRTC session data queue closed or timed out")
                })?;
        } else {
            control
                .data_tx
                .send(command)
                .map_err(|_| anyhow::anyhow!("API WebRTC session data queue is closed"))?;
        }
        control.poller.notify()?;
        Ok(())
    }

    pub fn complete_api_data_group(
        &self,
        session_id: SessionId,
        group: String,
        completion: PostSendAction,
    ) -> anyhow::Result<()> {
        let completion = ApiDataCompletion::new(completion);
        let control = self
            .live
            .inner
            .sessions
            .api_control(session_id)
            .ok_or_else(|| anyhow::anyhow!("API WebRTC session is unavailable"))?;
        control
            .data_tx
            .send(ApiSessionCommand::Complete { group, completion })
            .map_err(|_| anyhow::anyhow!("API WebRTC session data queue is closed"))?;
        control.poller.notify()?;
        Ok(())
    }

    pub fn try_enqueue_api_notification(
        &self,
        session_id: SessionId,
        notification: keeppeek_proto::Notification,
    ) -> anyhow::Result<bool> {
        let control = self
            .live
            .inner
            .sessions
            .api_control(session_id)
            .ok_or_else(|| anyhow::anyhow!("API WebRTC session is unavailable"))?;
        let command = if matches!(
            notification.event,
            Some(keeppeek_proto::notification::Event::InitialCapabilities(_))
        ) {
            ApiSessionCommand::Capabilities {
                notification: Box::new(notification),
                control: Arc::downgrade(&control),
            }
        } else {
            ApiSessionCommand::Notification(Box::new(notification))
        };
        match control.data_tx.try_send(command) {
            Ok(()) => {
                if let Err(error) = control.poller.notify() {
                    control.close();
                    return Err(error.into());
                }
                Ok(true)
            }
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => {
                Err(anyhow::anyhow!("API WebRTC session data queue is closed"))
            }
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn stage_test_api_session(
        &self,
        session_id: SessionId,
        capacity: usize,
    ) -> TestApiSessionNotifications {
        let (data_tx, data_rx) = crossbeam_channel::bounded(capacity.max(1));
        let control = Arc::new(ApiSessionControl {
            session_id,
            inner: self.live.inner.clone(),
            recording_demand: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        });
        self.live.inner.sessions.insert_api(session_id, control);
        TestApiSessionNotifications(data_rx)
    }

    pub fn try_enqueue_api_event(
        &self,
        session_id: SessionId,
        delivery: OutboundEventDelivery,
    ) -> anyhow::Result<bool> {
        if !delivery.guard.is_active() {
            return Ok(true);
        }
        let control = self
            .live
            .inner
            .sessions
            .api_control(session_id)
            .ok_or_else(|| {
                self.live
                    .inner
                    .event_delivery_drops
                    .fetch_add(1, Ordering::Relaxed);
                anyhow::anyhow!("API WebRTC session is unavailable")
            })?;
        let reserved_bytes = delivery
            .event
            .encoded_len()
            .checked_add(
                delivery
                    .attachment_bytes
                    .as_ref()
                    .map_or(0, |bytes| bytes.len()),
            )
            .and_then(|bytes| {
                delivery
                    .additional_attachments
                    .iter()
                    .try_fold(bytes, |total, (_, bytes)| total.checked_add(bytes.len()))
            })
            .ok_or_else(|| {
                self.live
                    .inner
                    .event_delivery_drops
                    .fetch_add(1, Ordering::Relaxed);
                control.close();
                anyhow::anyhow!("live event queue byte count overflowed")
            })?;
        if !try_reserve_bytes(
            &control.pending_event_bytes,
            reserved_bytes,
            API_PENDING_EVENT_MAX_BYTES,
        ) {
            self.live
                .inner
                .event_delivery_drops
                .fetch_add(1, Ordering::Relaxed);
            control.close();
            return Ok(false);
        }
        if !try_reserve_bytes(&control.pending_event_count, 1, API_DATA_QUEUE_CAPACITY) {
            control
                .pending_event_bytes
                .fetch_sub(reserved_bytes, Ordering::AcqRel);
            self.live
                .inner
                .event_delivery_drops
                .fetch_add(1, Ordering::Relaxed);
            control.close();
            return Ok(false);
        }
        self.live
            .inner
            .event_delivery_pending_bytes_high_water
            .fetch_max(
                control.pending_event_bytes.load(Ordering::Acquire),
                Ordering::Relaxed,
            );
        let pending_count = control.pending_event_count.load(Ordering::Acquire);
        match control.data_tx.try_send(ApiSessionCommand::Event {
            delivery: Box::new(delivery),
            reservation: PendingEventReservation {
                bytes: reserved_bytes,
                pending_bytes: control.pending_event_bytes.clone(),
                pending_count: control.pending_event_count.clone(),
            },
            control: Arc::downgrade(&control),
        }) {
            Ok(()) => {
                self.live
                    .inner
                    .event_deliveries_queued
                    .fetch_add(1, Ordering::Relaxed);
                self.live
                    .inner
                    .event_delivery_queue_high_water
                    .fetch_max(pending_count, Ordering::Relaxed);
                if let Err(error) = control.poller.notify() {
                    self.live
                        .inner
                        .event_delivery_drops
                        .fetch_add(1, Ordering::Relaxed);
                    control.close();
                    return Err(error.into());
                }
                Ok(true)
            }
            Err(TrySendError::Full(command)) => {
                drop(command);
                self.live
                    .inner
                    .event_delivery_drops
                    .fetch_add(1, Ordering::Relaxed);
                control.close();
                Ok(false)
            }
            Err(TrySendError::Disconnected(command)) => {
                drop(command);
                self.live
                    .inner
                    .event_delivery_drops
                    .fetch_add(1, Ordering::Relaxed);
                control.close();
                Err(anyhow::anyhow!("API WebRTC session data queue is closed"))
            }
        }
    }

    pub fn api_event_queue_metrics_snapshot(&self) -> ApiEventQueueMetricsSnapshot {
        let controls = self.live.inner.sessions.api_controls();
        ApiEventQueueMetricsSnapshot {
            sessions_active: controls.len() as u64,
            queue_depth: controls
                .iter()
                .map(|control| control.pending_event_count.load(Ordering::Relaxed) as u64)
                .sum(),
            queue_depth_high_water: self
                .live
                .inner
                .event_delivery_queue_high_water
                .load(Ordering::Relaxed) as u64,
            pending_bytes: controls
                .iter()
                .map(|control| control.pending_event_bytes.load(Ordering::Relaxed) as u64)
                .sum(),
            pending_bytes_high_water: self
                .live
                .inner
                .event_delivery_pending_bytes_high_water
                .load(Ordering::Relaxed) as u64,
            deliveries_queued: self
                .live
                .inner
                .event_deliveries_queued
                .load(Ordering::Relaxed),
            delivery_drops: self.live.inner.event_delivery_drops.load(Ordering::Relaxed),
        }
    }

    pub fn prepare_api_offer(&self, offer: SdpOffer) -> anyhow::Result<PreparedApiSession> {
        self.live.inner.sessions.reap_finished();
        let mux = self.live.inner.ensure_udp_mux()?;
        let external_addr = self.live.inner.external_candidate_addr(mux.local_port());
        let (io, channels) = accept_api_session(offer, mux, external_addr)?;
        let session_id = next_session_id(&self.live.inner);
        let shutdown = Arc::new(AtomicBool::new(false));
        let (data_tx, data_rx) = bounded(API_DATA_QUEUE_CAPACITY);
        let control = Arc::new(ApiSessionControl {
            session_id,
            inner: self.live.inner.clone(),
            recording_demand: self.recording_demand.clone(),
            poller: io.socket.poller().clone(),
            shutdown: shutdown.clone(),
            completion: SessionCompletion::default(),
            control_handler: self.live.inner.control_handler.clone(),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        });
        Ok(PreparedApiSession {
            inner: self.live.inner.clone(),
            session_id,
            io: Some(io),
            channels,
            control,
            shutdown,
            data_rx: Some(data_rx),
            registered: false,
        })
    }

    pub fn prepare_relayed_api_offer(
        &self,
        offer: SdpOffer,
        ice_servers: &[interactive_ice::IceServerConfig],
        candidate_sink: interactive_ice::IceCandidateSink,
        allow_private_turn_for_tests: bool,
    ) -> anyhow::Result<PreparedApiSession> {
        self.live.inner.sessions.reap_finished();
        let mux = self.live.inner.ensure_udp_mux()?;
        let external_addr = self.live.inner.external_candidate_addr(mux.local_port());
        let (io, channels) = accept_relayed_api_session(
            offer,
            mux,
            external_addr,
            ice_servers,
            candidate_sink,
            allow_private_turn_for_tests,
        )?;
        let session_id = next_session_id(&self.live.inner);
        let shutdown = Arc::new(AtomicBool::new(false));
        let (data_tx, data_rx) = bounded(API_DATA_QUEUE_CAPACITY);
        let control = Arc::new(ApiSessionControl {
            session_id,
            inner: self.live.inner.clone(),
            recording_demand: self.recording_demand.clone(),
            poller: io.socket.poller().clone(),
            shutdown: shutdown.clone(),
            completion: SessionCompletion::default(),
            control_handler: self.live.inner.control_handler.clone(),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        });
        Ok(PreparedApiSession {
            inner: self.live.inner.clone(),
            session_id,
            io: Some(io),
            channels,
            control,
            shutdown,
            data_rx: Some(data_rx),
            registered: false,
        })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn accept_api_offer(&self, offer: SdpOffer) -> anyhow::Result<Session> {
        let prepared = self.prepare_api_offer(offer)?;
        let id = prepared.id();
        let answer = prepared.start()?;
        Ok(Session { id, answer })
    }

    pub fn add_remote_candidate(&self, session_id: SessionId, candidate: Candidate) -> bool {
        self.live
            .inner
            .sessions
            .get_api(session_id)
            .is_some_and(|control| control.add_remote_candidate(candidate))
    }

    pub fn end_remote_candidates(&self, session_id: SessionId) -> bool {
        self.live
            .inner
            .sessions
            .get_api(session_id)
            .is_some_and(|control| control.end_remote_candidates())
    }

    pub fn close_api_session(&self, session_id: SessionId) -> bool {
        self.live.inner.sessions.reap_finished();
        let control = self.live.inner.sessions.remove_api(session_id);
        let Some(control) = control else {
            return false;
        };
        control.close();
        if !control.wait_for_finish() {
            tracing::warn!(%session_id, "API WebRTC session did not finish before close timeout");
        } else {
            self.live.inner.sessions.join_thread(session_id);
        }
        self.live.inner.sessions.reap_finished();
        true
    }

    pub fn request_api_session_close(&self, session_id: SessionId) -> bool {
        self.live.inner.sessions.reap_finished();
        let control = self.live.inner.sessions.remove_api(session_id);
        let Some(control) = control else {
            return false;
        };
        control.close();
        true
    }

    pub fn active_api_session_ids(&self) -> HashSet<SessionId> {
        self.live.inner.sessions.reap_finished();
        self.live.inner.sessions.active_api_ids()
    }

    pub fn live(&self) -> Publisher {
        self.live.clone()
    }

    pub fn live_video_sources(&self, camera_ip: IpAddr) -> Vec<LiveVideoSourceCapability> {
        let sources = self
            .live
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        [StreamKind::Main, StreamKind::Sub]
            .into_iter()
            .filter_map(|stream| {
                let source = sources.get(&Source { camera_ip, stream })?;
                let keyframe = source.keyframe.as_ref()?;
                let codec = match keyframe.codec {
                    VideoCodec::H264 => "h264",
                    VideoCodec::H265 => "h265",
                };
                let (width, height, decoder_config) =
                    live_video_decoder_config(keyframe).unwrap_or_else(|| (0, 0, Vec::new()));
                Some(LiveVideoSourceCapability {
                    stream,
                    codec,
                    width,
                    height,
                    decoder_config,
                })
            })
            .collect()
    }

    pub fn live_audio_sources(&self, camera_ip: IpAddr) -> Vec<LiveAudioSourceCapability> {
        self.live
            .inner
            .audio_capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(source, _)| source.camera_ip == camera_ip)
            .map(|(_, capability)| capability.clone())
            .collect()
    }

    pub fn camera_generation(&self, camera_ip: IpAddr) -> u64 {
        self.live
            .inner
            .camera_generations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&camera_ip)
            .copied()
            .unwrap_or_default()
    }

    pub fn with_recording_demand(recording_demand: RecordingDemand) -> Self {
        Self {
            live: Publisher::default(),
            recording_demand: Some(recording_demand),
        }
    }

    /// Creates a WebRTC manager with recording demand and eager UDP mux / NAT mapping setup.
    pub fn with_recording_demand_and_network(
        recording_demand: RecordingDemand,
        network: WebRtcNetworkConfig,
    ) -> Self {
        let webrtc = Self::with_recording_demand(recording_demand);
        webrtc.configure_network(network);
        webrtc
    }

    /// Binds the shared multiplexed UDP socket and starts router NAT mapping when enabled.
    pub fn configure_network(&self, network: WebRtcNetworkConfig) {
        *self
            .live
            .inner
            .public_ip
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = network.public_ip;

        let mux = match udp_mux::UdpMux::bind(network.udp_port) {
            Ok(mux) => mux,
            Err(error) if network.udp_port != 0 => {
                tracing::warn!(
                    requested_port = network.udp_port,
                    %error,
                    "failed to bind configured WebRTC UDP port. Falling back to an ephemeral port."
                );
                match udp_mux::UdpMux::bind(0) {
                    Ok(mux) => mux,
                    Err(fallback_error) => {
                        tracing::error!(
                            error = %fallback_error,
                            "failed to bind fallback WebRTC UDP mux socket"
                        );
                        return;
                    }
                }
            }
            Err(error) => {
                tracing::error!(%error, "failed to bind WebRTC UDP mux socket");
                return;
            }
        };
        let bound_port = mux.local_port();
        tracing::info!(
            udp_port = bound_port,
            nat_mapping = network.nat_mapping,
            public_ip = ?network.public_ip,
            "bound shared WebRTC UDP port"
        );
        {
            let mut slot = self
                .live
                .inner
                .udp_mux
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(old) = slot.replace(mux) {
                old.shutdown();
            }
        }
        self.set_nat_mapping_enabled(network.nat_mapping);
    }

    /// Starts or stops background router NAT mapping on the already-bound shared UDP port.
    ///
    /// Leaves the multiplexed UDP socket and active sessions untouched.
    pub fn set_nat_mapping_enabled(&self, enabled: bool) {
        let existing = {
            let mut mapper_slot = self
                .live
                .inner
                .nat_mapper
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if enabled && mapper_slot.is_some() {
                return;
            }
            mapper_slot.take()
        };
        if let Some(old) = existing {
            old.shutdown();
        }
        if !enabled {
            return;
        }
        let Ok(mux) = self.live.inner.ensure_udp_mux() else {
            tracing::warn!("unable to initialize shared WebRTC UDP port for NAT mapping");
            return;
        };
        let bound_port = mux.local_port();
        match nat_mapping::NatMappingService::start(
            bound_port,
            Arc::clone(&self.live.inner.mapped_external_addr),
        ) {
            Ok(service) => {
                let mut mapper_slot = self
                    .live
                    .inner
                    .nat_mapper
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *mapper_slot = Some(service);
            }
            Err(error) => {
                tracing::warn!(%error, "failed to start WebRTC NAT mapping service");
            }
        }
    }

    /// Returns the currently bound shared WebRTC UDP port, if initialized.
    #[must_use]
    pub fn bound_udp_port(&self) -> Option<u16> {
        self.live
            .inner
            .udp_mux
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|mux| mux.local_port())
    }

    /// Returns the active NAT-mapped external UDP endpoint, if discovered.
    #[must_use]
    pub fn mapped_external_addr(&self) -> Option<SocketAddr> {
        *self
            .live
            .inner
            .mapped_external_addr
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn accept_offer(&self, source: Source, offer: SdpOffer) -> anyhow::Result<SdpAnswer> {
        self.accept_offer_inner(source, None, offer)
    }

    pub fn accept_offer_for_recording(
        &self,
        source: Source,
        recording_stream_id: &str,
        offer: SdpOffer,
    ) -> anyhow::Result<SdpAnswer> {
        let demand_guard = self
            .recording_demand
            .as_ref()
            .map(|demand| demand.acquire(recording_stream_id));
        self.accept_offer_inner(source, demand_guard, offer)
    }

    pub fn health_snapshot(&self) -> WebRtcHealth {
        self.live.inner.sessions.reap_finished();
        let api_controls = self.live.inner.sessions.api_controls();
        let api_session_ids: HashSet<SessionId> = api_controls
            .iter()
            .map(|control| control.session_id)
            .collect();
        let mut session_estimates: HashMap<SessionId, u64> = api_controls
            .iter()
            .filter_map(|control| {
                control
                    .transport_estimate()
                    .map(|bps| (control.session_id, bps))
            })
            .collect();
        let now = Instant::now();
        let summary = self.collect_health_sources(now, &api_session_ids, &mut session_estimates);
        let mut session_queues = summary.session_queues;
        session_queues.sort_unstable_by_key(|queue| (queue.session_id.0, queue.track_id.clone()));
        let queued_frames = session_queues.iter().map(|queue| queue.depth).sum();
        let queue_depth_max = session_queues
            .iter()
            .map(|queue| queue.depth)
            .max()
            .unwrap_or(0);

        let adaptive_sessions = summary.adaptive_session_ids.len();
        let multi_track_sessions = api_session_ids.len();
        let multi_tracks = session_queues
            .iter()
            .filter(|queue| queue.track_id.is_some() && api_session_ids.contains(&queue.session_id))
            .count();
        let non_fixed_sessions = summary.adaptive_session_ids.union(&api_session_ids).count();
        let active_sessions = summary.session_ids.union(&api_session_ids).count();
        let estimated_bitrate_min_bps = session_estimates.values().copied().min();
        let estimated_bitrate_max_bps = session_estimates.values().copied().max();
        let estimated_bitrate_avg_bps = (!session_estimates.is_empty()).then(|| {
            let sum: u128 = session_estimates.values().copied().map(u128::from).sum();
            let avg = sum / session_estimates.len() as u128;
            u64::try_from(avg).unwrap_or(u64::MAX)
        });

        WebRtcHealth {
            active_sessions,
            adaptive_sessions,
            multi_track_sessions,
            multi_tracks,
            fixed_sessions: active_sessions.saturating_sub(non_fixed_sessions),
            active_main: summary.active_main,
            active_sub: summary.active_sub,
            requested_auto: summary.requested_auto,
            requested_high: summary.requested_high,
            requested_low: summary.requested_low,
            estimated_bitrate_min_bps,
            estimated_bitrate_avg_bps,
            estimated_bitrate_max_bps,
            source_bitrate_bps: summary.source_bitrate_bps,
            published_frames: self.live.inner.published_frames.load(Ordering::Relaxed),
            published_bytes: self.live.inner.published_bytes.load(Ordering::Relaxed),
            delivered_frames: self.live.inner.delivered_frames.load(Ordering::Relaxed),
            written_frames: self.live.inner.written_frames.load(Ordering::Relaxed),
            queue_capacity: FRAME_QUEUE_CAPACITY,
            queued_frames,
            queue_depth_max,
            queue_high_water: self.live.inner.queue_high_water.load(Ordering::Relaxed),
            queue_drops: self.live.inner.queue_drops.load(Ordering::Relaxed),
            queue_discarded_frames: self
                .live
                .inner
                .queue_discarded_frames
                .load(Ordering::Relaxed),
            queue_recovery_drops: self.live.inner.queue_recovery_drops.load(Ordering::Relaxed),
            session_queues,
            sources: summary.sources,
        }
    }

    fn collect_health_sources(
        &self,
        now: Instant,
        api_session_ids: &HashSet<SessionId>,
        session_estimates: &mut HashMap<SessionId, u64>,
    ) -> HealthSourcesSummary {
        let source_states = self
            .live
            .inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut session_ids = HashSet::new();
        let mut adaptive_session_ids = HashSet::new();
        let mut queue_ids = HashSet::new();
        let mut active_main = 0;
        let mut active_sub = 0;
        let mut requested_auto = 0;
        let mut requested_high = 0;
        let mut requested_low = 0;
        let mut source_bitrate_bps = 0u64;
        let mut session_queues = Vec::new();
        let mut sources = source_states
            .iter()
            .map(|(source, state)| {
                for subscriber in &state.subscribers {
                    session_ids.insert(subscriber.id);
                    if queue_ids.insert((subscriber.id, subscriber.track_id.clone())) {
                        if let Some(control) = subscriber.control.as_ref() {
                            adaptive_session_ids.insert(subscriber.id);
                            match StreamQuality::from_u8(
                                control.requested_quality.load(Ordering::Acquire),
                            ) {
                                StreamQuality::Auto => requested_auto += 1,
                                StreamQuality::High => requested_high += 1,
                                StreamQuality::Low | StreamQuality::KeyframeOnly => {
                                    requested_low += 1;
                                }
                            }
                            if !api_session_ids.contains(&subscriber.id)
                                && control.has_estimated_bitrate.load(Ordering::Acquire)
                            {
                                session_estimates.entry(subscriber.id).or_insert_with(|| {
                                    control.estimated_bitrate_bps.load(Ordering::Acquire)
                                });
                            }
                        }
                        session_queues.push(WebRtcSessionQueueHealth {
                            session_id: subscriber.id,
                            track_id: subscriber.track_id.clone(),
                            camera_ip: source.camera_ip,
                            stream: source.stream,
                            depth: subscriber.tx.len(),
                            high_water: subscriber.queue_stats.high_water.load(Ordering::Relaxed),
                            written_frames: subscriber
                                .queue_stats
                                .written_frames
                                .load(Ordering::Relaxed),
                            full_drops: subscriber.queue_stats.full_drops.load(Ordering::Relaxed),
                            discarded_frames: subscriber
                                .queue_stats
                                .discarded_frames
                                .load(Ordering::Relaxed),
                            recovery_drops: subscriber
                                .queue_stats
                                .recovery_drops
                                .load(Ordering::Relaxed),
                        });
                    }
                }
                match source.stream {
                    StreamKind::Main => active_main += state.subscribers.len(),
                    StreamKind::Sub => active_sub += state.subscribers.len(),
                }
                let bitrate_bps = state.bitrate.estimate_bps();
                source_bitrate_bps = source_bitrate_bps.saturating_add(bitrate_bps.unwrap_or(0));
                WebRtcSourceHealth {
                    live_audio: self
                        .live
                        .inner
                        .camera_timing(source.camera_ip)
                        .report(source.stream, None),
                    camera_ip: source.camera_ip,
                    stream: source.stream,
                    subscribers: state.subscribers.len(),
                    bitrate_bps,
                    has_keyframe: state.keyframe.is_some(),
                    keyframe_age_ms: state.keyframe.as_ref().map(|frame| {
                        now.saturating_duration_since(frame.received_at)
                            .as_millis()
                            .try_into()
                            .unwrap_or(u64::MAX)
                    }),
                }
            })
            .collect::<Vec<_>>();
        sources.sort_unstable_by_key(|source| (source.camera_ip, source.stream.to_string()));
        HealthSourcesSummary {
            sources,
            session_ids,
            adaptive_session_ids,
            active_main,
            active_sub,
            requested_auto,
            requested_high,
            requested_low,
            source_bitrate_bps,
            session_queues,
        }
    }

    fn accept_offer_inner(
        &self,
        source: Source,
        demand_guard: Option<RecordingDemandGuard>,
        offer: SdpOffer,
    ) -> anyhow::Result<SdpAnswer> {
        self.live.inner.sessions.reap_finished();
        let mux = self.live.inner.ensure_udp_mux()?;
        let external_addr = self.live.inner.external_candidate_addr(mux.local_port());
        let SessionIo {
            rtc,
            socket,
            answer,
            interactive_ice: _,
        } = accept_session(offer, mux, external_addr)?;
        let (tx, rx) = bounded(FRAME_QUEUE_CAPACITY);
        let latest_keyframe = Arc::new(Mutex::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));
        let session_id = next_session_id(&self.live.inner);
        let sender = SessionSender {
            id: session_id,
            track_id: None,
            tx,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: self.live.inner.queue_high_water.clone(),
            latest_keyframe,
            control: None,
            poller: socket.poller().clone(),
            shutdown: shutdown.clone(),
        };

        let subscription =
            SourceSubscription::fixed(self.live.inner.clone(), sender, source, demand_guard);

        let thread_name = format!(
            "webrtc-{}-{}",
            subscription.active_source.camera_ip, subscription.active_source.stream
        );
        let thread = match std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                if let Err(error) = run_session(rtc, socket, rx, subscription, shutdown) {
                    tracing::debug!(%error, "WebRTC session stopped with error");
                }
            }) {
            Ok(thread) => thread,
            Err(error) => {
                self.live.inner.sessions.release_id(session_id);
                return Err(error.into());
            }
        };
        self.live.inner.sessions.push_thread(session_id, thread);

        Ok(answer)
    }

    pub fn shutdown(&self) {
        let api_controls = self.live.inner.sessions.api_controls();
        for control in api_controls {
            control.close();
        }
        let senders = {
            let mut sources = self
                .live
                .inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            sources
                .values_mut()
                .flat_map(|state| state.subscribers.drain(..))
                .collect::<Vec<_>>()
        };
        for sender in senders {
            sender.shutdown.store(true, Ordering::Release);
            if let Err(error) = sender.poller.notify() {
                tracing::debug!(%error, "unable to wake WebRTC session for shutdown");
            }
        }

        self.live.inner.sessions.join_all_threads();
        self.live.inner.sessions.clear_api();
        let mapper = self
            .live
            .inner
            .nat_mapper
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mapper) = mapper {
            mapper.shutdown();
        }
        let mux = self
            .live
            .inner
            .udp_mux
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mux) = mux {
            mux.shutdown();
        }
    }
}

impl Inner {
    fn ensure_udp_mux(&self) -> anyhow::Result<Arc<udp_mux::UdpMux>> {
        let mut slot = self
            .udp_mux
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(existing) = slot.as_ref() {
            return Ok(Arc::clone(existing));
        }
        let mux = udp_mux::UdpMux::bind(0)?;
        *slot = Some(Arc::clone(&mux));
        Ok(mux)
    }

    fn external_candidate_addr(&self, local_port: u16) -> Option<SocketAddr> {
        let mapped = *self
            .mapped_external_addr
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let public_ip = *self
            .public_ip
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(ip) = public_ip {
            let port = mapped.map_or(local_port, |addr| addr.port());
            return Some(SocketAddr::new(IpAddr::V4(ip), port));
        }
        mapped
    }
}

fn live_video_decoder_config(frame: &MediaFrame) -> Option<(u32, u32, Vec<u8>)> {
    let parameters = match frame.codec {
        VideoCodec::H264 => {
            let (Some(sps), Some(pps)) = nal::extract_h264_sps_pps_slices(&frame.data.avcc) else {
                return None;
            };
            retina::codec::h264::parameters_from_sps_and_pps(
                sps,
                pps,
                retina::codec::h26x::Framing::FourByteLength,
            )
            .ok()?
        }
        VideoCodec::H265 => {
            let (Some(vps), Some(sps), Some(pps)) =
                nal::extract_h265_param_slices(&frame.data.avcc)
            else {
                return None;
            };
            retina::codec::h265::parameters_from_vps_sps_pps(
                vps,
                sps,
                pps,
                retina::codec::h26x::Framing::FourByteLength,
            )
            .ok()?
        }
    };
    let (width, height) = parameters.coded_pixel_dimensions();
    Some((width, height, parameters.extra_data().to_vec()))
}

pub(crate) struct PolledSocket {
    socket: UdpSocket,
    poller: Arc<Poller>,
    deleted: bool,
}

impl PolledSocket {
    pub(crate) fn register(
        socket: UdpSocket,
        poller: Arc<Poller>,
        key: usize,
    ) -> std::io::Result<Self> {
        let mode = if poller.supports_level() {
            PollMode::Level
        } else {
            PollMode::Oneshot
        };
        // SAFETY: `PolledSocket` owns `socket` and `poller` and removes `socket` in `delete()`
        // or `Drop` before `socket` is dropped.
        unsafe {
            poller.add_with_mode(&socket, PollEvent::readable(key), mode)?;
        }
        Ok(Self {
            socket,
            poller,
            deleted: false,
        })
    }

    pub(crate) const fn socket(&self) -> &UdpSocket {
        &self.socket
    }

    pub(crate) fn delete(mut self) -> std::io::Result<()> {
        self.deleted = true;
        self.poller.delete(&self.socket)
    }
}

impl Drop for PolledSocket {
    fn drop(&mut self) {
        if !self.deleted {
            let _ = self.poller.delete(&self.socket);
        }
    }
}

struct SessionIo {
    rtc: Rtc,
    socket: udp_mux::MuxSession,
    answer: SdpAnswer,
    interactive_ice: Option<interactive_ice::InteractiveIceRuntime>,
}

const WEBRTC_UDP_SOCKET_BUFFER_BYTES: usize = 1024 * 1024;

pub(crate) fn configure_webrtc_udp_socket(socket: &UdpSocket) -> std::io::Result<()> {
    socket.set_nonblocking(true)?;
    let sock_ref = socket2::SockRef::from(socket);
    // Best-effort buffer sizing absorbs 4K IDR bursts; OS rmem_max/wmem_max may clamp.
    let _ = sock_ref.set_send_buffer_size(WEBRTC_UDP_SOCKET_BUFFER_BYTES);
    let _ = sock_ref.set_recv_buffer_size(WEBRTC_UDP_SOCKET_BUFFER_BYTES);
    Ok(())
}

fn add_local_candidates(
    rtc: &mut Rtc,
    port: u16,
    ice_lite: bool,
    external_addr: Option<SocketAddr>,
    candidate_sink: Option<&interactive_ice::IceCandidateSink>,
) -> anyhow::Result<SocketAddr> {
    let mut local_base_addr: Option<SocketAddr> = None;
    for ip in candidate_addresses() {
        let addr = SocketAddr::new(IpAddr::V4(ip), port);
        if local_base_addr.is_none() {
            local_base_addr = Some(addr);
        }
        let candidate = Candidate::host(addr, "udp")?;
        if rtc.add_local_candidate(candidate.clone()).is_some()
            && let Some(sink) = candidate_sink
        {
            sink(Some(candidate));
        }
    }
    let base_addr =
        local_base_addr.unwrap_or_else(|| SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port));
    if let Some(ext) = external_addr {
        // RFC 8445 ICE-lite accepts only host candidates. Full ICE uses server-reflexive.
        let candidate = if ice_lite {
            Candidate::host(ext, "udp")
        } else {
            Candidate::server_reflexive(ext, base_addr, "udp")
        };
        if let Ok(candidate) = candidate
            && rtc.add_local_candidate(candidate.clone()).is_some()
            && let Some(sink) = candidate_sink
        {
            sink(Some(candidate));
        }
    }
    Ok(base_addr)
}

fn accept_session(
    offer: SdpOffer,
    mux: Arc<udp_mux::UdpMux>,
    external_addr: Option<SocketAddr>,
) -> anyhow::Result<SessionIo> {
    let port = mux.local_port();
    let mut rtc = rtc_config().build(Instant::now());
    let _ = add_local_candidates(&mut rtc, port, false, external_addr, None)?;
    let answer = rtc.sdp_api().accept_offer(offer)?;
    let (local_ufrag, local_pwd) = udp_mux::extract_sdp_ice_credentials(&answer.to_sdp_string())
        .ok_or_else(|| anyhow::anyhow!("SDP answer missing a=ice-ufrag or a=ice-pwd"))?;
    let poller = Arc::new(Poller::new()?);
    let socket = mux.register_session(local_ufrag, local_pwd, poller);
    Ok(SessionIo {
        rtc,
        socket,
        answer,
        interactive_ice: None,
    })
}

fn accept_api_session(
    offer: SdpOffer,
    mux: Arc<udp_mux::UdpMux>,
    external_addr: Option<SocketAddr>,
) -> anyhow::Result<(SessionIo, SessionChannels)> {
    let offer = filter_talkback_offer_to_g711(offer);
    let port = mux.local_port();
    let mut rtc = rtc_config().set_ice_lite(true).build(Instant::now());
    let channels = configure_session_channels(&mut rtc);
    let _ = add_local_candidates(&mut rtc, port, true, external_addr, None)?;
    let answer = rtc.sdp_api().accept_offer(offer)?;
    let (local_ufrag, local_pwd) = udp_mux::extract_sdp_ice_credentials(&answer.to_sdp_string())
        .ok_or_else(|| anyhow::anyhow!("SDP answer missing a=ice-ufrag or a=ice-pwd"))?;
    let poller = Arc::new(Poller::new()?);
    let socket = mux.register_session(local_ufrag, local_pwd, poller);
    Ok((
        SessionIo {
            rtc,
            socket,
            answer,
            interactive_ice: None,
        },
        channels,
    ))
}

fn accept_relayed_api_session(
    offer: SdpOffer,
    mux: Arc<udp_mux::UdpMux>,
    external_addr: Option<SocketAddr>,
    ice_servers: &[interactive_ice::IceServerConfig],
    candidate_sink: interactive_ice::IceCandidateSink,
    allow_private_turn_for_tests: bool,
) -> anyhow::Result<(SessionIo, SessionChannels)> {
    let offer = filter_talkback_offer_to_g711(offer);
    let port = mux.local_port();
    let now = Instant::now();
    let mut rtc = rtc_config()
        .set_ice_lite(false)
        .set_mtu(interactive_ice::INTERACTIVE_ICE_MTU..=interactive_ice::INTERACTIVE_ICE_MTU)
        .build(now);
    let channels = configure_session_channels(&mut rtc);
    let local_base_addr =
        add_local_candidates(&mut rtc, port, false, external_addr, Some(&candidate_sink))?;
    let answer = rtc.sdp_api().accept_offer(offer)?;
    let (local_ufrag, local_pwd) = udp_mux::extract_sdp_ice_credentials(&answer.to_sdp_string())
        .ok_or_else(|| anyhow::anyhow!("SDP answer missing a=ice-ufrag or a=ice-pwd"))?;
    let poller = Arc::new(Poller::new()?);
    let socket = mux.register_session(local_ufrag, local_pwd, poller);
    let mut ice = interactive_ice::InteractiveIceRuntime::new(
        local_base_addr,
        external_addr,
        ice_servers,
        candidate_sink,
        allow_private_turn_for_tests,
        socket.poller(),
        now,
    );
    ice.flush_outputs(&socket, socket.poller());
    Ok((
        SessionIo {
            rtc,
            socket,
            answer,
            interactive_ice: Some(ice),
        },
        channels,
    ))
}

// Restrict client `sendonly` audio m-lines to G.711 before str0m answers so talkback
// negotiates PCMA/PCMU directly without server-side Opus transcoding, while `recvonly`
// downstream camera audio m-lines retain Opus.
fn filter_talkback_offer_to_g711(offer: SdpOffer) -> SdpOffer {
    let raw = offer.to_sdp_string();
    let lines: Vec<&str> = raw.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    let mut changed = false;
    let mut index = 0usize;
    while index < lines.len() {
        if !lines[index].starts_with("m=") {
            out.push(lines[index].to_owned());
            index += 1;
            continue;
        }
        let end = lines[index + 1..]
            .iter()
            .position(|line| line.starts_with("m="))
            .map_or(lines.len(), |offset| index + 1 + offset);
        let section = &lines[index..end];
        if let Some(rewritten) = rewrite_talkback_audio_section(section) {
            out.extend(rewritten);
            changed = true;
        } else {
            out.extend(section.iter().map(|line| (*line).to_owned()));
        }
        index = end;
    }
    if !changed {
        return offer;
    }
    let mut filtered = out.join("\r\n");
    filtered.push_str("\r\n");
    match SdpOffer::from_sdp_string(&filtered) {
        Ok(parsed) => parsed,
        Err(error) => {
            tracing::warn!(%error, "failed to re-parse G.711-filtered talkback SDP offer");
            offer
        }
    }
}

fn rewrite_talkback_audio_section(section: &[&str]) -> Option<Vec<String>> {
    let media_line = *section.first()?;
    if !media_line.starts_with("m=audio ") {
        return None;
    }
    let attrs = &section[1..];
    if !attrs.contains(&"a=sendonly") {
        return None;
    }
    let parts: Vec<&str> = media_line.split_ascii_whitespace().collect();
    if parts.len() < 4 {
        return None;
    }
    let offered_pts = &parts[3..];
    let kept_pts = collect_g711_payload_types(offered_pts, attrs);
    if kept_pts.is_empty() || kept_pts.as_slice() == offered_pts {
        return None;
    }
    let mut rewritten = Vec::with_capacity(section.len());
    rewritten.push(format!(
        "{} {} {} {}",
        parts[0],
        parts[1],
        parts[2],
        kept_pts.join(" ")
    ));
    for &line in attrs {
        if let Some(pt) = payload_type_attribute_pt(line)
            && pt != "*"
            && !kept_pts.contains(&pt)
        {
            continue;
        }
        rewritten.push(line.to_owned());
    }
    Some(rewritten)
}

fn collect_g711_payload_types<'a>(offered_pts: &[&'a str], attrs: &[&str]) -> Vec<&'a str> {
    let mut pcma = Vec::new();
    let mut pcmu = Vec::new();
    for &pt in offered_pts {
        match classify_g711_payload_type(pt, attrs) {
            Some(WebRtcAudioCodec::G711Alaw) => pcma.push(pt),
            Some(WebRtcAudioCodec::G711Ulaw) => pcmu.push(pt),
            _ => {}
        }
    }
    pcma.extend(pcmu);
    pcma
}

fn classify_g711_payload_type(pt: &str, attrs: &[&str]) -> Option<WebRtcAudioCodec> {
    for &line in attrs {
        let Some(rest) = line.strip_prefix("a=rtpmap:") else {
            continue;
        };
        let mut tokens = rest.split_ascii_whitespace();
        let Some(mapped_pt) = tokens.next() else {
            continue;
        };
        if mapped_pt != pt {
            continue;
        }
        let codec_spec = tokens.next()?;
        let mut parts = codec_spec.split('/');
        let encoding = parts.next()?;
        let clock = parts.next()?;
        let channels = parts.next();
        if clock != "8000" || !matches!(channels, None | Some("1")) {
            return None;
        }
        if encoding.eq_ignore_ascii_case("PCMA") {
            return Some(WebRtcAudioCodec::G711Alaw);
        }
        if encoding.eq_ignore_ascii_case("PCMU") {
            return Some(WebRtcAudioCodec::G711Ulaw);
        }
        return None;
    }
    match pt {
        "8" => Some(WebRtcAudioCodec::G711Alaw),
        "0" => Some(WebRtcAudioCodec::G711Ulaw),
        _ => None,
    }
}

fn payload_type_attribute_pt(line: &str) -> Option<&str> {
    let rest = line
        .strip_prefix("a=rtpmap:")
        .or_else(|| line.strip_prefix("a=fmtp:"))
        .or_else(|| line.strip_prefix("a=rtcp-fb:"))?;
    rest.split_ascii_whitespace().next()
}

fn next_session_id(inner: &Inner) -> SessionId {
    inner.sessions.reserve_id()
}

const fn initial_stream(has_sub_stream: bool) -> StreamKind {
    if has_sub_stream {
        StreamKind::Sub
    } else {
        StreamKind::Main
    }
}

const CACHED_DTLS_CERT_ROTATION: Duration = Duration::from_secs(12 * 60 * 60);

struct CachedDtlsIdentity {
    provider: Arc<str0m::crypto::CryptoProvider>,
    cert: Option<str0m::crypto::dtls::DtlsCert>,
    created_at: Instant,
}

/// Returns the default `str0m` crypto provider for the current platform.
pub fn default_crypto_provider() -> str0m::crypto::CryptoProvider {
    #[cfg(target_os = "macos")]
    {
        str0m_apple_crypto::default_provider()
    }
    #[cfg(not(target_os = "macos"))]
    {
        str0m::crypto::from_feature_flags()
    }
}

fn shared_dtls_identity() -> (
    Arc<str0m::crypto::CryptoProvider>,
    Option<str0m::crypto::dtls::DtlsCert>,
) {
    static IDENTITY: Mutex<Option<CachedDtlsIdentity>> = Mutex::new(None);
    let mut guard = IDENTITY
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    if let Some(cached) = guard.as_ref()
        && now.saturating_duration_since(cached.created_at) < CACHED_DTLS_CERT_ROTATION
    {
        return (Arc::clone(&cached.provider), cached.cert.clone());
    }

    let provider = Arc::new(default_crypto_provider());
    let cert = provider.dtls_provider.generate_certificate();
    *guard = Some(CachedDtlsIdentity {
        provider: Arc::clone(&provider),
        cert: cert.clone(),
        created_at: now,
    });
    (provider, cert)
}

fn rtc_config() -> RtcConfig {
    let (provider, cert) = shared_dtls_identity();
    let mut config = RtcConfig::new()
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
            motion::MOTION_EXTENSION_ID,
            Extension::with_serializer(
                motion::MOTION_EXTENSION_URI,
                motion::MotionExtensionSerializer,
            ),
        )
        .set_extension(
            dependency_descriptor::DD_EXTENSION_ID,
            Extension::with_serializer(
                dependency_descriptor::DD_EXTENSION_URI,
                dependency_descriptor::DependencyDescriptorSerializer,
            ),
        )
        .enable_bwe(Some(INITIAL_EGRESS_BITRATE));
    if let Some(cert) = cert {
        config = config.set_dtls_cert(cert);
    }
    // Chromium's FFmpeg H.264 decoder advertises High 4:4:4 Predictive (0xf4001f) instead of
    // High (0x64001f). Register it so 8-bit High-profile cameras negotiate without drops.
    config
        .codec_config()
        .add_h264(116.into(), Some(117.into()), true, 0xf4001f);
    config
}

const MAX_HOST_ICE_ADDRESSES: usize = 6;

fn candidate_addresses() -> Vec<Ipv4Addr> {
    let default_local = nat_mapping::detect_local_ipv4();
    let Ok(interfaces) = NetworkInterface::show() else {
        return default_local.map_or_else(
            || vec![Ipv4Addr::LOCALHOST],
            |ip| vec![ip, Ipv4Addr::LOCALHOST],
        );
    };
    select_host_ice_addresses_with_default(
        interfaces.iter().flat_map(|interface| {
            interface.addr.iter().filter_map(move |address| {
                let Addr::V4(address) = address else {
                    return None;
                };
                Some((interface.name.as_str(), interface.internal, address.ip))
            })
        }),
        default_local,
    )
}

#[cfg(test)]
fn select_host_ice_addresses<'a>(
    interfaces: impl IntoIterator<Item = (&'a str, bool, Ipv4Addr)>,
) -> Vec<Ipv4Addr> {
    select_host_ice_addresses_with_default(interfaces, None)
}

fn select_host_ice_addresses_with_default<'a>(
    interfaces: impl IntoIterator<Item = (&'a str, bool, Ipv4Addr)>,
    default_local: Option<Ipv4Addr>,
) -> Vec<Ipv4Addr> {
    // ponytail: Bound host ICE addresses to stay below is::Agent's 100-pair limit on multi-homed hosts.
    let mut best_tier: HashMap<Ipv4Addr, u8> = HashMap::from([(Ipv4Addr::LOCALHOST, 2)]);
    if let Some(ip) = default_local
        && usable_ipv4_ice_address(ip)
    {
        best_tier.insert(ip, 0);
    }
    for (name, internal, ip) in interfaces {
        if !usable_ipv4_ice_address(ip) {
            continue;
        }
        let tier = if default_local == Some(ip) {
            0
        } else {
            host_ice_tier(name, internal, ip)
        };
        best_tier
            .entry(ip)
            .and_modify(|existing| *existing = (*existing).min(tier))
            .or_insert(tier);
    }
    let mut ranked: Vec<(u8, Ipv4Addr)> =
        best_tier.into_iter().map(|(ip, tier)| (tier, ip)).collect();
    ranked.sort_unstable();
    ranked.truncate(MAX_HOST_ICE_ADDRESSES);
    ranked.into_iter().map(|(_, ip)| ip).collect()
}

fn host_ice_tier(name: &str, internal: bool, ip: Ipv4Addr) -> u8 {
    if ip == Ipv4Addr::LOCALHOST {
        return 2;
    }
    let is_cgnat = ip.octets()[0] == 100 && (ip.octets()[1] & 0b1100_0000) == 64;
    if internal || ip.is_loopback() || is_cgnat || is_virtual_interface_name(name) {
        return 4;
    }
    if ip.is_private() { 1 } else { 3 }
}

fn is_virtual_interface_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("br-")
        || lower.starts_with("virbr")
        || lower.starts_with("cni")
        || lower.starts_with("wg")
    {
        return true;
    }
    [
        "vethernet",
        "wsl",
        "hyper-v",
        "docker",
        "vmnet",
        "vbox",
        "virtual",
        "tailscale",
        "zerotier",
        "wireguard",
        "npcap",
        "loopback",
        "utun",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

const fn usable_ipv4_ice_address(address: Ipv4Addr) -> bool {
    !address.is_link_local()
        && !address.is_broadcast()
        && !address.is_multicast()
        && !address.is_unspecified()
}

fn run_session(
    mut rtc: Rtc,
    socket: udp_mux::MuxSession,
    rx: Receiver<SessionCommand>,
    mut subscription: SourceSubscription,
    shutdown: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let result = drive_session(
        &mut rtc,
        &socket,
        socket.poller(),
        &rx,
        &mut subscription,
        &shutdown,
    );
    let queue_stats = subscription.sender.queue_stats.clone();
    let inner = subscription.inner.clone();
    drop(subscription);
    let abandoned_frames = rx.try_iter().count() as u64;
    queue_stats
        .discarded_frames
        .fetch_add(abandoned_frames, Ordering::Relaxed);
    inner
        .queue_discarded_frames
        .fetch_add(abandoned_frames, Ordering::Relaxed);
    drop(socket);
    result
}

fn run_api_session(
    mut rtc: Rtc,
    socket: udp_mux::MuxSession,
    interactive_ice: Option<interactive_ice::InteractiveIceRuntime>,
    channels: SessionChannels,
    control: Arc<ApiSessionControl>,
    shutdown: Arc<AtomicBool>,
    data_rx: Receiver<ApiSessionCommand>,
) -> anyhow::Result<()> {
    let mut media = ApiMediaRuntime {
        interactive_ice,
        ..ApiMediaRuntime::default()
    };
    let (dispatch_tx, dispatch_rx) = bounded(MAX_BACKGROUND_CONTROL_DISPATCHES);
    let mut control_runtime = ApiControlRuntime {
        selection: Default::default(),
        dispatch_tx,
        dispatch_rx,
        control_output_ready: false,
        outbound: VecDeque::new(),
        outbound_bytes: 0,
        outbound_messages: 0,
        after_send: Vec::new(),
    };
    let deps = ApiSessionLoopDeps {
        channels,
        control: &control,
        shutdown: &shutdown,
        data_rx: &data_rx,
    };
    let result = drive_api_session(
        &mut rtc,
        &socket,
        socket.poller(),
        deps,
        &mut media,
        &mut control_runtime,
    );
    discard_api_session_commands(&data_rx);
    for track in media.tracks {
        let queue_stats = track.runtime.subscription.sender.queue_stats.clone();
        let inner = track.runtime.subscription.inner.clone();
        let abandoned_frames = track.runtime.rx.try_iter().count() as u64;
        queue_stats
            .discarded_frames
            .fetch_add(abandoned_frames, Ordering::Relaxed);
        inner
            .queue_discarded_frames
            .fetch_add(abandoned_frames, Ordering::Relaxed);
    }
    drop(socket);
    result
}

fn discard_api_session_commands(data_rx: &Receiver<ApiSessionCommand>) {
    while let Ok(command) = data_rx.try_recv() {
        drop(command);
    }
}

struct ApiSessionLoopDeps<'a> {
    channels: SessionChannels,
    control: &'a ApiSessionControl,
    shutdown: &'a AtomicBool,
    data_rx: &'a Receiver<ApiSessionCommand>,
}

fn drive_api_session(
    rtc: &mut Rtc,
    socket: &udp_mux::MuxSession,
    poller: &Poller,
    deps: ApiSessionLoopDeps<'_>,
    media: &mut ApiMediaRuntime,
    control_runtime: &mut ApiControlRuntime,
) -> anyhow::Result<()> {
    let mut events = Events::new();
    let mut peer_destinations = HashMap::new();
    let mut camera_batch_at = Instant::now();
    let mut transport = TransportState::starting(camera_batch_at);
    if deps.shutdown.load(Ordering::Acquire) {
        return Ok(());
    }
    let drain_target = ApiDrainTarget {
        socket,
        channels: deps.channels,
        control: deps.control,
    };
    let mut next_timeout = drain_api_outputs(
        rtc,
        drain_target,
        media,
        &mut transport,
        control_runtime,
        camera_batch_at,
    )?;

    loop {
        if deps.shutdown.load(Ordering::Acquire) {
            if let Some(ice) = media.interactive_ice.as_mut() {
                ice.shutdown(poller, Instant::now());
            }
            send_rtc_close_notify(rtc, socket, &media.permits);
            break;
        }
        let mut now = Instant::now();
        map_api_transport_end(transport.check_expired(now), &media.permits)?;
        drain_api_session_commands(deps.data_rx, media);
        if !media.pending_remote_candidates.is_empty() {
            for candidate in media.pending_remote_candidates.drain(..) {
                rtc.add_remote_candidate(candidate);
            }
            next_timeout = drain_api_outputs(
                rtc,
                drain_target,
                media,
                &mut transport,
                control_runtime,
                now,
            )?;
        }
        if drain_pending_control_dispatches(deps.control, control_runtime, media)? {
            next_timeout = drain_api_outputs(
                rtc,
                drain_target,
                media,
                &mut transport,
                control_runtime,
                now,
            )?;
            now = Instant::now();
        }
        let mut wrote_media = false;
        let mut applied_streams = Vec::new();
        let mut media_data_messages = Vec::new();
        let mut control_notifications = Vec::new();
        for track in &mut media.tracks {
            let result = drive_track_runtime(
                rtc,
                &mut track.runtime,
                transport.connected,
                now,
                &mut media.permits,
                Some(&deps.control.inner.live_metadata),
            )?;
            wrote_media |= result.wrote_media;
            media_data_messages.extend(result.data_messages);
            control_notifications.extend(result.notifications);
            if let Some(stream) = result.applied_stream {
                applied_streams.push((track.runtime.track_id.clone(), stream));
            }
        }

        for track in &mut media.audio_tracks {
            let result = drive_audio_track_runtime(
                rtc,
                &mut track.runtime,
                transport.connected,
                now,
                &mut media.permits,
            )?;
            wrote_media |= result.wrote_media;
            media_data_messages.extend(result.data_messages);
        }
        for batch in media_data_messages {
            media.enqueue_with_permit(batch.value, batch.permit.as_ref(), batch.timing.as_ref())?;
        }
        for notification in control_notifications {
            media.enqueue_control_notification(notification)?;
        }
        for (track_id, stream) in applied_streams {
            media.enqueue_stream_state(&track_id, stream);
        }
        if control_runtime.control_output_ready
            && deps.control.camera_updates.has_work()
            && now >= camera_batch_at
        {
            camera_batch_at = now + camera_updates::BATCH_INTERVAL;
            if control_runtime.outbound.is_empty() && media.control_notifications.is_empty() {
                wrote_media |= deps
                    .control
                    .write_camera_updates(rtc, deps.channels.control)?;
            }
        }
        if wrote_media {
            next_timeout = drain_api_outputs(
                rtc,
                drain_target,
                media,
                &mut transport,
                control_runtime,
                Instant::now(),
            )?;
        }
        events.clear();
        let wake = media
            .tracks
            .iter()
            .filter_map(|t| t.runtime.timing.deadline())
            .chain(
                media
                    .audio_tracks
                    .iter()
                    .filter_map(|t| t.runtime.timing.deadline()),
            )
            .fold(next_timeout, Instant::min);
        let wake_at =
            if control_runtime.control_output_ready && deps.control.camera_updates.has_work() {
                wake.min(camera_batch_at)
            } else {
                wake
            };
        let poll_now = Instant::now();
        let wake_at =
            map_api_transport_end(transport.apply_deadline(wake_at, poll_now), &media.permits)?;
        let wake_at = media
            .interactive_ice
            .as_ref()
            .and_then(interactive_ice::InteractiveIceRuntime::next_timeout)
            .map_or(wake_at, |t| wake_at.min(t));
        let wait_timeout = if socket.is_empty() {
            wake_at.saturating_duration_since(poll_now)
        } else {
            Duration::ZERO
        };
        poller.wait(&mut events, Some(wait_timeout))?;
        if drain_pending_control_dispatches(deps.control, control_runtime, media)? {
            next_timeout = drain_api_outputs(
                rtc,
                drain_target,
                media,
                &mut transport,
                control_runtime,
                Instant::now(),
            )?;
        }
        if !socket.is_empty() {
            receive_api_udp_datagrams(
                rtc,
                socket,
                poller,
                &mut peer_destinations,
                media,
                &mut transport,
                control_runtime,
                drain_target,
                &mut next_timeout,
            )?;
        }
        if events
            .iter()
            .any(|event| event.key == interactive_ice::TURN_UDP_EVENT_KEY)
            && let Some(packets) = media
                .interactive_ice
                .as_mut()
                .map(|ice| ice.handle_turn_udp_event(rtc, poller, Instant::now()))
        {
            next_timeout = feed_relayed_packets_and_drain(
                rtc,
                packets,
                drain_target,
                media,
                &mut transport,
                control_runtime,
                Instant::now(),
            )?;
        }
        if events
            .iter()
            .any(|event| event.key == interactive_ice::TURN_TCP_EVENT_KEY)
            && let Some(packets) = media
                .interactive_ice
                .as_mut()
                .map(|ice| ice.handle_tcp_event(rtc, poller, Instant::now()))
        {
            next_timeout = feed_relayed_packets_and_drain(
                rtc,
                packets,
                drain_target,
                media,
                &mut transport,
                control_runtime,
                Instant::now(),
            )?;
        }

        let now = Instant::now();
        if let Some(ice) = media.interactive_ice.as_mut() {
            ice.handle_timeout(socket, poller, now);
        }
        if next_timeout <= now {
            rtc.handle_input(Input::Timeout(now))?;
            next_timeout = drain_api_outputs(
                rtc,
                drain_target,
                media,
                &mut transport,
                control_runtime,
                now,
            )?;
        }
    }

    Ok(())
}

fn feed_relayed_packets_and_drain<S: DatagramSender + ?Sized>(
    rtc: &mut Rtc,
    packets: Vec<(SocketAddr, SocketAddr, Vec<u8>)>,
    drain_target: ApiDrainTarget<'_, S>,
    media: &mut ApiMediaRuntime,
    transport: &mut TransportState,
    control_runtime: &mut ApiControlRuntime,
    now: Instant,
) -> anyhow::Result<Instant> {
    let mut next_timeout = None;
    for (source, destination, payload) in packets {
        if let Ok(contents) = payload.as_slice().try_into() {
            let receive = Receive {
                proto: Protocol::Udp,
                source,
                destination,
                contents,
            };
            let _ = rtc.handle_input(Input::Receive(now, receive));
            next_timeout = Some(drain_api_outputs(
                rtc,
                drain_target,
                media,
                transport,
                control_runtime,
                now,
            )?);
        }
    }
    // Drain even with zero relayed packets because TURN Allocate may add a local candidate.
    next_timeout.map_or_else(
        || drain_api_outputs(rtc, drain_target, media, transport, control_runtime, now),
        Ok,
    )
}

struct AudioTrackDriveResult {
    wrote_media: bool,
    data_messages: Vec<GuardedMedia<Vec<OutboundDataMessage>>>,
}

fn drive_audio_track_runtime(
    rtc: &mut Rtc,
    track: &mut AudioTrackRuntime,
    connected: bool,
    now: Instant,
    permits: &mut TransportPermits,
) -> anyhow::Result<AudioTrackDriveResult> {
    let mut wrote_media = false;
    let mut data_messages = Vec::new();
    if !connected {
        track.timing.clear();
        if let Some(transcoder) = &mut track.aac_to_opus {
            transcoder.reset();
        }
        while track.rx.try_recv().is_ok() {}
        return Ok(AudioTrackDriveResult {
            wrote_media,
            data_messages,
        });
    }
    while let Some((mut frame, due)) = next_audio_frame(track, now) {
        frame.timing =
            track
                .timing
                .delivery_permit(track.source.stream, frame.value.received_at, due);
        track.retime_frame(&mut frame.value, due);
        let aac_specific_config = track.aac_specific_config.as_deref();
        if let Some((wrote, messages)) = frame
            .deliver(|audio| {
                write_audio_track_frame(
                    rtc,
                    &mut track.delivery,
                    audio,
                    aac_specific_config,
                    &mut track.aac_to_opus,
                )
            })
            .transpose()?
        {
            wrote_media |= wrote;
            if wrote && track.delivery.mid().is_some() {
                permits.remember(frame.permit.as_ref())?;
            }
            if !messages.is_empty() {
                data_messages.push(GuardedMedia {
                    value: messages,
                    timing: frame.timing,
                    permit: frame.permit,
                });
            }
        }
    }
    Ok(AudioTrackDriveResult {
        wrote_media,
        data_messages,
    })
}

fn next_audio_frame(
    track: &mut AudioTrackRuntime,
    now: Instant,
) -> Option<(GuardedMedia<WebRtcAudioFrame>, Instant)> {
    if let Some(ready) = track.timing.pop_due(now) {
        return Some(ready);
    }
    for frame in track.rx.try_iter().take(FRAME_QUEUE_CAPACITY) {
        let audio = &frame.value;
        let packet = live_timing::Packet {
            stream: track.source.stream,
            format: live_timing::Format::Audio(
                audio.codec,
                audio.sample_rate_hz,
                audio.channel_count,
            ),
            received: audio.received_at,
            timestamp: audio.timestamp,
            bytes: audio.data.len(),
            payload_address: audio.data.as_ptr() as usize,
        };
        if frame.deliver(|_| ()).is_some()
            && let Some(ready) = track.timing.admit(frame, packet, now)
        {
            return Some(ready);
        }
    }
    None
}

fn next_video_frame(
    rx: &Receiver<SessionCommand>,
    timing: &mut live_timing::Queue<SessionCommand>,
    now: Instant,
) -> Result<(SessionCommand, Option<live_timing::DeliveryPermit>), TryRecvError> {
    let mut remaining = FRAME_QUEUE_CAPACITY;
    let (mut item, due) = loop {
        if let Some(ready) = timing.pop_due(now) {
            break ready;
        }
        if remaining == 0 {
            return Err(TryRecvError::Empty);
        }
        remaining -= 1;
        let item = rx.try_recv()?;
        let SessionCommand::Frame { source, frame, .. } = &item;
        let packet = live_timing::Packet {
            stream: source.stream,
            format: live_timing::Format::Video(frame.codec),
            received: frame.received_at,
            timestamp: frame.timestamp,
            bytes: frame.data.avcc.len(),
            payload_address: std::ptr::from_ref::<MediaFrameData>(&*frame.data) as usize,
        };
        if let Some(ready) = timing.admit(item, packet, now) {
            break ready;
        }
    };
    let SessionCommand::Frame { frame, source, .. } = &mut item;
    let permit = timing.delivery_permit(source.stream, frame.received_at, due);
    let delay = due.saturating_duration_since(frame.received_at);
    frame.received_at = due;
    frame.timestamp = frame
        .timestamp
        .map(|timestamp| timestamp.saturating_add(delay));
    Ok((item, permit))
}

fn drain_api_session_commands(data_rx: &Receiver<ApiSessionCommand>, media: &mut ApiMediaRuntime) {
    while media.can_drain_background() {
        let Ok(command) = data_rx.try_recv() else {
            break;
        };
        match command {
            ApiSessionCommand::Data { message, lifetime } => {
                if lifetime.current(Instant::now()) {
                    media.enqueue_background(*message, lifetime);
                }
            }
            ApiSessionCommand::Complete { group, completion } => media
                .outbound
                .push_back(QueuedApiData::Complete { group, completion }),
            ApiSessionCommand::Notification(notification) => {
                if let Err(error) = media.enqueue_control_notification(*notification) {
                    tracing::warn!(%error, "dropping control notification at its queue limit");
                }
            }
            ApiSessionCommand::Capabilities {
                notification,
                control,
            } => {
                if let (
                    Some(control),
                    Some(keeppeek_proto::notification::Event::InitialCapabilities(snapshot)),
                ) = (control.upgrade(), notification.event.as_ref())
                {
                    control.camera_updates.refresh_snapshot(&snapshot.cameras);
                }
                if let Err(error) = media.enqueue_control_notification(*notification) {
                    if let Some(control) = control.upgrade() {
                        control.close();
                    }
                    tracing::warn!(%error, "closing API session after capability snapshot queue failure");
                    break;
                }
            }
            ApiSessionCommand::Event {
                delivery,
                reservation,
                control,
            } => {
                let result = if delivery.guard.is_active()
                    && control
                        .upgrade()
                        .is_some_and(|control| !control.shutdown.load(Ordering::Acquire))
                {
                    media.enqueue_event(*delivery)
                } else {
                    Ok(())
                };
                drop(reservation);
                if let Err(error) = result {
                    if let Some(control) = control.upgrade() {
                        control
                            .inner
                            .event_delivery_drops
                            .fetch_add(1, Ordering::Relaxed);
                        control.close();
                    }
                    tracing::warn!(%error, "dropping invalid live event delivery");
                }
            }
            ApiSessionCommand::RemoteCandidate(candidate) => {
                if media.pending_remote_candidates.len()
                    < interactive_ice::MAX_CANDIDATES_PER_DIRECTION
                {
                    media.pending_remote_candidates.push(candidate);
                }
            }
            ApiSessionCommand::RemoteCandidatesEnd => {}
        }
    }
}

struct TrackDriveResult {
    wrote_media: bool,
    applied_stream: Option<StreamKind>,
    data_messages: Vec<GuardedMedia<Vec<OutboundDataMessage>>>,
    notifications: Vec<keeppeek_proto::Notification>,
}

fn drive_track_runtime(
    rtc: &mut Rtc,
    track: &mut TrackRuntime,
    connected: bool,
    now: Instant,
    permits: &mut TransportPermits,
    live_metadata: Option<&stream_metadata::LiveMetadataStore>,
) -> anyhow::Result<TrackDriveResult> {
    let mut wrote_media = false;
    let mut applied_stream = None;
    let mut data_messages = Vec::new();
    let mut notifications = Vec::new();
    let mid = track.delivery.mid();
    if track.keyframe_gate.has_live_gop() {
        track.subscription.select_source(rtc, mid, now);
    } else {
        track.subscription.arm_startup_fallback(rtc, mid);
    }
    if !connected {
        track.timing.clear();
        track.subscription.discard_queued_frames(&track.rx);
        return Ok(TrackDriveResult {
            wrote_media,
            applied_stream,
            data_messages,
            notifications,
        });
    }
    let use_cached = track
        .timing
        .offsets(track.subscription.active_source.stream)
        .1
        >= 0;
    let mut prepared_fallback = false;
    if connected && !track.keyframe_prepared {
        track.last_frame_sequence = None;
        track.recovering_queue_gap = false;
        track.keyframe_prepared = true;
        if use_cached {
            let keyframe_only = track.subscription.is_keyframe_only();
            let gop = (!keyframe_only
                && track.keyframe_gate.allows(FrameOrigin::Cached, true)
                && track.subscription.pending_source.is_none())
            .then(|| track.subscription.prepare_startup_gop(&track.rx, now))
            .flatten();
            if let Some(gop) = gop {
                let mut wrote_any = false;
                let mut wrote_all = true;
                let mut last_written_sequence = None;
                for cached in &gop {
                    let (wrote_frame, messages) = write_track_frame(
                        rtc,
                        &mut track.delivery,
                        &cached.frame,
                        &mut track.media_clock,
                        None,
                        permits,
                        live_metadata.map(|store| {
                            store.snapshot_motion_for_rtp(
                                track.subscription.active_source.camera_ip,
                                true,
                                now,
                            )
                        }),
                    )?;
                    if wrote_frame {
                        if let Some(notification) = track.delivery.take_configuration_notification()
                        {
                            notifications.push(notification);
                        }
                        track.subscription.record_written_frame();
                        wrote_any = true;
                        wrote_media = true;
                        last_written_sequence = Some(cached.sequence);
                        if !messages.is_empty() {
                            data_messages.push(GuardedMedia {
                                value: messages,
                                timing: None,
                                permit: cached.frame.data.permit.clone(),
                            });
                        }
                    } else {
                        wrote_all = false;
                        break;
                    }
                }
                if wrote_all && let Some(last_seq) = last_written_sequence {
                    track.last_frame_sequence = Some(last_seq);
                    track.received_source_frame = true;
                    track.keyframe_gate.mark_written(FrameOrigin::Live);
                    tracing::debug!(
                        track_id = %track.track_id,
                        gop_frames = gop.len(),
                        last_sequence = last_seq,
                        "replayed cached live GOP on API WebRTC startup"
                    );
                } else if wrote_any {
                    track.keyframe_gate.mark_written(FrameOrigin::Cached);
                }
            } else {
                track.subscription.prepare_keyframe(&track.rx);
                prepared_fallback = true;
            }
        }
    }
    if connected
        && use_cached
        && track.keyframe_gate.allows(FrameOrigin::Cached, true)
        && track.subscription.pending_source.is_none()
        && (prepared_fallback || track.rx.is_empty())
    {
        let keyframe = track
            .subscription
            .sender
            .latest_keyframe
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(keyframe) = keyframe {
            if prepared_fallback {
                track.subscription.discard_queued_frames(&track.rx);
            }
            track.last_frame_sequence = None;
            track.recovering_queue_gap = false;
            let (wrote_frame, messages) = write_track_frame(
                rtc,
                &mut track.delivery,
                &keyframe,
                &mut track.media_clock,
                None,
                permits,
                live_metadata.map(|store| {
                    store.snapshot_motion_for_rtp(
                        track.subscription.active_source.camera_ip,
                        true,
                        now,
                    )
                }),
            )?;
            if wrote_frame {
                if let Some(notification) = track.delivery.take_configuration_notification() {
                    notifications.push(notification);
                }
                track.keyframe_gate.mark_written(FrameOrigin::Cached);
                if track.subscription.is_keyframe_only() {
                    track.last_keyframe_only_sent_at = Some(now);
                }
                wrote_media = true;
                if !messages.is_empty() {
                    data_messages.push(GuardedMedia {
                        value: messages,
                        timing: None,
                        permit: keyframe.data.permit.clone(),
                    });
                }
            }
        }
    }

    while let Ok((
        SessionCommand::Frame {
            sequence,
            source,
            frame,
        },
        timing_permit,
    )) = next_video_frame(&track.rx, &mut track.timing, now)
    {
        if timing_permit
            .as_ref()
            .is_some_and(|permit| !permit.current(Instant::now()))
        {
            continue;
        }
        let switched_stream = if track
            .subscription
            .finish_negotiated_switch(rtc, mid, source, &frame)
        {
            track.reset_source_state();
            Some(source.stream)
        } else {
            None
        };
        if source != track.subscription.active_source {
            track.subscription.record_discarded_frames(1);
            continue;
        }
        if !track
            .keyframe_gate
            .observe_sequence(&mut track.last_frame_sequence, sequence)
        {
            track.media_clock.reset_source();
            track.delivery.reset_source();
            track.received_source_frame = false;
            track.recovering_queue_gap = true;
            tracing::debug!(track_id = %track.track_id, sequence, "API WebRTC track queue gap; waiting for keyframe");
        }
        if !track.received_source_frame {
            tracing::debug!(
                track_id = %track.track_id,
                codec = ?frame.codec,
                keyframe = frame.is_keyframe,
                "received first API WebRTC source frame"
            );
            track.received_source_frame = true;
        }
        let keyframe_only = track.subscription.is_keyframe_only();
        if keyframe_only {
            if !frame.is_keyframe
                || track.last_keyframe_only_sent_at.is_some_and(|sent| {
                    now.saturating_duration_since(sent) < KEYFRAME_ONLY_MIN_INTERVAL
                })
            {
                track.skipped_interframes_in_keyframe_only = true;
                track.subscription.record_discarded_frames(1);
                continue;
            }
        } else if track.skipped_interframes_in_keyframe_only && !frame.is_keyframe {
            // Wait for an IDR after leaving keyframe-only mode to keep decoder reference frames valid.
            track.subscription.record_discarded_frames(1);
            continue;
        }
        let frame_allowed = track
            .keyframe_gate
            .allows(FrameOrigin::Live, frame.is_keyframe);
        let (wrote_frame, messages) = if connected && frame_allowed {
            write_track_frame(
                rtc,
                &mut track.delivery,
                &frame,
                &mut track.media_clock,
                timing_permit.as_ref(),
                permits,
                live_metadata.map(|store| {
                    store.snapshot_motion_for_rtp(
                        track.subscription.active_source.camera_ip,
                        true,
                        now,
                    )
                }),
            )?
        } else {
            (false, Vec::new())
        };
        if wrote_frame {
            if let Some(notification) = track.delivery.take_configuration_notification() {
                notifications.push(notification);
            }
            track.keyframe_gate.mark_written(FrameOrigin::Live);
            track.recovering_queue_gap = false;
            if frame.is_keyframe {
                track.skipped_interframes_in_keyframe_only = false;
                track.last_keyframe_only_sent_at = keyframe_only.then_some(now);
            }
            track.subscription.record_written_frame();
            wrote_media = true;
            if !messages.is_empty() {
                data_messages.push(GuardedMedia {
                    value: messages,
                    timing: timing_permit,
                    permit: frame.data.permit.clone(),
                });
            }
            applied_stream = applied_stream.or(switched_stream);
        } else if connected && track.recovering_queue_gap && !frame_allowed {
            track.subscription.record_discarded_frames(1);
            track
                .subscription
                .sender
                .queue_stats
                .recovery_drops
                .fetch_add(1, Ordering::Relaxed);
            track
                .subscription
                .inner
                .queue_recovery_drops
                .fetch_add(1, Ordering::Relaxed);
        } else {
            track.subscription.record_discarded_frames(1);
        }
    }
    Ok(TrackDriveResult {
        wrote_media,
        applied_stream,
        data_messages,
        notifications,
    })
}

fn write_track_frame(
    rtc: &mut Rtc,
    delivery: &mut TrackDelivery,
    frame: &MediaFrame,
    media_clock: &mut MediaClock,
    timing: Option<&live_timing::DeliveryPermit>,
    permits: &mut TransportPermits,
    motion: Option<motion::MotionExtension>,
) -> anyhow::Result<(bool, Vec<OutboundDataMessage>)> {
    match delivery {
        TrackDelivery::Rtp(mid) => Ok((
            write_frame_with_motion(rtc, Some(*mid), frame, media_clock, timing, permits, motion)?,
            Vec::new(),
        )),
        TrackDelivery::ReliableData(_) => Err(anyhow::anyhow!(
            "live video does not support reliable data delivery"
        )),
    }
}

fn write_audio_track_frame(
    rtc: &mut Rtc,
    delivery: &mut TrackDelivery,
    frame: &WebRtcAudioFrame,
    aac_specific_config: Option<&[u8]>,
    aac_to_opus: &mut Option<AacToOpusRtpTranscoder>,
) -> anyhow::Result<(bool, Vec<OutboundDataMessage>)> {
    match delivery {
        TrackDelivery::Rtp(mid) => Ok((
            write_audio_frame(rtc, *mid, frame, aac_specific_config, aac_to_opus)?,
            Vec::new(),
        )),
        TrackDelivery::ReliableData(binding) => {
            let messages = encode_audio_data_frame(binding, frame)?;
            Ok((!messages.is_empty(), messages))
        }
    }
}

fn write_audio_frame(
    rtc: &mut Rtc,
    mid: Mid,
    frame: &WebRtcAudioFrame,
    aac_specific_config: Option<&[u8]>,
    aac_to_opus: &mut Option<AacToOpusRtpTranscoder>,
) -> anyhow::Result<bool> {
    match frame.codec {
        WebRtcAudioCodec::G711Alaw | WebRtcAudioCodec::G711Ulaw => {
            // Forward G.711 streams verbatim without transcoding.
            let wanted_codec = match frame.codec {
                WebRtcAudioCodec::G711Alaw => Codec::PCMA,
                WebRtcAudioCodec::G711Ulaw => Codec::PCMU,
                _ => unreachable!(),
            };
            let Some((payload_type, clock_rate)) = rtc.writer(mid).and_then(|writer| {
                writer
                    .payload_params()
                    .find(|params| params.spec().codec == wanted_codec)
                    .map(|params| (params.pt(), params.spec().clock_rate))
            }) else {
                return Ok(false);
            };
            let media_time = frame.timestamp.map_or_else(
                || MediaTime::from_micros(frame.received_at.elapsed().as_micros() as u64),
                |timestamp| {
                    MediaTime::new(
                        duration_to_ticks(timestamp, clock_rate.get()),
                        Frequency::new(clock_rate.get())
                            .expect("negotiated audio clock rate is nonzero"),
                    )
                },
            );
            let level =
                stream_metadata::compute_audio_level_for_frame(frame.codec, frame.data.as_ref());
            let mut writer = rtc
                .writer(mid)
                .expect("audio media disappeared after payload selection");
            if let Some((dbov, active)) = level {
                writer = writer.audio_level(-(dbov as i8), active);
            }
            writer.write(
                payload_type,
                frame.received_at,
                media_time,
                frame.data.as_ref(),
            )?;
            Ok(true)
        }
        WebRtcAudioCodec::Aac => {
            if frame.data.is_empty() {
                return Ok(false);
            }
            let Some((payload_type, clock_rate)) = rtc.writer(mid).and_then(|writer| {
                writer
                    .payload_params()
                    .find(|params| params.spec().codec == Codec::Opus)
                    .map(|params| (params.pt(), params.spec().clock_rate))
            }) else {
                return Ok(false);
            };
            let needs_reinit = aac_to_opus
                .as_ref()
                .is_none_or(|state| !state.matches(frame.sample_rate_hz, frame.channel_count));
            if needs_reinit {
                let preserved_next_ticks =
                    aac_to_opus.as_ref().and_then(|state| state.next_rtp_ticks);
                match AacToOpusRtpTranscoder::new(
                    frame.sample_rate_hz,
                    frame.channel_count,
                    aac_specific_config,
                ) {
                    Ok(mut state) => {
                        state.next_rtp_ticks = preserved_next_ticks;
                        *aac_to_opus = Some(state);
                    }
                    Err(error) => {
                        tracing::warn!(
                            %error,
                            sample_rate_hz = frame.sample_rate_hz,
                            channels = frame.channel_count,
                            "failed to initialize AAC-to-Opus RTP transcoder"
                        );
                        return Ok(false);
                    }
                }
            }
            let state = aac_to_opus
                .as_mut()
                .expect("AAC-to-Opus transcoder initialized above");
            if state.last_frame_received_at.is_some_and(|previous| {
                frame.received_at.saturating_duration_since(previous) > live_timing::MAX_AGE
            }) {
                state.transcoder.reset();
            }
            state.last_frame_received_at = Some(frame.received_at);
            state.output_packets.clear();
            if let Err(error) = state
                .transcoder
                .transcode_into(frame.data.as_ref(), &mut state.output_packets)
            {
                tracing::debug!(%error, "dropping AAC frame that failed Opus transcoding");
                return Ok(false);
            }
            if state.output_packets.is_empty() {
                return Ok(false);
            }
            let clock_hz = clock_rate.get();
            let frequency =
                Frequency::new(clock_hz).expect("negotiated Opus clock rate is nonzero");
            let frame_ticks =
                (u64::from(clock_hz) * u64::from(WEBRTC_OPUS_FRAME_DURATION_MS)) / 1_000;
            let anchor_ticks = frame
                .timestamp
                .map(|timestamp| duration_to_ticks(timestamp, clock_hz))
                .unwrap_or_else(|| duration_to_ticks(frame.received_at.elapsed(), clock_hz));
            let mut ticks = match state.next_rtp_ticks {
                Some(next) if anchor_ticks > next.saturating_add(WEBRTC_OPUS_MAX_GAP_TICKS) => {
                    anchor_ticks
                }
                Some(next) => next,
                None => anchor_ticks,
            };
            let mut wrote_any = false;
            for packet in &state.output_packets {
                if packet.is_empty() {
                    continue;
                }
                let Some(writer) = rtc.writer(mid) else {
                    break;
                };
                writer.write(
                    payload_type,
                    frame.received_at,
                    MediaTime::new(ticks, frequency),
                    packet.as_slice(),
                )?;
                ticks = ticks.saturating_add(frame_ticks.max(WEBRTC_OPUS_FRAME_TICKS));
                wrote_any = true;
            }
            if wrote_any {
                state.next_rtp_ticks = Some(ticks);
            }
            Ok(wrote_any)
        }
        WebRtcAudioCodec::PcmS16Le => Ok(false),
    }
}

fn encode_audio_data_frame(
    binding: &mut DataMediaBinding,
    frame: &WebRtcAudioFrame,
) -> anyhow::Result<Vec<OutboundDataMessage>> {
    if frame.codec != WebRtcAudioCodec::Aac
        || !binding.codec.name.eq_ignore_ascii_case("aac")
        || frame.data.is_empty()
    {
        return Ok(Vec::new());
    }
    let chunk_count = u32::try_from(frame.data.len().div_ceil(API_MEDIA_FRAME_CHUNK_BYTES))
        .map_err(|_| anyhow::anyhow!("audio frame has too many data-channel fragments"))?;
    let frame_id = binding.next_frame_id;
    binding.next_frame_id = binding.next_frame_id.saturating_add(1);
    let timestamp = media_data_timestamp(binding, frame.received_at, frame.timestamp);
    let duration = frame
        .duration
        .map(prost_types::Duration::try_from)
        .transpose()?;
    Ok(frame
        .data
        .chunks(API_MEDIA_FRAME_CHUNK_BYTES)
        .enumerate()
        .map(|(fragment_index, payload)| OutboundDataMessage {
            permit: None,
            target: DataChannelTarget::Reliable,
            group: binding.stream_binding_id.clone(),
            message: keeppeek_proto::Message {
                message: Some(keeppeek_proto::message::Message::Audio(
                    keeppeek_proto::AudioMessage {
                        message: Some(keeppeek_proto::audio_message::Message::Frame(
                            keeppeek_proto::AudioDataFrame {
                                stream_binding_id: binding.stream_binding_id.clone(),
                                frame_id,
                                timestamp: Some(timestamp),
                                fragment_index: u32::try_from(fragment_index).unwrap_or(u32::MAX),
                                fragment_count: chunk_count,
                                payload: payload.to_vec(),
                                duration,
                                configuration_revision: binding.configuration_revision,
                            },
                        )),
                    },
                )),
            },
        })
        .collect())
}

fn media_data_timestamp(
    binding: &mut DataMediaBinding,
    received_at: Instant,
    source: Option<Duration>,
) -> prost_types::Timestamp {
    let received_at = system_time_for_instant(received_at);
    let timestamp = source.map_or(received_at, |source_timestamp| {
        if binding
            .source_clock
            .as_ref()
            .is_none_or(|clock| source_timestamp < clock.source_timestamp)
        {
            binding.source_clock = Some(SourceDataClock {
                source_timestamp,
                system_time: received_at,
            });
        }
        let clock = binding
            .source_clock
            .as_ref()
            .expect("source clock is initialized above");
        clock
            .system_time
            .checked_add(source_timestamp.saturating_sub(clock.source_timestamp))
            .unwrap_or(received_at)
    });
    protobuf_timestamp(timestamp)
}

fn system_time_for_instant(received_at: Instant) -> SystemTime {
    let elapsed = Instant::now().saturating_duration_since(received_at);
    SystemTime::now().checked_sub(elapsed).unwrap_or(UNIX_EPOCH)
}

fn protobuf_timestamp(source_time: SystemTime) -> prost_types::Timestamp {
    let source_time = source_time.duration_since(UNIX_EPOCH).unwrap_or_default();
    prost_types::Timestamp {
        seconds: i64::try_from(source_time.as_secs()).unwrap_or(i64::MAX),
        nanos: i32::try_from(source_time.subsec_nanos()).unwrap_or(i32::MAX),
    }
}

trait DatagramSender {
    fn send_datagram_to(&self, bytes: &[u8], destination: SocketAddr) -> std::io::Result<usize>;
}

impl DatagramSender for UdpSocket {
    fn send_datagram_to(&self, bytes: &[u8], destination: SocketAddr) -> std::io::Result<usize> {
        self.send_to(bytes, destination)
    }
}

impl DatagramSender for udp_mux::MuxSession {
    fn send_datagram_to(&self, bytes: &[u8], destination: SocketAddr) -> std::io::Result<usize> {
        self.send_to(bytes, destination)
    }
}

fn send_datagram<S: DatagramSender + ?Sized>(
    permits: &TransportPermits,
    socket: &S,
    bytes: &[u8],
    destination: SocketAddr,
) -> anyhow::Result<()> {
    permits.send(|| match socket.send_datagram_to(bytes, destination) {
        Ok(_) => Ok(()),
        // Drop single UDP datagram when kernel send buffer saturates; WebRTC NACK recovers it.
        Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(()),
        Err(error) => Err(error),
    })?;
    Ok(())
}

fn send_rtc_close_notify<S: DatagramSender + ?Sized>(
    rtc: &mut Rtc,
    socket: &S,
    permits: &TransportPermits,
) {
    if !rtc.is_alive() || rtc.close().is_err() {
        return;
    }
    // ponytail: Flush queued close_notify/SCTP/BYE packets synchronously before dropping the socket.
    for _ in 0..32 {
        match rtc.poll_output() {
            Ok(Output::Transmit(transmit)) => {
                let sent = send_datagram(permits, socket, &transmit.contents, transmit.destination);
                rtc.recycle(transmit);
                if sent.is_err() {
                    break;
                }
            }
            Ok(Output::Timeout(_)) | Err(_) => break,
            Ok(Output::Event(_)) => {}
        }
    }
}

struct ApiDrainTarget<'a, S: DatagramSender + ?Sized> {
    socket: &'a S,
    channels: SessionChannels,
    control: &'a ApiSessionControl,
}

impl<S: DatagramSender + ?Sized> Clone for ApiDrainTarget<'_, S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S: DatagramSender + ?Sized> Copy for ApiDrainTarget<'_, S> {}

fn drain_api_outputs<S: DatagramSender + ?Sized>(
    rtc: &mut Rtc,
    target: ApiDrainTarget<'_, S>,
    media: &mut ApiMediaRuntime,
    transport: &mut TransportState,
    control_runtime: &mut ApiControlRuntime,
    mut now: Instant,
) -> anyhow::Result<Instant> {
    let ApiDrainTarget {
        socket,
        channels,
        control,
    } = target;
    let mut flushed_pending = false;
    loop {
        match bandwidth::poll_api_output(rtc, media, now)? {
            Output::Timeout(deadline) => {
                if let Some(estimate_bps) = media.bandwidth.transport_estimate_bps() {
                    control.record_transport_estimate(estimate_bps);
                }
                if !flushed_pending && rtc.is_alive() {
                    let control_before =
                        control_runtime.outbound.len() + media.control_notifications.len();
                    let data_before = media.outbound.len();
                    flush_api_control_outputs(rtc, channels, control_runtime, media)?;
                    media.flush_outbound(rtc, channels, now)?;
                    let control_after =
                        control_runtime.outbound.len() + media.control_notifications.len();
                    let data_after = media.outbound.len();
                    if control_after < control_before || data_after < data_before {
                        flushed_pending = true;
                        now = Instant::now();
                        continue;
                    }
                }
                for action in std::mem::take(&mut control_runtime.after_send) {
                    action();
                }
                return Ok(deadline);
            }
            Output::Transmit(transmit) => {
                flushed_pending = false;
                let relayed = media.interactive_ice.as_mut().is_some_and(|ice| {
                    ice.try_send_relayed(
                        transmit.source,
                        transmit.destination,
                        &transmit.contents,
                        control.poller.as_ref(),
                        now,
                    )
                });
                if relayed {
                    rtc.recycle(transmit);
                    continue;
                }
                let sent = send_datagram(
                    &media.permits,
                    socket,
                    &transmit.contents,
                    transmit.destination,
                );
                rtc.recycle(transmit);
                sent?;
            }
            Output::Event(event @ (Event::Closed | Event::IceConnectionStateChange(_))) => {
                map_api_transport_end(
                    transport.disconnect_grace.on_event(&event, now),
                    &media.permits,
                )?;
            }
            Output::Event(Event::Connected) => {
                transport.on_connected();
                tracing::debug!("API WebRTC session connected");
            }
            Output::Event(Event::MediaAdded(added))
                if added.kind == MediaKind::Video && added.direction.is_sending() =>
            {
                if !media.available_video_mids.contains(&added.mid)
                    && !media
                        .tracks
                        .iter()
                        .any(|track| track.runtime.delivery.mid() == Some(added.mid))
                {
                    media.available_video_mids.push(added.mid);
                }
            }
            Output::Event(Event::MediaAdded(added))
                if added.kind == MediaKind::Audio && added.direction.is_sending() =>
            {
                if !media.available_audio_mids.contains(&added.mid)
                    && !media
                        .audio_tracks
                        .iter()
                        .any(|track| track.runtime.delivery.mid() == Some(added.mid))
                {
                    media.available_audio_mids.push(added.mid);
                }
            }
            Output::Event(Event::MediaData(data)) => {
                let Some(negotiated) = rtc.media(data.mid) else {
                    continue;
                };
                if negotiated.kind() != MediaKind::Audio {
                    continue;
                }
                let spec = data.params.spec();
                let codec = match spec.codec {
                    Codec::PCMA => WebRtcAudioCodec::G711Alaw,
                    Codec::PCMU => WebRtcAudioCodec::G711Ulaw,
                    Codec::Opus => {
                        tracing::debug!(session_id = %control.session_id, "dropping unsupported Opus talkback packet");
                        continue;
                    }
                    _ => continue,
                };
                let Some(pcm) = decode_g711(codec, &data.data) else {
                    continue;
                };
                Publisher {
                    inner: control.inner.clone(),
                }
                .route_talkback_audio(
                    control.session_id,
                    WebRtcAudioFrame {
                        codec: WebRtcAudioCodec::PcmS16Le,
                        sample_rate_hz: spec.clock_rate.get(),
                        channel_count: spec.channels.unwrap_or(1),
                        duration: None,
                        timestamp: None,
                        received_at: data.network_time,
                        data: pcm,
                    },
                );
            }
            Output::Event(Event::ChannelOpen(channel_id, label)) => {
                let expected_label = if channel_id == channels.control {
                    CONTROL_CHANNEL_LABEL
                } else if channel_id == channels.reliable_data {
                    RELIABLE_DATA_CHANNEL_LABEL
                } else if channel_id == channels.unreliable_data {
                    UNRELIABLE_DATA_CHANNEL_LABEL
                } else if channel_id == channels.stored_media {
                    STORED_MEDIA_CHANNEL_LABEL
                } else if channel_id == channels.stored_media_scrub {
                    STORED_MEDIA_SCRUB_CHANNEL_LABEL
                } else {
                    anyhow::bail!("unexpected WebRTC data channel opened");
                };
                if label != expected_label {
                    anyhow::bail!(
                        "WebRTC data channel label '{label}' does not match '{expected_label}'"
                    );
                }
                if (channel_id == channels.stored_media
                    || channel_id == channels.stored_media_scrub)
                    && let Some(mut channel) = rtc.channel(channel_id)
                {
                    channel
                        .set_buffered_amount_low_threshold(STORED_MEDIA_SCTP_LOW_WATERMARK_BYTES);
                }
                if channel_id == channels.control {
                    let handler = control
                        .control_handler
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_ref()
                        .and_then(Weak::upgrade);
                    control.camera_updates.begin_initial_snapshot();
                    if let Some(capabilities) = handler
                        .as_deref()
                        .and_then(|handler| handler.initial_capabilities(control.session_id))
                    {
                        control
                            .camera_updates
                            .initial_snapshot(&capabilities.cameras);
                        control_runtime.enqueue(EnvelopeDispatch {
                            envelope: ControlEnvelope {
                                message: Some(control_envelope::Message::Notification(
                                    keeppeek_proto::Notification {
                                        event: Some(
                                            keeppeek_proto::notification::Event::InitialCapabilities(
                                                capabilities,
                                            ),
                                        ),
                                    },
                                )),
                            },
                            after_send: None,
                            data_messages: Vec::new(),
                            notifications: Vec::new(),
                        })?;
                    }
                    control_runtime.control_output_ready = true;
                }
            }
            Output::Event(Event::ChannelData(data)) if data.id == channels.control => {
                let handler = control
                    .control_handler
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .and_then(Weak::upgrade);
                if let Ok(request) = decode_control_request(data.binary, &data.data)
                    && is_background_control_request(&request)
                    && let Some(handler) = handler.clone()
                {
                    background::dispatch(request, handler, control, control_runtime)?;
                    continue;
                }
                let reply =
                    api_control_reply(data.binary, &data.data, handler.as_deref(), control, media);
                enqueue_control_dispatch(reply, control_runtime)?;
            }
            Output::Event(Event::ChannelData(data))
                if data.id == channels.reliable_data || data.id == channels.unreliable_data =>
            {
                let handler = control
                    .control_handler
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_ref()
                    .and_then(Weak::upgrade);
                let channel = if data.id == channels.reliable_data {
                    keeppeek_proto::DataChannelKind::ReliableData
                } else {
                    keeppeek_proto::DataChannelKind::UnreliableData
                };
                if let Err(error) = control.handle_data_message(
                    data.binary,
                    &data.data,
                    handler.as_deref(),
                    channel,
                ) {
                    tracing::debug!(
                        session_id = %control.session_id,
                        ?channel,
                        message = %error.message,
                        "rejected API data message"
                    );
                }
            }
            Output::Event(Event::ChannelBufferedAmountLow(_)) => {
                flushed_pending = false;
            }
            Output::Event(Event::ChannelClose(channel_id)) if channel_id == channels.control => {
                anyhow::bail!("WebRTC control channel closed")
            }
            Output::Event(Event::KeyframeRequest(request)) => {
                media.handle_keyframe_request(request);
            }
            Output::Event(_) => {}
        }
    }
}

fn drain_pending_control_dispatches(
    control: &ApiSessionControl,
    control_runtime: &mut ApiControlRuntime,
    media: &mut ApiMediaRuntime,
) -> anyhow::Result<bool> {
    let mut dispatched = false;
    while let Ok(mut background) = control_runtime.dispatch_rx.try_recv() {
        let deferred = if Arc::ptr_eq(
            &background.operation_in_flight,
            &control.background_operation_in_flight,
        ) {
            control_runtime.selection.finish(&mut background.dispatch)
        } else {
            None
        };
        if matches!(
            background.dispatch.response.result.as_ref(),
            Some(control_response::Result::Ok(_))
        ) && let Some(group) = background.data_group
        {
            media.cancel_control_group(&group);
        }
        enqueue_control_dispatch(envelope_dispatch(background.dispatch), control_runtime)?;
        background
            .operation_in_flight
            .store(false, Ordering::Release);
        if let Some((request, handler)) = deferred {
            background::dispatch(request, handler, control, control_runtime)?;
        }
        dispatched = true;
    }
    Ok(dispatched)
}

fn enqueue_control_dispatch(
    dispatch: EnvelopeDispatch,
    control_runtime: &mut ApiControlRuntime,
) -> anyhow::Result<()> {
    control_runtime.enqueue(dispatch)
}

fn flush_api_control_outputs(
    rtc: &mut Rtc,
    channels: SessionChannels,
    control_runtime: &mut ApiControlRuntime,
    media: &mut ApiMediaRuntime,
) -> anyhow::Result<()> {
    // Bandwidth feedback can arrive before queuing initial capabilities.
    if !control_runtime.control_output_ready {
        return Ok(());
    }
    flush_control_channel_outputs(control_runtime, media, |payload| {
        let Some(mut channel) = rtc.channel(channels.control) else {
            anyhow::bail!("WebRTC control channel disappeared before queued delivery");
        };
        Ok(channel.write(true, payload)?)
    })
}

fn flush_control_outputs(
    control_runtime: &mut ApiControlRuntime,
    media: &mut ApiMediaRuntime,
    mut write: impl FnMut(&[u8]) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    while let Some(output) = control_runtime.outbound.pop_front() {
        match output {
            QueuedControlOutput::Payload(payload) => {
                if !write(&payload)? {
                    control_runtime
                        .outbound
                        .push_front(QueuedControlOutput::Payload(payload));
                    break;
                }
                control_runtime.outbound_bytes =
                    control_runtime.outbound_bytes.saturating_sub(payload.len());
                control_runtime.outbound_messages =
                    control_runtime.outbound_messages.saturating_sub(1);
            }
            QueuedControlOutput::Data { messages, byte_len } => {
                let message_count = messages.len();
                media.enqueue(messages)?;
                control_runtime.outbound_bytes =
                    control_runtime.outbound_bytes.saturating_sub(byte_len);
                control_runtime.outbound_messages = control_runtime
                    .outbound_messages
                    .saturating_sub(message_count);
            }
            QueuedControlOutput::Action(action) => control_runtime.after_send.push(action),
        }
    }
    Ok(())
}

fn flush_control_channel_outputs(
    control_runtime: &mut ApiControlRuntime,
    media: &mut ApiMediaRuntime,
    mut write: impl FnMut(&[u8]) -> anyhow::Result<bool>,
) -> anyhow::Result<()> {
    flush_control_outputs(control_runtime, media, &mut write)?;
    if control_runtime.outbound.is_empty() {
        media.flush_control_notifications(write)?;
    }
    Ok(())
}

const fn is_background_control_request(request: &keeppeek_proto::Request) -> bool {
    match request.command.as_ref() {
        Some(keeppeek_proto::request::Command::CameraControlCommand(command)) => matches!(
            command.action.as_ref(),
            Some(
                keeppeek_proto::camera_control_command::Action::GetSnapshot(_)
                    | keeppeek_proto::camera_control_command::Action::GetMotionDetection(_)
                    | keeppeek_proto::camera_control_command::Action::SetMotionDetection(_)
                    | keeppeek_proto::camera_control_command::Action::PlayQuickReply(_)
                    | keeppeek_proto::camera_control_command::Action::PlayChime(_)
                    | keeppeek_proto::camera_control_command::Action::GetDoorbellSettings(_)
                    | keeppeek_proto::camera_control_command::Action::SetDoorbellSettings(_)
                    | keeppeek_proto::camera_control_command::Action::GetChimeSettings(_)
                    | keeppeek_proto::camera_control_command::Action::SetChimeSettings(_)
            )
        ),
        Some(keeppeek_proto::request::Command::CameraConfigurationCommand(command)) => {
            matches!(
                command.action.as_ref(),
                Some(
                    keeppeek_proto::camera_configuration_command::Action::Discover(_)
                        | keeppeek_proto::camera_configuration_command::Action::ProbeStreams(_)
                        | keeppeek_proto::camera_configuration_command::Action::ProbeLogin(_)
                )
            )
        }
        Some(keeppeek_proto::request::Command::EventPublicationCommand(command)) => matches!(
            command.action.as_ref(),
            Some(keeppeek_proto::event_publication_command::Action::Commit(_))
        ),
        Some(keeppeek_proto::request::Command::StoredMediaCommand(command)) => matches!(
            command.action.as_ref(),
            Some(
                keeppeek_proto::stored_media_command::Action::Open(_)
                    | keeppeek_proto::stored_media_command::Action::StepFrame(_)
                    | keeppeek_proto::stored_media_command::Action::PlanTimelapse(_)
                    | keeppeek_proto::stored_media_command::Action::FetchTimelapseSamples(_)
                    | keeppeek_proto::stored_media_command::Action::Seek(_)
                    | keeppeek_proto::stored_media_command::Action::Refill(_)
                    | keeppeek_proto::stored_media_command::Action::SetPlayback(_)
            )
        ),
        Some(keeppeek_proto::request::Command::ShareCommand(command)) => {
            match command.action.as_ref() {
                Some(keeppeek_proto::share_command::Action::PreviewExport(request)) => {
                    request.recording_range.is_some()
                }
                Some(keeppeek_proto::share_command::Action::Create(request)) => {
                    request.recording_range.is_some()
                }
                _ => false,
            }
        }
        Some(keeppeek_proto::request::Command::ExportCommand(command)) => matches!(
            command.action.as_ref(),
            Some(keeppeek_proto::export_command::Action::Download(_))
        ),
        Some(keeppeek_proto::request::Command::RecordingMaintenanceCommand(command)) => {
            matches!(
                command.action.as_ref(),
                Some(
                    keeppeek_proto::recording_maintenance_command::Action::InspectCatalog(_)
                        | keeppeek_proto::recording_maintenance_command::Action::ApplyRemedy(_)
                        | keeppeek_proto::recording_maintenance_command::Action::Preview(_)
                        | keeppeek_proto::recording_maintenance_command::Action::Get(_)
                        | keeppeek_proto::recording_maintenance_command::Action::Cancel(_)
                        | keeppeek_proto::recording_maintenance_command::Action::List(_)
                        | keeppeek_proto::recording_maintenance_command::Action::Confirm(_)
                        | keeppeek_proto::recording_maintenance_command::Action::Retry(_)
                )
            )
        }
        Some(keeppeek_proto::request::Command::ReportingCommand(command)) => matches!(
            command.action.as_ref(),
            Some(keeppeek_proto::reporting_command::Action::CreateGrant(_))
        ),
        Some(keeppeek_proto::request::Command::MqttIntegrationCommand(command)) => matches!(
            command.action.as_ref(),
            Some(keeppeek_proto::mqtt_integration_command::Action::Test(_))
        ),
        Some(keeppeek_proto::request::Command::ServerCommand(command)) => matches!(
            command.action.as_ref(),
            Some(keeppeek_proto::server_command::Action::CheckForUpdates(_))
        ),
        Some(keeppeek_proto::request::Command::RemoteRelayCommand(command)) => matches!(
            command.action.as_ref(),
            Some(keeppeek_proto::remote_relay_command::Action::RedeemPairingCode(_))
        ),
        _ => false,
    }
}

const fn background_operation_slot<'a>(
    control: &'a ApiSessionControl,
    request: &keeppeek_proto::Request,
) -> &'a Arc<AtomicBool> {
    if matches!(
        request.command.as_ref(),
        Some(keeppeek_proto::request::Command::ShareCommand(_))
    ) {
        &control.share_inspection_in_flight
    } else if matches!(
        request.command.as_ref(),
        Some(keeppeek_proto::request::Command::CameraControlCommand(_))
    ) {
        &control.telemetry.camera_control_in_flight
    } else {
        &control.background_operation_in_flight
    }
}

fn acquire_background_slot(
    control: &ApiSessionControl,
    request: &keeppeek_proto::Request,
) -> Option<Arc<AtomicBool>> {
    if matches!(
        request.command.as_ref(),
        Some(keeppeek_proto::request::Command::StoredMediaCommand(command))
            if matches!(
                command.action.as_ref(),
                Some(keeppeek_proto::stored_media_command::Action::FetchTimelapseSamples(_))
            )
    ) {
        return control
            .telemetry
            .timelapse_fetch_slots
            .iter()
            .find(|slot| !slot.swap(true, Ordering::AcqRel))
            .cloned();
    }
    if matches!(
        request.command.as_ref(),
        Some(keeppeek_proto::request::Command::CameraControlCommand(command))
            if matches!(
                command.action.as_ref(),
                Some(keeppeek_proto::camera_control_command::Action::GetSnapshot(_))
            )
    ) {
        return control
            .telemetry
            .snapshot_slots
            .iter()
            .find(|slot| !slot.swap(true, Ordering::AcqRel))
            .cloned();
    }
    let slot = background_operation_slot(control, request);
    (!slot.swap(true, Ordering::AcqRel)).then(|| Arc::clone(slot))
}

fn spawn_background_control_operation(
    request: keeppeek_proto::Request,
    handler: Arc<dyn ControlRequestHandler>,
    operation_in_flight: Arc<AtomicBool>,
    control: &ApiSessionControl,
    dispatch_tx: Sender<BackgroundControlDispatch>,
) -> std::io::Result<()> {
    let session_id = control.session_id;
    let poller = control.poller.clone();
    let data_group = control_data_group(request.command.as_ref());
    std::thread::Builder::new()
        .name(format!("webrtc-control-operation-{session_id}"))
        .spawn(move || {
            let dispatch = handler.handle_for_session(session_id, request);
            let result = dispatch_tx.try_send(BackgroundControlDispatch {
                dispatch,
                data_group,
                operation_in_flight: operation_in_flight.clone(),
            });
            if result.is_ok() {
                let _ = poller.notify();
            } else {
                operation_in_flight.store(false, Ordering::Release);
            }
        })
        .map(|_| ())
}

fn drive_session(
    rtc: &mut Rtc,
    socket: &udp_mux::MuxSession,
    poller: &Poller,
    rx: &Receiver<SessionCommand>,
    subscription: &mut SourceSubscription,
    shutdown: &AtomicBool,
) -> anyhow::Result<()> {
    let mut events = Events::new();
    let mut video_mid = None;
    let mut next_desired_bitrate_refresh = Instant::now();
    let mut transport = TransportState::starting(next_desired_bitrate_refresh);
    let mut keyframe_gate = KeyframeGate::new();
    let mut timing = live_timing::Queue::new(
        subscription
            .inner
            .camera_timing(subscription.active_source.camera_ip),
    );
    let mut media_clock = MediaClock::default();
    let mut permits = TransportPermits::default();
    let mut last_frame_sequence = None;
    let mut recovering_queue_gap = false;
    let mut received_source_frame = false;
    let mut keyframe_prepared = false;
    let mut configured_quality = None;
    let mut configured_desired_bitrate = None;
    let mut configured_minimum_bitrate = None;
    let mut peer_destinations = HashMap::new();
    let mut next_timeout = drain_outputs(
        rtc,
        socket,
        &mut video_mid,
        &mut transport,
        subscription,
        &permits,
        next_desired_bitrate_refresh,
    )?;

    'session: loop {
        if shutdown.load(Ordering::Acquire) {
            send_rtc_close_notify(rtc, socket, &permits);
            break;
        }
        let now = Instant::now();
        transport.check_expired(now)?;
        let requested_quality = subscription.requested_quality();
        if video_mid.is_some()
            && (requested_quality != configured_quality || now >= next_desired_bitrate_refresh)
        {
            let desired_bitrate = requested_quality.map(|quality| {
                let base = subscription.desired_bitrate(quality);
                if quality == StreamQuality::Auto
                    && subscription.low_source.is_some()
                    && subscription.active_source != subscription.high_source
                {
                    let bps = base
                        .as_u64()
                        .saturating_add(base.as_u64() / 2)
                        .min(MAX_DESIRED_BITRATE.as_u64());
                    let upgrade_target_bps = subscription
                        .source_bitrate(subscription.high_source)
                        .as_u64()
                        .saturating_mul(5)
                        / 4;
                    let minimum_bps = upgrade_target_bps
                        .min(bps)
                        .min(MAX_PROBE_PADDING_BITRATE.as_u64());
                    (Bitrate::bps(minimum_bps), Bitrate::bps(bps))
                } else {
                    (Bitrate::ZERO, base)
                }
            });
            if let Some((minimum, desired)) = desired_bitrate
                && (Some(desired) != configured_desired_bitrate
                    || Some(minimum) != configured_minimum_bitrate)
            {
                rtc.bwe().set_bitrate(minimum, desired);
            }
            configured_quality = requested_quality;
            configured_minimum_bitrate = desired_bitrate.map(|(minimum, _)| minimum);
            configured_desired_bitrate = desired_bitrate.map(|(_, desired)| desired);
            next_desired_bitrate_refresh = now + DESIRED_BITRATE_REFRESH;
        }
        if keyframe_gate.has_live_gop() {
            subscription.select_source(rtc, video_mid, now);
        }
        let use_cached = timing.offsets(subscription.active_source.stream).1 >= 0;
        if !transport.connected {
            timing.clear();
        }
        let mut prepared_fallback = false;
        if transport.connected && !keyframe_prepared {
            last_frame_sequence = None;
            recovering_queue_gap = false;
            keyframe_prepared = true;
            if use_cached {
                let gop = (keyframe_gate.allows(FrameOrigin::Cached, true)
                    && subscription.pending_source.is_none())
                .then(|| subscription.prepare_startup_gop(rx, now))
                .flatten();
                if let Some(gop) = gop {
                    let mut wrote_any = false;
                    let mut wrote_all = true;
                    let mut last_written_sequence = None;
                    for cached in &gop {
                        let wrote_frame = write_frame(
                            rtc,
                            video_mid,
                            &cached.frame,
                            &mut media_clock,
                            None,
                            &mut permits,
                        )?;
                        if wrote_frame {
                            subscription.record_written_frame();
                            wrote_any = true;
                            last_written_sequence = Some(cached.sequence);
                        } else {
                            wrote_all = false;
                            break;
                        }
                    }
                    if wrote_all && let Some(last_seq) = last_written_sequence {
                        last_frame_sequence = Some(last_seq);
                        received_source_frame = true;
                        keyframe_gate.mark_written(FrameOrigin::Live);
                        tracing::debug!(
                            gop_frames = gop.len(),
                            last_sequence = last_seq,
                            "replayed cached live GOP on WebRTC startup"
                        );
                    } else if wrote_any {
                        keyframe_gate.mark_written(FrameOrigin::Cached);
                    }
                    if wrote_any {
                        next_timeout = drain_outputs(
                            rtc,
                            socket,
                            &mut video_mid,
                            &mut transport,
                            subscription,
                            &permits,
                            now,
                        )?;
                    }
                } else {
                    subscription.prepare_keyframe(rx);
                    prepared_fallback = true;
                }
            }
        }
        if transport.connected
            && use_cached
            && keyframe_gate.allows(FrameOrigin::Cached, true)
            && subscription.pending_source.is_none()
            && (prepared_fallback || rx.is_empty())
        {
            let keyframe = subscription
                .sender
                .latest_keyframe
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(keyframe) = keyframe {
                if prepared_fallback {
                    subscription.discard_queued_frames(rx);
                }
                last_frame_sequence = None;
                recovering_queue_gap = false;
                let wrote_frame = write_frame(
                    rtc,
                    video_mid,
                    &keyframe,
                    &mut media_clock,
                    None,
                    &mut permits,
                )?;
                if wrote_frame {
                    keyframe_gate.mark_written(FrameOrigin::Cached);
                    next_timeout = drain_outputs(
                        rtc,
                        socket,
                        &mut video_mid,
                        &mut transport,
                        subscription,
                        &permits,
                        now,
                    )?;
                }
            }
        }
        loop {
            match next_video_frame(rx, &mut timing, now) {
                Ok((
                    SessionCommand::Frame {
                        sequence,
                        source,
                        frame,
                    },
                    timing_permit,
                )) => {
                    if timing_permit
                        .as_ref()
                        .is_some_and(|permit| !permit.current(Instant::now()))
                    {
                        continue;
                    }
                    if subscription.finish_negotiated_switch(rtc, video_mid, source, &frame) {
                        media_clock.reset_source();
                        last_frame_sequence = None;
                        recovering_queue_gap = false;
                        received_source_frame = false;
                        keyframe_gate.reset();
                    }
                    if source != subscription.active_source {
                        subscription.record_discarded_frames(1);
                        continue;
                    }
                    if !keyframe_gate.observe_sequence(&mut last_frame_sequence, sequence) {
                        media_clock.reset_source();
                        received_source_frame = false;
                        recovering_queue_gap = true;
                        tracing::debug!(sequence, "WebRTC frame queue gap; waiting for keyframe");
                    }
                    if !received_source_frame {
                        tracing::debug!(
                            codec = ?frame.codec,
                            keyframe = frame.is_keyframe,
                            "received first WebRTC source frame"
                        );
                        received_source_frame = true;
                    }
                    let frame_allowed = keyframe_gate.allows(FrameOrigin::Live, frame.is_keyframe);
                    let wrote_frame = transport.connected
                        && frame_allowed
                        && write_frame(
                            rtc,
                            video_mid,
                            &frame,
                            &mut media_clock,
                            timing_permit.as_ref(),
                            &mut permits,
                        )?;
                    if wrote_frame {
                        keyframe_gate.mark_written(FrameOrigin::Live);
                        recovering_queue_gap = false;
                        subscription.record_written_frame();
                        next_timeout = drain_outputs(
                            rtc,
                            socket,
                            &mut video_mid,
                            &mut transport,
                            subscription,
                            &permits,
                            now,
                        )?;
                    } else if transport.connected && recovering_queue_gap && !frame_allowed {
                        subscription.record_discarded_frames(1);
                        subscription
                            .sender
                            .queue_stats
                            .recovery_drops
                            .fetch_add(1, Ordering::Relaxed);
                        subscription
                            .inner
                            .queue_recovery_drops
                            .fetch_add(1, Ordering::Relaxed);
                    } else {
                        subscription.record_discarded_frames(1);
                    }
                }
                Err(TryRecvError::Disconnected) => break 'session,
                Err(TryRecvError::Empty) => break,
            }
        }

        events.clear();
        let wake = timing
            .deadline()
            .map_or(next_timeout, |due| due.min(next_timeout));
        let poll_now = Instant::now();
        let wake = transport.apply_deadline(wake, poll_now)?;
        let wait_timeout = if socket.is_empty() {
            wake.saturating_duration_since(poll_now)
        } else {
            Duration::ZERO
        };
        poller.wait(&mut events, Some(wait_timeout))?;
        if !socket.is_empty() {
            receive_udp_datagrams(
                rtc,
                socket,
                poller,
                &mut peer_destinations,
                |rtc, batch_now| {
                    next_timeout = drain_outputs(
                        rtc,
                        socket,
                        &mut video_mid,
                        &mut transport,
                        subscription,
                        &permits,
                        batch_now,
                    )?;
                    Ok(())
                },
            )?;
        }

        let now = Instant::now();
        if next_timeout <= now {
            rtc.handle_input(Input::Timeout(now))?;
            next_timeout = drain_outputs(
                rtc,
                socket,
                &mut video_mid,
                &mut transport,
                subscription,
                &permits,
                now,
            )?;
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn receive_api_udp_datagrams<S: DatagramSender + ?Sized>(
    rtc: &mut Rtc,
    socket: &udp_mux::MuxSession,
    poller: &Poller,
    peer_destinations: &mut HashMap<IpAddr, SocketAddr>,
    media: &mut ApiMediaRuntime,
    transport: &mut TransportState,
    control_runtime: &mut ApiControlRuntime,
    drain_target: ApiDrainTarget<'_, S>,
    next_timeout: &mut Instant,
) -> anyhow::Result<()> {
    let mut batch_now = None;
    for received in 0..MAX_UDP_DATAGRAMS_PER_WAKE {
        let Some(datagram) = socket.try_recv() else {
            break;
        };
        let source = datagram.source;
        let packet = datagram.data.as_slice();
        let now = if received & 15 == 0 {
            *batch_now.insert(Instant::now())
        } else {
            batch_now.expect("batch timestamp is initialized on the first datagram")
        };
        if let Some(ice) = media.interactive_ice.as_mut()
            && ice.handle_stun_packet(packet, rtc)
        {
            ice.flush_outputs(socket, poller);
            *next_timeout =
                drain_api_outputs(rtc, drain_target, media, transport, control_runtime, now)?;
            continue;
        }
        let destination = if let Some(destination) = peer_destinations.get(&source.ip()) {
            *destination
        } else {
            let destination = route_local_address(source, socket.local_port())?;
            if peer_destinations.len() >= MAX_PEER_DESTINATIONS {
                peer_destinations.clear();
            }
            peer_destinations.insert(source.ip(), destination);
            destination
        };
        let receive = Receive {
            proto: Protocol::Udp,
            source,
            destination,
            contents: packet.try_into()?,
        };
        rtc.handle_input(Input::Receive(now, receive))?;
        *next_timeout =
            drain_api_outputs(rtc, drain_target, media, transport, control_runtime, now)?;
    }
    assert!(peer_destinations.len() <= MAX_PEER_DESTINATIONS);
    if !socket.is_empty() {
        let _ = poller.notify();
    }
    Ok(())
}

/// Reads at most `MAX_UDP_DATAGRAMS_PER_WAKE` queued datagrams into `rtc` and calls `drain`
/// after each one, as `str0m` requires. The bound keeps media writes and timers running while a
/// peer floods the socket. Datagrams that stay queued wake the next poll.
fn receive_udp_datagrams(
    rtc: &mut Rtc,
    socket: &udp_mux::MuxSession,
    poller: &Poller,
    peer_destinations: &mut HashMap<IpAddr, SocketAddr>,
    mut drain: impl FnMut(&mut Rtc, Instant) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let mut batch_now = None;
    for received in 0..MAX_UDP_DATAGRAMS_PER_WAKE {
        let Some(datagram) = socket.try_recv() else {
            break;
        };
        let source = datagram.source;
        let packet = datagram.data.as_slice();
        // Refresh the clock every 16 datagrams to amortize Instant::now() across bursts.
        let now = if received & 15 == 0 {
            *batch_now.insert(Instant::now())
        } else {
            batch_now.expect("batch timestamp is initialized on the first datagram")
        };
        let destination = if let Some(destination) = peer_destinations.get(&source.ip()) {
            *destination
        } else {
            let destination = route_local_address(source, socket.local_port())?;
            if peer_destinations.len() >= MAX_PEER_DESTINATIONS {
                peer_destinations.clear();
            }
            peer_destinations.insert(source.ip(), destination);
            destination
        };
        let receive = Receive {
            proto: Protocol::Udp,
            source,
            destination,
            contents: packet.try_into()?,
        };
        rtc.handle_input(Input::Receive(now, receive))?;
        drain(rtc, now)?;
    }
    assert!(peer_destinations.len() <= MAX_PEER_DESTINATIONS);
    if !socket.is_empty() {
        let _ = poller.notify();
    }
    Ok(())
}

fn route_local_address(remote: SocketAddr, port: u16) -> std::io::Result<SocketAddr> {
    let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    probe.connect(remote)?;
    Ok(SocketAddr::new(probe.local_addr()?.ip(), port))
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct TransportState {
    connected: bool,
    connect_deadline: Option<Instant>,
    disconnect_grace: DisconnectGrace,
}

impl TransportState {
    fn starting(now: Instant) -> Self {
        Self {
            connected: false,
            connect_deadline: Some(now + ICE_CONNECT_TIMEOUT),
            disconnect_grace: DisconnectGrace::default(),
        }
    }

    const fn on_connected(&mut self) {
        self.connected = true;
        self.connect_deadline = None;
        self.disconnect_grace.on_connected();
    }

    #[cfg(test)]
    fn deadline(&self) -> Option<Instant> {
        match (self.connect_deadline, self.disconnect_grace.deadline()) {
            (Some(connect), Some(disconnect)) => Some(connect.min(disconnect)),
            (Some(connect), None) => Some(connect),
            (None, Some(disconnect)) => Some(disconnect),
            (None, None) => None,
        }
    }

    fn check_expired(&self, now: Instant) -> anyhow::Result<()> {
        if let Some(deadline) = self.connect_deadline
            && now >= deadline
        {
            anyhow::bail!("WebRTC initial connect timeout expired");
        }
        self.disconnect_grace.check_expired(now)
    }

    fn apply_deadline(&self, wake_at: Instant, now: Instant) -> anyhow::Result<Instant> {
        if let Some(deadline) = self.connect_deadline {
            if now >= deadline {
                anyhow::bail!("WebRTC initial connect timeout expired");
            }
            return self
                .disconnect_grace
                .apply_deadline(wake_at.min(deadline), now);
        }
        self.disconnect_grace.apply_deadline(wake_at, now)
    }
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct DisconnectGrace {
    disconnected_since: Option<Instant>,
}

impl DisconnectGrace {
    fn on_event(&mut self, event: &Event, now: Instant) -> anyhow::Result<()> {
        match event {
            Event::Closed => anyhow::bail!("WebRTC transport ended"),
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                self.disconnected_since.get_or_insert(now);
            }
            Event::IceConnectionStateChange(
                IceConnectionState::Connected | IceConnectionState::Completed,
            )
            | Event::Connected => self.on_connected(),
            _ => {}
        }
        Ok(())
    }

    const fn on_connected(&mut self) {
        self.disconnected_since = None;
    }

    fn deadline(&self) -> Option<Instant> {
        self.disconnected_since
            .map(|since| since + ICE_DISCONNECT_GRACE)
    }

    fn check_expired(&self, now: Instant) -> anyhow::Result<()> {
        if let Some(deadline) = self.deadline()
            && now >= deadline
        {
            anyhow::bail!("WebRTC ICE disconnect grace expired");
        }
        Ok(())
    }

    fn apply_deadline(&self, wake_at: Instant, now: Instant) -> anyhow::Result<Instant> {
        self.check_expired(now)?;
        Ok(self
            .deadline()
            .map_or(wake_at, |deadline| wake_at.min(deadline)))
    }
}

fn map_api_transport_end<T>(
    result: anyhow::Result<T>,
    permits: &TransportPermits,
) -> anyhow::Result<T> {
    match result {
        Ok(value) => Ok(value),
        Err(error) => {
            permits.send(|| Ok(()))?;
            Err(error)
        }
    }
}

fn drain_outputs<S: DatagramSender + ?Sized>(
    rtc: &mut Rtc,
    socket: &S,
    video_mid: &mut Option<Mid>,
    transport: &mut TransportState,
    subscription: &SourceSubscription,
    permits: &TransportPermits,
    now: Instant,
) -> anyhow::Result<Instant> {
    loop {
        match rtc.poll_output()? {
            Output::Timeout(deadline) => return Ok(deadline),
            Output::Transmit(transmit) => {
                let sent = send_datagram(permits, socket, &transmit.contents, transmit.destination);
                rtc.recycle(transmit);
                sent?;
            }
            Output::Event(event @ (Event::Closed | Event::IceConnectionStateChange(_))) => {
                transport.disconnect_grace.on_event(&event, now)?;
            }
            Output::Event(Event::Connected) => {
                transport.on_connected();
                tracing::debug!("WebRTC session connected");
            }
            Output::Event(Event::MediaAdded(media)) if media.kind == MediaKind::Video => {
                let payloads = rtc
                    .writer(media.mid)
                    .map(|writer| {
                        writer
                            .payload_params()
                            .map(|params| (params.pt(), params.spec().codec, params.resend()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                tracing::debug!(?media, ?payloads, "WebRTC video media negotiated");
                *video_mid = Some(media.mid);
            }
            Output::Event(Event::EgressBitrateEstimate(estimate)) => {
                let bitrate = match estimate {
                    BweKind::Twcc { estimate, .. } | BweKind::Remb { estimate, .. } => estimate,
                    _ => continue,
                };
                subscription.update_estimate(bitrate);
                tracing::trace!(%bitrate, "WebRTC egress bitrate estimate updated");
            }
            Output::Event(_) => {}
        }
    }
}

#[cfg(test)]
fn control_reply(
    binary: bool,
    payload: &[u8],
    handler: Option<&dyn ControlRequestHandler>,
) -> EnvelopeDispatch {
    let request = match decode_control_request(binary, payload) {
        Ok(request) => request,
        Err(error) => {
            return control_error(error.request_id, ErrorCode::InvalidRequest, error.message);
        }
    };
    let dispatch = if let Some(handler) = handler {
        handler.handle(request)
    } else {
        unavailable_control_dispatch(request.request_id)
    };
    envelope_dispatch(dispatch)
}

fn api_control_reply(
    binary: bool,
    payload: &[u8],
    handler: Option<&dyn ControlRequestHandler>,
    control: &ApiSessionControl,
    media: &mut ApiMediaRuntime,
) -> EnvelopeDispatch {
    let request = match decode_control_request(binary, payload) {
        Ok(request) => request,
        Err(error) => {
            return control_error(error.request_id, ErrorCode::InvalidRequest, error.message);
        }
    };
    let request_id = request.request_id;
    let Some(handler) = handler else {
        return envelope_dispatch(unavailable_control_dispatch(request_id));
    };
    if let Err(error) = handler.authorize_session_command(control.session_id, &request) {
        return authorization_control_dispatch(request_id, error, control);
    }
    let dispatch = match request.command.as_ref() {
        Some(keeppeek_proto::request::Command::SubscribeMedia(subscribe)) => {
            if handler.has_event_subscription(control.session_id, &subscribe.subscription_id) {
                return envelope_dispatch(failed_control_dispatch(
                    request_id,
                    ErrorCode::InvalidRequest,
                    "subscription replacement must keep its target kind",
                ));
            }
            match handler
                .resolve_media_subscription(subscribe)
                .and_then(|plan| media.subscribe(control, subscribe, plan))
            {
                Ok(result) => ControlDispatch {
                    response: ControlResponse {
                        request_id,
                        result: Some(control_response::Result::Ok(keeppeek_proto::Ok {
                            result: Some(keeppeek_proto::ok::Result::SubscriptionResult(result)),
                        })),
                    },
                    after_send: None,
                    data_messages: Vec::new(),
                    notifications: Vec::new(),
                },
                Err(error) => failed_control_dispatch(request_id, error.code, error.message),
            }
        }
        Some(keeppeek_proto::request::Command::SubscribeEvents(subscribe))
            if media.has_subscription(&subscribe.subscription_id) =>
        {
            failed_control_dispatch(
                request_id,
                ErrorCode::InvalidRequest,
                "subscription replacement must keep its target kind",
            )
        }
        Some(keeppeek_proto::request::Command::Unsubscribe(unsubscribe)) => {
            media.unsubscribe(control, &unsubscribe.subscription_ids);
            for subscription_id in &unsubscribe.subscription_ids {
                media.cancel_event_subscription(subscription_id);
            }
            handler.unsubscribe_for_session(control.session_id, &unsubscribe.subscription_ids);
            ControlDispatch {
                response: ControlResponse {
                    request_id,
                    result: Some(control_response::Result::Ok(keeppeek_proto::Ok {
                        result: None,
                    })),
                },
                after_send: None,
                data_messages: Vec::new(),
                notifications: Vec::new(),
            }
        }
        _ => {
            let event_subscription_id = match request.command.as_ref() {
                Some(keeppeek_proto::request::Command::SubscribeEvents(subscribe)) => {
                    Some(subscribe.subscription_id.clone())
                }
                _ => None,
            };
            let data_group = control_data_group(request.command.as_ref());
            let dispatch = handler.handle_for_session(control.session_id, request);
            if matches!(
                dispatch.response.result,
                Some(control_response::Result::Ok(_))
            ) {
                if let Some(subscription_id) = event_subscription_id {
                    media.cancel_event_subscription(&subscription_id);
                }
                if let Some(data_group) = data_group {
                    media.cancel_control_group(&data_group);
                }
            }
            dispatch
        }
    };
    envelope_dispatch(dispatch)
}

fn authorization_control_dispatch(
    request_id: u64,
    error: ControlHandlerError,
    control: &ApiSessionControl,
) -> EnvelopeDispatch {
    let mut dispatch = failed_control_dispatch(request_id, error.code, error.message);
    if error.close_session {
        dispatch.after_send = Some(control.close_after_send());
    }
    envelope_dispatch(dispatch)
}

pub fn frame_step_group(cursor: &str) -> String {
    format!("frame-step:{cursor}")
}

fn control_data_group(command: Option<&keeppeek_proto::request::Command>) -> Option<String> {
    match command? {
        keeppeek_proto::request::Command::StoredMediaCommand(command) => {
            use keeppeek_proto::stored_media_command::Action;
            match command.action.as_ref()? {
                Action::Open(open) => Some(format!("stored:{}", open.stored_media_id)),
                Action::Seek(seek) => Some(format!("stored:{}", seek.stored_media_id)),
                Action::StepFrame(step) => Some(frame_step_group(&step.stored_media_id)),
                Action::SetPlayback(update) if update.playing == Some(true) => {
                    Some(frame_step_group(&update.stored_media_id))
                }
                Action::Close(close) => Some(format!("stored:{}", close.stored_media_id)),
                Action::QueryTimeline(query) => Some(format!("query:{}", query.query_id)),
                Action::CancelTimelineQuery(cancel) => Some(format!("query:{}", cancel.query_id)),
                Action::FetchTimelapseSamples(fetch) => {
                    Some(format!("timelapse:{}", fetch.transfer_id))
                }
                Action::CancelTimelapseSamples(cancel) => {
                    Some(format!("timelapse:{}", cancel.transfer_id))
                }
                Action::PlanTimelapse(_) | Action::SetPlayback(_) | Action::Refill(_) => None,
            }
        }
        keeppeek_proto::request::Command::ExportCommand(command) => {
            use keeppeek_proto::export_command::Action;
            match command.action.as_ref()? {
                Action::Download(download) => Some(format!("export:{}", download.job_id)),
                Action::Cancel(cancel) => Some(format!("export:{}", cancel.job_id)),
                _ => None,
            }
        }
        keeppeek_proto::request::Command::EventSearchCommand(command) => {
            use keeppeek_proto::event_search_command::Action;
            match command.action.as_ref()? {
                Action::Query(query) => Some(format!("event-search-query:{}", query.query_id)),
                Action::CancelQuery(cancel) => {
                    Some(format!("event-search-query:{}", cancel.query_id))
                }
                Action::FetchMedia(fetch) => {
                    Some(format!("event-search-media:{}", fetch.transfer_id))
                }
                Action::CancelMedia(cancel) => {
                    Some(format!("event-search-media:{}", cancel.transfer_id))
                }
                Action::ReplaceTerms(_)
                | Action::SetEmbedding(_)
                | Action::DeleteEmbedding(_)
                | Action::ListSavedSearches(_)
                | Action::SaveSearch(_)
                | Action::DeleteSavedSearch(_) => None,
            }
        }
        _ => None,
    }
}

fn decode_control_request(
    binary: bool,
    payload: &[u8],
) -> Result<keeppeek_proto::Request, ControlDecodeError> {
    if !binary {
        return Err(ControlDecodeError {
            request_id: 0,
            message: "control messages must be binary",
        });
    }
    if payload.len() > MAX_CONTROL_MESSAGE_BYTES {
        return Err(ControlDecodeError {
            request_id: 0,
            message: "control message exceeds 64 KiB",
        });
    }
    let Ok(envelope) = ControlEnvelope::decode(payload) else {
        return Err(ControlDecodeError {
            request_id: 0,
            message: "invalid control envelope",
        });
    };
    let Some(control_envelope::Message::Request(request)) = envelope.message else {
        return Err(ControlDecodeError {
            request_id: 0,
            message: "expected a control request",
        });
    };
    if request.command.is_none() {
        return Err(ControlDecodeError {
            request_id: request.request_id,
            message: "control request has no command",
        });
    }
    Ok(request)
}

fn api_data_message(
    binary: bool,
    payload: &[u8],
    handler: Option<&dyn ControlRequestHandler>,
    session_id: SessionId,
    channel: keeppeek_proto::DataChannelKind,
) -> Result<(), ControlHandlerError> {
    if !binary {
        return Err(ControlHandlerError::new(
            ErrorCode::InvalidRequest,
            "data messages must be binary",
        ));
    }
    if payload.len() > MAX_DATA_MESSAGE_BYTES {
        return Err(ControlHandlerError::new(
            ErrorCode::InvalidRequest,
            "data message exceeds 64 KiB",
        ));
    }
    let message = keeppeek_proto::Message::decode(payload)
        .map_err(|_| ControlHandlerError::new(ErrorCode::InvalidRequest, "invalid data message"))?;
    if message.message.is_none() {
        return Err(ControlHandlerError::new(
            ErrorCode::InvalidRequest,
            "data message has no payload",
        ));
    }
    let handler = handler.ok_or_else(|| {
        ControlHandlerError::new(ErrorCode::Unavailable, "data service is unavailable")
    })?;
    handler.handle_data_for_session(session_id, channel, message)
}

fn unavailable_control_dispatch(request_id: u64) -> ControlDispatch {
    failed_control_dispatch(
        request_id,
        ErrorCode::Unavailable,
        "control service is unavailable",
    )
}

fn failed_control_dispatch(
    request_id: u64,
    code: ErrorCode,
    message: impl Into<String>,
) -> ControlDispatch {
    ControlDispatch {
        response: ControlResponse {
            request_id,
            result: Some(control_response::Result::Error(ControlError {
                code: code as i32,
                message: message.into(),
                details: Vec::new(),
            })),
        },
        after_send: None,
        data_messages: Vec::new(),
        notifications: Vec::new(),
    }
}

fn envelope_dispatch(dispatch: ControlDispatch) -> EnvelopeDispatch {
    EnvelopeDispatch {
        envelope: ControlEnvelope {
            message: Some(control_envelope::Message::Response(dispatch.response)),
        },
        after_send: dispatch.after_send,
        data_messages: dispatch.data_messages,
        notifications: dispatch.notifications,
    }
}

fn control_error(request_id: u64, code: ErrorCode, message: &str) -> EnvelopeDispatch {
    EnvelopeDispatch {
        envelope: ControlEnvelope {
            message: Some(control_envelope::Message::Response(ControlResponse {
                request_id,
                result: Some(control_response::Result::Error(ControlError {
                    code: code as i32,
                    message: message.to_owned(),
                    details: Vec::new(),
                })),
            })),
        },
        after_send: None,
        data_messages: Vec::new(),
        notifications: Vec::new(),
    }
}

struct MediaClock {
    first_timestamp: Option<Duration>,
    first_received_at: Option<Instant>,
    source_base_media_time: u64,
    last_media_time: Option<u64>,
    h264_profile_level_id: Option<u32>,
    next_seq_no: u64,
    next_frame_number: u16,
}

impl Default for MediaClock {
    fn default() -> Self {
        Self {
            first_timestamp: None,
            first_received_at: None,
            source_base_media_time: 0,
            last_media_time: None,
            h264_profile_level_id: None,
            // RFC 3550 s5.1: start with an unpredictable sequence number, keeping top bit clear so initial ROC=0.
            next_seq_no: u64::from(rand::random::<u16>() & 0x7FFF),
            next_frame_number: 0,
        }
    }
}

impl MediaClock {
    fn reset_source(&mut self) {
        self.first_timestamp = None;
        self.first_received_at = None;
        self.h264_profile_level_id = None;
        self.source_base_media_time = self
            .last_media_time
            .map_or(0, |last| last.saturating_add(DEFAULT_FRAME_TICKS));
    }

    fn media_time(&mut self, frame: &MediaFrame) -> u64 {
        let base_received_at = *self.first_received_at.get_or_insert(frame.received_at);
        let fallback = self
            .source_base_media_time
            .saturating_add(duration_to_ticks(
                frame
                    .received_at
                    .saturating_duration_since(base_received_at),
                90_000,
            ));
        let mut media_time = frame.timestamp.map_or(fallback, |timestamp| {
            let base = *self.first_timestamp.get_or_insert(timestamp);
            self.source_base_media_time
                .saturating_add(duration_to_ticks(timestamp.saturating_sub(base), 90_000))
        });
        if let Some(last) = self.last_media_time
            && media_time <= last
        {
            media_time = last.saturating_add(DEFAULT_FRAME_TICKS);
        }
        self.last_media_time = Some(media_time);
        media_time
    }
}

fn negotiated_video_payload_type(
    rtc: &mut Rtc,
    video_mid: Option<Mid>,
    source_codec: VideoCodec,
    h264_profile_level_id: Option<u32>,
) -> Option<str0m::media::Pt> {
    let mid = video_mid?;
    let codec = match source_codec {
        VideoCodec::H264 => Codec::H264,
        VideoCodec::H265 => Codec::H265,
    };
    rtc.writer(mid).and_then(|writer| {
        let exact = writer
            .payload_params()
            .find(|params| {
                if params.spec().codec != codec {
                    return false;
                }
                if codec != Codec::H264 {
                    return true;
                }
                if params.spec().format.packetization_mode != Some(1) {
                    return false;
                }
                h264_profile_level_id.is_none_or(|source_profile_level_id| {
                    params
                        .spec()
                        .format
                        .profile_level_id
                        .is_some_and(|payload_profile_level_id| {
                            h264_profiles_match(source_profile_level_id, payload_profile_level_id)
                        })
                })
            })
            .map(|params| params.pt());
        if exact.is_some() || codec != Codec::H264 {
            return exact;
        }
        let source_profile_level_id = h264_profile_level_id?;
        writer
            .payload_params()
            .find(|params| {
                params.spec().codec == Codec::H264
                    && params.spec().format.packetization_mode == Some(1)
                    && params.spec().format.profile_level_id.is_some_and(
                        |payload_profile_level_id| {
                            h264_payload_accepts_source_profile(
                                source_profile_level_id,
                                payload_profile_level_id,
                            )
                        },
                    )
            })
            .map(|params| params.pt())
    })
}

fn write_frame(
    rtc: &mut Rtc,
    video_mid: Option<Mid>,
    frame: &MediaFrame,
    media_clock: &mut MediaClock,
    timing: Option<&live_timing::DeliveryPermit>,
    permits: &mut TransportPermits,
) -> anyhow::Result<bool> {
    write_frame_with_motion(rtc, video_mid, frame, media_clock, timing, permits, None)
}

fn write_frame_with_motion(
    rtc: &mut Rtc,
    video_mid: Option<Mid>,
    frame: &MediaFrame,
    media_clock: &mut MediaClock,
    timing: Option<&live_timing::DeliveryPermit>,
    permits: &mut TransportPermits,
    motion: Option<motion::MotionExtension>,
) -> anyhow::Result<bool> {
    let wrote = match &frame.data.permit {
        Some(permit) => permit
            .deliver(|| write_permitted_frame(rtc, video_mid, frame, media_clock, timing, motion))
            .transpose()?
            .unwrap_or(false),
        None => write_permitted_frame(rtc, video_mid, frame, media_clock, timing, motion)?,
    };
    if wrote {
        permits.remember(frame.data.permit.as_ref())?;
    }
    Ok(wrote)
}

fn write_permitted_frame(
    rtc: &mut Rtc,
    video_mid: Option<Mid>,
    frame: &MediaFrame,
    media_clock: &mut MediaClock,
    timing: Option<&live_timing::DeliveryPermit>,
    motion: Option<motion::MotionExtension>,
) -> anyhow::Result<bool> {
    let Some(mid) = video_mid else {
        return Ok(false);
    };
    if timing.is_some_and(|permit| !permit.current(Instant::now())) {
        return Ok(false);
    }
    if matches!(frame.codec, VideoCodec::H264)
        && frame.is_keyframe
        && let Some(profile_level_id) = frame.data.h264_profile_level_id()
    {
        media_clock.h264_profile_level_id = Some(profile_level_id);
    }
    let Some(payload_type) = negotiated_video_payload_type(
        rtc,
        video_mid,
        frame.codec,
        media_clock.h264_profile_level_id,
    ) else {
        return Ok(false);
    };

    let packets = frame.data.rtp_packets(frame.codec);
    if packets.is_empty() {
        return Ok(false);
    }
    if timing.is_some_and(|permit| !permit.current(Instant::now())) {
        return Ok(false);
    }
    let mut direct = rtc.direct_api();
    let Some(stream_tx) = direct.stream_tx_by_mid(mid, None) else {
        return Ok(false);
    };
    let first_write = media_clock.last_media_time.is_none();
    let media_time = media_clock.media_time(frame) as u32;
    let frame_number = media_clock.next_frame_number;
    media_clock.next_frame_number = media_clock.next_frame_number.wrapping_add(1);
    let packet_count = packets.len();
    for (idx, rtp_payload) in packets.iter().enumerate() {
        let start_of_frame = idx == 0;
        let end_of_frame = idx + 1 == packet_count;
        let seq_no = SeqNo::from(media_clock.next_seq_no);
        media_clock.next_seq_no = media_clock.next_seq_no.wrapping_add(1);
        let mut ext_vals = ExtensionValues::default();
        ext_vals
            .user_values
            .set(dependency_descriptor::DependencyDescriptor {
                start_of_frame,
                end_of_frame,
                is_keyframe: frame.is_keyframe,
                frame_number,
            });
        if let Some(motion) = motion {
            ext_vals.user_values.set(motion);
        }
        stream_tx.write_rtp(
            RtpWrite::new(
                payload_type,
                seq_no,
                media_time,
                frame.received_at,
                Arc::clone(rtp_payload),
            )
            .marker(end_of_frame)
            .ext_vals(ext_vals)
            .nackable(true),
        );
    }
    if first_write {
        tracing::debug!(codec = ?frame.codec, ?payload_type, "wrote first WebRTC video frame");
    }
    Ok(true)
}

#[cfg(any(test, feature = "test-support"))]
impl WebRtc {
    pub fn stage_api_session_pump(&self, session_id: SessionId) -> impl FnMut() -> Vec<Vec<u8>> {
        let (data_tx, data_rx) = bounded(API_DATA_QUEUE_CAPACITY);
        let control = Arc::new(ApiSessionControl {
            session_id,
            inner: self.live.inner.clone(),
            recording_demand: None,
            poller: Arc::new(Poller::new().expect("test poller must build")),
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        });
        self.live.inner.sessions.insert_api(session_id, control);
        let mut media = ApiMediaRuntime::default();
        move || {
            drain_api_session_commands(&data_rx, &mut media);
            let mut payloads = Vec::new();
            media
                .flush_control_notifications(|bytes: &[u8]| {
                    payloads.push(bytes.to_vec());
                    Ok(true)
                })
                .expect("test flush must succeed");
            payloads
        }
    }

    pub fn remove_api_session(&self, session_id: SessionId) {
        self.live.inner.sessions.remove_api(session_id);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub struct TestApiSessionNotifications(Receiver<ApiSessionCommand>);

#[cfg(any(test, feature = "test-support"))]
impl TestApiSessionNotifications {
    pub fn recv_notification_timeout(
        &self,
        timeout: Duration,
    ) -> Option<keeppeek_proto::Notification> {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.0.recv_timeout(remaining) {
                Ok(ApiSessionCommand::Notification(notification)) => return Some(*notification),
                Ok(_) => continue,
                Err(_) => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keeppeek_proto as proto;

    fn fixture_video_keyframe(name: &str, media_type: mp4::MediaType) -> Bytes {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../test-camera/testdata")
            .join(name);
        let mut reader = mp4::read_mp4(std::fs::File::open(path).unwrap()).unwrap();
        let (&track_id, track) = reader
            .tracks()
            .iter()
            .find(|(_, track)| track.media_type().ok() == Some(media_type))
            .unwrap();
        let config = track.media_config_for_description(1).unwrap();
        let sample = (1..=track.sample_count())
            .find_map(|sample_id| {
                let sample = reader.read_sample(track_id, sample_id).unwrap().unwrap();
                sample.is_sync.then_some(sample)
            })
            .unwrap();
        let mut data = Vec::new();
        let mut append = |nal: &[u8]| {
            data.extend_from_slice(&u32::try_from(nal.len()).unwrap().to_be_bytes());
            data.extend_from_slice(nal);
        };
        match config {
            mp4::MediaConfig::AvcConfig(config) => {
                append(&config.seq_param_set);
                append(&config.pic_param_set);
            }
            mp4::MediaConfig::HevcConfig(config) => {
                append(&config.vps);
                append(&config.sps);
                append(&config.pps);
            }
            _ => panic!("fixture must use H.264 or H.265"),
        }
        data.extend_from_slice(&sample.bytes);
        Bytes::from(data)
    }

    fn live_frame(is_keyframe: bool) -> MediaFrame {
        live_frame_at(is_keyframe, Instant::now(), 4)
    }

    fn test_source() -> Source {
        Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Sub,
        }
    }

    fn live_frame_at(is_keyframe: bool, received_at: Instant, bytes: usize) -> MediaFrame {
        MediaFrame {
            codec: VideoCodec::H264,
            is_keyframe,
            received_at,
            timestamp: None,
            data: test_media_frame_data(MediaFrameData::new(Bytes::from(vec![0; bytes]))),
        }
    }

    fn test_event_data_message() -> keeppeek_proto::Message {
        keeppeek_proto::Message {
            message: Some(keeppeek_proto::message::Message::Event(
                keeppeek_proto::EventMessage {
                    message: Some(keeppeek_proto::event_message::Message::Attachment(
                        keeppeek_proto::EventAttachmentChunk {
                            context: Some(
                                keeppeek_proto::event_attachment_chunk::Context::PublicationId(
                                    "publication-1".to_owned(),
                                ),
                            ),
                            event_id: "event-1".to_owned(),
                            revision: 1,
                            attachment_id: "snapshot-1".to_owned(),
                            attachment_type: "snapshot".to_owned(),
                            content_type: "image/jpeg".to_owned(),
                            ordinal: 0,
                            timestamp: None,
                            sequence: 1,
                            chunk_index: 0,
                            chunk_count: 1,
                            payload: vec![0xff, 0xd8, 0xff, 0xd9],
                        },
                    )),
                },
            )),
        }
    }

    #[test]
    fn h264_profile_is_read_from_sps() {
        let frame = MediaFrameData::new(Bytes::from_static(&[0, 0, 0, 4, 0x67, 0x42, 0xc0, 0x1f]));

        assert_eq!(frame.h264_profile_level_id(), Some(0x42c01f));
    }

    #[test]
    fn constrained_baseline_matches_a_constrained_payload() {
        assert!(h264_profiles_match(0x42c01f, 0x42e01f));
        assert!(!h264_profiles_match(0x42c01f, 0x42001f));
    }

    #[test]
    fn desired_egress_bitrate_accounts_for_peak_frame_delivery() {
        assert_eq!(
            desired_egress_bitrate(512_000, 75 * 1024).as_u64(),
            6_144_000
        );
        assert_eq!(desired_egress_bitrate(512_000, 0).as_u64(), 640_000);
    }

    #[test]
    fn desired_egress_bitrate_respects_the_safety_cap() {
        assert_eq!(
            desired_egress_bitrate(8_000_000, 2 * 1024 * 1024),
            MAX_DESIRED_BITRATE
        );
    }

    #[test]
    fn data_cancellation_targets_the_matching_outbound_group() {
        use keeppeek_proto::{event_search_command, request, stored_media_command};

        let group = |action| {
            control_data_group(Some(&request::Command::EventSearchCommand(
                keeppeek_proto::EventSearchCommand {
                    action: Some(action),
                },
            )))
        };
        assert_eq!(
            group(event_search_command::Action::Query(
                keeppeek_proto::QueryEvents {
                    query_id: "query-1".to_owned(),
                    ..Default::default()
                },
            )),
            Some("event-search-query:query-1".to_owned())
        );
        assert_eq!(
            group(event_search_command::Action::CancelQuery(
                keeppeek_proto::CancelEventSearchQuery {
                    query_id: "query-1".to_owned(),
                },
            )),
            Some("event-search-query:query-1".to_owned())
        );
        assert_eq!(
            group(event_search_command::Action::FetchMedia(
                keeppeek_proto::FetchEventSearchMedia {
                    transfer_id: "media-1".to_owned(),
                    ..Default::default()
                },
            )),
            Some("event-search-media:media-1".to_owned())
        );
        assert_eq!(
            group(event_search_command::Action::CancelMedia(
                keeppeek_proto::CancelEventSearchMedia {
                    transfer_id: "media-1".to_owned(),
                },
            )),
            Some("event-search-media:media-1".to_owned())
        );

        let timeline_group = |action| {
            control_data_group(Some(&request::Command::StoredMediaCommand(
                keeppeek_proto::StoredMediaCommand {
                    action: Some(action),
                },
            )))
        };
        assert_eq!(
            timeline_group(stored_media_command::Action::QueryTimeline(
                keeppeek_proto::QueryStoredMediaTimeline {
                    query_id: "timeline-1".to_owned(),
                    ..Default::default()
                },
            )),
            Some("query:timeline-1".to_owned())
        );
        assert_eq!(
            timeline_group(stored_media_command::Action::CancelTimelineQuery(
                keeppeek_proto::CancelStoredMediaTimelineQuery {
                    query_id: "timeline-1".to_owned(),
                },
            )),
            Some("query:timeline-1".to_owned())
        );
    }

    #[test]
    fn frame_step_cancellation_preserves_playback_and_unrelated_cursors() {
        use keeppeek_proto::{self, request, stored_media_command::Action};
        let step = || {
            Action::StepFrame(proto::StepStoredFrame {
                stored_media_id: "front".into(),
                ..Default::default()
            })
        };
        let resume = || {
            Action::SetPlayback(proto::SetStoredMediaPlayback {
                stored_media_id: "front".into(),
                playing: Some(true),
                ..Default::default()
            })
        };
        let close = || {
            Action::Close(proto::CloseStoredMedia {
                stored_media_id: "front".into(),
            })
        };
        for (action, keep_playback) in [(step(), true), (resume(), true), (close(), false)] {
            let mut media = ApiMediaRuntime::default();
            let groups = [
                String::from("stored:front"),
                frame_step_group("front"),
                String::from("stored:garage"),
                frame_step_group("garage"),
            ];
            media
                .enqueue(
                    groups
                        .iter()
                        .map(|group| OutboundDataMessage {
                            permit: None,
                            target: DataChannelTarget::Reliable,
                            group: group.clone(),
                            message: test_event_data_message(),
                        })
                        .collect(),
                )
                .unwrap();
            let group = control_data_group(Some(&request::Command::StoredMediaCommand(
                proto::StoredMediaCommand {
                    action: Some(action),
                },
            )))
            .unwrap();
            media.cancel_control_group(&group);
            let remaining: Vec<_> = media.outbound.iter().map(QueuedApiData::group).collect();
            let mut expected = vec!["stored:garage", "frame-step:garage"];
            if keep_playback {
                expected.insert(0, "stored:front");
            }
            assert_eq!(remaining, expected);
            assert_eq!(
                media.outbound_bytes,
                expected.len() * test_event_data_message().encoded_len()
            );
        }
    }

    #[test]
    fn cancelled_or_expired_frame_chunks_cannot_cross_a_backpressured_channel() {
        let start = Instant::now();
        let deadline = start + Duration::from_secs(60);
        let cancelled = Arc::new(AtomicBool::new(false));
        let (tx, rx) = bounded(3);
        for (id, flag, end) in [
            ("resumed", cancelled.clone(), None),
            ("expired", Arc::new(AtomicBool::new(false)), Some(deadline)),
            ("active", Arc::new(AtomicBool::new(false)), None),
        ] {
            tx.send(ApiSessionCommand::Data {
                message: Box::new(OutboundDataMessage {
                    permit: None,
                    target: DataChannelTarget::Reliable,
                    group: frame_step_group(id),
                    message: test_event_data_message(),
                }),
                lifetime: ApiDataLifetime {
                    cancelled: flag,
                    deadline: end,
                },
            })
            .unwrap();
        }
        let mut media = ApiMediaRuntime::default();
        drain_api_session_commands(&rx, &mut media);
        assert_eq!(media.outbound.len(), 3);
        let bytes = test_event_data_message().encoded_len();
        assert!(bytes > 0);
        media.flush_data_queue(|| start, |_, _| Ok(false)).unwrap();
        assert_eq!(media.outbound_bytes, 3 * bytes);
        cancelled.store(true, Ordering::Release);
        let mut calls = 0;
        media
            .flush_data_queue(
                || deadline,
                |_, data| {
                    calls += 1;
                    assert_eq!(data.len(), bytes);
                    Ok(true)
                },
            )
            .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(media.outbound_bytes, 0);
        assert!(media.outbound.is_empty());
    }

    #[test]
    fn cancelled_background_data_never_enters_the_outbound_queue() {
        let (tx, rx) = bounded(4);
        let active = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(true));
        for (group, token) in [
            ("event-search-query:active", active.clone()),
            ("event-search-query:cancelled", cancelled),
        ] {
            tx.send(ApiSessionCommand::Data {
                message: Box::new(OutboundDataMessage {
                    permit: None,
                    target: DataChannelTarget::Reliable,
                    group: group.to_owned(),
                    message: keeppeek_proto::Message::default(),
                }),
                lifetime: ApiDataLifetime {
                    cancelled: token,
                    deadline: None,
                },
            })
            .unwrap();
        }
        let mut media = ApiMediaRuntime::default();
        drain_api_session_commands(&rx, &mut media);
        assert_eq!(media.outbound.len(), 1);
        assert_eq!(media.outbound[0].group(), "event-search-query:active");
        active.store(true, Ordering::Release);
        media.cancel_group("event-search-query:active");
        assert!(media.outbound.is_empty());
        tx.send(ApiSessionCommand::Data {
            message: Box::new(OutboundDataMessage {
                permit: None,
                target: DataChannelTarget::Reliable,
                group: "event-search-query:active".to_owned(),
                message: keeppeek_proto::Message::default(),
            }),
            lifetime: ApiDataLifetime {
                cancelled: active,
                deadline: None,
            },
        })
        .unwrap();
        let completed = Arc::new(AtomicBool::new(false));
        let completed_from_queue = completed.clone();
        tx.send(ApiSessionCommand::Complete {
            group: "event-search-query:active".to_owned(),
            completion: ApiDataCompletion::new(Box::new(move || {
                completed_from_queue.store(true, Ordering::Release);
            })),
        })
        .unwrap();
        drain_api_session_commands(&rx, &mut media);
        assert_eq!(media.outbound.len(), 1);
        let QueuedApiData::Complete { group, completion } = media.outbound.pop_front().unwrap()
        else {
            panic!("completion marker must follow cancelled data");
        };
        assert_eq!(group, "event-search-query:active");
        completion.finish();
        assert!(completed.load(Ordering::Acquire));
    }

    #[test]
    fn background_data_waits_at_the_outbound_byte_limit() {
        let (tx, rx) = bounded(2);
        tx.send(ApiSessionCommand::Data {
            message: Box::new(OutboundDataMessage {
                permit: None,
                target: DataChannelTarget::Reliable,
                group: "event-search-media:waiting".to_owned(),
                message: keeppeek_proto::Message::default(),
            }),
            lifetime: ApiDataLifetime {
                cancelled: Arc::new(AtomicBool::new(false)),
                deadline: None,
            },
        })
        .unwrap();
        let mut media = ApiMediaRuntime::default();
        media
            .outbound
            .push_back(QueuedApiData::Message(QueuedDataMessage {
                target: DataChannelTarget::Reliable,
                group: "full".to_owned(),
                lifetime: None,
                payload: GuardedMedia {
                    value: keeppeek_media_core::buffer_pool::adopt(
                        vec![0; API_BACKGROUND_OUTBOUND_MAX_BYTES],
                    ),
                    timing: None,
                    permit: None,
                },
            }));
        media.outbound_bytes = API_BACKGROUND_OUTBOUND_MAX_BYTES;

        drain_api_session_commands(&rx, &mut media);
        assert_eq!(rx.len(), 1);
        media.cancel_group("full");
        drain_api_session_commands(&rx, &mut media);
        assert!(rx.is_empty());
        assert_eq!(media.outbound.len(), 1);
        assert_eq!(media.outbound[0].group(), "event-search-media:waiting");
    }

    #[test]
    fn media_clock_rebases_each_source_onto_one_output_timeline() {
        let now = Instant::now();
        let mut clock = MediaClock::default();
        let mut low_keyframe = live_frame_at(true, now, 4);
        low_keyframe.timestamp = Some(Duration::from_secs(10));
        let mut low_delta = live_frame_at(false, now + Duration::from_millis(67), 4);
        low_delta.timestamp = Some(Duration::from_secs(10) + Duration::from_nanos(66_666_667));

        assert_eq!(clock.media_time(&low_keyframe), 0);
        assert_eq!(clock.media_time(&low_delta), 6_000);

        clock.reset_source();
        let mut high_keyframe = live_frame_at(true, now + Duration::from_secs(1), 4);
        high_keyframe.timestamp = Some(Duration::from_secs(42));
        let mut high_delta = live_frame_at(false, now + Duration::from_millis(40), 4);
        high_delta.timestamp = Some(Duration::from_secs(42) + Duration::from_millis(40));

        assert_eq!(clock.media_time(&high_keyframe), 9_000);
        assert_eq!(clock.media_time(&high_delta), 12_600);
    }

    #[test]
    fn candidate_list_always_supports_local_browser() {
        assert!(candidate_addresses().contains(&Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn session_rtc_config_enables_snap_and_automatic_dtls() {
        assert_eq!(rtc_config().dtls_version(), DtlsVersion::Auto);
        assert!(
            test_api_offer()
                .to_sdp_string()
                .lines()
                .any(|line| line.starts_with("a=sctp-init:"))
        );
    }

    #[test]
    fn loopback_route_uses_session_port() {
        let destination =
            route_local_address(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 9), 12_345)
                .unwrap();

        assert_eq!(destination, SocketAddr::from(([127, 0, 0, 1], 12_345)));
    }

    #[test]
    fn configured_recording_demand_can_hold_session_activity() {
        let demand = RecordingDemand::new(std::time::Duration::ZERO);
        let webrtc = WebRtc::with_recording_demand(demand.clone());
        let guard = webrtc
            .recording_demand
            .as_ref()
            .map(|recording_demand| recording_demand.acquire("front-door/main"));

        assert!(demand.is_active("front-door/main"));
        drop(guard);
        assert!(!demand.is_active("front-door/main"));
    }

    #[test]
    fn full_session_queue_preserves_latest_keyframe() {
        let (tx, rx) = bounded(1);
        let latest_keyframe = Arc::new(Mutex::new(None));
        let sender = SessionSender {
            id: SessionId(1),
            track_id: None,
            tx,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: Arc::new(AtomicUsize::new(0)),
            latest_keyframe: latest_keyframe.clone(),
            control: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        sender
            .try_send(0, test_source(), live_frame(false))
            .unwrap();

        assert!(matches!(
            sender.try_send(1, test_source(), live_frame(true)),
            Err(TrySendError::Full(_))
        ));
        assert!(
            latest_keyframe
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(|frame| frame.is_keyframe)
        );
        assert_eq!(sender.tx.len(), 1);
        assert_eq!(sender.queue_stats.high_water.load(Ordering::Relaxed), 1);
        assert_eq!(sender.queue_high_water.load(Ordering::Relaxed), 1);
        assert_eq!(sender.queue_stats.full_drops.load(Ordering::Relaxed), 1);
        assert!(matches!(
            rx.try_recv(),
            Ok(SessionCommand::Frame { sequence: 0, .. })
        ));
        assert_eq!(sender.tx.len(), 0);

        sender
            .try_send(2, test_source(), live_frame(false))
            .unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(SessionCommand::Frame { sequence: 2, .. })
        ));
    }

    #[test]
    fn health_snapshot_contains_current_and_lifetime_delivery_counters() {
        let webrtc = WebRtc::default();
        let inner = webrtc.live.inner.clone();
        let main_source = Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Main,
        };
        let sub_source = Source {
            stream: StreamKind::Sub,
            ..main_source
        };
        let track_id = TrackId::parse("camera-0".to_owned()).unwrap();
        let queue_high_water = inner.queue_high_water.clone();
        let sender = |id, track_id| {
            let (tx, rx) = bounded(1);
            (
                SessionSender {
                    id: SessionId(id),
                    track_id,
                    tx,
                    queue_stats: Arc::new(SessionQueueStats::default()),
                    queue_high_water: queue_high_water.clone(),
                    latest_keyframe: Arc::new(Mutex::new(None)),
                    control: None,
                    poller: Arc::new(Poller::new().unwrap()),
                    shutdown: Arc::new(AtomicBool::new(false)),
                },
                rx,
            )
        };
        let (first_sender, _first_rx) = sender(1, None);
        let (second_sender, _second_rx) = sender(2, Some(track_id));
        let (third_sender, _third_rx) = sender(3, None);
        let first = SourceSubscription::fixed(inner.clone(), first_sender, main_source, None);
        let second = SourceSubscription::fixed(inner.clone(), second_sender, sub_source, None);
        let third = SourceSubscription::fixed(inner.clone(), third_sender, main_source, None);
        {
            let sources = inner.sources.lock().unwrap();
            sources
                .get(&main_source)
                .unwrap()
                .bitrate
                .set_estimate_bps(Some(8_000_000));
            sources
                .get(&sub_source)
                .unwrap()
                .bitrate
                .set_estimate_bps(Some(500_000));
        }

        webrtc.live.publish(
            main_source,
            VideoCodec::H264,
            true,
            Instant::now(),
            None,
            Bytes::from_static(&[1, 2, 3, 4]),
        );
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            true,
            Instant::now(),
            None,
            Bytes::from_static(&[1, 2, 3, 4]),
        );
        for source in [main_source, sub_source] {
            webrtc.live.publish(
                source,
                VideoCodec::H264,
                false,
                Instant::now(),
                None,
                Bytes::from_static(&[5, 6, 7, 8]),
            );
        }
        first.record_written_frame();
        second.record_written_frame();
        first.record_discarded_frames(2);
        second
            .sender
            .queue_stats
            .recovery_drops
            .store(3, Ordering::Relaxed);
        inner.queue_recovery_drops.store(3, Ordering::Relaxed);

        let health = webrtc.health_snapshot();

        assert_eq!(health.active_sessions, 3);
        assert_eq!(health.adaptive_sessions, 0);
        assert_eq!(health.multi_track_sessions, 0);
        assert_eq!(health.multi_tracks, 0);
        assert_eq!(health.fixed_sessions, 3);
        assert_eq!(health.active_main, 2);
        assert_eq!(health.active_sub, 1);
        assert_eq!(health.requested_auto, 0);
        assert_eq!(health.requested_high, 0);
        assert_eq!(health.requested_low, 0);
        assert_eq!(health.estimated_bitrate_min_bps, None);
        assert_eq!(health.estimated_bitrate_avg_bps, None);
        assert_eq!(health.estimated_bitrate_max_bps, None);
        assert_eq!(health.source_bitrate_bps, 8_500_000);
        assert_eq!(health.published_frames, 4);
        assert_eq!(health.published_bytes, 16);
        assert_eq!(health.delivered_frames, 3);
        assert_eq!(health.written_frames, 2);
        assert_eq!(health.queued_frames, 3);
        assert_eq!(health.queue_depth_max, 1);
        assert_eq!(health.queue_high_water, 1);
        assert_eq!(health.queue_drops, 3);
        assert_eq!(health.queue_discarded_frames, 2);
        assert_eq!(health.queue_recovery_drops, 3);
        assert_eq!(health.session_queues.len(), 3);
        assert_eq!(health.sources.len(), 2);
        assert!(health.sources.iter().all(|source| source.has_keyframe));

        drop((first, second, third));
    }

    #[test]
    fn health_snapshot_reports_live_adaptive_qualities_and_session_bwe() {
        let webrtc = WebRtc::default();
        let inner = webrtc.live.inner.clone();
        let main_source = Source {
            camera_ip: IpAddr::V4(Ipv4Addr::new(192, 0, 2, 20)),
            stream: StreamKind::Main,
        };
        let sub_source = Source {
            stream: StreamKind::Sub,
            ..main_source
        };
        let make_sender = |id, track_id, control: Option<Arc<SessionControl>>| {
            let (tx, _rx) = bounded(4);
            SessionSender {
                id: SessionId(id),
                track_id,
                tx,
                queue_stats: Arc::new(SessionQueueStats::default()),
                queue_high_water: inner.queue_high_water.clone(),
                latest_keyframe: Arc::new(Mutex::new(None)),
                control,
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
            }
        };

        let fixed =
            SourceSubscription::fixed(inner.clone(), make_sender(1, None, None), main_source, None);
        let standalone_control =
            Arc::new(SessionControl::new(StreamQuality::High, StreamKind::Main));
        standalone_control
            .estimated_bitrate_bps
            .store(3_000_000, Ordering::Release);
        standalone_control
            .has_estimated_bitrate
            .store(true, Ordering::Release);
        let standalone = SourceSubscription::adaptive(
            inner.clone(),
            make_sender(2, None, Some(Arc::clone(&standalone_control))),
            main_source,
            None,
            standalone_control,
            None,
            "standalone".to_owned(),
        );

        let api_control = test_api_session_control(&webrtc, SessionId(3));
        api_control.record_transport_estimate(1_500_000);
        inner.sessions.insert_api(SessionId(3), api_control);
        let auto_control = Arc::new(SessionControl::new(StreamQuality::Auto, StreamKind::Main));
        let track_a = SourceSubscription::adaptive(
            inner.clone(),
            make_sender(
                3,
                Some(TrackId::parse("cam-a".to_owned()).unwrap()),
                Some(Arc::clone(&auto_control)),
            ),
            main_source,
            None,
            auto_control,
            None,
            "cam-a".to_owned(),
        );
        let low_control = Arc::new(SessionControl::new(StreamQuality::Low, StreamKind::Sub));
        let track_b = SourceSubscription::adaptive(
            inner.clone(),
            make_sender(
                3,
                Some(TrackId::parse("cam-b".to_owned()).unwrap()),
                Some(Arc::clone(&low_control)),
            ),
            main_source,
            Some(sub_source),
            low_control,
            None,
            "cam-b".to_owned(),
        );

        let health = webrtc.health_snapshot();
        assert_eq!(health.active_sessions, 3);
        assert_eq!(health.adaptive_sessions, 2);
        assert_eq!(health.multi_track_sessions, 1);
        assert_eq!(health.multi_tracks, 2);
        assert_eq!(health.fixed_sessions, 1);
        assert_eq!(health.active_main, 3);
        assert_eq!(health.active_sub, 1);
        assert_eq!(health.requested_auto, 1);
        assert_eq!(health.requested_high, 1);
        assert_eq!(health.requested_low, 1);
        assert_eq!(health.estimated_bitrate_min_bps, Some(1_500_000));
        assert_eq!(health.estimated_bitrate_avg_bps, Some(2_250_000));
        assert_eq!(health.estimated_bitrate_max_bps, Some(3_000_000));

        drop((fixed, standalone, track_a, track_b));
        inner.sessions.clear_api();
    }

    #[test]
    fn local_ice_candidates_exclude_unusable_ipv4_addresses() {
        assert!(usable_ipv4_ice_address(Ipv4Addr::LOCALHOST));
        assert!(usable_ipv4_ice_address(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(!usable_ipv4_ice_address(Ipv4Addr::new(169, 254, 1, 10)));
        assert!(!usable_ipv4_ice_address(Ipv4Addr::BROADCAST));
        assert!(!usable_ipv4_ice_address(Ipv4Addr::new(224, 0, 0, 1)));
        assert!(!usable_ipv4_ice_address(Ipv4Addr::UNSPECIFIED));
    }

    #[test]
    fn select_host_ice_addresses_bounds_virtual_windows_interfaces_and_keeps_localhost() {
        let mut adapters = vec![
            ("vEthernet (WSL)", false, Ipv4Addr::new(172, 24, 16, 1)),
            (
                "vEthernet (Default Switch)",
                false,
                Ipv4Addr::new(172, 28, 160, 1),
            ),
            ("DockerNAT", false, Ipv4Addr::new(172, 17, 0, 1)),
            ("Tailscale", false, Ipv4Addr::new(100, 64, 0, 1)),
            ("ZeroTier", false, Ipv4Addr::new(100, 88, 1, 2)),
            (
                "VirtualBox Host-Only Network",
                false,
                Ipv4Addr::new(192, 168, 56, 1),
            ),
            (
                "VMware Network Adapter VMnet1",
                false,
                Ipv4Addr::new(192, 168, 137, 1),
            ),
            ("LinkLocal", false, Ipv4Addr::new(169, 254, 10, 20)),
        ];
        for octet in 1..=12 {
            adapters.push(("Hyper-V Virtual", false, Ipv4Addr::new(172, 18, octet, 1)));
        }
        adapters.push(("Ethernet", false, Ipv4Addr::new(192, 168, 1, 50)));
        adapters.push(("Wi-Fi", false, Ipv4Addr::new(10, 0, 0, 12)));
        adapters.push(("Ethernet Dup", false, Ipv4Addr::new(192, 168, 1, 50)));
        adapters.push(("Loopback Pseudo-Interface 1", true, Ipv4Addr::LOCALHOST));

        let selected = select_host_ice_addresses(adapters);
        assert_eq!(selected.len(), MAX_HOST_ICE_ADDRESSES);
        assert_eq!(MAX_HOST_ICE_ADDRESSES, 6);
        assert!(selected.contains(&Ipv4Addr::LOCALHOST));
        assert!(selected.contains(&Ipv4Addr::new(192, 168, 1, 50)));
        assert!(selected.contains(&Ipv4Addr::new(10, 0, 0, 12)));
        assert!(!selected.contains(&Ipv4Addr::new(169, 254, 10, 20)));
        assert_eq!(
            &selected[..3],
            &[
                Ipv4Addr::new(10, 0, 0, 12),
                Ipv4Addr::new(192, 168, 1, 50),
                Ipv4Addr::LOCALHOST,
            ]
        );
        let unique: HashSet<_> = selected.iter().copied().collect();
        assert_eq!(unique.len(), selected.len());
    }

    #[test]
    fn frame_sequence_gap_rearms_keyframe_gate() {
        let mut gate = KeyframeGate::new();
        let mut last_sequence = None;

        assert!(gate.observe_sequence(&mut last_sequence, 0));
        assert!(gate.allows(FrameOrigin::Live, true));
        gate.mark_written(FrameOrigin::Live);
        assert!(gate.allows(FrameOrigin::Live, false));

        assert!(!gate.observe_sequence(&mut last_sequence, 2));
        assert!(!gate.allows(FrameOrigin::Live, false));
        assert!(!gate.allows(FrameOrigin::Cached, true));
        assert!(gate.allows(FrameOrigin::Live, true));
    }

    #[test]
    fn camera_reset_invalidates_cached_frames_and_advances_source_sequences() {
        let publisher = Publisher::default();
        let source = test_source();
        let other_source = Source {
            camera_ip: "192.0.2.2".parse().unwrap(),
            stream: StreamKind::Sub,
        };
        for source in [source, other_source] {
            publisher.publish(
                source,
                VideoCodec::H264,
                true,
                Instant::now(),
                None,
                Bytes::from_static(&[1]),
            );
        }
        let (tx, _rx) = bounded(1);
        let subscriber_keyframe = Arc::new(Mutex::new(Some(live_frame(true))));
        publisher
            .inner
            .sources
            .lock()
            .unwrap()
            .get_mut(&source)
            .unwrap()
            .subscribers
            .push(SessionSender {
                id: SessionId(1),
                track_id: None,
                tx,
                queue_stats: Arc::new(SessionQueueStats::default()),
                queue_high_water: publisher.inner.queue_high_water.clone(),
                latest_keyframe: subscriber_keyframe.clone(),
                control: None,
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
            });

        publisher.reset_camera(source.camera_ip);

        let sources = publisher.inner.sources.lock().unwrap();
        assert_eq!(sources[&source].next_sequence, 2);
        assert!(sources[&source].keyframe.is_none());
        assert_eq!(sources[&other_source].next_sequence, 1);
        assert!(sources[&other_source].keyframe.is_some());
        drop(sources);
        assert!(subscriber_keyframe.lock().unwrap().is_none());
        let previews = publisher.inner.camera_preview_keyframes.lock().unwrap();
        assert!(!previews.contains_key(&source.camera_ip));
        assert!(previews.contains_key(&other_source.camera_ip));
    }

    #[test]
    fn cached_keyframe_waits_for_a_contiguous_live_gop() {
        let mut gate = KeyframeGate::new();
        let cached_keyframe = live_frame(true);
        let live_keyframe = live_frame(true);
        let live_p_frame = live_frame(false);

        assert!(!gate.has_live_gop());
        assert!(gate.allows(FrameOrigin::Cached, cached_keyframe.is_keyframe));
        gate.mark_written(FrameOrigin::Cached);
        assert!(!gate.has_live_gop());
        assert!(!gate.allows(FrameOrigin::Cached, cached_keyframe.is_keyframe));
        for _ in 0..3 {
            assert!(!gate.allows(FrameOrigin::Live, live_p_frame.is_keyframe));
        }

        assert!(gate.allows(FrameOrigin::Live, live_keyframe.is_keyframe));
        gate.mark_written(FrameOrigin::Live);
        assert!(gate.has_live_gop());
        for _ in 0..3 {
            assert!(gate.allows(FrameOrigin::Live, live_p_frame.is_keyframe));
        }
    }

    #[test]
    fn adaptive_startup_prefers_cached_then_live_substream() {
        let webrtc = WebRtc::default();
        let camera_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let main_source = Source {
            camera_ip,
            stream: StreamKind::Main,
        };
        let sub_source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };
        for (source, payload) in [
            (main_source, Bytes::from_static(&[1])),
            (main_source, Bytes::from_static(&[2])),
        ] {
            webrtc.live.publish(
                source,
                VideoCodec::H264,
                true,
                Instant::now(),
                None,
                payload,
            );
        }
        assert!(
            !webrtc
                .live
                .inner
                .camera_preview_keyframes
                .lock()
                .unwrap()
                .contains_key(&camera_ip)
        );
        for (source, payload) in [
            (sub_source, Bytes::from_static(&[3])),
            (main_source, Bytes::from_static(&[4])),
            (sub_source, Bytes::from_static(&[5])),
        ] {
            webrtc.live.publish(
                source,
                VideoCodec::H264,
                true,
                Instant::now(),
                None,
                payload,
            );
        }
        {
            let sources = webrtc.live.inner.sources.lock().unwrap();
            assert_eq!(
                sources[&main_source]
                    .keyframe
                    .as_ref()
                    .unwrap()
                    .data
                    .avcc
                    .as_ref(),
                &[4]
            );
            assert_eq!(
                sources[&sub_source]
                    .keyframe
                    .as_ref()
                    .unwrap()
                    .data
                    .avcc
                    .as_ref(),
                &[5]
            );
        }
        let preview = webrtc
            .live
            .inner
            .camera_preview_keyframes
            .lock()
            .unwrap()
            .get(&camera_ip)
            .cloned()
            .unwrap();
        assert_eq!(preview.frame.data.avcc.as_ref(), &[5]);

        let (tx, rx) = bounded(4);
        let prepared_keyframe = Arc::new(Mutex::new(None));
        let sender = SessionSender {
            id: SessionId(1),
            track_id: Some(TrackId::parse("camera-0".to_owned()).unwrap()),
            tx,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: webrtc.live.inner.queue_high_water.clone(),
            latest_keyframe: prepared_keyframe.clone(),
            control: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let subscription = SourceSubscription::adaptive(
            webrtc.live.inner.clone(),
            sender,
            main_source,
            Some(sub_source),
            Arc::new(SessionControl::new(StreamQuality::High, StreamKind::Main)),
            None,
            "camera".to_owned(),
        );
        assert_eq!(subscription.active_source, sub_source);
        assert_eq!(subscription.startup_fallback(true), None);
        assert_eq!(subscription.startup_fallback(false), Some(main_source));
        {
            let sources = webrtc.live.inner.sources.lock().unwrap();
            assert_eq!(sources[&sub_source].subscribers.len(), 1);
            assert!(sources[&main_source].subscribers.is_empty());
        }
        subscription.prepare_keyframe(&rx);
        let prepared = prepared_keyframe.lock().unwrap().clone().unwrap();
        assert_eq!(prepared.data.avcc.as_ref(), &[5]);
    }

    #[test]
    fn source_switch_rearms_cached_keyframe_protection() {
        let mut gate = KeyframeGate::new();

        assert!(gate.allows(FrameOrigin::Live, true));
        gate.mark_written(FrameOrigin::Live);
        assert!(gate.allows(FrameOrigin::Live, false));

        gate.reset();
        assert!(gate.allows(FrameOrigin::Cached, true));
        gate.mark_written(FrameOrigin::Cached);
        assert!(!gate.allows(FrameOrigin::Live, false));
        assert!(gate.allows(FrameOrigin::Live, true));
        gate.mark_written(FrameOrigin::Live);
        assert!(gate.allows(FrameOrigin::Live, false));
    }

    #[test]
    fn switching_source_moves_one_subscriber() {
        let inner = Arc::new(Inner::default());
        let (tx, _rx) = bounded(1);
        let poller = Arc::new(Poller::new().unwrap());
        let sender = SessionSender {
            id: SessionId(1),
            track_id: None,
            tx,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: Arc::new(AtomicUsize::new(0)),
            latest_keyframe: Arc::new(Mutex::new(None)),
            control: None,
            poller,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let high_source = Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Main,
        };
        let low_source = Source {
            stream: StreamKind::Sub,
            ..high_source
        };
        let control = Arc::new(SessionControl::new(StreamQuality::High, StreamKind::Main));
        let mut subscription = SourceSubscription::adaptive(
            inner.clone(),
            sender,
            high_source,
            Some(low_source),
            control,
            None,
            "camera".to_owned(),
        );

        {
            let sources = inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(sources[&low_source].subscribers.len(), 1);
            assert_eq!(
                sources
                    .get(&high_source)
                    .map_or(0, |state| state.subscribers.len()),
                0
            );
        }

        subscription.begin_switch(high_source);
        assert_eq!(subscription.active_source, low_source);
        assert_eq!(subscription.pending_source, Some(high_source));
        {
            let sources = inner
                .sources
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(sources[&high_source].subscribers.len(), 1);
            assert_eq!(sources[&low_source].subscribers.len(), 1);
        }
        assert!(!subscription.finish_switch_on_frame(high_source, false));
        assert_eq!(subscription.active_source, low_source);
        assert!(subscription.finish_switch_on_frame(high_source, true));
        assert_eq!(subscription.active_source, high_source);
        assert_eq!(subscription.pending_source, None);

        let sources = inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(sources[&high_source].subscribers.len(), 1);
        assert_eq!(sources[&low_source].subscribers.len(), 0);
        drop(sources);
        drop(subscription);
        let sources = inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(sources[&high_source].subscribers.len(), 0);
        assert_eq!(sources[&low_source].subscribers.len(), 0);
    }

    #[test]
    fn automatic_quality_uses_hysteresis() {
        let inner = Arc::new(Inner::default());
        let (tx, _rx) = bounded(1);
        let poller = Arc::new(Poller::new().unwrap());
        let sender = SessionSender {
            id: SessionId(1),
            track_id: None,
            tx,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: Arc::new(AtomicUsize::new(0)),
            latest_keyframe: Arc::new(Mutex::new(None)),
            control: None,
            poller,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let high_source = Source {
            camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            stream: StreamKind::Main,
        };
        let low_source = Source {
            stream: StreamKind::Sub,
            ..high_source
        };
        inner
            .sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(high_source)
            .or_default()
            .bitrate
            .set_estimate_bps(Some(4_000_000));
        let control = Arc::new(SessionControl::new(StreamQuality::Auto, StreamKind::Sub));
        let mut subscription = SourceSubscription::adaptive(
            inner,
            sender,
            high_source,
            Some(low_source),
            control.clone(),
            None,
            "camera".to_owned(),
        );
        let now = Instant::now();
        control
            .estimated_bitrate_bps
            .store(5_000_000, Ordering::Release);

        assert_eq!(subscription.automatic_source(now), low_source);
        assert_eq!(
            subscription.automatic_source(now + UPGRADE_HOLD),
            high_source
        );
        subscription.begin_switch(high_source);
        assert!(subscription.finish_switch_on_frame(high_source, true));
        control
            .estimated_bitrate_bps
            .store(4_000_000, Ordering::Release);

        assert_eq!(subscription.automatic_source(now), high_source);
        assert_eq!(
            subscription.automatic_source(now + DOWNGRADE_HOLD),
            low_source
        );
    }

    #[test]
    fn dtls_close_terminates_immediately() {
        let now = Instant::now();
        let mut grace = DisconnectGrace::default();
        for event in [
            Event::Connected,
            Event::IceConnectionStateChange(IceConnectionState::New),
            Event::IceConnectionStateChange(IceConnectionState::Checking),
            Event::IceConnectionStateChange(IceConnectionState::Connected),
            Event::IceConnectionStateChange(IceConnectionState::Completed),
        ] {
            grace.on_event(&event, now).unwrap();
            assert_eq!(grace.deadline(), None);
        }
        let error = grace.on_event(&Event::Closed, now).unwrap_err();
        assert!(error.to_string().contains("WebRTC transport ended"));
    }

    #[test]
    fn transient_ice_disconnect_grace_recovers_and_expires() {
        let t0 = Instant::now();
        let expected_deadline = t0 + ICE_DISCONNECT_GRACE;
        for recovery_event in [
            Event::IceConnectionStateChange(IceConnectionState::Connected),
            Event::IceConnectionStateChange(IceConnectionState::Completed),
            Event::Connected,
        ] {
            let mut grace = DisconnectGrace::default();
            grace
                .on_event(
                    &Event::IceConnectionStateChange(IceConnectionState::Disconnected),
                    t0,
                )
                .unwrap();
            assert_eq!(grace.deadline(), Some(expected_deadline));

            // Repeated Disconnected events must not reset the initial grace start time.
            grace
                .on_event(
                    &Event::IceConnectionStateChange(IceConnectionState::Disconnected),
                    t0 + Duration::from_secs(4),
                )
                .unwrap();
            assert_eq!(grace.deadline(), Some(expected_deadline));

            let earlier_wake = t0 + Duration::from_secs(6);
            let later_wake = t0 + Duration::from_secs(30);
            assert_eq!(
                grace
                    .apply_deadline(earlier_wake, t0 + Duration::from_secs(5))
                    .unwrap(),
                earlier_wake
            );
            assert_eq!(
                grace
                    .apply_deadline(later_wake, t0 + Duration::from_secs(5))
                    .unwrap(),
                expected_deadline
            );
            grace
                .check_expired(expected_deadline - Duration::from_millis(1))
                .unwrap();

            grace
                .on_event(&recovery_event, t0 + Duration::from_secs(9))
                .unwrap();
            assert_eq!(grace.deadline(), None);
            grace.check_expired(t0 + Duration::from_secs(60)).unwrap();
        }

        let mut sustained = DisconnectGrace::default();
        sustained
            .on_event(
                &Event::IceConnectionStateChange(IceConnectionState::Disconnected),
                t0,
            )
            .unwrap();
        assert!(sustained.check_expired(expected_deadline).is_err());
        assert!(
            sustained
                .apply_deadline(t0 + Duration::from_secs(30), expected_deadline)
                .is_err()
        );
    }

    #[test]
    fn initial_connect_timeout_expires_until_transport_connects() {
        let t0 = Instant::now();
        let expected_deadline = t0 + ICE_CONNECT_TIMEOUT;
        let mut transport = TransportState::starting(t0);
        assert_eq!(transport.deadline(), Some(expected_deadline));

        transport
            .disconnect_grace
            .on_event(
                &Event::IceConnectionStateChange(IceConnectionState::Checking),
                t0 + Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(transport.deadline(), Some(expected_deadline));

        let earlier_wake = t0 + Duration::from_secs(3);
        let later_wake = t0 + Duration::from_secs(60);
        assert_eq!(
            transport
                .apply_deadline(earlier_wake, t0 + Duration::from_secs(2))
                .unwrap(),
            earlier_wake
        );
        assert_eq!(
            transport
                .apply_deadline(later_wake, t0 + Duration::from_secs(2))
                .unwrap(),
            expected_deadline
        );
        transport
            .check_expired(expected_deadline - Duration::from_millis(1))
            .unwrap();
        assert!(transport.check_expired(expected_deadline).is_err());
        assert!(
            transport
                .apply_deadline(later_wake, expected_deadline)
                .is_err()
        );

        transport.on_connected();
        assert!(transport.connected);
        assert_eq!(transport.deadline(), None);
        transport
            .check_expired(t0 + Duration::from_secs(120))
            .unwrap();
    }

    #[test]
    fn closed_api_transport_preserves_privacy_retirement_when_permit_revoked() {
        let now = Instant::now();
        let registry = Arc::new(PrivacyRegistry::new(Default::default()).unwrap());
        let permit = registry.media_permit("front".into()).unwrap();
        let mut permits = TransportPermits::default();
        permits.remember(Some(&permit)).unwrap();

        let mut clean_grace = DisconnectGrace::default();
        let non_privacy_error =
            map_api_transport_end(clean_grace.on_event(&Event::Closed, now), &permits).unwrap_err();
        assert!(
            non_privacy_error
                .to_string()
                .contains("WebRTC transport ended")
        );

        registry
            .replace_profile_overrides([("front".into(), true)].into())
            .unwrap();
        let mut retired_grace = DisconnectGrace::default();
        let retired_error =
            map_api_transport_end(retired_grace.on_event(&Event::Closed, now), &permits)
                .unwrap_err();
        assert!(retired_error.is::<keeppeek_media_core::privacy::PrivacyTransportRetired>());
    }

    #[test]
    fn canonical_session_channels_use_the_documented_sctp_topology() {
        let [
            control,
            reliable,
            unreliable,
            stored_media,
            stored_media_scrub,
        ] = session_channel_configs();

        assert_eq!(control.label, "control-channel");
        assert_eq!(control.negotiated, Some(0));
        assert!(control.ordered);
        assert_eq!(control.reliability, Reliability::Reliable);
        assert_eq!(reliable.label, "reliable-data");
        assert_eq!(reliable.negotiated, Some(1));
        assert!(reliable.ordered);
        assert_eq!(reliable.reliability, Reliability::Reliable);
        assert_eq!(unreliable.label, "unreliable-data");
        assert_eq!(unreliable.negotiated, Some(2));
        assert!(!unreliable.ordered);
        assert_eq!(
            unreliable.reliability,
            Reliability::MaxRetransmits { retransmits: 0 }
        );
        assert_eq!(stored_media.label, "stored-media");
        assert_eq!(stored_media.negotiated, Some(3));
        assert!(!stored_media.ordered);
        assert_eq!(stored_media.reliability, Reliability::Reliable);
        assert_eq!(stored_media_scrub.label, "stored-media-scrub");
        assert_eq!(stored_media_scrub.negotiated, Some(4));
        assert!(!stored_media_scrub.ordered);
        assert_eq!(
            stored_media_scrub.reliability,
            Reliability::MaxRetransmits { retransmits: 2 }
        );
    }

    #[test]
    fn blocked_stored_media_channel_does_not_head_of_line_block_reliable_data() {
        let mut media = ApiMediaRuntime::default();
        media
            .enqueue(vec![
                OutboundDataMessage {
                    permit: None,
                    target: DataChannelTarget::StoredMedia,
                    group: "stored:1".into(),
                    message: test_event_data_message(),
                },
                OutboundDataMessage {
                    permit: None,
                    target: DataChannelTarget::Reliable,
                    group: "snapshot:front".into(),
                    message: test_event_data_message(),
                },
            ])
            .unwrap();

        let mut delivered = Vec::new();
        media
            .flush_data_queue(Instant::now, |target, _| {
                if target == DataChannelTarget::StoredMedia {
                    return Ok(false);
                }
                delivered.push(target);
                Ok(true)
            })
            .unwrap();

        assert_eq!(delivered, vec![DataChannelTarget::Reliable]);
        assert_eq!(media.outbound.len(), 1);
    }

    #[test]
    fn reliable_event_data_is_decoded_and_bound_to_its_api_session() {
        struct DataHandler {
            received: Mutex<
                Option<(
                    SessionId,
                    keeppeek_proto::DataChannelKind,
                    keeppeek_proto::Message,
                )>,
            >,
        }

        impl ControlRequestHandler for DataHandler {
            fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
                failed_control_dispatch(
                    request.request_id,
                    ErrorCode::UnsupportedRequest,
                    "test handler does not process control requests",
                )
            }

            fn handle_data_for_session(
                &self,
                session_id: SessionId,
                channel: keeppeek_proto::DataChannelKind,
                message: keeppeek_proto::Message,
            ) -> Result<(), ControlHandlerError> {
                *self.received.lock().unwrap() = Some((session_id, channel, message));
                Ok(())
            }
        }

        let message = test_event_data_message();
        let handler = DataHandler {
            received: Mutex::new(None),
        };

        api_data_message(
            true,
            &message.encode_to_vec(),
            Some(&handler),
            SessionId(42),
            keeppeek_proto::DataChannelKind::ReliableData,
        )
        .unwrap();

        let (session_id, channel, received) = handler.received.lock().unwrap().take().unwrap();
        assert_eq!(session_id, SessionId(42));
        assert_eq!(channel, keeppeek_proto::DataChannelKind::ReliableData);
        assert_eq!(received, message);
    }

    #[test]
    fn inbound_data_rejects_text_messages() {
        let error = api_data_message(
            false,
            b"not binary",
            None,
            SessionId(42),
            keeppeek_proto::DataChannelKind::ReliableData,
        )
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.message, "data messages must be binary");
    }

    #[test]
    fn inbound_data_rejects_malformed_protobuf() {
        let error = api_data_message(
            true,
            &[0xff],
            None,
            SessionId(42),
            keeppeek_proto::DataChannelKind::ReliableData,
        )
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.message, "invalid data message");
    }

    #[test]
    fn inbound_data_rejects_empty_envelopes() {
        let error = api_data_message(
            true,
            &keeppeek_proto::Message::default().encode_to_vec(),
            None,
            SessionId(42),
            keeppeek_proto::DataChannelKind::ReliableData,
        )
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.message, "data message has no payload");
    }

    #[test]
    fn inbound_data_rejects_oversized_messages_before_decode() {
        let error = api_data_message(
            true,
            &vec![0; MAX_DATA_MESSAGE_BYTES + 1],
            None,
            SessionId(42),
            keeppeek_proto::DataChannelKind::ReliableData,
        )
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.message, "data message exceeds 64 KiB");
    }

    #[test]
    fn inbound_data_rejects_valid_messages_without_a_handler() {
        let error = api_data_message(
            true,
            &test_event_data_message().encode_to_vec(),
            None,
            SessionId(42),
            keeppeek_proto::DataChannelKind::ReliableData,
        )
        .unwrap_err();

        assert_eq!(error.code, ErrorCode::Unavailable);
        assert_eq!(error.message, "data service is unavailable");
    }

    #[test]
    fn api_session_notification_commands_enter_the_control_queue() {
        let (sender, receiver) = bounded(1);
        let notification = keeppeek_proto::Notification {
            event: Some(keeppeek_proto::notification::Event::EventPublicationState(
                keeppeek_proto::EventPublicationState {
                    publication_id: "publication-1".to_owned(),
                    status: keeppeek_proto::EventPublicationStatus::Expired as i32,
                    ..Default::default()
                },
            )),
        };
        sender
            .send(ApiSessionCommand::Notification(Box::new(
                notification.clone(),
            )))
            .unwrap();
        let mut media = ApiMediaRuntime::default();

        drain_api_session_commands(&receiver, &mut media);

        assert_eq!(
            media.control_notifications.pop_front().map(|n| n.value),
            Some(notification)
        );
    }

    #[test]
    fn live_event_delivery_chunks_shared_bytes_and_cancels_by_subscription() {
        let payload = vec![7; API_EVENT_ATTACHMENT_CHUNK_BYTES + 1];
        let event = keeppeek_proto::Event {
            event_id: "event-1".to_owned(),
            revision: 2,
            subscription_id: Some("events-1".to_owned()),
            attachments: vec![keeppeek_proto::EventAttachmentDescriptor {
                attachment_id: "snapshot-1".to_owned(),
                attachment_type: "snapshot".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(payload.len() as u64),
                ordinal: 0,
                timestamp: None,
                text: None,
            }],
            canonical_attachment_id: Some("snapshot-1".to_owned()),
            ..Default::default()
        };
        let mut media = ApiMediaRuntime::default();

        media
            .enqueue_event(OutboundEventDelivery {
                permit: None,
                event: event.clone(),
                attachment_target: Some(DataChannelTarget::Reliable),
                attachment_bytes: Some(Arc::from(payload.clone())),
                additional_attachments: Vec::new(),
                guard: EventDeliveryGuard::default(),
            })
            .unwrap();

        assert!(matches!(
            media.control_notifications.front().map(|n|&n.value),
            Some(keeppeek_proto::Notification {
                event: Some(keeppeek_proto::notification::Event::LiveEvent(delivered))
            }) if delivered == &event
        ));
        let mut reassembled = Vec::new();
        for (index, queued) in media.outbound.iter().enumerate() {
            let QueuedApiData::Message(queued) = queued else {
                panic!("live event output must contain only attachment messages");
            };
            let message = keeppeek_proto::Message::decode(queued.payload.value.as_slice()).unwrap();
            let Some(keeppeek_proto::message::Message::Event(event)) = message.message else {
                panic!("live event output must use an event message");
            };
            let Some(keeppeek_proto::event_message::Message::Attachment(chunk)) = event.message
            else {
                panic!("live event output must use an attachment chunk");
            };
            assert!(matches!(
                chunk.context,
                Some(keeppeek_proto::event_attachment_chunk::Context::SubscriptionId(
                    ref subscription_id
                )) if subscription_id == "events-1"
            ));
            assert_eq!(chunk.chunk_index, index as u32);
            assert_eq!(chunk.chunk_count, 2);
            reassembled.extend_from_slice(&chunk.payload);
        }
        assert_eq!(reassembled, payload);

        media.cancel_event_subscription("events-1");
        assert!(media.control_notifications.is_empty());
        assert_eq!(media.control_notification_bytes, 0);
        assert!(media.outbound.is_empty());
        assert_eq!(media.outbound_bytes, 0);
    }

    #[test]
    fn isapi_event_delivery_sends_each_correlated_attachment_once() {
        let mut media = ApiMediaRuntime::default();
        let payloads = [vec![1_u8; 5], vec![2_u8; 7]];
        let descriptors = payloads
            .iter()
            .enumerate()
            .map(|(index, bytes)| keeppeek_proto::EventAttachmentDescriptor {
                attachment_id: format!("snapshot-{index}"),
                attachment_type: "snapshot".to_owned(),
                content_type: "image/jpeg".to_owned(),
                byte_len: Some(bytes.len() as u64),
                ordinal: index as u32,
                ..Default::default()
            })
            .collect();
        let event = keeppeek_proto::Event {
            event_id: "isapi-multi-image".to_owned(),
            revision: 1,
            source_id: "camera".to_owned(),
            subscription_id: Some("events-1".to_owned()),
            attachments: descriptors,
            canonical_attachment_id: Some("snapshot-0".to_owned()),
            ..Default::default()
        };
        media
            .enqueue_event(OutboundEventDelivery {
                permit: None,
                event,
                attachment_target: Some(DataChannelTarget::Reliable),
                attachment_bytes: Some(Arc::from(payloads[0].clone())),
                additional_attachments: vec![(
                    "snapshot-1".to_owned(),
                    Arc::from(payloads[1].clone()),
                )],
                guard: EventDeliveryGuard::default(),
            })
            .unwrap();
        assert_eq!(media.control_notifications.len(), 1);
        let mut images = std::collections::BTreeMap::new();
        for queued in &media.outbound {
            let QueuedApiData::Message(queued) = queued else {
                panic!("expected attachment chunk")
            };
            let message = keeppeek_proto::Message::decode(queued.payload.value.as_slice()).unwrap();
            let Some(keeppeek_proto::message::Message::Event(event)) = message.message else {
                panic!("expected event")
            };
            let Some(keeppeek_proto::event_message::Message::Attachment(chunk)) = event.message
            else {
                panic!("expected attachment")
            };
            assert!(images.insert(chunk.attachment_id, chunk.payload).is_none());
        }
        assert_eq!(images["snapshot-0"], payloads[0]);
        assert_eq!(images["snapshot-1"], payloads[1]);
    }

    #[test]
    fn event_subscription_replacement_cancels_expanded_previous_delivery() {
        struct EventSubscriptionHandler;

        impl ControlRequestHandler for EventSubscriptionHandler {
            fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
                ControlDispatch {
                    response: ControlResponse {
                        request_id: request.request_id,
                        result: Some(control_response::Result::Ok(keeppeek_proto::Ok {
                            result: Some(keeppeek_proto::ok::Result::SubscriptionResult(
                                keeppeek_proto::SubscriptionResult {
                                    subscription_id: "events-1".to_owned(),
                                    delivery: Some(
                                        keeppeek_proto::subscription_result::Delivery::Events(
                                            keeppeek_proto::EventSubscriptionDelivery::default(),
                                        ),
                                    ),
                                    ..Default::default()
                                },
                            )),
                        })),
                    },
                    after_send: None,
                    data_messages: Vec::new(),
                    notifications: Vec::new(),
                }
            }
        }

        let inner = Arc::new(Inner::default());
        let control = ApiSessionControl {
            session_id: SessionId::from_u64(7),
            inner,
            recording_demand: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx: bounded(1).0,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        };
        let mut media = ApiMediaRuntime::default();
        media
            .enqueue_event(OutboundEventDelivery {
                permit: None,
                event: keeppeek_proto::Event {
                    event_id: "event-1".to_owned(),
                    revision: 1,
                    subscription_id: Some("events-1".to_owned()),
                    ..Default::default()
                },
                attachment_target: None,
                attachment_bytes: None,
                additional_attachments: Vec::new(),
                guard: EventDeliveryGuard::default(),
            })
            .unwrap();
        assert_eq!(media.control_notifications.len(), 1);
        let request = keeppeek_proto::Request {
            request_id: 41,
            command: Some(keeppeek_proto::request::Command::SubscribeEvents(
                keeppeek_proto::SubscribeEvents {
                    subscription_id: "events-1".to_owned(),
                    event_types: vec!["vehicle".to_owned()],
                    ..Default::default()
                },
            )),
        };
        let envelope = ControlEnvelope {
            message: Some(control_envelope::Message::Request(request)),
        };

        api_control_reply(
            true,
            &envelope.encode_to_vec(),
            Some(&EventSubscriptionHandler),
            &control,
            &mut media,
        );

        assert!(media.control_notifications.is_empty());
        assert_eq!(media.control_notification_bytes, 0);
        assert!(media.outbound.is_empty());
        assert_eq!(media.outbound_bytes, 0);
    }

    #[test]
    fn control_notification_queue_has_count_and_byte_limits() {
        let mut media = ApiMediaRuntime::default();
        for _ in 0..API_CONTROL_NOTIFICATION_MAX_MESSAGES {
            media
                .enqueue_control_notification(keeppeek_proto::Notification::default())
                .unwrap();
        }
        assert!(
            media
                .enqueue_control_notification(keeppeek_proto::Notification::default())
                .is_err()
        );
        assert_eq!(
            media.control_notifications.len(),
            API_CONTROL_NOTIFICATION_MAX_MESSAGES
        );

        let mut media = ApiMediaRuntime::default();
        let oversized = keeppeek_proto::Notification {
            event: Some(keeppeek_proto::notification::Event::LiveEvent(
                keeppeek_proto::Event {
                    text: Some("x".repeat(API_CONTROL_NOTIFICATION_MAX_BYTES)),
                    ..Default::default()
                },
            )),
        };
        assert!(media.enqueue_control_notification(oversized).is_err());
        assert!(media.control_notifications.is_empty());
        assert_eq!(media.control_notification_bytes, 0);
    }

    #[test]
    fn live_event_enqueue_is_nonblocking_when_a_session_queue_is_full() {
        let webrtc = WebRtc::new();
        let session_id = SessionId::from_u64(7);
        let poller = Arc::new(Poller::new().unwrap());
        let (data_tx, data_rx) = bounded(2);
        let control = Arc::new(ApiSessionControl {
            session_id,
            inner: webrtc.live.inner.clone(),
            recording_demand: None,
            poller,
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        });
        webrtc
            .live
            .inner
            .sessions
            .insert_api(session_id, control.clone());
        control
            .data_tx
            .send(ApiSessionCommand::Notification(Box::default()))
            .unwrap();
        let delivery = || OutboundEventDelivery {
            permit: None,
            event: keeppeek_proto::Event {
                event_id: "event-1".to_owned(),
                revision: 1,
                subscription_id: Some("events-1".to_owned()),
                ..Default::default()
            },
            attachment_target: None,
            attachment_bytes: None,
            additional_attachments: Vec::new(),
            guard: EventDeliveryGuard::default(),
        };

        assert!(
            webrtc
                .try_enqueue_api_event(session_id, delivery())
                .unwrap()
        );
        assert!(control.pending_event_bytes.load(Ordering::Acquire) > 0);
        let queued = webrtc.api_event_queue_metrics_snapshot();
        assert_eq!(queued.sessions_active, 1);
        assert_eq!(queued.queue_depth, 1);
        assert_eq!(queued.queue_depth_high_water, 1);
        assert!(queued.pending_bytes > 0);
        assert_eq!(queued.pending_bytes, queued.pending_bytes_high_water);
        assert_eq!(queued.deliveries_queued, 1);
        assert_eq!(queued.delivery_drops, 0);
        let mut media = ApiMediaRuntime::default();
        drain_api_session_commands(&data_rx, &mut media);
        assert_eq!(control.pending_event_bytes.load(Ordering::Acquire), 0);
        assert_eq!(webrtc.api_event_queue_metrics_snapshot().pending_bytes, 0);
        for _ in 0..2 {
            control
                .data_tx
                .send(ApiSessionCommand::Notification(Box::default()))
                .unwrap();
        }
        assert!(
            !webrtc
                .try_enqueue_api_event(session_id, delivery())
                .unwrap()
        );
        let full = webrtc.api_event_queue_metrics_snapshot();
        assert_eq!(full.deliveries_queued, 1);
        assert_eq!(full.delivery_drops, 1);
        assert_eq!(full.pending_bytes, 0);
        assert!(control.shutdown.load(Ordering::Acquire));
    }

    #[test]
    fn accepted_live_event_output_failure_is_observable_and_closes_the_session() {
        let webrtc = WebRtc::new();
        let session_id = SessionId::from_u64(7);
        let poller = Arc::new(Poller::new().unwrap());
        let (data_tx, data_rx) = bounded(2);
        let control = Arc::new(ApiSessionControl {
            session_id,
            inner: webrtc.live.inner.clone(),
            recording_demand: None,
            poller,
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        });
        webrtc
            .live
            .inner
            .sessions
            .insert_api(session_id, control.clone());
        assert!(
            webrtc
                .try_enqueue_api_event(
                    session_id,
                    OutboundEventDelivery {
                        permit: None,
                        event: keeppeek_proto::Event {
                            event_id: "event-1".to_owned(),
                            revision: 1,
                            subscription_id: Some("events-1".to_owned()),
                            ..Default::default()
                        },
                        attachment_target: None,
                        attachment_bytes: None,
                        additional_attachments: Vec::new(),
                        guard: EventDeliveryGuard::default(),
                    },
                )
                .unwrap()
        );
        let mut media = ApiMediaRuntime {
            control_notification_bytes: API_CONTROL_NOTIFICATION_MAX_BYTES - 1,
            ..Default::default()
        };

        drain_api_session_commands(&data_rx, &mut media);

        let metrics = webrtc.api_event_queue_metrics_snapshot();
        assert_eq!(metrics.pending_bytes, 0);
        assert_eq!(metrics.delivery_drops, 1);
        assert!(control.shutdown.load(Ordering::Acquire));
    }

    #[test]
    fn pending_event_reservation_releases_when_the_session_queue_closes() {
        let pending_bytes = Arc::new(AtomicUsize::new(7));
        let pending_count = Arc::new(AtomicUsize::new(1));
        let (sender, receiver) = bounded(1);
        sender
            .send(ApiSessionCommand::Event {
                delivery: Box::new(OutboundEventDelivery {
                    permit: None,
                    event: keeppeek_proto::Event::default(),
                    attachment_target: None,
                    attachment_bytes: None,
                    additional_attachments: Vec::new(),
                    guard: EventDeliveryGuard::default(),
                }),
                reservation: PendingEventReservation {
                    bytes: 7,
                    pending_bytes: pending_bytes.clone(),
                    pending_count: pending_count.clone(),
                },
                control: Weak::new(),
            })
            .unwrap();

        discard_api_session_commands(&receiver);

        assert_eq!(pending_bytes.load(Ordering::Acquire), 0);
        assert_eq!(pending_count.load(Ordering::Acquire), 0);
    }

    #[test]
    fn camera_reset_advances_generation_and_notifies_the_control_handler() {
        struct ResetHandler {
            reset: Mutex<Option<IpAddr>>,
        }

        impl ControlRequestHandler for ResetHandler {
            fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
                failed_control_dispatch(
                    request.request_id,
                    ErrorCode::UnsupportedRequest,
                    "test handler does not process control requests",
                )
            }

            fn source_reset(&self, camera_ip: IpAddr) {
                *self.reset.lock().unwrap() = Some(camera_ip);
            }
        }

        let webrtc = WebRtc::new();
        let handler = Arc::new(ResetHandler {
            reset: Mutex::new(None),
        });
        let handler_trait: Arc<dyn ControlRequestHandler> = handler.clone();
        webrtc.set_control_handler(Arc::downgrade(&handler_trait));
        let camera_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let api_control = |session_id, media_camera_ips| {
            Arc::new(ApiSessionControl {
                session_id,
                inner: webrtc.live.inner.clone(),
                recording_demand: None,
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
                completion: SessionCompletion::default(),
                control_handler: Arc::new(RwLock::new(None)),
                data_tx: bounded(1).0,
                pending_event_bytes: Arc::new(AtomicUsize::new(0)),
                pending_event_count: Arc::new(AtomicUsize::new(0)),
                camera_updates: Default::default(),
                media_camera_ips: Mutex::new(media_camera_ips),
                background_operation_in_flight: Arc::new(AtomicBool::new(false)),
                share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
                telemetry: ApiSessionTelemetry::default(),
            })
        };
        let affected = api_control(SessionId::from_u64(7), HashSet::from([camera_ip]));
        let unrelated = api_control(
            SessionId::from_u64(8),
            HashSet::from([IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1))]),
        );
        webrtc
            .live
            .inner
            .sessions
            .insert_api(affected.session_id, affected.clone());
        webrtc
            .live
            .inner
            .sessions
            .insert_api(unrelated.session_id, unrelated.clone());

        webrtc.live().reset_camera(camera_ip);

        assert_eq!(webrtc.camera_generation(camera_ip), 1);
        assert_eq!(*handler.reset.lock().unwrap(), Some(camera_ip));
        assert!(affected.shutdown.load(Ordering::Acquire));
        assert!(!unrelated.shutdown.load(Ordering::Acquire));
        webrtc.live.inner.sessions.remove_api(affected.session_id);
        webrtc.live.inner.sessions.remove_api(unrelated.session_id);
    }

    fn stage_watch_session(webrtc: &WebRtc, session_id: SessionId) -> Receiver<ApiSessionCommand> {
        let (data_tx, data_rx) = bounded(1);
        let control = Arc::new(ApiSessionControl {
            session_id,
            inner: webrtc.live.inner.clone(),
            recording_demand: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        });
        webrtc.live.inner.sessions.insert_api(session_id, control);
        data_rx
    }

    fn watch_update_notification(sequence: u64, revision: u64) -> keeppeek_proto::Notification {
        use keeppeek_proto::{
            Notification, StateStoreUpdateKind, StateStoreWatchUpdate, notification::Event,
        };
        Notification {
            event: Some(Event::StateStoreWatchUpdate(StateStoreWatchUpdate {
                watch_id: "w".to_owned(),
                namespace: "service/transcoder-a/".to_owned(),
                key: "intents/front-door".to_owned(),
                revision,
                watch_sequence: sequence,
                kind: StateStoreUpdateKind::Put as i32,
                entry: None,
            })),
        }
    }

    fn watch_close_notification() -> keeppeek_proto::Notification {
        use keeppeek_proto::{
            Notification, StateStoreWatchCloseReason, StateStoreWatchClosed, notification::Event,
        };
        Notification {
            event: Some(Event::StateStoreWatchClosed(StateStoreWatchClosed {
                watch_id: "w".to_owned(),
                namespace: "service/transcoder-a/".to_owned(),
                reason: StateStoreWatchCloseReason::AckTimeout as i32,
            })),
        }
    }

    #[test]
    fn watch_update_reaches_the_session_channel() {
        let webrtc = WebRtc::new();
        let session_id = SessionId::from_u64(9101);
        let data_rx = stage_watch_session(&webrtc, session_id);
        assert!(
            webrtc
                .try_enqueue_api_notification(session_id, watch_update_notification(7, 4))
                .expect("enqueue must succeed")
        );
        let command = data_rx.try_recv().expect("update must arrive");
        let ApiSessionCommand::Notification(notification) = command else {
            panic!("channel must carry a watch update");
        };
        let keeppeek_proto::notification::Event::StateStoreWatchUpdate(update) = notification
            .event
            .as_ref()
            .expect("update must have an event")
        else {
            panic!("channel must carry a watch update");
        };
        assert_eq!(update.watch_sequence, 7);
        assert_eq!(update.revision, 4);
        webrtc.live.inner.sessions.remove_api(session_id);
    }

    #[test]
    fn watch_close_reaches_the_session_channel() {
        let webrtc = WebRtc::new();
        let session_id = SessionId::from_u64(9102);
        let data_rx = stage_watch_session(&webrtc, session_id);
        assert!(
            webrtc
                .try_enqueue_api_notification(session_id, watch_close_notification())
                .expect("enqueue must succeed")
        );
        let command = data_rx.try_recv().expect("close must arrive");
        let ApiSessionCommand::Notification(notification) = command else {
            panic!("channel must carry a watch close");
        };
        let keeppeek_proto::notification::Event::StateStoreWatchClosed(closed) = notification
            .event
            .as_ref()
            .expect("close must have an event")
        else {
            panic!("channel must carry a watch close");
        };
        assert_eq!(closed.watch_id, "w");
        webrtc.live.inner.sessions.remove_api(session_id);
    }

    #[test]
    fn saturated_session_channel_reports_backpressure() {
        let webrtc = WebRtc::new();
        let session_id = SessionId::from_u64(9103);
        let _data_rx = stage_watch_session(&webrtc, session_id);
        assert!(
            webrtc
                .try_enqueue_api_notification(session_id, watch_update_notification(1, 1))
                .expect("first enqueue must succeed")
        );
        assert!(
            !webrtc
                .try_enqueue_api_notification(session_id, watch_update_notification(2, 2))
                .expect("a full channel must report instead of failing"),
            "the saturated channel must signal backpressure"
        );
        webrtc.live.inner.sessions.remove_api(session_id);
    }

    #[test]
    fn missing_session_reports_unavailable() {
        let webrtc = WebRtc::new();
        webrtc
            .try_enqueue_api_notification(
                SessionId::from_u64(9199),
                watch_update_notification(1, 1),
            )
            .expect_err("a missing session must not accept notifications");
    }

    #[test]
    fn only_guarded_share_previews_and_creations_use_the_bounded_worker() {
        use keeppeek_proto::{self, share_command::Action};
        for range in [None, Some(proto::ShareRecordingRange::default())] {
            let background = range.is_some();
            for action in [
                Action::PreviewExport(proto::PreviewShareExport {
                    recording_range: range.clone(),
                    ..Default::default()
                }),
                Action::Create(proto::CreateShareGrant {
                    recording_range: range,
                    ..Default::default()
                }),
            ] {
                let request = proto::Request {
                    request_id: 1,
                    command: Some(proto::request::Command::ShareCommand(proto::ShareCommand {
                        action: Some(action),
                    })),
                };
                assert_eq!(is_background_control_request(&request), background);
                if background {
                    let control = test_background_control();
                    let slot = background_operation_slot(&control, &request);
                    assert!(
                        control
                            .background_operation_in_flight
                            .load(Ordering::Acquire)
                    );
                    assert!(!slot.swap(true, Ordering::AcqRel));
                    assert!(slot.swap(true, Ordering::AcqRel));
                }
            }
        }
    }

    pub fn test_background_control() -> ApiSessionControl {
        ApiSessionControl {
            session_id: SessionId(1),
            inner: Arc::new(Inner::default()),
            recording_demand: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx: bounded(1).0,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(true)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        }
    }

    #[test]
    fn camera_probe_and_event_commit_remain_background() {
        use keeppeek_proto::{
            CameraConfigurationCommand, CommitEventPublication, DiscoverCameras,
            EventPublicationCommand, ProbeCameraLogin, ProbeCameraStreams, Request,
            camera_configuration_command, event_publication_command, request,
        };
        for action in [
            camera_configuration_command::Action::Discover(DiscoverCameras::default()),
            camera_configuration_command::Action::ProbeStreams(ProbeCameraStreams::default()),
            camera_configuration_command::Action::ProbeLogin(ProbeCameraLogin::default()),
        ] {
            assert!(is_background_control_request(&Request {
                request_id: 1,
                command: Some(request::Command::CameraConfigurationCommand(
                    CameraConfigurationCommand {
                        action: Some(action)
                    },
                )),
            }));
        }
        assert!(is_background_control_request(&Request {
            request_id: 2,
            command: Some(request::Command::EventPublicationCommand(
                EventPublicationCommand {
                    action: Some(event_publication_command::Action::Commit(
                        CommitEventPublication::default(),
                    )),
                }
            )),
        }));
    }

    #[test]
    fn remote_relay_redeem_pairing_code_runs_as_background_control_request() {
        use keeppeek_proto::{
            GetRemoteRelaySettings, RedeemPairingCode, RemoteRelayCommand, Request,
            remote_relay_command, request,
        };
        assert!(is_background_control_request(&Request {
            request_id: 1,
            command: Some(request::Command::RemoteRelayCommand(RemoteRelayCommand {
                action: Some(remote_relay_command::Action::RedeemPairingCode(
                    RedeemPairingCode::default(),
                )),
            })),
        }));
        assert!(!is_background_control_request(&Request {
            request_id: 2,
            command: Some(request::Command::RemoteRelayCommand(RemoteRelayCommand {
                action: Some(remote_relay_command::Action::GetRemoteRelaySettings(
                    GetRemoteRelaySettings::default(),
                )),
            })),
        }));
    }

    #[test]
    fn recording_maintenance_actions_run_as_background_control_requests() {
        use keeppeek_proto::{
            ApplyRecordingRemedy, CancelRecordingDeletion, ConfirmRecordingDeletion,
            GetRecordingDeletion, InspectRecordingCatalog, ListRecordingDeletions,
            PreviewRecordingDeletion, RecordingMaintenanceCommand, Request, RetryRecordingDeletion,
            recording_maintenance_command::Action, request,
        };
        for action in [
            Action::InspectCatalog(InspectRecordingCatalog::default()),
            Action::ApplyRemedy(ApplyRecordingRemedy::default()),
            Action::Preview(PreviewRecordingDeletion::default()),
            Action::Get(GetRecordingDeletion::default()),
            Action::Cancel(CancelRecordingDeletion::default()),
            Action::List(ListRecordingDeletions::default()),
            Action::Confirm(ConfirmRecordingDeletion::default()),
            Action::Retry(RetryRecordingDeletion::default()),
        ] {
            assert!(is_background_control_request(&Request {
                request_id: 3,
                command: Some(request::Command::RecordingMaintenanceCommand(
                    RecordingMaintenanceCommand {
                        action: Some(action),
                    }
                )),
            }));
        }
    }

    #[test]
    fn server_check_for_updates_runs_as_background_control_request() {
        use keeppeek_proto::{
            CheckForUpdates, Request, ServerCommand, request, server_command::Action,
        };
        assert!(is_background_control_request(&Request {
            request_id: 31,
            command: Some(request::Command::ServerCommand(ServerCommand {
                action: Some(Action::CheckForUpdates(CheckForUpdates::default())),
            })),
        }));
    }

    #[test]
    fn blocking_camera_control_actions_run_as_background_and_snapshot_slots_support_multi_tile() {
        use keeppeek_proto::{
            CameraControlCommand, GetCameraSnapshot, GetChimeSettings, GetDoorbellSettings,
            GetMotionDetection, PlayChime, PlayQuickReply, Request, SetChimeSettings,
            SetDoorbellSettings, SetMotionDetection, camera_control_command::Action, request,
        };

        for action in [
            Action::GetSnapshot(GetCameraSnapshot::default()),
            Action::GetMotionDetection(GetMotionDetection::default()),
            Action::SetMotionDetection(SetMotionDetection::default()),
            Action::PlayQuickReply(PlayQuickReply::default()),
            Action::PlayChime(PlayChime::default()),
            Action::GetDoorbellSettings(GetDoorbellSettings::default()),
            Action::SetDoorbellSettings(SetDoorbellSettings::default()),
            Action::GetChimeSettings(GetChimeSettings::default()),
            Action::SetChimeSettings(SetChimeSettings::default()),
        ] {
            assert!(is_background_control_request(&Request {
                request_id: 4,
                command: Some(request::Command::CameraControlCommand(
                    CameraControlCommand {
                        action: Some(action),
                    },
                )),
            }));
        }

        let control = test_background_control();
        let snapshot_req = Request {
            request_id: 5,
            command: Some(request::Command::CameraControlCommand(
                CameraControlCommand {
                    action: Some(Action::GetSnapshot(GetCameraSnapshot::default())),
                },
            )),
        };
        let acquired = (0..16)
            .filter_map(|_| acquire_background_slot(&control, &snapshot_req))
            .collect::<Vec<_>>();
        assert_eq!(acquired.len(), 16);
        assert!(acquire_background_slot(&control, &snapshot_req).is_none());
    }

    #[test]
    fn concurrent_snapshots_and_motion_control_do_not_drop_or_block_stored_media() {
        use keeppeek_proto::{
            CameraControlCommand, GetCameraSnapshot, GetMotionDetection, Request,
            StoredMediaCommand, camera_control_command::Action, control_envelope, request,
            stored_media_command,
        };
        use prost::Message;

        struct SnapshotBarrierHandler {
            barrier: std::sync::Barrier,
        }

        impl ControlRequestHandler for SnapshotBarrierHandler {
            fn handle(&self, request: Request) -> ControlDispatch {
                self.barrier.wait();
                ControlDispatch {
                    response: ControlResponse {
                        request_id: request.request_id,
                        result: Some(control_response::Result::Ok(keeppeek_proto::Ok::default())),
                    },
                    after_send: None,
                    data_messages: Vec::new(),
                    notifications: Vec::new(),
                }
            }
        }

        let webrtc = WebRtc::new();
        let control = test_api_session_control(&webrtc, SessionId(71));

        let motion_req = Request {
            request_id: 100,
            command: Some(request::Command::CameraControlCommand(
                CameraControlCommand {
                    action: Some(Action::GetMotionDetection(GetMotionDetection::default())),
                },
            )),
        };
        let open_req = Request {
            request_id: 101,
            command: Some(request::Command::StoredMediaCommand(StoredMediaCommand {
                action: Some(stored_media_command::Action::Open(Default::default())),
            })),
        };
        let motion_slot = acquire_background_slot(&control, &motion_req)
            .expect("GetMotionDetection should acquire dedicated camera_control_in_flight slot");
        let media_slot = acquire_background_slot(&control, &open_req)
            .expect("GetMotionDetection must not block StoredMediaCommand");
        assert!(
            acquire_background_slot(&control, &motion_req).is_none(),
            "second concurrent GetMotionDetection should wait on camera_control_in_flight"
        );
        motion_slot.store(false, Ordering::Release);
        media_slot.store(false, Ordering::Release);

        const CONCURRENT_SNAPSHOTS: usize = 6;
        let handler: Arc<dyn ControlRequestHandler> = Arc::new(SnapshotBarrierHandler {
            barrier: std::sync::Barrier::new(CONCURRENT_SNAPSHOTS),
        });
        let (dispatch_tx, dispatch_rx) = bounded(MAX_BACKGROUND_CONTROL_DISPATCHES);
        let mut control_runtime = ApiControlRuntime {
            selection: background::Selection::default(),
            dispatch_tx,
            dispatch_rx,
            control_output_ready: true,
            outbound: VecDeque::new(),
            outbound_bytes: 0,
            outbound_messages: 0,
            after_send: Vec::new(),
        };
        let mut media = ApiMediaRuntime::default();

        for id in 1..=CONCURRENT_SNAPSHOTS {
            let req = Request {
                request_id: id as u64,
                command: Some(request::Command::CameraControlCommand(
                    CameraControlCommand {
                        action: Some(Action::GetSnapshot(GetCameraSnapshot::default())),
                    },
                )),
            };
            background::dispatch(req, handler.clone(), &control, &mut control_runtime)
                .expect("snapshot background dispatch should succeed");
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut delivered_ids = Vec::new();
        while delivered_ids.len() < CONCURRENT_SNAPSHOTS && Instant::now() < deadline {
            drain_pending_control_dispatches(&control, &mut control_runtime, &mut media)
                .expect("draining control dispatches should succeed");
            while let Some(output) = control_runtime.outbound.pop_front() {
                if let QueuedControlOutput::Payload(bytes) = output {
                    let envelope = ControlEnvelope::decode(bytes.as_slice())
                        .expect("outbound payload must decode as ControlEnvelope");
                    if let Some(control_envelope::Message::Response(response)) = envelope.message {
                        delivered_ids.push(response.request_id);
                    }
                }
            }
            if delivered_ids.len() < CONCURRENT_SNAPSHOTS {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        delivered_ids.sort_unstable();
        assert_eq!(
            delivered_ids,
            (1..=CONCURRENT_SNAPSHOTS as u64).collect::<Vec<_>>(),
            "all concurrent GetCameraSnapshot responses must be delivered without dropping"
        );
        assert!(
            control
                .telemetry
                .snapshot_slots
                .iter()
                .all(|slot| !slot.load(Ordering::Acquire)),
            "all snapshot slots must be released after draining dispatches"
        );
    }

    #[test]
    fn concurrent_timelapse_fetches_do_not_collide_within_limit() {
        use keeppeek_proto::{
            FetchTimelapseSamples, Request, StepStoredFrame, StoredMediaCommand, request,
            stored_media_command,
        };

        let webrtc = WebRtc::new();
        let control = test_api_session_control(&webrtc, SessionId(7));
        let fetch = |id| Request {
            request_id: id,
            command: Some(request::Command::StoredMediaCommand(StoredMediaCommand {
                action: Some(stored_media_command::Action::FetchTimelapseSamples(
                    FetchTimelapseSamples {
                        transfer_id: format!("tl-{id}"),
                        ..Default::default()
                    },
                )),
            })),
        };
        let step = Request {
            request_id: 99,
            command: Some(request::Command::StoredMediaCommand(StoredMediaCommand {
                action: Some(stored_media_command::Action::StepFrame(
                    StepStoredFrame::default(),
                )),
            })),
        };

        let mut held = Vec::new();
        for index in 0..MAX_CONCURRENT_TIMELAPSE_FETCHES {
            held.push(
                acquire_background_slot(&control, &fetch(index as u64))
                    .expect("concurrent timelapse fetch within bound should acquire a slot"),
            );
        }
        assert!(
            acquire_background_slot(&control, &fetch(100)).is_none(),
            "fetching past the bounded concurrency limit must fail closed"
        );
        let step_slot = acquire_background_slot(&control, &step)
            .expect("timelapse slots must not block non-timelapse stored media operations");
        assert!(acquire_background_slot(&control, &step).is_none());

        held[0].store(false, Ordering::Release);
        assert!(acquire_background_slot(&control, &fetch(101)).is_some());
        step_slot.store(false, Ordering::Release);
    }

    struct BlockingMediaHandler {
        started: Sender<()>,
        release: Receiver<()>,
    }

    impl ControlRequestHandler for BlockingMediaHandler {
        fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
            if request.request_id == 42 {
                self.started.send(()).unwrap();
                self.release.recv().unwrap();
            }
            failed_control_dispatch(
                request.request_id,
                ErrorCode::UnsupportedRequest,
                "test media response",
            )
        }
    }

    #[test]
    fn background_media_read_keeps_foreground_control_responsive() {
        use keeppeek_proto::{Request, StoredMediaCommand, request, stored_media_command};

        let control = test_background_control();
        let blocked_media = Request {
            request_id: 42,
            command: Some(request::Command::StoredMediaCommand(StoredMediaCommand {
                action: Some(stored_media_command::Action::Open(Default::default())),
            })),
        };
        assert!(is_background_control_request(&blocked_media));
        let close_request = Request {
            request_id: 46,
            command: Some(request::Command::StoredMediaCommand(StoredMediaCommand {
                action: Some(stored_media_command::Action::Close(Default::default())),
            })),
        };
        assert!(!is_background_control_request(&close_request));
        let close_envelope = ControlEnvelope {
            message: Some(control_envelope::Message::Request(close_request)),
        };

        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(0);
        let (dispatch_tx, dispatch_rx) = bounded(1);
        let handler = Arc::new(BlockingMediaHandler {
            started: started_tx,
            release: release_rx,
        });
        spawn_background_control_operation(
            blocked_media,
            handler.clone(),
            control.background_operation_in_flight.clone(),
            &control,
            dispatch_tx,
        )
        .unwrap();

        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(dispatch_rx.try_recv().is_err());
        let foreground = api_control_reply(
            true,
            &close_envelope.encode_to_vec(),
            Some(handler.as_ref()),
            &control,
            &mut ApiMediaRuntime::default(),
        );
        release_tx.send(()).unwrap();
        assert!(matches!(foreground.envelope.message,
            Some(control_envelope::Message::Response(response)) if response.request_id == 46));

        let dispatch = dispatch_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(dispatch.dispatch.response.request_id, 42);
        assert!(
            control
                .background_operation_in_flight
                .load(Ordering::Acquire)
        );
        dispatch.operation_in_flight.store(false, Ordering::Release);
        assert!(
            !control
                .background_operation_in_flight
                .load(Ordering::Acquire)
        );
    }

    #[test]
    fn archived_media_reads_are_background_and_close_stays_foreground() {
        use keeppeek_proto::{
            ExportCommand, Request, StoredMediaCommand, export_command, request,
            stored_media_command,
        };
        for action in [
            stored_media_command::Action::Open(Default::default()),
            stored_media_command::Action::Seek(Default::default()),
            stored_media_command::Action::Refill(Default::default()),
            stored_media_command::Action::SetPlayback(Default::default()),
        ] {
            assert!(is_background_control_request(&Request {
                request_id: 1,
                command: Some(request::Command::StoredMediaCommand(StoredMediaCommand {
                    action: Some(action),
                })),
            }));
        }
        assert!(!is_background_control_request(&Request {
            request_id: 2,
            command: Some(request::Command::StoredMediaCommand(StoredMediaCommand {
                action: Some(stored_media_command::Action::Close(Default::default())),
            })),
        }));
        assert!(is_background_control_request(&Request {
            request_id: 3,
            command: Some(request::Command::ExportCommand(ExportCommand {
                action: Some(export_command::Action::Download(Default::default())),
            })),
        }));
    }

    #[test]
    fn completed_background_media_replaces_only_its_data_group() {
        let (dispatch_tx, dispatch_rx) = bounded(1);
        let mut runtime = ApiControlRuntime {
            selection: Default::default(),
            dispatch_tx,
            dispatch_rx,
            control_output_ready: false,
            outbound: VecDeque::new(),
            outbound_bytes: 0,
            outbound_messages: 0,
            after_send: Vec::new(),
        };
        let mut media = ApiMediaRuntime::default();
        let operation_in_flight = Arc::new(AtomicBool::new(true));
        for group in ["stored:playback", "other"] {
            media
                .enqueue(vec![OutboundDataMessage {
                    permit: None,
                    target: DataChannelTarget::Reliable,
                    group: group.into(),
                    message: keeppeek_proto::Message::default(),
                }])
                .unwrap();
        }
        let success = ControlDispatch {
            response: ControlResponse {
                request_id: 1,
                result: Some(control_response::Result::Ok(keeppeek_proto::Ok::default())),
            },
            after_send: None,
            data_messages: Vec::new(),
            notifications: Vec::new(),
        };
        assert!(
            runtime
                .dispatch_tx
                .try_send(BackgroundControlDispatch {
                    dispatch: success,
                    data_group: Some("stored:playback".into()),
                    operation_in_flight: operation_in_flight.clone(),
                })
                .is_ok()
        );
        assert!(
            drain_pending_control_dispatches(&test_background_control(), &mut runtime, &mut media)
                .unwrap()
        );
        assert!(!operation_in_flight.load(Ordering::Acquire));
        assert_eq!(media.outbound.len(), 1);
        assert!(matches!(media.outbound.front(),
            Some(QueuedApiData::Message(message)) if message.group == "other"));

        let failure = failed_control_dispatch(2, ErrorCode::Rejected, "seek failed");
        assert!(
            runtime
                .dispatch_tx
                .try_send(BackgroundControlDispatch {
                    dispatch: failure,
                    data_group: Some("other".into()),
                    operation_in_flight,
                })
                .is_ok()
        );
        assert!(
            drain_pending_control_dispatches(&test_background_control(), &mut runtime, &mut media)
                .unwrap()
        );
        assert_eq!(media.outbound.len(), 1);
    }

    #[test]
    fn control_requests_receive_correlated_fail_closed_responses() {
        use keeppeek_proto::{CameraControlCommand, Request, request};

        struct UnsupportedHandler;

        impl ControlRequestHandler for UnsupportedHandler {
            fn handle(&self, request: Request) -> ControlDispatch {
                ControlDispatch {
                    response: ControlResponse {
                        request_id: request.request_id,
                        result: Some(control_response::Result::Error(ControlError {
                            code: ErrorCode::UnsupportedRequest as i32,
                            message: "unsupported test command".to_owned(),
                            details: Vec::new(),
                        })),
                    },
                    after_send: None,
                    data_messages: Vec::new(),
                    notifications: Vec::new(),
                }
            }
        }

        let request = ControlEnvelope {
            message: Some(control_envelope::Message::Request(Request {
                request_id: 42,
                command: Some(request::Command::CameraControlCommand(
                    CameraControlCommand { action: None },
                )),
            })),
        };

        let reply = control_reply(true, &request.encode_to_vec(), Some(&UnsupportedHandler));
        let Some(control_envelope::Message::Response(response)) = reply.envelope.message else {
            panic!("control request must produce a response envelope");
        };
        assert_eq!(response.request_id, 42);
        let Some(control_response::Result::Error(error)) = response.result else {
            panic!("unsupported control request must fail closed");
        };
        assert_eq!(error.code, ErrorCode::UnsupportedRequest as i32);
    }

    #[test]
    fn control_output_retries_backpressure_without_losing_dispatch_order() {
        let action_ran = Arc::new(AtomicBool::new(false));
        let action_result = action_ran.clone();
        let mut dispatch = envelope_dispatch(failed_control_dispatch(
            42,
            ErrorCode::Rejected,
            "test response",
        ));
        dispatch.data_messages.push(OutboundDataMessage {
            permit: None,
            target: DataChannelTarget::Reliable,
            group: "test-data".to_owned(),
            message: keeppeek_proto::Message::default(),
        });
        dispatch
            .notifications
            .push(keeppeek_proto::Notification::default());
        dispatch.after_send = Some(Box::new(move || {
            action_result.store(true, Ordering::Release);
        }));

        let (dispatch_tx, dispatch_rx) = bounded(1);
        let mut control_runtime = ApiControlRuntime {
            selection: Default::default(),
            dispatch_tx,
            dispatch_rx,
            control_output_ready: false,
            outbound: VecDeque::new(),
            outbound_bytes: 0,
            outbound_messages: 0,
            after_send: Vec::new(),
        };
        let mut media = ApiMediaRuntime::default();
        media.enqueue_stream_state(
            &TrackId::parse("camera-0".to_owned()).unwrap(),
            StreamKind::Sub,
        );
        enqueue_control_dispatch(dispatch, &mut control_runtime).unwrap();

        let mut blocked_writes = 0;
        flush_control_channel_outputs(&mut control_runtime, &mut media, |_| {
            blocked_writes += 1;
            Ok(false)
        })
        .unwrap();
        assert_eq!(blocked_writes, 1);
        assert_eq!(control_runtime.outbound.len(), 4);
        assert!(media.outbound.is_empty());
        assert_eq!(media.control_notifications.len(), 1);
        assert!(control_runtime.after_send.is_empty());
        assert!(!action_ran.load(Ordering::Acquire));

        let mut envelopes = Vec::new();
        flush_control_channel_outputs(&mut control_runtime, &mut media, |payload| {
            envelopes.push(ControlEnvelope::decode(payload).unwrap());
            Ok(true)
        })
        .unwrap();

        assert!(control_runtime.outbound.is_empty());
        assert_eq!(control_runtime.outbound_bytes, 0);
        assert_eq!(control_runtime.outbound_messages, 0);
        assert_eq!(envelopes.len(), 3);
        assert!(matches!(
            &envelopes[0].message,
            Some(control_envelope::Message::Response(response)) if response.request_id == 42
        ));
        assert!(matches!(
            &envelopes[1].message,
            Some(control_envelope::Message::Notification(_))
        ));
        assert!(matches!(
            &envelopes[2].message,
            Some(control_envelope::Message::Notification(
                keeppeek_proto::Notification {
                    event: Some(
                        keeppeek_proto::notification::Event::SubscriptionStreamState(
                            keeppeek_proto::SubscriptionStreamState {
                                subscription_id,
                                active_variant_id,
                                ..
                            }
                        )
                    )
                }
            )) if subscription_id == "camera-0" && active_variant_id == "sub"
        ));
        assert!(media.control_notifications.is_empty());
        assert_eq!(media.outbound.len(), 1);
        assert_eq!(media.outbound[0].group(), "test-data");
        assert_eq!(control_runtime.after_send.len(), 1);
        for action in std::mem::take(&mut control_runtime.after_send) {
            action();
        }
        assert!(action_ran.load(Ordering::Acquire));
    }

    #[test]
    fn api_media_quality_update_reuses_mid_without_dropping_the_active_source() {
        let inner = Arc::new(Inner::default());
        let poller = Arc::new(Poller::new().unwrap());
        let shutdown = Arc::new(AtomicBool::new(false));
        let camera_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let session = ApiSessionControl {
            session_id: SessionId(1),
            inner: inner.clone(),
            recording_demand: None,
            poller,
            shutdown,
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx: bounded(1).0,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        };
        let mut media = ApiMediaRuntime {
            permits: TransportPermits::default(),
            bandwidth: bandwidth::SessionBandwidth::default(),
            available_video_mids: vec![Mid::from("video_0")],
            available_audio_mids: Vec::new(),
            video_clocks_by_mid: HashMap::new(),
            audio_clocks_by_mid: HashMap::new(),
            tracks: Vec::new(),
            audio_tracks: Vec::new(),
            outbound: VecDeque::new(),
            outbound_bytes: 0,
            control_notifications: VecDeque::new(),
            control_notification_bytes: 0,
            interactive_ice: None,
            pending_remote_candidates: Vec::new(),
        };
        let request = keeppeek_proto::SubscribeMedia {
            live_audio_preview_offset_ms: None,
            subscription_id: "front-door".to_owned(),
            source_session_id: "camera:front-door".to_owned(),
            kind: keeppeek_proto::MediaKind::Video as i32,
            requested_delivery_transport: keeppeek_proto::DeliveryTransport::Rtp as i32,
            video_quality: keeppeek_proto::VideoQuality::Auto as i32,
            variant_id: String::new(),
        };

        let first = media
            .subscribe(
                &session,
                &request,
                MediaSubscriptionPlan {
                    media_kind: keeppeek_proto::MediaKind::Video,
                    source_session_id: request.source_session_id.clone(),
                    camera_ip,
                    has_main_stream: true,
                    has_sub_stream: true,
                    recording_label: "front-door".to_owned(),
                    quality: StreamQuality::Auto,
                    delivery_transport: keeppeek_proto::DeliveryTransport::Rtp,
                    codec: keeppeek_proto::CodecDescriptor {
                        name: "h264".to_owned(),
                        parameters: HashMap::new(),
                    },
                    format: keeppeek_proto::MediaDataFormat::default(),
                    selected_variant_id: "sub".to_owned(),
                },
            )
            .unwrap();
        assert!(matches!(
            first.delivery,
            Some(keeppeek_proto::subscription_result::Delivery::Rtp(
                keeppeek_proto::RtpDelivery { ref mid }
            )) if mid == "video_0"
        ));
        assert!(media.available_video_mids.is_empty());
        assert_eq!(
            inner.sources.lock().unwrap()[&Source {
                camera_ip,
                stream: StreamKind::Sub
            }]
                .subscribers
                .len(),
            1
        );
        assert!(matches!(
            media.control_notifications.pop_front().map(|n|n.value),
            Some(keeppeek_proto::Notification {
                event: Some(
                    keeppeek_proto::notification::Event::SubscriptionStreamState(
                        keeppeek_proto::SubscriptionStreamState {
                            subscription_id,
                            active_variant_id,
                            ..
                        }
                    )
                )
            }) if subscription_id == request.subscription_id && active_variant_id == "sub"
        ));

        let replacement = media
            .subscribe(
                &session,
                &keeppeek_proto::SubscribeMedia {
                    video_quality: keeppeek_proto::VideoQuality::High as i32,
                    ..request.clone()
                },
                MediaSubscriptionPlan {
                    media_kind: keeppeek_proto::MediaKind::Video,
                    source_session_id: request.source_session_id.clone(),
                    camera_ip,
                    has_main_stream: true,
                    has_sub_stream: true,
                    recording_label: "front-door".to_owned(),
                    quality: StreamQuality::High,
                    delivery_transport: keeppeek_proto::DeliveryTransport::Rtp,
                    codec: keeppeek_proto::CodecDescriptor {
                        name: "h264".to_owned(),
                        parameters: HashMap::new(),
                    },
                    format: keeppeek_proto::MediaDataFormat::default(),
                    selected_variant_id: "main".to_owned(),
                },
            )
            .unwrap();
        assert!(matches!(
            replacement.delivery,
            Some(keeppeek_proto::subscription_result::Delivery::Rtp(
                keeppeek_proto::RtpDelivery { ref mid }
            )) if mid == "video_0"
        ));
        assert_eq!(
            media.tracks[0].runtime.subscription.requested_quality(),
            Some(StreamQuality::High)
        );
        assert!(media.control_notifications.is_empty());
        assert_eq!(
            inner.sources.lock().unwrap()[&Source {
                camera_ip,
                stream: StreamKind::Sub
            }]
                .subscribers
                .len(),
            1
        );
        assert_eq!(
            inner
                .sources
                .lock()
                .unwrap()
                .get(&Source {
                    camera_ip,
                    stream: StreamKind::Main
                })
                .map_or(0, |source| source.subscribers.len()),
            0
        );

        media.unsubscribe(&session, &[request.subscription_id]);
        assert_eq!(media.available_video_mids, vec![Mid::from("video_0")]);
        assert!(
            inner
                .sources
                .lock()
                .unwrap()
                .values()
                .all(|source| source.subscribers.is_empty())
        );
    }

    fn subscribe_test_aac(
        session: &ApiSessionControl,
        media: &mut ApiMediaRuntime,
        source: Source,
    ) {
        use keeppeek_proto as proto;
        let request = proto::SubscribeMedia {
            subscription_id: "audio-front".into(),
            ..Default::default()
        };
        media
            .subscribe(
                session,
                &request,
                MediaSubscriptionPlan {
                    media_kind: proto::MediaKind::Audio,
                    source_session_id: "front:first".into(),
                    camera_ip: source.camera_ip,
                    has_main_stream: true,
                    has_sub_stream: false,
                    recording_label: "front".into(),
                    quality: StreamQuality::High,
                    delivery_transport: proto::DeliveryTransport::ReliableData,
                    codec: proto::CodecDescriptor {
                        name: "aac".into(),
                        ..Default::default()
                    },
                    format: Default::default(),
                    selected_variant_id: "main".into(),
                },
            )
            .unwrap();
    }

    #[test]
    fn saved_offset_updates_the_playing_aac_binding_presentation_timestamps() {
        use keeppeek_media_core::recorded_audio::LiveAudioSettings;
        use keeppeek_proto::{audio_message, message};
        let session = test_background_control();
        let webrtc = WebRtc {
            live: Publisher {
                inner: session.inner.clone(),
            },
            recording_demand: None,
        };
        let source = Source {
            camera_ip: Ipv4Addr::LOCALHOST.into(),
            stream: StreamKind::Main,
        };
        let mut rtc = rtc_config().build(Instant::now());
        let mut media = ApiMediaRuntime::default();
        subscribe_test_aac(&session, &mut media, source);
        let mut presentations = Vec::new();
        let initial = Instant::now() + Duration::from_millis(1);
        for (index, delay) in [0_u64, 0, 80, 80, 0].into_iter().enumerate() {
            webrtc.configure_live_audio(
                source.camera_ip,
                LiveAudioSettings {
                    default_offset_ms: Some(delay as i32),
                    ..Default::default()
                },
            );
            let received = initial + Duration::from_millis(index as u64 * 20);
            webrtc.live.publish_audio(
                source,
                WebRtcAudioFrame {
                    codec: WebRtcAudioCodec::Aac,
                    sample_rate_hz: 48000,
                    channel_count: 1,
                    duration: Some(Duration::from_millis(20)),
                    timestamp: None,
                    received_at: received,
                    data: Bytes::from_static(b"AAC"),
                },
            );
            let track = &mut media.audio_tracks[0].runtime;
            let result = drive_audio_track_runtime(
                &mut rtc,
                track,
                true,
                received + Duration::from_millis(delay),
                &mut media.permits,
            )
            .unwrap();
            let Some(message::Message::Audio(audio)) =
                &result.data_messages[0].value[0].message.message
            else {
                panic!("expected listener audio")
            };
            let Some(audio_message::Message::Frame(frame)) = &audio.message else {
                panic!("expected AAC frame")
            };
            let stamp = frame.timestamp.unwrap();
            presentations.push((
                frame.stream_binding_id.clone(),
                i128::from(stamp.seconds) * 1_000_000_000 + i128::from(stamp.nanos),
            ));
        }
        let (binding, anchor) = &presentations[0];
        for ((id, t), ms) in presentations.iter().zip([0, 20, 120, 140, 80]) {
            assert_eq!(id, binding);
            assert_eq!(t - anchor, ms * 1_000_000);
        }
    }

    #[test]
    fn live_preview_admission_reuses_tracks_and_retires_stale_reliable_audio() {
        use keeppeek_proto::{self, DeliveryTransport, MediaKind};
        let session = test_background_control();
        let mut media = ApiMediaRuntime {
            available_video_mids: vec![Mid::from("video_0")],
            available_audio_mids: vec![Mid::from("audio_0")],
            ..Default::default()
        };
        for (kind, transport) in [
            (MediaKind::Video, DeliveryTransport::Rtp),
            (MediaKind::Audio, DeliveryTransport::ReliableData),
            (MediaKind::Audio, DeliveryTransport::Rtp),
        ] {
            let id = if kind == MediaKind::Audio {
                "audio-front"
            } else {
                "video-front"
            };
            let plan = MediaSubscriptionPlan {
                media_kind: kind,
                source_session_id: "camera:front".into(),
                camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                has_main_stream: true,
                has_sub_stream: true,
                recording_label: "front".into(),
                quality: StreamQuality::Low,
                delivery_transport: transport,
                codec: proto::CodecDescriptor {
                    name: if kind == MediaKind::Audio {
                        "aac"
                    } else {
                        "h264"
                    }
                    .into(),
                    ..Default::default()
                },
                format: Default::default(),
                selected_variant_id: "sub".into(),
            };
            let mut request = proto::SubscribeMedia {
                subscription_id: id.into(),
                source_session_id: plan.source_session_id.clone(),
                kind: kind as i32,
                requested_delivery_transport: transport as i32,
                variant_id: "sub".into(),
                ..Default::default()
            };
            for value in [-201, 201] {
                request.live_audio_preview_offset_ms = Some(value);
                let error = media
                    .subscribe(&session, &request, plan.clone())
                    .unwrap_err();
                assert_eq!(
                    error.message,
                    "live audio preview offset must be between -200 and +200 milliseconds"
                );
            }
            request.live_audio_preview_offset_ms = Some(-200);
            let first = media.subscribe(&session, &request, plan.clone()).unwrap();
            assert_eq!(first.live_audio.unwrap().applied_offset_ms, -200);
            let mut new_source = plan.clone();
            new_source.source_session_id.push_str(":next");
            let mut next_request = request.clone();
            next_request
                .source_session_id
                .clone_from(&new_source.source_session_id);
            assert!(
                media
                    .subscribe(&session, &next_request, new_source)
                    .is_err()
            );
            if transport == DeliveryTransport::ReliableData {
                for incompatible in [
                    MediaSubscriptionPlan {
                        selected_variant_id: "main".into(),
                        ..plan.clone()
                    },
                    MediaSubscriptionPlan {
                        delivery_transport: DeliveryTransport::Rtp,
                        ..plan.clone()
                    },
                ] {
                    assert!(media.subscribe(&session, &request, incompatible).is_err());
                }
                assert_eq!(
                    media
                        .subscribe(&session, &request, plan.clone())
                        .unwrap()
                        .delivery,
                    first.delivery
                );
                let Some(proto::subscription_result::Delivery::MediaData(binding)) =
                    &first.delivery
                else {
                    panic!("expected audio binding")
                };
                media
                    .enqueue(vec![OutboundDataMessage {
                        permit: None,
                        target: DataChannelTarget::Reliable,
                        group: binding.stream_binding_id.clone(),
                        message: test_event_data_message(),
                    }])
                    .unwrap();
            }
            if kind == MediaKind::Video {
                media.tracks[0]
                    .runtime
                    .keyframe_gate
                    .mark_written(FrameOrigin::Live);
            }
            request.live_audio_preview_offset_ms = Some(200);
            let second = media.subscribe(&session, &request, plan.clone()).unwrap();
            assert_eq!(second.live_audio.unwrap().applied_offset_ms, 200);
            if kind == MediaKind::Audio && transport == DeliveryTransport::Rtp {
                let t = Instant::now();
                let before = media.audio_tracks[0].runtime.clock.map(
                    t,
                    Some(Duration::from_secs(90)),
                    8000,
                    Some(Duration::from_millis(20)),
                );
                media.unsubscribe(&session, &[id.to_owned()]);
                let mut replacement = plan;
                replacement.selected_variant_id = "main".into();
                media.subscribe(&session, &request, replacement).unwrap();
                let after =
                    media.audio_tracks[0]
                        .runtime
                        .clock
                        .map(t, Some(Duration::ZERO), 8000, None);
                assert_eq!(after, before + Duration::from_millis(20));
                media.unsubscribe(&session, &[id.to_owned()]);
            } else if transport == DeliveryTransport::Rtp {
                assert_eq!(first.delivery, second.delivery);
                assert!(media.available_video_mids.is_empty());
                assert_eq!(media.tracks.len(), 1);
                assert!(media.tracks[0].runtime.keyframe_gate.has_live_gop());
                media.unsubscribe(&session, &[id.to_owned()]);
            } else {
                assert_ne!(first.delivery, second.delivery);
                assert_eq!(media.audio_tracks.len() + media.tracks.len(), 1);
                assert!(media.outbound.is_empty());
                request.live_audio_preview_offset_ms = None;
                let normal = media.subscribe(&session, &request, plan).unwrap();
                let Some(proto::subscription_result::Delivery::MediaData(binding)) =
                    normal.delivery
                else {
                    panic!("expected audio binding")
                };
                media
                    .enqueue(vec![OutboundDataMessage {
                        permit: None,
                        target: DataChannelTarget::Reliable,
                        group: binding.stream_binding_id,
                        message: test_event_data_message(),
                    }])
                    .unwrap();
                media.unsubscribe(&session, &[id.to_owned()]);
                assert!(media.outbound.is_empty());
                assert!(media.audio_tracks.is_empty());
            }
        }
    }

    #[test]
    fn live_video_rejects_reliable_data_and_emits_dd_header_extension_over_rtp() {
        let session = test_background_control();
        let mut media = ApiMediaRuntime::default();
        let request = keeppeek_proto::SubscribeMedia {
            live_audio_preview_offset_ms: None,
            subscription_id: "detector-input".to_owned(),
            source_session_id: "camera:front-door".to_owned(),
            kind: keeppeek_proto::MediaKind::Video as i32,
            requested_delivery_transport: keeppeek_proto::DeliveryTransport::ReliableData as i32,
            video_quality: keeppeek_proto::VideoQuality::Low as i32,
            variant_id: String::new(),
        };
        let error = media
            .subscribe(
                &session,
                &request,
                MediaSubscriptionPlan {
                    media_kind: keeppeek_proto::MediaKind::Video,
                    source_session_id: request.source_session_id.clone(),
                    camera_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
                    has_main_stream: true,
                    has_sub_stream: true,
                    recording_label: "front-door".to_owned(),
                    quality: StreamQuality::Low,
                    delivery_transport: keeppeek_proto::DeliveryTransport::ReliableData,
                    codec: keeppeek_proto::CodecDescriptor {
                        name: "h264".to_owned(),
                        parameters: HashMap::new(),
                    },
                    format: keeppeek_proto::MediaDataFormat::default(),
                    selected_variant_id: "sub".to_owned(),
                },
            )
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidRequest);
        assert_eq!(error.message, "live video requires RTP delivery");

        let now = Instant::now();
        let browser_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 50_011).into();
        let server_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 50_012).into();
        let mut browser = rtc_config().set_rtp_mode(true).build(now);
        browser.add_local_candidate(Candidate::host(browser_addr, "udp").unwrap());
        let mut server = rtc_config().set_ice_lite(true).build(now);
        server.add_local_candidate(Candidate::host(server_addr, "udp").unwrap());

        let mut changes = browser.sdp_api();
        let video_mid = changes.add_media(
            MediaKind::Video,
            str0m::media::Direction::RecvOnly,
            None,
            None,
            None,
        );
        let (offer, pending) = changes.apply().unwrap();
        let answer = server.sdp_api().accept_offer(offer).unwrap();
        browser.sdp_api().accept_answer(pending, answer).unwrap();

        let mut current = now;
        let mut connected = false;
        for _ in 0..256 {
            let mut b_ready = false;
            let mut s_ready = false;
            for _ in 0..64 {
                match browser.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(Event::Connected) => b_ready = true,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => server
                        .handle_input(Input::Receive(
                            current,
                            Receive {
                                proto: Protocol::Udp,
                                source: browser_addr,
                                destination: server_addr,
                                contents: (&tx.contents[..]).try_into().unwrap(),
                            },
                        ))
                        .unwrap(),
                }
            }
            for _ in 0..64 {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(Event::Connected) => s_ready = true,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => browser
                        .handle_input(Input::Receive(
                            current,
                            Receive {
                                proto: Protocol::Udp,
                                source: server_addr,
                                destination: browser_addr,
                                contents: (&tx.contents[..]).try_into().unwrap(),
                            },
                        ))
                        .unwrap(),
                }
            }
            connected |= b_ready || s_ready;
            if connected && server.is_connected() && browser.is_connected() {
                break;
            }
            current += Duration::from_millis(20);
            browser.handle_input(Input::Timeout(current)).unwrap();
            server.handle_input(Input::Timeout(current)).unwrap();
        }
        assert!(server.is_connected() && browser.is_connected());

        let mut clock = MediaClock::default();
        let mut permits = TransportPermits::default();
        let f0 = h264_sps_idr_frame(0x640033, current, Duration::ZERO);
        let f1 = MediaFrame {
            codec: VideoCodec::H264,
            is_keyframe: false,
            received_at: current + Duration::from_millis(33),
            timestamp: Some(Duration::from_millis(33)),
            data: test_media_frame_data(MediaFrameData::new(Bytes::from_static(&[
                0, 0, 0, 5, 0x41, 0x9A, 0x01, 0x02, 0x03,
            ]))),
        };
        let f2 = MediaFrame {
            codec: VideoCodec::H265,
            is_keyframe: true,
            received_at: current + Duration::from_millis(66),
            timestamp: Some(Duration::from_millis(66)),
            data: test_media_frame_data(MediaFrameData::new(fixture_video_keyframe(
                "cc-4k-640x360-h265.mp4",
                mp4::MediaType::H265,
            ))),
        };
        assert!(
            write_frame(
                &mut server,
                Some(video_mid),
                &f0,
                &mut clock,
                None,
                &mut permits
            )
            .unwrap()
        );
        assert!(
            write_frame(
                &mut server,
                Some(video_mid),
                &f1,
                &mut clock,
                None,
                &mut permits
            )
            .unwrap()
        );
        assert!(
            write_frame(
                &mut server,
                Some(video_mid),
                &f2,
                &mut clock,
                None,
                &mut permits
            )
            .unwrap()
        );
        assert_eq!(clock.next_frame_number, 3);

        let mut received_dds = Vec::new();
        for _ in 0..64 {
            let mut tx_packets = Vec::new();
            for _ in 0..64 {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => tx_packets.push(tx),
                }
            }
            for tx in tx_packets {
                browser
                    .handle_input(Input::Receive(
                        current,
                        Receive {
                            proto: Protocol::Udp,
                            source: server_addr,
                            destination: browser_addr,
                            contents: (&tx.contents[..]).try_into().unwrap(),
                        },
                    ))
                    .unwrap();
            }
            for _ in 0..64 {
                match browser.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(Event::RtpPacket(packet)) => {
                        if let Some(dd) = packet
                            .header
                            .ext_vals
                            .user_values
                            .get::<dependency_descriptor::DependencyDescriptor>()
                        {
                            received_dds.push((*dd, packet.header.marker));
                        }
                    }
                    Output::Event(_) | Output::Transmit(_) => {}
                }
            }
            if received_dds
                .iter()
                .any(|(dd, _)| dd.frame_number == 2 && dd.end_of_frame)
            {
                break;
            }
            current += Duration::from_millis(20);
            server.handle_input(Input::Timeout(current)).unwrap();
            browser.handle_input(Input::Timeout(current)).unwrap();
        }
        let frame_numbers: Vec<u16> = received_dds.iter().map(|(dd, _)| dd.frame_number).collect();
        assert!(
            frame_numbers.contains(&0),
            "missing DD frame 0: {received_dds:?}"
        );
        assert!(
            frame_numbers.contains(&1),
            "missing DD frame 1: {received_dds:?}"
        );
        assert!(
            frame_numbers.contains(&2),
            "missing DD frame 2: {received_dds:?}"
        );
        assert!(received_dds.iter().any(|(dd, marker)| dd.frame_number == 0
            && dd.is_keyframe
            && dd.end_of_frame
            && *marker));
        assert!(received_dds.iter().any(|(dd, marker)| dd.frame_number == 1
            && !dd.is_keyframe
            && dd.start_of_frame
            && dd.end_of_frame
            && *marker));
        assert!(received_dds.iter().any(|(dd, marker)| dd.frame_number == 2
            && dd.is_keyframe
            && dd.end_of_frame
            && *marker));
    }

    #[test]
    fn api_session_accepts_the_documented_data_channel_offer() {
        struct SessionCloseHandler {
            closed_tx: Sender<SessionId>,
        }

        impl ControlRequestHandler for SessionCloseHandler {
            fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
                failed_control_dispatch(
                    request.request_id,
                    ErrorCode::UnsupportedRequest,
                    "test handler does not process control requests",
                )
            }

            fn session_closed(&self, session_id: SessionId) {
                self.closed_tx.send(session_id).unwrap();
            }
        }

        let mut offerer = rtc_config().build(Instant::now());
        let mut changes = offerer.sdp_api();
        for config in session_channel_configs() {
            changes.add_channel_with_config(config);
        }
        let (offer, _) = changes.apply().unwrap();
        let webrtc = WebRtc::new();
        let (closed_tx, closed_rx) = bounded(1);
        let handler: Arc<dyn ControlRequestHandler> = Arc::new(SessionCloseHandler { closed_tx });
        webrtc.set_control_handler(Arc::downgrade(&handler));

        let session = webrtc.accept_api_offer(offer).unwrap();
        let answer = session.answer.to_sdp_string();
        assert!(answer.lines().any(|line| line.starts_with("m=application")));
        assert!(answer.lines().any(|line| line == "a=ice-lite"));
        assert!(webrtc.active_api_session_ids().contains(&session.id));

        let connected = webrtc.health_snapshot();
        assert_eq!(connected.active_sessions, 1);
        assert_eq!(connected.multi_track_sessions, 1);
        assert_eq!(connected.multi_tracks, 0);
        assert_eq!(connected.fixed_sessions, 0);

        let source = test_source();
        let (tx, _rx) = bounded(1);
        let subscription = SourceSubscription::fixed(
            webrtc.live.inner.clone(),
            SessionSender {
                id: session.id,
                track_id: Some(TrackId::parse("camera-0".to_owned()).unwrap()),
                tx,
                queue_stats: Arc::new(SessionQueueStats::default()),
                queue_high_water: webrtc.live.inner.queue_high_water.clone(),
                latest_keyframe: Arc::new(Mutex::new(None)),
                control: None,
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
            },
            source,
            None,
        );
        let streaming = webrtc.health_snapshot();
        assert_eq!(streaming.active_sessions, 1);
        assert_eq!(streaming.multi_track_sessions, 1);
        assert_eq!(streaming.multi_tracks, 1);
        assert_eq!(streaming.fixed_sessions, 0);

        drop(subscription);
        assert!(webrtc.close_api_session(session.id));
        assert_eq!(
            closed_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            session.id
        );
        assert!(!webrtc.active_api_session_ids().contains(&session.id));
        assert!(!webrtc.close_api_session(session.id));
        assert!(webrtc.live.inner.sessions.threads_are_empty());
        webrtc.shutdown();
    }

    #[test]
    fn prepared_api_offer_waits_for_start_before_spawning_and_initial_capabilities() {
        struct CapabilitiesOrderHandler {
            registered: Arc<AtomicBool>,
            observed_tx: Sender<(SessionId, bool)>,
        }

        impl ControlRequestHandler for CapabilitiesOrderHandler {
            fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
                failed_control_dispatch(
                    request.request_id,
                    ErrorCode::UnsupportedRequest,
                    "test handler does not process control requests",
                )
            }

            fn initial_capabilities(
                &self,
                session_id: SessionId,
            ) -> Option<keeppeek_proto::ServerCapabilities> {
                let was_registered = self.registered.load(Ordering::Acquire);
                let _ = self.observed_tx.send((session_id, was_registered));
                Some(keeppeek_proto::ServerCapabilities::default())
            }
        }

        let webrtc = WebRtc::new();
        let registered = Arc::new(AtomicBool::new(false));
        let (observed_tx, observed_rx) = bounded(1);
        let handler: Arc<dyn ControlRequestHandler> = Arc::new(CapabilitiesOrderHandler {
            registered: registered.clone(),
            observed_tx,
        });
        webrtc.set_control_handler(Arc::downgrade(&handler));

        let mut prepared = webrtc.prepare_api_offer(test_api_offer()).unwrap();
        let session_id = prepared.id();
        assert!(webrtc.live.inner.sessions.threads_are_empty());
        assert!(!webrtc.active_api_session_ids().contains(&session_id));

        prepared.register_control();
        assert!(webrtc.active_api_session_ids().contains(&session_id));
        assert!(webrtc.live.inner.sessions.threads_are_empty());
        assert!(observed_rx.try_recv().is_err());

        registered.store(true, Ordering::Release);
        let answer = prepared.start().unwrap();
        assert!(!answer.to_sdp_string().is_empty());
        let (observed_id, was_registered) =
            observed_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(observed_id, session_id);
        assert!(
            was_registered,
            "mutual-SNAP initial_capabilities must not run before session registration",
        );

        assert!(webrtc.close_api_session(session_id));
        assert!(webrtc.live.inner.sessions.threads_are_empty());
        assert!(!webrtc.live.inner.sessions.contains_reserved_id(session_id));
        webrtc.shutdown();
    }

    #[test]
    fn dropping_unstarted_prepared_api_session_releases_session_id_without_spawning() {
        let webrtc = WebRtc::new();
        let prepared = webrtc.prepare_api_offer(test_api_offer()).unwrap();
        let session_id = prepared.id();
        assert!(webrtc.live.inner.sessions.contains_reserved_id(session_id));
        assert!(webrtc.live.inner.sessions.threads_are_empty());

        drop(prepared);

        assert!(webrtc.live.inner.sessions.threads_are_empty());
        assert!(!webrtc.active_api_session_ids().contains(&session_id));
        assert!(!webrtc.live.inner.sessions.contains_reserved_id(session_id));
        webrtc.shutdown();
    }

    #[test]
    fn closing_registered_prepared_api_session_before_start_finishes_cleanly() {
        struct CloseObserver {
            closed_tx: Sender<SessionId>,
        }

        impl ControlRequestHandler for CloseObserver {
            fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
                failed_control_dispatch(
                    request.request_id,
                    ErrorCode::UnsupportedRequest,
                    "test handler does not process control requests",
                )
            }

            fn session_closed(&self, session_id: SessionId) {
                let _ = self.closed_tx.send(session_id);
            }
        }

        let webrtc = WebRtc::new();
        let (closed_tx, closed_rx) = bounded(1);
        let handler: Arc<dyn ControlRequestHandler> = Arc::new(CloseObserver { closed_tx });
        webrtc.set_control_handler(Arc::downgrade(&handler));

        let mut prepared = webrtc.prepare_api_offer(test_api_offer()).unwrap();
        let session_id = prepared.id();
        let control = prepared.control.clone();
        prepared.register_control();

        assert!(webrtc.request_api_session_close(session_id));
        let answer = prepared.start().unwrap();
        assert!(!answer.to_sdp_string().is_empty());
        assert_eq!(closed_rx.try_recv().unwrap(), session_id);
        assert!(control.wait_for_finish());
        assert!(webrtc.live.inner.sessions.threads_are_empty());
        assert!(!webrtc.active_api_session_ids().contains(&session_id));
        assert!(!webrtc.live.inner.sessions.contains_reserved_id(session_id));
        webrtc.shutdown();
    }

    #[test]
    fn dropping_one_track_keeps_sibling_subscription_active() {
        let inner = Arc::new(Inner::default());
        let poller = Arc::new(Poller::new().unwrap());
        let source = test_source();
        let first_id = TrackId::parse("first".to_owned()).unwrap();
        let second_id = TrackId::parse("second".to_owned()).unwrap();
        let first = SessionSender {
            id: SessionId(1),
            track_id: Some(first_id),
            tx: bounded(1).0,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: Arc::new(AtomicUsize::new(0)),
            latest_keyframe: Arc::new(Mutex::new(None)),
            control: None,
            poller: poller.clone(),
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let second = SessionSender {
            id: SessionId(1),
            track_id: Some(second_id),
            tx: bounded(1).0,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: Arc::new(AtomicUsize::new(0)),
            latest_keyframe: Arc::new(Mutex::new(None)),
            control: None,
            poller,
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let first_subscription = SourceSubscription::fixed(inner.clone(), first, source, None);
        let second_subscription = SourceSubscription::fixed(inner.clone(), second, source, None);

        assert_eq!(inner.sources.lock().unwrap()[&source].subscribers.len(), 2);
        drop(first_subscription);
        assert_eq!(inner.sources.lock().unwrap()[&source].subscribers.len(), 1);
        drop(second_subscription);
        assert_eq!(inner.sources.lock().unwrap()[&source].subscribers.len(), 0);
    }

    #[test]
    fn talkback_audio_is_fanned_out_to_each_armed_source() {
        let publisher = Publisher::default();
        let session_id = SessionId::from_u64(9);
        assert!(publisher.arm_talkback(session_id, &["front".to_owned(), "side".to_owned()]));
        publisher.route_talkback_audio(
            session_id,
            WebRtcAudioFrame {
                codec: audio::AudioCodec::PcmS16Le,
                sample_rate_hz: 8_000,
                channel_count: 1,
                duration: None,
                timestamp: None,
                received_at: Instant::now(),
                data: Bytes::from_static(&[1, 2, 3]),
            },
        );

        assert_eq!(
            publisher.take_talkback_audio("front").unwrap().data,
            Bytes::from_static(&[1, 2, 3])
        );
        assert_eq!(
            publisher.take_talkback_audio("side").unwrap().data,
            Bytes::from_static(&[1, 2, 3])
        );
        publisher.disarm_talkback(session_id);
    }

    #[test]
    fn live_audio_mixed_listeners_reserve_the_shared_annex_b_cache_before_it_is_populated() {
        let camera = Arc::new(live_timing::CameraTiming::default());
        let mut delayed = live_timing::Queue::new(camera.clone());
        let mut immediate = live_timing::Queue::new(camera);
        delayed.set_preview(Some(-100));
        let received = Instant::now();
        let source = test_source();
        let (tx, rx) = bounded(1);
        let mut avcc = vec![0x65; live_timing::MAX_VIDEO_BYTES * 3 / 8];
        let nal_size = u32::try_from(avcc.len() - 4).unwrap();
        avcc[..4].copy_from_slice(&nal_size.to_be_bytes());
        let mut frame = live_frame(true);
        frame.received_at = received;
        frame.data = test_media_frame_data(MediaFrameData::new(avcc.clone().into()));
        let send = |frame| {
            tx.send(SessionCommand::Frame {
                sequence: 1,
                source,
                frame,
            })
            .unwrap();
        };
        send(frame.clone());
        assert!(matches!(
            next_video_frame(&rx, &mut delayed, received),
            Err(TryRecvError::Empty)
        ));
        assert!(frame.data.annexb.get().is_none());
        send(frame.clone());
        let (SessionCommand::Frame { frame: ready, .. }, _) =
            next_video_frame(&rx, &mut immediate, received).unwrap();
        assert_eq!(ready.data.annexb().len(), avcc.len());
        assert!(frame.data.annexb.get().is_some());
        // A distinct frame with equal timing and bytes requires its own conversion cache.
        frame.data = test_media_frame_data(MediaFrameData::new(avcc.into()));
        send(frame);
        assert!(matches!(
            next_video_frame(&rx, &mut delayed, received),
            Err(TryRecvError::Empty)
        ));
        let stats = delayed.report(source.stream);
        assert_eq!(stats.held_video_frames, 1);
        assert_eq!(stats.capacity_drops, 1);
        let due = received + Duration::from_millis(100);
        let (
            SessionCommand::Frame {
                frame: retained, ..
            },
            _,
        ) = next_video_frame(&rx, &mut delayed, due).unwrap();
        assert!(plurality::Arc::ptr_eq(&retained.data, &ready.data));
        assert_eq!(delayed.report(source.stream).held_video_bytes, 0);
    }

    #[test]
    fn live_audio_negative_preview_holds_video_and_invalidates_serialized_delivery_on_reset() {
        let camera = Arc::new(live_timing::CameraTiming::default());
        let mut timing = live_timing::Queue::new(camera);
        timing.set_preview(Some(-100));
        let (tx, rx) = bounded(1);
        let received = Instant::now();
        let mut raw = live_frame_at(true, received, 32);
        raw.timestamp = Some(Duration::from_secs(1));
        let source = test_source();
        tx.send(SessionCommand::Frame {
            sequence: 1,
            source,
            frame: raw.clone(),
        })
        .unwrap();
        assert!(matches!(
            next_video_frame(&rx, &mut timing, received),
            Err(TryRecvError::Empty)
        ));
        assert_eq!(timing.report(source.stream).held_video_bytes, 32);
        let (SessionCommand::Frame { frame, .. }, permit) =
            next_video_frame(&rx, &mut timing, received + Duration::from_millis(100)).unwrap();
        assert_eq!(frame.timestamp, Some(Duration::from_millis(1100)));
        assert_eq!(raw.timestamp, Some(Duration::from_secs(1)));
        assert!(plurality::Arc::ptr_eq(&raw.data, &frame.data));
        let permit = permit.unwrap();
        assert!(permit.current(received + Duration::from_millis(100)));
        let chunks = [permit.clone(), permit];
        for chunk in &chunks {
            assert!(!chunk.current(received + Duration::from_millis(251)));
        }
        assert_eq!(timing.report(source.stream).expired_drops, 1);
        timing.set_preview(None);
        assert!(!chunks[0].current(received + Duration::from_millis(100)));
    }

    #[test]
    fn live_audio_stream_reconnect_resets_transient_queue_without_losing_offset() {
        let webrtc = WebRtc::new();
        let main = Source {
            camera_ip: test_source().camera_ip,
            stream: StreamKind::Main,
        };
        let sub = Source {
            stream: StreamKind::Sub,
            ..main
        };
        webrtc.configure_live_audio(
            main.camera_ip,
            keeppeek_media_core::recorded_audio::LiveAudioSettings {
                main_offset_ms: Some(-100),
                sub_offset_ms: Some(-100),
                ..Default::default()
            },
        );
        let publisher = webrtc.live();
        let timing = publisher.inner.camera_timing(main.camera_ip);
        let (mut main_queue, mut sub_queue) = (
            live_timing::Queue::new(timing.clone()),
            live_timing::Queue::new(timing),
        );
        let ((main_tx, main_rx), (sub_tx, sub_rx)) = (bounded(2), bounded(2));
        let send = |tx: &Sender<SessionCommand>, source, sequence, at| {
            tx.send(SessionCommand::Frame {
                sequence,
                source,
                frame: live_frame_at(true, at, 32),
            })
            .unwrap();
        };
        let before = Instant::now();
        let delay = Duration::from_millis(100);
        send(&main_tx, main, 1, before);
        send(&sub_tx, sub, 1, before);
        assert!(matches!(
            next_video_frame(&main_rx, &mut main_queue, before),
            Err(TryRecvError::Empty)
        ));
        assert!(matches!(
            next_video_frame(&sub_rx, &mut sub_queue, before),
            Err(TryRecvError::Empty)
        ));
        assert_eq!(main_queue.report(main.stream).held_video_bytes, 32);
        assert_eq!(sub_queue.report(sub.stream).held_video_bytes, 32);

        std::thread::sleep(Duration::from_millis(2));
        publisher.reset_stream_timing(main);
        assert_eq!(main_queue.report(main.stream).configured_offset_ms, -100);
        assert!(matches!(
            next_video_frame(&main_rx, &mut main_queue, before + delay),
            Err(TryRecvError::Empty)
        ));
        assert_eq!(main_queue.report(main.stream).held_video_bytes, 0);
        assert!(next_video_frame(&sub_rx, &mut sub_queue, before + delay).is_ok());

        let after = Instant::now() + Duration::from_millis(1);
        send(&main_tx, main, 2, after);
        assert!(matches!(
            next_video_frame(&main_rx, &mut main_queue, after),
            Err(TryRecvError::Empty)
        ));
        assert!(next_video_frame(&main_rx, &mut main_queue, after + delay).is_ok());
    }

    #[test]
    fn camera_audio_privacy_revokes_queued_frames_and_reliable_chunks() {
        for delay_ms in [0_u64, 80] {
            let publisher = Publisher::default();
            let registry = Arc::new(PrivacyRegistry::default());
            publisher.set_privacy_registry(registry.clone());
            let source = Source {
                camera_ip: "127.0.0.1".parse().unwrap(),
                stream: StreamKind::Main,
            };
            registry.set_alias(source.camera_ip.to_string(), "front".into());
            let rx = publisher.subscribe_session_audio(
                SessionId::from_u64(1),
                TrackId::parse("audio-front".into()).unwrap(),
                source,
                None,
            );
            let publish_at = |received_at| {
                publisher.publish_audio(
                    source,
                    WebRtcAudioFrame {
                        codec: audio::AudioCodec::Aac,
                        sample_rate_hz: 48_000,
                        channel_count: 1,
                        duration: Some(Duration::from_millis(20)),
                        timestamp: None,
                        received_at,
                        data: Bytes::from_static(b"synthetic audio"),
                    },
                );
            };
            publish_at(Instant::now());
            let first = rx.try_recv().unwrap();
            assert_eq!(
                first.deliver(|f| f.data.clone()),
                Some(Bytes::from_static(b"synthetic audio"))
            );
            let mut rtc = rtc_config().build(Instant::now());
            let channels = configure_session_channels(&mut rtc);
            let mut track = AudioTrackRuntime {
                clock: live_timing::AudioClock::default(),
                timing: live_timing::Queue::new(publisher.inner.camera_timing(source.camera_ip)),
                source,
                track_id: TrackId::parse("audio-front".into()).unwrap(),
                rx: rx.clone(),
                delivery: TrackDelivery::ReliableData(Box::new(DataMediaBinding {
                    stream_binding_id: "audio-front".into(),
                    codec: keeppeek_proto::CodecDescriptor {
                        name: "aac".into(),
                        ..Default::default()
                    },
                    format: Default::default(),
                    configuration_revision: 1,
                    next_frame_id: 1,
                    source_clock: None,
                    pending_configuration: None,
                })),
                aac_specific_config: None,
                aac_to_opus: None,
            };
            if delay_ms > 0 {
                track.timing.set_preview(Some(80));
            }
            let mut media = ApiMediaRuntime::default();
            let received = Instant::now();
            publish_at(received);
            let mut encoded =
                drive_audio_track_runtime(&mut rtc, &mut track, true, received, &mut media.permits)
                    .unwrap();
            if delay_ms > 0 {
                assert!(!encoded.wrote_media);
                assert_eq!(track.timing.report(source.stream).held_audio_bytes, 15);
                encoded = drive_audio_track_runtime(
                    &mut rtc,
                    &mut track,
                    true,
                    received + Duration::from_millis(delay_ms),
                    &mut media.permits,
                )
                .unwrap();
            }
            assert_eq!(track.timing.report(source.stream).held_audio_bytes, 0);
            assert!(encoded.wrote_media);
            for batch in encoded.data_messages {
                use keeppeek_proto::{audio_message, message};
                let Some(message::Message::Audio(audio)) = &batch.value[0].message.message else {
                    panic!("expected listener audio")
                };
                let Some(audio_message::Message::Frame(frame)) = &audio.message else {
                    panic!("expected an audio frame")
                };
                assert_eq!(frame.duration.as_ref().unwrap().nanos, 20_000_000);

                media
                    .enqueue_with_permit(batch.value, batch.permit.as_ref(), batch.timing.as_ref())
                    .unwrap();
            }
            assert!(media.outbound_bytes > 0);
            assert_eq!(media.outbound.len(), 1);
            publish_at(Instant::now()); // Remains in the track queue across the profile transition.
            let other = registry.media_permit("back".into()).unwrap();
            registry
                .replace_profile_overrides([("front".into(), true)].into())
                .unwrap();
            publish_at(Instant::now());
            assert_eq!(rx.len(), 1);
            assert_eq!(first.deliver(|_| true), None);
            assert_eq!(other.deliver(|| true), Some(true));
            registry
                .replace_profile_overrides(Default::default())
                .unwrap();
            assert_eq!(first.deliver(|_| true), None);
            let stale = drive_audio_track_runtime(
                &mut rtc,
                &mut track,
                true,
                Instant::now(),
                &mut media.permits,
            )
            .unwrap();
            assert!(!stale.wrote_media);
            assert!(stale.data_messages.is_empty());
            // An unopened SCTP channel cannot accept a write. Flush must discard the stale chunk
            // before checking the channel and release its full queue reservation.
            media
                .flush_outbound(&mut rtc, channels, Instant::now())
                .unwrap();
            assert!(media.outbound.is_empty());
            assert_eq!(media.outbound_bytes, 0);
            publish_at(Instant::now());
            assert_eq!(
                rx.try_recv().unwrap().deliver(|f| f.data.clone()),
                Some(Bytes::from_static(b"synthetic audio"))
            );
        }
    }

    #[test]
    fn disarming_talkback_discards_microphone_audio_before_the_camera_is_rearmed() {
        let publisher = Publisher::default();
        let first = SessionId::from_u64(1);
        let next = SessionId::from_u64(2);
        let frame = WebRtcAudioFrame {
            codec: audio::AudioCodec::PcmS16Le,
            sample_rate_hz: 8000,
            channel_count: 1,
            timestamp: None,
            duration: None,
            received_at: Instant::now(),
            data: Bytes::from_static(&[1, 2]),
        };
        assert!(publisher.arm_talkback(first, &["front".into(), "side".into()]));
        publisher.route_talkback_audio(first, frame.clone());
        let (old_route, _) = publisher.take_routed_talkback_audio("front", None).unwrap();
        publisher.route_talkback_audio(first, frame.clone());
        assert!(
            publisher
                .offer_talkback_packet("front", &old_route, || Ok(true))
                .unwrap()
        );

        publisher.disarm_talkback(first);
        assert!(
            !publisher
                .offer_talkback_packet("front", &old_route, || {
                    panic!("the retired source handed a queued microphone packet to the transport")
                })
                .unwrap()
        );
        assert!(!publisher.talkback_is_armed("side"));
        assert!(publisher.take_talkback_audio("side").is_none());
        assert!(publisher.arm_talkback(first, &["front".into()]));
        assert!(!publisher.talkback_route_is_current("front", &old_route));
        publisher.route_talkback_audio(first, frame.clone());
        assert!(
            publisher
                .take_routed_talkback_audio("front", Some(&old_route))
                .is_none()
        );
        let (new_route, _) = publisher.take_routed_talkback_audio("front", None).unwrap();
        assert!(publisher.talkback_route_is_current("front", &new_route));

        assert!(publisher.take_talkback_audio("front").is_none());
        publisher.route_talkback_audio(first, frame.clone());
        assert!(!publisher.arm_talkback(next, &["front".into(), "yard".into()]));
        assert!(!publisher.talkback_is_armed("yard"));
        assert!(publisher.talkback_route_is_current("front", &new_route));
        assert_eq!(
            publisher.take_talkback_audio("front").unwrap().data,
            frame.data
        );
        publisher.disarm_talkback(first);
        assert!(publisher.arm_talkback(next, &["front".into()]));
        publisher.route_talkback_audio(first, frame.clone());
        assert!(publisher.talkback_is_armed("front"));
        assert!(publisher.take_talkback_audio("front").is_none());
        publisher.route_talkback_audio(next, frame.clone());
        assert_eq!(
            publisher.take_talkback_audio("front").unwrap().data,
            frame.data
        );
    }

    #[test]
    fn published_camera_audio_is_fanned_out_to_each_media_subscriber() {
        let publisher = Publisher::default();
        let source = Source {
            camera_ip: "127.0.0.1".parse().unwrap(),
            stream: StreamKind::Main,
        };
        let first = publisher.subscribe_session_audio(
            SessionId::from_u64(1),
            TrackId::parse("audio-first".to_owned()).unwrap(),
            source,
            None,
        );
        let second = publisher.subscribe_session_audio(
            SessionId::from_u64(2),
            TrackId::parse("audio-second".to_owned()).unwrap(),
            source,
            None,
        );
        publisher.publish_audio(
            source,
            WebRtcAudioFrame {
                codec: audio::AudioCodec::G711Alaw,
                sample_rate_hz: 8_000,
                channel_count: 1,
                duration: None,
                timestamp: Some(Duration::from_millis(20)),
                received_at: Instant::now(),
                data: Bytes::from_static(&[0xd5]),
            },
        );
        assert_eq!(
            first.try_recv().unwrap().value.data,
            Bytes::from_static(&[0xd5])
        );
        assert_eq!(
            second.try_recv().unwrap().value.data,
            Bytes::from_static(&[0xd5])
        );
    }

    struct ConnectedVideoPeers {
        browser: Rtc,
        server: Rtc,
        browser_socket: UdpSocket,
        server_socket: UdpSocket,
        channels: SessionChannels,
        video_mid: Mid,
        now: Instant,
    }

    fn connected_video_and_data_peers() -> ConnectedVideoPeers {
        let now = Instant::now();
        let browser_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let browser_addr = browser_socket.local_addr().unwrap();
        let server_addr = server_socket.local_addr().unwrap();

        let mut browser = rtc_config().build(now);
        browser.add_local_candidate(Candidate::host(browser_addr, "udp").unwrap());
        let mut server = rtc_config().set_ice_lite(true).build(now);
        server.add_local_candidate(Candidate::host(server_addr, "udp").unwrap());
        let channels = configure_session_channels(&mut server);

        let mut changes = browser.sdp_api();
        let video_mid = changes.add_media(
            MediaKind::Video,
            str0m::media::Direction::RecvOnly,
            None,
            None,
            None,
        );
        for config in session_channel_configs() {
            changes.add_channel_with_config(config);
        }
        let (offer, pending) = changes.apply().unwrap();
        let answer = server.sdp_api().accept_offer(offer).unwrap();
        browser.sdp_api().accept_answer(pending, answer).unwrap();

        let mut server_connected = false;
        let mut browser_connected = false;
        let mut current = now;
        for _ in 0..256 {
            for _ in 0..64 {
                match browser.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(Event::Connected) => browser_connected = true,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => {
                        server
                            .handle_input(Input::Receive(
                                current,
                                Receive {
                                    proto: tx.proto,
                                    source: browser_addr,
                                    destination: server_addr,
                                    contents: (&tx.contents[..]).try_into().unwrap(),
                                },
                            ))
                            .unwrap();
                        browser.recycle(tx);
                    }
                }
            }
            for _ in 0..64 {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(Event::Connected) => server_connected = true,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => {
                        browser
                            .handle_input(Input::Receive(
                                current,
                                Receive {
                                    proto: tx.proto,
                                    source: server_addr,
                                    destination: browser_addr,
                                    contents: (&tx.contents[..]).try_into().unwrap(),
                                },
                            ))
                            .unwrap();
                        server.recycle(tx);
                    }
                }
            }
            if server_connected && browser_connected {
                return ConnectedVideoPeers {
                    browser,
                    server,
                    browser_socket,
                    server_socket,
                    channels,
                    video_mid,
                    now: current,
                };
            }
            current += Duration::from_millis(20);
            browser.handle_input(Input::Timeout(current)).unwrap();
            server.handle_input(Input::Timeout(current)).unwrap();
        }
        panic!("loopback video peers failed to connect");
    }

    fn test_api_session_control(webrtc: &WebRtc, session_id: SessionId) -> Arc<ApiSessionControl> {
        let (data_tx, _) = bounded(8);
        Arc::new(ApiSessionControl {
            session_id,
            inner: webrtc.live.inner.clone(),
            recording_demand: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        })
    }

    fn h264_sps_idr_frame(
        profile_level_id: u32,
        received_at: Instant,
        timestamp: Duration,
    ) -> MediaFrame {
        let [_, profile_idc, profile_iop, level_idc] = profile_level_id.to_be_bytes();
        let avcc = Bytes::from(vec![
            0,
            0,
            0,
            4,
            0x67,
            profile_idc,
            profile_iop,
            level_idc,
            0,
            0,
            0,
            2,
            0x65,
            0x88,
        ]);
        MediaFrame {
            codec: VideoCodec::H264,
            is_keyframe: true,
            received_at,
            timestamp: Some(timestamp),
            data: test_media_frame_data(MediaFrameData::new(avcc)),
        }
    }

    fn test_video_subscription_plan(
        subscription_id: &str,
        camera_ip: IpAddr,
        codec_name: &str,
    ) -> (keeppeek_proto::SubscribeMedia, MediaSubscriptionPlan) {
        let source_session_id = format!("camera:{subscription_id}");
        let request = keeppeek_proto::SubscribeMedia {
            live_audio_preview_offset_ms: None,
            subscription_id: subscription_id.to_owned(),
            source_session_id: source_session_id.clone(),
            kind: keeppeek_proto::MediaKind::Video as i32,
            requested_delivery_transport: keeppeek_proto::DeliveryTransport::Rtp as i32,
            video_quality: keeppeek_proto::VideoQuality::High as i32,
            variant_id: "main".to_owned(),
        };
        let plan = MediaSubscriptionPlan {
            media_kind: keeppeek_proto::MediaKind::Video,
            source_session_id,
            camera_ip,
            has_main_stream: true,
            has_sub_stream: false,
            recording_label: subscription_id.to_owned(),
            quality: StreamQuality::High,
            delivery_transport: keeppeek_proto::DeliveryTransport::Rtp,
            codec: keeppeek_proto::CodecDescriptor {
                name: codec_name.to_owned(),
                parameters: HashMap::new(),
            },
            format: keeppeek_proto::MediaDataFormat::default(),
            selected_variant_id: "main".to_owned(),
        };
        (request, plan)
    }

    fn exchange_loopback_packets_until_connected(
        browser: &mut Rtc,
        server: &mut Rtc,
        browser_addr: SocketAddr,
        server_addr: SocketAddr,
        mut now: Instant,
        grace: &mut DisconnectGrace,
    ) -> Instant {
        for _ in 0..40 {
            now += Duration::from_millis(100);
            browser.handle_input(Input::Timeout(now)).unwrap();
            server.handle_input(Input::Timeout(now)).unwrap();
            while let Output::Transmit(tx) = browser.poll_output().unwrap() {
                server
                    .handle_input(Input::Receive(
                        now,
                        Receive {
                            proto: tx.proto,
                            source: browser_addr,
                            destination: server_addr,
                            contents: (&tx.contents[..]).try_into().unwrap(),
                        },
                    ))
                    .unwrap();
                browser.recycle(tx);
            }
            loop {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(event) => {
                        grace.on_event(&event, now).unwrap();
                    }
                    Output::Transmit(tx) => {
                        browser
                            .handle_input(Input::Receive(
                                now,
                                Receive {
                                    proto: tx.proto,
                                    source: server_addr,
                                    destination: browser_addr,
                                    contents: (&tx.contents[..]).try_into().unwrap(),
                                },
                            ))
                            .unwrap();
                        server.recycle(tx);
                    }
                }
            }
            if grace.deadline().is_none() {
                return now;
            }
        }
        panic!("peer traffic should recover ICE from Disconnected");
    }

    #[test]
    fn transient_ice_disconnect_does_not_immediately_fail_session_drains() {
        let mut fixed = connected_video_and_data_peers();
        let browser_addr = fixed.browser_socket.local_addr().unwrap();
        let server_addr = fixed.server_socket.local_addr().unwrap();
        let webrtc = WebRtc::new();
        let (tx, _rx) = bounded(1);
        let subscription = SourceSubscription::fixed(
            webrtc.live.inner.clone(),
            SessionSender {
                id: SessionId(1),
                track_id: None,
                tx,
                queue_stats: Arc::new(SessionQueueStats::default()),
                queue_high_water: webrtc.live.inner.queue_high_water.clone(),
                latest_keyframe: Arc::new(Mutex::new(None)),
                control: None,
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
            },
            test_source(),
            None,
        );
        let permits = TransportPermits::default();
        let mut video_mid = Some(fixed.video_mid);
        let mut fixed_transport = TransportState {
            connected: true,
            ..TransportState::default()
        };
        let mut now = fixed.now;
        for _ in 0..80 {
            now += Duration::from_millis(250);
            fixed.server.handle_input(Input::Timeout(now)).unwrap();
            drain_outputs(
                &mut fixed.server,
                &fixed.server_socket,
                &mut video_mid,
                &mut fixed_transport,
                &subscription,
                &permits,
                now,
            )
            .expect("transient ICE Disconnected must survive drain_outputs within grace");
            if fixed_transport.disconnect_grace.deadline().is_some() {
                break;
            }
        }
        assert!(
            fixed_transport.disconnect_grace.deadline().is_some(),
            "drain_outputs should observe Disconnected without failing"
        );
        exchange_loopback_packets_until_connected(
            &mut fixed.browser,
            &mut fixed.server,
            browser_addr,
            server_addr,
            now,
            &mut fixed_transport.disconnect_grace,
        );
        assert_eq!(fixed_transport.disconnect_grace.deadline(), None);
        drop(subscription);
        webrtc.shutdown();

        let mut api = connected_video_and_data_peers();
        let api_browser_addr = api.browser_socket.local_addr().unwrap();
        let api_server_addr = api.server_socket.local_addr().unwrap();
        let api_webrtc = WebRtc::new();
        let control = test_api_session_control(&api_webrtc, SessionId(2));
        let mut media = ApiMediaRuntime::default();
        let (dispatch_tx, dispatch_rx) = bounded(4);
        let mut control_runtime = ApiControlRuntime {
            selection: background::Selection::default(),
            dispatch_tx,
            dispatch_rx,
            control_output_ready: false,
            outbound: VecDeque::new(),
            outbound_bytes: 0,
            outbound_messages: 0,
            after_send: Vec::new(),
        };
        let mut api_transport = TransportState {
            connected: true,
            ..TransportState::default()
        };
        let mut api_now = api.now;
        for _ in 0..80 {
            api_now += Duration::from_millis(250);
            api.server.handle_input(Input::Timeout(api_now)).unwrap();
            drain_api_outputs(
                &mut api.server,
                ApiDrainTarget {
                    socket: &api.server_socket,
                    channels: api.channels,
                    control: &control,
                },
                &mut media,
                &mut api_transport,
                &mut control_runtime,
                api_now,
            )
            .expect("transient ICE Disconnected must survive drain_api_outputs within grace");
            if api_transport.disconnect_grace.deadline().is_some() {
                break;
            }
        }
        assert!(
            api_transport.disconnect_grace.deadline().is_some(),
            "drain_api_outputs should observe Disconnected without failing"
        );
        exchange_loopback_packets_until_connected(
            &mut api.browser,
            &mut api.server,
            api_browser_addr,
            api_server_addr,
            api_now,
            &mut api_transport.disconnect_grace,
        );
        assert_eq!(api_transport.disconnect_grace.deadline(), None);
        api_webrtc.shutdown();
    }

    fn drive_browser_loopback_step(
        browser: &mut Rtc,
        socket: &UdpSocket,
        browser_addr: SocketAddr,
        buf: &mut [u8],
    ) -> (usize, bool) {
        browser
            .handle_input(Input::Timeout(Instant::now()))
            .unwrap();
        let mut opened = 0;
        let mut delivered = false;
        loop {
            match browser.poll_output().unwrap() {
                Output::Timeout(_) => break,
                Output::Event(Event::ChannelOpen(_, _)) => opened += 1,
                Output::Event(Event::ChannelData(_)) => delivered = true,
                Output::Event(_) => {}
                Output::Transmit(tx) => {
                    if tx.destination.ip().is_loopback() {
                        let _ = socket.send_to(&tx.contents, tx.destination);
                    }
                    browser.recycle(tx);
                }
            }
        }
        while let Ok((len, src)) = socket.recv_from(buf) {
            browser
                .handle_input(Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source: src,
                        destination: browser_addr,
                        contents: (&buf[..len]).try_into().unwrap(),
                    },
                ))
                .unwrap();
        }
        (opened, delivered)
    }

    #[test]
    fn privacy_retired_api_session_stays_active_until_handler_retires_it() {
        struct PrivacyActiveCheckHandler {
            webrtc: std::sync::Weak<Inner>,
            result_tx: Sender<bool>,
        }

        impl ControlRequestHandler for PrivacyActiveCheckHandler {
            fn handle(&self, request: keeppeek_proto::Request) -> ControlDispatch {
                failed_control_dispatch(
                    request.request_id,
                    ErrorCode::UnsupportedRequest,
                    "unused in privacy test",
                )
            }

            fn session_privacy_retired(&self, session_id: SessionId) {
                let active = self
                    .webrtc
                    .upgrade()
                    .is_some_and(|inner| inner.sessions.active_api_ids().contains(&session_id));
                let _ = self.result_tx.send(active);
            }
        }

        let registry = Arc::new(PrivacyRegistry::new(Default::default()).unwrap());
        let webrtc = WebRtc::new();
        webrtc.set_privacy_registry(registry.clone());
        let (result_tx, result_rx) = bounded(1);
        let handler: Arc<dyn ControlRequestHandler> = Arc::new(PrivacyActiveCheckHandler {
            webrtc: Arc::downgrade(&webrtc.live.inner),
            result_tx,
        });
        webrtc.set_control_handler(Arc::downgrade(&handler));

        let browser_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        browser_socket
            .set_read_timeout(Some(Duration::from_millis(10)))
            .unwrap();
        let browser_addr = browser_socket.local_addr().unwrap();
        let mut browser = rtc_config().build(Instant::now());
        browser.add_local_candidate(Candidate::host(browser_addr, "udp").unwrap());
        let mut changes = browser.sdp_api();
        for config in session_channel_configs() {
            changes.add_channel_with_config(config);
        }
        let (offer, pending) = changes.apply().unwrap();
        let session = webrtc.accept_api_offer(offer).unwrap();
        browser
            .sdp_api()
            .accept_answer(pending, session.answer)
            .unwrap();

        let mut buf = [0_u8; 2048];
        let mut opened_channels = 0_usize;
        for _ in 0..300 {
            let (opened, _) =
                drive_browser_loopback_step(&mut browser, &browser_socket, browser_addr, &mut buf);
            opened_channels += opened;
            if opened_channels >= 3 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(opened_channels >= 3, "browser data channels should open");

        let permit = registry.media_permit("front".into());
        assert!(permit.is_some());
        webrtc
            .enqueue_api_data(
                session.id,
                OutboundDataMessage {
                    permit,
                    target: DataChannelTarget::Reliable,
                    group: "front".into(),
                    message: test_event_data_message(),
                },
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();

        let mut delivered = false;
        for _ in 0..200 {
            let (_, got_data) =
                drive_browser_loopback_step(&mut browser, &browser_socket, browser_addr, &mut buf);
            if got_data {
                delivered = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            delivered,
            "permitted data should flush before privacy activation"
        );

        registry
            .replace_profile_overrides([("front".into(), true)].into())
            .unwrap();
        let _ = webrtc
            .try_enqueue_api_notification(session.id, keeppeek_proto::Notification::default());
        for _ in 0..200 {
            if let Ok(active_during_callback) = result_rx.try_recv() {
                assert!(
                    active_during_callback,
                    "session_id must stay active until session_privacy_retired runs"
                );
                for _ in 0..50 {
                    if !webrtc.active_api_session_ids().contains(&session.id) {
                        webrtc.shutdown();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                panic!("retired session remained in active_api_session_ids");
            }
            let _ =
                drive_browser_loopback_step(&mut browser, &browser_socket, browser_addr, &mut buf);
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("PrivacyTransportRetired handler notification did not fire");
    }

    #[test]
    fn h264_high_profile_0x640033_negotiates_with_0x64001f() {
        assert_eq!(h264_profile(0x640033), Some(H264Profile::High));
        assert_eq!(h264_profile(0x64001f), Some(H264Profile::High));
        assert!(h264_profiles_match(0x640033, 0x64001f));

        let mut peers = connected_video_and_data_peers();
        let pt = negotiated_video_payload_type(
            &mut peers.server,
            Some(peers.video_mid),
            VideoCodec::H264,
            Some(0x640033),
        )
        .expect("High profile 0x640033 must negotiate with 0x64001f");
        let spec = peers
            .server
            .writer(peers.video_mid)
            .unwrap()
            .payload_params()
            .find(|params| params.pt() == pt)
            .unwrap()
            .spec();
        assert_eq!(spec.format.profile_level_id, Some(0x64001f));
        assert_eq!(spec.format.packetization_mode, Some(1));

        let frame = h264_sps_idr_frame(0x640033, peers.now, Duration::ZERO);
        let mut clock = MediaClock::default();
        let mut permits = TransportPermits::default();
        assert!(
            write_frame(
                &mut peers.server,
                Some(peers.video_mid),
                &frame,
                &mut clock,
                None,
                &mut permits,
            )
            .unwrap()
        );
    }

    #[test]
    fn h264_high_profile_0x640028_negotiates_with_chromium_f4001f_when_64001f_is_absent() {
        let mut browser_offer = rtc_config().enable_h265(false).enable_h264(false);
        browser_offer
            .codec_config()
            .add_h264(127.into(), Some(121.into()), true, 0x42001f);
        browser_offer
            .codec_config()
            .add_h264(123.into(), Some(119.into()), true, 0x4d001f);
        browser_offer
            .codec_config()
            .add_h264(116.into(), Some(117.into()), true, 0xf4001f);

        let now = Instant::now();
        let mut browser = browser_offer.build(now);
        let mut server = rtc_config().build(now);
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5000);
        let server_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 5001);
        browser.add_local_candidate(Candidate::host(addr, "udp").unwrap());
        server.add_local_candidate(Candidate::host(server_addr, "udp").unwrap());
        let mut changes = browser.sdp_api();
        let video_mid = changes.add_media(
            MediaKind::Video,
            str0m::media::Direction::RecvOnly,
            None,
            None,
            None,
        );
        let (offer, pending) = changes.apply().unwrap();
        let answer = server.sdp_api().accept_offer(offer).unwrap();
        browser.sdp_api().accept_answer(pending, answer).unwrap();

        let pt = negotiated_video_payload_type(
            &mut server,
            Some(video_mid),
            VideoCodec::H264,
            Some(0x640028),
        )
        .expect("High profile 0x640028 must negotiate via 0xf4001f when 0x64001f is absent");
        let spec = server
            .writer(video_mid)
            .unwrap()
            .payload_params()
            .find(|params| params.pt() == pt)
            .unwrap()
            .spec();
        assert_eq!(spec.format.profile_level_id, Some(0xf4001f));
        assert_eq!(spec.format.packetization_mode, Some(1));

        // Reject 10-bit High10 (0x6e001f) rather than sending it over 8-bit 0xf4001f.
        assert_eq!(
            negotiated_video_payload_type(
                &mut server,
                Some(video_mid),
                VideoCodec::H264,
                Some(0x6e001f),
            ),
            None
        );
    }

    #[test]
    fn reused_mid_video_subscription_preserves_monotonic_media_clock_across_codec_switches() {
        let mut peers = connected_video_and_data_peers();
        let webrtc = WebRtc::new();
        let control = test_api_session_control(&webrtc, SessionId(42));
        let mut media = ApiMediaRuntime {
            available_video_mids: vec![peers.video_mid],
            ..Default::default()
        };

        let (req1, plan1) =
            test_video_subscription_plan("sub-h264-1", Ipv4Addr::new(192, 0, 2, 31).into(), "h264");
        media.subscribe(&control, &req1, plan1).unwrap();
        let h264_f1 = h264_sps_idr_frame(0x640033, peers.now, Duration::from_secs(1));
        let h264_f2 = h264_sps_idr_frame(
            0x640033,
            peers.now + Duration::from_millis(40),
            Duration::from_millis(1_040),
        );
        assert!(
            write_frame(
                &mut peers.server,
                Some(peers.video_mid),
                &h264_f1,
                &mut media.tracks[0].runtime.media_clock,
                None,
                &mut media.permits,
            )
            .unwrap()
        );
        assert!(
            write_frame(
                &mut peers.server,
                Some(peers.video_mid),
                &h264_f2,
                &mut media.tracks[0].runtime.media_clock,
                None,
                &mut media.permits,
            )
            .unwrap()
        );
        let t1 = media.tracks[0].runtime.media_clock.last_media_time.unwrap();

        media.unsubscribe(&control, &[req1.subscription_id]);
        assert_eq!(media.available_video_mids, vec![peers.video_mid]);

        let (req2, plan2) =
            test_video_subscription_plan("sub-h265-2", Ipv4Addr::new(192, 0, 2, 28).into(), "h265");
        media.subscribe(&control, &req2, plan2).unwrap();
        let h265_f = MediaFrame {
            codec: VideoCodec::H265,
            is_keyframe: true,
            received_at: peers.now,
            timestamp: Some(Duration::ZERO),
            data: test_media_frame_data(MediaFrameData::new(fixture_video_keyframe(
                "cc-4k-640x360-h265.mp4",
                mp4::MediaType::H265,
            ))),
        };
        assert!(
            write_frame(
                &mut peers.server,
                Some(peers.video_mid),
                &h265_f,
                &mut media.tracks[0].runtime.media_clock,
                None,
                &mut media.permits,
            )
            .unwrap()
        );
        let t2 = media.tracks[0].runtime.media_clock.last_media_time.unwrap();
        assert!(
            t2 > t1,
            "reused mid must preserve monotonic H265 MediaClock: t1={t1:?}, t2={t2:?}"
        );

        media.unsubscribe(&control, &[req2.subscription_id]);
        let (req_idle, plan_idle) =
            test_video_subscription_plan("sub-idle-3", Ipv4Addr::new(192, 0, 2, 37).into(), "h264");
        media.subscribe(&control, &req_idle, plan_idle).unwrap();
        media.unsubscribe(&control, &[req_idle.subscription_id]);

        let (req4, plan4) =
            test_video_subscription_plan("sub-h264-4", Ipv4Addr::new(192, 0, 2, 39).into(), "h264");
        media.subscribe(&control, &req4, plan4).unwrap();
        let h264_back = h264_sps_idr_frame(0x640033, peers.now, Duration::ZERO);
        assert!(
            write_frame(
                &mut peers.server,
                Some(peers.video_mid),
                &h264_back,
                &mut media.tracks[0].runtime.media_clock,
                None,
                &mut media.permits,
            )
            .unwrap()
        );
        let t4 = media.tracks[0].runtime.media_clock.last_media_time.unwrap();
        assert!(
            t4 > t2,
            "reused mid across idle switch back to H264 must remain monotonic: t2={t2:?}, t4={t4:?}"
        );
        webrtc.shutdown();
    }

    #[test]
    fn server_shutdown_close_notify_closes_browser_peer_immediately() {
        let mut peers = connected_video_and_data_peers();
        peers
            .browser_socket
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let browser_addr = peers.browser_socket.local_addr().unwrap();

        send_rtc_close_notify(
            &mut peers.server,
            &peers.server_socket,
            &TransportPermits::default(),
        );

        let mut buf = [0_u8; UDP_PACKET_CAPACITY];
        let mut received = 0_usize;
        let mut saw_closed = false;
        while let Ok((len, source)) = peers.browser_socket.recv_from(&mut buf) {
            received += 1;
            peers
                .browser
                .handle_input(Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: str0m::net::Protocol::Udp,
                        source,
                        destination: browser_addr,
                        contents: (&buf[..len]).try_into().unwrap(),
                    },
                ))
                .unwrap();
            for _ in 0..32 {
                match peers.browser.poll_output().unwrap() {
                    Output::Event(Event::Closed) => saw_closed = true,
                    Output::Timeout(_) => break,
                    Output::Transmit(_) | Output::Event(_) => {}
                }
            }
            if saw_closed || received >= 32 {
                break;
            }
        }
        assert!(received > 0, "close_notify must transmit UDP packet(s)");
        assert!(
            saw_closed,
            "browser peer must observe Event::Closed immediately"
        );
    }

    fn capture_stream_zero_errors(run: impl FnOnce()) -> Vec<String> {
        use tracing::{Event as TracingEvent, Metadata, Subscriber, span};

        #[derive(Default)]
        struct ErrorCapture(Arc<Mutex<Vec<String>>>);

        struct MessageVisitor(String);
        impl tracing::field::Visit for MessageVisitor {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }

        impl Subscriber for ErrorCapture {
            fn enabled(&self, metadata: &Metadata<'_>) -> bool {
                *metadata.level() == tracing::Level::ERROR
            }
            fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
                span::Id::from_u64(1)
            }
            fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}
            fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}
            fn event(&self, event: &TracingEvent<'_>) {
                let mut visitor = MessageVisitor(String::new());
                event.record(&mut visitor);
                if visitor.0.contains("stream 0") && visitor.0.contains("not found") {
                    self.0.lock().unwrap().push(visitor.0);
                }
            }
            fn enter(&self, _span: &span::Id) {}
            fn exit(&self, _span: &span::Id) {}
        }

        let errors = Arc::new(Mutex::new(Vec::new()));
        let dispatch = tracing::Dispatch::new(ErrorCapture(Arc::clone(&errors)));
        tracing::dispatcher::with_default(&dispatch, run);
        errors.lock().unwrap().clone()
    }

    #[test]
    fn sctp_session_close_and_control_channel_reset_emit_no_stream_zero_errors() {
        let recorded = capture_stream_zero_errors(|| {
            let mut peers = connected_video_and_data_peers();
            let webrtc = WebRtc::new();
            let control = test_api_session_control(&webrtc, SessionId(9));
            let mut media = ApiMediaRuntime::default();
            let (dispatch_tx, dispatch_rx) = bounded(4);
            let mut control_runtime = ApiControlRuntime {
                selection: background::Selection::default(),
                dispatch_tx,
                dispatch_rx,
                control_output_ready: true,
                outbound: VecDeque::new(),
                outbound_bytes: 0,
                outbound_messages: 0,
                after_send: Vec::new(),
            };
            let mut transport = TransportState {
                connected: true,
                ..TransportState::default()
            };
            assert!(peers.server.channel(peers.channels.control).is_some());

            control_runtime
                .outbound
                .push_back(QueuedControlOutput::Payload(
                    keeppeek_media_core::buffer_pool::adopt(vec![1, 2, 3, 4]),
                ));
            media
                .enqueue_control_notification(keeppeek_proto::Notification { event: None })
                .unwrap();
            peers
                .browser
                .direct_api()
                .close_data_channel(peers.channels.control);
            let browser_addr = peers.browser_socket.local_addr().unwrap();
            let server_addr = peers.server_socket.local_addr().unwrap();
            for _ in 0..16 {
                match peers.browser.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => {
                        peers
                            .server
                            .handle_input(Input::Receive(
                                Instant::now(),
                                Receive {
                                    proto: tx.proto,
                                    source: browser_addr,
                                    destination: server_addr,
                                    contents: (&tx.contents[..]).try_into().unwrap(),
                                },
                            ))
                            .unwrap();
                        peers.browser.recycle(tx);
                    }
                }
            }
            let result = drain_api_outputs(
                &mut peers.server,
                ApiDrainTarget {
                    socket: &peers.server_socket,
                    channels: peers.channels,
                    control: &control,
                },
                &mut media,
                &mut transport,
                &mut control_runtime,
                Instant::now(),
            );
            assert!(result.is_err());

            let mut peers2 = connected_video_and_data_peers();
            if let Some(mut channel) = peers2.server.channel(peers2.channels.control) {
                let _ = channel.write(true, b"closing");
            }
            send_rtc_close_notify(
                &mut peers2.server,
                &peers2.server_socket,
                &TransportPermits::default(),
            );
        });
        assert!(
            recorded.is_empty(),
            "unexpected SCTP stream 0 errors during teardown: {recorded:?}"
        );
    }

    #[test]
    fn reset_stream_and_camera_timing_invalidate_cached_keyframes_and_bump_sequence() {
        let webrtc = WebRtc::new();
        let publisher = webrtc.live();
        let camera_ip: IpAddr = "192.0.2.10".parse().unwrap();
        let other_ip: IpAddr = "192.0.2.11".parse().unwrap();
        let main = Source {
            camera_ip,
            stream: StreamKind::Main,
        };
        let sub = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };
        let other = Source {
            camera_ip: other_ip,
            stream: StreamKind::Main,
        };

        publisher.publish(
            main,
            VideoCodec::H264,
            true,
            Instant::now(),
            None,
            Bytes::from_static(b"idr-main-init"),
        );
        let now = Instant::now();
        publisher.publish(
            main,
            VideoCodec::H264,
            true,
            now,
            None,
            Bytes::from_static(b"idr-main"),
        );
        publisher.publish(
            sub,
            VideoCodec::H264,
            true,
            now,
            None,
            Bytes::from_static(b"idr-sub"),
        );
        publisher.publish(
            other,
            VideoCodec::H264,
            true,
            now,
            None,
            Bytes::from_static(b"idr-other"),
        );

        let initial_main_seq = {
            let sources = publisher.inner.sources.lock().unwrap();
            assert!(sources.get(&main).unwrap().keyframe.is_some());
            assert!(sources.get(&sub).unwrap().keyframe.is_some());
            sources.get(&main).unwrap().next_sequence
        };

        publisher.reset_stream_timing(main);
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let main_state = sources.get(&main).unwrap();
            assert!(main_state.keyframe.is_none());
            assert_eq!(main_state.next_sequence, initial_main_seq.wrapping_add(1));
            assert!(sources.get(&sub).unwrap().keyframe.is_some());
            assert!(sources.get(&other).unwrap().keyframe.is_some());
        }

        let initial_sub_seq = {
            let sources = publisher.inner.sources.lock().unwrap();
            sources.get(&sub).unwrap().next_sequence
        };
        publisher.reset_camera_timing(camera_ip);
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let sub_state = sources.get(&sub).unwrap();
            assert!(sub_state.keyframe.is_none());
            assert_eq!(sub_state.next_sequence, initial_sub_seq.wrapping_add(1));
            assert!(sources.get(&other).unwrap().keyframe.is_some());
        }
    }

    #[test]
    fn keyframe_request_event_regates_matching_video_track() {
        let inner = Arc::new(Inner::default());
        let poller = Arc::new(Poller::new().unwrap());
        let shutdown = Arc::new(AtomicBool::new(false));
        let camera_ip: IpAddr = "192.0.2.12".parse().unwrap();
        let session = ApiSessionControl {
            session_id: SessionId(1),
            inner,
            recording_demand: None,
            poller,
            shutdown,
            completion: SessionCompletion::default(),
            control_handler: Arc::new(RwLock::new(None)),
            data_tx: bounded(1).0,
            pending_event_bytes: Arc::new(AtomicUsize::new(0)),
            pending_event_count: Arc::new(AtomicUsize::new(0)),
            camera_updates: Default::default(),
            media_camera_ips: Mutex::new(HashSet::new()),
            background_operation_in_flight: Arc::new(AtomicBool::new(false)),
            share_inspection_in_flight: Arc::new(AtomicBool::new(false)),
            telemetry: ApiSessionTelemetry::default(),
        };
        let video_mid = Mid::from("video_0");
        let mut media = ApiMediaRuntime {
            available_video_mids: vec![video_mid],
            ..Default::default()
        };
        let request = keeppeek_proto::SubscribeMedia {
            live_audio_preview_offset_ms: None,
            subscription_id: "front-door".to_owned(),
            source_session_id: "camera:front-door".to_owned(),
            kind: keeppeek_proto::MediaKind::Video as i32,
            requested_delivery_transport: keeppeek_proto::DeliveryTransport::Rtp as i32,
            video_quality: keeppeek_proto::VideoQuality::Auto as i32,
            variant_id: String::new(),
        };
        media
            .subscribe(
                &session,
                &request,
                MediaSubscriptionPlan {
                    media_kind: keeppeek_proto::MediaKind::Video,
                    source_session_id: request.source_session_id.clone(),
                    camera_ip,
                    has_main_stream: true,
                    has_sub_stream: true,
                    recording_label: "front-door".to_owned(),
                    quality: StreamQuality::Auto,
                    delivery_transport: keeppeek_proto::DeliveryTransport::Rtp,
                    codec: keeppeek_proto::CodecDescriptor {
                        name: "h264".to_owned(),
                        parameters: HashMap::new(),
                    },
                    format: keeppeek_proto::MediaDataFormat::default(),
                    selected_variant_id: "sub".to_owned(),
                },
            )
            .unwrap();
        media.tracks[0]
            .runtime
            .keyframe_gate
            .mark_written(FrameOrigin::Live);
        assert!(media.tracks[0].runtime.keyframe_gate.has_live_gop());

        media.handle_keyframe_request(KeyframeRequest {
            mid: Mid::from("unrelated"),
            rid: None,
            kind: str0m::media::KeyframeRequestKind::Pli,
        });
        assert!(media.tracks[0].runtime.keyframe_gate.has_live_gop());

        media.handle_keyframe_request(KeyframeRequest {
            mid: video_mid,
            rid: None,
            kind: str0m::media::KeyframeRequestKind::Pli,
        });
        assert!(!media.tracks[0].runtime.keyframe_gate.has_live_gop());
    }

    #[test]
    #[ignore = "micro-benchmark for Lead 2C zero-subscriber publish hot path"]
    fn publish_zero_subscriber_benchmark() {
        const ITERATIONS: usize = 50_000;
        let publisher = Publisher::default();
        let registry = Arc::new(PrivacyRegistry::default());
        let camera_ip: IpAddr = "192.0.2.42".parse().unwrap();
        registry.set_alias(camera_ip.to_string(), "front-door".into());
        publisher.set_privacy_registry(registry);
        let source = Source {
            camera_ip,
            stream: StreamKind::Main,
        };
        let payload = Bytes::from_static(&[0, 0, 0, 4, 0x41, 0x9a, 0x01, 0x02]);
        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            Instant::now(),
            None,
            payload.clone(),
        );
        let started = Instant::now();
        for _ in 0..ITERATIONS {
            publisher.publish(
                source,
                VideoCodec::H264,
                false,
                Instant::now(),
                None,
                payload.clone(),
            );
        }
        let video_elapsed = started.elapsed();

        let audio = WebRtcAudioFrame {
            codec: audio::AudioCodec::G711Alaw,
            sample_rate_hz: 8_000,
            channel_count: 1,
            duration: Some(Duration::from_millis(20)),
            timestamp: Some(Duration::from_millis(20)),
            received_at: Instant::now(),
            data: Bytes::from_static(&[0xd5; 160]),
        };
        publisher.publish_audio(source, audio.clone());
        let started = Instant::now();
        for _ in 0..ITERATIONS {
            publisher.publish_audio(source, audio.clone());
        }
        let audio_elapsed = started.elapsed();
        eprintln!(
            "publish_zero_subscriber_benchmark iterations={ITERATIONS} video_ms={:.3} video_ns_per_frame={:.1} audio_ms={:.3} audio_ns_per_frame={:.1}",
            video_elapsed.as_secs_f64() * 1_000.0,
            video_elapsed.as_secs_f64() * 1e9 / ITERATIONS as f64,
            audio_elapsed.as_secs_f64() * 1_000.0,
            audio_elapsed.as_secs_f64() * 1e9 / ITERATIONS as f64,
        );
    }

    #[test]
    fn publish_short_circuits_idle_non_keyframes_while_enforcing_privacy_gates() {
        let publisher = Publisher::default();
        let registry = Arc::new(PrivacyRegistry::default());
        let camera_ip: IpAddr = "192.0.2.55".parse().unwrap();
        registry.set_alias(camera_ip.to_string(), "garage".into());
        publisher.set_privacy_registry(registry.clone());
        let sub_source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };

        publisher.publish(
            sub_source,
            VideoCodec::H264,
            false,
            Instant::now(),
            None,
            Bytes::from_static(&[0, 0, 0, 2, 0x41, 0x01]),
        );
        assert_eq!(publisher.inner.published_frames.load(Ordering::Relaxed), 1);
        assert!(
            publisher
                .inner
                .sources
                .lock()
                .unwrap()
                .get(&sub_source)
                .unwrap()
                .keyframe
                .is_none()
        );
        assert!(
            !publisher
                .inner
                .camera_preview_keyframes
                .lock()
                .unwrap()
                .contains_key(&camera_ip)
        );

        publisher.publish(
            sub_source,
            VideoCodec::H264,
            true,
            Instant::now(),
            None,
            Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]),
        );
        let preview = publisher
            .inner
            .camera_preview_keyframes
            .lock()
            .unwrap()
            .get(&camera_ip)
            .cloned()
            .unwrap();
        assert!(preview.frame.data.permit.is_some());

        registry
            .replace_profile_overrides([("garage".into(), true)].into())
            .unwrap();
        publisher.publish(
            sub_source,
            VideoCodec::H264,
            false,
            Instant::now(),
            None,
            Bytes::from_static(&[0, 0, 0, 2, 0x41, 0x02]),
        );
        assert_eq!(publisher.inner.published_frames.load(Ordering::Relaxed), 2);
        assert!(
            publisher
                .inner
                .sources
                .lock()
                .unwrap()
                .get(&sub_source)
                .unwrap()
                .keyframe
                .is_none(),
            "privacy transition must invalidate cached keyframe even when idle"
        );
        assert!(
            !publisher
                .inner
                .camera_preview_keyframes
                .lock()
                .unwrap()
                .contains_key(&camera_ip)
        );
    }

    #[test]
    fn publish_audio_skips_inactive_subscriber_permit_but_respects_active_privacy() {
        let publisher = Publisher::default();
        let registry = Arc::new(PrivacyRegistry::default());
        let camera_ip: IpAddr = "192.0.2.56".parse().unwrap();
        registry.set_alias(camera_ip.to_string(), "porch".into());
        publisher.set_privacy_registry(registry.clone());
        let source = Source {
            camera_ip,
            stream: StreamKind::Main,
        };
        let frame = WebRtcAudioFrame {
            codec: audio::AudioCodec::G711Alaw,
            sample_rate_hz: 8_000,
            channel_count: 1,
            duration: Some(Duration::from_millis(20)),
            timestamp: Some(Duration::from_millis(20)),
            received_at: Instant::now(),
            data: Bytes::from_static(&[0xd5; 160]),
        };

        registry
            .replace_profile_overrides([("porch".into(), true)].into())
            .unwrap();
        publisher.publish_audio(source, frame.clone());
        assert!(
            !publisher
                .inner
                .audio_capabilities
                .lock()
                .unwrap()
                .contains_key(&source),
            "active privacy must block audio capability updates"
        );

        registry
            .replace_profile_overrides(Default::default())
            .unwrap();
        publisher.publish_audio(source, frame.clone());
        assert!(
            publisher
                .inner
                .audio_capabilities
                .lock()
                .unwrap()
                .contains_key(&source)
        );

        let rx = publisher.subscribe_session_audio(
            SessionId::from_u64(99),
            TrackId::parse("audio-porch".into()).unwrap(),
            source,
            None,
        );
        publisher.publish_audio(source, frame);
        let received = rx.try_recv().unwrap();
        assert!(received.permit.is_some());
    }

    #[test]
    fn raw_video_subscription_delivers_cached_keyframe_and_fans_out_single_ingest() {
        let publisher = Publisher::default();
        let source = Source {
            camera_ip: "192.0.2.60".parse().unwrap(),
            stream: StreamKind::Main,
        };
        let keyframe_avcc = Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]);
        let delta_avcc = Bytes::from_static(&[0, 0, 0, 2, 0x41, 0x9a]);
        let t0 = Instant::now();

        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            t0,
            Some(Duration::from_millis(33)),
            keyframe_avcc.clone(),
        );

        let mut first = publisher.subscribe_video(source).unwrap();
        let second = publisher.subscribe_video(source).unwrap();
        let cached = first
            .take_initial_keyframe()
            .expect("cached keyframe must be delivered on subscribe");
        assert!(cached.is_keyframe);
        assert_eq!(cached.codec, VideoCodec::H264);
        assert_eq!(cached.timestamp, Some(Duration::from_millis(33)));
        assert_eq!(cached.received_at, t0);
        assert_eq!(cached.avcc, keyframe_avcc);
        assert_eq!(cached.annexb(), &[0, 0, 0, 1, 0x65, 0x88]);
        assert!(cached.h264_profile_level_id().is_none());
        assert_eq!(cached.epoch, 0);
        assert_eq!(first.source(), source);
        assert!(first.take_initial_keyframe().is_none());
        assert!(second.initial_keyframe.is_some());

        publisher.publish(
            source,
            VideoCodec::H264,
            false,
            t0 + Duration::from_millis(33),
            Some(Duration::from_millis(66)),
            delta_avcc.clone(),
        );
        let first_delta = first.rx.try_recv().unwrap();
        let second_delta = second.rx.try_recv().unwrap();
        assert!(!first_delta.is_keyframe);
        assert_eq!(first_delta.avcc, delta_avcc);
        assert_eq!(second_delta.avcc, delta_avcc);
        assert_eq!(first_delta.epoch, 0);
    }

    #[test]
    fn raw_video_slow_consumer_does_not_block_ingest_or_other_subscribers() {
        let publisher = Publisher::default();
        let source = Source {
            camera_ip: "192.0.2.61".parse().unwrap(),
            stream: StreamKind::Main,
        };
        let slow = publisher.subscribe_video(source).unwrap();
        let fast = publisher.subscribe_video(source).unwrap();
        let now = Instant::now();

        for index in 0..(RAW_VIDEO_SUBSCRIPTION_CAPACITY + 16) {
            let payload = Bytes::from(vec![0, 0, 0, 2, 0x41, (index & 0xff) as u8]);
            publisher.publish(source, VideoCodec::H264, false, now, None, payload);
            assert!(
                fast.rx.try_recv().is_ok(),
                "fast consumer must receive every frame despite slow sibling"
            );
        }
        assert_eq!(slow.rx.len(), RAW_VIDEO_SUBSCRIPTION_CAPACITY);
    }

    #[test]
    fn raw_subscriptions_fail_closed_on_privacy_and_invalidate_epoch_on_reset() {
        let publisher = Publisher::default();
        let registry = Arc::new(PrivacyRegistry::default());
        let camera_ip: IpAddr = "192.0.2.62".parse().unwrap();
        registry.set_alias(camera_ip.to_string(), "yard".into());
        publisher.set_privacy_registry(registry.clone());
        let source = Source {
            camera_ip,
            stream: StreamKind::Main,
        };

        let video_sub = publisher.subscribe_video(source).unwrap();
        let audio_sub = publisher.subscribe_audio(source).unwrap();
        assert_eq!(video_sub.source(), source);
        assert_eq!(audio_sub.source(), source);
        assert_eq!(video_sub.epoch(), 0);
        assert_eq!(audio_sub.epoch(), 0);
        assert!(video_sub.is_current());
        assert!(audio_sub.is_current());

        registry
            .replace_profile_overrides([("yard".into(), true)].into())
            .unwrap();
        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            Instant::now(),
            None,
            Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x88]),
        );

        assert!(!video_sub.is_current());
        assert!(!audio_sub.is_current());
        assert!(matches!(
            video_sub.rx.try_recv(),
            Err(TryRecvError::Disconnected)
        ));
        assert!(matches!(
            audio_sub.rx.try_recv(),
            Err(TryRecvError::Disconnected)
        ));
        assert!(publisher.subscribe_video(source).is_none());
        assert!(publisher.subscribe_audio(source).is_none());

        registry
            .replace_profile_overrides(Default::default())
            .unwrap();
        let reopened_video = publisher.subscribe_video(source).unwrap();
        let reopened_audio = publisher.subscribe_audio(source).unwrap();
        assert_eq!(reopened_video.epoch(), 1);
        assert_eq!(reopened_audio.epoch(), 1);
        assert!(reopened_video.initial_keyframe.is_none());

        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            Instant::now(),
            None,
            Bytes::from_static(&[0, 0, 0, 2, 0x65, 0x99]),
        );
        let delivered = reopened_video.rx.try_recv().unwrap();
        assert_eq!(delivered.epoch, 1);
        assert!(delivered.is_permitted());

        publisher.publish_audio(
            source,
            WebRtcAudioFrame {
                codec: audio::AudioCodec::G711Alaw,
                sample_rate_hz: 8_000,
                channel_count: 1,
                timestamp: None,
                duration: Some(Duration::from_millis(20)),
                received_at: Instant::now(),
                data: Bytes::from_static(&[0xd5; 80]),
            },
        );
        let audio = reopened_audio.rx.try_recv().unwrap();
        assert_eq!(audio.sample_rate_hz, 8_000);
    }

    #[test]
    fn raw_subscriptions_unregister_cleanly_on_drop() {
        let publisher = Publisher::default();
        let source = Source {
            camera_ip: "192.0.2.63".parse().unwrap(),
            stream: StreamKind::Main,
        };
        let video_sub = publisher.subscribe_video(source).unwrap();
        let audio_sub = publisher.subscribe_audio(source).unwrap();
        assert_eq!(
            publisher
                .inner
                .sources
                .lock()
                .unwrap()
                .get(&source)
                .unwrap()
                .raw_subscribers
                .len(),
            1
        );
        assert_eq!(
            publisher.inner.raw_audio_subscribers.lock().unwrap().len(),
            1
        );

        drop(video_sub);
        drop(audio_sub);
        assert!(
            publisher
                .inner
                .sources
                .lock()
                .unwrap()
                .get(&source)
                .unwrap()
                .raw_subscribers
                .is_empty()
        );
        assert!(
            publisher
                .inner
                .raw_audio_subscribers
                .lock()
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn direct_notification_envelope_encoding_matches_control_envelope() {
        let notification = keeppeek_proto::Notification {
            event: Some(keeppeek_proto::notification::Event::LiveEvent(
                keeppeek_proto::Event {
                    text: Some("motion-42".to_owned()),
                    ..Default::default()
                },
            )),
        };
        let expected = ControlEnvelope {
            message: Some(control_envelope::Message::Notification(
                notification.clone(),
            )),
        }
        .encode_to_vec();
        assert_eq!(
            control_notification_encoded_len(&notification),
            expected.len()
        );
        let mut actual = keeppeek_media_core::buffer_pool::take(256);
        prost::encoding::message::encode(
            CONTROL_ENVELOPE_NOTIFICATION_TAG,
            &notification,
            &mut actual,
        );
        assert_eq!(actual.as_slice(), expected.as_slice());
    }

    #[test]
    fn rtc_config_reuses_cached_dtls_certificate_and_enables_snap() {
        let first = rtc_config();
        let second = rtc_config();
        let first_cert = first.dtls_cert().expect("cached DTLS cert on first config");
        let second_cert = second
            .dtls_cert()
            .expect("cached DTLS cert on second config");
        assert_eq!(first_cert.certificate, second_cert.certificate);
        assert_eq!(first.dtls_version(), DtlsVersion::Auto);
        assert!(test_api_offer().to_sdp_string().contains("a=sctp-init:"));
    }

    #[test]
    fn rtc_config_negotiates_only_g711_and_opus_audio_codecs() {
        let mut config = rtc_config();
        let audio_codecs: Vec<Codec> = config
            .codec_config()
            .params()
            .iter()
            .map(|params| params.spec().codec)
            .filter(|codec| codec.is_audio())
            .collect();
        assert_eq!(audio_codecs, vec![Codec::PCMA, Codec::PCMU, Codec::Opus]);
    }

    #[test]
    fn api_offer_restricts_sendonly_talkback_to_g711_while_keeping_recvonly_opus() {
        use str0m::media::Direction;

        let now = Instant::now();
        let mut client = rtc_config()
            .clear_codecs()
            .enable_opus(true, false)
            .enable_pcmu(true, false)
            .enable_pcma(true, false)
            .build(now);
        let mut changes = client.sdp_api();
        for config in session_channel_configs() {
            changes.add_channel_with_config(config);
        }
        let recv_audio_mid =
            changes.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let talkback_mid =
            changes.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        let (offer, pending) = changes.apply().unwrap();

        let webrtc = WebRtc::new();
        let session = webrtc.accept_api_offer(offer).unwrap();
        client
            .sdp_api()
            .accept_answer(pending, session.answer)
            .unwrap();

        let talkback_answer_codecs: Vec<Codec> = client
            .media(talkback_mid)
            .expect("talkback media should exist")
            .remote_pts()
            .iter()
            .filter_map(|pt| client.codec_config().find(|p| p.pt() == *pt))
            .map(|params| params.spec().codec)
            .collect();
        assert_eq!(talkback_answer_codecs, vec![Codec::PCMA, Codec::PCMU]);

        let talkback_writer_codecs: Vec<Codec> = client
            .writer(talkback_mid)
            .expect("talkback writer should exist")
            .payload_params()
            .map(|params| params.spec().codec)
            .collect();
        assert!(!talkback_writer_codecs.contains(&Codec::Opus));
        assert_eq!(talkback_writer_codecs.len(), 2);

        let recv_codecs: Vec<Codec> = client
            .media(recv_audio_mid)
            .expect("downstream audio media should exist")
            .remote_pts()
            .iter()
            .filter_map(|pt| client.codec_config().find(|p| p.pt() == *pt))
            .map(|params| params.spec().codec)
            .collect();
        assert!(recv_codecs.contains(&Codec::Opus));
        assert!(recv_codecs.contains(&Codec::PCMA));
        assert!(recv_codecs.contains(&Codec::PCMU));

        assert!(webrtc.close_api_session(session.id));
    }

    #[test]
    fn filter_talkback_offer_leaves_opus_only_sendonly_section_valid() {
        use str0m::media::Direction;

        let mut client = rtc_config()
            .clear_codecs()
            .enable_opus(true, false)
            .build(Instant::now());
        let mut changes = client.sdp_api();
        for config in session_channel_configs() {
            changes.add_channel_with_config(config);
        }
        changes.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        let (offer, _) = changes.apply().unwrap();
        let original = offer.to_sdp_string();
        let filtered = filter_talkback_offer_to_g711(offer).to_sdp_string();
        assert_eq!(filtered, original);
    }

    #[test]
    fn write_audio_frame_forwards_g711_verbatim_and_transcodes_aac_to_opus_rtp() {
        use str0m::media::Direction;

        let mut now = Instant::now();
        let mut client = rtc_config().build(now);
        let mut server = rtc_config().set_ice_lite(true).build(now);
        let (client_addr, server_addr) = (
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41_001),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41_002),
        );
        client.add_local_candidate(Candidate::host(client_addr, "udp").unwrap());
        server.add_local_candidate(Candidate::host(server_addr, "udp").unwrap());

        let mut offer_changes = client.sdp_api();
        let audio_mid =
            offer_changes.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let (offer, pending) = offer_changes.apply().unwrap();
        let answer = server.sdp_api().accept_offer(offer).unwrap();
        client.sdp_api().accept_answer(pending, answer).unwrap();

        let pump = |server: &mut Rtc,
                    client: &mut Rtc,
                    t: &mut Instant|
         -> Vec<(Codec, Vec<u8>, u64, u32)> {
            let mut received = Vec::new();
            for _ in 0..16 {
                *t += Duration::from_millis(5);
                server.handle_input(Input::Timeout(*t)).unwrap();
                loop {
                    match server.poll_output().unwrap() {
                        Output::Transmit(tx) => {
                            let data = tx.contents.to_vec();
                            let src = tx.source;
                            let dst = tx.destination;
                            server.recycle(tx);
                            client
                                .handle_input(Input::Receive(
                                    *t,
                                    Receive::new(Protocol::Udp, src, dst, &data).unwrap(),
                                ))
                                .unwrap();
                        }
                        Output::Timeout(_) => break,
                        Output::Event(_) => {}
                    }
                }
                client.handle_input(Input::Timeout(*t)).unwrap();
                loop {
                    match client.poll_output().unwrap() {
                        Output::Transmit(tx) => {
                            let data = tx.contents.to_vec();
                            let src = tx.source;
                            let dst = tx.destination;
                            client.recycle(tx);
                            server
                                .handle_input(Input::Receive(
                                    *t,
                                    Receive::new(Protocol::Udp, src, dst, &data).unwrap(),
                                ))
                                .unwrap();
                        }
                        Output::Timeout(_) => break,
                        Output::Event(Event::MediaData(media)) => {
                            received.push((
                                media.params.spec().codec,
                                media.data.to_vec(),
                                media.time.numer(),
                                media.time.denom(),
                            ));
                        }
                        Output::Event(_) => {}
                    }
                }
            }
            received
        };

        for _ in 0..40 {
            let _ = pump(&mut server, &mut client, &mut now);
            if server.is_connected() && client.is_connected() {
                break;
            }
        }
        assert!(
            server.is_connected(),
            "server should complete DTLS handshake"
        );
        assert!(
            client.is_connected(),
            "client should complete DTLS handshake"
        );

        // 1. G.711 A-law and u-law must be forwarded verbatim without transcoding.
        let mut transcoder = None;
        let alaw_payload = vec![0xd5_u8; 160];
        let ulaw_payload = vec![0xff_u8; 160];
        let t1 = now + Duration::from_millis(20);
        assert!(
            write_audio_frame(
                &mut server,
                audio_mid,
                &WebRtcAudioFrame {
                    codec: WebRtcAudioCodec::G711Alaw,
                    sample_rate_hz: 8_000,
                    channel_count: 1,
                    timestamp: Some(Duration::from_millis(20)),
                    duration: Some(Duration::from_millis(20)),
                    received_at: t1,
                    data: Bytes::from(alaw_payload.clone()),
                },
                None,
                &mut transcoder,
            )
            .unwrap()
        );
        assert!(
            transcoder.is_none(),
            "G.711 passthrough must not initialize AAC transcoder"
        );

        let t2 = now + Duration::from_millis(40);
        assert!(
            write_audio_frame(
                &mut server,
                audio_mid,
                &WebRtcAudioFrame {
                    codec: WebRtcAudioCodec::G711Ulaw,
                    sample_rate_hz: 8_000,
                    channel_count: 1,
                    timestamp: Some(Duration::from_millis(40)),
                    duration: Some(Duration::from_millis(20)),
                    received_at: t2,
                    data: Bytes::from(ulaw_payload.clone()),
                },
                None,
                &mut transcoder,
            )
            .unwrap()
        );
        assert!(transcoder.is_none());

        now = t2;
        let g711_received = pump(&mut server, &mut client, &mut now);
        assert_eq!(g711_received.len(), 2);
        assert_eq!(g711_received[0].0, Codec::PCMA);
        assert_eq!(g711_received[0].1, alaw_payload);
        assert_eq!(g711_received[1].0, Codec::PCMU);
        assert_eq!(g711_received[1].1, ulaw_payload);

        // 2. AAC frames over RTP must be transcoded to valid 48 kHz Opus packets.
        let silent_aac_frame = [0x00_u8, 0x00, 0x00, 0x07];
        let asc = [0x11_u8, 0x88]; // 48 kHz mono AAC-LC
        let mut opus_received = Vec::new();
        for idx in 0..4_u64 {
            now += Duration::from_millis(21);
            let ts = now;
            let _ = write_audio_frame(
                &mut server,
                audio_mid,
                &WebRtcAudioFrame {
                    codec: WebRtcAudioCodec::Aac,
                    sample_rate_hz: 48_000,
                    channel_count: 1,
                    timestamp: Some(Duration::from_millis(100 + idx * 21)),
                    duration: Some(Duration::from_micros(21_333)),
                    received_at: ts,
                    data: Bytes::copy_from_slice(&silent_aac_frame),
                },
                Some(&asc),
                &mut transcoder,
            )
            .unwrap();
            opus_received.extend(pump(&mut server, &mut client, &mut now));
        }
        assert!(
            opus_received.len() >= 3,
            "expected >= 3 Opus RTP packets from 4 AAC frames, got {}",
            opus_received.len()
        );
        for window in opus_received.windows(2) {
            assert_eq!(window[0].0, Codec::Opus);
            assert_eq!(window[1].0, Codec::Opus);
            assert_eq!(window[0].3, 48_000);
            assert_eq!(window[1].2 - window[0].2, WEBRTC_OPUS_FRAME_TICKS);
            assert!(!window[0].1.is_empty());
        }
    }

    fn test_h264_idr_payload() -> Bytes {
        Bytes::from_static(&[
            0, 0, 0, 4, 0x67, 0x42, 0x00, 0x1f, 0, 0, 0, 4, 0x65, 0x88, 0x84, 0x21,
        ])
    }

    fn test_h264_delta_payload(marker: u8) -> Bytes {
        Bytes::from(vec![0, 0, 0, 5, 0x41, 0x9a, 0x01, 0x02, marker])
    }

    fn connected_rtp_video_peers(now: Instant, base_port: u16) -> (Rtc, Rtc, Mid, Instant) {
        let browser_addr: SocketAddr = (Ipv4Addr::LOCALHOST, base_port).into();
        let server_addr: SocketAddr = (Ipv4Addr::LOCALHOST, base_port + 1).into();
        let mut browser = rtc_config().set_rtp_mode(true).build(now);
        browser
            .add_local_candidate(Candidate::host(browser_addr, "udp").unwrap())
            .unwrap();
        let mut server = rtc_config().set_ice_lite(true).build(now);
        server
            .add_local_candidate(Candidate::host(server_addr, "udp").unwrap())
            .unwrap();

        let mut changes = browser.sdp_api();
        let video_mid = changes.add_media(
            MediaKind::Video,
            str0m::media::Direction::RecvOnly,
            None,
            None,
            None,
        );
        let (offer, pending) = changes.apply().unwrap();
        let answer = server.sdp_api().accept_offer(offer).unwrap();
        browser.sdp_api().accept_answer(pending, answer).unwrap();

        let mut current = now;
        for _ in 0..256 {
            for _ in 0..64 {
                match browser.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => server
                        .handle_input(Input::Receive(
                            current,
                            Receive {
                                proto: Protocol::Udp,
                                source: browser_addr,
                                destination: server_addr,
                                contents: (&tx.contents[..]).try_into().unwrap(),
                            },
                        ))
                        .unwrap(),
                }
            }
            for _ in 0..64 {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => browser
                        .handle_input(Input::Receive(
                            current,
                            Receive {
                                proto: Protocol::Udp,
                                source: server_addr,
                                destination: browser_addr,
                                contents: (&tx.contents[..]).try_into().unwrap(),
                            },
                        ))
                        .unwrap(),
                }
            }
            if server.is_connected() && browser.is_connected() {
                return (server, browser, video_mid, current);
            }
            current += Duration::from_millis(20);
            browser.handle_input(Input::Timeout(current)).unwrap();
            server.handle_input(Input::Timeout(current)).unwrap();
        }
        panic!("loopback video RTC handshake timed out");
    }

    #[test]
    fn source_state_caches_current_gop_when_idle_and_respects_bounds_and_resets() {
        let publisher = Publisher::default();
        let registry = Arc::new(PrivacyRegistry::default());
        let camera_ip: IpAddr = "192.0.2.77".parse().unwrap();
        registry.set_alias(camera_ip.to_string(), "driveway".into());
        publisher.set_privacy_registry(registry.clone());
        let source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };
        let start = Instant::now();

        // Idle delta frames before any keyframe do not populate current_gop.
        publisher.publish(
            source,
            VideoCodec::H264,
            false,
            start,
            Some(Duration::ZERO),
            test_h264_delta_payload(0),
        );
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let state = &sources[&source];
            assert!(
                state
                    .current_gop
                    .snapshot(state.next_sequence, start)
                    .is_none()
            );
        }

        // Idle IDR + 59 P-frames form a complete contiguous 60-frame GOP.
        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            start,
            Some(Duration::ZERO),
            test_h264_idr_payload(),
        );
        for index in 1..60u64 {
            publisher.publish(
                source,
                VideoCodec::H264,
                false,
                start + Duration::from_millis(index * 33),
                Some(Duration::from_millis(index * 33)),
                test_h264_delta_payload(index as u8),
            );
        }
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let state = &sources[&source];
            let gop = state
                .current_gop
                .snapshot(state.next_sequence, start + Duration::from_secs(2))
                .expect("fresh 60-frame idle GOP must be cached");
            assert_eq!(gop.len(), 60);
            assert!(gop[0].frame.is_keyframe);
            assert_eq!(gop[0].sequence, 0);
            assert_eq!(gop[59].sequence, 59);
            assert_eq!(state.next_sequence, 60);
            assert!(
                state
                    .current_gop
                    .snapshot(
                        state.next_sequence,
                        start + MAX_CACHED_GOP_AGE + Duration::from_millis(1)
                    )
                    .is_none(),
                "stale GOP exceeding MAX_CACHED_GOP_AGE must not be replayed"
            );
        }

        // Next IDR replaces the cached GOP cleanly.
        let gop2_start = start + Duration::from_secs(2);
        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            gop2_start,
            Some(Duration::from_secs(2)),
            test_h264_idr_payload(),
        );
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let state = &sources[&source];
            let gop = state
                .current_gop
                .snapshot(state.next_sequence, gop2_start)
                .unwrap();
            assert_eq!(gop.len(), 1);
            assert_eq!(gop[0].sequence, 60);
        }

        // Exceeding MAX_CACHED_GOP_FRAMES clears current_gop while preserving keyframe fallback.
        for index in 1..=MAX_CACHED_GOP_FRAMES {
            publisher.publish(
                source,
                VideoCodec::H264,
                false,
                gop2_start + Duration::from_millis(index as u64 * 10),
                Some(Duration::from_secs(2) + Duration::from_millis(index as u64 * 10)),
                test_h264_delta_payload((index & 0xff) as u8),
            );
        }
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let state = &sources[&source];
            assert!(
                state
                    .current_gop
                    .snapshot(state.next_sequence, gop2_start + Duration::from_secs(2))
                    .is_none(),
                "overflowed GOP must be cleared rather than retaining a partial GOP"
            );
            assert!(state.current_gop.overflowed);
            assert!(state.keyframe.is_some());
        }

        // Exceeding MAX_CACHED_GOP_BYTES also clears current_gop while preserving keyframe fallback.
        let gop3_start = start + Duration::from_secs(4);
        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            gop3_start,
            Some(Duration::from_secs(4)),
            test_h264_idr_payload(),
        );
        let oversized_delta = Bytes::from(vec![0u8; MAX_CACHED_GOP_BYTES]);
        publisher.publish(
            source,
            VideoCodec::H264,
            false,
            gop3_start + Duration::from_millis(33),
            Some(Duration::from_millis(4_033)),
            oversized_delta,
        );
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let state = &sources[&source];
            assert!(state.current_gop.overflowed);
            assert!(state.current_gop.frames.is_empty());
            assert!(state.keyframe.is_some());
        }

        // Fresh GOP is cleared by reset_stream_timing and privacy transition.
        let gop4_start = start + Duration::from_secs(5);
        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            gop4_start,
            Some(Duration::from_secs(5)),
            test_h264_idr_payload(),
        );
        publisher.publish(
            source,
            VideoCodec::H264,
            false,
            gop4_start + Duration::from_millis(33),
            Some(Duration::from_millis(5_033)),
            test_h264_delta_payload(1),
        );
        publisher.reset_stream_timing(source);
        {
            let sources = publisher.inner.sources.lock().unwrap();
            let state = &sources[&source];
            assert!(state.current_gop.frames.is_empty());
            assert!(state.keyframe.is_none());
        }

        publisher.publish(
            source,
            VideoCodec::H264,
            true,
            gop4_start + Duration::from_millis(66),
            Some(Duration::from_millis(5_066)),
            test_h264_idr_payload(),
        );
        publisher.publish(
            source,
            VideoCodec::H264,
            false,
            gop4_start + Duration::from_millis(99),
            Some(Duration::from_millis(5_099)),
            test_h264_delta_payload(2),
        );
        registry
            .replace_profile_overrides([("driveway".into(), true)].into())
            .unwrap();
        publisher.publish(
            source,
            VideoCodec::H264,
            false,
            gop4_start + Duration::from_millis(132),
            Some(Duration::from_millis(5_132)),
            test_h264_delta_payload(3),
        );
        let sources = publisher.inner.sources.lock().unwrap();
        let state = &sources[&source];
        assert!(state.current_gop.frames.is_empty());
        assert!(state.keyframe.is_none());
    }

    #[test]
    fn cached_gop_defers_frame_drops_and_reuses_spare_vec_allocation() {
        struct DropCounter {
            bytes: [u8; 4],
            drops: Arc<AtomicUsize>,
        }
        impl AsRef<[u8]> for DropCounter {
            fn as_ref(&self) -> &[u8] {
                &self.bytes
            }
        }
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::SeqCst);
            }
        }

        // Run on a dedicated thread so SPARE_GOP_VEC starts empty and isolated.
        std::thread::spawn(|| {
            let drops = Arc::new(AtomicUsize::new(0));
            let make_frame = |is_keyframe: bool| MediaFrame {
                codec: VideoCodec::H264,
                is_keyframe,
                received_at: Instant::now(),
                timestamp: None,
                data: test_media_frame_data(MediaFrameData::new(Bytes::from_owner(DropCounter {
                    bytes: [0, 0, 0, 0],
                    drops: Arc::clone(&drops),
                }))),
            };

            let mut gop = CachedGop::default();
            let mut deferred = DeferredFrameDrops::default();
            gop.push(0, make_frame(true), &mut deferred);
            for seq in 1..=8 {
                gop.push(seq, make_frame(false), &mut deferred);
            }
            let first_backing_ptr = gop.frames.as_ptr() as usize;
            assert_eq!(drops.load(Ordering::SeqCst), 0);

            // Replacing the GOP must defer all 9 frame drops until `deferred` drops.
            gop.push(9, make_frame(true), &mut deferred);
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            assert_eq!(deferred.gop_frames.len(), 9);
            drop(deferred);
            assert_eq!(drops.load(Ordering::SeqCst), 9);

            // The freed backing Vec returned to TLS must be reused by the next GOP reset.
            let mut deferred2 = DeferredFrameDrops::default();
            gop.push(10, make_frame(true), &mut deferred2);
            assert_eq!(gop.frames.as_ptr() as usize, first_backing_ptr);
            assert_eq!(drops.load(Ordering::SeqCst), 9);
            drop(deferred2);
            assert_eq!(drops.load(Ordering::SeqCst), 10);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn prepare_startup_gop_is_contiguous_with_subsequent_live_p_frames() {
        let webrtc = WebRtc::default();
        let camera_ip: IpAddr = "192.0.2.78".parse().unwrap();
        let main_source = Source {
            camera_ip,
            stream: StreamKind::Main,
        };
        let sub_source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };
        let start = Instant::now();

        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            true,
            start,
            Some(Duration::ZERO),
            test_h264_idr_payload(),
        );
        for index in 1..=10u64 {
            webrtc.live.publish(
                sub_source,
                VideoCodec::H264,
                false,
                start + Duration::from_millis(index * 33),
                Some(Duration::from_millis(index * 33)),
                test_h264_delta_payload(index as u8),
            );
        }

        let (tx, rx) = bounded(FRAME_QUEUE_CAPACITY);
        let latest_keyframe = Arc::new(Mutex::new(None));
        let sender = SessionSender {
            id: SessionId(1),
            track_id: Some(TrackId::parse("camera-0".to_owned()).unwrap()),
            tx,
            queue_stats: Arc::new(SessionQueueStats::default()),
            queue_high_water: webrtc.live.inner.queue_high_water.clone(),
            latest_keyframe: latest_keyframe.clone(),
            control: None,
            poller: Arc::new(Poller::new().unwrap()),
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        let subscription = SourceSubscription::adaptive(
            webrtc.live.inner.clone(),
            sender,
            main_source,
            Some(sub_source),
            Arc::new(SessionControl::new(StreamQuality::Auto, StreamKind::Sub)),
            None,
            "camera".to_owned(),
        );

        // Publish two pre-connect P-frames while queued in rx.
        for index in 11..=12u64 {
            webrtc.live.publish(
                sub_source,
                VideoCodec::H264,
                false,
                start + Duration::from_millis(index * 33),
                Some(Duration::from_millis(index * 33)),
                test_h264_delta_payload(index as u8),
            );
        }

        let gop = subscription
            .prepare_startup_gop(&rx, start + Duration::from_millis(450))
            .expect("atomic GOP snapshot must succeed");
        assert_eq!(gop.len(), 13);
        assert_eq!(gop.first().unwrap().sequence, 0);
        assert_eq!(gop.last().unwrap().sequence, 12);
        assert!(rx.is_empty(), "pre-connect queued frames must be drained");
        assert!(latest_keyframe.lock().unwrap().is_none());

        // The very next live P-frame must be sequence 13 (last + 1) with no gap or duplicate.
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            false,
            start + Duration::from_millis(13 * 33),
            Some(Duration::from_millis(13 * 33)),
            test_h264_delta_payload(13),
        );
        match rx.try_recv().unwrap() {
            SessionCommand::Frame {
                sequence,
                source,
                frame,
            } => {
                assert_eq!(source, sub_source);
                assert_eq!(sequence, gop.last().unwrap().sequence + 1);
                assert!(!frame.is_keyframe);
            }
        }
    }

    #[test]
    fn keyframe_only_skips_p_frames_paces_keyframes_and_waits_for_idr_on_resume() {
        let start = Instant::now();
        let (mut server, _browser, video_mid, current) = connected_rtp_video_peers(start, 50_115);
        let webrtc = WebRtc::default();
        let camera_ip: IpAddr = "192.0.2.88".parse().unwrap();
        let sub_source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };
        let control = Arc::new(SessionControl::new(
            StreamQuality::KeyframeOnly,
            StreamKind::Sub,
        ));
        let mut track = TrackRuntime::new(
            TrackPlan {
                track_id: TrackId::parse("camera-kf".to_owned()).unwrap(),
                camera_ip,
                has_main_stream: true,
                has_sub_stream: true,
                selected_stream: StreamKind::Sub,
                recording_label: "camera-kf".to_owned(),
            },
            TrackDelivery::Rtp(video_mid),
            TrackDeps {
                inner: webrtc.live.inner.clone(),
                session_id: SessionId(2),
                control: control.clone(),
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
                recording_demand: None,
            },
        );
        let mut permits = TransportPermits::default();
        let publish = |server: &mut Rtc,
                       track: &mut TrackRuntime,
                       permits: &mut TransportPermits,
                       offset_ms: u64,
                       is_keyframe: bool| {
            let offset = Duration::from_millis(offset_ms);
            webrtc.live.publish(
                sub_source,
                VideoCodec::H264,
                is_keyframe,
                current + offset,
                Some(offset),
                if is_keyframe {
                    test_h264_idr_payload()
                } else {
                    test_h264_delta_payload(offset_ms as u8)
                },
            );
            drive_track_runtime(server, track, true, current + offset, permits, None)
                .unwrap()
                .wrote_media
        };

        // Cached startup keyframe + P-frame while idle: startup emits 1 IDR only.
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            true,
            current,
            Some(Duration::ZERO),
            test_h264_idr_payload(),
        );
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            false,
            current + Duration::from_millis(33),
            Some(Duration::from_millis(33)),
            test_h264_delta_payload(1),
        );
        let startup = drive_track_runtime(
            &mut server,
            &mut track,
            true,
            current + Duration::from_millis(33),
            &mut permits,
            None,
        )
        .unwrap();
        assert!(startup.wrote_media);
        assert!(
            !track.keyframe_gate.has_live_gop(),
            "keyframe_only startup must not replay the cached GOP"
        );

        // Live P-frame and early keyframe (< 1s) are skipped.
        assert!(!publish(&mut server, &mut track, &mut permits, 100, false));
        assert!(track.skipped_interframes_in_keyframe_only);
        assert!(!publish(&mut server, &mut track, &mut permits, 500, true));

        // Keyframe after 1s interval is sent.
        assert!(publish(&mut server, &mut track, &mut permits, 1_100, true));
        assert!(!track.skipped_interframes_in_keyframe_only);

        // Skip another P-frame, then switch back to Low: must wait for next IDR.
        assert!(!publish(
            &mut server,
            &mut track,
            &mut permits,
            1_200,
            false
        ));
        assert!(track.skipped_interframes_in_keyframe_only);
        control
            .requested_quality
            .store(StreamQuality::Low.as_u8(), Ordering::Release);
        assert!(!publish(
            &mut server,
            &mut track,
            &mut permits,
            1_300,
            false
        ));
        assert!(publish(&mut server, &mut track, &mut permits, 1_400, true));
        assert!(!track.skipped_interframes_in_keyframe_only);
        assert!(publish(&mut server, &mut track, &mut permits, 1_500, false));
    }

    #[test]
    fn api_webrtc_startup_replays_cached_gop_and_streams_live_p_frames_without_waiting_for_next_idr()
     {
        let start = Instant::now();
        let (mut server, mut browser, video_mid, mut current) =
            connected_rtp_video_peers(start, 50_111);
        let webrtc = WebRtc::default();
        let camera_ip: IpAddr = "192.0.2.79".parse().unwrap();
        let sub_source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };

        // Publish a 61-frame GOP (1 IDR + 60 P-frames = 2 seconds @ 30fps) while idle.
        let gop_origin = current;
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            true,
            gop_origin,
            Some(Duration::ZERO),
            test_h264_idr_payload(),
        );
        for index in 1..=60u64 {
            let offset = Duration::from_millis(index * 33);
            webrtc.live.publish(
                sub_source,
                VideoCodec::H264,
                false,
                gop_origin + offset,
                Some(offset),
                test_h264_delta_payload(index as u8),
            );
        }

        let mut track = TrackRuntime::new(
            TrackPlan {
                track_id: TrackId::parse("camera-0".to_owned()).unwrap(),
                camera_ip,
                has_main_stream: true,
                has_sub_stream: true,
                selected_stream: StreamKind::Sub,
                recording_label: "camera-0".to_owned(),
            },
            TrackDelivery::Rtp(video_mid),
            TrackDeps {
                inner: webrtc.live.inner.clone(),
                session_id: SessionId(1),
                control: Arc::new(SessionControl::new(StreamQuality::Auto, StreamKind::Sub)),
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
                recording_demand: None,
            },
        );
        let mut permits = TransportPermits::default();

        // First drive immediately replays the full 61-frame GOP and enters live GOP state.
        let connect_now = gop_origin + Duration::from_millis(60 * 33);
        let initial = drive_track_runtime(
            &mut server,
            &mut track,
            true,
            connect_now,
            &mut permits,
            None,
        )
        .unwrap();
        assert!(initial.wrote_media);
        assert!(
            track.keyframe_gate.has_live_gop(),
            "startup GOP replay must transition directly into live GOP state"
        );
        assert_eq!(track.last_frame_sequence, Some(60));

        // Publish 5 more live P-frames (NO second IDR!) and verify they stream immediately.
        for index in 61..=65u64 {
            let offset = Duration::from_millis(index * 33);
            webrtc.live.publish(
                sub_source,
                VideoCodec::H264,
                false,
                gop_origin + offset,
                Some(offset),
                test_h264_delta_payload(index as u8),
            );
        }
        let live_now = gop_origin + Duration::from_millis(65 * 33);
        let live = drive_track_runtime(&mut server, &mut track, true, live_now, &mut permits, None)
            .unwrap();
        assert!(live.wrote_media);
        assert_eq!(track.last_frame_sequence, Some(65));

        // Pump real loopback SRTP packets from server -> browser and inspect every frame.
        let browser_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 50_111).into();
        let server_addr: SocketAddr = (Ipv4Addr::LOCALHOST, 50_112).into();
        let mut received_frames: Vec<(u16, bool, u32)> = Vec::new();
        current = live_now;
        for _ in 0..256 {
            server.handle_input(Input::Timeout(current)).unwrap();
            let mut tx_packets = Vec::new();
            for _ in 0..128 {
                match server.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(_) => {}
                    Output::Transmit(tx) => tx_packets.push(tx),
                }
            }
            for tx in tx_packets {
                browser
                    .handle_input(Input::Receive(
                        current,
                        Receive {
                            proto: Protocol::Udp,
                            source: server_addr,
                            destination: browser_addr,
                            contents: (&tx.contents[..]).try_into().unwrap(),
                        },
                    ))
                    .unwrap();
            }
            browser.handle_input(Input::Timeout(current)).unwrap();
            for _ in 0..128 {
                match browser.poll_output().unwrap() {
                    Output::Timeout(_) => break,
                    Output::Event(Event::RtpPacket(packet)) => {
                        if let Some(dd) = packet
                            .header
                            .ext_vals
                            .user_values
                            .get::<dependency_descriptor::DependencyDescriptor>()
                            && dd.end_of_frame
                        {
                            received_frames.push((
                                dd.frame_number,
                                dd.is_keyframe,
                                packet.header.timestamp,
                            ));
                        }
                    }
                    Output::Event(_) => {}
                    Output::Transmit(tx) => server
                        .handle_input(Input::Receive(
                            current,
                            Receive {
                                proto: Protocol::Udp,
                                source: browser_addr,
                                destination: server_addr,
                                contents: (&tx.contents[..]).try_into().unwrap(),
                            },
                        ))
                        .unwrap(),
                }
            }
            if received_frames.len() >= 66 {
                break;
            }
            current += Duration::from_millis(10);
        }

        assert_eq!(
            received_frames.len(),
            66,
            "expected 1 IDR + 60 cached P-frames + 5 live P-frames over loopback RTP"
        );
        assert_eq!(received_frames[0].0, 0);
        assert!(received_frames[0].1, "frame 0 must be marked keyframe");
        for (idx, &(frame_number, is_keyframe, _)) in received_frames.iter().enumerate().skip(1) {
            assert_eq!(frame_number, idx as u16);
            assert!(
                !is_keyframe,
                "frame {idx} must remain a delta frame without requiring a second IDR"
            );
        }
        for pair in received_frames.windows(2) {
            assert!(
                pair[1].2 > pair[0].2,
                "90 kHz RTP timestamps must remain strictly monotonic across GOP catch-up and live P-frames: {pair:?}"
            );
        }
    }

    #[test]
    fn api_webrtc_startup_falls_back_to_cached_preview_keyframe_when_gop_overflowed() {
        let start = Instant::now();
        let (mut server, _browser, video_mid, current) = connected_rtp_video_peers(start, 50_121);
        let webrtc = WebRtc::default();
        let camera_ip: IpAddr = "192.0.2.80".parse().unwrap();
        let sub_source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };

        // Publish IDR + MAX_CACHED_GOP_FRAMES P-frames to overflow current_gop.
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            true,
            current,
            Some(Duration::ZERO),
            test_h264_idr_payload(),
        );
        for index in 1..=MAX_CACHED_GOP_FRAMES {
            let offset = Duration::from_millis(index as u64 * 10);
            webrtc.live.publish(
                sub_source,
                VideoCodec::H264,
                false,
                current + offset,
                Some(offset),
                test_h264_delta_payload((index & 0xff) as u8),
            );
        }

        let mut track = TrackRuntime::new(
            TrackPlan {
                track_id: TrackId::parse("camera-0".to_owned()).unwrap(),
                camera_ip,
                has_main_stream: true,
                has_sub_stream: true,
                selected_stream: StreamKind::Sub,
                recording_label: "camera-0".to_owned(),
            },
            TrackDelivery::Rtp(video_mid),
            TrackDeps {
                inner: webrtc.live.inner.clone(),
                session_id: SessionId(1),
                control: Arc::new(SessionControl::new(StreamQuality::Auto, StreamKind::Sub)),
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
                recording_demand: None,
            },
        );
        let mut permits = TransportPermits::default();

        // Fallback writes the single cached preview keyframe and stays waiting for a live IDR.
        let now = current + Duration::from_secs(2);
        let initial =
            drive_track_runtime(&mut server, &mut track, true, now, &mut permits, None).unwrap();
        assert!(initial.wrote_media);
        assert!(!track.keyframe_gate.has_live_gop());

        // Live P-frame must be dropped while waiting for the next live IDR.
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            false,
            now + Duration::from_millis(33),
            Some(Duration::from_millis(2_033)),
            test_h264_delta_payload(1),
        );
        let delta = drive_track_runtime(
            &mut server,
            &mut track,
            true,
            now + Duration::from_millis(33),
            &mut permits,
            None,
        )
        .unwrap();
        assert!(!delta.wrote_media);
        assert!(!track.keyframe_gate.has_live_gop());

        // Next live IDR + P-frame seamlessly enter live GOP state.
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            true,
            now + Duration::from_millis(66),
            Some(Duration::from_millis(2_066)),
            test_h264_idr_payload(),
        );
        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            false,
            now + Duration::from_millis(99),
            Some(Duration::from_millis(2_099)),
            test_h264_delta_payload(2),
        );
        let live = drive_track_runtime(
            &mut server,
            &mut track,
            true,
            now + Duration::from_millis(99),
            &mut permits,
            None,
        )
        .unwrap();
        assert!(live.wrote_media);
        assert!(track.keyframe_gate.has_live_gop());
    }

    #[test]
    fn api_webrtc_startup_gop_replay_honors_privacy_revocation_without_leaking_frames() {
        let start = Instant::now();
        let (mut server, _browser, video_mid, current) = connected_rtp_video_peers(start, 50_131);
        let webrtc = WebRtc::default();
        let registry = Arc::new(PrivacyRegistry::default());
        let camera_ip: IpAddr = "192.0.2.81".parse().unwrap();
        registry.set_alias(camera_ip.to_string(), "front-door".into());
        webrtc.live.set_privacy_registry(registry.clone());
        let sub_source = Source {
            camera_ip,
            stream: StreamKind::Sub,
        };

        webrtc.live.publish(
            sub_source,
            VideoCodec::H264,
            true,
            current,
            Some(Duration::ZERO),
            test_h264_idr_payload(),
        );
        for index in 1..=10u64 {
            let offset = Duration::from_millis(index * 33);
            webrtc.live.publish(
                sub_source,
                VideoCodec::H264,
                false,
                current + offset,
                Some(offset),
                test_h264_delta_payload(index as u8),
            );
        }

        // Enable privacy WITHOUT publishing another frame: every cached GOP permit is now revoked.
        registry
            .replace_profile_overrides([("front-door".into(), true)].into())
            .unwrap();

        let mut track = TrackRuntime::new(
            TrackPlan {
                track_id: TrackId::parse("camera-0".to_owned()).unwrap(),
                camera_ip,
                has_main_stream: true,
                has_sub_stream: true,
                selected_stream: StreamKind::Sub,
                recording_label: "front-door".to_owned(),
            },
            TrackDelivery::Rtp(video_mid),
            TrackDeps {
                inner: webrtc.live.inner,
                session_id: SessionId(1),
                control: Arc::new(SessionControl::new(StreamQuality::Auto, StreamKind::Sub)),
                poller: Arc::new(Poller::new().unwrap()),
                shutdown: Arc::new(AtomicBool::new(false)),
                recording_demand: None,
            },
        );
        let mut permits = TransportPermits::default();
        let result = drive_track_runtime(
            &mut server,
            &mut track,
            true,
            current + Duration::from_millis(400),
            &mut permits,
            None,
        )
        .unwrap();
        assert!(
            !result.wrote_media,
            "revoked cached GOP frames must never be written to RTP"
        );
        assert!(!track.keyframe_gate.has_live_gop());
    }

    #[test]
    fn two_concurrent_api_sessions_connect_over_one_multiplexed_udp_port() {
        let webrtc = WebRtc::new();
        let static_public_ip: Ipv4Addr = "203.0.113.55".parse().unwrap();
        webrtc.configure_network(WebRtcNetworkConfig {
            udp_port: 0,
            nat_mapping: false,
            public_ip: Some(static_public_ip),
        });
        let mux_port = webrtc.bound_udp_port().expect("mux port bound");

        let build_client = || {
            let sock = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            sock.set_nonblocking(true).unwrap();
            let addr = sock.local_addr().unwrap();
            let mut client = rtc_config().build(Instant::now());
            client
                .add_local_candidate(Candidate::host(addr, "udp").unwrap())
                .unwrap();
            let mut change = client.sdp_api();
            let _ = change.add_channel("control".to_owned());
            let (offer, pending) = change.apply().unwrap();
            (sock, addr, client, offer, pending)
        };

        let (sock_a, addr_a, mut client_a, offer_a, pending_a) = build_client();
        let (sock_b, addr_b, mut client_b, offer_b, pending_b) = build_client();

        let session_a = webrtc.accept_api_offer(offer_a).unwrap();
        let session_b = webrtc.accept_api_offer(offer_b).unwrap();

        let sdp_a = session_a.answer.to_sdp_string();
        let sdp_b = session_b.answer.to_sdp_string();
        let expected_ext = format!("203.0.113.55 {mux_port} typ host");
        assert!(
            sdp_a.contains(&expected_ext),
            "sdp_a missing external candidate: {sdp_a}"
        );
        assert!(
            sdp_b.contains(&expected_ext),
            "sdp_b missing external candidate: {sdp_b}"
        );
        assert!(sdp_a.contains(&format!("127.0.0.1 {mux_port} typ host")));
        assert!(sdp_b.contains(&format!("127.0.0.1 {mux_port} typ host")));

        // Full-ICE relayed sessions advertise the mapped external address as srflx immediately.
        let (_, _, _, offer_relayed, _) = build_client();
        let emitted = Arc::new(Mutex::new(Vec::new()));
        let sink_emitted = Arc::clone(&emitted);
        let prepared_relayed = webrtc
            .prepare_relayed_api_offer(
                offer_relayed,
                &[],
                Arc::new(move |cand| {
                    if let Some(c) = cand {
                        sink_emitted.lock().unwrap().push(c.to_sdp_string());
                    }
                }),
                false,
            )
            .unwrap();
        let relayed_sdp = prepared_relayed.answer().to_sdp_string();
        let expected_srflx = format!("203.0.113.55 {mux_port} typ srflx");
        assert!(
            relayed_sdp.contains(&expected_srflx),
            "relayed SDP missing srflx: {relayed_sdp}"
        );
        assert!(
            emitted
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.contains(&expected_srflx)),
            "candidate sink missing srflx"
        );
        drop(prepared_relayed);

        client_a
            .sdp_api()
            .accept_answer(pending_a, session_a.answer)
            .unwrap();
        client_b
            .sdp_api()
            .accept_answer(pending_b, session_b.answer)
            .unwrap();

        let mut connected_a = false;
        let mut connected_b = false;
        let mut recv_buf = vec![0u8; UDP_PACKET_CAPACITY];
        let deadline = Instant::now() + Duration::from_secs(5);
        while (!connected_a || !connected_b) && Instant::now() < deadline {
            let now = Instant::now();
            for (client, sock, local_addr, connected) in [
                (&mut client_a, &sock_a, addr_a, &mut connected_a),
                (&mut client_b, &sock_b, addr_b, &mut connected_b),
            ] {
                loop {
                    match client.poll_output().unwrap() {
                        Output::Transmit(tx) => {
                            let _ = sock.send_to(&tx.contents, tx.destination);
                            client.recycle(tx);
                        }
                        Output::Event(Event::Connected) => *connected = true,
                        Output::Event(_) => {}
                        Output::Timeout(due) => {
                            if due <= now {
                                let _ = client.handle_input(Input::Timeout(now));
                            }
                            break;
                        }
                    }
                }
                while let Ok((len, source)) = sock.recv_from(&mut recv_buf) {
                    assert_eq!(source.port(), mux_port);
                    if let Ok(contents) = (&recv_buf[..len]).try_into() {
                        let _ = client.handle_input(Input::Receive(
                            now,
                            Receive {
                                proto: Protocol::Udp,
                                source,
                                destination: local_addr,
                                contents,
                            },
                        ));
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        assert!(connected_a, "client A did not connect over shared UDP mux");
        assert!(connected_b, "client B did not connect over shared UDP mux");
        webrtc.shutdown();
    }
}
