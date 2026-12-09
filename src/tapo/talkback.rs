//! Backchannel-only TCP 8800 Tapo talkback session driver.
//!
//! Opens a dedicated `into_talkback(AudioCodec::Pcma8k, true)` connection without
//! starting a port 8800 preview stream, handles `TalkbackBusy`, and closes on drop.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tapo::credentials::MediaCredentials;
use tapo::error::{Error as TapoError, ErrorKind as TapoErrorKind};
use tapo::media::{MediaClient, MediaClientConfig, MediaStreamParams, TalkbackSession};
use tapo::ts::AudioCodec as TapoAudioCodec;

use crate::cameras::Camera;
use crate::shutdown::Shutdown;
use crate::webrtc::audio::{AudioCodec as WebRtcAudioCodec, encode_g711};

const TALKBACK_TIMEOUT: Duration = Duration::from_secs(10);
const DIRECT_TALKBACK_FRAME_BYTES: usize = 160;
const CLOCK_90KHZ: u64 = 90_000;
const PCMA_8K_BYTES_PER_SEC: u64 = 8_000;
const BUSY_AUDIO_SLOT_CODE: i64 = -52412;

const _: () = {
    assert!(DIRECT_TALKBACK_FRAME_BYTES > 0 && DIRECT_TALKBACK_FRAME_BYTES <= 160);
    assert!(CLOCK_90KHZ.is_multiple_of(PCMA_8K_BYTES_PER_SEC / 4));
};

/// Resolved TCP 8800 talkback route and redacted credentials for a Tapo camera.
#[derive(Clone)]
pub struct TapoTalkbackRoute {
    /// TCP port 8800 (or configured override) for talkback signaling and upload.
    pub media_port: u16,
    /// Optional H200 hub child `device_id`.
    pub child_device_id: Option<String>,
    /// Validated Camera Account credentials for TCP 8800 Digest auth.
    pub credentials: MediaCredentials,
}

impl fmt::Debug for TapoTalkbackRoute {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TapoTalkbackRoute")
            .field("media_port", &self.media_port)
            .field("child_device_id", &self.child_device_id)
            .field("credentials", &self.credentials)
            .finish()
    }
}

/// Resolves a Tapo talkback route for `camera` when it is a Tapo device with credentials.
#[must_use]
pub fn route_for_camera(camera: &Camera) -> Option<TapoTalkbackRoute> {
    if !super::is_tapo_camera(camera) {
        return None;
    }
    let credentials = super::media_credentials(&camera.config).ok()?;
    let media_port = super::effective_media_port(camera);
    let child_device_id = camera
        .config
        .tapo
        .as_ref()
        .and_then(|cfg| cfg.child_device_id.clone());
    Some(TapoTalkbackRoute {
        media_port,
        child_device_id,
        credentials,
    })
}

/// Reports whether `error` indicates the camera talkback audio slot is occupied.
#[must_use]
pub const fn is_talkback_busy(error: &TapoError) -> bool {
    matches!(error.kind(), TapoErrorKind::TalkbackBusy)
        || matches!(error.vendor_code(), Some(BUSY_AUDIO_SLOT_CODE))
}

/// Exclusive backchannel-only Tapo TCP 8800 talkback uploader.
pub struct TapoTalkbackSession {
    session: Option<TalkbackSession>,
    hub_child: bool,
    pts_90khz: u64,
}

impl fmt::Debug for TapoTalkbackSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TapoTalkbackSession")
            .field("active", &self.session.is_some())
            .field("pts_90khz", &self.pts_90khz)
            .finish()
    }
}

impl TapoTalkbackSession {
    /// Connects to TCP 8800 and opens an exclusive encrypted `Pcma8k` backchannel session.
    ///
    /// # Errors
    /// Returns [`TapoErrorKind::TalkbackBusy`] (or vendor code `-52412`) when the audio
    /// slot is busy, or transport/auth/cancellation errors.
    pub fn open(
        camera_ip: IpAddr,
        route: &TapoTalkbackRoute,
        shutdown: &Shutdown,
    ) -> Result<Self, TapoError> {
        if shutdown.is_cancelled() {
            return Err(TapoError::new(TapoErrorKind::Cancelled));
        }
        let addr = SocketAddr::new(camera_ip, route.media_port);
        let mut cfg = MediaClientConfig::new(addr, route.credentials.clone());
        cfg.timeout = TALKBACK_TIMEOUT;
        let stop_flag = shutdown.clone();
        cfg.cancelled = Arc::new(move || stop_flag.is_cancelled());
        let is_hub_child = route.child_device_id.is_some();
        cfg.params = MediaStreamParams {
            device_id: route.child_device_id.clone(),
            player_id: Some(uuid::Uuid::new_v4().to_string()),
            stream_type: is_hub_child.then(|| "talk".to_owned()),
            talk_mode: is_hub_child.then(|| "aec".to_owned()),
            start_time: None,
        };
        let cnonce = super::random_cnonce_hex();
        let client = MediaClient::connect(cfg, &cnonce)?;
        let session = if is_hub_child {
            client.into_hub_child_talkback(TapoAudioCodec::Pcma8k, true)?
        } else {
            client.into_talkback(TapoAudioCodec::Pcma8k, true)?
        };
        Ok(Self {
            session: Some(session),
            hub_child: is_hub_child,
            pts_90khz: 0,
        })
    }

    /// Returns the camera-assigned talkback session ID if still open.
    #[must_use]
    pub fn session_id(&self) -> Option<u64> {
        self.session.as_ref().map(TalkbackSession::session_id)
    }

    /// Encodes 8 kHz mono `PcmS16Le` samples into PCMA and uploads them as `audio/mp2t`.
    ///
    /// # Errors
    /// Closes the underlying session on failure and returns `TapoError`.
    pub fn send_pcm_s16le_8k(&mut self, pcm_bytes: &[u8]) -> Result<(), TapoError> {
        if pcm_bytes.is_empty() || !pcm_bytes.len().is_multiple_of(2) {
            return Err(TapoError::new(TapoErrorKind::InvalidInput));
        }
        let Some(encoded) = encode_g711(WebRtcAudioCodec::G711Alaw, pcm_bytes) else {
            return Err(TapoError::new(TapoErrorKind::UnsupportedCodec));
        };
        self.send_pcma_8k(&encoded)
    }

    /// Sends pre-encoded 8 kHz G.711 A-law bytes on the active backchannel session.
    ///
    /// # Errors
    /// Closes the underlying session on failure and returns `TapoError`.
    pub fn send_pcma_8k(&mut self, pcma_bytes: &[u8]) -> Result<(), TapoError> {
        if pcma_bytes.is_empty() {
            return Err(TapoError::new(TapoErrorKind::InvalidInput));
        }
        let Some(session) = self.session.as_mut() else {
            return Err(TapoError::new(TapoErrorKind::Cancelled));
        };
        if self.hub_child {
            if let Err(err) = session.send_audio_frame(Some(self.pts_90khz), pcma_bytes) {
                self.close_inner();
                return Err(err);
            }
            let delta_ticks = (pcma_bytes.len() as u64)
                .saturating_mul(CLOCK_90KHZ)
                .checked_div(PCMA_8K_BYTES_PER_SEC)
                .unwrap_or(0);
            self.pts_90khz = self.pts_90khz.saturating_add(delta_ticks);
            return Ok(());
        }
        for chunk in pcma_bytes.chunks(DIRECT_TALKBACK_FRAME_BYTES) {
            let pts = self.pts_90khz;
            if let Err(err) = session.send_audio_frame(Some(pts), chunk) {
                self.close_inner();
                return Err(err);
            }
            let delta_ticks = (chunk.len() as u64)
                .saturating_mul(CLOCK_90KHZ)
                .checked_div(PCMA_8K_BYTES_PER_SEC)
                .unwrap_or(0);
            self.pts_90khz = self.pts_90khz.saturating_add(delta_ticks);
        }
        Ok(())
    }

    /// Cleanly closes the talkback session and releases the camera audio slot.
    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        if let Some(session) = self.session.take() {
            session.close();
        }
    }
}

impl Drop for TapoTalkbackSession {
    fn drop(&mut self) {
        self.close_inner();
    }
}
