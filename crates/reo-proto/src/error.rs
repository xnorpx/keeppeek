use std::fmt;

#[derive(Debug)]
pub enum BcError {
    /// Caller must feed more bytes to complete the frame.
    Incomplete,
    BadMagic([u8; 4]),
    InvalidHeader(&'static str),
    Encryption(&'static str),
    XmlParse(&'static str),
    Protocol(&'static str),
    AuthFailed(u32),
    WrongRole,
    BufferTooSmall {
        needed: usize,
        available: usize,
    },
    MessageTooLarge {
        size: usize,
        max: usize,
    },
    MediaFrameTooLarge {
        size: usize,
        max: usize,
    },
    InvalidUdpPacket(&'static str),
    UdpChecksumMismatch {
        expected: u32,
        actual: u32,
    },
}

impl fmt::Display for BcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Incomplete => write!(f, "incomplete data"),
            Self::BadMagic(m) => {
                write!(
                    f,
                    "bad magic: {:02x} {:02x} {:02x} {:02x}",
                    m[0], m[1], m[2], m[3]
                )
            }
            Self::InvalidHeader(msg) => write!(f, "invalid header: {msg}"),
            Self::Encryption(msg) => write!(f, "encryption error: {msg}"),
            Self::XmlParse(msg) => write!(f, "XML parse error: {msg}"),
            Self::Protocol(msg) => write!(f, "protocol error: {msg}"),
            Self::AuthFailed(code) => write!(f, "authentication failed: status {code}"),
            Self::WrongRole => write!(f, "command not valid for this session role"),
            Self::BufferTooSmall { needed, available } => {
                write!(f, "buffer too small: need {needed} bytes, have {available}")
            }
            Self::MessageTooLarge { size, max } => {
                write!(f, "message too large: {size} bytes exceeds max {max}")
            }
            Self::MediaFrameTooLarge { size, max } => {
                write!(f, "video frame too large: {size} bytes exceeds max {max}")
            }
            Self::InvalidUdpPacket(message) => write!(f, "invalid UDP packet: {message}"),
            Self::UdpChecksumMismatch { expected, actual } => write!(
                f,
                "UDP checksum mismatch: expected {expected:#010x}, calculated {actual:#010x}"
            ),
        }
    }
}

impl std::error::Error for BcError {}
