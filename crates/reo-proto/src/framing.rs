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
    head: usize,
}

impl ReadBuffer {
    pub const fn new() -> Self {
        Self {
            buf: Vec::new(),
            head: 0,
        }
    }

    pub const fn len(&self) -> usize {
        self.buf.len() - self.head
    }

    pub const fn is_empty(&self) -> bool {
        self.head == self.buf.len()
    }

    pub fn extend(&mut self, data: &[u8]) {
        if self.head > 0 && (self.head == self.buf.len() || self.head >= self.buf.len() / 2) {
            self.compact();
        }
        self.buf.extend_from_slice(data);
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.head..]
    }

    fn consume(&mut self, count: usize) {
        self.head += count;
        if self.head == self.buf.len() {
            self.buf.clear();
            self.head = 0;
        }
    }

    fn compact(&mut self) {
        if self.head == self.buf.len() {
            self.buf.clear();
        } else if self.head > 0 {
            self.buf.copy_within(self.head.., 0);
            self.buf.truncate(self.buf.len() - self.head);
        }
        self.head = 0;
    }

    /// Extracts the next complete message, or returns `Ok(None)` when input is incomplete.
    pub fn try_parse_message(&mut self) -> Result<Option<RawMessage>, BcError> {
        self.try_parse_message_with(Vec::with_capacity)
    }

    /// Extracts the next complete message using `alloc` to obtain a non-empty body buffer.
    ///
    /// Returns an empty `Vec` without calling `alloc` when the message body is empty.
    pub fn try_parse_message_with(
        &mut self,
        alloc: impl FnOnce(usize) -> Vec<u8>,
    ) -> Result<Option<RawMessage>, BcError> {
        if self.len() < HEADER_LEN_SHORT {
            return Ok(None);
        }

        if !has_header_magic(self.unread()) {
            if let Some(offset) = self.scan_for_magic() {
                self.consume(offset);
                if self.len() < HEADER_LEN_SHORT {
                    return Ok(None);
                }
            } else {
                // Keep the last 3 bytes in case a 4-byte magic straddles the next read.
                let keep = self.len().min(3);
                let skip = self.len() - keep;
                self.consume(skip);
                return Ok(None);
            }
        }

        let (header, header_len) = match PacketHeader::parse(self.unread()) {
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
        if self.len() < total_len {
            return Ok(None);
        }

        let body_start = self.head + header_len;
        let body = if body_len == 0 {
            Vec::new()
        } else {
            let mut body = alloc(body_len);
            body.clear();
            body.extend_from_slice(&self.buf[body_start..body_start + body_len]);
            body
        };
        self.consume(total_len);

        Ok(Some(RawMessage { header, body }))
    }

    fn scan_for_magic(&self) -> Option<usize> {
        let unread = self.unread();
        // Skip index 0 because the caller already checked it.
        (1..unread.len().saturating_sub(3)).find(|&i| has_header_magic(&unread[i..]))
    }
}

impl Default for ReadBuffer {
    fn default() -> Self {
        Self::new()
    }
}
