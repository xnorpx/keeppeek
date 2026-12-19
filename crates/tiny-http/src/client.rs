use ascii::AsciiString;

use std::io::Error as IoError;
use std::io::Result as IoResult;
use std::io::{BufRead, BufReader, BufWriter, ErrorKind};

use std::net::SocketAddr;
use std::str::FromStr;

use crate::common::{HTTPVersion, Method};
use crate::util::RefinedTcpStream;
use crate::util::{SequentialReader, SequentialReaderBuilder, SequentialWriterBuilder};
use crate::{Request, connection::Connection};

const MAX_REQUEST_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_HEADER_COUNT: usize = 100;

/// A ClientConnection is an object that will store a socket to a client
/// and return Request objects.
pub struct ClientConnection {
    // address of the client
    remote_addr: IoResult<Option<SocketAddr>>,

    // sequence of Readers to the stream, so that the data is not read in
    //  the wrong order
    source: SequentialReaderBuilder<BufReader<RefinedTcpStream>>,

    // sequence of Writers to the stream, to avoid writing response #2 before
    //  response #1
    sink: SequentialWriterBuilder<BufWriter<RefinedTcpStream>>,

    // Reader to read the next header from
    next_header_source: SequentialReader<BufReader<RefinedTcpStream>>,

    // set to true if we know that the previous request is the last one
    no_more_requests: bool,
    single_request: bool,
    response_connection: Option<(Connection, std::time::Duration)>,

    // true if the connection goes through SSL
    secure: bool,
}

/// Error that can happen when reading a request.
#[derive(Debug)]
enum ReadError {
    WrongRequestLine,
    WrongHeader(HTTPVersion),
    /// the client sent an unrecognized `Expect` header
    ExpectationFailed(HTTPVersion),
    ReadIoError(IoError),
}

impl ClientConnection {
    /// Creates a new `ClientConnection` that takes ownership of the `TcpStream`.
    pub fn new(write_socket: RefinedTcpStream, mut read_socket: RefinedTcpStream) -> Self {
        let remote_addr = read_socket.peer_addr();
        let secure = read_socket.secure();

        let mut source =
            SequentialReaderBuilder::new(BufReader::with_capacity(8 * 1024, read_socket));
        let first_header = source.next().unwrap();

        Self {
            source,
            sink: SequentialWriterBuilder::new(BufWriter::with_capacity(8 * 1024, write_socket)),
            remote_addr,
            next_header_source: first_header,
            no_more_requests: false,
            single_request: false,
            response_connection: None,
            secure,
        }
    }

    pub(crate) fn with_response_connection(
        mut self,
        connection: Connection,
        timeout: std::time::Duration,
    ) -> Self {
        self.response_connection = Some((connection, timeout));
        self
    }

    /// true if the connection is HTTPS
    pub const fn secure(&self) -> bool {
        self.secure
    }

    pub const fn single_request(mut self, enabled: bool) -> Self {
        self.single_request = enabled;
        self
    }

    /// Reads the next line from self.next_header_source.
    ///
    /// Reads until `CRLF` is reached. The next read will start
    ///  at the first byte of the new line.
    fn read_next_line(&mut self, max_bytes: usize) -> IoResult<AsciiString> {
        read_limited_line(&mut self.next_header_source, max_bytes)
    }
}

fn read_limited_line(reader: &mut impl BufRead, max_bytes: usize) -> IoResult<AsciiString> {
    let mut buf = Vec::new();
    let mut pending_cr = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Err(IoError::new(ErrorKind::ConnectionAborted, "Unexpected EOF"));
        }
        let mut consumed = 0usize;
        while consumed < available.len() {
            if pending_cr {
                let byte = available[consumed];
                consumed += 1;
                if byte == b'\n' {
                    reader.consume(consumed);
                    return AsciiString::from_ascii(buf).map_err(|_| {
                        IoError::new(ErrorKind::InvalidInput, "Header is not in ASCII")
                    });
                }
                if buf.len() >= max_bytes {
                    reader.consume(consumed);
                    return Err(IoError::new(
                        ErrorKind::InvalidData,
                        "HTTP request line or header exceeds the configured limit",
                    ));
                }
                buf.push(b'\r');
                if byte == b'\r' {
                    continue;
                }
                pending_cr = false;
                if buf.len() >= max_bytes {
                    reader.consume(consumed);
                    return Err(IoError::new(
                        ErrorKind::InvalidData,
                        "HTTP request line or header exceeds the configured limit",
                    ));
                }
                buf.push(byte);
                continue;
            }
            let rest = &available[consumed..];
            let chunk_len = rest
                .iter()
                .position(|&byte| byte == b'\r')
                .unwrap_or(rest.len());
            let remaining = max_bytes.saturating_sub(buf.len());
            if chunk_len > remaining {
                reader.consume(consumed + remaining + 1);
                return Err(IoError::new(
                    ErrorKind::InvalidData,
                    "HTTP request line or header exceeds the configured limit",
                ));
            }
            buf.extend_from_slice(&rest[..chunk_len]);
            consumed += chunk_len;
            if consumed < available.len() {
                consumed += 1;
                pending_cr = true;
            }
        }
        reader.consume(consumed);
    }
}

impl ClientConnection {
    /// Reads a request from the stream.
    /// Blocks until the header has been read.
    fn read(&mut self) -> Result<Request, ReadError> {
        let (method, path, version, headers) = {
            // reading the request line
            let (method, path, version) = {
                let line = self
                    .read_next_line(MAX_REQUEST_LINE_BYTES)
                    .map_err(ReadError::ReadIoError)?;

                parse_request_line(
                    line.as_str().trim(), // TODO: remove this conversion
                )?
            };

            // getting all headers
            let headers = {
                let mut headers: Vec<crate::Header> = Vec::new();
                let mut header_bytes = 0usize;
                loop {
                    let line = self
                        .read_next_line(MAX_HEADER_LINE_BYTES)
                        .map_err(ReadError::ReadIoError)?;

                    if line.is_empty() {
                        break;
                    };
                    header_bytes += line.len() + 2;
                    if header_bytes > MAX_HEADER_BYTES || headers.len() >= MAX_HEADER_COUNT {
                        return Err(ReadError::WrongHeader(version));
                    }
                    headers.push(match FromStr::from_str(line.as_str().trim()) {
                        // TODO: remove this conversion
                        Ok(h) => h,
                        _ => return Err(ReadError::WrongHeader(version)),
                    });
                }

                headers
            };

            (method, path, version, headers)
        };

        let mut headers = headers;
        if self.single_request {
            headers.retain(|header| !header.field.equiv("Connection"));
            headers.push(
                crate::Header::from_bytes("Connection", "close")
                    .expect("fixed connection header is valid"),
            );
        }

        // building the writer for the request
        let writer = self.sink.next().unwrap();

        // follow-up for next potential request
        let mut data_source = self.source.next().unwrap();
        std::mem::swap(&mut self.next_header_source, &mut data_source);

        // building the next reader
        let request = crate::request::new_request(
            self.secure,
            method,
            path,
            version.clone(),
            headers,
            *self.remote_addr.as_ref().unwrap(),
            data_source,
            writer,
        )
        .map_err(|e| {
            use crate::request;
            match e {
                request::RequestCreationError::CreationIoError(e) => ReadError::ReadIoError(e),
                request::RequestCreationError::ExpectationFailed => {
                    ReadError::ExpectationFailed(version)
                }
            }
        })?;

        let request = match &self.response_connection {
            Some((connection, timeout)) => request.with_response_abort(
                connection.try_clone().map_err(ReadError::ReadIoError)?,
                *timeout,
            ),
            None => request,
        };
        Ok(request)
    }
}

impl Iterator for ClientConnection {
    type Item = Request;

    /// Blocks until the next Request is available.
    /// Returns None when no new Requests will come from the client.
    fn next(&mut self) -> Option<Request> {
        use crate::{Response, StatusCode};

        // the client sent a "connection: close" header in this previous request
        //  or is using HTTP 1.0, meaning that no new request will come
        if self.no_more_requests {
            return None;
        }

        let rq = match self.read() {
            Err(ReadError::WrongRequestLine) => {
                let writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(400));
                response
                    .raw_print(writer, HTTPVersion(1, 1), &[], false, None)
                    .ok();
                return None; // we don't know where the next request would start,
                // se we have to close
            }

            Err(ReadError::WrongHeader(ver)) => {
                let writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(400));
                response.raw_print(writer, ver, &[], false, None).ok();
                return None; // we don't know where the next request would start,
                // se we have to close
            }

            Err(ReadError::ReadIoError(ref err)) if err.kind() == ErrorKind::TimedOut => {
                // request timeout
                let writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(408));
                response
                    .raw_print(writer, HTTPVersion(1, 1), &[], false, None)
                    .ok();
                return None; // closing the connection
            }

            Err(ReadError::ExpectationFailed(ver)) => {
                let writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(417));
                response.raw_print(writer, ver, &[], true, None).ok();
                return None; // TODO: should be recoverable, but needs handling in case of body
            }

            Err(ReadError::ReadIoError(_)) => return None,

            Ok(rq) => rq,
        };

        // checking HTTP version
        if *rq.http_version() > (1, 1) {
            let writer = rq.into_writer();
            let response = Response::from_string(
                "This server only supports HTTP versions 1.0 and 1.1".to_owned(),
            )
            .with_status_code(StatusCode(505));
            response
                .raw_print(writer, HTTPVersion(1, 1), &[], false, None)
                .ok();
            return None;
        }

        // updating the status of the connection
        let connection_header = rq
            .headers()
            .iter()
            .find(|h| h.field.equiv("Connection"))
            .map(|h| h.value.as_str());

        match connection_header {
            Some(val) if contains_ignore_ascii_case(val, b"close") => self.no_more_requests = true,
            Some(val) if contains_ignore_ascii_case(val, b"upgrade") => {
                self.no_more_requests = true;
            }
            Some(val)
                if !contains_ignore_ascii_case(val, b"keep-alive")
                    && *rq.http_version() == HTTPVersion(1, 0) =>
            {
                self.no_more_requests = true;
            }
            None if *rq.http_version() == HTTPVersion(1, 0) => self.no_more_requests = true,
            _ => (),
        };

        // returning the request
        Some(rq)
    }
}

fn contains_ignore_ascii_case(haystack: &str, needle_lower: &[u8]) -> bool {
    haystack
        .as_bytes()
        .windows(needle_lower.len())
        .any(|window| window.eq_ignore_ascii_case(needle_lower))
}

/// Parses a "HTTP/1.1" string.
fn parse_http_version(version: &str) -> Result<HTTPVersion, ReadError> {
    let (major, minor) = match version {
        "HTTP/0.9" => (0, 9),
        "HTTP/1.0" => (1, 0),
        "HTTP/1.1" => (1, 1),
        "HTTP/2.0" => (2, 0),
        "HTTP/3.0" => (3, 0),
        _ => return Err(ReadError::WrongRequestLine),
    };

    Ok(HTTPVersion(major, minor))
}

/// Parses the request line of the request.
/// eg. GET / HTTP/1.1
fn parse_request_line(line: &str) -> Result<(Method, String, HTTPVersion), ReadError> {
    let mut parts = line.split(' ');

    let method = parts.next().and_then(|w| w.parse().ok());
    let path = parts.next().map(ToOwned::to_owned);
    let version = parts.next().and_then(|w| parse_http_version(w).ok());

    method
        .and_then(|method| Some((method, path?, version?)))
        .ok_or(ReadError::WrongRequestLine)
}

#[cfg(test)]
mod test {
    use std::io::{Cursor, ErrorKind};

    #[test]
    fn test_parse_request_line() {
        let (method, path, ver) = super::parse_request_line("GET /hello HTTP/1.1").unwrap();

        assert!(method == crate::Method::Get);
        assert!(path == "/hello");
        assert!(ver == crate::common::HTTPVersion(1, 1));

        assert!(super::parse_request_line("GET /hello").is_err());
        assert!(super::parse_request_line("qsd qsd qsd").is_err());
    }

    #[test]
    fn request_line_reader_rejects_input_over_the_limit() {
        let mut input = Cursor::new(vec![b'a'; super::MAX_REQUEST_LINE_BYTES + 1]);

        let error =
            super::read_limited_line(&mut input, super::MAX_REQUEST_LINE_BYTES).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn request_line_reader_accepts_content_at_the_limit() {
        let mut bytes = vec![b'a'; super::MAX_REQUEST_LINE_BYTES];
        bytes.extend_from_slice(b"\r\n");
        let mut input = Cursor::new(bytes);

        let line = super::read_limited_line(&mut input, super::MAX_REQUEST_LINE_BYTES).unwrap();

        assert_eq!(line.len(), super::MAX_REQUEST_LINE_BYTES);
    }
}
