//! Redacted Tapo error taxonomy and vendor error-code classification.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::fmt;

/// Categorized failure reasons for Tapo control, KLAP, and media operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ErrorKind {
    /// Caller-supplied endpoint, credentials, or parameters failed validation.
    InvalidInput,
    /// Device rejected camera account username or password.
    InvalidCameraAccount,
    /// Device rejected Tapo cloud or KLAP account credentials.
    InvalidAccountSecret,
    /// Device rejected port 8800 media secret or Digest credentials.
    InvalidMediaSecret,
    /// Device session token (`stok`), nonce, or user ID expired.
    SessionExpired,
    /// Device temporarily suspended authentication attempts.
    Suspended {
        /// Seconds remaining before retrying authentication.
        retry_after_secs: u64,
    },
    /// Device does not support the requested method or parameter.
    UnsupportedMethod,
    /// Camera privacy / lens mask mode is active and blocked execution.
    PrivacyModeActive,
    /// Pan/tilt motor is currently busy.
    MotorBusy,
    /// Pan/tilt motor reached a limit or private area lock.
    MotorLocked,
    /// Requested PTZ preset ID does not exist.
    PresetMissing,
    /// Camera talkback audio slot is already occupied.
    TalkbackBusy,
    /// Device rejected the request because client or request limits reached capacity.
    TooManyClients,
    /// Live or VOD stream slots on the device are full or occupied.
    StreamSlotsFull,
    /// SD card or hub storage is absent, loading, or unusable.
    StorageUnavailable,
    /// Device is asleep or offline.
    AsleepOrOffline,
    /// TLS certificate or SHA-256 fingerprint pin verification failed.
    TlsMismatch,
    /// Peer payload, JSON structure, HTTP framing, or ciphertext padding was invalid.
    MalformedResponse,
    /// Media payload uses an unsupported or unrecognized codec.
    UnsupportedCodec,
    /// Response, part, header block, or JSON body exceeded configured bounds.
    LimitExceeded,
    /// Network connect, read, write, or stream deadline expired.
    Timeout,
    /// Socket or TLS transport I/O failed.
    Transport,
    /// Caller cancelled the operation before completion.
    Cancelled,
}

/// Redacted Tapo error that never exposes credentials, session tokens, or payloads.
pub struct Error {
    kind: ErrorKind,
    http_status: Option<u16>,
    vendor_code: Option<i64>,
    backtrace: Backtrace,
}

impl Error {
    /// Creates a new error for the given [`ErrorKind`].
    #[must_use]
    pub const fn new(kind: ErrorKind) -> Self {
        Self {
            kind,
            http_status: None,
            vendor_code: None,
            backtrace: Backtrace::disabled(),
        }
    }

    /// Creates an error annotated with an HTTP status code.
    #[must_use]
    pub const fn with_http_status(kind: ErrorKind, status: u16) -> Self {
        Self {
            kind,
            http_status: Some(status),
            vendor_code: None,
            backtrace: Backtrace::disabled(),
        }
    }

    /// Creates an error annotated with a numeric Tapo vendor error code.
    #[must_use]
    pub const fn with_vendor_code(kind: ErrorKind, code: i64) -> Self {
        Self {
            kind,
            http_status: None,
            vendor_code: Some(code),
            backtrace: Backtrace::disabled(),
        }
    }

    /// Returns the error category.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// Returns the HTTP status code when the error originated from an HTTP response.
    #[must_use]
    pub const fn http_status(&self) -> Option<u16> {
        self.http_status
    }

    /// Returns the numeric vendor error code when present.
    #[must_use]
    pub const fn vendor_code(&self) -> Option<i64> {
        self.vendor_code
    }

    /// Returns the remaining suspension window in seconds when [`ErrorKind::Suspended`].
    #[must_use]
    pub const fn retry_after_secs(&self) -> Option<u64> {
        match self.kind {
            ErrorKind::Suspended { retry_after_secs } => Some(retry_after_secs),
            _ => None,
        }
    }

    /// Maps a numeric Tapo JSON `error_code` into a typed [`Error`].
    #[must_use]
    pub const fn from_vendor_code(code: i64, retry_after_secs: Option<u64>) -> Self {
        let kind = classify_vendor_code(code, retry_after_secs);
        Self::with_vendor_code(kind, code)
    }

    /// Reports whether this failure indicates an expired session or nonce worth one read retry.
    #[must_use]
    pub const fn is_session_expired(&self) -> bool {
        matches!(self.kind, ErrorKind::SessionExpired)
    }

    /// Reports whether this failure is a temporary authentication suspension.
    #[must_use]
    pub const fn is_suspended(&self) -> bool {
        matches!(self.kind, ErrorKind::Suspended { .. })
    }

    /// Reports whether the device rejected the method or parameter as unsupported.
    #[must_use]
    pub const fn is_unsupported(&self) -> bool {
        matches!(self.kind, ErrorKind::UnsupportedMethod)
    }
}

const fn classify_vendor_code(code: i64, retry_after_secs: Option<u64>) -> ErrorKind {
    match code {
        -40404 | -40408 => ErrorKind::Suspended {
            retry_after_secs: match retry_after_secs {
                Some(secs) if secs > 0 => secs,
                _ => 60,
            },
        },
        -40401 | -40409 | -40413 | -40421 | -1102 | 9999 | -71103 | -71105 | -10003 => {
            ErrorKind::SessionExpired
        }
        -40411 | -40414 | -60506 | -40209 | -1501 | 1111 | 1100 | 1003 | -1005 => {
            ErrorKind::InvalidCameraAccount
        }
        -40412 | -40418 | -40420 => ErrorKind::InvalidAccountSecret,
        -3 | -2001 => ErrorKind::InvalidMediaSecret,
        -40105 | -40106 | -40101 | -40210 | -80101 => ErrorKind::UnsupportedMethod,
        -64324 => ErrorKind::PrivacyModeActive,
        -64303 | -64305 => ErrorKind::MotorBusy,
        -64304 | -64336 => ErrorKind::MotorLocked,
        -64302 | -64321 => ErrorKind::PresetMissing,
        -52411 => ErrorKind::TalkbackBusy,
        -52407 | -52419 | -52405 | -40109 | -100001 => ErrorKind::TooManyClients,
        -71101 | -71102 | -52435 | -52417 | -69096 => ErrorKind::StreamSlotsFull,
        -52409 | -71114 | -71115 | -52422 | -1104 => ErrorKind::StorageUnavailable,
        -1007 | -20002 | 15006 | -90404 => ErrorKind::AsleepOrOffline,
        40108 | -100005 | -100006 => ErrorKind::Timeout,
        -69094 | -1101 | -10001 => ErrorKind::Transport,
        _ => ErrorKind::MalformedResponse,
    }
}

const fn kind_message(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::InvalidInput => "Invalid Tapo request or configuration",
        ErrorKind::InvalidCameraAccount => "Invalid Tapo camera account credentials",
        ErrorKind::InvalidAccountSecret => "Invalid Tapo cloud or KLAP account secret",
        ErrorKind::InvalidMediaSecret => "Invalid Tapo port 8800 media secret",
        ErrorKind::SessionExpired => "Tapo session or nonce expired",
        ErrorKind::Suspended { .. } => "Tapo device temporarily suspended authentication",
        ErrorKind::UnsupportedMethod => "Tapo device does not support this method",
        ErrorKind::PrivacyModeActive => "Tapo privacy mode is active",
        ErrorKind::MotorBusy => "Tapo motor is busy",
        ErrorKind::MotorLocked => "Tapo motor reached range limit or private area",
        ErrorKind::PresetMissing => "Tapo PTZ preset was not found",
        ErrorKind::TalkbackBusy => "Tapo talkback audio slot is already in use",
        ErrorKind::TooManyClients => "Tapo device client or request limit reached",
        ErrorKind::StreamSlotsFull => "Tapo media or VOD stream slots are full",
        ErrorKind::StorageUnavailable => "Tapo SD card or hub storage is unavailable",
        ErrorKind::AsleepOrOffline => "Tapo device is asleep or offline",
        ErrorKind::TlsMismatch => "Tapo TLS certificate or fingerprint mismatch",
        ErrorKind::MalformedResponse => "Malformed or invalid Tapo protocol response",
        ErrorKind::UnsupportedCodec => "Unsupported Tapo media codec",
        ErrorKind::LimitExceeded => "Tapo payload exceeded configured protocol bounds",
        ErrorKind::Timeout => "Tapo network deadline expired",
        ErrorKind::Transport => "Tapo network transport failed",
        ErrorKind::Cancelled => "Tapo operation cancelled",
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Error")
            .field("kind", &self.kind)
            .field("http_status", &self.http_status)
            .field("vendor_code", &self.vendor_code)
            .finish()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(kind_message(self.kind))?;
        if let ErrorKind::Suspended { retry_after_secs } = self.kind {
            write!(formatter, " (retry after {retry_after_secs}s)")?;
        }
        if let Some(status) = self.http_status {
            write!(formatter, " (HTTP {status})")?;
        }
        if let Some(code) = self.vendor_code {
            write!(formatter, " (code {code})")?;
        }
        if self.backtrace.status() == BacktraceStatus::Captured {
            write!(formatter, "\n{}", self.backtrace)?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

impl From<digest_auth::Error> for Error {
    fn from(_: digest_auth::Error) -> Self {
        Self::new(ErrorKind::InvalidMediaSecret)
    }
}

impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::new(ErrorKind::MalformedResponse)
    }
}

impl From<rustls::Error> for Error {
    fn from(error: rustls::Error) -> Self {
        match error {
            rustls::Error::InvalidCertificate(_) => Self::new(ErrorKind::TlsMismatch),
            _ => Self::new(ErrorKind::Transport),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        if matches!(
            error.kind(),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
        ) {
            return Self::new(ErrorKind::Timeout);
        }
        Self::new(ErrorKind::Transport)
    }
}

#[cfg(feature = "ureq")]
impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Timeout(_) => Self::new(ErrorKind::Timeout),
            ureq::Error::Io(io_err) => {
                let kind = io_err.kind();
                if let Some(inner) = io_err.into_inner()
                    && let Ok(tapo_err) = inner.downcast::<Self>()
                {
                    return *tapo_err;
                }
                if matches!(
                    kind,
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) {
                    return Self::new(ErrorKind::Timeout);
                }
                Self::new(ErrorKind::Transport)
            }
            ureq::Error::Other(other) => match other.downcast::<Self>() {
                Ok(tapo_err) => *tapo_err,
                Err(other) => other.downcast::<rustls::Error>().map_or_else(
                    |_| Self::new(ErrorKind::Transport),
                    |tls_err| Self::from(*tls_err),
                ),
            },
            _ => Self::new(ErrorKind::Transport),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_suspension_codes_classify_as_suspended() {
        assert_eq!(
            Error::from_vendor_code(-40411, Some(5)).kind(),
            ErrorKind::InvalidCameraAccount
        );
        assert_eq!(
            Error::from_vendor_code(-40404, Some(1800)).kind(),
            ErrorKind::Suspended {
                retry_after_secs: 1800
            }
        );
        assert_eq!(
            Error::from_vendor_code(-40408, None).kind(),
            ErrorKind::Suspended {
                retry_after_secs: 60
            }
        );
    }
}
