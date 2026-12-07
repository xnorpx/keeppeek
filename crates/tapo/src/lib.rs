//! Local TP-Link Tapo camera control, KLAP, and TCP 8800 media protocol implementation.
//!
//! This crate separates Sans-I/O cryptographic, control, event, multipart, MPEG-TS,
//! and recording primitives from optional blocking transport adapters under [`blocking`]
//! and [`media`].

#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]

use std::time::Duration;

#[cfg(feature = "ureq")]
pub mod blocking;
pub mod control;
pub mod credentials;
pub mod crypto;
pub mod error;
pub mod events;
pub mod klap;
pub mod legacy;
pub mod media;
pub mod model;
pub mod multipart;
pub mod recordings;
pub mod tls;
pub mod ts;

/// Maximum TCP/TLS connect timeout for Tapo device connections (5 seconds).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum total timeout for an ordinary control request/response exchange (10 seconds).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Maximum control JSON request or response body size in bytes (256 KiB).
pub const JSON_BODY_MAX: usize = 256 * 1024;

/// Maximum nested JSON depth permitted in parsed Tapo payloads (32).
pub const JSON_DEPTH_MAX: usize = 32;

/// Maximum subrequests inside a single `multipleRequest` batch (16).
pub const BATCH_MAX: usize = 16;

/// Maximum child devices accepted from a hub child list (64).
pub const CHILDREN_MAX: usize = 64;

/// Maximum media or video capability profiles accepted per device (64).
pub const PROFILES_MAX: usize = 64;

/// Maximum TCP 8800 multipart part payload size in bytes (1 MiB).
pub const MEDIA_PART_MAX: usize = 1024 * 1024;

/// Maximum HTTP or multipart header block size in bytes (8 KiB).
pub const HEADER_BYTES_MAX: usize = 8 * 1024;

/// Maximum bytes scanned when resynchronizing a malformed MPEG-TS stream (4096).
pub const TS_RESYNC_BYTES_MAX: usize = 4096;

/// Maximum number of queued operations on a serialized device control client (32).
pub const CONTROL_QUEUE_MAX: usize = 32;

/// Maximum authentication attempts per HTTP Digest media handshake (3).
pub const AUTH_ATTEMPTS_MAX: usize = 3;

const _: () = {
    assert!(
        CONNECT_TIMEOUT.as_secs() > 0,
        "connect timeout must be nonzero"
    );
    assert!(
        REQUEST_TIMEOUT.as_secs() >= CONNECT_TIMEOUT.as_secs(),
        "request timeout must be at least connect timeout"
    );
    assert!(JSON_BODY_MAX > 0 && JSON_BODY_MAX <= MEDIA_PART_MAX);
    assert!(JSON_DEPTH_MAX >= 8 && BATCH_MAX > 0);
    assert!(CHILDREN_MAX > 0 && PROFILES_MAX > 0);
    assert!(HEADER_BYTES_MAX >= 1024 && TS_RESYNC_BYTES_MAX >= 188);
    assert!(CONTROL_QUEUE_MAX > 0 && AUTH_ATTEMPTS_MAX > 0);
};
