//! Sans-I/O HomeKit Accessory Protocol (HAP) and camera RTP/SRTP core.
//!
//! Callers own sockets, threads, timers, and persistent storage. This crate
//! provides bounded codecs, pairing state machines, standalone IP camera
//! accessory models, RFC 3711 SRTP/SRTCP transforms, and RTP/RTCP packetizers.

#![forbid(unsafe_code)]

pub mod crypto;
pub mod http;
pub mod legacy_rtp;
pub mod model;
pub mod pair_setup;
pub mod pair_verify;
pub mod pairings;
pub mod record;
pub mod rtp;
pub mod setup;
pub mod srp;
pub mod srtp;
pub mod tlv8;
