//! Bounded JPEG decoding, triangle downscaling, and RGB8 JPEG encoding.

use std::fmt;
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

/// Bounds applied before allocating decoded JPEG pixel buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JpegDecodeLimits {
    pub max_width: u32,
    pub max_height: u32,
    pub max_alloc_bytes: u64,
}

/// Errors produced by bounded JPEG decoding or encoding.
#[derive(Debug)]
pub enum JpegError {
    Limits(String),
    Decode(String),
    Encode(String),
}

impl fmt::Display for JpegError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Limits(message) => write!(formatter, "JPEG limit exceeded: {message}"),
            Self::Decode(message) => write!(formatter, "JPEG decode failed: {message}"),
            Self::Encode(message) => write!(formatter, "JPEG encode failed: {message}"),
        }
    }
}

impl std::error::Error for JpegError {}

/// Tightly packed 8-bit RGB image buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RgbFrame {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl RgbFrame {
    /// Constructs a validated RGB8 frame from raw interleaved pixels.
    pub fn from_raw(width: u32, height: u32, pixels: Vec<u8>) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let expected_bytes = expected_rgb_bytes(width, height)?;
        (pixels.len() == expected_bytes).then_some(Self {
            width,
            height,
            pixels,
        })
    }

    /// Creates a solid-color RGB8 frame for tests.
    #[cfg(test)]
    pub fn solid(width: u32, height: u32, rgb: [u8; 3]) -> Self {
        assert!(width > 0 && height > 0, "frame dimensions must be positive");
        let pixel_count = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .expect("test frame dimensions must fit in usize");
        let mut pixels = Vec::with_capacity(pixel_count * 3);
        for _ in 0..pixel_count {
            pixels.extend_from_slice(&rgb);
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Downscales the frame to fit inside `max_width` by `max_height` while preserving aspect ratio.
    pub fn thumbnail(&self, max_width: u32, max_height: u32) -> Self {
        let (target_w, target_h) =
            scaled_dimensions_for_box(self.width, self.height, max_width, max_height);
        if target_w == self.width && target_h == self.height {
            return self.clone();
        }
        resize_triangle(self, target_w, target_h)
    }
}

/// Decodes a JPEG into RGB8 after checking header dimensions and allocation limits.
pub fn decode_bounded_jpeg(
    raw_jpeg: &[u8],
    limits: JpegDecodeLimits,
) -> Result<RgbFrame, JpegError> {
    assert!(
        limits.max_width > 0 && limits.max_height > 0 && limits.max_alloc_bytes > 0,
        "JPEG decode limits must be positive"
    );
    let max_width = usize::try_from(limits.max_width).unwrap_or(usize::MAX);
    let max_height = usize::try_from(limits.max_height).unwrap_or(usize::MAX);
    let options = DecoderOptions::new_fast()
        .set_max_width(max_width)
        .set_max_height(max_height)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(raw_jpeg), options);
    decoder
        .decode_headers()
        .map_err(|error| classify_header_error(error, limits))?;
    let info = decoder
        .info()
        .ok_or_else(|| JpegError::Decode("JPEG header metadata is missing".to_owned()))?;
    let width = u32::from(info.width);
    let height = u32::from(info.height);
    validate_dimensions_and_allocation(width, height, limits)?;

    let decoded = decoder
        .decode()
        .map_err(|error| JpegError::Decode(error.to_string()))?;
    let pixels = normalize_decoded_rgb(decoded, width, height)?;
    RgbFrame::from_raw(width, height, pixels)
        .ok_or_else(|| JpegError::Decode("decoded JPEG buffer size mismatch".to_owned()))
}

/// Encodes an RGB8 frame to baseline JPEG at `quality` (1..=100).
pub fn encode_jpeg(frame: &RgbFrame, quality: u8) -> Result<Vec<u8>, JpegError> {
    let width = u16::try_from(frame.width)
        .map_err(|_| JpegError::Encode(format!("width {} exceeds JPEG maximum", frame.width)))?;
    let height = u16::try_from(frame.height)
        .map_err(|_| JpegError::Encode(format!("height {} exceeds JPEG maximum", frame.height)))?;
    let mut output = Vec::new();
    jpeg_encoder::Encoder::new(&mut output, quality)
        .encode(&frame.pixels, width, height, jpeg_encoder::ColorType::Rgb)
        .map_err(|error| JpegError::Encode(error.to_string()))?;
    Ok(output)
}

/// Computes aspect-preserving dimensions bounded by `max_width` and `max_height`.
pub fn scaled_dimensions_for_box(
    width: u32,
    height: u32,
    max_width: u32,
    max_height: u32,
) -> (u32, u32) {
    assert!(
        width > 0 && height > 0 && max_width > 0 && max_height > 0,
        "dimensions must be positive"
    );
    if width <= max_width && height <= max_height {
        return (width, height);
    }
    let width_limited =
        u64::from(width) * u64::from(max_height) >= u64::from(height) * u64::from(max_width);
    if width_limited {
        let scaled_h = (u64::from(height) * u64::from(max_width)) / u64::from(width);
        (
            max_width,
            u32::try_from(scaled_h).unwrap_or(1).clamp(1, max_height),
        )
    } else {
        let scaled_w = (u64::from(width) * u64::from(max_height)) / u64::from(height);
        (
            u32::try_from(scaled_w).unwrap_or(1).clamp(1, max_width),
            max_height,
        )
    }
}

/// Resizes an RGB8 frame using a separable triangle filter.
pub fn resize_triangle(frame: &RgbFrame, target_width: u32, target_height: u32) -> RgbFrame {
    assert!(
        target_width > 0 && target_height > 0,
        "target dimensions must be positive"
    );
    if target_width == frame.width && target_height == frame.height {
        return frame.clone();
    }
    let src_w = frame.width as usize;
    let src_h = frame.height as usize;
    let dst_w = target_width as usize;
    let dst_h = target_height as usize;
    let src_bytes = expected_rgb_bytes(frame.width, frame.height)
        .expect("source frame dimensions must fit in usize");
    assert_eq!(
        frame.pixels.len(),
        src_bytes,
        "source pixel buffer length must match dimensions"
    );
    let _ = expected_rgb_bytes(target_width, frame.height)
        .expect("intermediate frame dimensions must fit in usize");
    let _ = expected_rgb_bytes(target_width, target_height)
        .expect("resized frame dimensions must fit in usize");

    let horiz = resample_horizontal(&frame.pixels, src_w, src_h, dst_w);
    let pixels = resample_vertical(&horiz, dst_w, src_h, dst_h);
    RgbFrame {
        width: target_width,
        height: target_height,
        pixels,
    }
}

fn resample_horizontal(src: &[u8], src_w: usize, src_h: usize, dst_w: usize) -> Vec<u8> {
    let weights = triangle_weights(src_w, dst_w);
    let mut out = vec![0u8; dst_w * src_h * 3];
    for y in 0..src_h {
        let src_row = &src[y * src_w * 3..(y + 1) * src_w * 3];
        let dst_row = &mut out[y * dst_w * 3..(y + 1) * dst_w * 3];
        for (x, taps) in weights.iter().enumerate() {
            let mut acc = [0.0f32; 3];
            for &(idx, weight) in taps {
                let base = idx * 3;
                acc[0] = f32::from(src_row[base]).mul_add(weight, acc[0]);
                acc[1] = f32::from(src_row[base + 1]).mul_add(weight, acc[1]);
                acc[2] = f32::from(src_row[base + 2]).mul_add(weight, acc[2]);
            }
            let out_base = x * 3;
            dst_row[out_base] = clamp_u8(acc[0]);
            dst_row[out_base + 1] = clamp_u8(acc[1]);
            dst_row[out_base + 2] = clamp_u8(acc[2]);
        }
    }
    out
}

fn resample_vertical(src: &[u8], width: usize, src_h: usize, dst_h: usize) -> Vec<u8> {
    let weights = triangle_weights(src_h, dst_h);
    let row_stride = width * 3;
    let mut out = vec![0u8; dst_h * row_stride];
    for (y, taps) in weights.iter().enumerate() {
        let dst_row = &mut out[y * row_stride..(y + 1) * row_stride];
        for x in 0..width {
            let col = x * 3;
            let mut acc = [0.0f32; 3];
            for &(sy, weight) in taps {
                let base = sy * row_stride + col;
                acc[0] = f32::from(src[base]).mul_add(weight, acc[0]);
                acc[1] = f32::from(src[base + 1]).mul_add(weight, acc[1]);
                acc[2] = f32::from(src[base + 2]).mul_add(weight, acc[2]);
            }
            dst_row[col] = clamp_u8(acc[0]);
            dst_row[col + 1] = clamp_u8(acc[1]);
            dst_row[col + 2] = clamp_u8(acc[2]);
        }
    }
    out
}

fn triangle_weights(src_len: usize, dst_len: usize) -> Vec<Vec<(usize, f32)>> {
    let ratio = src_len as f32 / dst_len as f32;
    let support = ratio.max(1.0);
    let mut table = Vec::with_capacity(dst_len);
    for dst_idx in 0..dst_len {
        let center = (dst_idx as f32 + 0.5) * ratio;
        let left = (center - support).floor().max(0.0) as usize;
        let right = (center + support).ceil().min(src_len as f32) as usize;
        let mut taps = Vec::with_capacity(right.saturating_sub(left));
        let mut sum = 0.0f32;
        for src_idx in left..right {
            let distance = ((src_idx as f32 + 0.5) - center).abs() / support;
            let weight = (1.0 - distance).max(0.0);
            if weight > 0.0 {
                taps.push((src_idx, weight));
                sum += weight;
            }
        }
        if sum > 0.0 {
            for (_, weight) in &mut taps {
                *weight /= sum;
            }
        } else {
            let clamped = (center as usize).min(src_len - 1);
            taps.push((clamped, 1.0));
        }
        table.push(taps);
    }
    table
}

const fn clamp_u8(value: f32) -> u8 {
    value.round().clamp(0.0, 255.0) as u8
}

fn classify_header_error(
    error: zune_jpeg::errors::DecodeErrors,
    limits: JpegDecodeLimits,
) -> JpegError {
    let message = error.to_string();
    let is_limit = matches!(error, zune_jpeg::errors::DecodeErrors::LargeDimensions(_))
        || message.contains("width limit")
        || message.contains("height limit")
        || message.contains("Too large");
    if is_limit {
        return JpegError::Limits(format!(
            "{message} (max {}x{})",
            limits.max_width, limits.max_height
        ));
    }
    JpegError::Decode(message)
}

fn validate_dimensions_and_allocation(
    width: u32,
    height: u32,
    limits: JpegDecodeLimits,
) -> Result<(), JpegError> {
    if width == 0 || height == 0 {
        return Err(JpegError::Decode("JPEG has zero dimensions".to_owned()));
    }
    if width > limits.max_width || height > limits.max_height {
        return Err(JpegError::Limits(format!(
            "JPEG dimensions {width}x{height} exceed {}x{}",
            limits.max_width, limits.max_height
        )));
    }
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(3))
        .ok_or_else(|| JpegError::Limits("JPEG allocation size overflow".to_owned()))?;
    if decoded_bytes > limits.max_alloc_bytes {
        return Err(JpegError::Limits(format!(
            "JPEG decoded size {decoded_bytes} bytes exceeds {} bytes",
            limits.max_alloc_bytes
        )));
    }
    Ok(())
}

fn normalize_decoded_rgb(decoded: Vec<u8>, width: u32, height: u32) -> Result<Vec<u8>, JpegError> {
    let rgb_len = expected_rgb_bytes(width, height)
        .ok_or_else(|| JpegError::Limits("JPEG buffer length overflow".to_owned()))?;
    if decoded.len() == rgb_len {
        return Ok(decoded);
    }
    let luma_len = rgb_len / 3;
    if decoded.len() == luma_len {
        let mut rgb = Vec::with_capacity(rgb_len);
        for gray in decoded {
            rgb.extend_from_slice(&[gray, gray, gray]);
        }
        return Ok(rgb);
    }
    Err(JpegError::Decode(format!(
        "unexpected decoded byte count {} for {width}x{height}",
        decoded.len()
    )))
}

fn expected_rgb_bytes(width: u32, height: u32) -> Option<usize> {
    usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(3)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_encode_decode_and_resize() {
        let frame = RgbFrame::solid(64, 32, [40, 120, 200]);
        let encoded = encode_jpeg(&frame, 85).unwrap();
        let decoded = decode_bounded_jpeg(
            &encoded,
            JpegDecodeLimits {
                max_width: 128,
                max_height: 128,
                max_alloc_bytes: 1_024 * 1_024,
            },
        )
        .unwrap();
        assert_eq!(decoded.dimensions(), (64, 32));
        let resized = decoded.thumbnail(32, 32);
        assert_eq!(resized.dimensions(), (32, 16));
    }
}
