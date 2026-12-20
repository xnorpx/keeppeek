//! Planar floating-point PCM buffer for decoded AAC-LC frames.

use fearless_simd::{Level, dispatch, prelude::*};

use crate::simd::detect_level;

/// Planar `f32` audio buffer holding 1024 samples per channel.
#[derive(Debug, Clone)]
pub struct AudioBuffer {
    planes: Vec<Vec<f32>>,
    sample_rate: u32,
    samples_per_channel: usize,
    level: Level,
}

impl AudioBuffer {
    /// Allocates a planar buffer for `channels` channels of `samples_per_channel` samples.
    #[must_use]
    pub fn new(sample_rate: u32, channels: usize, samples_per_channel: usize) -> Self {
        Self::new_with_level(sample_rate, channels, samples_per_channel, detect_level())
    }

    pub(crate) fn new_with_level(
        sample_rate: u32,
        channels: usize,
        samples_per_channel: usize,
        level: Level,
    ) -> Self {
        let planes = (0..channels)
            .map(|_| vec![0.0_f32; samples_per_channel])
            .collect();
        Self {
            planes,
            sample_rate,
            samples_per_channel,
            level,
        }
    }

    /// Zeros all channel planes before decoding a frame.
    pub fn clear(&mut self) {
        for plane in &mut self.planes {
            plane.fill(0.0);
        }
    }

    /// Zeros channel planes starting at `from_channel`.
    pub(crate) fn clear_from(&mut self, from_channel: usize) {
        for plane in self.planes.iter_mut().skip(from_channel) {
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
    #[must_use]
    pub fn plane_mut(&mut self, idx: usize) -> Option<&mut [f32]> {
        self.planes.get_mut(idx).map(Vec::as_mut_slice)
    }

    /// Appends interleaved `f32` samples clamped to `-1.0..=1.0` into `out`.
    pub fn copy_interleaved_f32(&self, out: &mut Vec<f32>) {
        let channels = self.planes.len();
        let n = self.samples_per_channel;
        if channels == 0 || n == 0 {
            return;
        }
        let start = out.len();
        out.resize(start + n * channels, 0.0);
        let dst = &mut out[start..];

        match channels {
            1 => {
                let plane = &self.planes[0][..n];
                dispatch!(self.level, simd => clamp_mono_simd(simd, plane, dst));
            }
            2 => {
                let left = &self.planes[0][..n];
                let right = &self.planes[1][..n];
                dispatch!(self.level, simd => clamp_interleave_stereo_simd(simd, left, right, dst));
            }
            _ => {
                for sample_idx in 0..n {
                    let base = sample_idx * channels;
                    for (ch, plane) in self.planes.iter().enumerate() {
                        dst[base + ch] = plane[sample_idx].clamp(-1.0, 1.0);
                    }
                }
            }
        }
    }
}

#[inline(always)]
fn clamp_mono_simd<S: Simd>(simd: S, src: &[f32], dst: &mut [f32]) {
    let w = S::f32s::LEN;
    let lo = S::f32s::splat(simd, -1.0);
    let hi = S::f32s::splat(simd, 1.0);

    let mut src_chunks = src.chunks_exact(w);
    let mut dst_chunks = dst.chunks_exact_mut(w);
    for (sc, dc) in (&mut src_chunks).zip(&mut dst_chunks) {
        S::f32s::from_slice(simd, sc).clamp(lo, hi).store_slice(dc);
    }
    for (&s, d) in src_chunks
        .remainder()
        .iter()
        .zip(dst_chunks.into_remainder().iter_mut())
    {
        *d = s.clamp(-1.0, 1.0);
    }
}

#[inline(always)]
fn clamp_interleave_stereo_simd<S: Simd>(simd: S, left: &[f32], right: &[f32], dst: &mut [f32]) {
    let w = S::f32s::LEN;
    let lo = S::f32s::splat(simd, -1.0);
    let hi = S::f32s::splat(simd, 1.0);

    let mut l_chunks = left.chunks_exact(w);
    let mut r_chunks = right.chunks_exact(w);
    let mut d_chunks = dst.chunks_exact_mut(2 * w);
    for ((lc, rc), dc) in (&mut l_chunks).zip(&mut r_chunks).zip(&mut d_chunks) {
        let l = S::f32s::from_slice(simd, lc).clamp(lo, hi);
        let r = S::f32s::from_slice(simd, rc).clamp(lo, hi);
        let (o0, o1) = l.interleave(r);
        let (d0, d1) = dc.split_at_mut(w);
        o0.store_slice(d0);
        o1.store_slice(d1);
    }
    for ((&l, &r), d) in l_chunks
        .remainder()
        .iter()
        .zip(r_chunks.remainder().iter())
        .zip(d_chunks.into_remainder().as_chunks_mut::<2>().0)
    {
        d[0] = l.clamp(-1.0, 1.0);
        d[1] = r.clamp(-1.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::simd::test_levels;

    #[test]
    fn copy_interleaved_matches_scalar_across_simd_levels() {
        for channels in [1usize, 2usize] {
            for len in [0usize, 1, 7, 15, 16, 1024] {
                let mut expected = vec![42.0_f32];
                let mut planes = Vec::with_capacity(channels);
                for ch in 0..channels {
                    let p: Vec<f32> = (0..len)
                        .map(|i| (((i * 13 + ch * 7) as f32) * 0.17).sin() * 1.4)
                        .collect();
                    planes.push(p);
                }
                for i in 0..len {
                    for p in &planes {
                        expected.push(p[i].clamp(-1.0, 1.0));
                    }
                }

                for (lvl_name, level) in test_levels() {
                    let mut buf = AudioBuffer::new_with_level(48_000, channels, len, level);
                    for (ch, p) in planes.iter().enumerate() {
                        buf.plane_mut(ch).unwrap().copy_from_slice(p);
                    }
                    let mut actual = vec![42.0_f32];
                    buf.copy_interleaved_f32(&mut actual);
                    assert_eq!(
                        actual, expected,
                        "copy_interleaved mismatch ch={channels} len={len} level={lvl_name}"
                    );
                }
            }
        }
    }
}
