use std::backtrace::{Backtrace, BacktraceStatus};
use std::fmt;

/// Categorized failure reasons for Dahua HTTP CGI operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Kind {
    /// Request parameters, paths, channels, or configuration values are invalid.
    InvalidInput,
    /// Authentication failed, was rejected, or offered only a disallowed scheme.
    Authentication,
    /// The device or firmware does not support the requested capability or endpoint.
    Unsupported,
    /// The requested endpoint or resource was not found on the device.
    NotFound,
    /// The device rejected the operation at the protocol or CGI application layer.
    DeviceError,
    /// The device rate-limited or locked out requests.
    RateLimited,
    /// A network connect, send, read, or stream progress deadline expired.
    Timeout,
    /// The caller requested cancellation before completion.
    Cancelled,
    /// A socket, TLS, or I/O transport operation failed.
    Transport,
    /// Peer framing, headers, status, or payload syntax violated the protocol.
    Protocol,
    /// A response, scalar field, header block, or frame exceeded configured limits.
    ResponseTooLarge,
}

/// Redacted protocol or transport error that never exposes credentials or peer payloads.
#[derive(Debug)]
pub struct Error {
    kind: Kind,
    http_status: Option<u16>,
    backtrace: Backtrace,
}

impl Error {
    pub(crate) const fn new(kind: Kind) -> Self {
        Self {
            kind,
            http_status: None,
            backtrace: Backtrace::disabled(),
        }
    }

    #[cfg(feature = "ureq")]
    pub(crate) const fn with_http_status(kind: Kind, status: u16) -> Self {
        Self {
            kind,
            http_status: Some(status),
            backtrace: Backtrace::disabled(),
        }
    }

    /// Returns the error category.
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// Returns the HTTP status code when the failure came from an HTTP response.
    pub const fn http_status(&self) -> Option<u16> {
        self.http_status
    }

    /// Reports invalid caller arguments, paths, channels, or credentials.
    pub const fn is_invalid_input(&self) -> bool {
        matches!(self.kind, Kind::InvalidInput)
    }

    /// Reports an authentication rejection or disallowed challenge scheme.
    pub const fn is_authentication(&self) -> bool {
        matches!(self.kind, Kind::Authentication)
    }

    /// Reports that the device does not support the requested feature.
    pub const fn is_unsupported(&self) -> bool {
        matches!(self.kind, Kind::Unsupported)
    }

    /// Reports that the requested endpoint or resource was not found.
    pub const fn is_not_found(&self) -> bool {
        matches!(self.kind, Kind::NotFound)
    }

    /// Reports a device-level CGI error response.
    pub const fn is_device_error(&self) -> bool {
        matches!(self.kind, Kind::DeviceError)
    }

    /// Reports that the device rate-limited or temporarily locked out requests.
    pub const fn is_rate_limited(&self) -> bool {
        matches!(self.kind, Kind::RateLimited)
    }

    /// Reports an expired connect, request, or stream deadline.
    pub const fn is_timeout(&self) -> bool {
        matches!(self.kind, Kind::Timeout)
    }

    /// Reports caller-requested cancellation.
    pub const fn is_cancelled(&self) -> bool {
        matches!(self.kind, Kind::Cancelled)
    }

    /// Reports a socket or TLS transport failure.
    pub const fn is_transport(&self) -> bool {
        matches!(self.kind, Kind::Transport)
    }

    /// Reports malformed or truncated protocol framing or payloads.
    pub const fn is_protocol(&self) -> bool {
        matches!(self.kind, Kind::Protocol)
    }

    /// Reports that a response, header block, or scalar exceeded configured bounds.
    pub const fn is_response_too_large(&self) -> bool {
        matches!(self.kind, Kind::ResponseTooLarge)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self.kind {
            Kind::InvalidInput => "Invalid Dahua request or configuration",
            Kind::Authentication => "Dahua authentication failed",
            Kind::Unsupported => "Dahua device does not support this capability",
            Kind::NotFound => "Dahua resource was not found",
            Kind::DeviceError => "Dahua device rejected the operation",
            Kind::RateLimited => "Dahua device rate-limited requests",
            Kind::Timeout => "Dahua network deadline expired",
            Kind::Cancelled => "Dahua operation cancelled",
            Kind::Transport => "Dahua network transport failed",
            Kind::Protocol => "Malformed or truncated Dahua protocol data",
            Kind::ResponseTooLarge => "Dahua response exceeded configured size limit",
        };
        formatter.write_str(message)?;
        if let Some(status) = self.http_status {
            write!(formatter, " (HTTP {status})")?;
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
        Self::new(Kind::Authentication)
    }
}

impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::new(Kind::Protocol)
    }
}

#[cfg(feature = "ureq")]
impl From<ureq::Error> for Error {
    fn from(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Timeout(_) => Self::new(Kind::Timeout),
            ureq::Error::Io(error) => Self::from(error),
            ureq::Error::Other(error) => error
                .downcast::<Self>()
                .map_or_else(|_| Self::new(Kind::Transport), |error| *error),
            _ => Self::new(Kind::Transport),
        }
    }
}

#[cfg(feature = "ureq")]
impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        let kind = error.kind();
        if let Some(cause) = error
            .into_inner()
            .and_then(|cause| cause.downcast::<ureq::Error>().ok())
        {
            return Self::from(*cause);
        }
        if kind == std::io::ErrorKind::TimedOut {
            return Self::new(Kind::Timeout);
        }
        Self::new(Kind::Transport)
    }
}
