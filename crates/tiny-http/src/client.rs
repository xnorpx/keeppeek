use std::io::Error as IoError;
use std::io::Result as IoResult;
use std::io::{self, BufRead, BufReader, BufWriter, ErrorKind, Write};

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
const INITIAL_HEADERS_CAPACITY: usize = 8;

/// A ClientConnection is an object that will store a socket to a client
/// and return Request objects.
pub struct ClientConnection {
    remote_addr: IoResult<Option<SocketAddr>>,
    source: SequentialReaderBuilder<BufReader<RefinedTcpStream>>,
    sink: SequentialWriterBuilder<BufWriter<RefinedTcpStream>>,
    next_header_source: SequentialReader<BufReader<RefinedTcpStream>>,
    line_scratch: Vec<u8>,
    no_more_requests: bool,
    single_request: bool,
    response_connection: Option<(Connection, std::time::Duration)>,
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
            line_scratch: Vec::new(),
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

    fn with_next_line<T, E>(
        &mut self,
        max_bytes: usize,
        parse: impl FnOnce(&str) -> Result<T, E>,
        map_io: impl FnOnce(IoError) -> E,
    ) -> Result<T, E> {
        with_limited_line(
            &mut self.next_header_source,
            &mut self.line_scratch,
            max_bytes,
            parse,
            map_io,
        )
    }
}

fn find_crlf_pos(available: &[u8]) -> IoResult<Option<usize>> {
    for (idx, &byte) in available.iter().enumerate() {
        if byte == b'\n' {
            return Err(IoError::new(
                ErrorKind::InvalidData,
                "bare LF in HTTP request line or header",
            ));
        }
        if byte == b'\r' {
            if idx + 1 >= available.len() {
                return Ok(None);
            }
            if available[idx + 1] == b'\n' {
                return Ok(Some(idx));
            }
            return Err(IoError::new(
                ErrorKind::InvalidData,
                "bare CR in HTTP request line or header",
            ));
        }
    }
    Ok(None)
}

fn read_limited_line_slow(
    reader: &mut impl BufRead,
    scratch: &mut Vec<u8>,
    max_bytes: usize,
) -> IoResult<()> {
    scratch.clear();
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
                reader.consume(consumed);
                if byte == b'\n' {
                    if !scratch.is_ascii() {
                        return Err(IoError::new(
                            ErrorKind::InvalidInput,
                            "Header is not in ASCII",
                        ));
                    }
                    return Ok(());
                }
                return Err(IoError::new(
                    ErrorKind::InvalidData,
                    "bare CR in HTTP request line or header",
                ));
            }
            let rest = &available[consumed..];
            let chunk_len = rest
                .iter()
                .position(|&byte| matches!(byte, b'\r' | b'\n'))
                .unwrap_or(rest.len());
            let remaining = max_bytes.saturating_sub(scratch.len());
            if chunk_len > remaining {
                reader.consume(consumed + remaining + 1);
                return Err(IoError::new(
                    ErrorKind::InvalidData,
                    "HTTP request line or header exceeds the configured limit",
                ));
            }
            scratch.extend_from_slice(&rest[..chunk_len]);
            consumed += chunk_len;
            if consumed < available.len() {
                let terminator = available[consumed];
                consumed += 1;
                if terminator == b'\n' {
                    reader.consume(consumed);
                    return Err(IoError::new(
                        ErrorKind::InvalidData,
                        "bare LF in HTTP request line or header",
                    ));
                }
                pending_cr = true;
            }
        }
        reader.consume(consumed);
    }
}

fn with_limited_line<T, E>(
    reader: &mut impl BufRead,
    scratch: &mut Vec<u8>,
    max_bytes: usize,
    parse: impl FnOnce(&str) -> Result<T, E>,
    map_io: impl FnOnce(IoError) -> E,
) -> Result<T, E> {
    let available = match reader.fill_buf() {
        Ok(bytes) => bytes,
        Err(error) => return Err(map_io(error)),
    };
    if available.is_empty() {
        return Err(map_io(IoError::new(
            ErrorKind::ConnectionAborted,
            "Unexpected EOF",
        )));
    }
    let crlf_pos = match find_crlf_pos(available) {
        Ok(pos) => pos,
        Err(error) => return Err(map_io(error)),
    };
    if let Some(line_len) = crlf_pos {
        if line_len > max_bytes {
            reader.consume(max_bytes + 1);
            return Err(map_io(IoError::new(
                ErrorKind::InvalidData,
                "HTTP request line or header exceeds the configured limit",
            )));
        }
        let line_bytes = &available[..line_len];
        if !line_bytes.is_ascii() {
            reader.consume(line_len + 2);
            return Err(map_io(IoError::new(
                ErrorKind::InvalidInput,
                "Header is not in ASCII",
            )));
        }
        let line = std::str::from_utf8(line_bytes).expect("validated ASCII bytes are valid UTF-8");
        let parsed = parse(line);
        reader.consume(line_len + 2);
        return parsed;
    }

    read_limited_line_slow(reader, scratch, max_bytes).map_err(map_io)?;
    let line = std::str::from_utf8(scratch).expect("validated ASCII bytes are valid UTF-8");
    parse(line)
}

fn request_closes_connection(headers: &[crate::Header], version: &HTTPVersion) -> bool {
    let mut saw_connection = false;
    let mut saw_keep_alive = false;
    for header in headers.iter().filter(|h| h.field.equiv("Connection")) {
        saw_connection = true;
        let val = header.value.as_str();
        if contains_ignore_ascii_case(val, b"close") || contains_ignore_ascii_case(val, b"upgrade")
        {
            return true;
        }
        if contains_ignore_ascii_case(val, b"keep-alive") {
            saw_keep_alive = true;
        }
    }
    *version == HTTPVersion(1, 0) && (!saw_connection || !saw_keep_alive)
}

fn request_needs_body_reader(headers: &[crate::Header]) -> bool {
    let has_upgrade = headers
        .iter()
        .filter(|h| h.field.equiv("Connection"))
        .any(|h| contains_ignore_ascii_case(h.value.as_str(), b"upgrade"));
    if has_upgrade {
        return true;
    }
    if headers.iter().any(|h| h.field.equiv("Transfer-Encoding")) {
        return true;
    }
    headers
        .iter()
        .find(|h| h.field.equiv("Content-Length"))
        .and_then(|h| usize::from_str(h.value.as_str()).ok())
        .is_some_and(|len| len > 0)
}

impl ClientConnection {
    fn read_headers(&mut self, version: &HTTPVersion) -> Result<Vec<crate::Header>, ReadError> {
        let mut headers = Vec::with_capacity(INITIAL_HEADERS_CAPACITY);
        let mut header_bytes = 0usize;
        loop {
            let parsed_header = self.with_next_line(
                MAX_HEADER_LINE_BYTES,
                |line| {
                    if line.is_empty() {
                        return Ok(None);
                    }
                    header_bytes += line.len() + 2;
                    if header_bytes > MAX_HEADER_BYTES || headers.len() >= MAX_HEADER_COUNT {
                        return Err(ReadError::WrongHeader(version.clone()));
                    }
                    crate::Header::from_str(line.trim())
                        .map(Some)
                        .map_err(|()| ReadError::WrongHeader(version.clone()))
                },
                ReadError::ReadIoError,
            )?;
            let Some(header) = parsed_header else {
                break;
            };
            headers.push(header);
        }
        if self.single_request {
            headers.retain(|header| !header.field.equiv("Connection"));
            headers.push(
                crate::Header::from_bytes("Connection", "close")
                    .expect("fixed connection header is valid"),
            );
        }
        Ok(headers)
    }

    /// Reads a request from the stream.
    /// Blocks until the header has been read.
    fn read(&mut self) -> Result<Request, ReadError> {
        let (method, path, version) = self.with_next_line(
            MAX_REQUEST_LINE_BYTES,
            |line| parse_request_line(line.trim()),
            ReadError::ReadIoError,
        )?;
        let headers = self.read_headers(&version)?;
        let writer = self.sink.next().unwrap();
        let abort = match &self.response_connection {
            Some((connection, timeout)) => Some((
                connection.try_clone().map_err(ReadError::ReadIoError)?,
                *timeout,
            )),
            None => None,
        };
        let remote_addr = *self.remote_addr.as_ref().unwrap();
        let request_result = if request_needs_body_reader(&headers)
            || request_closes_connection(&headers, &version)
        {
            let mut data_source = self.source.next().unwrap();
            std::mem::swap(&mut self.next_header_source, &mut data_source);
            crate::request::new_connection_request(
                self.secure,
                method,
                path,
                version.clone(),
                headers,
                remote_addr,
                data_source,
                writer,
                abort,
            )
        } else {
            // Skip SequentialReader handoff only for bodyless keep-alive requests so
            // closing/upgrading requests hold the connection guard and read half until done.
            crate::request::new_connection_request(
                self.secure,
                method,
                path,
                version.clone(),
                headers,
                remote_addr,
                io::empty(),
                writer,
                abort,
            )
        };

        request_result.map_err(|e| {
            use crate::request;
            match e {
                request::RequestCreationError::CreationIoError(e) => ReadError::ReadIoError(e),
                request::RequestCreationError::ExpectationFailed => {
                    ReadError::ExpectationFailed(version)
                }
            }
        })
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
                let mut writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(400));
                response
                    .raw_print(writer.by_ref(), HTTPVersion(1, 1), &[], false, None)
                    .ok();
                std::io::Write::flush(&mut writer).ok();
                return None; // we don't know where the next request would start,
                // se we have to close
            }

            Err(ReadError::WrongHeader(ver)) => {
                let mut writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(400));
                response
                    .raw_print(writer.by_ref(), ver, &[], false, None)
                    .ok();
                std::io::Write::flush(&mut writer).ok();
                return None; // we don't know where the next request would start,
                // se we have to close
            }

            Err(ReadError::ReadIoError(ref err)) if err.kind() == ErrorKind::TimedOut => {
                // request timeout
                let mut writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(408));
                response
                    .raw_print(writer.by_ref(), HTTPVersion(1, 1), &[], false, None)
                    .ok();
                std::io::Write::flush(&mut writer).ok();
                return None; // closing the connection
            }

            Err(ReadError::ExpectationFailed(ver)) => {
                let mut writer = self.sink.next().unwrap();
                let response = Response::new_empty(StatusCode(417));
                response
                    .raw_print(writer.by_ref(), ver, &[], true, None)
                    .ok();
                std::io::Write::flush(&mut writer).ok();
                return None; // TODO: should be recoverable, but needs handling in case of body
            }

            Err(ReadError::ReadIoError(_)) => return None,

            Ok(rq) => rq,
        };

        // checking HTTP version
        if *rq.http_version() > (1, 1) {
            let mut writer = rq.into_writer();
            let response = Response::from_string(
                "This server only supports HTTP versions 1.0 and 1.1".to_owned(),
            )
            .with_status_code(StatusCode(505));
            response
                .raw_print(&mut writer, HTTPVersion(1, 1), &[], false, None)
                .ok();
            writer.flush().ok();
            return None;
        }

        // updating the status of the connection
        if request_closes_connection(rq.headers(), rq.http_version()) {
            self.no_more_requests = true;
        }

        // returning the request
        Some(rq)
    }
}

pub fn contains_ignore_ascii_case(haystack: &str, needle_lower: &[u8]) -> bool {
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
    use std::io::{BufReader, Cursor, ErrorKind};

    fn read_line_for_test(
        reader: &mut impl std::io::BufRead,
        max_bytes: usize,
    ) -> std::io::Result<String> {
        let mut scratch = Vec::new();
        super::with_limited_line(reader, &mut scratch, max_bytes, |s| Ok(s.to_owned()), |e| e)
    }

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

        let error = read_line_for_test(&mut input, super::MAX_REQUEST_LINE_BYTES).unwrap_err();

        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }

    #[test]
    fn request_line_reader_accepts_content_at_the_limit() {
        let mut bytes = vec![b'a'; super::MAX_REQUEST_LINE_BYTES];
        bytes.extend_from_slice(b"\r\n");
        let mut input = Cursor::new(bytes);

        let line = read_line_for_test(&mut input, super::MAX_REQUEST_LINE_BYTES).unwrap();

        assert_eq!(line.len(), super::MAX_REQUEST_LINE_BYTES);
    }

    #[test]
    fn limited_line_handles_split_crlf_and_rejects_bare_cr_or_lf() {
        let data = b"GET /ab HTTP/1.1\r\nHost: localhost\r\n\r\n";
        let mut reader = BufReader::with_capacity(7, Cursor::new(&data[..]));
        let mut scratch = Vec::new();

        let first = super::with_limited_line(
            &mut reader,
            &mut scratch,
            super::MAX_REQUEST_LINE_BYTES,
            |s| Ok::<_, std::io::Error>(s.to_owned()),
            |e| e,
        )
        .unwrap();
        let second = super::with_limited_line(
            &mut reader,
            &mut scratch,
            super::MAX_HEADER_LINE_BYTES,
            |s| Ok::<_, std::io::Error>(s.to_owned()),
            |e| e,
        )
        .unwrap();
        let empty = super::with_limited_line(
            &mut reader,
            &mut scratch,
            super::MAX_HEADER_LINE_BYTES,
            |s| Ok::<_, std::io::Error>(s.to_owned()),
            |e| e,
        )
        .unwrap();

        assert_eq!(first, "GET /ab HTTP/1.1");
        assert_eq!(second, "Host: localhost");
        assert_eq!(empty, "");

        let mut bare_cr = BufReader::with_capacity(7, Cursor::new(&b"GET /a\rb HTTP/1.1\r\n"[..]));
        let err = super::with_limited_line(
            &mut bare_cr,
            &mut scratch,
            super::MAX_REQUEST_LINE_BYTES,
            |s| Ok::<_, std::io::Error>(s.to_owned()),
            |e| e,
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let mut bare_lf = BufReader::with_capacity(7, Cursor::new(&b"GET /a\nb HTTP/1.1\r\n"[..]));
        let err = super::with_limited_line(
            &mut bare_lf,
            &mut scratch,
            super::MAX_REQUEST_LINE_BYTES,
            |s| Ok::<_, std::io::Error>(s.to_owned()),
            |e| e,
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}
