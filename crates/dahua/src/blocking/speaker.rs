use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{
    ConnectionDetails, Connector, NativeTlsConnector, NextTimeout, TcpConnector, Transport,
};

use super::interrupt::{Control, Interruptible};
use super::{Client, STREAM_LIFETIME_MAX, agent_config};
use crate::audio::{
    AUDIO_FRAME_BYTES_MAX, G711Codec, POST_AUDIO_HEAD_BYTES_MAX, TalkbackSelection,
    encode_http_chunk, post_audio_request_head, validate_g711_chunk,
};
use crate::error::{Error, Kind};
use crate::{CONNECT_TIMEOUT, REQUEST_TIMEOUT, Request};

const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const RESPONSE_PEEK_BYTES_MAX: usize = 4096;

#[derive(Clone, Default)]
struct CaptureAndAbort(Arc<Mutex<Option<Box<dyn Transport>>>>);

impl CaptureAndAbort {
    fn take(&self) -> Option<Box<dyn Transport>> {
        self.0
            .lock()
            .expect("Dahua speaker capture mutex is not poisoned")
            .take()
    }
}

impl fmt::Debug for CaptureAndAbort {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CaptureAndAbort")
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct CapturedSignal;

impl fmt::Display for CapturedSignal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("captured raw transport")
    }
}

impl std::error::Error for CapturedSignal {}

impl<Inner: Transport> Connector<Inner> for CaptureAndAbort {
    type Out = Inner;

    fn connect(
        &self,
        _: &ConnectionDetails,
        chained: Option<Inner>,
    ) -> Result<Option<Self::Out>, ureq::Error> {
        let Some(transport) = chained else {
            return Ok(None);
        };
        *self
            .0
            .lock()
            .expect("Dahua speaker capture mutex is not poisoned") = Some(Box::new(transport));
        Err(ureq::Error::Other(Box::new(CapturedSignal)))
    }
}

/// Separate-connection G.711 talkback upload handle with mandatory close on stop or drop.
///
/// Writes HTTP/1.1 chunked `audio.cgi?action=postAudio&httptype=singlepart` audio
/// frames outside the ordinary HTTP connection pool. Call [`Self::close`] to observe
/// server status and close errors; dropping the handle sends the final chunk and
/// closes the underlying transport.
pub struct Speaker {
    transport: Option<Box<dyn Transport>>,
    selection: TalkbackSelection,
    control: Control,
    deadline: Instant,
    next_send: Instant,
    remaining_bytes: u64,
    closed: bool,
}

impl Client {
    /// Opens a dedicated talkback upload connection for the negotiated G.711 selection.
    ///
    /// # Errors
    /// Rejects invalid lifetimes, cancellation, authentication challenges, or transport failures.
    pub fn open_speaker(
        &mut self,
        selection: TalkbackSelection,
        lifetime: Duration,
    ) -> Result<Speaker, Error> {
        if lifetime.is_zero() || lifetime > STREAM_LIFETIME_MAX {
            return Err(Error::new(Kind::InvalidInput));
        }
        if (self.cancelled)() {
            return Err(Error::new(Kind::Cancelled));
        }
        let deadline = Instant::now() + lifetime;
        let setup_deadline = deadline.min(Instant::now() + REQUEST_TIMEOUT);
        let probe = Request::get_audio_output_collect()?;
        if self.session.authorization(&probe, "probe")?.is_none() {
            let _ = self.open(&probe, Some(setup_deadline), &self.agent.clone())?;
        }
        let request =
            Request::post_audio(selection.channel, selection.codec, selection.sample_rate_hz)?;
        let client_nonce = format!("{:032x}", rand::random::<u128>());
        let authorization = self.session.authorization(&request, &client_nonce)?;
        let control = Control::new(Arc::clone(&self.cancelled), Some(setup_deadline));
        let mut transport = connect_dedicated_transport(
            &self.origin,
            control.clone(),
            self.allow_self_signed_tls,
            setup_deadline,
        )?;
        let host_header = origin_host_header(&self.origin)?;
        let head = post_audio_request_head(
            &host_header,
            selection.channel,
            selection.codec,
            authorization.as_ref(),
            true,
            None,
        )?;
        write_all_to_transport(
            &mut *transport,
            head.as_bytes(),
            POST_AUDIO_HEAD_BYTES_MAX,
            &control,
            setup_deadline,
            ureq::Timeout::SendRequest,
        )?;
        control.set_deadline(Some(deadline));
        let remaining_bytes = budget_bytes(deadline, selection.sample_rate_hz)?;
        Ok(Speaker {
            transport: Some(transport),
            selection,
            control,
            deadline,
            next_send: Instant::now(),
            remaining_bytes,
            closed: false,
        })
    }
}

impl Speaker {
    /// Returns the negotiated talkback channel, codec, and sample rate.
    pub const fn selection(&self) -> TalkbackSelection {
        self.selection
    }

    /// Returns the G.711 codec used on this talkback connection.
    pub const fn codec(&self) -> G711Codec {
        self.selection.codec
    }

    /// Sends 1..1600 G.711 samples as one chunked HTTP frame with sample-rate pacing.
    ///
    /// A failed write closes the underlying connection immediately and is never retried.
    ///
    /// # Errors
    /// Rejects empty or oversized frames, budget exhaustion, cancellation, timeouts, and I/O errors.
    pub fn send(&mut self, samples: &[u8]) -> Result<(), Error> {
        let result = self.send_inner(samples);
        if result.is_err() {
            self.abort_transport();
        }
        result
    }

    /// Sends the terminating chunk, validates the HTTP status if received, and closes the socket.
    ///
    /// # Errors
    /// Returns authentication, device, protocol, timeout, cancellation, or transport errors.
    pub fn close(mut self) -> Result<(), Error> {
        self.finish_stream()
    }

    fn send_inner(&mut self, samples: &[u8]) -> Result<(), Error> {
        if self.closed {
            return Err(Error::new(Kind::Cancelled));
        }
        validate_g711_chunk(samples)?;
        self.control.set_deadline(Some(self.deadline));
        self.control.check().map_err(Error::from)?;
        if samples.len() as u64 > self.remaining_bytes {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        while Instant::now() < self.next_send {
            self.control.check().map_err(Error::from)?;
            std::thread::park_timeout(
                self.next_send
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(25)),
            );
        }
        self.control.check().map_err(Error::from)?;
        let chunk = encode_http_chunk(samples)?;
        let send_started = Instant::now();
        let write_deadline = self.deadline.min(send_started + WRITE_TIMEOUT);
        self.control.set_deadline(Some(write_deadline));
        let transport = self
            .transport
            .as_mut()
            .ok_or_else(|| Error::new(Kind::Cancelled))?;
        write_all_to_transport(
            &mut **transport,
            &chunk,
            AUDIO_FRAME_BYTES_MAX + 64,
            &self.control,
            write_deadline,
            ureq::Timeout::SendBody,
        )?;
        self.control.set_deadline(Some(self.deadline));
        self.remaining_bytes -= samples.len() as u64;
        let frame_duration = Duration::from_micros(
            (samples.len() as u64 * 1_000_000) / u64::from(self.selection.sample_rate_hz),
        );
        self.next_send = advance_clock(self.next_send, send_started, frame_duration);
        Ok(())
    }

    fn finish_stream(&mut self) -> Result<(), Error> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        let Some(mut transport) = self.transport.take() else {
            return Ok(());
        };
        let close_deadline = Instant::now() + CLOSE_TIMEOUT;
        // Shutdown cancellation must not skip sending the HTTP chunked terminator.
        self.control.begin_close(close_deadline);
        write_all_to_transport(
            &mut *transport,
            b"0\r\n\r\n",
            AUDIO_FRAME_BYTES_MAX + 64,
            &self.control,
            close_deadline,
            ureq::Timeout::SendBody,
        )?;
        read_close_response(&mut *transport, &self.control, close_deadline)
    }

    fn abort_transport(&mut self) {
        self.closed = true;
        self.transport.take();
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        if !self.closed {
            let _ = self.finish_stream();
        }
    }
}

impl fmt::Debug for Speaker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Speaker")
            .field("selection", &self.selection)
            .field("remaining_bytes", &self.remaining_bytes)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

fn connect_dedicated_transport(
    origin: &str,
    control: Control,
    allow_self_signed_tls: bool,
    deadline: Instant,
) -> Result<Box<dyn Transport>, Error> {
    let capture = CaptureAndAbort::default();
    let connector =
        ().chain(TcpConnector::default())
            .chain(Interruptible::new(control))
            .chain(NativeTlsConnector::default())
            .chain(capture.clone());
    let agent = ureq::Agent::with_parts(
        agent_config(0, allow_self_signed_tls),
        connector,
        DefaultResolver::default(),
    );
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|duration| !duration.is_zero())
        .unwrap_or(CONNECT_TIMEOUT);
    let result = agent
        .get(origin)
        .config()
        .timeout_global(Some(remaining))
        .build()
        .call();
    if let Some(transport) = capture.take() {
        return Ok(transport);
    }
    match result {
        Ok(_) => Err(Error::new(Kind::Protocol)),
        Err(error) => Err(Error::from(error)),
    }
}

fn write_all_to_transport(
    transport: &mut dyn Transport,
    mut bytes: &[u8],
    max_bytes: usize,
    control: &Control,
    deadline: Instant,
    reason: ureq::Timeout,
) -> Result<(), Error> {
    if bytes.len() > max_bytes {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    while !bytes.is_empty() {
        control.check().map_err(Error::from)?;
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| Error::new(Kind::Timeout))?;
        let chunk_len = {
            let output = transport.buffers().output();
            let count = bytes.len().min(output.len());
            if count == 0 {
                return Err(Error::new(Kind::ResponseTooLarge));
            }
            output[..count].copy_from_slice(&bytes[..count]);
            count
        };
        transport
            .transmit_output(
                chunk_len,
                NextTimeout {
                    after: remaining.into(),
                    reason,
                    ..NextTimeout::default()
                },
            )
            .map_err(Error::from)?;
        bytes = &bytes[chunk_len..];
    }
    Ok(())
}

fn read_close_response(
    transport: &mut dyn Transport,
    control: &Control,
    deadline: Instant,
) -> Result<(), Error> {
    let mut response_bytes = Vec::new();
    while response_bytes.len() < RESPONSE_PEEK_BYTES_MAX {
        control.check().map_err(Error::from)?;
        let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
        else {
            return Err(Error::new(Kind::Timeout));
        };
        let timeout = NextTimeout {
            after: remaining.into(),
            reason: ureq::Timeout::RecvResponse,
            ..NextTimeout::default()
        };
        let got_more = transport.await_input(timeout).map_err(Error::from)?;
        let input = transport.buffers().input();
        let available = input.len();
        if available > 0 {
            let take = available.min(RESPONSE_PEEK_BYTES_MAX - response_bytes.len());
            response_bytes.extend_from_slice(&input[..take]);
            transport.buffers().input_consume(take);
            if let Some(status) = parse_http_status(&response_bytes)? {
                return map_close_status(status);
            }
        }
        if !got_more {
            break;
        }
    }
    if response_bytes.is_empty() {
        return Ok(());
    }
    let status = parse_http_status(&response_bytes)?.ok_or_else(|| Error::new(Kind::Protocol))?;
    map_close_status(status)
}

fn parse_http_status(bytes: &[u8]) -> Result<Option<u16>, Error> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut resp = httparse::Response::new(&mut headers);
    match resp.parse(bytes) {
        Ok(httparse::Status::Complete(_)) => resp
            .code
            .ok_or_else(|| Error::new(Kind::Protocol))
            .map(Some),
        Ok(httparse::Status::Partial) => Ok(None),
        Err(_) => Err(Error::new(Kind::Protocol)),
    }
}

const fn map_close_status(status: u16) -> Result<(), Error> {
    if status >= 200 && status < 300 {
        Ok(())
    } else if status == 401 || status == 403 {
        Err(Error::with_http_status(Kind::Authentication, status))
    } else if status == 404 {
        Err(Error::with_http_status(Kind::NotFound, status))
    } else if status == 429 {
        Err(Error::with_http_status(Kind::RateLimited, status))
    } else if status == 501 {
        Err(Error::with_http_status(Kind::Unsupported, status))
    } else if status == 400 {
        Err(Error::with_http_status(Kind::InvalidInput, status))
    } else {
        Err(Error::with_http_status(Kind::DeviceError, status))
    }
}

fn origin_host_header(origin: &str) -> Result<String, Error> {
    let parsed = url::Url::parse(origin).map_err(|_| Error::new(Kind::InvalidInput))?;
    let host = parsed
        .host_str()
        .ok_or_else(|| Error::new(Kind::InvalidInput))?;
    Ok(parsed
        .port()
        .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")))
}

fn budget_bytes(deadline: Instant, sample_rate_hz: u32) -> Result<u64, Error> {
    let micros = u64::try_from(
        deadline
            .saturating_duration_since(Instant::now())
            .as_micros(),
    )
    .map_err(|_| Error::new(Kind::ResponseTooLarge))?;
    Ok((micros / 1_000_000).saturating_mul(u64::from(sample_rate_hz)) + u64::from(sample_rate_hz))
}

fn advance_clock(scheduled: Instant, started: Instant, duration: Duration) -> Instant {
    if started.saturating_duration_since(scheduled) > Duration::from_millis(200) {
        started + duration
    } else {
        scheduled + duration
    }
}
