use std::convert::TryInto;
use std::io::Result as IoResult;
use std::io::Write;

pub struct Encoder<W>
where
    W: Write,
{
    output: W,
    chunks_size: usize,
    buffer: Vec<u8>,
    flush_after_write: bool,
}

const MAX_CHUNK_SIZE: usize = u32::MAX as usize;
const MAX_HEADER_SIZE: usize = 10;

fn write_chunk_header(mut len: usize, header_slot: &mut [u8; MAX_HEADER_SIZE]) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    assert!(len > 0, "chunk header requires non-empty payload");
    assert!(
        len <= MAX_CHUNK_SIZE,
        "chunk length {} exceeds maximum {}",
        len,
        MAX_CHUNK_SIZE
    );
    header_slot[MAX_HEADER_SIZE - 2] = b'\r';
    header_slot[MAX_HEADER_SIZE - 1] = b'\n';
    let mut offset = MAX_HEADER_SIZE - 2;
    while len > 0 {
        offset -= 1;
        header_slot[offset] = HEX[len & 0xf];
        len >>= 4;
    }
    offset
}

impl<W> Encoder<W>
where
    W: Write,
{
    pub fn new(output: W) -> Self {
        Self::with_flush_after_write(output)
    }

    pub const fn get_ref(&self) -> &W {
        &self.output
    }

    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.output
    }

    pub fn with_chunks_size(output: W, chunks: usize) -> Self {
        let chunks_size = chunks.clamp(1, MAX_CHUNK_SIZE);
        let mut encoder = Self {
            output,
            chunks_size,
            buffer: vec![0; MAX_HEADER_SIZE],
            flush_after_write: false,
        };
        encoder.reset_buffer();
        encoder
    }

    pub fn with_flush_after_write(output: W) -> Self {
        let mut encoder = Self {
            output,
            chunks_size: 8192,
            buffer: vec![0; MAX_HEADER_SIZE],
            flush_after_write: true,
        };
        encoder.reset_buffer();
        encoder
    }

    fn reset_buffer(&mut self) {
        self.buffer.truncate(MAX_HEADER_SIZE);
    }

    const fn is_buffer_empty(&self) -> bool {
        self.buffer.len() == MAX_HEADER_SIZE
    }

    const fn buffer_len(&self) -> usize {
        self.buffer.len() - MAX_HEADER_SIZE
    }

    fn send(&mut self) -> IoResult<()> {
        if self.is_buffer_empty() {
            return Ok(());
        }

        let len = self.buffer_len();
        let header_slot: &mut [u8; MAX_HEADER_SIZE] = (&mut self.buffer[..MAX_HEADER_SIZE])
            .try_into()
            .expect("encoder buffer reserves MAX_HEADER_SIZE prefix bytes");
        let offset = write_chunk_header(len, header_slot);
        self.buffer.extend_from_slice(b"\r\n");
        let result = self.output.write_all(&self.buffer[offset..]);
        self.reset_buffer();
        result
    }
}

impl<W> Write for Encoder<W>
where
    W: Write,
{
    fn write(&mut self, data: &[u8]) -> IoResult<usize> {
        let mut remaining = data;
        while !remaining.is_empty() {
            let remaining_buffer_space = self.chunks_size - self.buffer_len();
            let bytes_to_buffer = remaining_buffer_space.min(remaining.len());
            self.buffer.extend_from_slice(&remaining[..bytes_to_buffer]);
            remaining = &remaining[bytes_to_buffer..];
            if self.flush_after_write || !remaining.is_empty() {
                self.send()?;
                if self.flush_after_write && remaining.is_empty() {
                    self.output.flush()?;
                }
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> IoResult<()> {
        self.send()?;
        self.output.flush()
    }
}

impl<W> Drop for Encoder<W>
where
    W: Write,
{
    fn drop(&mut self) {
        self.send().ok();
        self.output.write_all(b"0\r\n\r\n").ok();
        self.output.flush().ok();
    }
}

#[cfg(test)]
mod tests {
    use super::Encoder;
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct TrackingWriter(Arc<Mutex<(Vec<u8>, usize)>>);

    impl Write for TrackingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().0.extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.0.lock().unwrap().1 += 1;
            Ok(())
        }
    }

    #[test]
    fn encodes_multi_chunk_and_flushes_once_on_drop() {
        let sink = TrackingWriter::default();
        {
            let mut encoder = Encoder::with_chunks_size(sink.clone(), 4);
            encoder.write_all(b"abcdef").unwrap();
        }
        let (written, flushes) = sink.0.lock().unwrap().clone();
        assert_eq!(written, b"4\r\nabcd\r\n2\r\nef\r\n0\r\n\r\n");
        assert_eq!(flushes, 1);
    }

    #[test]
    fn encodes_chunks_larger_than_64kib_header_width() {
        let mut sink = Vec::new();
        {
            let mut encoder = Encoder::with_chunks_size(&mut sink, 65536);
            encoder.write_all(&vec![b'x'; 65536]).unwrap();
        }
        assert!(sink.starts_with(b"10000\r\n"));
        assert!(sink.ends_with(b"\r\n0\r\n\r\n"));
    }
}
