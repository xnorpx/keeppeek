#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]

use std::time::Duration;

mod auth;
mod channel;
mod error;
mod request;

pub mod audio;
pub mod events;
pub mod record;

#[cfg(feature = "ureq")]
pub mod blocking;

#[doc(inline)]
pub use auth::{Authorization, Credentials, Session};
#[doc(inline)]
pub use channel::{Channel, parse_rtsp_channel};
#[doc(inline)]
pub use error::{Error, Kind};
#[doc(inline)]
pub use request::{Method, PtzCode, Request};

/// Maximum ordinary CGI response body size in bytes (256 KiB).
pub const RESPONSE_SIZE_BYTES_MAX: usize = 256 * 1024;

/// Maximum JPEG snapshot response body size in bytes (1 MiB).
pub const SNAPSHOT_SIZE_BYTES_MAX: usize = 1024 * 1024;

/// Maximum multipart header block size in bytes (8 KiB).
pub const MULTIPART_HEADER_BYTES_MAX: usize = 8 * 1024;

/// Maximum number of headers parsed in one multipart part (32).
pub const MULTIPART_HEADERS_MAX: usize = 32;

/// Maximum TCP/TLS connect timeout for camera requests (5 seconds).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum total timeout for an ordinary CGI request/response exchange (10 seconds).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum authentication attempts per request, including stale-nonce retries.
pub const AUTH_ATTEMPTS_MAX: usize = 3;

/// Default maximum wait for one complete event-stream part (30 seconds).
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

const _: () = {
    assert!(
        RESPONSE_SIZE_BYTES_MAX <= SNAPSHOT_SIZE_BYTES_MAX,
        "ordinary CGI response limit must not exceed snapshot limit"
    );
    assert!(
        MULTIPART_HEADER_BYTES_MAX > 0 && MULTIPART_HEADERS_MAX > 0,
        "multipart header bounds must be nonzero"
    );
    assert!(AUTH_ATTEMPTS_MAX > 0, "auth attempts max must be nonzero");
    assert!(
        CONNECT_TIMEOUT.as_secs() > 0 && REQUEST_TIMEOUT.as_secs() >= CONNECT_TIMEOUT.as_secs(),
        "request timeout must be nonzero and at least connect timeout"
    );
};
