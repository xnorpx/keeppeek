//! Bounded HTTP/1.1 parser, response encoder, and `EVENT/1.0` framing for HAP.
//!
//! Request parsing enforces strict header count, header byte, and body byte
//! budgets, trims `Content-Length`, and rejects `Transfer-Encoding` and
//! duplicate `Content-Length` headers.

use std::{error::Error as StdError, fmt};

/// Maximum number of HTTP headers accepted in one HAP request.
pub const MAX_HEADERS: usize = 64;
/// Maximum HTTP header block size in bytes.
pub const MAX_HEADER_BYTES: usize = 32 * 1024;
/// Maximum HTTP request body size in bytes.
pub const MAX_BODY_BYTES: usize = 256 * 1024;

/// Supported HAP HTTP request method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// HTTP `GET`.
    Get,
    /// HTTP `POST`.
    Post,
    /// HTTP `PUT`.
    Put,
}

/// HAP endpoint matched from the request target path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endpoint {
    /// `/pair-setup`
    PairSetup,
    /// `/pair-verify`
    PairVerify,
    /// `/pairings`
    Pairings,
    /// `/accessories`
    Accessories,
    /// `/characteristics`
    Characteristics,
    /// `/resource`
    Resource,
    /// `/prepare`
    Prepare,
    /// `/identify`
    Identify,
    /// Any unrecognized route.
    Unknown,
}

/// One complete, owned HAP HTTP/1.1 request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Request method.
    pub method: Method,
    /// Raw request target including any query string.
    pub target: String,
    /// Parsed HAP endpoint route.
    pub endpoint: Endpoint,
    /// Request body bytes.
    pub body: Vec<u8>,
}

impl Request {
    /// Parses one HTTP/1.1 request from the start of `input`.
    ///
    /// Trailing bytes after `consumed` belong to subsequent pipelined requests
    /// and remain owned by the caller.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError`] when syntax is invalid, version is not HTTP/1.1,
    /// header/body limits are exceeded, or framing headers are ambiguous.
    pub fn parse(input: &[u8]) -> Result<ParseResult, HttpError> {
        let mut headers = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut request = httparse::Request::new(&mut headers);
        let header_length = match request.parse(input) {
            Ok(httparse::Status::Complete(length)) => length,
            Ok(httparse::Status::Partial) => {
                if input.len() > MAX_HEADER_BYTES {
                    return Err(HttpError::HeadersTooLarge(input.len()));
                }
                return Ok(ParseResult::NeedMore { total_length: None });
            }
            Err(httparse::Error::TooManyHeaders) => return Err(HttpError::TooManyHeaders),
            Err(_) => return Err(HttpError::Malformed),
        };
        if header_length > MAX_HEADER_BYTES {
            return Err(HttpError::HeadersTooLarge(header_length));
        }
        if request.version != Some(1) {
            return Err(HttpError::UnsupportedVersion);
        }
        let method = parse_method(request.method.ok_or(HttpError::Malformed)?)?;
        let target = request.path.ok_or(HttpError::Malformed)?.to_owned();
        let body_length = parse_content_length(request.headers)?;
        let total_length = header_length
            .checked_add(body_length)
            .ok_or(HttpError::BodyTooLarge(body_length))?;
        if input.len() < total_length {
            return Ok(ParseResult::NeedMore {
                total_length: Some(total_length),
            });
        }
        let endpoint = Endpoint::from_target(&target);
        Ok(ParseResult::Complete {
            request: Self {
                method,
                target,
                endpoint,
                body: input[header_length..total_length].to_vec(),
            },
            consumed: total_length,
        })
    }
}

fn parse_method(method: &str) -> Result<Method, HttpError> {
    match method {
        "GET" => Ok(Method::Get),
        "POST" => Ok(Method::Post),
        "PUT" => Ok(Method::Put),
        other => Err(HttpError::UnsupportedMethod(other.to_owned())),
    }
}

fn parse_content_length(headers: &[httparse::Header<'_>]) -> Result<usize, HttpError> {
    let mut content_length = None;
    for header in headers {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(HttpError::TransferEncodingUnsupported);
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(HttpError::DuplicateContentLength);
            }
            let raw =
                std::str::from_utf8(header.value).map_err(|_| HttpError::InvalidContentLength)?;
            let trimmed = raw.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(HttpError::InvalidContentLength);
            }
            let parsed = trimmed
                .parse::<usize>()
                .map_err(|_| HttpError::InvalidContentLength)?;
            content_length = Some(parsed);
        }
    }
    let body_length = content_length.unwrap_or(0);
    if body_length > MAX_BODY_BYTES {
        return Err(HttpError::BodyTooLarge(body_length));
    }
    Ok(body_length)
}

impl Endpoint {
    fn from_target(target: &str) -> Self {
        match target.split('?').next().unwrap_or(target) {
            "/pair-setup" => Self::PairSetup,
            "/pair-verify" => Self::PairVerify,
            "/pairings" => Self::Pairings,
            "/accessories" => Self::Accessories,
            "/characteristics" => Self::Characteristics,
            "/resource" => Self::Resource,
            "/prepare" => Self::Prepare,
            "/identify" => Self::Identify,
            _ => Self::Unknown,
        }
    }
}

/// Result of parsing the front of a plaintext HAP stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseResult {
    /// More bytes are needed before one complete request is available.
    NeedMore {
        /// Total request length in bytes once headers have been parsed.
        total_length: Option<usize>,
    },
    /// One complete request was parsed.
    Complete {
        /// Parsed HTTP/1.1 request.
        request: Request,
        /// Number of input bytes consumed.
        consumed: usize,
    },
}

/// HAP HTTP response content type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    /// `application/pairing+tlv8`
    PairingTlv8,
    /// `application/hap+json`
    HapJson,
    /// `image/jpeg`
    Jpeg,
}

impl ContentType {
    /// Returns the MIME header value for this content type.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PairingTlv8 => "application/pairing+tlv8",
            Self::HapJson => "application/hap+json",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// HTTP status code used by HAP responses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// `200 OK`
    Ok,
    /// `204 No Content`
    NoContent,
    /// `207 Multi-Status`
    MultiStatus,
    /// `400 Bad Request`
    BadRequest,
    /// `404 Not Found`
    NotFound,
    /// `405 Method Not Allowed`
    MethodNotAllowed,
    /// `422 Unprocessable Entity`
    UnprocessableEntity,
    /// `470 Connection Authorization Required`
    ConnectionAuthorizationRequired,
    /// `500 Internal Server Error`
    InternalServerError,
    /// `503 Service Unavailable`
    ServiceUnavailable,
}

impl Status {
    /// Returns the numeric HTTP status code.
    pub const fn code(self) -> u16 {
        match self {
            Self::Ok => 200,
            Self::NoContent => 204,
            Self::MultiStatus => 207,
            Self::BadRequest => 400,
            Self::NotFound => 404,
            Self::MethodNotAllowed => 405,
            Self::UnprocessableEntity => 422,
            Self::ConnectionAuthorizationRequired => 470,
            Self::InternalServerError => 500,
            Self::ServiceUnavailable => 503,
        }
    }

    /// Returns the HTTP reason phrase.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::NoContent => "No Content",
            Self::MultiStatus => "Multi-Status",
            Self::BadRequest => "Bad Request",
            Self::NotFound => "Not Found",
            Self::MethodNotAllowed => "Method Not Allowed",
            Self::UnprocessableEntity => "Unprocessable Entity",
            Self::ConnectionAuthorizationRequired => "Connection Authorization Required",
            Self::InternalServerError => "Internal Server Error",
            Self::ServiceUnavailable => "Service Unavailable",
        }
    }
}

/// Complete plaintext HTTP/1.1 response ready for transport or record encryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// HTTP response status.
    pub status: Status,
    /// Optional `Content-Type` header value.
    pub content_type: Option<ContentType>,
    /// Response body bytes.
    pub body: Vec<u8>,
}

impl Response {
    /// Creates a response with an explicit content type and body.
    pub const fn new(status: Status, content_type: ContentType, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: Some(content_type),
            body,
        }
    }

    /// Creates a response with no content type and an empty body.
    pub const fn empty(status: Status) -> Self {
        Self {
            status,
            content_type: None,
            body: Vec::new(),
        }
    }

    /// Encodes an HTTP/1.1 response with explicit `Content-Length` framing.
    pub fn encode(&self) -> Vec<u8> {
        self.encode_with_connection_close(false)
    }

    /// Encodes an HTTP/1.1 response and optionally adds `Connection: close`.
    pub fn encode_with_connection_close(&self, close: bool) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\n",
            self.status.code(),
            self.status.reason(),
            self.body.len()
        )
        .into_bytes();
        if let Some(content_type) = self.content_type {
            response.extend_from_slice(b"Content-Type: ");
            response.extend_from_slice(content_type.as_str().as_bytes());
            response.extend_from_slice(b"\r\n");
        }
        if close {
            response.extend_from_slice(b"Connection: close\r\n");
        }
        response.extend_from_slice(b"\r\n");
        response.extend_from_slice(&self.body);
        response
    }
}

/// Encodes one HAP characteristic notification using `EVENT/1.0 200 OK` framing.
pub fn encode_event(body: &[u8]) -> Vec<u8> {
    let mut event = format!(
        "EVENT/1.0 200 OK\r\nContent-Length: {}\r\nContent-Type: {}\r\n\r\n",
        body.len(),
        ContentType::HapJson.as_str(),
    )
    .into_bytes();
    event.extend_from_slice(body);
    event
}

/// Failure returned when parsing a HAP HTTP/1.1 request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// Request line or headers were syntactically invalid.
    Malformed,
    /// HTTP version was not `HTTP/1.1`.
    UnsupportedVersion,
    /// Request method is not supported by HAP.
    UnsupportedMethod(String),
    /// Header count exceeded [`MAX_HEADERS`].
    TooManyHeaders,
    /// Header block exceeded [`MAX_HEADER_BYTES`].
    HeadersTooLarge(usize),
    /// `Content-Length` was not a non-negative base-10 integer.
    InvalidContentLength,
    /// Multiple `Content-Length` headers were present.
    DuplicateContentLength,
    /// Declared body length exceeded [`MAX_BODY_BYTES`].
    BodyTooLarge(usize),
    /// `Transfer-Encoding` header was present.
    TransferEncodingUnsupported,
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("malformed HAP HTTP request"),
            Self::UnsupportedVersion => f.write_str("HAP requires HTTP/1.1"),
            Self::UnsupportedMethod(method) => write!(f, "unsupported HTTP method {method}"),
            Self::TooManyHeaders => write!(f, "more than {MAX_HEADERS} HTTP headers"),
            Self::HeadersTooLarge(size) => write!(f, "HTTP headers have {size} bytes"),
            Self::InvalidContentLength => f.write_str("invalid Content-Length"),
            Self::DuplicateContentLength => f.write_str("duplicate Content-Length"),
            Self::BodyTooLarge(size) => write!(f, "HTTP body has {size} bytes"),
            Self::TransferEncodingUnsupported => {
                f.write_str("Transfer-Encoding is not supported by HAP framing")
            }
        }
    }
}

impl StdError for HttpError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_request_trims_content_length_and_preserves_pipeline_boundary() {
        let bytes = b"POST /pair-verify HTTP/1.1\r\nContent-Length:   3 \r\n\r\nabcNEXT";
        let ParseResult::Complete { request, consumed } = Request::parse(bytes).unwrap() else {
            panic!("expected complete request");
        };

        assert_eq!(request.method, Method::Post);
        assert_eq!(request.endpoint, Endpoint::PairVerify);
        assert_eq!(request.body, b"abc");
        assert_eq!(&bytes[consumed..], b"NEXT");
    }

    #[test]
    fn recognizes_all_hap_routes() {
        let routes = [
            ("/pair-setup", Endpoint::PairSetup),
            ("/pair-verify", Endpoint::PairVerify),
            ("/pairings", Endpoint::Pairings),
            ("/accessories", Endpoint::Accessories),
            ("/characteristics?id=1.10", Endpoint::Characteristics),
            ("/resource", Endpoint::Resource),
            ("/prepare", Endpoint::Prepare),
            ("/identify", Endpoint::Identify),
            ("/other", Endpoint::Unknown),
        ];
        for (path, expected) in routes {
            let raw = format!("GET {path} HTTP/1.1\r\n\r\n");
            let ParseResult::Complete { request, .. } = Request::parse(raw.as_bytes()).unwrap()
            else {
                panic!("expected complete request for {path}");
            };
            assert_eq!(request.endpoint, expected);
        }
    }

    #[test]
    fn rejects_invalid_duplicate_or_chunked_lengths() {
        assert_eq!(
            Request::parse(
                b"POST /pair-setup HTTP/1.1\r\nContent-Length: 0\r\nContent-Length: 1\r\n\r\n"
            ),
            Err(HttpError::DuplicateContentLength)
        );
        assert_eq!(
            Request::parse(b"POST /pair-setup HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"),
            Err(HttpError::TransferEncodingUnsupported)
        );
        assert_eq!(
            Request::parse(b"POST /pair-setup HTTP/1.1\r\nContent-Length: +5\r\n\r\nhello"),
            Err(HttpError::InvalidContentLength)
        );
        assert_eq!(
            Request::parse(
                format!(
                    "POST /resource HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
                    MAX_BODY_BYTES + 1
                )
                .as_bytes()
            ),
            Err(HttpError::BodyTooLarge(MAX_BODY_BYTES + 1))
        );
    }

    #[test]
    fn encodes_all_required_statuses_and_event_frames() {
        let statuses = [
            (Status::Ok, "200 OK"),
            (Status::NoContent, "204 No Content"),
            (Status::MultiStatus, "207 Multi-Status"),
            (Status::BadRequest, "400 Bad Request"),
            (Status::NotFound, "404 Not Found"),
            (Status::MethodNotAllowed, "405 Method Not Allowed"),
            (Status::UnprocessableEntity, "422 Unprocessable Entity"),
            (Status::InternalServerError, "500 Internal Server Error"),
            (Status::ServiceUnavailable, "503 Service Unavailable"),
        ];
        for (status, expected_line) in statuses {
            let encoded = Response::empty(status).encode();
            let prefix = format!("HTTP/1.1 {expected_line}\r\n");
            assert!(encoded.starts_with(prefix.as_bytes()));
        }

        let body = br#"{"characteristics":[{"aid":1,"iid":11,"value":true}]}"#;
        let event = encode_event(body);
        assert!(event.starts_with(b"EVENT/1.0 200 OK\r\n"));
        assert!(event.ends_with(body));
    }
}
