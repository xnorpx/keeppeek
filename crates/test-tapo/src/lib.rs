//! Loopback-only fake TP-Link Tapo camera, hub, doorbell, and chime suite.
//!
//! [`FakeTapo`] binds to an IPv4 loopback address (`127.0.0.1:0` by default).
//! Simulates legacy HTTPS control, KLAP HTTP control, port-8800 media/talkback/sdvod streaming,
//! and UDP doorbell ring pulses.

#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

mod cert;
mod crypto;
mod doorbell;
mod endpoints;
mod http;
mod klap;
mod legacy;
mod media;
mod profile;
mod state;
mod ts;

#[doc(inline)]
pub use cert::{P256CertKey, generate_self_signed_p256};
#[doc(inline)]
pub use crypto::{LegacyHashAlg, MediaDigestAlg, aes128_cbc_decrypt, aes128_cbc_encrypt};
#[doc(inline)]
pub use doorbell::emit_doorbell_ring;
#[doc(inline)]
pub use profile::{
    BatchAnomaly, ChildDevice, ControlTransport, DetectionRecord, DeviceKind, DeviceProfile,
    HUB_CHILDREN_MAX, LegacyLoginMode, MultipartBoundaryMode, PtzPreset, SdRecording,
};
#[doc(inline)]
pub use state::{
    CONNECTIONS_MAX, CapturedRequest, REQUESTS_MAX, RecordedMutation, Reply, SCRIPT_BYTES_MAX,
    TALK_BYTES_MAX, TalkUpload, TlsCertInfo,
};
#[doc(inline)]
pub use ts::{AudioCodecFixture, TS_PACKET_SIZE, VideoCodecFixture, generate_mpeg_ts};

use klap::KlapServer;
use legacy::LegacyTlsServer;
use media::MediaServer;
use state::{
    DeviceMutableState, ENDPOINT_OVERRIDES_MAX, MediaSlotState, SCRIPTS_MAX, Shared, State,
};

/// Configures a [`FakeTapo`] device server.
#[derive(Clone)]
pub struct Builder {
    profile: DeviceProfile,
    bind_ip: Ipv4Addr,
    legacy_port: u16,
    klap_port: u16,
    media_port: u16,
    allow_non_loopback: bool,
    continuous: bool,
    username: String,
    password: String,
    klap_username: Option<String>,
    klap_password: Option<String>,
    media_username: Option<String>,
    media_password: Option<String>,
    explicit_credentials: bool,
    stale_media_nonces: u32,
    lockout_retry_after: Option<u32>,
    batch_anomaly: BatchAnomaly,
    scripts: VecDeque<Reply>,
    endpoint_replies: BTreeMap<String, Reply>,
}

impl Builder {
    /// Selects the simulated Tapo hardware profile.
    pub fn profile(mut self, profile: DeviceProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Sets the IPv4 address to bind (`127.0.0.1` by default).
    pub const fn bind_ip(mut self, bind_ip: Ipv4Addr) -> Self {
        self.bind_ip = bind_ip;
        self
    }

    /// Sets the fixed legacy HTTPS control port (`0` for ephemeral).
    pub const fn legacy_port(mut self, port: u16) -> Self {
        self.legacy_port = port;
        self
    }

    /// Sets the fixed KLAP HTTP control port (`0` for ephemeral).
    pub const fn klap_port(mut self, port: u16) -> Self {
        self.klap_port = port;
        self
    }

    /// Sets the fixed port-8800 media server port (`0` for ephemeral).
    pub const fn media_port(mut self, port: u16) -> Self {
        self.media_port = port;
        self
    }

    /// Allows binding non-loopback addresses for containerized fake cameras.
    pub const fn allow_non_loopback(mut self, allow: bool) -> Self {
        self.allow_non_loopback = allow;
        self
    }

    /// Enables bounded ring-buffer history for long-running containerized sessions.
    pub const fn continuous(mut self, enabled: bool) -> Self {
        self.continuous = enabled;
        self
    }

    /// Sets synthetic Camera Account credentials accepted by legacy HTTPS login.
    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = username.into();
        self.password = password.into();
        self.explicit_credentials = true;
        self
    }

    /// Sets separate TP-Link account credentials accepted by KLAP control.
    pub fn klap_credentials(
        mut self,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        self.klap_username = Some(username.into());
        self.klap_password = Some(password.into());
        self
    }

    /// Sets separate port-8800 Digest/media credentials.
    pub fn media_credentials(
        mut self,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        self.media_username = Some(username.into());
        self.media_password = Some(password.into());
        self
    }

    /// Forces `stale=true` Digest challenges on the next `count` valid port-8800 attempts.
    pub const fn stale_media_nonces(mut self, count: u32) -> Self {
        self.stale_media_nonces = count;
        self
    }

    /// Simulates a temporary legacy-login suspension (`retry_after` seconds).
    pub const fn lockout_retry_after(mut self, retry_after: u32) -> Self {
        self.lockout_retry_after = Some(retry_after);
        self
    }

    /// Sets the `multipleRequest` anomaly behavior.
    pub const fn batch_anomaly(mut self, anomaly: BatchAnomaly) -> Self {
        self.batch_anomaly = anomaly;
        self
    }

    /// Queues one-shot pre-dispatch replies for protocol fault tests.
    pub fn replies(mut self, replies: impl IntoIterator<Item = Reply>) -> Self {
        self.scripts.extend(replies);
        self
    }

    /// Installs a persistent post-auth reply override for a Tapo method name.
    pub fn endpoint_reply(mut self, method: impl Into<String>, reply: Reply) -> Self {
        self.endpoint_replies.insert(method.into(), reply);
        self
    }

    /// Returns the configured device profile.
    pub const fn device_profile(&self) -> &DeviceProfile {
        &self.profile
    }

    /// Reports whether [`Self::credentials`] was explicitly configured.
    pub const fn has_explicit_credentials(&self) -> bool {
        self.explicit_credentials
    }

    /// Starts the fake Tapo HTTPS/KLAP/8800 servers on OS-assigned IPv4 loopback ports.
    ///
    /// # Errors
    /// Rejects non-loopback addresses, invalid credentials, or oversized scripts.
    pub fn start(self) -> anyhow::Result<FakeTapo> {
        self.validate()?;
        let bind_ip = self.bind_ip;
        let legacy_port = self.legacy_port;
        let klap_port = self.klap_port;
        let media_port = self.media_port;
        let shared = self.into_shared();
        let legacy_server = LegacyTlsServer::start(bind_ip, legacy_port, Arc::clone(&shared))?;
        let klap_server = KlapServer::start(bind_ip, klap_port, Arc::clone(&shared))?;
        let media_server = MediaServer::start(bind_ip, media_port, Arc::clone(&shared))?;

        Ok(FakeTapo {
            legacy_server,
            klap_server,
            media_server,
            shared,
        })
    }

    fn into_shared(self) -> Arc<Shared> {
        let klap_username = self.klap_username.unwrap_or_else(|| self.username.clone());
        let klap_password = self.klap_password.unwrap_or_else(|| self.password.clone());
        let media_username = self.media_username.unwrap_or_else(|| self.username.clone());
        let media_password = self.media_password.unwrap_or_else(|| self.password.clone());
        let sleeping = self.profile.sleeping;
        Arc::new(Shared {
            stopped: AtomicBool::new(false),
            changed: Condvar::new(),
            username: self.username,
            password: self.password,
            klap_username,
            klap_password,
            media_username,
            media_password,
            state: Mutex::new(State {
                continuous: self.continuous,
                profile: self.profile,
                device: DeviceMutableState {
                    motion_enabled: true,
                    digital_sensitivity: "50".to_owned(),
                    privacy_enabled: false,
                    spotlight_enabled: false,
                    spotlight_intensity: 100,
                    night_vision_mode: "auto".to_owned(),
                    alarm_enabled: false,
                    speaker_volume: 80,
                    mic_volume: 80,
                    sleeping,
                },
                scripts: self.scripts,
                endpoint_replies: self.endpoint_replies,
                requests: Vec::new(),
                mutations: Vec::new(),
                talk_uploads: Vec::new(),
                sockets: BTreeMap::new(),
                next_socket: 0,
                pending_nonces: BTreeMap::new(),
                legacy_session: None,
                legacy_in_flight: false,
                lockout_retry_after: self.lockout_retry_after,
                poison_next_legacy: false,
                batch_anomaly: self.batch_anomaly,
                klap_sessions: BTreeMap::new(),
                media_nonce_counter: 1,
                previous_media_nonces: VecDeque::new(),
                stale_media_nonces_remaining: self.stale_media_nonces,
                digest_counts: BTreeMap::new(),
                media_slots: MediaSlotState {
                    preview_active: false,
                    preview_owner_conn: None,
                    talk_active: false,
                    talk_owner_conn: None,
                    active_vod_user_id: "vod-uid-0001".to_owned(),
                    expired_user_id_remaining: 0,
                },
                download_window_acks: Vec::new(),
                preview_channels: Vec::new(),
                session_counter: 0,
            }),
        })
    }

    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.allow_non_loopback || self.bind_ip.is_loopback(),
            "fake-tapo only binds to loopback IPv4 addresses"
        );
        anyhow::ensure!(
            !self.username.is_empty() && self.username.len() <= 128 && self.password.len() <= 256,
            "invalid fake-tapo credentials"
        );
        anyhow::ensure!(
            self.endpoint_replies.len() <= ENDPOINT_OVERRIDES_MAX,
            "endpoint override limit exceeded"
        );
        let script_bytes: usize = self
            .scripts
            .iter()
            .chain(self.endpoint_replies.values())
            .map(Reply::byte_len)
            .sum();
        anyhow::ensure!(
            self.scripts.len() <= SCRIPTS_MAX && script_bytes <= SCRIPT_BYTES_MAX,
            "fake-tapo script exceeds limits"
        );
        Ok(())
    }
}

impl From<DeviceProfile> for Builder {
    fn from(profile: DeviceProfile) -> Self {
        FakeTapo::builder().profile(profile)
    }
}

impl fmt::Debug for Builder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Builder")
            .field("model", &self.profile.model)
            .field("control_transport", &self.profile.control_transport)
            .field("script_count", &self.scripts.len())
            .finish_non_exhaustive()
    }
}

/// Stateful fake Tapo HTTPS, KLAP, and port-8800 server with RAII shutdown on drop.
pub struct FakeTapo {
    legacy_server: LegacyTlsServer,
    klap_server: KlapServer,
    media_server: MediaServer,
    shared: Arc<Shared>,
}

impl FakeTapo {
    /// Creates a builder with `DeviceProfile::direct_fixed()` and `test` / `test` credentials.
    pub fn builder() -> Builder {
        Builder {
            profile: DeviceProfile::direct_fixed(),
            bind_ip: Ipv4Addr::LOCALHOST,
            legacy_port: 0,
            klap_port: 0,
            media_port: 0,
            allow_non_loopback: false,
            continuous: false,
            username: "test".to_owned(),
            password: "test".to_owned(),
            klap_username: None,
            klap_password: None,
            media_username: None,
            media_password: None,
            explicit_credentials: false,
            stale_media_nonces: 0,
            lockout_retry_after: None,
            batch_anomaly: BatchAnomaly::Normal,
            scripts: VecDeque::new(),
            endpoint_replies: BTreeMap::new(),
        }
    }

    /// Returns the legacy HTTPS control socket address.
    pub const fn legacy_address(&self) -> SocketAddr {
        self.legacy_server.address
    }

    /// Returns the credential-free legacy HTTPS origin URL.
    pub fn legacy_origin(&self) -> String {
        format!("https://{}", self.legacy_server.address)
    }

    /// Returns the KLAP HTTP control socket address.
    pub const fn klap_address(&self) -> SocketAddr {
        self.klap_server.address
    }

    /// Returns the credential-free KLAP HTTP origin URL.
    pub fn klap_origin(&self) -> String {
        format!("http://{}", self.klap_server.address)
    }

    /// Returns the primary control socket address matching the configured `ControlTransport`.
    pub fn control_address(&self) -> SocketAddr {
        let transport = self.shared.state.lock().unwrap().profile.control_transport;
        match transport {
            ControlTransport::LegacyHttps => self.legacy_server.address,
            _ => self.klap_server.address,
        }
    }

    /// Returns the TCP 8800-compatible media/talkback/sdvod socket address.
    pub const fn media_address(&self) -> SocketAddr {
        self.media_server.address
    }

    /// Returns the leaf TLS certificate metadata and SHA-256 fingerprint.
    pub const fn tls_cert(&self) -> &TlsCertInfo {
        &self.legacy_server.cert_info
    }

    /// Returns a clone of the active device profile.
    pub fn profile(&self) -> DeviceProfile {
        self.shared.state.lock().unwrap().profile.clone()
    }

    /// Returns a snapshot of captured HTTP requests across legacy, KLAP, and media endpoints.
    pub fn requests(&self) -> Vec<CapturedRequest> {
        self.shared.state.lock().unwrap().requests.clone()
    }

    /// Waits up to `timeout` until the server captures at least `count` requests.
    ///
    /// # Errors
    /// Returns an error if `count > REQUESTS_MAX` or the timeout expires early.
    pub fn wait_for_requests(
        &self,
        count: usize,
        timeout: Duration,
    ) -> anyhow::Result<Vec<CapturedRequest>> {
        anyhow::ensure!(
            count <= REQUESTS_MAX,
            "fake request count exceeds history capacity"
        );
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(self.shared.state.lock().unwrap(), timeout, |state| {
                state.requests.len() < count && !self.shared.stopped.load(Ordering::Acquire)
            })
            .unwrap();
        anyhow::ensure!(
            state.requests.len() >= count,
            "fake-tapo did not receive expected requests"
        );
        Ok(state.requests.clone())
    }

    /// Returns all recorded control mutations (`motor.move`, `goto_preset`, privacy, etc.).
    pub fn mutations(&self) -> Vec<RecordedMutation> {
        self.shared.state.lock().unwrap().mutations.clone()
    }

    /// Returns all recorded `audio/mp2t` talkback uploads.
    pub fn talk_uploads(&self) -> Vec<TalkUpload> {
        self.shared.state.lock().unwrap().talk_uploads.clone()
    }

    /// Returns recorded `sdvod` flow-window acknowledgements.
    pub fn download_window_acks(&self) -> Vec<u64> {
        self.shared
            .state
            .lock()
            .unwrap()
            .download_window_acks
            .clone()
    }

    /// Returns recorded preview channel IDs requested on TCP 8800 (`params.preview.channels`).
    pub fn preview_channels(&self) -> Vec<u32> {
        self.shared.state.lock().unwrap().preview_channels.clone()
    }

    /// Clears captured requests, mutations, talk uploads, preview channels, and window ACKs.
    pub fn reset_records(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.requests.clear();
        state.mutations.clear();
        state.talk_uploads.clear();
        state.download_window_acks.clear();
        state.preview_channels.clear();
    }

    /// Sets or clears legacy login temporary suspension (`retry_after` seconds).
    pub fn set_lockout_retry_after(&self, retry_after: Option<u32>) {
        self.shared.state.lock().unwrap().lockout_retry_after = retry_after;
    }

    /// Invalidates the current legacy STOK session to force re-authentication.
    pub fn expire_stok(&self) {
        self.shared.state.lock().unwrap().legacy_session = None;
    }

    /// Poisons the next legacy HTTPS request with malformed HTTP bytes and connection drop.
    pub fn poison_next_legacy_connection(&self) {
        self.shared.state.lock().unwrap().poison_next_legacy = true;
    }

    /// Updates the `multipleRequest` anomaly mode.
    pub fn set_batch_anomaly(&self, anomaly: BatchAnomaly) {
        self.shared.state.lock().unwrap().batch_anomaly = anomaly;
    }

    /// Reorders H200 child devices in-place (preserving each child's stable `device_id`).
    pub fn reverse_children_order(&self) {
        self.shared.state.lock().unwrap().profile.children.reverse();
    }

    /// Sets the sleeping state for battery-camera tests.
    pub fn set_sleeping(&self, sleeping: bool) {
        self.shared.state.lock().unwrap().device.sleeping = sleeping;
    }

    /// Forces the next `count` `sdvod` requests to fail with an expired `user_id` error.
    pub fn trigger_expired_vod_user_id(&self, count: u32) {
        self.shared
            .state
            .lock()
            .unwrap()
            .media_slots
            .expired_user_id_remaining = count;
    }

    /// Forces the next `count` valid port-8800 Digest attempts to receive `stale=true`.
    pub fn trigger_stale_media_nonce(&self, count: u32) {
        self.shared
            .state
            .lock()
            .unwrap()
            .stale_media_nonces_remaining = count;
    }

    /// Marks the TCP 8800 preview audio slot as active/inactive to test talkback contention.
    pub fn set_preview_audio_active(&self, active: bool) {
        let mut state = self.shared.state.lock().unwrap();
        state.media_slots.preview_active = active;
        state.media_slots.preview_owner_conn = None;
    }

    /// Returns whether the TCP 8800 talkback audio slot is currently occupied.
    pub fn is_talk_active(&self) -> bool {
        self.shared.state.lock().unwrap().media_slots.talk_active
    }

    /// Records a live detection entry returned by `searchDetectionList` (bounded to 256 entries).
    pub fn record_detection(&self, record: DetectionRecord) {
        let mut state = self.shared.state.lock().unwrap();
        if state.profile.detections.len() >= 256 {
            state.profile.detections.remove(0);
        }
        state.profile.detections.push(record);
    }

    /// Queues a one-shot pre-dispatch reply fault.
    ///
    /// # Errors
    /// Returns an error if the script queue exceeds capacity or byte limits.
    pub fn enqueue(&self, reply: Reply) -> anyhow::Result<()> {
        let mut state = self.shared.state.lock().unwrap();
        let bytes = state
            .scripts
            .iter()
            .chain(state.endpoint_replies.values())
            .chain(std::iter::once(&reply))
            .map(Reply::byte_len)
            .sum::<usize>();
        anyhow::ensure!(
            state.scripts.len() < SCRIPTS_MAX && bytes <= SCRIPT_BYTES_MAX,
            "fake-tapo script capacity exceeded"
        );
        state.scripts.push_back(reply);
        Ok(())
    }
}

impl fmt::Debug for FakeTapo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FakeTapo")
            .field("legacy_address", &self.legacy_server.address)
            .field("klap_address", &self.klap_server.address)
            .field("media_address", &self.media_server.address)
            .finish_non_exhaustive()
    }
}

impl Drop for FakeTapo {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        self.shared.state.lock().unwrap().close_all_sockets();
        self.shared.changed.notify_all();
        self.legacy_server.join();
        self.klap_server.join();
        self.media_server.join();
    }
}
