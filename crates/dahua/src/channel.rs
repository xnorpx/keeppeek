use std::fmt;
use std::num::NonZeroU32;

use crate::error::{Error, Kind};

const RTSP_URI_BYTES_MAX: usize = 4096;

/// One-based Dahua channel identifier backed by a nonzero integer.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Channel(NonZeroU32);

impl Channel {
    /// Creates a channel from a 1-based channel number.
    ///
    /// # Errors
    /// Rejects channel zero as [`Kind::InvalidInput`].
    pub const fn new(one_based: u32) -> Result<Self, Error> {
        match NonZeroU32::new(one_based) {
            Some(value) => Ok(Self(value)),
            None => Err(Error::new(Kind::InvalidInput)),
        }
    }

    /// Creates a channel from a 0-based index used in Dahua config tables.
    ///
    /// # Errors
    /// Rejects `u32::MAX` because adding one would overflow.
    pub const fn from_zero_based(zero_based: u32) -> Result<Self, Error> {
        let Some(one_based) = zero_based.checked_add(1) else {
            return Err(Error::new(Kind::InvalidInput));
        };
        Self::new(one_based)
    }

    /// Returns the 1-based channel number.
    pub const fn one_based(self) -> u32 {
        self.0.get()
    }

    /// Returns the 0-based table index corresponding to this channel.
    pub const fn zero_based_index(self) -> u32 {
        self.0.get() - 1
    }
}

impl fmt::Display for Channel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// Extracts the 1-based channel from a Dahua `/cam/realmonitor?channel=<n>&subtype=<s>` URI.
///
/// Accepts full `rtsp://` / `http://` URLs or origin-relative `/cam/realmonitor?...`
/// paths within a 4 KiB length bound. Returns `None` for non-matching paths,
/// invalid channel numbers, or conflicting duplicate `channel` query parameters.
pub fn parse_rtsp_channel(uri: &str) -> Option<Channel> {
    if uri.is_empty()
        || uri.len() > RTSP_URI_BYTES_MAX
        || uri.bytes().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    let parsed = if uri.starts_with('/') {
        url::Url::parse(&format!("rtsp://dahua.invalid{uri}")).ok()?
    } else {
        url::Url::parse(uri).ok()?
    };
    if parsed.path() != "/cam/realmonitor" {
        return None;
    }
    let mut found: Option<Channel> = None;
    for (key, value) in parsed.query_pairs() {
        if key == "channel" {
            if found.is_some() {
                return None;
            }
            if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let number = value.parse::<u32>().ok()?;
            found = Some(Channel::new(number).ok()?);
        }
    }
    found
}
