//! Loopback-only fake Dahua HTTP CGI device for integration tests.
//!
//! [`FakeDahua`] binds to an IPv4 loopback address (`127.0.0.1:0` by default).
//! Simulates Dahua CGI endpoints, auth challenges, fault injection, multipart event quirks, and
//! talkback audio capture.

#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;
use std::time::Duration;

mod audio;
mod endpoints;
mod events;
mod profile;
mod wire;

#[doc(inline)]
pub use events::{EventPart, EventScript};
#[doc(inline)]
pub use profile::{DeviceProfile, NVR_CHANNELS_MAX, PtzPreset};
#[doc(inline)]
pub use wire::CapturedRequest;

/// Maximum captured requests retained by [`FakeDahua`].
pub const REQUESTS_MAX: usize = 256;
/// Maximum concurrent worker connections served by [`FakeDahua`].
pub const CONNECTIONS_MAX: usize = 16;
/// Maximum combined bytes across queued scripted replies and event scripts.
pub const SCRIPT_BYTES_MAX: usize = 16 * 1024 * 1024;
/// Maximum uploaded audio bytes accepted per `postAudio` request.
pub const AUDIO_BYTES_MAX: usize = 2_400_000;

const SCRIPTS_MAX: usize = 128;
const COMMANDS_MAX: usize = 256;
const ENDPOINT_OVERRIDES_MAX: usize = 64;
const NONCES_MAX: usize = 256;
const NONCE_HISTORY_MAX: usize = 16;

/// Authentication policy enforced by [`FakeDahua`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AuthMode {
    /// Allow unauthenticated requests.
    None,
    /// Require MD5 Digest authentication with `qop="auth"`.
    #[default]
    Digest,
    /// Require HTTP Basic authentication.
    Basic,
    /// Challenge with Digest and accept either Digest or Basic credentials.
    DigestOrBasic,
}

/// A scripted HTTP response with optional delays, fragmentation, or hold-open.
#[derive(Clone, Debug)]
pub struct Reply {
    fragments: Vec<(Duration, Vec<u8>)>,
    hold: bool,
}

impl Reply {
    /// Sends exact wire bytes, including malformed HTTP for negative tests.
    pub fn raw(bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            fragments: vec![(Duration::ZERO, bytes.into())],
            hold: false,
        }
    }

    /// Sends a bounded HTTP response and closes its connection.
    pub fn http(status: u16, media_type: &str, body: impl AsRef<[u8]>) -> Self {
        let reason = match status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            429 => "Too Many Requests",
            500 => "Internal Server Error",
            503 => "Service Unavailable",
            _ => "Test",
        };
        let body = body.as_ref();
        let mut bytes = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: {media_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        Self::raw(bytes)
    }

    /// Sends an HTTP redirect response (`301`, `302`, `307`, or `308`) with a `Location` header.
    pub fn redirect(status: u16, location: &str) -> Self {
        let bytes = format!(
            "HTTP/1.1 {status} Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        Self::raw(bytes)
    }

    /// Sends an `HTTP/1.1 200 OK` vendor error body such as `Error\r\nBad Request!\r\n`.
    pub fn vendor_error(detail: &str) -> Self {
        let body = if detail.is_empty() {
            "Error\r\n".to_owned()
        } else {
            format!("Error\r\n{detail}\r\n")
        };
        Self::http(200, "text/plain", body)
    }

    /// Appends another fragment after an interruptible delay.
    pub fn then(mut self, delay: Duration, bytes: impl Into<Vec<u8>>) -> Self {
        self.fragments.push((delay, bytes.into()));
        self
    }

    /// Keeps the connection open after the last fragment until the fixture drops.
    pub const fn hold_open(mut self) -> Self {
        self.hold = true;
        self
    }

    /// Splits all fragments into writes of at most `chunk_bytes`.
    ///
    /// # Errors
    /// Returns an error when `chunk_bytes` is outside `1..=65536`.
    pub fn fragmented(mut self, chunk_bytes: usize) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (1..=65_536).contains(&chunk_bytes),
            "invalid fake-dahua fragment size"
        );
        let mut fragments = Vec::new();
        for (delay, bytes) in self.fragments {
            for (index, chunk) in bytes.chunks(chunk_bytes).enumerate() {
                fragments.push((
                    if index == 0 { delay } else { Duration::ZERO },
                    chunk.to_vec(),
                ));
            }
        }
        self.fragments = fragments;
        Ok(self)
    }

    fn byte_len(&self) -> usize {
        self.fragments.iter().map(|(_, bytes)| bytes.len()).sum()
    }
}

/// Recorded PTZ command received on `/cgi-bin/ptz.cgi`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtzCommand {
    /// Action name (`"start"` or `"stop"`).
    pub action: String,
    /// One-based channel index.
    pub channel: u32,
    /// Dahua PTZ command code such as `"Up"`, `"ZoomTele"`, or `"GotoPreset"`.
    pub code: String,
    /// First integer PTZ argument (`arg1`).
    pub arg1: i32,
    /// Second integer PTZ argument (`arg2`).
    pub arg2: i32,
    /// Third integer PTZ argument (`arg3`).
    pub arg3: i32,
}

/// Recorded configuration write received on `/cgi-bin/configManager.cgi?action=setConfig`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigWrite {
    key: String,
    value: String,
}

impl ConfigWrite {
    /// Returns the configuration parameter key written by the client.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Returns the written parameter value.
    pub fn value(&self) -> &str {
        &self.value
    }
}

/// Recorded talkback audio upload received on `/cgi-bin/audio.cgi?action=postAudio`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioUpload {
    /// One-based target channel index.
    pub channel: u32,
    /// Optional `codec` query parameter supplied by the client.
    pub codec: Option<String>,
    /// Optional `rate` or `sampleRate` query parameter supplied by the client.
    pub rate: Option<u32>,
    /// Optional `Content-Type` header supplied by the client.
    pub content_type: Option<String>,
    /// Captured audio payload bytes.
    pub bytes: Vec<u8>,
    /// Whether the client cleanly terminated the upload stream and socket.
    pub cleanly_closed: bool,
}

const LIVE_EVENTS_MAX: usize = 256;

/// Configures a [`FakeDahua`] server.
#[derive(Clone)]
pub struct Builder {
    profile: DeviceProfile,
    bind_ip: Ipv4Addr,
    bind_port: u16,
    allow_non_loopback: bool,
    continuous: bool,
    username: String,
    password: String,
    explicit_credentials: bool,
    auth_mode: AuthMode,
    stale_nonces: u32,
    lockout_after: Option<u32>,
    redirect_location: Option<String>,
    scripts: VecDeque<Reply>,
    event_scripts: VecDeque<EventScript>,
    endpoint_replies: BTreeMap<String, Reply>,
}

impl Builder {
    /// Selects the simulated Dahua hardware profile.
    pub fn profile(mut self, profile: DeviceProfile) -> Self {
        self.profile = profile;
        self
    }

    /// Sets the IPv4 address to bind (`127.0.0.1` by default).
    pub const fn bind_ip(mut self, bind_ip: Ipv4Addr) -> Self {
        self.bind_ip = bind_ip;
        self
    }

    /// Sets the TCP port to bind (`0` for an OS-assigned ephemeral port).
    pub const fn bind_port(mut self, port: u16) -> Self {
        self.bind_port = port;
        self
    }

    /// Allows binding non-loopback addresses for containerized fake cameras.
    pub const fn allow_non_loopback(mut self, allow: bool) -> Self {
        self.allow_non_loopback = allow;
        self
    }

    /// Enables bounded ring-buffer history and live `/cgi-bin/eventManager.cgi` streaming.
    pub const fn continuous(mut self, enabled: bool) -> Self {
        self.continuous = enabled;
        self
    }

    /// Sets synthetic credentials accepted by authentication checks.
    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        self.username = username.into();
        self.password = password.into();
        self.explicit_credentials = true;
        self
    }

    /// Selects the authentication mode (`AuthMode::Digest` by default).
    pub const fn auth_mode(mut self, auth_mode: AuthMode) -> Self {
        self.auth_mode = auth_mode;
        self
    }

    /// Enables or disables Digest authentication for parity with `FakeHikvision`.
    pub const fn digest(mut self, enabled: bool) -> Self {
        self.auth_mode = if enabled {
            AuthMode::Digest
        } else {
            AuthMode::None
        };
        self
    }

    /// Selects Basic authentication when `true` or Digest authentication when `false`.
    pub const fn basic_auth(mut self, enabled: bool) -> Self {
        self.auth_mode = if enabled {
            AuthMode::Basic
        } else {
            AuthMode::Digest
        };
        self
    }

    /// Forces `stale=true` nonce challenges on the next `count` valid Digest attempts.
    pub const fn stale_nonces(mut self, count: u32) -> Self {
        self.stale_nonces = count;
        self
    }

    /// Locks out the device with HTTP 429 after `max_failures` consecutive auth failures.
    pub const fn lockout_after(mut self, max_failures: u32) -> Self {
        self.lockout_after = Some(max_failures);
        self
    }

    /// Enables a hostile 302 redirect fault on every request until cleared.
    pub fn redirect_to(mut self, location: impl Into<String>) -> Self {
        self.redirect_location = Some(location.into());
        self
    }

    /// Queues one-shot pre-auth replies for protocol fault tests.
    pub fn replies(mut self, replies: impl IntoIterator<Item = Reply>) -> Self {
        self.scripts.extend(replies);
        self
    }

    /// Queues scripted responses for `/cgi-bin/eventManager.cgi?action=attach`.
    pub fn event_scripts(mut self, scripts: impl IntoIterator<Item = EventScript>) -> Self {
        self.event_scripts.extend(scripts);
        self
    }

    /// Installs a persistent post-auth reply override for a CGI path or exact target.
    pub fn endpoint_reply(mut self, endpoint: impl Into<String>, reply: Reply) -> Self {
        self.endpoint_replies.insert(endpoint.into(), reply);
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

    /// Starts the fake Dahua server on an OS-assigned IPv4 loopback port.
    ///
    /// # Errors
    /// Rejects non-loopback addresses, invalid credentials, or oversized initial scripts.
    pub fn start(self) -> anyhow::Result<FakeDahua> {
        self.validate()?;
        let listener = TcpListener::bind((self.bind_ip, self.bind_port))?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let snapshot_jpeg = endpoints::generate_snapshot_jpeg(320, 180)?;
        let configs = self.profile.initial_configs();
        let shared = Arc::new(Shared {
            stopped: AtomicBool::new(false),
            changed: Condvar::new(),
            username: self.username,
            password: self.password,
            auth_mode: self.auth_mode,
            lockout_after: self.lockout_after,
            continuous: self.continuous,
            state: Mutex::new(State {
                scripts: self.scripts,
                event_scripts: self.event_scripts,
                endpoint_replies: self.endpoint_replies,
                requests: Vec::new(),
                sockets: BTreeMap::new(),
                next_socket: 0,
                nonce_counter: 1,
                previous_nonces: VecDeque::new(),
                stale_nonces_remaining: self.stale_nonces,
                digest_counts: BTreeMap::new(),
                failed_auth_attempts: 0,
                locked_out: false,
                redirect_location: self.redirect_location,
                profile: self.profile,
                configs,
                ptz_commands: Vec::new(),
                config_writes: Vec::new(),
                audio_uploads: Vec::new(),
                audio_upload_closed_count: 0,
                reboot_count: 0,
                door_open_count: 0,
                snapshot_jpeg,
                live_events: VecDeque::new(),
                next_live_event_seq: 0,
            }),
        });
        let worker = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("fake-dahua".to_owned())
            .spawn(move || serve(listener, &worker))?;
        Ok(FakeDahua {
            address,
            shared,
            handle: Some(handle),
        })
    }

    fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.allow_non_loopback || self.bind_ip.is_loopback(),
            "fake-dahua only binds to loopback IPv4 addresses"
        );
        anyhow::ensure!(
            !self.username.is_empty() && self.username.len() <= 128 && self.password.len() <= 256,
            "invalid fake-dahua credentials"
        );
        anyhow::ensure!(
            self.lockout_after != Some(0),
            "lockout_after must be at least 1"
        );
        anyhow::ensure!(
            self.endpoint_replies.len() <= ENDPOINT_OVERRIDES_MAX,
            "endpoint reply override limit exceeded"
        );
        let script_bytes: usize = self
            .scripts
            .iter()
            .chain(self.endpoint_replies.values())
            .map(Reply::byte_len)
            .sum();
        anyhow::ensure!(
            self.scripts.len() + self.event_scripts.len() <= SCRIPTS_MAX
                && script_bytes <= SCRIPT_BYTES_MAX,
            "fake-dahua script exceeds limits"
        );
        Ok(())
    }
}

impl From<DeviceProfile> for Builder {
    fn from(profile: DeviceProfile) -> Self {
        FakeDahua::builder().profile(profile)
    }
}

impl fmt::Debug for Builder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Builder")
            .field("model", &self.profile.model())
            .field("auth_mode", &self.auth_mode)
            .field("script_count", &self.scripts.len())
            .finish_non_exhaustive()
    }
}

/// A stateful fake Dahua HTTP CGI server with RAII shutdown on drop.
pub struct FakeDahua {
    address: SocketAddr,
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

impl FakeDahua {
    /// Creates a builder using Digest authentication and `test` / `test` credentials.
    pub fn builder() -> Builder {
        Builder {
            profile: DeviceProfile::ipc(),
            bind_ip: Ipv4Addr::LOCALHOST,
            bind_port: 0,
            allow_non_loopback: false,
            continuous: false,
            username: "test".to_owned(),
            password: "test".to_owned(),
            explicit_credentials: false,
            auth_mode: AuthMode::Digest,
            stale_nonces: 0,
            lockout_after: None,
            redirect_location: None,
            scripts: VecDeque::new(),
            event_scripts: VecDeque::new(),
            endpoint_replies: BTreeMap::new(),
        }
    }

    /// Returns the ephemeral loopback listen socket address.
    pub const fn address(&self) -> SocketAddr {
        self.address
    }

    /// Returns the credential-free HTTP origin URL.
    pub fn origin(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Returns a clone of the active device profile.
    pub fn profile(&self) -> DeviceProfile {
        self.shared.state.lock().unwrap().profile.clone()
    }

    /// Returns a snapshot of captured HTTP requests.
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
            "fake-dahua did not receive expected requests"
        );
        Ok(state.requests.clone())
    }

    /// Returns all recorded `/cgi-bin/ptz.cgi` `start` and `stop` commands.
    pub fn ptz_commands(&self) -> Vec<PtzCommand> {
        self.shared.state.lock().unwrap().ptz_commands.clone()
    }

    /// Returns all recorded `/cgi-bin/configManager.cgi?action=setConfig` writes.
    pub fn config_writes(&self) -> Vec<ConfigWrite> {
        self.shared.state.lock().unwrap().config_writes.clone()
    }

    /// Returns all recorded `/cgi-bin/audio.cgi?action=postAudio` uploads.
    pub fn audio_uploads(&self) -> Vec<AudioUpload> {
        self.shared.state.lock().unwrap().audio_uploads.clone()
    }

    /// Returns the count of audio uploads whose client cleanly closed the upload stream.
    pub fn audio_upload_closed_count(&self) -> u64 {
        self.shared.state.lock().unwrap().audio_upload_closed_count
    }

    /// Returns the number of `/cgi-bin/magicBox.cgi?action=reboot` calls.
    pub fn reboot_count(&self) -> u64 {
        self.shared.state.lock().unwrap().reboot_count
    }

    /// Returns the number of `/cgi-bin/accessControl.cgi?action=openDoor` calls.
    pub fn door_open_count(&self) -> u64 {
        self.shared.state.lock().unwrap().door_open_count
    }

    /// Clears captured requests, commands, uploads, counters, and auth lockout state.
    pub fn reset_records(&self) {
        let mut state = self.shared.state.lock().unwrap();
        state.requests.clear();
        state.ptz_commands.clear();
        state.config_writes.clear();
        state.audio_uploads.clear();
        state.audio_upload_closed_count = 0;
        state.reboot_count = 0;
        state.door_open_count = 0;
        state.failed_auth_attempts = 0;
        state.locked_out = false;
    }

    /// Installs or replaces a post-auth reply override for `endpoint`.
    ///
    /// # Errors
    /// Rejects invalid endpoints or capacity overflow.
    pub fn set_endpoint_reply(&self, endpoint: &str, reply: Reply) -> anyhow::Result<()> {
        anyhow::ensure!(
            endpoint.starts_with("/cgi-bin/") && endpoint.len() <= 4096,
            "invalid fake-dahua endpoint override path"
        );
        let mut state = self.shared.state.lock().unwrap();
        let bytes = state
            .scripts
            .iter()
            .chain(state.endpoint_replies.values())
            .chain(std::iter::once(&reply))
            .map(Reply::byte_len)
            .sum::<usize>();
        anyhow::ensure!(
            (state.endpoint_replies.contains_key(endpoint)
                || state.endpoint_replies.len() < ENDPOINT_OVERRIDES_MAX)
                && bytes <= SCRIPT_BYTES_MAX,
            "fake-dahua override capacity exceeded"
        );
        state.endpoint_replies.insert(endpoint.to_owned(), reply);
        Ok(())
    }

    /// Removes any installed reply override for `endpoint`.
    pub fn clear_endpoint_reply(&self, endpoint: &str) {
        self.shared
            .state
            .lock()
            .unwrap()
            .endpoint_replies
            .remove(endpoint);
    }

    /// Queues a scripted stream for the next `/cgi-bin/eventManager.cgi?action=attach`.
    ///
    /// # Errors
    /// Returns an error if the script queue exceeds capacity or byte limits.
    pub fn push_event_script(&self, script: EventScript) -> anyhow::Result<()> {
        let reply = script.to_reply()?;
        let mut state = self.shared.state.lock().unwrap();
        let bytes = state
            .scripts
            .iter()
            .chain(state.endpoint_replies.values())
            .map(Reply::byte_len)
            .sum::<usize>()
            + reply.byte_len();
        anyhow::ensure!(
            state.scripts.len() + state.event_scripts.len() < SCRIPTS_MAX
                && bytes <= SCRIPT_BYTES_MAX,
            "fake-dahua event script capacity exceeded"
        );
        state.event_scripts.push_back(script);
        Ok(())
    }

    /// Queues a one-shot pre-auth reply fault without restarting the server.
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
            state.scripts.len() + state.event_scripts.len() < SCRIPTS_MAX
                && bytes <= SCRIPT_BYTES_MAX,
            "fake-dahua script capacity exceeded"
        );
        state.scripts.push_back(reply);
        Ok(())
    }

    /// Forces the next `count` valid Digest attempts to receive `stale=true` challenges.
    pub fn trigger_stale_nonce(&self, count: u32) {
        self.shared.state.lock().unwrap().stale_nonces_remaining = count;
    }

    /// Rotates the active Digest nonce immediately while keeping the prior nonce in stale history.
    pub fn rotate_nonce(&self) {
        let mut state = self.shared.state.lock().unwrap();
        wire::rotate_nonce(&mut state);
    }

    /// Enables or clears HTTP 429 lockout mode.
    pub fn set_locked_out(&self, locked: bool) {
        let mut state = self.shared.state.lock().unwrap();
        state.locked_out = locked;
        if !locked {
            state.failed_auth_attempts = 0;
        }
    }

    /// Enables or clears global 302 redirect fault mode.
    pub fn set_redirect(&self, location: Option<String>) {
        self.shared.state.lock().unwrap().redirect_location = location;
    }

    /// Publishes one live event part to active continuous `eventManager.cgi` subscribers.
    pub fn publish_event(&self, part: &EventPart) {
        let rendered = part.render_default_bytes();
        let mut state = self.shared.state.lock().unwrap();
        state.next_live_event_seq = state.next_live_event_seq.saturating_add(1);
        let seq = state.next_live_event_seq;
        if state.live_events.len() >= LIVE_EVENTS_MAX {
            state.live_events.pop_front();
        }
        state.live_events.push_back((seq, rendered));
        drop(state);
        self.shared.changed.notify_all();
    }
}

impl fmt::Debug for FakeDahua {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FakeDahua")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl Drop for FakeDahua {
    fn drop(&mut self) {
        self.shared.stopped.store(true, Ordering::Release);
        for socket in self.shared.state.lock().unwrap().sockets.values() {
            let _ = socket.shutdown(Shutdown::Both);
        }
        self.shared.changed.notify_all();
        if let Some(handle) = self.handle.take() {
            handle.join().expect("fake-dahua coordinator panicked");
        }
    }
}

pub(crate) struct Shared {
    pub(crate) stopped: AtomicBool,
    pub(crate) changed: Condvar,
    pub(crate) username: String,
    pub(crate) password: String,
    pub(crate) auth_mode: AuthMode,
    pub(crate) lockout_after: Option<u32>,
    pub(crate) continuous: bool,
    pub(crate) state: Mutex<State>,
}

impl Shared {
    pub(crate) fn wait(&self, duration: Duration) -> bool {
        let (guard, _) = self
            .changed
            .wait_timeout_while(self.state.lock().unwrap(), duration, |_| {
                !self.stopped.load(Ordering::Acquire)
            })
            .unwrap();
        drop(guard);
        self.stopped.load(Ordering::Acquire)
    }
}

pub(crate) struct State {
    pub(crate) scripts: VecDeque<Reply>,
    pub(crate) event_scripts: VecDeque<EventScript>,
    pub(crate) endpoint_replies: BTreeMap<String, Reply>,
    pub(crate) requests: Vec<CapturedRequest>,
    pub(crate) sockets: BTreeMap<u64, TcpStream>,
    pub(crate) next_socket: u64,
    pub(crate) nonce_counter: u64,
    pub(crate) previous_nonces: VecDeque<String>,
    pub(crate) stale_nonces_remaining: u32,
    pub(crate) digest_counts: BTreeMap<(String, String), u32>,
    pub(crate) failed_auth_attempts: u32,
    pub(crate) locked_out: bool,
    pub(crate) redirect_location: Option<String>,
    pub(crate) profile: DeviceProfile,
    pub(crate) configs: BTreeMap<String, String>,
    pub(crate) ptz_commands: Vec<PtzCommand>,
    pub(crate) config_writes: Vec<ConfigWrite>,
    pub(crate) audio_uploads: Vec<AudioUpload>,
    pub(crate) audio_upload_closed_count: u64,
    pub(crate) reboot_count: u64,
    pub(crate) door_open_count: u64,
    pub(crate) snapshot_jpeg: Vec<u8>,
    pub(crate) live_events: VecDeque<(u64, Vec<u8>)>,
    pub(crate) next_live_event_seq: u64,
}

fn serve(listener: TcpListener, shared: &Arc<Shared>) {
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !shared.stopped.load(Ordering::Acquire) {
        for index in (0..workers.len()).rev() {
            if workers[index].is_finished() {
                workers
                    .remove(index)
                    .join()
                    .expect("fake-dahua worker panicked");
            }
        }
        match listener.accept() {
            Ok((socket, _)) if workers.len() < CONNECTIONS_MAX => {
                let Some(id) = register(shared, &socket) else {
                    continue;
                };
                let worker = Arc::clone(shared);
                workers.push(std::thread::spawn(move || {
                    let _ = wire::handle(socket, &worker);
                    worker.state.lock().unwrap().sockets.remove(&id);
                    worker.changed.notify_all();
                }));
            }
            Ok((socket, _)) => {
                let _ = socket.shutdown(Shutdown::Both);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                shared.wait(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    }
    for worker in workers {
        worker.join().expect("fake-dahua worker panicked");
    }
}

fn register(shared: &Shared, socket: &TcpStream) -> Option<u64> {
    socket.set_nonblocking(false).ok()?;
    socket.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    socket
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    socket.set_nodelay(true).ok()?;
    let socket = socket.try_clone().ok()?;
    let mut state = shared.state.lock().unwrap();
    let id = state.next_socket;
    state.next_socket += 1;
    state.sockets.insert(id, socket);
    Some(id)
}
