use std::error::Error;
use std::fmt;
use std::io::Error as IoError;
use std::io::ErrorKind;
use std::io::Read;
use std::io::Result as IoResult;

pub struct Decoder<R> {
    source: R,
    remaining_chunks_size: Option<usize>,
}

impl<R> Decoder<R>
where
    R: Read,
{
    pub const fn new(source: R) -> Self {
        Self {
            source,
            remaining_chunks_size: None,
        }
    }

    pub const fn remaining_chunks_size(&self) -> Option<usize> {
        self.remaining_chunks_size
    }

    pub fn into_inner(self) -> R {
        self.source
    }

    pub const fn get_ref(&self) -> &R {
        &self.source
    }

    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.source
    }

    fn read_byte(&mut self) -> IoResult<u8> {
        let mut byte = [0_u8; 1];
        match self.source.read_exact(&mut byte) {
            Ok(()) => Ok(byte[0]),
            Err(error) if error.kind() == ErrorKind::UnexpectedEof => {
                Err(IoError::new(ErrorKind::InvalidInput, DecoderError))
            }
            Err(error) => Err(error),
        }
    }

    fn read_chunk_size(&mut self) -> IoResult<usize> {
        const MAX_CHUNK_LINE_BYTES: usize = 4096;

        let mut value: usize = 0;
        let mut saw_digit = false;
        let mut saw_trailing_ws = false;
        let mut has_ext = false;
        let mut found_cr = false;
        let mut bytes_read: usize = 0;

        while bytes_read < MAX_CHUNK_LINE_BYTES {
            let byte = self.read_byte()?;
            bytes_read += 1;

            if byte == b'\r' {
                found_cr = true;
                break;
            }
            if byte == b';' {
                has_ext = true;
                break;
            }
            if matches!(byte, b' ' | b'\t') {
                if saw_digit {
                    saw_trailing_ws = true;
                }
                continue;
            }
            if saw_trailing_ws {
                return Err(IoError::new(ErrorKind::InvalidInput, DecoderError));
            }
            let digit = hex_digit(byte)
                .ok_or_else(|| IoError::new(ErrorKind::InvalidInput, DecoderError))?;
            value = value
                .checked_mul(16)
                .and_then(|v| v.checked_add(digit))
                .ok_or_else(|| IoError::new(ErrorKind::InvalidInput, DecoderError))?;
            saw_digit = true;
        }

        if !saw_digit {
            return Err(IoError::new(ErrorKind::InvalidInput, DecoderError));
        }

        if has_ext {
            while bytes_read < MAX_CHUNK_LINE_BYTES {
                let byte = self.read_byte()?;
                bytes_read += 1;
                if byte == b'\r' {
                    found_cr = true;
                    break;
                }
                if (byte < 0x20 && byte != b'\t') || byte == 0x7F {
                    return Err(IoError::new(ErrorKind::InvalidInput, DecoderError));
                }
            }
        }
        if !found_cr {
            return Err(IoError::new(ErrorKind::InvalidInput, DecoderError));
        }

        self.read_line_feed()?;
        Ok(value)
    }

    fn read_carriage_return(&mut self) -> IoResult<()> {
        match self.read_byte() {
            Ok(b'\r') => Ok(()),
            _ => Err(IoError::new(ErrorKind::InvalidInput, DecoderError)),
        }
    }

    fn read_line_feed(&mut self) -> IoResult<()> {
        match self.read_byte() {
            Ok(b'\n') => Ok(()),
            _ => Err(IoError::new(ErrorKind::InvalidInput, DecoderError)),
        }
    }
}

impl<R> Read for Decoder<R>
where
    R: Read,
{
    fn read(&mut self, buffer: &mut [u8]) -> IoResult<usize> {
        let remaining_chunks_size = match self.remaining_chunks_size {
            Some(size) => size,
            None => {
                let chunk_size = self.read_chunk_size()?;
                if chunk_size == 0 {
                    self.read_carriage_return()?;
                    self.read_line_feed()?;
                    return Ok(0);
                }
                chunk_size
            }
        };

        if buffer.len() < remaining_chunks_size {
            let read = self.source.read(buffer)?;
            self.remaining_chunks_size = Some(remaining_chunks_size - read);
            return Ok(read);
        }

        let buffer = &mut buffer[..remaining_chunks_size];
        let read = self.source.read(buffer)?;
        self.remaining_chunks_size = if read == remaining_chunks_size {
            self.read_carriage_return()?;
            self.read_line_feed()?;
            None
        } else {
            Some(remaining_chunks_size - read)
        };
        Ok(read)
    }
}

#[derive(Debug, Copy, Clone)]
struct DecoderError;

impl fmt::Display for DecoderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        write!(formatter, "Error while decoding chunks")
    }
}

impl Error for DecoderError {}

const fn hex_digit(byte: u8) -> Option<usize> {
    match byte {
        b'0'..=b'9' => Some((byte - b'0') as usize),
        b'a'..=b'f' => Some((byte - b'a' + 10) as usize),
        b'A'..=b'F' => Some((byte - b'A' + 10) as usize),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::Decoder;
    use std::io::{Cursor, ErrorKind, Read};

    #[test]
    fn decodes_chunks_with_extensions_and_whitespace() {
        let mut decoder = Decoder::new(Cursor::new(b" 5 ;ext=val\r\nhello\r\n0\r\n\r\n"));
        let mut out = String::new();
        decoder.read_to_string(&mut out).unwrap();
        assert_eq!(out, "hello");
    }

    #[test]
    fn rejects_invalid_chunk_sizes_and_overlong_extensions() {
        for bad in [
            &b"\r\n"[..],
            &b"1 2\r\n"[..],
            &b"zzzz\r\n"[..],
            &b"ffffffffffffffffffffffff\r\n"[..],
        ] {
            let mut decoder = Decoder::new(Cursor::new(bad));
            let mut out = Vec::new();
            assert_eq!(
                decoder.read_to_end(&mut out).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
        }

        let mut overlong = b"1;".to_vec();
        overlong.extend(std::iter::repeat_n(b'a', 5000));
        overlong.extend_from_slice(b"\r\nx\r\n0\r\n\r\n");
        let mut decoder = Decoder::new(Cursor::new(overlong));
        let mut out = Vec::new();
        assert_eq!(
            decoder.read_to_end(&mut out).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
    }
}
