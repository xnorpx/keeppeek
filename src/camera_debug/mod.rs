//! In-process camera protocol capture, bitstream analysis, and repro-fixture export.
//!
//! Captures decrypted camera protocol traffic into PCAPNG files and extracts raw video and audio
//! bitstreams alongside a muxed MP4 copy. Detects common RTP and H.26x anomalies, bounds local
//! capture storage, and exports sanitized `keeppeek.camera-repro.v1` fixtures.

pub mod bitstream;
pub mod pcapng;
pub mod protocols;
pub mod repro;
pub mod store;
pub mod traces;
