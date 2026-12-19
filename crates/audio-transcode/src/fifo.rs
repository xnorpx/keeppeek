//! Contiguous `f32` sample FIFO avoiding per-sample `VecDeque` popping.

const COMPACT_THRESHOLD_SAMPLES: usize = 4_096;

/// Contiguous `f32` queue with O(1) prefix consumption and amortized compaction.
#[derive(Debug)]
pub struct SampleFifo {
    buf: Vec<f32>,
    read_pos: usize,
}

impl SampleFifo {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buf: Vec::with_capacity(capacity),
            read_pos: 0,
        }
    }

    #[inline]
    pub const fn len(&self) -> usize {
        self.buf.len() - self.read_pos
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.read_pos == self.buf.len()
    }

    #[inline]
    pub fn as_slice(&self) -> &[f32] {
        &self.buf[self.read_pos..]
    }

    #[inline]
    pub fn clear(&mut self) {
        self.buf.clear();
        self.read_pos = 0;
    }

    #[inline]
    pub fn fill_zeros(&mut self, count: usize) {
        self.clear();
        self.buf.resize(count, 0.0);
    }

    #[inline]
    pub fn push_slice(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        self.prepare_write(samples.len());
        self.buf.extend_from_slice(samples);
    }

    #[inline]
    pub fn extend_zeroed(&mut self, count: usize) -> &mut [f32] {
        self.prepare_write(count);
        let start = self.buf.len();
        self.buf.resize(start + count, 0.0);
        &mut self.buf[start..]
    }

    #[inline]
    pub fn consume(&mut self, count: usize) {
        assert!(
            count <= self.len(),
            "SampleFifo consume {count} exceeds available {}",
            self.len()
        );
        self.read_pos += count;
        if self.read_pos == self.buf.len() {
            self.buf.clear();
            self.read_pos = 0;
        }
    }

    pub fn trim_to_max(&mut self, max_samples: usize, channel_align: usize) {
        assert!(channel_align > 0, "channel alignment must be positive");
        let current = self.len();
        if current <= max_samples {
            return;
        }
        let excess = current - max_samples;
        let aligned = excess - (excess % channel_align);
        if aligned > 0 {
            self.consume(aligned);
        }
    }

    #[inline]
    fn prepare_write(&mut self, incoming: usize) {
        if self.read_pos == self.buf.len() {
            self.buf.clear();
            self.read_pos = 0;
            return;
        }
        let needs_compact = self.read_pos > 0
            && (self.read_pos >= COMPACT_THRESHOLD_SAMPLES
                || self.buf.len().saturating_add(incoming) > self.buf.capacity());
        if needs_compact {
            let live = self.len();
            self.buf.copy_within(self.read_pos.., 0);
            self.buf.truncate(live);
            self.read_pos = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_consume_and_compaction_preserve_order() {
        let mut fifo = SampleFifo::with_capacity(16);
        let data: Vec<f32> = (0..10_000).map(|i| i as f32).collect();
        let mut produced = Vec::with_capacity(data.len());

        for chunk in data.chunks(137) {
            fifo.push_slice(chunk);
            while fifo.len() >= 97 {
                produced.extend_from_slice(&fifo.as_slice()[..97]);
                fifo.consume(97);
            }
        }
        produced.extend_from_slice(fifo.as_slice());
        fifo.consume(fifo.len());
        assert!(fifo.is_empty());
        assert_eq!(produced, data);
    }

    #[test]
    fn trim_to_max_preserves_channel_alignment() {
        let mut fifo = SampleFifo::with_capacity(32);
        let stereo: Vec<f32> = (0..20).map(|i| i as f32).collect();
        fifo.push_slice(&stereo);
        fifo.trim_to_max(11, 2);
        assert_eq!(fifo.len(), 12);
        assert_eq!(fifo.as_slice()[0], 8.0);
    }
}
