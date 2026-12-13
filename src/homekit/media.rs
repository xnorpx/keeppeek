//! Legacy HAP camera RTP/SRTP streaming session manager.
//!
//! Manages the two concurrent `CameraRTPStreamManagement` slots (IIDs `10..=17`
//! and `20..=27`) per standalone camera accessory, reusing KeepPeek's existing
//! `Publisher` ingest without opening duplicate camera connections.

use crate::{
    homekit::config::HomeKitStreamPreference,
    keeppeek::StreamKind,
    storage::VideoCodec,
    webrtc::{
        LiveVideoFrame, LiveVideoSourceCapability, Publisher, Source, VideoSubscription, WebRtc,
        audio::AudioCodec,
    },
};
use audio_transcode::{AudioTranscoder, InputAudioConfig, InputCodec, OutputAudioConfig};
use aws_lc_rs::rand::{SecureRandom as _, SystemRandom};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError, bounded};
use hap_video::{
    legacy_rtp::{
        LegacyAudioCodec, LegacyAudioParameters, LegacyReconfigureAudioParameters,
        LegacyReconfigureVideoParameters, LegacyRtpAddress, LegacySessionId, LegacySrtpParameters,
        LegacyStreamCommand, LegacyVideoParameters, SelectedStreamConfiguration,
        SetupEndpointsRequest, SetupEndpointsResponse, SetupEndpointsStatus,
        decode_selected_stream, decode_setup_endpoints, encode_setup_endpoints_response,
        encode_setup_endpoints_status,
    },
    model::StreamingStatus,
    rtp::{H264Packetizer, OpusRtpPacketizer, build_rtcp_sr, parse_rtcp_packet},
    srtp::{SrtcpSession, SrtpSession},
};
use socket2::{Domain, Protocol, Socket, Type};
use std::{
    io::ErrorKind,
    net::{IpAddr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use zeroize::Zeroize as _;

/// Number of concurrent `CameraRTPStreamManagement` slots per accessory.
pub const STREAM_SLOT_COUNT: usize = 2;

const DEFAULT_MAX_MTU: u16 = 1_378;
const UDP_SEND_BUFFER_BYTES: usize = 1_024 * 1_024;
const RTCP_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MIN_RTCP_INTERVAL: Duration = Duration::from_millis(500);
const MAX_RTCP_INTERVAL: Duration = Duration::from_secs(10);
const VIDEO_LOOP_POLL_INTERVAL: Duration = Duration::from_millis(20);
const AUDIO_LOOP_POLL_INTERVAL: Duration = Duration::from_millis(15);
const SESSION_CMD_CAPACITY: usize = 16;
const MAX_INBOUND_RTCP_PACKETS_PER_TICK: usize = 16;
const MAX_RTCP_PACKET_BYTES: usize = 2_048;
const VIDEO_CLOCK_RATE_HZ: u64 = 90_000;

const _: () = {
    assert!(STREAM_SLOT_COUNT == 2);
    assert!(UDP_SEND_BUFFER_BYTES >= 1_024 * 1_024);
    assert!(RTCP_IDLE_TIMEOUT.as_secs() == 30);
    assert!(SESSION_CMD_CAPACITY > 0);
};

/// Runtime status snapshot reported for one exported camera's media slots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaRuntimeSnapshot {
    /// Count of currently active RTP streaming sessions (`0..=2`).
    pub active_streams: usize,
    /// Active video codec label when streaming (`"h264"`).
    pub negotiated_codec: Option<String>,
    /// Active negotiated video resolution (`"1280x720@30"`).
    pub negotiated_resolution: Option<String>,
    /// `true` when at least one active stream is sending Opus audio.
    pub audio_active: bool,
    /// Reserved compatibility flag; KeepPeek performs zero in-process FFmpeg transcoding.
    pub transcoding: bool,
    /// Most recent media-plane error detail, if any.
    pub last_error: Option<String>,
}

/// Callback invoked whenever a slot's `StreamingStatus` changes.
pub type StatusChangeCallback = Arc<dyn Fn(usize, StreamingStatus) + Send + Sync>;

/// Live configuration shared between the accessory runtime and media manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaAccessoryOptions {
    /// Preferred KeepPeek stream variant for this camera.
    pub stream_preference: HomeKitStreamPreference,
    /// Whether microphone audio streaming is permitted.
    pub audio_enabled: bool,
}

/// Selected stream plan returned by `select_video_source`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamSelection {
    /// Chosen KeepPeek stream (`Main` or `Sub`).
    pub stream: StreamKind,
    /// `true` when the selected stream is known to be H.265 (not directly supported by legacy HAP RTP).
    pub requires_transcode: bool,
}

/// Selects the optimal KeepPeek video stream using HAP client hints and preference.
#[must_use]
pub(crate) fn select_video_source(
    sources: &[LiveVideoSourceCapability],
    preference: HomeKitStreamPreference,
    requested_width: u16,
    audio_packet_time_ms: Option<u8>,
) -> StreamSelection {
    let main = sources.iter().find(|item| item.stream == StreamKind::Main);
    let sub = sources.iter().find(|item| item.stream == StreamKind::Sub);
    let prefer_sub = requested_width < 640 || audio_packet_time_ms.is_some_and(|ms| ms >= 60);

    let chosen = match preference {
        HomeKitStreamPreference::Main => main.or(sub),
        HomeKitStreamPreference::Sub => sub.or(main),
        HomeKitStreamPreference::Auto => {
            if prefer_sub {
                sub.or(main)
            } else {
                match (main, sub) {
                    (Some(m), _) if m.codec.eq_ignore_ascii_case("h264") => Some(m),
                    (_, Some(s)) if s.codec.eq_ignore_ascii_case("h264") => Some(s),
                    (Some(m), _) => Some(m),
                    (None, Some(s)) => Some(s),
                    (None, None) => None,
                }
            }
        }
    };

    chosen.map_or_else(
        || StreamSelection {
            stream: match preference {
                HomeKitStreamPreference::Sub => StreamKind::Sub,
                HomeKitStreamPreference::Main => StreamKind::Main,
                HomeKitStreamPreference::Auto if prefer_sub => StreamKind::Sub,
                HomeKitStreamPreference::Auto => StreamKind::Main,
            },
            requires_transcode: false,
        },
        |cap| StreamSelection {
            stream: cap.stream,
            requires_transcode: cap.codec.eq_ignore_ascii_case("h265"),
        },
    )
}

struct PreparedSlot {
    session_id: LegacySessionId,
    owner_connection_id: u64,
    controller: LegacyRtpAddress,
    controller_video_srtp: LegacySrtpParameters,
    accessory_video_srtp: LegacySrtpParameters,
    accessory_audio_srtp: LegacySrtpParameters,
    video_ssrc: u32,
    audio_ssrc: u32,
    video_socket: UdpSocket,
    audio_socket: UdpSocket,
}

enum WorkerCommand {
    Suspend,
    Resume,
    Reconfigure {
        video: Option<LegacyReconfigureVideoParameters>,
        audio: Option<LegacyReconfigureAudioParameters>,
    },
    SetMuted(bool),
    Stop,
}

#[derive(Debug, Default)]
struct ActiveSlotMetrics {
    codec: Option<String>,
    resolution: Option<String>,
    audio_active: bool,
    transcoding: bool,
    last_error: Option<String>,
}

struct RunningSlot {
    session_id: LegacySessionId,
    owner_connection_id: u64,
    cmd_tx: Sender<WorkerCommand>,
    metrics: Arc<Mutex<ActiveSlotMetrics>>,
    worker: Option<JoinHandle<()>>,
}

enum SlotLifecycle {
    Idle,
    Prepared(PreparedSlot),
    Running(RunningSlot),
}

struct StreamSlot {
    active_flag: u8,
    last_setup_response: Vec<u8>,
    last_selected_request: Vec<u8>,
    lifecycle: SlotLifecycle,
}

impl Default for StreamSlot {
    fn default() -> Self {
        Self {
            active_flag: 1,
            last_setup_response: Vec::new(),
            last_selected_request: Vec::new(),
            lifecycle: SlotLifecycle::Idle,
        }
    }
}

impl StreamSlot {
    const fn status(&self) -> StreamingStatus {
        if self.active_flag == 0 {
            return StreamingStatus::Unavailable;
        }
        match self.lifecycle {
            SlotLifecycle::Idle => StreamingStatus::Available,
            SlotLifecycle::Prepared(_) | SlotLifecycle::Running(_) => StreamingStatus::InUse,
        }
    }

    fn clear_cached_tlv(&mut self) {
        self.last_setup_response.zeroize();
        self.last_setup_response.clear();
        self.last_selected_request.clear();
    }
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        self.clear_cached_tlv();
    }
}

struct ManagerInner {
    slots: [StreamSlot; STREAM_SLOT_COUNT],
    retired_workers: Vec<JoinHandle<()>>,
    options: MediaAccessoryOptions,
    microphone_muted: bool,
    last_error: Option<String>,
}

/// Manages legacy RTP/SRTP streaming sessions for one exported HomeKit camera.
pub struct MediaSlotManager {
    camera_ip: IpAddr,
    webrtc: WebRtc,
    inner: Arc<Mutex<ManagerInner>>,
    on_status_change: StatusChangeCallback,
}

impl MediaSlotManager {
    /// Creates a new two-slot legacy media manager bound to `camera_ip`.
    #[must_use]
    pub fn new(
        camera_ip: IpAddr,
        webrtc: WebRtc,
        options: MediaAccessoryOptions,
        on_status_change: StatusChangeCallback,
    ) -> Self {
        Self {
            camera_ip,
            webrtc,
            inner: Arc::new(Mutex::new(ManagerInner {
                slots: [StreamSlot::default(), StreamSlot::default()],
                retired_workers: Vec::new(),
                options,
                microphone_muted: false,
                last_error: None,
            })),
            on_status_change,
        }
    }

    /// Updates live stream preference and audio-enable options.
    pub fn update_options(&self, options: MediaAccessoryOptions) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.options = options;
    }

    /// Returns the current `StreamingStatus` for `slot_index` (`0` or `1`).
    #[must_use]
    pub fn streaming_status(&self, slot_index: usize) -> StreamingStatus {
        self.reap_finished_workers();
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .slots
            .get(slot_index)
            .map_or(StreamingStatus::Unavailable, StreamSlot::status)
    }

    /// Returns the `Active` characteristic value (`0` or `1`) for `slot_index`.
    #[must_use]
    pub fn active_flag(&self, slot_index: usize) -> u8 {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .slots
            .get(slot_index)
            .map_or(0, |slot| slot.active_flag)
    }

    /// Updates the `Active` characteristic value for `slot_index`.
    pub fn set_active_flag(&self, slot_index: usize, active: u8) {
        let stopped_worker = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(slot) = inner.slots.get_mut(slot_index) else {
                return;
            };
            slot.active_flag = u8::from(active != 0);
            if slot.active_flag == 0 {
                stop_slot_lifecycle(&mut slot.lifecycle)
            } else {
                None
            }
        };
        join_worker(stopped_worker);
        let status = self.streaming_status(slot_index);
        (self.on_status_change)(slot_index, status);
    }

    /// Returns the latest `SetupEndpoints` TLV8 bytes stored for `slot_index`.
    #[must_use]
    pub fn last_setup_endpoints(&self, slot_index: usize) -> Vec<u8> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .slots
            .get(slot_index)
            .map_or_else(Vec::new, |slot| slot.last_setup_response.clone())
    }

    /// Returns the latest `SelectedRTPStreamConfiguration` TLV8 bytes for `slot_index`.
    #[must_use]
    pub fn last_selected_stream(&self, slot_index: usize) -> Vec<u8> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .slots
            .get(slot_index)
            .map_or_else(Vec::new, |slot| slot.last_selected_request.clone())
    }

    /// Returns whether the microphone service is currently muted.
    #[must_use]
    pub fn is_microphone_muted(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .microphone_muted
    }

    /// Sets the microphone mute state and notifies active stream workers.
    pub fn set_microphone_muted(&self, muted: bool) {
        let senders: Vec<Sender<WorkerCommand>> = {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.microphone_muted = muted;
            inner
                .slots
                .iter()
                .filter_map(|slot| match &slot.lifecycle {
                    SlotLifecycle::Running(running) => Some(running.cmd_tx.clone()),
                    SlotLifecycle::Idle | SlotLifecycle::Prepared(_) => None,
                })
                .collect()
        };
        for tx in senders {
            let _ = tx.try_send(WorkerCommand::SetMuted(muted));
        }
    }

    /// Processes a controller write to `SetupEndpoints` on `slot_index`.
    ///
    /// Returns the TLV8 response payload suitable for HAP write-response (`r: true`).
    ///
    /// # Errors
    /// Returns an error if the TLV8 payload is malformed or `slot_index` is invalid.
    pub fn handle_setup_endpoints(
        &self,
        slot_index: usize,
        connection_id: u64,
        local_hap_ip: IpAddr,
        tlv8_bytes: &[u8],
    ) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(slot_index < STREAM_SLOT_COUNT, "invalid stream slot");
        self.reap_finished_workers();
        let req = decode_setup_endpoints(tlv8_bytes)
            .map_err(|error| anyhow::anyhow!("invalid SetupEndpoints TLV8: {error}"))?;

        let response = self.prepare_slot(slot_index, connection_id, local_hap_ip, req)?;
        let status = self.streaming_status(slot_index);
        (self.on_status_change)(slot_index, status);
        Ok(response)
    }

    fn prepare_slot(
        &self,
        slot_index: usize,
        connection_id: u64,
        local_hap_ip: IpAddr,
        req: SetupEndpointsRequest,
    ) -> anyhow::Result<Vec<u8>> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let slot_busy = inner.slots[slot_index].active_flag == 0
            || !matches!(inner.slots[slot_index].lifecycle, SlotLifecycle::Idle);
        if slot_busy {
            let busy = encode_setup_endpoints_status(req.session_id, SetupEndpointsStatus::Busy);
            inner.slots[slot_index].last_setup_response = busy.clone();
            return Ok(busy);
        }

        let (video_socket, video_port) = match bind_routed_udp_socket(local_hap_ip) {
            Ok(pair) => pair,
            Err(error) => {
                inner.last_error =
                    Some(format!("failed to bind HomeKit video UDP socket: {error}"));
                let err_resp =
                    encode_setup_endpoints_status(req.session_id, SetupEndpointsStatus::Error);
                inner.slots[slot_index].last_setup_response = err_resp.clone();
                return Ok(err_resp);
            }
        };
        let (audio_socket, audio_port) = match bind_routed_udp_socket(local_hap_ip) {
            Ok(pair) => pair,
            Err(error) => {
                inner.last_error =
                    Some(format!("failed to bind HomeKit audio UDP socket: {error}"));
                let err_resp =
                    encode_setup_endpoints_status(req.session_id, SetupEndpointsStatus::Error);
                inner.slots[slot_index].last_setup_response = err_resp.clone();
                return Ok(err_resp);
            }
        };
        let slot = &mut inner.slots[slot_index];

        let accessory_video_srtp = random_srtp_parameters()?;
        let accessory_audio_srtp = random_srtp_parameters()?;
        let video_ssrc = random_nonzero_u32()?;
        let audio_ssrc = random_nonzero_u32()?;

        let response = encode_setup_endpoints_response(&SetupEndpointsResponse {
            session_id: req.session_id,
            accessory: LegacyRtpAddress {
                ip: local_hap_ip,
                video_port,
                audio_port,
            },
            video_srtp: accessory_video_srtp.clone(),
            audio_srtp: accessory_audio_srtp.clone(),
            video_ssrc,
            audio_ssrc,
        });

        slot.last_setup_response = response.clone();
        slot.lifecycle = SlotLifecycle::Prepared(PreparedSlot {
            session_id: req.session_id,
            owner_connection_id: connection_id,
            controller: req.controller,
            controller_video_srtp: req.video_srtp,
            accessory_video_srtp,
            accessory_audio_srtp,
            video_ssrc,
            audio_ssrc,
            video_socket,
            audio_socket,
        });
        Ok(response)
    }

    /// Processes a controller write to `SelectedRTPStreamConfiguration` on `slot_index`.
    ///
    /// # Errors
    /// Returns an error if the TLV8 payload is malformed, the session ID does not
    /// match, or the requested transition is invalid for the current slot state.
    pub fn handle_selected_stream(
        &self,
        slot_index: usize,
        tlv8_bytes: &[u8],
    ) -> anyhow::Result<()> {
        anyhow::ensure!(slot_index < STREAM_SLOT_COUNT, "invalid stream slot");
        self.reap_finished_workers();
        let selected = decode_selected_stream(tlv8_bytes)
            .map_err(|error| anyhow::anyhow!("invalid SelectedRTPStreamConfiguration: {error}"))?;

        let (stopped_worker, status_changed) =
            self.apply_stream_command(slot_index, tlv8_bytes, selected)?;
        join_worker(stopped_worker);
        if status_changed {
            let status = self.streaming_status(slot_index);
            (self.on_status_change)(slot_index, status);
        }
        Ok(())
    }

    fn apply_stream_command(
        &self,
        slot_index: usize,
        raw_tlv8: &[u8],
        selected: SelectedStreamConfiguration,
    ) -> anyhow::Result<(Option<JoinHandle<()>>, bool)> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let options = inner.options;
        let muted = inner.microphone_muted;
        let slot = &mut inner.slots[slot_index];
        slot.last_selected_request = raw_tlv8.to_vec();

        match selected.command {
            LegacyStreamCommand::Start => {
                let video = selected
                    .video
                    .ok_or_else(|| anyhow::anyhow!("Start command missing video parameters"))?;
                anyhow::ensure!(
                    video.codec == 0,
                    "legacy HomeKit stream requires H.264 video"
                );
                let prepared = match std::mem::replace(&mut slot.lifecycle, SlotLifecycle::Idle) {
                    SlotLifecycle::Prepared(prepared)
                        if prepared.session_id == selected.session_id =>
                    {
                        prepared
                    }
                    other => {
                        slot.lifecycle = other;
                        anyhow::bail!("Start session_id does not match prepared slot");
                    }
                };
                let running = spawn_stream_worker(
                    slot_index,
                    self.camera_ip,
                    self.webrtc.clone(),
                    options,
                    muted,
                    prepared,
                    video,
                    selected.audio,
                    Arc::clone(&self.inner),
                    Arc::clone(&self.on_status_change),
                )?;
                slot.lifecycle = SlotLifecycle::Running(running);
                Ok((None, true))
            }
            LegacyStreamCommand::End => {
                let matches_id = match &slot.lifecycle {
                    SlotLifecycle::Prepared(prepared) => prepared.session_id == selected.session_id,
                    SlotLifecycle::Running(running) => running.session_id == selected.session_id,
                    SlotLifecycle::Idle => false,
                };
                if !matches_id {
                    return Ok((None, false));
                }
                let worker = stop_slot_lifecycle(&mut slot.lifecycle);
                slot.clear_cached_tlv();
                Ok((worker, true))
            }
            LegacyStreamCommand::Suspend => {
                send_running_command(slot, selected.session_id, WorkerCommand::Suspend)?;
                Ok((None, false))
            }
            LegacyStreamCommand::Resume => {
                send_running_command(slot, selected.session_id, WorkerCommand::Resume)?;
                Ok((None, false))
            }
            LegacyStreamCommand::Reconfigure => {
                if let Some(codec) = selected.reconfigure_video.as_ref().and_then(|v| v.codec) {
                    anyhow::ensure!(codec == 0, "legacy HomeKit stream requires H.264 video");
                }
                send_running_command(
                    slot,
                    selected.session_id,
                    WorkerCommand::Reconfigure {
                        video: selected.reconfigure_video,
                        audio: selected.reconfigure_audio,
                    },
                )?;
                Ok((None, false))
            }
        }
    }

    /// Terminates any prepared or active streams owned by `connection_id`.
    pub fn end_sessions_for_connection(&self, connection_id: u64) {
        let mut workers = Vec::new();
        let mut changed_slots = Vec::new();
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (index, slot) in inner.slots.iter_mut().enumerate() {
                let owned = match &slot.lifecycle {
                    SlotLifecycle::Prepared(p) => p.owner_connection_id == connection_id,
                    SlotLifecycle::Running(r) => r.owner_connection_id == connection_id,
                    SlotLifecycle::Idle => false,
                };
                if owned {
                    if let Some(worker) = stop_slot_lifecycle(&mut slot.lifecycle) {
                        workers.push(worker);
                    }
                    slot.clear_cached_tlv();
                    changed_slots.push(index);
                }
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
        for slot_index in changed_slots {
            let status = self.streaming_status(slot_index);
            (self.on_status_change)(slot_index, status);
        }
    }

    /// Stops all active streams and joins every worker thread cleanly.
    pub fn shutdown_all(&self) {
        let mut workers = Vec::new();
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for slot in &mut inner.slots {
                if let Some(worker) = stop_slot_lifecycle(&mut slot.lifecycle) {
                    workers.push(worker);
                }
                slot.clear_cached_tlv();
            }
            workers.append(&mut inner.retired_workers);
        }
        for worker in workers {
            let _ = worker.join();
        }
    }

    /// Returns an aggregated status snapshot across both streaming slots.
    #[must_use]
    pub fn snapshot(&self) -> MediaRuntimeSnapshot {
        self.reap_finished_workers();
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut snapshot = MediaRuntimeSnapshot {
            last_error: inner.last_error.clone(),
            ..MediaRuntimeSnapshot::default()
        };
        for slot in &inner.slots {
            if let SlotLifecycle::Running(running) = &slot.lifecycle {
                snapshot.active_streams += 1;
                let metrics = running
                    .metrics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if snapshot.negotiated_codec.is_none() {
                    snapshot.negotiated_codec.clone_from(&metrics.codec);
                }
                if snapshot.negotiated_resolution.is_none() {
                    snapshot
                        .negotiated_resolution
                        .clone_from(&metrics.resolution);
                }
                snapshot.audio_active |= metrics.audio_active;
                snapshot.transcoding |= metrics.transcoding;
                if snapshot.last_error.is_none() {
                    snapshot.last_error.clone_from(&metrics.last_error);
                }
            }
        }
        snapshot
    }

    fn reap_finished_workers(&self) {
        let mut workers = Vec::new();
        let mut changed_slots = Vec::new();
        {
            let mut inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut still_running = Vec::new();
            for handle in inner.retired_workers.drain(..) {
                if handle.is_finished() {
                    workers.push(handle);
                } else {
                    still_running.push(handle);
                }
            }
            inner.retired_workers = still_running;
            let mut finished_error = None;
            for (index, slot) in inner.slots.iter_mut().enumerate() {
                let finished = match &slot.lifecycle {
                    SlotLifecycle::Running(running) => {
                        running.worker.as_ref().is_some_and(JoinHandle::is_finished)
                    }
                    SlotLifecycle::Idle | SlotLifecycle::Prepared(_) => false,
                };
                if finished {
                    if let SlotLifecycle::Running(mut running) =
                        std::mem::replace(&mut slot.lifecycle, SlotLifecycle::Idle)
                    {
                        let slot_error = running
                            .metrics
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .last_error
                            .clone();
                        if let Some(err) = slot_error {
                            finished_error = Some(err);
                        }
                        if let Some(handle) = running.worker.take() {
                            workers.push(handle);
                        }
                    }
                    slot.clear_cached_tlv();
                    changed_slots.push(index);
                }
            }
            if let Some(err) = finished_error {
                inner.last_error = Some(err);
            }
        }
        for worker in workers {
            let _ = worker.join();
        }
        for slot_index in changed_slots {
            let status = self.streaming_status(slot_index);
            (self.on_status_change)(slot_index, status);
        }
    }
}

fn send_running_command(
    slot: &StreamSlot,
    session_id: LegacySessionId,
    command: WorkerCommand,
) -> anyhow::Result<()> {
    let SlotLifecycle::Running(running) = &slot.lifecycle else {
        anyhow::bail!("stream slot is not running");
    };
    anyhow::ensure!(
        running.session_id == session_id,
        "stream command session_id does not match active slot"
    );
    running
        .cmd_tx
        .try_send(command)
        .map_err(|_| anyhow::anyhow!("stream worker command queue is full or closed"))
}

fn stop_slot_lifecycle(lifecycle: &mut SlotLifecycle) -> Option<JoinHandle<()>> {
    match std::mem::replace(lifecycle, SlotLifecycle::Idle) {
        SlotLifecycle::Idle | SlotLifecycle::Prepared(_) => None,
        SlotLifecycle::Running(mut running) => {
            let _ = running.cmd_tx.try_send(WorkerCommand::Stop);
            running.worker.take()
        }
    }
}

fn join_worker(worker: Option<JoinHandle<()>>) {
    if let Some(handle) = worker {
        let _ = handle.join();
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal stream worker helper passes explicit slot parameters and handles"
)]
fn spawn_stream_worker(
    slot_index: usize,
    camera_ip: IpAddr,
    webrtc: WebRtc,
    options: MediaAccessoryOptions,
    initial_muted: bool,
    prepared: PreparedSlot,
    video_params: LegacyVideoParameters,
    audio_params: Option<LegacyAudioParameters>,
    manager_inner: Arc<Mutex<ManagerInner>>,
    on_status_change: StatusChangeCallback,
) -> anyhow::Result<RunningSlot> {
    let session_id = prepared.session_id;
    let owner_connection_id = prepared.owner_connection_id;
    let (cmd_tx, cmd_rx) = bounded(SESSION_CMD_CAPACITY);
    let metrics = Arc::new(Mutex::new(ActiveSlotMetrics {
        codec: Some("h264".to_owned()),
        resolution: Some(format_resolution(&video_params)),
        audio_active: false,
        transcoding: false,
        last_error: None,
    }));
    let worker_metrics = Arc::clone(&metrics);
    let worker = thread::Builder::new()
        .name(format!("homekit-rtp-s{slot_index}"))
        .spawn(move || {
            run_stream_worker(
                slot_index,
                camera_ip,
                webrtc,
                options,
                initial_muted,
                prepared,
                video_params,
                audio_params,
                cmd_rx,
                worker_metrics,
            );
            clear_finished_slot(slot_index, session_id, &manager_inner, &on_status_change);
        })?;
    Ok(RunningSlot {
        session_id,
        owner_connection_id,
        cmd_tx,
        metrics,
        worker: Some(worker),
    })
}

fn clear_finished_slot(
    slot_index: usize,
    session_id: LegacySessionId,
    manager_inner: &Arc<Mutex<ManagerInner>>,
    on_status_change: &StatusChangeCallback,
) {
    let mut notify_status = None;
    {
        let mut inner = manager_inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches_session = inner.slots.get(slot_index).is_some_and(|slot| {
            matches!(&slot.lifecycle, SlotLifecycle::Running(r) if r.session_id == session_id)
        });
        if matches_session {
            let active_flag = inner.slots[slot_index].active_flag;
            let finished =
                std::mem::replace(&mut inner.slots[slot_index].lifecycle, SlotLifecycle::Idle);
            inner.slots[slot_index].clear_cached_tlv();
            if let SlotLifecycle::Running(mut running) = finished {
                let slot_error = running
                    .metrics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .last_error
                    .clone();
                if let Some(err) = slot_error {
                    inner.last_error = Some(err);
                }
                if let Some(handle) = running.worker.take() {
                    inner.retired_workers.push(handle);
                }
            }
            notify_status = Some(if active_flag == 0 {
                StreamingStatus::Unavailable
            } else {
                StreamingStatus::Available
            });
        }
    }
    if let Some(status) = notify_status {
        on_status_change(slot_index, status);
    }
}

struct VideoWorkerState {
    slot_index: usize,
    camera_ip: IpAddr,
    webrtc: WebRtc,
    options: MediaAccessoryOptions,
    controller_video_addr: SocketAddr,
    controller_audio_addr: SocketAddr,
    video_socket: UdpSocket,
    video_ssrc: u32,
    audio_ssrc: u32,
    video_params: LegacyVideoParameters,
    audio_params: Option<LegacyAudioParameters>,
    accessory_audio_srtp: LegacySrtpParameters,
    video_srtp: SrtpSession,
    video_srtcp_out: SrtcpSession,
    video_srtcp_in: SrtcpSession,
    packetizer: H264Packetizer,
    pts_clock: VideoPtsClock,
    selection: StreamSelection,
    video_sub: VideoSubscription,
    audio_worker: Option<AudioWorkerHandle>,
    audio_socket: Option<UdpSocket>,
    muted: bool,
    suspended: bool,
    sent_first_keyframe: bool,
    sent_initial_rtcp_sr: bool,
    last_rtcp_sr_sent: Instant,
    last_rtcp_activity: Instant,
    last_video_rtp_ts: u32,
    metrics: Arc<Mutex<ActiveSlotMetrics>>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal stream worker helper passes explicit slot parameters and handles"
)]
fn run_stream_worker(
    slot_index: usize,
    camera_ip: IpAddr,
    webrtc: WebRtc,
    options: MediaAccessoryOptions,
    initial_muted: bool,
    prepared: PreparedSlot,
    video_params: LegacyVideoParameters,
    audio_params: Option<LegacyAudioParameters>,
    cmd_rx: Receiver<WorkerCommand>,
    metrics: Arc<Mutex<ActiveSlotMetrics>>,
) {
    let Ok(mut state) = init_video_worker_state(
        slot_index,
        camera_ip,
        webrtc,
        options,
        initial_muted,
        prepared,
        video_params,
        audio_params,
        metrics,
    ) else {
        return;
    };

    if let Some(initial_keyframe) = state.video_sub.take_initial_keyframe()
        && !state.handle_video_frame(&initial_keyframe)
    {
        return;
    }

    loop {
        if !state.poll_commands(&cmd_rx) {
            break;
        }
        if !state.video_sub.is_current() {
            tracing::debug!(%camera_ip, "HomeKit video subscription invalidated by privacy or camera reset");
            break;
        }
        if !state.poll_inbound_rtcp() {
            break;
        }
        if !state.suspended && state.last_rtcp_activity.elapsed() >= RTCP_IDLE_TIMEOUT {
            tracing::debug!(%camera_ip, "HomeKit RTP stream timed out after 30s without RTCP activity");
            break;
        }

        if state.suspended {
            match cmd_rx.recv_timeout(VIDEO_LOOP_POLL_INTERVAL) {
                Ok(cmd) => {
                    if !state.apply_command(cmd) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            continue;
        }

        match state.video_sub.rx.recv_timeout(VIDEO_LOOP_POLL_INTERVAL) {
            Ok(frame) => {
                if !state.handle_video_frame(&frame) {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        state.maybe_send_periodic_rtcp_sr();
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal stream worker helper passes explicit slot parameters and handles"
)]
fn init_video_worker_state(
    slot_index: usize,
    camera_ip: IpAddr,
    webrtc: WebRtc,
    options: MediaAccessoryOptions,
    initial_muted: bool,
    prepared: PreparedSlot,
    video_params: LegacyVideoParameters,
    audio_params: Option<LegacyAudioParameters>,
    metrics: Arc<Mutex<ActiveSlotMetrics>>,
) -> anyhow::Result<VideoWorkerState> {
    let sources = webrtc.live_video_sources(camera_ip);
    let selection = select_video_source(
        &sources,
        options.stream_preference,
        video_params.width,
        audio_params.as_ref().map(|a| a.packet_time_ms),
    );
    let publisher = webrtc.live();
    let Some(video_sub) = publisher.subscribe_video(Source {
        camera_ip,
        stream: selection.stream,
    }) else {
        set_metric_error(&metrics, "camera privacy is active or stream unavailable");
        anyhow::bail!("unable to subscribe to camera video source");
    };

    let video_srtp = SrtpSession::new(
        &prepared.accessory_video_srtp.master_key,
        &prepared.accessory_video_srtp.master_salt,
    )
    .map_err(|error| anyhow::anyhow!("video SRTP setup failed: {error}"))?;
    let video_srtcp_out = SrtcpSession::new(
        &prepared.accessory_video_srtp.master_key,
        &prepared.accessory_video_srtp.master_salt,
    )
    .map_err(|error| anyhow::anyhow!("video outbound SRTCP setup failed: {error}"))?;
    let video_srtcp_in = SrtcpSession::new(
        &prepared.controller_video_srtp.master_key,
        &prepared.controller_video_srtp.master_salt,
    )
    .map_err(|error| anyhow::anyhow!("video inbound SRTCP setup failed: {error}"))?;

    let initial_seq = random_u16().unwrap_or(1);
    let initial_ts = random_nonzero_u32().unwrap_or(90_000);
    let max_mtu = video_params.maximum_mtu.unwrap_or(DEFAULT_MAX_MTU);
    let packetizer = H264Packetizer::from_max_mtu(
        video_params.payload_type,
        prepared.video_ssrc,
        initial_seq,
        max_mtu,
    );
    let controller_video_addr =
        SocketAddr::new(prepared.controller.ip, prepared.controller.video_port);
    let controller_audio_addr =
        SocketAddr::new(prepared.controller.ip, prepared.controller.audio_port);
    let now = Instant::now();

    let mut state = VideoWorkerState {
        slot_index,
        camera_ip,
        webrtc,
        options,
        controller_video_addr,
        controller_audio_addr,
        video_socket: prepared.video_socket,
        video_ssrc: prepared.video_ssrc,
        audio_ssrc: prepared.audio_ssrc,
        video_params,
        audio_params,
        accessory_audio_srtp: prepared.accessory_audio_srtp,
        video_srtp,
        video_srtcp_out,
        video_srtcp_in,
        packetizer,
        pts_clock: VideoPtsClock::new(initial_ts),
        selection,
        video_sub,
        audio_worker: None,
        audio_socket: Some(prepared.audio_socket),
        muted: initial_muted,
        suspended: false,
        sent_first_keyframe: false,
        sent_initial_rtcp_sr: false,
        last_rtcp_sr_sent: now,
        last_rtcp_activity: now,
        last_video_rtp_ts: initial_ts,
        metrics,
    };

    if state.options.audio_enabled
        && let Some(audio) = state.audio_params.clone()
    {
        state.start_audio_worker(audio);
    }

    Ok(state)
}

impl VideoWorkerState {
    fn start_audio_worker(&mut self, audio: LegacyAudioParameters) {
        if audio.codec != LegacyAudioCodec::Opus {
            tracing::debug!(
                codec = ?audio.codec,
                "skipping unsupported non-Opus HomeKit audio stream"
            );
            return;
        }
        let Some(socket) = self.audio_socket.as_ref().and_then(|s| s.try_clone().ok()) else {
            return;
        };
        let publisher = self.webrtc.live();
        let source = Source {
            camera_ip: self.camera_ip,
            stream: self.selection.stream,
        };
        self.audio_worker = AudioWorkerHandle::start(
            self.slot_index,
            publisher,
            source,
            socket,
            self.controller_audio_addr,
            self.accessory_audio_srtp.clone(),
            self.audio_ssrc,
            audio,
            self.muted,
            Arc::clone(&self.metrics),
        );
        if self.suspended
            && let Some(worker) = &self.audio_worker
        {
            worker.set_paused(true);
        }
    }

    fn poll_commands(&mut self, cmd_rx: &Receiver<WorkerCommand>) -> bool {
        for _ in 0..SESSION_CMD_CAPACITY {
            match cmd_rx.try_recv() {
                Ok(cmd) => {
                    if !self.apply_command(cmd) {
                        return false;
                    }
                }
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
        true
    }

    fn apply_command(&mut self, cmd: WorkerCommand) -> bool {
        match cmd {
            WorkerCommand::Stop => false,
            WorkerCommand::Suspend => {
                self.suspended = true;
                if let Some(audio) = &self.audio_worker {
                    audio.set_paused(true);
                }
                true
            }
            WorkerCommand::Resume => {
                self.suspended = false;
                self.sent_first_keyframe = false;
                self.last_rtcp_activity = Instant::now();
                if let Some(audio) = &self.audio_worker {
                    audio.set_paused(false);
                }
                if let Some(fresh_sub) = self.webrtc.live().subscribe_video(Source {
                    camera_ip: self.camera_ip,
                    stream: self.selection.stream,
                }) {
                    self.video_sub = fresh_sub;
                    if let Some(kf) = self.video_sub.take_initial_keyframe()
                        && !self.handle_video_frame(&kf)
                    {
                        return false;
                    }
                }
                true
            }
            WorkerCommand::Reconfigure { video, audio } => {
                self.handle_reconfigure(video, audio);
                true
            }
            WorkerCommand::SetMuted(muted) => {
                self.muted = muted;
                if let Some(audio) = &self.audio_worker {
                    audio.set_muted(muted);
                }
                true
            }
        }
    }

    fn handle_reconfigure(
        &mut self,
        video: Option<LegacyReconfigureVideoParameters>,
        audio: Option<LegacyReconfigureAudioParameters>,
    ) {
        if let Some(video_patch) = video {
            let mut next_video = self.video_params.clone();
            video_patch.apply_to(&mut next_video);
            let mtu_changed = next_video.maximum_mtu != self.video_params.maximum_mtu
                || next_video.payload_type != self.video_params.payload_type;
            let dims_changed = next_video.width != self.video_params.width
                || next_video.height != self.video_params.height
                || next_video.frame_rate != self.video_params.frame_rate
                || next_video.maximum_bitrate_kbps != self.video_params.maximum_bitrate_kbps;
            self.video_params = next_video;
            if mtu_changed {
                let max_mtu = self.video_params.maximum_mtu.unwrap_or(DEFAULT_MAX_MTU);
                self.packetizer
                    .update_transport(self.video_params.payload_type, max_mtu);
            }
            if dims_changed {
                let mut m = self
                    .metrics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                m.resolution = Some(format_resolution(&self.video_params));
            }
        }

        let mut audio_changed = false;
        if let Some(audio_patch) = audio
            && let Some(existing_audio) = self.audio_params.as_mut()
        {
            let previous = existing_audio.clone();
            audio_patch.apply_to(existing_audio);
            audio_changed = *existing_audio != previous;
        }

        let mut stream_switched = false;
        let sources = self.webrtc.live_video_sources(self.camera_ip);
        let next_selection = select_video_source(
            &sources,
            self.options.stream_preference,
            self.video_params.width,
            self.audio_params.as_ref().map(|a| a.packet_time_ms),
        );
        if next_selection.stream != self.selection.stream
            && let Some(fresh_sub) = self.webrtc.live().subscribe_video(Source {
                camera_ip: self.camera_ip,
                stream: next_selection.stream,
            })
        {
            self.selection = next_selection;
            self.video_sub = fresh_sub;
            self.pts_clock.reanchor();
            self.sent_first_keyframe = false;
            stream_switched = true;
        }

        if audio_changed || stream_switched {
            self.audio_worker = None;
            if self.options.audio_enabled
                && let Some(audio) = self.audio_params.clone()
            {
                self.start_audio_worker(audio);
            }
        }
    }

    fn handle_video_frame(&mut self, frame: &LiveVideoFrame) -> bool {
        if !frame.is_permitted() || !self.video_sub.is_current() {
            return false;
        }
        if !self.sent_first_keyframe && !frame.is_keyframe {
            return true;
        }

        match frame.codec {
            VideoCodec::H264 => {
                let rtp_ts = self
                    .pts_clock
                    .next_timestamp(frame.timestamp, frame.received_at);
                self.send_h264_avcc(&frame.avcc, rtp_ts, frame.is_keyframe)
            }
            VideoCodec::H265 => {
                // KeepPeek has zero FFmpeg dependencies; legacy HAP RTP requires native H.264.
                set_metric_error(
                    &self.metrics,
                    "H.265 stream is not supported by legacy HAP RTP; configure an H.264 stream or use Auto stream preference",
                );
                false
            }
        }
    }

    fn send_h264_avcc(&mut self, avcc: &[u8], rtp_ts: u32, is_keyframe: bool) -> bool {
        let mut packets = Vec::new();
        if self
            .packetizer
            .packetize_avcc(avcc, rtp_ts, &mut packets)
            .is_err()
        {
            return true;
        }
        self.emit_video_packets(packets, rtp_ts, is_keyframe)
    }

    fn emit_video_packets(
        &mut self,
        packets: Vec<Vec<u8>>,
        rtp_ts: u32,
        is_keyframe: bool,
    ) -> bool {
        if packets.is_empty() {
            return true;
        }
        for mut packet in packets {
            if self.video_srtp.protect(&mut packet).is_err() {
                return false;
            }
            let _ = self
                .video_socket
                .send_to(&packet, self.controller_video_addr);
        }
        self.last_video_rtp_ts = rtp_ts;
        if is_keyframe {
            self.sent_first_keyframe = true;
        }
        if !self.sent_initial_rtcp_sr {
            self.send_video_rtcp_sr();
            self.sent_initial_rtcp_sr = true;
        }
        true
    }

    fn maybe_send_periodic_rtcp_sr(&mut self) {
        if !self.sent_initial_rtcp_sr {
            return;
        }
        let interval = rtcp_interval(self.video_params.rtcp_interval_seconds);
        if self.last_rtcp_sr_sent.elapsed() >= interval {
            self.send_video_rtcp_sr();
        }
    }

    fn send_video_rtcp_sr(&mut self) {
        let (unix_secs, subsec_nanos) = current_unix_ntp_parts();
        let mut sr = build_rtcp_sr(
            self.video_ssrc,
            unix_secs,
            subsec_nanos,
            self.last_video_rtp_ts,
            self.packetizer.packets_sent(),
            self.packetizer.octets_sent(),
        );
        if self.video_srtcp_out.protect(&mut sr).is_ok() {
            let _ = self.video_socket.send_to(&sr, self.controller_video_addr);
            self.last_rtcp_sr_sent = Instant::now();
        }
    }

    fn poll_inbound_rtcp(&mut self) -> bool {
        let mut buf = [0_u8; MAX_RTCP_PACKET_BYTES];
        for _ in 0..MAX_INBOUND_RTCP_PACKETS_PER_TICK {
            match self.video_socket.recv_from(&mut buf) {
                Ok((len, _)) => {
                    let mut packet = buf[..len].to_vec();
                    if self.video_srtcp_in.unprotect(&mut packet).is_err() {
                        continue;
                    }
                    if let Ok(summary) = parse_rtcp_packet(&packet) {
                        self.last_rtcp_activity = Instant::now();
                        if summary.has_bye {
                            return false;
                        }
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(_) => break,
            }
        }
        true
    }
}

struct AudioWorkerHandle {
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioWorkerHandle {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal stream worker helper passes explicit slot parameters and handles"
    )]
    fn start(
        slot_index: usize,
        publisher: Publisher,
        source: Source,
        audio_socket: UdpSocket,
        controller_audio_addr: SocketAddr,
        accessory_audio_srtp: LegacySrtpParameters,
        audio_ssrc: u32,
        audio_params: LegacyAudioParameters,
        initial_muted: bool,
        metrics: Arc<Mutex<ActiveSlotMetrics>>,
    ) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let paused = Arc::new(AtomicBool::new(false));
        let muted = Arc::new(AtomicBool::new(initial_muted));

        let w_stop = Arc::clone(&stop);
        let w_paused = Arc::clone(&paused);
        let w_muted = Arc::clone(&muted);
        let thread = thread::Builder::new()
            .name(format!("homekit-aud-s{slot_index}"))
            .spawn(move || {
                run_audio_worker(
                    publisher,
                    source,
                    audio_socket,
                    controller_audio_addr,
                    accessory_audio_srtp,
                    audio_ssrc,
                    audio_params,
                    w_stop,
                    w_paused,
                    w_muted,
                    metrics,
                );
            })
            .ok()?;

        Some(Self {
            stop,
            paused,
            muted,
            thread: Some(thread),
        })
    }

    fn set_paused(&self, value: bool) {
        self.paused.store(value, Ordering::Release);
    }

    fn set_muted(&self, value: bool) {
        self.muted.store(value, Ordering::Release);
    }
}

impl Drop for AudioWorkerHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal stream worker helper passes explicit slot parameters and handles"
)]
fn run_audio_worker(
    publisher: Publisher,
    source: Source,
    audio_socket: UdpSocket,
    controller_audio_addr: SocketAddr,
    accessory_audio_srtp: LegacySrtpParameters,
    audio_ssrc: u32,
    audio_params: LegacyAudioParameters,
    stop: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    muted: Arc<AtomicBool>,
    metrics: Arc<Mutex<ActiveSlotMetrics>>,
) {
    if audio_params.codec != LegacyAudioCodec::Opus {
        tracing::debug!(
            codec = ?audio_params.codec,
            "skipping unsupported non-Opus HomeKit audio stream"
        );
        return;
    }
    let Some(audio_sub) = publisher.subscribe_audio(source) else {
        return;
    };
    let packet_time_ms = match audio_params.packet_time_ms {
        20 | 40 | 60 => audio_params.packet_time_ms,
        _ => 20,
    };
    let Ok(mut packetizer) = OpusRtpPacketizer::new(
        audio_params.payload_type,
        audio_ssrc,
        random_u16().unwrap_or(1),
        random_nonzero_u32().unwrap_or(16_000),
        audio_params.sample_rate.hz(),
        packet_time_ms,
    ) else {
        return;
    };
    let Ok(mut srtp) = SrtpSession::new(
        &accessory_audio_srtp.master_key,
        &accessory_audio_srtp.master_salt,
    ) else {
        return;
    };
    let Ok(mut srtcp) = SrtcpSession::new(
        &accessory_audio_srtp.master_key,
        &accessory_audio_srtp.master_salt,
    ) else {
        return;
    };

    let output_cfg = OutputAudioConfig::homekit_opus(
        audio_params.sample_rate.hz(),
        audio_params.maximum_bitrate_kbps,
    );
    let mut transcoder: Option<(AudioCodec, u32, u8, AudioTranscoder)> = None;
    let mut opus_packets: Vec<Vec<u8>> = Vec::with_capacity(8);
    let mut sent_initial_sr = false;
    let mut last_sr = Instant::now();
    let sr_interval = rtcp_interval(audio_params.rtcp_interval_seconds);

    while !stop.load(Ordering::Acquire) {
        if !audio_sub.is_current() {
            break;
        }
        drain_inbound_audio_rtcp(&audio_socket);

        match audio_sub.rx.recv_timeout(AUDIO_LOOP_POLL_INTERVAL) {
            Ok(frame) => {
                if paused.load(Ordering::Acquire) || muted.load(Ordering::Acquire) {
                    continue;
                }
                let needs_init = match &transcoder {
                    Some((codec, rate, channels, _)) => {
                        *codec != frame.codec
                            || *rate != frame.sample_rate_hz
                            || *channels != frame.channel_count
                    }
                    None => true,
                };
                if needs_init {
                    let input_cfg = InputAudioConfig {
                        codec: map_audio_codec(frame.codec),
                        sample_rate_hz: frame.sample_rate_hz,
                        channels: frame.channel_count.clamp(1, 2),
                        aac_specific_config: None,
                    };
                    match AudioTranscoder::new(input_cfg, output_cfg) {
                        Ok(pipeline) => {
                            transcoder = Some((
                                frame.codec,
                                frame.sample_rate_hz,
                                frame.channel_count,
                                pipeline,
                            ));
                            set_metric_audio_active(&metrics, true);
                        }
                        Err(error) => {
                            tracing::debug!(
                                %error,
                                codec = ?frame.codec,
                                sample_rate_hz = frame.sample_rate_hz,
                                channels = frame.channel_count,
                                "unable to initialize pure-Rust HomeKit audio transcoder"
                            );
                            transcoder = None;
                            continue;
                        }
                    }
                }
                if let Some((_, _, _, pipeline)) = &mut transcoder {
                    opus_packets.clear();
                    if let Err(error) = pipeline.transcode_into(&frame.data, &mut opus_packets) {
                        tracing::debug!(%error, "skipping undecodable HomeKit audio frame");
                        continue;
                    }
                    for opus_pkt in &opus_packets {
                        if let Ok(Some(mut rtp)) = packetizer.push_frame_20ms(opus_pkt)
                            && srtp.protect(&mut rtp).is_ok()
                        {
                            let _ = audio_socket.send_to(&rtp, controller_audio_addr);
                            if !sent_initial_sr {
                                send_audio_rtcp_sr(
                                    &audio_socket,
                                    controller_audio_addr,
                                    audio_ssrc,
                                    &packetizer,
                                    &mut srtcp,
                                );
                                sent_initial_sr = true;
                                last_sr = Instant::now();
                            }
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if sent_initial_sr && last_sr.elapsed() >= sr_interval {
            send_audio_rtcp_sr(
                &audio_socket,
                controller_audio_addr,
                audio_ssrc,
                &packetizer,
                &mut srtcp,
            );
            last_sr = Instant::now();
        }
    }

    set_metric_audio_active(&metrics, false);
}

const fn map_audio_codec(codec: AudioCodec) -> InputCodec {
    match codec {
        AudioCodec::Aac => InputCodec::AacLc,
        AudioCodec::G711Alaw => InputCodec::G711Alaw,
        AudioCodec::G711Ulaw => InputCodec::G711Ulaw,
        AudioCodec::PcmS16Le => InputCodec::PcmS16Le,
    }
}

fn send_audio_rtcp_sr(
    audio_socket: &UdpSocket,
    controller_audio_addr: SocketAddr,
    audio_ssrc: u32,
    packetizer: &OpusRtpPacketizer,
    srtcp: &mut SrtcpSession,
) {
    let (secs, nanos) = current_unix_ntp_parts();
    let mut sr = build_rtcp_sr(
        audio_ssrc,
        secs,
        nanos,
        packetizer.next_timestamp(),
        packetizer.packets_sent(),
        packetizer.octets_sent(),
    );
    if srtcp.protect(&mut sr).is_ok() {
        let _ = audio_socket.send_to(&sr, controller_audio_addr);
    }
}

fn drain_inbound_audio_rtcp(audio_socket: &UdpSocket) {
    let mut buf = [0_u8; MAX_RTCP_PACKET_BYTES];
    for _ in 0..MAX_INBOUND_RTCP_PACKETS_PER_TICK {
        match audio_socket.recv_from(&mut buf) {
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::WouldBlock => break,
            Err(_) => break,
        }
    }
}

struct VideoPtsClock {
    base_rtp_ts: u32,
    anchor_source_ts: Option<Duration>,
    anchor_wall: Option<Instant>,
    last_rtp_ts: Option<u32>,
}

impl VideoPtsClock {
    const fn new(base_rtp_ts: u32) -> Self {
        Self {
            base_rtp_ts,
            anchor_source_ts: None,
            anchor_wall: None,
            last_rtp_ts: None,
        }
    }

    const fn reanchor(&mut self) {
        if let Some(last) = self.last_rtp_ts {
            self.base_rtp_ts = last.wrapping_add(1);
        }
        self.anchor_source_ts = None;
        self.anchor_wall = None;
    }

    fn next_timestamp(&mut self, source_ts: Option<Duration>, received_at: Instant) -> u32 {
        self.next_timestamp_with_min_step(source_ts, received_at, 1)
    }

    fn next_timestamp_with_min_step(
        &mut self,
        source_ts: Option<Duration>,
        received_at: Instant,
        min_step_ticks: u32,
    ) -> u32 {
        let min_step = min_step_ticks.max(1);
        let delta = if let Some(ts) = source_ts {
            let anchor = *self.anchor_source_ts.get_or_insert(ts);
            ts.saturating_sub(anchor)
        } else {
            let anchor = *self.anchor_wall.get_or_insert(received_at);
            received_at.saturating_duration_since(anchor)
        };
        let ticks = ((delta.as_nanos() * u128::from(VIDEO_CLOCK_RATE_HZ)) / 1_000_000_000) as u32;
        let candidate = self.base_rtp_ts.wrapping_add(ticks);
        let rtp_ts = self.last_rtp_ts.map_or(candidate, |prev| {
            let diff = candidate.wrapping_sub(prev) as i32;
            if diff <= 0 || (diff as u32) < min_step {
                prev.wrapping_add(min_step)
            } else {
                candidate
            }
        });
        self.last_rtp_ts = Some(rtp_ts);
        rtp_ts
    }
}

fn bind_routed_udp_socket(local_ip: IpAddr) -> anyhow::Result<(UdpSocket, u16)> {
    let domain = match local_ip {
        IpAddr::V4(_) => Domain::IPV4,
        IpAddr::V6(_) => Domain::IPV6,
    };
    let socket = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = socket.set_send_buffer_size(UDP_SEND_BUFFER_BYTES);
    socket.bind(&SocketAddr::new(local_ip, 0).into())?;
    socket.set_nonblocking(true)?;
    let std_socket: UdpSocket = socket.into();
    let port = std_socket.local_addr()?.port();
    Ok((std_socket, port))
}

fn random_srtp_parameters() -> anyhow::Result<LegacySrtpParameters> {
    let rng = SystemRandom::new();
    let mut master_key = [0_u8; 16];
    let mut master_salt = [0_u8; 14];
    rng.fill(&mut master_key)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed for SRTP master key"))?;
    rng.fill(&mut master_salt)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed for SRTP master salt"))?;
    Ok(LegacySrtpParameters {
        master_key,
        master_salt,
    })
}

fn random_nonzero_u32() -> anyhow::Result<u32> {
    let rng = SystemRandom::new();
    let mut bytes = [0_u8; 4];
    rng.fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed for SSRC"))?;
    let value = u32::from_be_bytes(bytes);
    Ok(if value == 0 { 1 } else { value })
}

fn random_u16() -> anyhow::Result<u16> {
    let rng = SystemRandom::new();
    let mut bytes = [0_u8; 2];
    rng.fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("CSPRNG failed for RTP sequence"))?;
    Ok(u16::from_be_bytes(bytes))
}

fn rtcp_interval(seconds: f32) -> Duration {
    if !seconds.is_finite() || seconds <= 0.0 {
        return Duration::from_secs(5);
    }
    Duration::from_secs_f32(seconds).clamp(MIN_RTCP_INTERVAL, MAX_RTCP_INTERVAL)
}

fn current_unix_ntp_parts() -> (u64, u32) {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    (elapsed.as_secs(), elapsed.subsec_nanos())
}

fn format_resolution(video: &LegacyVideoParameters) -> String {
    format!("{}x{}@{}", video.width, video.height, video.frame_rate)
}

fn set_metric_audio_active(metrics: &Arc<Mutex<ActiveSlotMetrics>>, active: bool) {
    metrics
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .audio_active = active;
}

fn set_metric_error(metrics: &Arc<Mutex<ActiveSlotMetrics>>, message: &str) {
    metrics
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .last_error = Some(message.to_owned());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(stream: StreamKind, codec: &'static str) -> LiveVideoSourceCapability {
        LiveVideoSourceCapability {
            stream,
            codec,
            width: if stream == StreamKind::Main {
                1920
            } else {
                640
            },
            height: if stream == StreamKind::Main {
                1080
            } else {
                360
            },
            decoder_config: Vec::new(),
        }
    }

    #[test]
    fn smart_stream_selection_honors_watch_lte_hints_and_zero_transcode_auto() {
        let hevc_main_h264_sub = vec![cap(StreamKind::Main, "h265"), cap(StreamKind::Sub, "h264")];
        let h264_both = vec![cap(StreamKind::Main, "h264"), cap(StreamKind::Sub, "h264")];
        let hevc_only = vec![cap(StreamKind::Main, "h265")];

        // Auto on LAN picks native H.264 Sub over H.265 Main to avoid transcoding.
        assert_eq!(
            select_video_source(
                &hevc_main_h264_sub,
                HomeKitStreamPreference::Auto,
                1280,
                Some(20)
            ),
            StreamSelection {
                stream: StreamKind::Sub,
                requires_transcode: false,
            }
        );

        // Explicit Main picks Main even when H.265 -> engages transcode.
        assert_eq!(
            select_video_source(
                &hevc_main_h264_sub,
                HomeKitStreamPreference::Main,
                1280,
                Some(20)
            ),
            StreamSelection {
                stream: StreamKind::Main,
                requires_transcode: true,
            }
        );

        // Apple Watch (< 640px) prefers Sub even when Main is H.264.
        assert_eq!(
            select_video_source(&h264_both, HomeKitStreamPreference::Auto, 320, Some(20)),
            StreamSelection {
                stream: StreamKind::Sub,
                requires_transcode: false,
            }
        );

        // LTE/remote (60ms Opus bundling) prefers Sub.
        assert_eq!(
            select_video_source(&h264_both, HomeKitStreamPreference::Auto, 1280, Some(60)),
            StreamSelection {
                stream: StreamKind::Sub,
                requires_transcode: false,
            }
        );

        // LAN with both H.264 prefers Main.
        assert_eq!(
            select_video_source(&h264_both, HomeKitStreamPreference::Auto, 1280, Some(20)),
            StreamSelection {
                stream: StreamKind::Main,
                requires_transcode: false,
            }
        );

        // H.265-only camera triggers transcode.
        assert_eq!(
            select_video_source(&hevc_only, HomeKitStreamPreference::Auto, 1280, Some(20)),
            StreamSelection {
                stream: StreamKind::Main,
                requires_transcode: true,
            }
        );
    }

    #[test]
    fn pts_clock_is_monotonic_at_90khz() {
        let mut clock = VideoPtsClock::new(1000);
        let now = Instant::now();
        let t0 = clock.next_timestamp(Some(Duration::from_millis(0)), now);
        let t1 = clock.next_timestamp(Some(Duration::from_millis(33)), now);
        let t2 = clock.next_timestamp(Some(Duration::from_millis(33)), now);
        assert_eq!(t0, 1000);
        assert_eq!(t1, 1000 + 2970);
        assert_eq!(t2, t1 + 1);
    }

    #[test]
    fn pts_clock_guards_backwards_source_ts_stream_switch_and_burst_spacing() {
        let now = Instant::now();
        let mut clock = VideoPtsClock::new(u32::MAX - 2_000);

        let a0 = clock.next_timestamp(Some(Duration::from_millis(1_000)), now);
        let a1 = clock.next_timestamp(Some(Duration::from_millis(1_100)), now);
        // Backwards source_ts (1050ms < 1100ms) must never move RTP timestamp backwards,
        // even across u32 wraparound.
        let a2 = clock.next_timestamp(Some(Duration::from_millis(1_050)), now);
        assert!((a1.wrapping_sub(a0) as i32) > 0);
        assert_eq!(a2, a1.wrapping_add(1));

        // Re-anchoring for a Main <-> Sub stream switch with a smaller source epoch
        // must remain strictly monotonic.
        clock.reanchor();
        let b0 = clock.next_timestamp(Some(Duration::from_millis(10)), now);
        let b1 = clock.next_timestamp(Some(Duration::from_millis(43)), now);
        assert!((b0.wrapping_sub(a2) as i32) > 0);
        assert!((b1.wrapping_sub(b0) as i32) >= 2_900);

        // Draining multiple transcoded AUs in one burst steps by at least 90_000 / 30 = 3000 ticks.
        let mut burst_clock = VideoPtsClock::new(10_000);
        let f0 = burst_clock.next_timestamp_with_min_step(None, now, 3_000);
        let f1 = burst_clock.next_timestamp_with_min_step(None, now, 3_000);
        let f2 = burst_clock.next_timestamp_with_min_step(None, now, 3_000);
        assert_eq!(f0, 10_000);
        assert_eq!(f1, 13_000);
        assert_eq!(f2, 16_000);
    }

    #[test]
    fn clear_finished_slot_transitions_idle_before_notifying_available() {
        let session_id = LegacySessionId::new([0xaa; 16]);
        let (cmd_tx, _cmd_rx) = bounded(1);
        let worker = thread::spawn(|| {});
        let metrics = Arc::new(Mutex::new(ActiveSlotMetrics {
            last_error: Some("video transcoder exited unexpectedly".to_owned()),
            ..ActiveSlotMetrics::default()
        }));
        let inner = Arc::new(Mutex::new(ManagerInner {
            slots: [
                StreamSlot {
                    active_flag: 1,
                    last_setup_response: Vec::new(),
                    last_selected_request: Vec::new(),
                    lifecycle: SlotLifecycle::Running(RunningSlot {
                        session_id,
                        owner_connection_id: 1,
                        cmd_tx,
                        metrics,
                        worker: Some(worker),
                    }),
                },
                StreamSlot::default(),
            ],
            retired_workers: Vec::new(),
            options: MediaAccessoryOptions {
                stream_preference: HomeKitStreamPreference::Auto,
                audio_enabled: true,
            },
            microphone_muted: false,
            last_error: None,
        }));

        let observed_idle_during_callback = Arc::new(AtomicBool::new(false));
        let callback_inner = Arc::clone(&inner);
        let callback_flag = Arc::clone(&observed_idle_during_callback);
        let on_status: StatusChangeCallback = Arc::new(move |slot_idx, status| {
            assert_eq!(slot_idx, 0);
            assert_eq!(status, StreamingStatus::Available);
            let guard = callback_inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if matches!(guard.slots[0].lifecycle, SlotLifecycle::Idle)
                && guard.retired_workers.len() == 1
                && guard.last_error.as_deref() == Some("video transcoder exited unexpectedly")
            {
                callback_flag.store(true, Ordering::Release);
            }
        });

        clear_finished_slot(0, session_id, &inner, &on_status);
        assert!(observed_idle_during_callback.load(Ordering::Acquire));

        let retired = std::mem::take(
            &mut inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retired_workers,
        );
        for handle in retired {
            let _ = handle.join();
        }
    }
}
