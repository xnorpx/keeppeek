use crate::{error::BcError, header::PacketHeader, magic::*};

/// Complete raw Baichuan message before decryption.
#[derive(Debug)]
pub struct RawMessage {
    pub header: PacketHeader,
    /// Payload bytes, still encrypted when encryption is active.
    pub body: Vec<u8>,
}

/// Accumulates a TCP byte stream and extracts complete Baichuan messages.
pub struct ReadBuffer {
    buf: Vec<u8>,
}

impl ReadBuffer {
    pub const fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub const fn len(&self) -> usize {
        self.buf.len()
    }

    pub const fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn extend(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Extracts the next complete message, or returns `Ok(None)` when input is incomplete.
    pub fn try_parse_message(&mut self) -> Result<Option<RawMessage>, BcError> {
        if self.buf.len() < HEADER_LEN_SHORT {
            return Ok(None);
        }

        if !has_header_magic(&self.buf) {
            if let Some(offset) = self.scan_for_magic() {
                self.buf.drain(..offset);
                if self.buf.len() < HEADER_LEN_SHORT {
                    return Ok(None);
                }
            } else {
                // Keep the last 3 bytes in case a 4-byte magic straddles the next read.
                let keep = self.buf.len().min(3);
                let drain_to = self.buf.len() - keep;
                self.buf.drain(..drain_to);
                return Ok(None);
            }
        }

        let (header, header_len) = match PacketHeader::parse(&self.buf) {
            Ok(v) => v,
            Err(BcError::Incomplete) => return Ok(None),
            Err(e) => return Err(e),
        };

        let body_len = header.body_len as usize;
        if body_len > crate::MAX_SNAPSHOT_BYTES {
            return Err(BcError::MessageTooLarge {
                size: body_len,
                max: crate::MAX_SNAPSHOT_BYTES,
            });
        }
        let total_len = header_len
            .checked_add(body_len)
            .ok_or(BcError::InvalidHeader("message length overflow"))?;
        if self.buf.len() < total_len {
            return Ok(None);
        }

        let body = self.buf[header_len..total_len].to_vec();
        self.buf.drain(..total_len);

        Ok(Some(RawMessage { header, body }))
    }

    fn scan_for_magic(&self) -> Option<usize> {
        // Skip index 0 because the caller already checked it.
        (1..self.buf.len().saturating_sub(3)).find(|&i| has_header_magic(&self.buf[i..]))
    }
}

impl Default for ReadBuffer {
    fn default() -> Self {
        Self::new()
    }
}
