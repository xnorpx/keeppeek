// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pure sans-IO STUN discovery (RFC 5389 / RFC 8489) and TURN UDP/TCP relay
//! client (RFC 5766 / RFC 8656). This crate performs no socket I/O and spawns
//! no threads or async runtimes.

#![forbid(unsafe_code)]

pub mod auth;
pub mod stun;
pub mod tcp;
pub mod turn;

pub use auth::{
    compute_ha1_md5, compute_ha1_sha256, constant_time_eq, derive_rest_password, hmac_sha1,
    hmac_sha256,
};
pub use stun::{
    ATTR_CHANNEL_NUMBER, ATTR_DATA, ATTR_DONT_FRAGMENT, ATTR_ERROR_CODE, ATTR_FINGERPRINT,
    ATTR_LIFETIME, ATTR_MESSAGE_INTEGRITY, ATTR_MESSAGE_INTEGRITY_SHA256, ATTR_NONCE,
    ATTR_PASSWORD_ALGORITHM, ATTR_PASSWORD_ALGORITHMS, ATTR_REALM, ATTR_REQUESTED_TRANSPORT,
    ATTR_USERNAME, ATTR_XOR_MAPPED_ADDRESS, ATTR_XOR_PEER_ADDRESS, ATTR_XOR_RELAYED_ADDRESS,
    MAGIC_COOKIE, METHOD_ALLOCATE_ERROR, METHOD_ALLOCATE_REQUEST, METHOD_ALLOCATE_SUCCESS,
    METHOD_BINDING_ERROR, METHOD_BINDING_REQUEST, METHOD_BINDING_SUCCESS,
    METHOD_CHANNEL_BIND_ERROR, METHOD_CHANNEL_BIND_REQUEST, METHOD_CHANNEL_BIND_SUCCESS,
    METHOD_CREATE_PERMISSION_ERROR, METHOD_CREATE_PERMISSION_REQUEST,
    METHOD_CREATE_PERMISSION_SUCCESS, METHOD_DATA_INDICATION, METHOD_REFRESH_ERROR,
    METHOD_REFRESH_REQUEST, METHOD_REFRESH_SUCCESS, METHOD_SEND_INDICATION, PASSWORD_ALG_MD5,
    PASSWORD_ALG_SHA256, STUN_HEADER_LEN, StunAttribute, StunDiscoveryClient, StunDiscoveryState,
    StunError, StunMessage, StunOutput, crc32_ieee, decode_xor_address, encode_xor_address,
    is_channel_data, is_stun_message,
};
pub use tcp::{
    CHANNEL_DATA_HEADER_LEN, MAX_TCP_BUFFER_BYTES, MAX_TCP_FRAME_BYTES, TcpFrame, TcpFramer,
    TcpFramerError, frame_tcp_channel_data, frame_tcp_stun,
};
pub use turn::{
    CHANNEL_BIND_MAX, CHANNEL_BIND_MIN, DEFAULT_ALLOCATION_LIFETIME_SECS, MAX_ALLOCATION_RETRIES,
    MAX_TURN_PEERS, TurnClient, TurnConfig, TurnError, TurnInputResult, TurnIntegrityAlg,
    TurnOutput, TurnState, TurnTransport,
};
