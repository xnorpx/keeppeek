//! Planar floating-point PCM buffer for decoded AAC-LC frames.

/// Planar `f32` audio buffer holding 1024 samples per channel.
#[derive(Debug, Clone)]
pub struct AudioBuffer {
    planes: Vec<Vec<f32>>,
    sample_rate: u32,
    samples_per_channel: usize,
}

impl AudioBuffer {
    /// Allocates a planar buffer for `channels` channels of `samples_per_channel` samples.
    #[must_use]
    pub fn new(sample_rate: u32, channels: usize, samples_per_channel: usize) -> Self {
        let planes = (0..channels)
            .map(|_| vec![0.0_f32; samples_per_channel])
            .collect();
        Self {
            planes,
            sample_rate,
            samples_per_channel,
        }
    }

    /// Zeros all channel planes before decoding a frame.
    pub fn clear(&mut self) {
        for plane in &mut self.planes {
            plane.fill(0.0);
        }
    }

    /// Returns the sample rate in hertz.
    #[must_use]
    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Returns the number of channels (`1` or `2`).
    #[must_use]
    pub const fn channels(&self) -> usize {
        self.planes.len()
    }

    /// Returns the number of samples per channel (`1024` for AAC-LC).
    #[must_use]
    pub const fn samples_per_channel(&self) -> usize {
        self.samples_per_channel
    }

    /// Returns an immutable slice for channel `idx`.
    #[must_use]
    pub fn plane(&self, idx: usize) -> Option<&[f32]> {
        self.planes.get(idx).map(Vec::as_slice)
    }

    /// Returns a mutable slice for channel `idx`.
    pub fn plane_mut(&mut self, idx: usize) -> Option<&mut [f32]> {
        self.planes.get_mut(idx).map(Vec::as_mut_slice)
    }

    /// Appends interleaved `f32` samples clamped to `-1.0..=1.0` into `out`.
    pub fn copy_interleaved_f32(&self, out: &mut Vec<f32>) {
        let channels = self.planes.len();
        out.reserve(self.samples_per_channel * channels);
        for sample_idx in 0..self.samples_per_channel {
            for plane in &self.planes {
                out.push(plane[sample_idx].clamp(-1.0, 1.0));
            }
        }
    }
}
