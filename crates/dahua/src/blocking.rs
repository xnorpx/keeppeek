//! Blocking HTTP transport for the Sans-I/O Dahua protocol core.
//!
//! Each client targets one HTTP(S) origin, ignores proxy environment variables,
//! disables redirects, bounds response sizes, and checks cancellation during waits.

use std::fmt;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ureq::RequestExt;
use ureq::http::{Request as HttpRequest, Response};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{Connector, NativeTlsConnector, TcpConnector};

mod interrupt;
mod speaker;

use interrupt::{Control, Interruptible};
#[doc(inline)]
pub use speaker::Speaker;

use crate::auth::{Authorization, Credentials, Session};
use crate::channel::Channel;
use crate::error::{Error, Kind};
use crate::events::{Decoder, Event, Part};
use crate::record::{
    AudioOutputCaps, EncodeCaps, EncodeConfig, MotionDetectConfig, PtzCapabilities, PtzPreset,
    Record, SystemInfo, VideoColorConfig, classify_error_body,
};
use crate::request::{PtzCode, Request};
use crate::{
    AUTH_ATTEMPTS_MAX, CONNECT_TIMEOUT, REQUEST_TIMEOUT, RESPONSE_SIZE_BYTES_MAX,
    SNAPSHOT_SIZE_BYTES_MAX, STREAM_IDLE_TIMEOUT,
};

const HEADER_SIZE_BYTES_MAX: usize = 16 * 1024;
const TRANSPORT_BUFFER_SIZE_BYTES: usize = 8 * 1024;
const STREAM_LIFETIME_MAX: Duration = Duration::from_secs(300);

/// Origin-bound blocking Dahua CGI client with reusable authentication state.
pub struct Client {
    origin: String,
    agent: ureq::Agent,
    session: Session,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    idle_timeout: Duration,
    allow_self_signed_tls: bool,
}

/// Builder configuring TLS, Basic auth fallback, cancellation, and stream timeouts.
pub struct ClientBuilder {
    origin: String,
    credentials: Credentials,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    idle_timeout: Duration,
    allow_self_signed_tls: bool,
    allow_basic_auth: bool,
}

impl ClientBuilder {
    /// Supplies a fast nonblocking cancellation predicate checked during I/O waits.
    pub fn cancelled(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.cancelled = Arc::new(check);
        self
    }

    /// Sets the maximum wait for one complete multipart event part.
    pub const fn idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = timeout;
        self
    }

    /// Opts into accepting self-signed or unverified TLS certificates for LAN cameras.
    ///
    /// Verified platform TLS remains the default.
    pub const fn allow_self_signed_tls(mut self, allow: bool) -> Self {
        self.allow_self_signed_tls = allow;
        self
    }

    /// Permits HTTP Basic authentication only when explicitly challenged and Digest is absent.
    ///
    /// Disabled by default.
    pub const fn allow_basic_auth(mut self, allow: bool) -> Self {
        self.allow_basic_auth = allow;
        self
    }

    /// Validates settings and constructs a [`Client`] without opening a connection.
    ///
    /// # Errors
    /// Rejects invalid origins, invalid credentials, or idle timeouts outside `(0, 300s]`.
    pub fn build(self) -> Result<Client, Error> {
        let origin = validate_origin(&self.origin)?;
        let session = Session::with_basic_auth(self.credentials, self.allow_basic_auth)?;
        if self.idle_timeout.is_zero() || self.idle_timeout > STREAM_LIFETIME_MAX {
            return Err(Error::new(Kind::InvalidInput));
        }
        let control = Control::new(Arc::clone(&self.cancelled), None);
        Ok(Client {
            origin,
            agent: make_agent(control, self.allow_self_signed_tls),
            session,
            cancelled: self.cancelled,
            idle_timeout: self.idle_timeout,
            allow_self_signed_tls: self.allow_self_signed_tls,
        })
    }
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ClientBuilder")
            .field("allow_self_signed_tls", &self.allow_self_signed_tls)
            .field("allow_basic_auth", &self.allow_basic_auth)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Creates a client with default settings (platform TLS, Digest-only auth).
    ///
    /// # Errors
    /// Rejects non-origin URLs, embedded URL credentials, or invalid credentials.
    pub fn new(origin: impl AsRef<str>, credentials: Credentials) -> Result<Self, Error> {
        Self::builder(origin, credentials).build()
    }

    /// Returns a [`ClientBuilder`] for customizing TLS, auth policy, and timeouts.
    pub fn builder(origin: impl AsRef<str>, credentials: Credentials) -> ClientBuilder {
        ClientBuilder {
            origin: origin.as_ref().to_owned(),
            credentials,
            cancelled: Arc::new(|| false),
            idle_timeout: STREAM_IDLE_TIMEOUT,
            allow_self_signed_tls: false,
            allow_basic_auth: false,
        }
    }

    /// Executes a validated [`Request`] and returns up to 256 KiB of body bytes.
    ///
    /// # Errors
    /// Returns authentication, HTTP status, redirect, size-limit, or transport errors.
    pub fn execute(&mut self, request: &Request) -> Result<Vec<u8>, Error> {
        self.execute_bounded(
            request,
            RESPONSE_SIZE_BYTES_MAX,
            Instant::now() + REQUEST_TIMEOUT,
        )
    }

    /// Executes a request and parses its `key=value` body into a [`Record`].
    ///
    /// # Errors
    /// Returns transport, HTTP status, size-limit, or Dahua record/error-body failures.
    pub fn query_record(&mut self, request: &Request) -> Result<Record, Error> {
        let body = self.execute(request)?;
        Record::parse(&body)
    }

    /// Executes an action request and requires a successful `OK` (or empty) HTTP-200 body.
    ///
    /// # Errors
    /// Returns transport, HTTP status, or classified Dahua error-body failures.
    pub fn command(&mut self, request: &Request) -> Result<(), Error> {
        let body = self.execute(request)?;
        Record::ensure_ok(&body)
    }

    /// Queries device identity (`magicBox.cgi?action=getSystemInfo`) and software version.
    ///
    /// # Errors
    /// Returns errors from `getSystemInfo`; optional `getSoftwareVersion` unavailability is ignored.
    pub fn system_info(&mut self) -> Result<SystemInfo, Error> {
        let record = self.query_record(&Request::get_system_info()?)?;
        let mut info = SystemInfo::from_record(&record)?;
        if info.software_version.is_none()
            && let Ok(ver_record) = self.query_record(&Request::get_software_version()?)
        {
            let _ = info.merge_software_version(&ver_record);
        }
        Ok(info)
    }

    /// Queries `configManager.cgi?action=getConfig&name=Encode`.
    pub fn encode_config(&mut self) -> Result<EncodeConfig, Error> {
        let record = self.query_record(&Request::get_encode_config()?)?;
        EncodeConfig::from_record(&record)
    }

    /// Queries `encode.cgi?action=getConfigCaps` for an optional channel.
    pub fn encode_caps(&mut self, channel: Option<Channel>) -> Result<EncodeCaps, Error> {
        let record = self.query_record(&Request::get_encode_caps(channel)?)?;
        EncodeCaps::from_record(&record)
    }

    /// Queries `devAudioOutput.cgi?action=getCollect` for speaker/talkback capabilities.
    pub fn audio_output_caps(&mut self) -> Result<AudioOutputCaps, Error> {
        let record = self.query_record(&Request::get_audio_output_collect()?)?;
        AudioOutputCaps::from_record(&record)
    }

    /// Queries `configManager.cgi?action=getConfig&name=MotionDetect`.
    pub fn motion_detect_config(&mut self) -> Result<MotionDetectConfig, Error> {
        let record = self.query_record(&Request::get_motion_detect()?)?;
        MotionDetectConfig::from_record(&record)
    }

    /// Enables or disables motion detection for `channel`.
    pub fn set_motion_detect_enable(
        &mut self,
        channel: Channel,
        enabled: bool,
    ) -> Result<(), Error> {
        self.command(&Request::set_motion_detect_enable(channel, enabled)?)
    }

    /// Queries `configManager.cgi?action=getConfig&name=VideoColor`.
    pub fn video_color_config(&mut self) -> Result<VideoColorConfig, Error> {
        let record = self.query_record(&Request::get_video_color()?)?;
        VideoColorConfig::from_record(&record)
    }

    /// Queries stored PTZ presets for `channel`.
    pub fn ptz_presets(&mut self, channel: Channel) -> Result<Vec<PtzPreset>, Error> {
        let record = self.query_record(&Request::ptz_get_presets(channel)?)?;
        PtzPreset::list_from_record(&record)
    }

    /// Probes PTZ capabilities for `channel`, degrading gracefully on unsupported devices.
    ///
    /// # Errors
    /// Propagates authentication, transport, and timeout errors; returns
    /// [`PtzCapabilities::unsupported`] when the camera reports `Unsupported` or `NotFound`.
    pub fn ptz_capabilities(&mut self, channel: Channel) -> Result<PtzCapabilities, Error> {
        match self.query_record(&Request::ptz_get_presets(channel)?) {
            Ok(record) => PtzCapabilities::from_presets_record(&record),
            Err(error) if error.is_unsupported() || error.is_not_found() => {
                Ok(PtzCapabilities::unsupported())
            }
            Err(error) => Err(error),
        }
    }

    /// Starts a PTZ movement or action on `channel`.
    pub fn ptz_start(
        &mut self,
        channel: Channel,
        code: PtzCode,
        arg1: u32,
        arg2: u32,
        arg3: u32,
    ) -> Result<(), Error> {
        self.command(&Request::ptz_start(channel, code, arg1, arg2, arg3)?)
    }

    /// Stops an active PTZ movement on `channel`.
    pub fn ptz_stop(&mut self, channel: Channel, code: PtzCode) -> Result<(), Error> {
        self.command(&Request::ptz_stop(channel, code)?)
    }

    /// Recalls stored PTZ preset `preset_id` on `channel`.
    pub fn ptz_goto_preset(&mut self, channel: Channel, preset_id: u32) -> Result<(), Error> {
        self.command(&Request::ptz_goto_preset(channel, preset_id)?)
    }

    /// Sends `magicBox.cgi?action=reboot`.
    pub fn reboot(&mut self) -> Result<(), Error> {
        self.command(&Request::reboot()?)
    }

    /// Sends `accessControl.cgi?action=openDoor` on a VTO channel.
    pub fn vto_open_door(&mut self, channel: Channel) -> Result<(), Error> {
        self.command(&Request::vto_open_door(channel)?)
    }

    /// Fetches a JPEG snapshot for `channel`, enforcing a 1 MiB limit and SOI/EOI markers.
    ///
    /// # Errors
    /// Rejects non-JPEG content types, missing SOI (`0xFF 0xD8`) or EOI (`0xFF 0xD9`) markers,
    /// oversized bodies, and HTTP/device errors.
    pub fn snapshot(&mut self, channel: Channel) -> Result<Vec<u8>, Error> {
        let request = Request::snapshot(channel)?;
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let response = self.open(&request, Some(deadline), &self.agent.clone())?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = read_bounded_body(response, SNAPSHOT_SIZE_BYTES_MAX)?;
        if !(200..300).contains(&status) {
            return Err(classify_http_failure(status, &body));
        }
        if let Some(media) = content_type
            && let Ok(parsed) = media.parse::<mime::Mime>()
            && parsed.essence_str() != "image/jpeg"
        {
            if let Ok(text) = std::str::from_utf8(&body)
                && let Some(device_err) = classify_error_body(text)
            {
                return Err(device_err);
            }
            return Err(Error::new(Kind::Protocol));
        }
        if body.len() < 4 || !body.starts_with(&[0xff, 0xd8]) || !body.ends_with(&[0xff, 0xd9]) {
            return Err(Error::new(Kind::Protocol));
        }
        Ok(body)
    }

    /// Attaches to `eventManager.cgi?action=attach&codes=[All]` with no fixed total lifetime.
    ///
    /// # Errors
    /// Returns connection, authentication, media-type, or framing errors.
    pub fn event_stream(&mut self) -> Result<EventStream, Error> {
        self.open_event_stream(None)
    }

    /// Attaches to the event stream for a caller-bounded total lifetime up to 300 seconds.
    ///
    /// # Errors
    /// Rejects zero or excessive lifetimes in addition to connection and framing errors.
    pub fn event_stream_with_lifetime(&mut self, lifetime: Duration) -> Result<EventStream, Error> {
        if lifetime.is_zero() || lifetime > STREAM_LIFETIME_MAX {
            return Err(Error::new(Kind::InvalidInput));
        }
        self.open_event_stream(Some(Instant::now() + lifetime))
    }

    fn open_event_stream(&mut self, deadline: Option<Instant>) -> Result<EventStream, Error> {
        let setup_deadline = Instant::now() + REQUEST_TIMEOUT;
        let control = Control::new(
            Arc::clone(&self.cancelled),
            Some(deadline.map_or(setup_deadline, |value| value.min(setup_deadline))),
        );
        let agent = make_agent(control.clone(), self.allow_self_signed_tls);
        let response = self.open(&Request::event_attach()?, deadline, &agent)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = read_bounded_body(response, RESPONSE_SIZE_BYTES_MAX).unwrap_or_default();
            return Err(classify_http_failure(status, &body));
        }
        let mut types = response.headers().get_all("content-type").iter();
        let content_type = types
            .next()
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| Error::new(Kind::Protocol))?;
        if types.next().is_some() {
            return Err(Error::new(Kind::Protocol));
        }
        let decoder = Decoder::new(content_type)?;
        Ok(EventStream {
            reader: Some(response.into_body().into_with_config().reader()),
            decoder,
            deadline,
            control,
            idle_timeout: self.idle_timeout,
            pending_events: Vec::new(),
        })
    }

    fn execute_bounded(
        &mut self,
        request: &Request,
        limit: usize,
        deadline: Instant,
    ) -> Result<Vec<u8>, Error> {
        let response = self.open(request, Some(deadline), &self.agent.clone())?;
        let status = response.status().as_u16();
        let body = read_bounded_body(response, limit)?;
        if !(200..300).contains(&status) {
            return Err(classify_http_failure(status, &body));
        }
        Ok(body)
    }

    fn open(
        &mut self,
        request: &Request,
        deadline: Option<Instant>,
        agent: &ureq::Agent,
    ) -> Result<Response<ureq::Body>, Error> {
        for attempt in 0..AUTH_ATTEMPTS_MAX {
            if (self.cancelled)() {
                return Err(Error::new(Kind::Cancelled));
            }
            let client_nonce = format!("{:032x}", rand::random::<u128>());
            let authorization = self.session.authorization(request, &client_nonce)?;
            let response = self.send(request, authorization.as_ref(), deadline, agent)?;
            let status = response.status().as_u16();
            if (300..400).contains(&status) {
                return Err(Error::with_http_status(Kind::Protocol, status));
            }
            if status == 401 {
                let challenge = pick_challenge(&response, self.session.allow_basic_auth())
                    .ok_or_else(|| Error::with_http_status(Kind::Authentication, status))?
                    .to_owned();
                let stale = self.session.handle_challenge(&challenge)?;
                if (authorization.is_some() && !stale) || attempt + 1 == AUTH_ATTEMPTS_MAX {
                    return Err(Error::with_http_status(Kind::Authentication, status));
                }
                continue;
            }
            if response
                .headers()
                .get("content-encoding")
                .is_some_and(|value| value != "identity")
            {
                return Err(Error::new(Kind::Protocol));
            }
            return Ok(response);
        }
        Err(Error::new(Kind::Authentication))
    }

    fn send(
        &self,
        request: &Request,
        authorization: Option<&Authorization>,
        deadline: Option<Instant>,
        agent: &ureq::Agent,
    ) -> Result<Response<ureq::Body>, Error> {
        let remaining = deadline
            .map(|deadline| {
                deadline
                    .checked_duration_since(Instant::now())
                    .filter(|remaining| !remaining.is_zero())
                    .ok_or_else(|| Error::new(Kind::Timeout))
            })
            .transpose()?;
        let mut wire = HttpRequest::builder()
            .method(request.method().as_str())
            .uri(format!("{}{}", self.origin, request.resource()))
            .header("accept-encoding", "identity");
        if let Some(content_type) = request.content_type() {
            wire = wire.header("content-type", content_type);
        }
        if let Some(authorization) = authorization {
            wire = wire.header("authorization", authorization.as_str());
        }
        let wire = wire
            .body(request.body())
            .map_err(|_| Error::new(Kind::InvalidInput))?;
        Ok(wire
            .with_agent(agent)
            .configure()
            .timeout_global(remaining)
            .timeout_recv_response(None)
            .run()?)
    }
}

impl fmt::Debug for Client {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("Client").finish_non_exhaustive()
    }
}

/// Streaming reader wrapping a bounded [`Decoder`] over an attached Dahua event response.
pub struct EventStream {
    reader: Option<ureq::BodyReader<'static>>,
    decoder: Decoder,
    deadline: Option<Instant>,
    control: Control,
    idle_timeout: Duration,
    pending_events: Vec<Event>,
}

impl EventStream {
    /// Reads the next complete multipart [`Part`], or `None` at a clean stream end.
    ///
    /// # Errors
    /// Returns framing, size-limit, timeout, cancellation, or transport failures.
    pub fn next_part(&mut self) -> Result<Option<Part>, Error> {
        self.next_part_until(Instant::now() + self.idle_timeout)
    }

    /// Reads the next parsed [`Event`], or `None` at a clean stream end.
    ///
    /// Skips non-text parts (such as JPEG attachments) and preserves order when one
    /// part carries multiple `Code=...` event records.
    ///
    /// # Errors
    /// Returns framing, event-parsing, timeout, cancellation, or transport failures.
    pub fn next_event(&mut self) -> Result<Option<Event>, Error> {
        loop {
            if !self.pending_events.is_empty() {
                return Ok(Some(self.pending_events.remove(0)));
            }
            let Some(part) = self.next_part()? else {
                return Ok(None);
            };
            let events = part.events()?;
            if !events.is_empty() {
                self.pending_events = events;
                return Ok(Some(self.pending_events.remove(0)));
            }
        }
    }

    /// Reads the next part without extending `deadline`.
    pub fn next_part_until(&mut self, deadline: Instant) -> Result<Option<Part>, Error> {
        if self.reader.is_none() {
            return Ok(None);
        }
        let result = self.read_next(deadline);
        if !matches!(&result, Ok(Some(_))) {
            self.reader = None;
        }
        result
    }

    fn read_next(&mut self, deadline: Instant) -> Result<Option<Part>, Error> {
        let mut buffer = [0; TRANSPORT_BUFFER_SIZE_BYTES];
        let progress_deadline = (Instant::now() + self.idle_timeout).min(deadline);
        self.control.set_deadline(Some(
            self.deadline
                .map_or(progress_deadline, |value| value.min(progress_deadline)),
        ));
        loop {
            self.control.check()?;
            if let Some(part) = self.decoder.next_part()? {
                return Ok(Some(part));
            }
            if self.decoder.is_finished() && self.decoder.finish().is_ok() {
                return Ok(None);
            }
            let count = self
                .reader
                .as_mut()
                .expect("read_next requires an active response reader")
                .read(&mut buffer)?;
            if count == 0 {
                self.decoder.finish()?;
                return Ok(None);
            }
            self.decoder.push(&buffer[..count])?;
        }
    }
}

impl fmt::Debug for EventStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("EventStream")
            .field("active", &self.reader.is_some())
            .finish_non_exhaustive()
    }
}

fn pick_challenge(response: &Response<ureq::Body>, allow_basic: bool) -> Option<&str> {
    let mut basic: Option<&str> = None;
    for value in response
        .headers()
        .get_all("www-authenticate")
        .iter()
        .filter_map(|header| header.to_str().ok())
    {
        if let Some((scheme, _)) = value.split_once(' ') {
            if scheme.eq_ignore_ascii_case("Digest") {
                return Some(value);
            }
            if allow_basic && scheme.eq_ignore_ascii_case("Basic") && basic.is_none() {
                basic = Some(value);
            }
        }
    }
    basic
}

fn read_bounded_body(response: Response<ureq::Body>, limit: usize) -> Result<Vec<u8>, Error> {
    let mut body = Vec::with_capacity(TRANSPORT_BUFFER_SIZE_BYTES.min(limit));
    response
        .into_body()
        .into_with_config()
        .reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut body)?;
    if body.len() > limit {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    Ok(body)
}

fn classify_http_failure(status: u16, body: &[u8]) -> Error {
    if let Ok(text) = std::str::from_utf8(body)
        && let Some(device_error) = classify_error_body(text)
    {
        return Error::with_http_status(device_error.kind(), status);
    }
    let kind = match status {
        300..=399 => Kind::Protocol,
        400 => Kind::InvalidInput,
        401 | 403 => Kind::Authentication,
        404 => Kind::NotFound,
        429 => Kind::RateLimited,
        501 => Kind::Unsupported,
        _ => Kind::DeviceError,
    };
    Error::with_http_status(kind, status)
}

fn make_agent(control: Control, allow_self_signed_tls: bool) -> ureq::Agent {
    let connector =
        ().chain(TcpConnector::default())
            .chain(Interruptible::new(control))
            .chain(NativeTlsConnector::default());
    ureq::Agent::with_parts(
        agent_config(1, allow_self_signed_tls),
        connector,
        DefaultResolver::default(),
    )
}

pub(crate) fn agent_config(
    idle_connections: usize,
    allow_self_signed_tls: bool,
) -> ureq::config::Config {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_resolve(Some(CONNECT_TIMEOUT))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_send_request(Some(CONNECT_TIMEOUT))
        .timeout_send_body(Some(CONNECT_TIMEOUT))
        .max_response_header_size(HEADER_SIZE_BYTES_MAX)
        .input_buffer_size(TRANSPORT_BUFFER_SIZE_BYTES)
        .output_buffer_size(TRANSPORT_BUFFER_SIZE_BYTES)
        .max_idle_connections(idle_connections)
        .max_idle_connections_per_host(idle_connections)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .disable_verification(allow_self_signed_tls)
                .build(),
        )
        .build()
}

fn validate_origin(origin: &str) -> Result<String, Error> {
    if origin.len() > 4096
        || origin.contains(['@', '\\', '#'])
        || origin.chars().any(char::is_whitespace)
        || origin.bytes().any(|byte| byte.is_ascii_control())
    {
        return Err(Error::new(Kind::InvalidInput));
    }
    let url = url::Url::parse(origin).map_err(|_| Error::new(Kind::InvalidInput))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::new(Kind::InvalidInput));
    }
    Ok(url.origin().ascii_serialization())
}
