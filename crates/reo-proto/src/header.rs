use crate::{error::BcError, magic::*};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub msg_id: u32,
    /// Payload size in bytes.
    pub body_len: u32,
    /// Bytes 12..16 packing `channel_id` (u8), `stream_type` (u8), and `msg_num` (u16).
    pub encryption_offset: u32,
    /// Bytes 16..20 packing `response_code` (u16 LE) and `class` (u16 LE).
    ///
    /// Build this field with [`make_status`].
    pub status_class: u32,
    /// Optional extension field present in 24-byte headers.
    pub extension: Option<u32>,
}

impl PacketHeader {
    /// Returns the camera channel from byte 12.
    pub const fn channel_id(&self) -> u8 {
        self.encryption_offset as u8
    }

    /// Returns the stream selector from byte 13.
    pub const fn stream_type_id(&self) -> u8 {
        (self.encryption_offset >> 8) as u8
    }

    /// Returns the request handle from bytes 14..16.
    pub const fn message_number(&self) -> u16 {
        (self.encryption_offset >> 16) as u16
    }

    /// Returns a copy with `message_number` in bytes 14..16.
    pub const fn with_message_number(mut self, message_number: u16) -> Self {
        self.encryption_offset =
            (self.encryption_offset & 0x0000_FFFF) | ((message_number as u32) << 16);
        self
    }

    /// Returns the wire header length in bytes (20 or 24).
    pub const fn header_len(&self) -> usize {
        if self.extension.is_some() {
            HEADER_LEN_EXTENDED
        } else {
            HEADER_LEN_SHORT
        }
    }

    /// Returns the protocol class from the upper 16 bits of `status_class`.
    pub const fn bc_class(&self) -> u16 {
        ((self.status_class >> 16) & 0xFFFF) as u16
    }

    /// Returns the response code from the lower 16 bits of `status_class`.
    pub const fn response_code(&self) -> u16 {
        (self.status_class & 0xFFFF) as u16
    }

    /// Reports whether the payload uses the legacy binary class.
    pub const fn is_binary(&self) -> bool {
        self.bc_class() == BC_CLASS_LEGACY
    }

    /// Reports whether the header uses a modern XML class.
    pub const fn is_modern(&self) -> bool {
        matches!(
            self.bc_class(),
            BC_CLASS_MODERN_EXT | BC_CLASS_MODERN_SHORT | 0x0000
        )
    }

    /// Reports whether the header uses the 24-byte extended format.
    pub const fn is_extended(&self) -> bool {
        matches!(self.bc_class(), BC_CLASS_MODERN_EXT | 0x0000)
    }

    /// Parses a header and returns `(header, bytes_consumed)`.
    ///
    /// Returns `BcError::Incomplete` when `data` is too short, or `BcError::BadMagic`
    /// when the magic bytes do not match.
    pub const fn parse(data: &[u8]) -> Result<(Self, usize), BcError> {
        if data.len() < HEADER_LEN_SHORT {
            return Err(BcError::Incomplete);
        }

        let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
        if !is_header_magic(magic) {
            return Err(BcError::BadMagic([data[0], data[1], data[2], data[3]]));
        }

        let msg_id = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
        let body_len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
        let encryption_offset = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
        let status_class = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);

        let class = ((status_class >> 16) & 0xFFFF) as u16;
        let has_extension = class == BC_CLASS_MODERN_EXT || class == 0x0000;

        if has_extension {
            if data.len() < HEADER_LEN_EXTENDED {
                return Err(BcError::Incomplete);
            }
            let extension = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
            Ok((
                Self {
                    msg_id,
                    body_len,
                    encryption_offset,
                    status_class,
                    extension: Some(extension),
                },
                HEADER_LEN_EXTENDED,
            ))
        } else {
            Ok((
                Self {
                    msg_id,
                    body_len,
                    encryption_offset,
                    status_class,
                    extension: None,
                },
                HEADER_LEN_SHORT,
            ))
        }
    }

    /// Writes the wire header into `buf` and returns bytes written (20 or 24).
    pub fn serialize(&self, buf: &mut [u8; HEADER_LEN_EXTENDED]) -> usize {
        buf[0..4].copy_from_slice(&BC_MAGIC.to_le_bytes());
        buf[4..8].copy_from_slice(&self.msg_id.to_le_bytes());
        buf[8..12].copy_from_slice(&self.body_len.to_le_bytes());
        buf[12..16].copy_from_slice(&self.encryption_offset.to_le_bytes());
        buf[16..20].copy_from_slice(&self.status_class.to_le_bytes());
        self.extension.map_or(HEADER_LEN_SHORT, |ext| {
            buf[20..24].copy_from_slice(&ext.to_le_bytes());
            HEADER_LEN_EXTENDED
        })
    }
}
