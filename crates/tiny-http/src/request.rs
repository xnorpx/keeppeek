use std::io::Error as IoError;
use std::io::{self, BufWriter, Cursor, ErrorKind, IoSlice, Read, Write};

use std::fmt;
use std::net::SocketAddr;
use std::str::FromStr;

use std::sync::mpsc::Sender;

use crate::client::contains_ignore_ascii_case;
use crate::response::{TransferEncoding, parse_requested_transfer_encoding, raw_print_bytes};
use crate::response_abort::ResponseWriter;
use crate::util::{EqualReader, FusedReader, RefinedTcpStream, SequentialWriter};
use crate::{HTTPVersion, Header, Method, Response, ResponseAbortHandle, connection::Connection};
use chunked_transfer::Decoder;

type ConnectionWriter = SequentialWriter<BufWriter<RefinedTcpStream>>;

enum RequestWriter {
    Sequential(ConnectionWriter),
    Aborted(Box<ResponseWriter<ConnectionWriter>>),
    Boxed(Box<dyn Write + Send + 'static>),
}

impl RequestWriter {
    fn poison(&self) {
        if let Self::Sequential(writer) = self {
            writer.poison();
        }
    }

    fn into_boxed(self) -> Box<dyn Write + Send + 'static> {
        match self {
            Self::Sequential(writer) => Box::new(writer),
            Self::Aborted(writer) => writer,
            Self::Boxed(writer) => writer,
        }
    }
}

enum ResponseAbortState {
    None,
    Lazy(Connection, std::time::Duration),
    Active(ResponseAbortHandle),
}

impl Write for RequestWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Sequential(writer) => writer.write(buf),
            Self::Aborted(writer) => writer.write(buf),
            Self::Boxed(writer) => writer.write(buf),
        }
    }

    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        match self {
            Self::Sequential(writer) => writer.write_vectored(bufs),
            Self::Aborted(writer) => writer.write_vectored(bufs),
            Self::Boxed(writer) => writer.write_vectored(bufs),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Sequential(writer) => writer.flush(),
            Self::Aborted(writer) => writer.flush(),
            Self::Boxed(writer) => writer.flush(),
        }
    }
}

/// Represents an HTTP request made by a client.
///
/// A `Request` object is what is produced by the server, and is your what
/// your code must analyse and answer.
///
/// This object implements the `Send` trait, therefore you can dispatch your requests to
/// worker threads.
///
/// # Pipelining
///
/// If a client sends multiple requests in a row (without waiting for the response), then you will
/// get multiple `Request` objects simultaneously. This is called *requests pipelining*.
/// Tiny-http automatically reorders the responses so that you don't need to worry about the order
/// in which you call `respond` or `into_writer`.
///
/// This mechanic is disabled if:
///
///  - The body of a request is large enough (handling requires pipelining requires storing the
///    body of the request in a buffer ; if the body is too big, tiny-http will avoid doing that)
///  - A request sends a `Expect: 100-continue` header (which means that the client waits to
///    know whether its body will be processed before sending it)
///  - A request sends a `Connection: close` header or `Connection: upgrade` header (used for
///    websockets), which indicates that this is the last request that will be received on this
///    connection
///
/// # Automatic cleanup
///
/// If a `Request` object is destroyed without `into_writer` or `respond` being called,
/// an empty response with a 500 status code (internal server error) will automatically be
/// sent back to the client.
/// This means that if your code fails during the handling of a request, this "internal server
/// error" response will automatically be sent during the stack unwinding.
///
/// # Testing
///
/// If you want to build fake requests to test your server, use [`TestRequest`](crate::test::TestRequest).
pub struct Request {
    // where to read the body from
    data_reader: Option<Box<dyn Read + Send + 'static>>,

    // if this writer is empty, then the request has been answered
    response_writer: Option<RequestWriter>,
    response_abort: ResponseAbortState,

    remote_addr: Option<SocketAddr>,

    // true if HTTPS, false if HTTP
    secure: bool,

    method: Method,

    path: String,

    http_version: HTTPVersion,

    headers: Vec<Header>,

    requested_te: Option<TransferEncoding>,

    body_length: Option<usize>,

    // true if a `100 Continue` response must be sent when `as_reader()` is called
    must_send_continue: bool,

    // If Some, a message must be sent after responding
    notify_when_responded: Option<Sender<()>>,
}

struct NotifyOnDrop<R> {
    sender: Sender<()>,
    inner: R,
}

impl<R: Read> Read for NotifyOnDrop<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}
impl<R: Write> Write for NotifyOnDrop<R> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.inner.write(buf)
    }
    fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
        self.inner.write_vectored(bufs)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl<R> Drop for NotifyOnDrop<R> {
    fn drop(&mut self) {
        self.sender.send(()).unwrap();
    }
}

/// Error that can happen when building a `Request` object.
#[derive(Debug)]
pub enum RequestCreationError {
    /// The client sent an `Expect` header that was not recognized by tiny-http.
    ExpectationFailed,

    /// Error while reading data from the socket during the creation of the `Request`.
    CreationIoError(IoError),
}

impl From<IoError> for RequestCreationError {
    fn from(err: IoError) -> Self {
        Self::CreationIoError(err)
    }
}

/// Builds a new request.
///
/// After the request line and headers have been read from the socket, a new `Request` object
/// is built.
///
/// You must pass a `Read` that will allow the `Request` object to read from the incoming data.
/// It is the responsibility of the `Request` to read only the data of the request and not further.
///
/// The `Write` object will be used by the `Request` to write the response.
#[allow(clippy::too_many_arguments)]
pub fn new_request<R, W>(
    secure: bool,
    method: Method,
    path: String,
    version: HTTPVersion,
    headers: Vec<Header>,
    remote_addr: Option<SocketAddr>,
    source_data: R,
    writer: W,
) -> Result<Request, RequestCreationError>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    new_request_inner(
        secure,
        method,
        path,
        version,
        headers,
        remote_addr,
        source_data,
        RequestWriter::Boxed(Box::new(writer)),
        None,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal constructor forwards parsed HTTP request fields directly"
)]
pub fn new_connection_request<R>(
    secure: bool,
    method: Method,
    path: String,
    version: HTTPVersion,
    headers: Vec<Header>,
    remote_addr: Option<SocketAddr>,
    source_data: R,
    writer: ConnectionWriter,
    abort_config: Option<(Connection, std::time::Duration)>,
) -> Result<Request, RequestCreationError>
where
    R: Read + Send + 'static,
{
    new_request_inner(
        secure,
        method,
        path,
        version,
        headers,
        remote_addr,
        source_data,
        RequestWriter::Sequential(writer),
        abort_config,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal helper shares request construction across connection and raw inputs"
)]
fn new_request_inner<R>(
    secure: bool,
    method: Method,
    path: String,
    version: HTTPVersion,
    headers: Vec<Header>,
    remote_addr: Option<SocketAddr>,
    source_data: R,
    response_writer: RequestWriter,
    response_abort_config: Option<(Connection, std::time::Duration)>,
) -> Result<Request, RequestCreationError>
where
    R: Read + Send + 'static,
{
    let has_transfer_encoding = headers.iter().any(|h| h.field.equiv("Transfer-Encoding"));
    let content_length = if has_transfer_encoding {
        // Ignore Content-Length when Transfer-Encoding is present (RFC 7230).
        None
    } else {
        headers
            .iter()
            .find(|h| h.field.equiv("Content-Length"))
            .and_then(|h| FromStr::from_str(h.value.as_str()).ok())
    };
    let expects_continue = match headers
        .iter()
        .find(|h| h.field.equiv("Expect"))
        .map(|h| h.value.as_str())
    {
        None => false,
        Some(v) if v.eq_ignore_ascii_case("100-continue") => true,
        _ => return Err(RequestCreationError::ExpectationFailed),
    };
    let reader = build_body_reader(
        &headers,
        has_transfer_encoding,
        content_length,
        expects_continue,
        source_data,
    )?;
    let requested_te = parse_requested_transfer_encoding(&headers);

    let response_abort = match response_abort_config {
        Some((connection, timeout)) => ResponseAbortState::Lazy(connection, timeout),
        None => ResponseAbortState::None,
    };

    Ok(Request {
        data_reader: Some(reader),
        response_writer: Some(response_writer),
        response_abort,
        remote_addr,
        secure,
        method,
        path,
        http_version: version,
        headers,
        requested_te,
        body_length: content_length,
        must_send_continue: expects_continue,
        notify_when_responded: None,
    })
}

fn build_body_reader<R: Read + Send + 'static>(
    headers: &[Header],
    has_transfer_encoding: bool,
    content_length: Option<usize>,
    expects_continue: bool,
    mut source_data: R,
) -> Result<Box<dyn Read + Send + 'static>, RequestCreationError> {
    let connection_upgrade = headers
        .iter()
        .filter(|h| h.field.equiv("Connection"))
        .any(|h| contains_ignore_ascii_case(h.value.as_str(), b"upgrade"));
    if connection_upgrade {
        return Ok(Box::new(source_data));
    }
    if let Some(content_length) = content_length {
        if content_length == 0 {
            return Ok(Box::new(io::empty()));
        }
        if headers.iter().any(|header| {
            header.field.equiv("Connection") && header.value.as_str().eq_ignore_ascii_case("close")
        }) {
            return Ok(Box::new(source_data.take(content_length as u64)));
        }
        if content_length <= 1024 && !expects_continue {
            let mut buffer = vec![0; content_length];
            let mut offset = 0;
            while offset != content_length {
                let read = source_data.read(&mut buffer[offset..])?;
                if read == 0 {
                    let info = "Connection has been closed before we received enough data";
                    return Err(RequestCreationError::CreationIoError(IoError::new(
                        ErrorKind::ConnectionAborted,
                        info,
                    )));
                }
                offset += read;
            }
            return Ok(Box::new(Cursor::new(buffer)));
        }
        let (data_reader, _) = EqualReader::new(source_data, content_length);
        return Ok(Box::new(FusedReader::new(data_reader)));
    }
    if has_transfer_encoding {
        return Ok(Box::new(FusedReader::new(Decoder::new(source_data))));
    }
    Ok(Box::new(io::empty()))
}

impl Request {
    /// Returns a handle that stops this response until its writer closes.
    /// Synthetic requests have no underlying connection and return None.
    pub fn response_abort_handle(&mut self) -> Option<ResponseAbortHandle> {
        match &self.response_abort {
            ResponseAbortState::Active(handle) => return Some(handle.clone()),
            ResponseAbortState::None => return None,
            ResponseAbortState::Lazy(_, _) => {}
        }
        let writer = self.response_writer.take()?;
        let ResponseAbortState::Lazy(connection, timeout) =
            std::mem::replace(&mut self.response_abort, ResponseAbortState::None)
        else {
            unreachable!("checked Lazy abort state above");
        };
        let handle = ResponseAbortHandle::new(connection, timeout);
        self.response_writer = Some(match writer {
            RequestWriter::Sequential(mut inner) => {
                // ResponseWriter owns abort/revocation checks before flushing on drop.
                inner.disable_flush_on_drop();
                RequestWriter::Aborted(Box::new(ResponseWriter::new(inner, handle.clone())))
            }
            RequestWriter::Aborted(inner) => RequestWriter::Aborted(inner),
            RequestWriter::Boxed(inner) => {
                RequestWriter::Boxed(Box::new(ResponseWriter::new(inner, handle.clone())))
            }
        });
        self.response_abort = ResponseAbortState::Active(handle.clone());
        Some(handle)
    }

    /// Returns true if the request was made through HTTPS.
    #[inline]
    pub const fn secure(&self) -> bool {
        self.secure
    }

    /// Returns the method requested by the client (eg. `GET`, `POST`, etc.).
    #[inline]
    pub const fn method(&self) -> &Method {
        &self.method
    }

    /// Returns the resource requested by the client.
    #[inline]
    pub fn url(&self) -> &str {
        &self.path
    }

    /// Moves the request URL out of this request without cloning.
    #[inline]
    pub fn take_url(&mut self) -> String {
        std::mem::take(&mut self.path)
    }

    /// Returns a list of all headers sent by the client.
    #[inline]
    pub fn headers(&self) -> &[Header] {
        &self.headers
    }

    /// Moves the parsed headers out of this request without cloning.
    #[inline]
    pub fn take_headers(&mut self) -> Vec<Header> {
        std::mem::take(&mut self.headers)
    }

    /// Returns the HTTP version of the request.
    #[inline]
    pub const fn http_version(&self) -> &HTTPVersion {
        &self.http_version
    }

    /// Returns the length of the body in bytes.
    ///
    /// Returns `None` if the length is unknown.
    #[inline]
    pub const fn body_length(&self) -> Option<usize> {
        self.body_length
    }

    /// Returns the address of the client that sent this request.
    ///
    /// The address is always `Some` for TCP listeners, but always `None` for UNIX listeners
    /// (as the remote address of a UNIX client is almost always unnamed).
    ///
    /// Note that this is gathered from the socket. If you receive the request from a proxy,
    /// this function will return the address of the proxy and not the address of the actual
    /// user.
    #[inline]
    pub const fn remote_addr(&self) -> Option<&SocketAddr> {
        self.remote_addr.as_ref()
    }

    /// Sends a response with a `Connection: upgrade` header, then turns the `Request` into a `Stream`.
    ///
    /// The main purpose of this function is to support websockets.
    /// If you detect that the request wants to use some kind of protocol upgrade, you can
    ///  call this function to obtain full control of the socket stream.
    ///
    /// If you call this on a non-websocket request, tiny-http will wait until this `Stream` object
    ///  is destroyed before continuing to read or write on the socket. Therefore you should always
    ///  destroy it as soon as possible.
    pub fn upgrade<R: Read>(
        mut self,
        protocol: &str,
        response: Response<R>,
    ) -> Box<dyn ReadWrite + Send> {
        use crate::util::CustomStream;

        response
            .raw_print_with_te(
                self.response_writer.as_mut().unwrap().by_ref(),
                self.http_version.clone(),
                self.requested_te,
                false,
                Some(protocol),
            )
            .ok(); // TODO: unused result

        self.response_writer.as_mut().unwrap().flush().ok(); // TODO: unused result

        let stream = CustomStream::new(
            self.extract_reader_impl(),
            self.extract_writer_impl().into_boxed(),
        );
        if let Some(sender) = self.notify_when_responded.take() {
            let stream = NotifyOnDrop {
                sender,
                inner: stream,
            };
            Box::new(stream) as Box<dyn ReadWrite + Send>
        } else {
            Box::new(stream) as Box<dyn ReadWrite + Send>
        }
    }

    /// Allows to read the body of the request.
    ///
    /// # Example
    ///
    /// ```no_run
    /// # extern crate tiny_http;
    /// # use std::io::Read;
    /// # fn get_content_type(_: &tiny_http::Request) -> &'static str { "" }
    /// # fn main() {
    /// # let server = tiny_http::Server::http("0.0.0.0:0").unwrap();
    /// let mut request = server.recv().unwrap();
    ///
    /// if get_content_type(&request) == "application/json" {
    ///     let mut content = String::new();
    ///     request.as_reader().read_to_string(&mut content).unwrap();
    ///     println!("{content}");
    /// }
    /// # }
    /// ```
    ///
    /// If the client sent a `Expect: 100-continue` header with the request, calling this
    ///  function will send back a `100 Continue` response.
    #[inline]
    pub fn as_reader(&mut self) -> &mut dyn Read {
        if self.must_send_continue {
            write!(
                self.response_writer.as_mut().unwrap(),
                "HTTP/{} 100 Continue\r\n\r\n",
                self.http_version,
            )
            .ok();
            self.response_writer.as_mut().unwrap().flush().ok();
            self.must_send_continue = false;
        }

        self.data_reader.as_mut().unwrap()
    }

    /// Turns the `Request` into a writer.
    ///
    /// The writer has a raw access to the stream to the user.
    /// This function is useful for things like CGI.
    ///
    /// Note that the destruction of the `Writer` object may trigger
    /// some events. For exemple if a client has sent multiple requests and the requests
    /// have been processed in parallel, the destruction of a writer will trigger
    /// the writing of the next response.
    /// Therefore you should always destroy the `Writer` as soon as possible.
    #[inline]
    pub fn into_writer(mut self) -> Box<dyn Write + Send + 'static> {
        let writer = self.extract_writer_impl().into_boxed();
        if let Some(sender) = self.notify_when_responded.take() {
            let writer = NotifyOnDrop {
                sender,
                inner: writer,
            };
            Box::new(writer) as Box<dyn Write + Send + 'static>
        } else {
            writer
        }
    }

    /// Extract the response `Writer` object from the Request, dropping this `Writer` has the same side effects
    /// as the object returned by `into_writer` above.
    ///
    /// This may only be called once on a single request.
    fn extract_writer_impl(&mut self) -> RequestWriter {
        assert!(
            self.response_writer.is_some(),
            "response writer was already extracted"
        );
        self.response_writer.take().unwrap()
    }

    /// Extract the body `Reader` object from the Request.
    ///
    /// This may only be called once on a single request.
    fn extract_reader_impl(&mut self) -> Box<dyn Read + Send + 'static> {
        use std::mem;

        assert!(self.data_reader.is_some());

        let mut reader = None;
        mem::swap(&mut self.data_reader, &mut reader);
        reader.unwrap()
    }

    /// Sends a response to this request.
    #[inline]
    pub fn respond<R>(mut self, response: Response<R>) -> Result<(), IoError>
    where
        R: Read,
    {
        let res = self.respond_impl(response);
        if let Some(sender) = self.notify_when_responded.take() {
            sender.send(()).unwrap();
        }
        res
    }

    /// Sends an in-memory response body using vectored I/O without boxing headers or body.
    #[inline]
    pub fn respond_bytes<K, V>(
        mut self,
        status_code: crate::StatusCode,
        headers: &[(K, V)],
        body: &[u8],
    ) -> Result<(), IoError>
    where
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let res = self.respond_bytes_impl(status_code, headers, body);
        if let Some(sender) = self.notify_when_responded.take() {
            sender.send(()).unwrap();
        }
        res
    }

    fn respond_bytes_impl<K, V>(
        &mut self,
        status_code: crate::StatusCode,
        headers: &[(K, V)],
        body: &[u8],
    ) -> Result<(), IoError>
    where
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let mut writer = self.extract_writer_impl();
        let do_not_send_body = self.method == Method::Head;

        let write_result = raw_print_bytes(
            writer.by_ref(),
            &self.http_version,
            self.requested_te,
            status_code,
            headers,
            body,
            do_not_send_body,
        );
        if write_result.is_err() {
            writer.poison();
        }
        Self::ignore_client_closing_errors(write_result)?;

        Self::ignore_client_closing_errors(writer.flush())
    }

    fn respond_impl<R>(&mut self, response: Response<R>) -> Result<(), IoError>
    where
        R: Read,
    {
        let mut writer = self.extract_writer_impl();

        let do_not_send_body = self.method == Method::Head;

        let write_result = response.raw_print_with_te(
            writer.by_ref(),
            self.http_version.clone(),
            self.requested_te,
            do_not_send_body,
            None,
        );
        if write_result.is_err() {
            writer.poison();
        }
        Self::ignore_client_closing_errors(write_result)?;

        Self::ignore_client_closing_errors(writer.flush())
    }

    fn ignore_client_closing_errors(result: io::Result<()>) -> io::Result<()> {
        result.or_else(|err| match err.kind() {
            ErrorKind::BrokenPipe => Ok(()),
            ErrorKind::ConnectionAborted => Ok(()),
            ErrorKind::ConnectionRefused => Ok(()),
            ErrorKind::ConnectionReset => Ok(()),
            _ => Err(err),
        })
    }

    pub(crate) fn with_notify_sender(mut self, sender: Sender<()>) -> Self {
        self.notify_when_responded = Some(sender);
        self
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        write!(
            formatter,
            "Request({} {} from {:?})",
            self.method, self.path, self.remote_addr
        )
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if self.response_writer.is_some() {
            let response = Response::empty(500);
            let _ = self.respond_impl(response); // ignoring any potential error
            if let Some(sender) = self.notify_when_responded.take() {
                sender.send(()).unwrap();
            }
        }
    }
}

/// Dummy trait that regroups the `Read` and `Write` traits.
///
/// Automatically implemented on all types that implement both `Read` and `Write`.
pub trait ReadWrite: Read + Write {}
impl<T> ReadWrite for T where T: Read + Write {}

#[cfg(test)]
mod tests {
    use super::Request;

    #[test]
    fn must_be_send() {
        #![expect(dead_code)]
        fn f<T: Send>(_: &T) {}
        fn bar(rq: &Request) {
            f(rq);
        }
    }
}
