use crate::common::{HTTPVersion, Header, StatusCode};
use httpdate::HttpDate;
use std::cell::Cell;
use std::cmp::Ordering;
use std::sync::mpsc::Receiver;

use std::io::Result as IoResult;
use std::io::{self, Cursor, IoSlice, Read, Write};

use std::fs::File;

use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

/// Object representing an HTTP response whose purpose is to be given to a `Request`.
///
/// Some headers cannot be changed. Trying to define the value
/// of one of these will have no effect:
///
///  - `Connection`
///  - `Trailer`
///  - `Transfer-Encoding`
///  - `Upgrade`
///
/// Some headers have special behaviors:
///
///  - `Content-Encoding`: If you define this header, the library
///    will assume that the data from the `Read` object has the specified encoding
///    and will just pass-through.
///
///  - `Content-Length`: The length of the data should be set manually
///    using the `Reponse` object's API. Attempting to set the value of this
///    header will be equivalent to modifying the size of the data but the header
///    itself may not be present in the final result.
///
///  - `Content-Type`: You may only set this header to one value at a time. If you
///    try to set it more than once, the existing value will be overwritten. This
///    behavior differs from the default for most headers, which is to allow them to
///    be set multiple times in the same response.
///
pub struct Response<R> {
    reader: R,
    status_code: StatusCode,
    headers: Vec<Header>,
    data_length: Option<usize>,
    chunked_threshold: Option<usize>,
}

/// A `Response` without a template parameter.
pub type ResponseBox = Response<Box<dyn Read + Send>>;

/// Transfer encoding to use when sending the message.
/// Note that only *supported* encoding are listed here.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TransferEncoding {
    Identity,
    Chunked,
}

impl FromStr for TransferEncoding {
    type Err = ();

    fn from_str(input: &str) -> Result<Self, ()> {
        if input.eq_ignore_ascii_case("identity") {
            Ok(Self::Identity)
        } else if input.eq_ignore_ascii_case("chunked") {
            Ok(Self::Chunked)
        } else {
            Err(())
        }
    }
}

const SMALL_COPY_BUF_BYTES: usize = 4 * 1024;
const LARGE_COPY_BUF_BYTES: usize = 64 * 1024;
const HEADER_STACK_CAPACITY_BYTES: usize = 1024;
const HTTP_DATE_BYTES: usize = 29;

thread_local! {
    // ponytail: per-thread 1-second Date cache avoids global lock contention across worker threads.
    static CACHED_HTTP_DATE: Cell<(u64, [u8; HTTP_DATE_BYTES])> =
        const { Cell::new((u64::MAX, [0u8; HTTP_DATE_BYTES])) };
}

struct HeaderBuf {
    stack: [u8; HEADER_STACK_CAPACITY_BYTES],
    len: usize,
    heap: Option<Vec<u8>>,
}

impl HeaderBuf {
    const fn new() -> Self {
        Self {
            stack: [0u8; HEADER_STACK_CAPACITY_BYTES],
            len: 0,
            heap: None,
        }
    }

    fn as_slice(&self) -> &[u8] {
        self.heap.as_deref().unwrap_or(&self.stack[..self.len])
    }

    fn extend_from_slice(&mut self, bytes: &[u8]) {
        if let Some(vec) = &mut self.heap {
            vec.extend_from_slice(bytes);
            return;
        }
        if let Some(new_len) = self.len.checked_add(bytes.len())
            && new_len <= HEADER_STACK_CAPACITY_BYTES
        {
            self.stack[self.len..new_len].copy_from_slice(bytes);
            self.len = new_len;
            return;
        }
        let mut vec = Vec::with_capacity((self.len + bytes.len()).next_power_of_two());
        vec.extend_from_slice(&self.stack[..self.len]);
        vec.extend_from_slice(bytes);
        self.heap = Some(vec);
    }

    fn push_usize(&mut self, mut value: usize) {
        let mut digits = [0u8; 20];
        let mut idx = digits.len();
        loop {
            idx -= 1;
            digits[idx] = b'0' + (value % 10) as u8;
            value /= 10;
            if value == 0 {
                break;
            }
        }
        self.extend_from_slice(&digits[idx..]);
    }
}

impl Write for HeaderBuf {
    fn write(&mut self, buf: &[u8]) -> IoResult<usize> {
        self.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> IoResult<()> {
        Ok(())
    }
}

fn format_http_date_into(time: SystemTime, out: &mut [u8; HTTP_DATE_BYTES]) -> bool {
    let mut cursor = Cursor::new(&mut out[..]);
    if write!(cursor, "{}", HttpDate::from(time)).is_err() {
        return false;
    }
    usize::try_from(cursor.position()).is_ok_and(|written| written == HTTP_DATE_BYTES)
}

fn push_current_http_date(buf: &mut HeaderBuf) {
    let now = SystemTime::now();
    if let Ok(since_epoch) = now.duration_since(UNIX_EPOCH) {
        let secs = since_epoch.as_secs();
        let cached = CACHED_HTTP_DATE.with(|cell| {
            let (cached_secs, cached_bytes) = cell.get();
            if cached_secs == secs {
                return Some(cached_bytes);
            }
            let mut formatted = [0u8; HTTP_DATE_BYTES];
            if !format_http_date_into(now, &mut formatted) {
                return None;
            }
            cell.set((secs, formatted));
            Some(formatted)
        });
        if let Some(bytes) = cached {
            buf.extend_from_slice(&bytes);
            return;
        }
    }
    let _ = write!(buf, "{}", HttpDate::from(now));
}

fn push_status_line(buf: &mut HeaderBuf, http_version: &HTTPVersion, status_code: StatusCode) {
    if *http_version == (1, 1) {
        buf.extend_from_slice(b"HTTP/1.1 ");
    } else {
        buf.extend_from_slice(b"HTTP/");
        buf.push_usize(usize::from(http_version.0));
        buf.extend_from_slice(b".");
        buf.push_usize(usize::from(http_version.1));
        buf.extend_from_slice(b" ");
    }
    buf.push_usize(usize::from(status_code.0));
    buf.extend_from_slice(b" ");
    buf.extend_from_slice(status_code.default_reason_phrase().as_bytes());
    buf.extend_from_slice(b"\r\n");
}

fn push_header_trailer(buf: &mut HeaderBuf, extras: &HeaderExtras<'_>) {
    match extras.transfer_encoding {
        Some(TransferEncoding::Chunked) => {
            buf.extend_from_slice(b"Transfer-Encoding: chunked\r\n");
        }
        Some(TransferEncoding::Identity) => {
            let data_length = extras
                .data_length
                .expect("identity transfer requires known data length");
            buf.extend_from_slice(b"Content-Length: ");
            buf.push_usize(data_length);
            buf.extend_from_slice(b"\r\n");
        }
        None => {}
    }
    buf.extend_from_slice(b"\r\n");
}

fn is_forbidden_response_header(field: &str) -> bool {
    field.eq_ignore_ascii_case("Connection")
        || field.eq_ignore_ascii_case("Trailer")
        || field.eq_ignore_ascii_case("Transfer-Encoding")
        || field.eq_ignore_ascii_case("Upgrade")
        || field.eq_ignore_ascii_case("Content-Length")
}

struct HeaderExtras<'a> {
    include_server: bool,
    include_date: bool,
    upgrade: Option<&'a str>,
    transfer_encoding: Option<TransferEncoding>,
    data_length: Option<usize>,
}

fn format_message_header(
    http_version: &HTTPVersion,
    status_code: &StatusCode,
    headers: &[Header],
    extras: &HeaderExtras<'_>,
) -> IoResult<HeaderBuf> {
    let mut buf = HeaderBuf::new();
    push_status_line(&mut buf, http_version, *status_code);
    if let Some(upgrade) = extras.upgrade {
        let upgrade_header = Header::from_bytes(&b"Upgrade"[..], upgrade.as_bytes())
            .map_err(|()| io::Error::new(io::ErrorKind::InvalidInput, "invalid Upgrade header"))?;
        buf.extend_from_slice(b"Connection: upgrade\r\nUpgrade: ");
        buf.extend_from_slice(upgrade_header.value.as_str().as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    if extras.include_server {
        buf.extend_from_slice(b"Server: tiny-http (Rust)\r\n");
    }
    if extras.include_date {
        buf.extend_from_slice(b"Date: ");
        push_current_http_date(&mut buf);
        buf.extend_from_slice(b"\r\n");
    }
    for header in headers {
        buf.extend_from_slice(header.field.as_str().as_bytes());
        buf.extend_from_slice(b": ");
        buf.extend_from_slice(header.value.as_str().as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    push_header_trailer(&mut buf, extras);
    Ok(buf)
}

fn is_valid_header_token(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn is_valid_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii() && (b == b'\t' || (b >= 0x20 && b != 0x7F)))
}

fn format_raw_headers<K, V>(
    http_version: &HTTPVersion,
    status_code: StatusCode,
    headers: &[(K, V)],
    transfer_encoding: Option<TransferEncoding>,
    data_length: Option<usize>,
) -> HeaderBuf
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut has_server = false;
    let mut has_date = false;
    let mut last_content_type = None;
    for (idx, (key, value)) in headers.iter().enumerate() {
        let key_str = key.as_ref();
        let val_str = value.as_ref();
        if !is_valid_header_token(key_str)
            || !is_valid_header_value(val_str)
            || is_forbidden_response_header(key_str)
        {
            continue;
        }
        if key_str.eq_ignore_ascii_case("Content-Type") {
            last_content_type = Some(idx);
        } else if key_str.eq_ignore_ascii_case("Server") {
            has_server = true;
        } else if key_str.eq_ignore_ascii_case("Date") {
            has_date = true;
        }
    }

    let mut buf = HeaderBuf::new();
    push_status_line(&mut buf, http_version, status_code);
    if !has_server {
        buf.extend_from_slice(b"Server: tiny-http (Rust)\r\n");
    }
    if !has_date {
        buf.extend_from_slice(b"Date: ");
        push_current_http_date(&mut buf);
        buf.extend_from_slice(b"\r\n");
    }
    for (idx, (key, value)) in headers.iter().enumerate() {
        let key_str = key.as_ref();
        let val_str = value.as_ref();
        if !is_valid_header_token(key_str)
            || !is_valid_header_value(val_str)
            || is_forbidden_response_header(key_str)
        {
            continue;
        }
        if key_str.eq_ignore_ascii_case("Content-Type") && Some(idx) != last_content_type {
            continue;
        }
        buf.extend_from_slice(key_str.as_bytes());
        buf.extend_from_slice(b": ");
        buf.extend_from_slice(val_str.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    push_header_trailer(
        &mut buf,
        &HeaderExtras {
            include_server: !has_server,
            include_date: !has_date,
            upgrade: None,
            transfer_encoding,
            data_length,
        },
    );
    buf
}

fn write_all_two_slices<W: Write>(
    writer: &mut W,
    mut first: &[u8],
    mut second: &[u8],
) -> IoResult<()> {
    while !first.is_empty() {
        if second.is_empty() {
            return writer.write_all(first);
        }
        let slices = [IoSlice::new(first), IoSlice::new(second)];
        match writer.write_vectored(&slices) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write vectored response slices",
                ));
            }
            Ok(written) => {
                let total = first.len() + second.len();
                assert!(
                    written <= total,
                    "write_vectored reported {written} bytes exceeding {total} input bytes"
                );
                if written < first.len() {
                    first = &first[written..];
                } else {
                    let body_written = written - first.len();
                    first = &[];
                    second = &second[body_written..];
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    if !second.is_empty() {
        writer.write_all(second)?;
    }
    Ok(())
}

pub fn raw_print_bytes<W, K, V>(
    mut writer: W,
    http_version: &HTTPVersion,
    requested_te: Option<TransferEncoding>,
    status_code: StatusCode,
    headers: &[(K, V)],
    body: &[u8],
    do_not_send_body: bool,
) -> IoResult<()>
where
    W: Write,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let transfer_encoding = Some(choose_transfer_encoding_with_te(
        status_code,
        requested_te,
        http_version,
        &Some(body.len()),
        false,
        usize::MAX,
    ));
    let do_not_send_body = do_not_send_body || matches!(status_code.0, 100..=199 | 204 | 304);
    let header_buf = format_raw_headers(
        http_version,
        status_code,
        headers,
        transfer_encoding,
        Some(body.len()),
    );

    if do_not_send_body || body.is_empty() {
        return writer.write_all(header_buf.as_slice());
    }

    match transfer_encoding {
        Some(TransferEncoding::Identity) => {
            write_all_two_slices(&mut writer, header_buf.as_slice(), body)
        }
        Some(TransferEncoding::Chunked) => {
            use chunked_transfer::Encoder;
            writer.write_all(header_buf.as_slice())?;
            let mut encoder = Encoder::new(writer);
            encoder.write_all(body)
        }
        None => writer.write_all(header_buf.as_slice()),
    }
}

fn copy_with_buf<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
) -> IoResult<()> {
    loop {
        match reader.read(buf) {
            Ok(0) => return Ok(()),
            Ok(len) => writer.write_all(&buf[..len])?,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn copy_body<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    data_length: Option<usize>,
) -> IoResult<()> {
    if data_length.is_some_and(|len| len <= SMALL_COPY_BUF_BYTES) {
        let mut buf = [0u8; SMALL_COPY_BUF_BYTES];
        copy_with_buf(reader, writer, &mut buf)
    } else {
        let mut buf = [0u8; LARGE_COPY_BUF_BYTES];
        copy_with_buf(reader, writer, &mut buf)
    }
}

pub fn parse_requested_transfer_encoding(request_headers: &[Header]) -> Option<TransferEncoding> {
    use crate::util;

    request_headers
        .iter()
        .find(|h| h.field.equiv("TE"))
        .and_then(|header| {
            let mut parse = util::parse_header_value(header.value.as_str());
            parse.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(Ordering::Equal));
            for &(encoding, weight) in &parse {
                if weight <= 0.0 {
                    continue;
                }
                if let Ok(te) = TransferEncoding::from_str(encoding) {
                    return Some(te);
                }
            }
            None
        })
}

fn choose_transfer_encoding_with_te(
    status_code: StatusCode,
    user_request: Option<TransferEncoding>,
    http_version: &HTTPVersion,
    entity_length: &Option<usize>,
    has_additional_headers: bool,
    chunked_threshold: usize,
) -> TransferEncoding {
    // HTTP 1.0 doesn't support other encoding
    if *http_version <= (1, 0) {
        return TransferEncoding::Identity;
    }

    // Per section 3.3.1 of RFC7230:
    // A server MUST NOT send a Transfer-Encoding header field in any response with a status code
    // of 1xx (Informational) or 204 (No Content).
    if status_code.0 < 200 || status_code.0 == 204 {
        return TransferEncoding::Identity;
    }

    if let Some(user_request) = user_request {
        return user_request;
    }

    if has_additional_headers {
        return TransferEncoding::Chunked;
    }

    if entity_length
        .as_ref()
        .is_none_or(|value| *value >= chunked_threshold)
    {
        return TransferEncoding::Chunked;
    }

    TransferEncoding::Identity
}

impl<R> Response<R>
where
    R: Read,
{
    /// Creates a new Response object.
    ///
    /// The `additional_headers` argument is a receiver that
    ///  may provide headers even after the response has been sent.
    ///
    /// All the other arguments are straight-forward.
    pub fn new(
        status_code: StatusCode,
        headers: Vec<Header>,
        data: R,
        data_length: Option<usize>,
        additional_headers: Option<Receiver<Header>>,
    ) -> Self {
        let mut response = Self {
            reader: data,
            status_code,
            headers: Vec::with_capacity(headers.len()),
            data_length,
            chunked_threshold: None,
        };

        for h in headers {
            response.add_header(h);
        }

        // dummy implementation
        if let Some(additional_headers) = additional_headers {
            for h in additional_headers.iter() {
                response.add_header(h);
            }
        }

        response
    }

    /// Set a threshold for `Content-Length` where we chose chunked
    /// transfer. Notice that chunked transfer might happen regardless of
    /// this threshold, for instance when the request headers indicate
    /// it is wanted or when there is no `Content-Length`.
    pub const fn with_chunked_threshold(mut self, length: usize) -> Self {
        self.chunked_threshold = Some(length);
        self
    }

    /// Convert the response into the underlying `Read` type.
    ///
    /// This is mainly useful for testing as it must consume the `Response`.
    pub fn into_reader(self) -> R {
        self.reader
    }

    /// The current `Content-Length` threshold for switching over to
    /// chunked transfer. The default is 32768 bytes. Notice that
    /// chunked transfer is mutually exclusive with sending a
    /// `Content-Length` header as per the HTTP spec.
    pub fn chunked_threshold(&self) -> usize {
        self.chunked_threshold.unwrap_or(32768)
    }

    /// Adds a header to the list.
    /// Does all the checks.
    pub fn add_header<H>(&mut self, header: H)
    where
        H: Into<Header>,
    {
        let header = header.into();

        // ignoring forbidden headers
        if header.field.equiv("Connection")
            || header.field.equiv("Trailer")
            || header.field.equiv("Transfer-Encoding")
            || header.field.equiv("Upgrade")
        {
            return;
        }

        // if the header is Content-Length, setting the data length
        if header.field.equiv("Content-Length") {
            if let Ok(val) = usize::from_str(header.value.as_str()) {
                self.data_length = Some(val);
            }

            return;
        // if the header is Content-Type and it's already set, overwrite it
        } else if header.field.equiv("Content-Type") {
            if let Some(content_type_header) = self
                .headers
                .iter_mut()
                .find(|h| h.field.equiv("Content-Type"))
            {
                content_type_header.value = header.value;
                return;
            }
        }

        self.headers.push(header);
    }

    /// Returns the same request, but with an additional header.
    ///
    /// Some headers cannot be modified and some other have a
    ///  special behavior. See the documentation above.
    #[inline]
    pub fn with_header<H>(mut self, header: H) -> Self
    where
        H: Into<Header>,
    {
        self.add_header(header.into());
        self
    }

    /// Returns the same request, but with a different status code.
    #[inline]
    pub fn with_status_code<S>(mut self, code: S) -> Self
    where
        S: Into<StatusCode>,
    {
        self.status_code = code.into();
        self
    }

    /// Returns the same request, but with different data.
    pub fn with_data<S>(self, reader: S, data_length: Option<usize>) -> Response<S>
    where
        S: Read,
    {
        Response {
            reader,
            headers: self.headers,
            status_code: self.status_code,
            data_length,
            chunked_threshold: self.chunked_threshold,
        }
    }

    /// Prints the HTTP response to a writer.
    ///
    /// This function is the one used to send the response to the client's socket.
    /// Therefore you shouldn't expect anything pretty-printed or even readable.
    ///
    /// The HTTP version and headers passed as arguments are used to
    ///  decide which features (most notably, encoding) to use.
    ///
    /// Note: does not flush the writer.
    pub fn raw_print<W: Write>(
        self,
        writer: W,
        http_version: HTTPVersion,
        request_headers: &[Header],
        do_not_send_body: bool,
        upgrade: Option<&str>,
    ) -> IoResult<()> {
        let requested_te = parse_requested_transfer_encoding(request_headers);
        self.raw_print_with_te(
            writer,
            http_version,
            requested_te,
            do_not_send_body,
            upgrade,
        )
    }

    pub(crate) fn raw_print_with_te<W: Write>(
        mut self,
        mut writer: W,
        http_version: HTTPVersion,
        requested_te: Option<TransferEncoding>,
        do_not_send_body: bool,
        upgrade: Option<&str>,
    ) -> IoResult<()> {
        let mut transfer_encoding = Some(choose_transfer_encoding_with_te(
            self.status_code,
            requested_te,
            &http_version,
            &self.data_length,
            false,
            self.chunked_threshold(),
        ));

        let include_date = !self.headers.iter().any(|h| h.field.equiv("Date"));
        let include_server = !self.headers.iter().any(|h| h.field.equiv("Server"));
        if upgrade.is_some() {
            transfer_encoding = None;
        }

        // HTTP/1.0 identity responses require a known Content-Length; buffer only that legacy case.
        let (buffered_body, data_length) = match (self.data_length, transfer_encoding) {
            (Some(l), _) => (None, Some(l)),
            (None, Some(TransferEncoding::Identity)) => {
                let mut buf = Vec::new();
                self.reader.read_to_end(&mut buf)?;
                let l = buf.len();
                (Some(buf), Some(l))
            }
            _ => (None, None),
        };

        let do_not_send_body =
            do_not_send_body || matches!(self.status_code.0, 100..=199 | 204 | 304);

        let header_buf = format_message_header(
            &http_version,
            &self.status_code,
            &self.headers,
            &HeaderExtras {
                include_server,
                include_date,
                upgrade,
                transfer_encoding,
                data_length,
            },
        )?;

        if do_not_send_body {
            return writer.write_all(header_buf.as_slice());
        }

        match transfer_encoding {
            Some(TransferEncoding::Chunked) => {
                use chunked_transfer::Encoder;

                writer.write_all(header_buf.as_slice())?;
                let mut encoder = Encoder::new(writer);
                if let Some(buf) = buffered_body {
                    encoder.write_all(&buf)?;
                } else {
                    copy_body(&mut self.reader, &mut encoder, data_length)?;
                }
            }

            Some(TransferEncoding::Identity) => {
                let data_length =
                    data_length.expect("identity transfer requires known data length");
                if data_length == 0 {
                    writer.write_all(header_buf.as_slice())?;
                } else if let Some(buf) = buffered_body {
                    write_all_two_slices(&mut writer, header_buf.as_slice(), &buf)?;
                } else {
                    writer.write_all(header_buf.as_slice())?;
                    copy_body(&mut self.reader, &mut writer, Some(data_length))?;
                }
            }

            None => writer.write_all(header_buf.as_slice())?,
        }

        Ok(())
    }

    /// Retrieves the current value of the `Response` status code
    pub const fn status_code(&self) -> StatusCode {
        self.status_code
    }

    /// Retrieves the current value of the `Response` data length
    pub const fn data_length(&self) -> Option<usize> {
        self.data_length
    }

    /// Retrieves the current list of `Response` headers
    pub fn headers(&self) -> &[Header] {
        &self.headers
    }
}

impl<R> Response<R>
where
    R: Read + Send + 'static,
{
    /// Turns this response into a `Response<Box<Read + Send>>`.
    pub fn boxed(self) -> ResponseBox {
        Response {
            reader: Box::new(self.reader) as Box<dyn Read + Send>,
            status_code: self.status_code,
            headers: self.headers,
            data_length: self.data_length,
            chunked_threshold: self.chunked_threshold,
        }
    }
}

impl Response<File> {
    /// Builds a new `Response` from a `File`.
    ///
    /// The `Content-Type` will **not** be automatically detected,
    ///  you must set it yourself.
    pub fn from_file(file: File) -> Self {
        let file_size = file.metadata().ok().map(|v| v.len() as usize);

        Self::new(
            StatusCode(200),
            Vec::with_capacity(0),
            file,
            file_size,
            None,
        )
    }
}

impl Response<Cursor<Vec<u8>>> {
    pub fn from_data<D>(data: D) -> Self
    where
        D: Into<Vec<u8>>,
    {
        let data = data.into();
        let data_len = data.len();

        Self::new(
            StatusCode(200),
            Vec::with_capacity(0),
            Cursor::new(data),
            Some(data_len),
            None,
        )
    }

    pub fn from_string<S>(data: S) -> Self
    where
        S: Into<String>,
    {
        let data = data.into();
        let data_len = data.len();

        Self::new(
            StatusCode(200),
            vec![
                Header::from_bytes(&b"Content-Type"[..], &b"text/plain; charset=UTF-8"[..])
                    .unwrap(),
            ],
            Cursor::new(data.into_bytes()),
            Some(data_len),
            None,
        )
    }
}

impl Response<io::Empty> {
    /// Builds an empty `Response` with the given status code.
    pub fn empty<S>(status_code: S) -> Self
    where
        S: Into<StatusCode>,
    {
        Self::new(
            status_code.into(),
            Vec::with_capacity(0),
            io::empty(),
            Some(0),
            None,
        )
    }

    /// DEPRECATED. Use `empty` instead.
    pub fn new_empty(status_code: StatusCode) -> Self {
        Self::empty(status_code)
    }
}

impl Clone for Response<io::Empty> {
    fn clone(&self) -> Self {
        Self {
            reader: io::empty(),
            status_code: self.status_code,
            headers: self.headers.clone(),
            data_length: self.data_length,
            chunked_threshold: self.chunked_threshold,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        HEADER_STACK_CAPACITY_BYTES, HeaderBuf, TransferEncoding, raw_print_bytes,
        write_all_two_slices,
    };
    use crate::{HTTPVersion, StatusCode};
    use std::io::{self, IoSlice, Write};

    struct PartialVectoredWriter {
        out: Vec<u8>,
        max_per_call: usize,
        interrupt_next: bool,
        vectored_calls: usize,
    }

    impl Write for PartialVectoredWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.interrupt_next {
                self.interrupt_next = false;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let take = buf.len().min(self.max_per_call);
            self.out.extend_from_slice(&buf[..take]);
            Ok(take)
        }

        fn write_vectored(&mut self, bufs: &[IoSlice<'_>]) -> io::Result<usize> {
            self.vectored_calls += 1;
            if self.interrupt_next {
                self.interrupt_next = false;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let mut budget = self.max_per_call;
            let mut total = 0;
            for slice in bufs {
                let take = slice.len().min(budget);
                self.out.extend_from_slice(&slice[..take]);
                total += take;
                budget -= take;
                if budget == 0 {
                    break;
                }
            }
            Ok(total)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn header_buf_uses_stack_then_spills_to_heap_cleanly() {
        let mut buf = HeaderBuf::new();
        buf.extend_from_slice(&vec![b'a'; HEADER_STACK_CAPACITY_BYTES]);
        assert!(buf.heap.is_none());
        assert_eq!(buf.as_slice().len(), HEADER_STACK_CAPACITY_BYTES);

        buf.extend_from_slice(b"overflow");
        assert!(buf.heap.is_some());
        assert_eq!(buf.as_slice().len(), HEADER_STACK_CAPACITY_BYTES + 8);
        assert!(buf.as_slice().ends_with(b"overflow"));
    }

    #[test]
    fn write_all_two_slices_handles_partial_and_interrupted_writes() {
        for max_per_call in [1, 3, 5, 7, 16, 64] {
            let mut writer = PartialVectoredWriter {
                out: Vec::new(),
                max_per_call,
                interrupt_next: true,
                vectored_calls: 0,
            };
            write_all_two_slices(&mut writer, b"HEAD:", b"BODY-PAYLOAD").unwrap();
            assert_eq!(writer.out, b"HEAD:BODY-PAYLOAD");
            assert!(writer.vectored_calls >= 1);
        }
    }

    #[test]
    fn raw_print_bytes_filters_headers_overwrites_content_type_and_uses_vectored_write() {
        let mut writer = PartialVectoredWriter {
            out: Vec::new(),
            max_per_call: 4096,
            interrupt_next: false,
            vectored_calls: 0,
        };
        let headers = [
            ("Content-Type", "text/plain"),
            ("Content-Type", "application/json"),
            ("Connection", "close"),
            ("Content-Length", "999"),
            ("X-Bad-\u{00e9}", "ignored"),
            ("X-Custom", "ok"),
        ];
        raw_print_bytes(
            &mut writer,
            &HTTPVersion(1, 1),
            None,
            StatusCode(200),
            &headers,
            b"{\"ok\":true}",
            false,
        )
        .unwrap();

        let rendered = String::from_utf8(writer.out).unwrap();
        assert_eq!(writer.vectored_calls, 1);
        assert!(rendered.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(rendered.contains("Content-Type: application/json\r\n"));
        assert!(!rendered.contains("text/plain"));
        assert!(!rendered.contains("Connection:"));
        assert!(!rendered.contains("Content-Length: 999"));
        assert!(rendered.contains("Content-Length: 11\r\n"));
        assert!(rendered.contains("X-Custom: ok\r\n"));
        assert!(rendered.ends_with("\r\n\r\n{\"ok\":true}"));
    }

    #[test]
    fn raw_print_bytes_honors_te_chunked_and_head_omits_body() {
        let mut chunked_out = Vec::new();
        raw_print_bytes(
            &mut chunked_out,
            &HTTPVersion(1, 1),
            Some(TransferEncoding::Chunked),
            StatusCode(200),
            &[("Content-Type", "text/plain")],
            b"hello",
            false,
        )
        .unwrap();
        let chunked_str = String::from_utf8(chunked_out).unwrap();
        assert!(chunked_str.contains("Transfer-Encoding: chunked\r\n"));
        assert!(chunked_str.ends_with("\r\n\r\n5\r\nhello\r\n0\r\n\r\n"));

        let mut head_out = Vec::new();
        raw_print_bytes(
            &mut head_out,
            &HTTPVersion(1, 1),
            None,
            StatusCode(200),
            &[("Content-Type", "text/plain")],
            b"hello",
            true,
        )
        .unwrap();
        let head_str = String::from_utf8(head_out).unwrap();
        assert!(head_str.contains("Content-Length: 5\r\n"));
        assert!(head_str.ends_with("\r\n\r\n"));
    }
}
