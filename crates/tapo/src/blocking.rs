//! Serialized blocking Tapo control client over legacy HTTPS and KLAP transports.
//!
//! One [`ControlClient`] owns a single physical device worker and bounded queue so
//! sequence numbers stay strictly monotonic across concurrent callers and hub children.

use std::fmt;
use std::io::Read as _;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use ureq::RequestExt as _;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    Buffers, ConnectionDetails, Connector, NextTimeout, TcpConnector, Transport,
};
use zeroize::Zeroizing;

use crate::control::{
    goto_preset, motor_move_step, motor_stop, probe_child_devices, probe_device_info,
    probe_klap_device_info, probe_presets, set_motion_detection, set_privacy_mode,
};
use crate::credentials::{CameraCredentials, KlapCredentials};
use crate::error::{Error, ErrorKind};
use crate::klap::{
    KlapSession, KlapVersion, extract_tp_session_cookie, finish_handshake1, finish_handshake2,
    should_fallback_v1_to_v2, start_handshake1,
};
use crate::legacy::{
    BatchSubRequest, BatchSubResponse, LegacySession, LoginStep1Outcome, build_multiple_request,
    build_old_hashed_login, build_secure_login_step1, match_multiple_responses, parse_bounded_json,
    parse_login_step1, parse_login_step2, split_audio_config_batch, supports_secure_login_probe,
    unwrap_control_child, wrap_control_child,
};
use crate::model::{ChildDevice, DeviceInfo, MotionConfig, Preset};
use crate::tls::TlsPolicy;
use crate::tls::connector::RustlsPolicyConnector;
use crate::{CONNECT_TIMEOUT, CONTROL_QUEUE_MAX, HEADER_BYTES_MAX, JSON_BODY_MAX, REQUEST_TIMEOUT};

const TRANSPORT_BUFFER_BYTES: usize = 8 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Whether a control operation may be retried once after session expiration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestIdempotency {
    /// Safe read-only operation; may re-authenticate and retry at most once.
    IdempotentRead,
    /// State-mutating or side-effecting write; never automatically replayed.
    NonIdempotentWrite,
}

/// Control transport mode and credential set for a physical Tapo endpoint.
#[derive(Clone)]
pub enum ControlTransport {
    /// Tapo legacy HTTPS control on TCP 443 (`encrypt_type=3` or older hashed login).
    LegacyHttps(CameraCredentials),
    /// KLAP v1 application encryption over HTTP.
    KlapV1(KlapCredentials),
    /// KLAP v2 application encryption over HTTP.
    KlapV2(KlapCredentials),
    /// Try KLAP v1 first, falling back to KLAP v2 only on expected v1 rejection.
    KlapAuto(KlapCredentials),
}

impl fmt::Debug for ControlTransport {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LegacyHttps(_) => {
                formatter.write_str("ControlTransport::LegacyHttps([REDACTED])")
            }
            Self::KlapV1(_) => formatter.write_str("ControlTransport::KlapV1([REDACTED])"),
            Self::KlapV2(_) => formatter.write_str("ControlTransport::KlapV2([REDACTED])"),
            Self::KlapAuto(_) => formatter.write_str("ControlTransport::KlapAuto([REDACTED])"),
        }
    }
}

/// Builder configuring a serialized [`ControlClient`].
pub struct ControlClientBuilder {
    origin: String,
    transport: ControlTransport,
    tls_policy: TlsPolicy,
    request_timeout: Duration,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ControlClientBuilder {
    /// Sets the explicit TLS trust policy (defaults to [`TlsPolicy::Strict`]).
    #[must_use]
    pub const fn tls_policy(mut self, policy: TlsPolicy) -> Self {
        self.tls_policy = policy;
        self
    }

    /// Overrides the per-request deadline (must be within `1s..=60s`).
    #[must_use]
    pub const fn request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Supplies a fast nonblocking cancellation check polled during network waits.
    #[must_use]
    pub fn cancelled(mut self, check: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.cancelled = Arc::new(check);
        self
    }

    /// Validates configuration and spawns the serialized per-device control worker.
    ///
    /// # Errors
    /// Rejects invalid origins, mismatched schemes/policies, or zero/excessive timeouts.
    pub fn build(self) -> Result<ControlClient, Error> {
        let origin = validate_origin(&self.origin)?;
        if origin.starts_with("http://")
            && (matches!(self.transport, ControlTransport::LegacyHttps(_))
                || matches!(self.tls_policy, TlsPolicy::PinnedSha256(_)))
        {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        if self.request_timeout.is_zero() || self.request_timeout > Duration::from_secs(60) {
            return Err(Error::new(ErrorKind::InvalidInput));
        }
        let tls_config = crate::tls::build_rustls_client_config(self.tls_policy)?;
        let (tx, rx) = mpsc::sync_channel(CONTROL_QUEUE_MAX);
        let worker_state = WorkerState::new(
            origin,
            self.transport,
            tls_config,
            self.request_timeout,
            Arc::clone(&self.cancelled),
        );
        let handle = thread::Builder::new()
            .name("tapo-control".to_owned())
            .spawn(move || run_worker(rx, worker_state))
            .map_err(|_| Error::new(ErrorKind::Transport))?;
        Ok(ControlClient {
            tx: Some(tx),
            worker: Some(handle),
            cancelled: self.cancelled,
        })
    }
}

impl fmt::Debug for ControlClientBuilder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ControlClientBuilder")
            .field("tls_policy", &self.tls_policy)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

/// Origin-bound serialized Tapo control client safe for concurrent callers and hub children.
pub struct ControlClient {
    tx: Option<SyncSender<WorkerCommand>>,
    worker: Option<JoinHandle<()>>,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl ControlClient {
    /// Returns a [`ControlClientBuilder`] defaulting to [`TlsPolicy::Strict`].
    #[must_use]
    pub fn builder(origin: impl AsRef<str>, transport: ControlTransport) -> ControlClientBuilder {
        ControlClientBuilder {
            origin: origin.as_ref().to_owned(),
            transport,
            tls_policy: TlsPolicy::Strict,
            request_timeout: REQUEST_TIMEOUT,
            cancelled: Arc::new(|| false),
        }
    }

    /// Executes an authenticated JSON request through the serialized per-device worker.
    ///
    /// # Errors
    /// Returns queue-full, suspension, authentication, timeout, cancellation, or protocol errors.
    pub fn execute_json(
        &self,
        request: Value,
        idempotency: RequestIdempotency,
    ) -> Result<Value, Error> {
        if (self.cancelled)() {
            return Err(Error::new(ErrorKind::Cancelled));
        }
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| Error::new(ErrorKind::Cancelled))?;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let cmd = WorkerCommand::Execute {
            request,
            idempotency,
            reply: reply_tx,
        };
        match tx.try_send(cmd) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => return Err(Error::new(ErrorKind::TooManyClients)),
            Err(TrySendError::Disconnected(_)) => return Err(Error::new(ErrorKind::Transport)),
        }
        reply_rx
            .recv()
            .map_err(|_| Error::new(ErrorKind::Transport))?
    }

    /// Executes a `multipleRequest` batch and matches responses by method identity.
    ///
    /// Automatically splits `getAudioConfig` out into a separate probe if an encrypted hub
    /// rejects a combined audio batch with [`ErrorKind::MalformedResponse`].
    ///
    /// # Errors
    /// Returns errors when envelope construction or both combined/split batches fail.
    pub fn execute_batch(
        &self,
        items: &[BatchSubRequest],
        idempotency: RequestIdempotency,
    ) -> Result<Vec<Option<BatchSubResponse>>, Error> {
        let request = build_multiple_request(items)?;
        let methods: Vec<&str> = items.iter().map(|i| i.method.as_str()).collect();
        match self.execute_json(request, idempotency) {
            Ok(resp) => match_multiple_responses(&methods, &resp),
            Err(err) if matches!(err.kind(), ErrorKind::MalformedResponse) => {
                let (rest, audio) = split_audio_config_batch(items);
                if audio.is_some() && !rest.is_empty() {
                    return self.execute_split_audio_batch(items, &rest, audio, idempotency);
                }
                Err(err)
            }
            Err(err) => Err(err),
        }
    }

    fn execute_split_audio_batch(
        &self,
        original: &[BatchSubRequest],
        rest: &[BatchSubRequest],
        audio: Option<BatchSubRequest>,
        idempotency: RequestIdempotency,
    ) -> Result<Vec<Option<BatchSubResponse>>, Error> {
        let rest_req = build_multiple_request(rest)?;
        let rest_methods: Vec<&str> = rest.iter().map(|i| i.method.as_str()).collect();
        let rest_resp = self.execute_json(rest_req, idempotency)?;
        let rest_matched = match_multiple_responses(&rest_methods, &rest_resp)?;

        let audio_resp = if let Some(audio_item) = audio {
            let audio_req = build_multiple_request(std::slice::from_ref(&audio_item))?;
            self.execute_json(audio_req, idempotency)
                .ok()
                .and_then(|v| match_multiple_responses(&["getAudioConfig"], &v).ok())
                .and_then(|mut list| list.pop().flatten())
        } else {
            None
        };

        let mut merged = Vec::with_capacity(original.len());
        let mut rest_iter = rest_matched.into_iter();
        let mut audio_slot = audio_resp;
        for item in original {
            if item.method == "getAudioConfig" {
                merged.push(audio_slot.take());
            } else {
                merged.push(rest_iter.next().flatten());
            }
        }
        Ok(merged)
    }

    /// Executes a request wrapped in `controlChild` for hub child `device_id`.
    ///
    /// # Errors
    /// Propagates transport, session, and per-method child errors.
    pub fn execute_child(
        &self,
        device_id: &str,
        inner_request: Value,
        idempotency: RequestIdempotency,
    ) -> Result<Value, Error> {
        let wrapped = wrap_control_child(device_id, inner_request)?;
        let batch = json!({
            "method": "multipleRequest",
            "params": { "requests": [wrapped] }
        });
        let resp = self.execute_json(batch, idempotency)?;
        unwrap_control_child(&resp)
    }

    /// Fetches and parses device metadata (`getDeviceInfo` or KLAP `get_device_info`).
    ///
    /// # Errors
    /// Propagates transport, auth, and parsing errors.
    pub fn device_info(&self, is_klap: bool) -> Result<DeviceInfo, Error> {
        if is_klap {
            let resp =
                self.execute_json(probe_klap_device_info(), RequestIdempotency::IdempotentRead)?;
            let inner = resp.get("result").unwrap_or(&resp);
            return DeviceInfo::from_json(inner);
        }
        let sub = probe_device_info();
        let mut list = self.execute_batch(&[sub], RequestIdempotency::IdempotentRead)?;
        let item = list
            .pop()
            .flatten()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if item.error_code != 0 {
            return Err(Error::from_vendor_code(item.error_code, None));
        }
        let result = item
            .result
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        DeviceInfo::from_json(&result)
    }

    /// Lists hub child devices via `getChildDeviceList`.
    ///
    /// # Errors
    /// Propagates transport, auth, bound, and parsing errors.
    pub fn child_devices(&self, start_index: u32) -> Result<Vec<ChildDevice>, Error> {
        let mut list = self.execute_batch(
            &[probe_child_devices(start_index)],
            RequestIdempotency::IdempotentRead,
        )?;
        let item = list
            .pop()
            .flatten()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if item.error_code != 0 {
            return Err(Error::from_vendor_code(item.error_code, None));
        }
        let result = item
            .result
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        ChildDevice::list_from_json(&result)
    }

    /// Lists saved PTZ presets.
    ///
    /// # Errors
    /// Propagates transport, auth, unsupported, and parsing errors.
    pub fn presets(&self) -> Result<Vec<Preset>, Error> {
        let mut list =
            self.execute_batch(&[probe_presets()], RequestIdempotency::IdempotentRead)?;
        let item = list
            .pop()
            .flatten()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if item.error_code != 0 {
            return Err(Error::from_vendor_code(item.error_code, None));
        }
        let result = item
            .result
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        Preset::list_from_json(&result)
    }

    /// Moves PTZ motor by one step in `angle_deg` (`0..360`).
    ///
    /// # Errors
    /// Returns validation, motor, privacy, or transport errors.
    pub fn motor_move_step(&self, angle_deg: u16) -> Result<(), Error> {
        let req = motor_move_step(angle_deg)?;
        let resp = self.execute_json(req, RequestIdempotency::NonIdempotentWrite)?;
        check_response_ok(&resp)
    }

    /// Stops active PTZ motor movement.
    ///
    /// # Errors
    /// Returns motor, privacy, or transport errors.
    pub fn motor_stop(&self) -> Result<(), Error> {
        let resp = self.execute_json(motor_stop(), RequestIdempotency::NonIdempotentWrite)?;
        check_response_ok(&resp)
    }

    /// Moves PTZ camera to a saved preset ID.
    ///
    /// # Errors
    /// Returns preset-missing, motor, privacy, or transport errors.
    pub fn goto_preset(&self, preset_id: &str) -> Result<(), Error> {
        let sub = goto_preset(preset_id)?;
        let mut list = self.execute_batch(&[sub], RequestIdempotency::NonIdempotentWrite)?;
        let item = list
            .pop()
            .flatten()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if item.error_code != 0 {
            return Err(Error::from_vendor_code(item.error_code, None));
        }
        Ok(())
    }

    /// Enables or disables motion detection via read-modify-write preserving unknown fields.
    ///
    /// # Errors
    /// Returns transport, permission, or validation errors.
    pub fn set_motion_enabled(
        &self,
        current: &MotionConfig,
        enabled: bool,
        chn_id: Option<u32>,
    ) -> Result<(), Error> {
        let sub = set_motion_detection(current, enabled, chn_id);
        let mut list = self.execute_batch(&[sub], RequestIdempotency::NonIdempotentWrite)?;
        let item = list
            .pop()
            .flatten()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if item.error_code != 0 {
            return Err(Error::from_vendor_code(item.error_code, None));
        }
        Ok(())
    }

    /// Enables or disables privacy lens mask mode.
    ///
    /// # Errors
    /// Returns transport or device errors.
    pub fn set_privacy_mode(&self, enabled: bool) -> Result<(), Error> {
        let sub = set_privacy_mode(enabled);
        let mut list = self.execute_batch(&[sub], RequestIdempotency::NonIdempotentWrite)?;
        let item = list
            .pop()
            .flatten()
            .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
        if item.error_code != 0 {
            return Err(Error::from_vendor_code(item.error_code, None));
        }
        Ok(())
    }

    /// Shuts down the control worker cleanly and waits for its thread to finish.
    pub fn close(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.tx.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for ControlClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl fmt::Debug for ControlClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ControlClient")
            .field("active", &self.tx.is_some())
            .finish_non_exhaustive()
    }
}

enum WorkerCommand {
    Execute {
        request: Value,
        idempotency: RequestIdempotency,
        reply: SyncSender<Result<Value, Error>>,
    },
}

struct WorkerState {
    origin: String,
    transport: ControlTransport,
    tls_config: Arc<rustls::ClientConfig>,
    request_timeout: Duration,
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    control: CancelControl,
    agent: Option<ureq::Agent>,
    legacy_session: Option<LegacySession>,
    legacy_probe_secure: Option<bool>,
    klap_session: Option<KlapSession>,
    klap_version: Option<KlapVersion>,
    suspended_until: Option<Instant>,
}

impl WorkerState {
    fn new(
        origin: String,
        transport: ControlTransport,
        tls_config: Arc<rustls::ClientConfig>,
        request_timeout: Duration,
        cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        let control = CancelControl::new(Arc::clone(&cancelled));
        Self {
            origin,
            transport,
            tls_config,
            request_timeout,
            cancelled,
            control,
            agent: None,
            legacy_session: None,
            legacy_probe_secure: None,
            klap_session: None,
            klap_version: None,
            suspended_until: None,
        }
    }

    fn execute(
        &mut self,
        request: &Value,
        idempotency: RequestIdempotency,
    ) -> Result<Value, Error> {
        if (self.cancelled)() {
            return Err(Error::new(ErrorKind::Cancelled));
        }
        if let Some(until) = self.suspended_until {
            let now = Instant::now();
            if now < until {
                let remaining = until.saturating_duration_since(now).as_secs().max(1);
                return Err(Error::new(ErrorKind::Suspended {
                    retry_after_secs: remaining,
                }));
            }
            self.suspended_until = None;
        }
        let max_attempts = match idempotency {
            RequestIdempotency::IdempotentRead => 2,
            RequestIdempotency::NonIdempotentWrite => 1,
        };
        let mut last_err = Error::new(ErrorKind::Transport);
        for attempt in 0..max_attempts {
            match self.execute_once(request) {
                Ok(val) => return Ok(val),
                Err(err) => {
                    self.handle_failure(&err);
                    let retryable_err =
                        err.is_session_expired() || matches!(err.kind(), ErrorKind::Transport);
                    let can_retry = attempt + 1 < max_attempts
                        && idempotency == RequestIdempotency::IdempotentRead
                        && retryable_err;
                    last_err = err;
                    if !can_retry {
                        return Err(last_err);
                    }
                }
            }
        }
        Err(last_err)
    }

    fn execute_once(&mut self, request: &Value) -> Result<Value, Error> {
        match self.transport.clone() {
            ControlTransport::LegacyHttps(creds) => self.execute_legacy(&creds, request),
            ControlTransport::KlapV1(creds) => {
                self.execute_klap(&creds, Some(KlapVersion::V1), request)
            }
            ControlTransport::KlapV2(creds) => {
                self.execute_klap(&creds, Some(KlapVersion::V2), request)
            }
            ControlTransport::KlapAuto(creds) => self.execute_klap(&creds, None, request),
        }
    }

    fn handle_failure(&mut self, err: &Error) {
        if let ErrorKind::Suspended { retry_after_secs } = err.kind() {
            self.suspended_until =
                Some(Instant::now() + Duration::from_secs(retry_after_secs.max(1)));
            self.clear_session();
            return;
        }
        if err.is_session_expired()
            || matches!(err.kind(), ErrorKind::Transport | ErrorKind::Timeout)
        {
            self.clear_session();
        }
    }

    fn clear_session(&mut self) {
        self.legacy_session = None;
        self.klap_session = None;
        self.agent = None;
    }

    fn ensure_agent(&mut self) -> ureq::Agent {
        if let Some(agent) = &self.agent {
            return agent.clone();
        }
        let connector = ()
            .chain(TcpConnector::default())
            .chain(InterruptibleConnector(self.control.clone()))
            .chain(RustlsPolicyConnector(Arc::clone(&self.tls_config)));
        let cfg = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_resolve(Some(CONNECT_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_send_request(Some(CONNECT_TIMEOUT))
            .timeout_send_body(Some(CONNECT_TIMEOUT))
            .max_response_header_size(HEADER_BYTES_MAX)
            .input_buffer_size(TRANSPORT_BUFFER_BYTES)
            .output_buffer_size(TRANSPORT_BUFFER_BYTES)
            .max_idle_connections(1)
            .max_idle_connections_per_host(1)
            .build();
        let agent = ureq::Agent::with_parts(cfg, connector, DefaultResolver::default());
        self.agent = Some(agent.clone());
        agent
    }

    fn execute_legacy(
        &mut self,
        creds: &CameraCredentials,
        request: &Value,
    ) -> Result<Value, Error> {
        if self.legacy_session.is_none() {
            self.login_legacy(creds)?;
        }
        let prepared = self
            .legacy_session
            .as_mut()
            .expect("legacy session initialized")
            .prepare_request(request, creds)?;
        let mut req_headers = Vec::new();
        if let Some(seq) = prepared.seq_header() {
            req_headers.push(("Seq", seq.to_string()));
        }
        if let Some(tag) = prepared.tapo_tag() {
            req_headers.push(("Tapo_tag", tag.to_owned()));
        }
        let (status, body) =
            self.post_bytes(prepared.path(), &req_headers, None, prepared.body())?;
        if status == 401 {
            return Err(Error::with_http_status(ErrorKind::SessionExpired, status));
        }
        if status != 200
            && !(status == 500
                && self
                    .legacy_session
                    .as_ref()
                    .is_some_and(LegacySession::is_secure))
        {
            return Err(Error::with_http_status(
                ErrorKind::MalformedResponse,
                status,
            ));
        }
        self.legacy_session
            .as_ref()
            .expect("legacy session active")
            .decode_response(&body)
    }

    fn login_legacy(&mut self, creds: &CameraCredentials) -> Result<(), Error> {
        let cnonce = Zeroizing::new(random_hex_nonce(8));
        let (status, resp1) = match self.legacy_probe_secure {
            Some(true) => {
                let step1_bytes =
                    serde_json::to_vec(&build_secure_login_step1(creds.username(), &cnonce))?;
                self.post_bytes("/", &[], None, &step1_bytes)?
            }
            Some(false) => {
                let step1_bytes = serde_json::to_vec(&build_old_hashed_login(creds))?;
                self.post_bytes("/", &[], None, &step1_bytes)?
            }
            None => {
                let probe_bytes =
                    serde_json::to_vec(&build_secure_login_step1(creds.username(), &cnonce))?;
                let (status, body) = self.post_bytes("/", &[], None, &probe_bytes)?;
                if status == 200 && supports_secure_login_probe(&body)? {
                    self.legacy_probe_secure = Some(true);
                    (status, body)
                } else if status == 200
                    && parse_bounded_json(&body)
                        .ok()
                        .and_then(|val| val.get("error_code").and_then(Value::as_i64))
                        == Some(-40404)
                {
                    (status, body)
                } else {
                    self.legacy_probe_secure = Some(false);
                    let fallback_bytes = serde_json::to_vec(&build_old_hashed_login(creds))?;
                    self.post_bytes("/", &[], None, &fallback_bytes)?
                }
            }
        };
        if status == 401 {
            if let Ok(val) = parse_bounded_json(&resp1)
                && val.pointer("/result/data/code").and_then(Value::as_i64) == Some(-40411)
            {
                return Err(Error::with_vendor_code(
                    ErrorKind::InvalidCameraAccount,
                    -40411,
                ));
            }
            return Err(Error::with_http_status(
                ErrorKind::InvalidCameraAccount,
                status,
            ));
        }
        if status != 200 {
            return Err(Error::with_http_status(
                ErrorKind::MalformedResponse,
                status,
            ));
        }
        match parse_login_step1(&resp1, &cnonce, creds)? {
            LoginStep1Outcome::Authenticated { stok } => {
                self.legacy_session = Some(LegacySession::new_unencrypted(stok));
                Ok(())
            }
            LoginStep1Outcome::NeedDigestPasswd {
                request,
                device_nonce,
                algorithm,
            } => {
                let step2_bytes = serde_json::to_vec(&request)?;
                let (status2, resp2) = self.post_bytes("/", &[], None, &step2_bytes)?;
                if status2 != 200 {
                    return Err(Error::with_http_status(
                        ErrorKind::InvalidCameraAccount,
                        status2,
                    ));
                }
                let session = parse_login_step2(&resp2, cnonce, &device_nonce, creds, algorithm)?;
                self.legacy_session = Some(session);
                Ok(())
            }
        }
    }

    fn execute_klap(
        &mut self,
        creds: &KlapCredentials,
        fixed_version: Option<KlapVersion>,
        request: &Value,
    ) -> Result<Value, Error> {
        if self.klap_session.is_none() {
            self.login_klap(creds, fixed_version)?;
        }
        let session = self
            .klap_session
            .as_mut()
            .expect("klap session initialized");
        let cookie = session.session_cookie().map(str::to_owned);
        let (seq, frame) = session.prepare_request(request)?;
        let path = format!("/app/request?seq={seq}");
        let (status, body) = self.post_bytes(&path, &[], cookie.as_deref(), &frame)?;
        if status == 403 || status == 401 {
            return Err(Error::with_http_status(ErrorKind::SessionExpired, status));
        }
        if status != 200 {
            return Err(Error::with_http_status(
                ErrorKind::MalformedResponse,
                status,
            ));
        }
        self.klap_session
            .as_ref()
            .expect("klap session active")
            .decode_response(seq, &body)
    }

    fn login_klap(
        &mut self,
        creds: &KlapCredentials,
        fixed_version: Option<KlapVersion>,
    ) -> Result<(), Error> {
        let target = fixed_version.or(self.klap_version);
        if let Some(version) = target {
            let session = self.perform_klap_handshake(version, creds)?;
            self.klap_version = Some(version);
            self.klap_session = Some(session);
            return Ok(());
        }
        match self.perform_klap_handshake(KlapVersion::V1, creds) {
            Ok(session) => {
                self.klap_version = Some(KlapVersion::V1);
                self.klap_session = Some(session);
                Ok(())
            }
            Err(err) if should_fallback_v1_to_v2(err.http_status(), &err) => {
                let session = self.perform_klap_handshake(KlapVersion::V2, creds)?;
                self.klap_version = Some(KlapVersion::V2);
                self.klap_session = Some(session);
                Ok(())
            }
            Err(err) => Err(err),
        }
    }

    fn perform_klap_handshake(
        &mut self,
        version: KlapVersion,
        creds: &KlapCredentials,
    ) -> Result<KlapSession, Error> {
        let local_seed: [u8; 16] = rand::random();
        let (hs1_body, pending1) = start_handshake1(version, local_seed, creds);
        let deadline = Instant::now() + self.request_timeout;
        let (status1, cookie, resp1) =
            self.post_raw("/app/handshake1", &[], None, &hs1_body, deadline)?;
        if status1 != 200 {
            return Err(Error::with_http_status(
                ErrorKind::InvalidAccountSecret,
                status1,
            ));
        }
        let (hs2_body, pending2) = finish_handshake1(pending1, &resp1, cookie.clone())?;
        let (status2, _, _) = self.post_raw(
            "/app/handshake2",
            &[],
            cookie.as_deref(),
            &hs2_body,
            deadline,
        )?;
        finish_handshake2(pending2, status2)
    }

    fn post_bytes(
        &mut self,
        path: &str,
        extra_headers: &[(&str, String)],
        cookie: Option<&str>,
        body: &[u8],
    ) -> Result<(u16, Vec<u8>), Error> {
        let deadline = Instant::now() + self.request_timeout;
        let (status, _, bytes) = self.post_raw(path, extra_headers, cookie, body, deadline)?;
        Ok((status, bytes))
    }

    fn post_raw(
        &mut self,
        path: &str,
        extra_headers: &[(&str, String)],
        cookie: Option<&str>,
        body: &[u8],
        deadline: Instant,
    ) -> Result<(u16, Option<String>, Vec<u8>), Error> {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| Error::new(ErrorKind::Timeout))?;
        self.control.set_deadline(Some(deadline));
        let agent = self.ensure_agent();
        let uri = format!("{}{}", self.origin, path);
        let mut req = ureq::http::Request::builder()
            .method("POST")
            .uri(&uri)
            .header("accept-encoding", "identity")
            .header("content-type", "application/json; charset=UTF-8")
            .header("requestByApp", "true");
        if let Some(val) = cookie {
            req = req.header("Cookie", format!("TP_SESSIONID={val}"));
        }
        for (name, val) in extra_headers {
            req = req.header(*name, val.as_str());
        }
        let wire = req
            .body(body)
            .map_err(|_| Error::new(ErrorKind::InvalidInput))?;
        let response = wire
            .with_agent(&agent)
            .configure()
            .timeout_global(Some(remaining))
            .timeout_recv_response(None)
            .run()?;
        let status = response.status().as_u16();
        let set_cookie = extract_tp_session_cookie(
            response
                .headers()
                .get_all("set-cookie")
                .iter()
                .filter_map(|v| v.to_str().ok()),
        );
        let mut out = Vec::with_capacity(TRANSPORT_BUFFER_BYTES.min(JSON_BODY_MAX));
        response
            .into_body()
            .into_with_config()
            .reader()
            .take(JSON_BODY_MAX as u64 + 1)
            .read_to_end(&mut out)?;
        if out.len() > JSON_BODY_MAX {
            return Err(Error::new(ErrorKind::LimitExceeded));
        }
        Ok((status, set_cookie, out))
    }
}

fn run_worker(rx: Receiver<WorkerCommand>, mut state: WorkerState) {
    for command in rx {
        match command {
            WorkerCommand::Execute {
                request,
                idempotency,
                reply,
            } => {
                let result = state.execute(&request, idempotency);
                let _ = reply.send(result);
            }
        }
    }
}

fn check_response_ok(resp: &Value) -> Result<(), Error> {
    let code = resp.get("error_code").and_then(Value::as_i64).unwrap_or(0);
    if code != 0 {
        return Err(Error::from_vendor_code(code, None));
    }
    Ok(())
}

fn random_hex_nonce(bytes: usize) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes * 2);
    for _ in 0..bytes {
        let byte: u8 = rand::random();
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn validate_origin(origin: &str) -> Result<String, Error> {
    if origin.len() > 4096
        || origin.contains(['@', '\\', '#'])
        || origin.chars().any(char::is_whitespace)
        || origin.bytes().any(|b| b.is_ascii_control())
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    let parsed = url::Url::parse(origin).map_err(|_| Error::new(ErrorKind::InvalidInput))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(Error::new(ErrorKind::InvalidInput));
    }
    Ok(parsed.origin().ascii_serialization())
}

#[derive(Clone)]
struct CancelControl {
    cancelled: Arc<dyn Fn() -> bool + Send + Sync>,
    deadline: Arc<Mutex<Option<Instant>>>,
}

impl CancelControl {
    fn new(cancelled: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self {
            cancelled,
            deadline: Arc::new(Mutex::new(None)),
        }
    }

    fn set_deadline(&self, deadline: Option<Instant>) {
        *self.deadline.lock().expect("deadline mutex not poisoned") = deadline;
    }

    fn check(&self) -> Result<(), ureq::Error> {
        if (self.cancelled)() {
            return Err(ureq::Error::Other(Box::new(Error::new(
                ErrorKind::Cancelled,
            ))));
        }
        if self
            .deadline
            .lock()
            .expect("deadline mutex not poisoned")
            .is_some_and(|d| Instant::now() >= d)
        {
            return Err(ureq::Error::Timeout(ureq::Timeout::Global));
        }
        Ok(())
    }
}

#[derive(Clone)]
struct InterruptibleConnector(CancelControl);

impl fmt::Debug for InterruptibleConnector {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InterruptibleConnector")
            .finish_non_exhaustive()
    }
}

impl<Inner: Transport> Connector<Inner> for InterruptibleConnector {
    type Out = GuardedTransport<Inner>;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<Inner>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        self.0.check()?;
        Ok(chained.map(|inner| GuardedTransport {
            inner,
            control: self.0.clone(),
        }))
    }
}

struct GuardedTransport<Inner> {
    inner: Inner,
    control: CancelControl,
}

impl<Inner: Transport> fmt::Debug for GuardedTransport<Inner> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GuardedTransport")
            .finish_non_exhaustive()
    }
}

impl<Inner: Transport> Transport for GuardedTransport<Inner> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        self.control.check()?;
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        let timeout = timeout.for_read();
        let deadline = timeout.not_zero().map(|d| Instant::now() + *d);
        loop {
            self.control.check()?;
            let remaining = deadline.map_or(POLL_INTERVAL, |d| {
                d.saturating_duration_since(Instant::now())
            });
            if remaining.is_zero() {
                return Err(ureq::Error::Timeout(timeout.reason));
            }
            let slice = NextTimeout {
                after: remaining.min(POLL_INTERVAL).into(),
                ..timeout
            };
            match self.inner.await_input(slice) {
                Err(ureq::Error::Timeout(_)) => {}
                result => return result,
            }
        }
    }

    fn is_open(&mut self) -> bool {
        self.control.check().is_ok() && self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_rejects_http_for_legacy_https_or_pinned_tls() {
        let legacy = CameraCredentials::new("Admin1", "secret").unwrap();
        let Err(err) = ControlClient::builder(
            "http://127.0.0.1:443",
            ControlTransport::LegacyHttps(legacy),
        )
        .tls_policy(TlsPolicy::InsecureLocal)
        .build() else {
            panic!("http legacy builder must fail");
        };
        assert_eq!(err.kind(), ErrorKind::InvalidInput);

        let klap = KlapCredentials::new("user@example.invalid", "secret").unwrap();
        let Err(err) = ControlClient::builder(
            "http://127.0.0.1:80",
            ControlTransport::KlapV2(klap.clone()),
        )
        .tls_policy(TlsPolicy::PinnedSha256([0xAA; 32]))
        .build() else {
            panic!("http pinned builder must fail");
        };
        assert_eq!(err.kind(), ErrorKind::InvalidInput);

        assert!(
            ControlClient::builder("http://127.0.0.1:80", ControlTransport::KlapAuto(klap))
                .tls_policy(TlsPolicy::Strict)
                .build()
                .is_ok()
        );
    }
}
