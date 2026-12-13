//! Bitstream reader and VLC decoder primitives.

pub mod bit;

pub use bit::{BitReaderLtr, FiniteBitStream, ReadBitsLtr, vlc};
