//! Error types for the AAC-LC decoder.

use std::{fmt, io};

/// Error returned while initializing or decoding an AAC-LC stream.
#[derive(Debug)]
pub enum AacError {
    /// Underlying bitstream I/O failure (for example, truncated frame).
    Io(io::Error),
    /// Invalid or corrupt AAC-LC bitstream syntax.
    Decode(&'static str),
    /// Feature outside baseline AAC-LC (for example, SBR, coupling, or >2 channels).
    Unsupported(&'static str),
}

impl fmt::Display for AacError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "aac io error: {err}"),
            Self::Decode(msg) => write!(f, "aac decode error: {msg}"),
            Self::Unsupported(msg) => write!(f, "aac unsupported feature: {msg}"),
        }
    }
}

impl std::error::Error for AacError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Decode(_) | Self::Unsupported(_) => None,
        }
    }
}

impl From<io::Error> for AacError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Convenience result alias used throughout `aac-lc`.
pub type Result<T> = std::result::Result<T, AacError>;

#[inline]
pub(crate) const fn decode_error<T>(message: &'static str) -> Result<T> {
    Err(AacError::Decode(message))
}

#[inline]
pub(crate) const fn unsupported_error<T>(message: &'static str) -> Result<T> {
    Err(AacError::Unsupported(message))
}
