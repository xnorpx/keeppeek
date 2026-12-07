//! Sans-I/O KLAP v1 and v2 handshake and encrypted session transport.

use std::fmt;

use serde_json::Value;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

use crate::credentials::KlapCredentials;
use crate::crypto::{
    KlapCipherSession, klap_v1_auth_hash, klap_v1_handshake1_server_hash,
    klap_v1_handshake2_client_hash, klap_v2_auth_hash, klap_v2_handshake1_server_hash,
    klap_v2_handshake2_client_hash,
};
use crate::error::{Error, ErrorKind};
use crate::legacy::{check_top_error, parse_bounded_json, serialize_bounded_json};

const KLAP_HANDSHAKE1_RESPONSE_LEN: usize = 48;

/// KLAP protocol revision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KlapVersion {
    /// KLAP v1 (`MD5(MD5(user) || MD5(pass))` auth hash).
    V1,
    /// KLAP v2 (`SHA256(SHA1(user) || SHA1(pass))` auth hash).
    V2,
}

/// In-flight state after transmitting `POST /app/handshake1`.
pub struct KlapPendingHandshake1 {
    version: KlapVersion,
    local_seed: [u8; 16],
    auth_hash: Vec<u8>,
}

impl Drop for KlapPendingHandshake1 {
    fn drop(&mut self) {
        self.local_seed.zeroize();
        self.auth_hash.zeroize();
    }
}

impl fmt::Debug for KlapPendingHandshake1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KlapPendingHandshake1")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// In-flight state after verifying `handshake1` and transmitting `POST /app/handshake2`.
pub struct KlapPendingHandshake2 {
    version: KlapVersion,
    local_seed: [u8; 16],
    remote_seed: [u8; 16],
    auth_hash: Vec<u8>,
    session_cookie: Option<String>,
}

impl Drop for KlapPendingHandshake2 {
    fn drop(&mut self) {
        self.local_seed.zeroize();
        self.remote_seed.zeroize();
        self.auth_hash.zeroize();
        if let Some(cookie) = &mut self.session_cookie {
            cookie.zeroize();
        }
    }
}

impl fmt::Debug for KlapPendingHandshake2 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KlapPendingHandshake2")
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// Authenticated KLAP session managing sequence-coupled AES encryption and signing.
pub struct KlapSession {
    version: KlapVersion,
    cipher: KlapCipherSession,
    session_cookie: Option<Zeroizing<String>>,
}

impl KlapSession {
    /// Returns the negotiated [`KlapVersion`].
    #[must_use]
    pub const fn version(&self) -> KlapVersion {
        self.version
    }

    /// Returns the `TP_SESSIONID` cookie value captured during `handshake1`, if any.
    #[must_use]
    pub fn session_cookie(&self) -> Option<&str> {
        self.session_cookie.as_deref().map(String::as_str)
    }

    /// Returns the current sequence counter before the next increment.
    #[must_use]
    pub const fn current_seq(&self) -> i32 {
        self.cipher.current_seq()
    }

    /// Encrypts and signs a JSON command for `POST /app/request?seq=<seq>`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::LimitExceeded`] on oversized JSON or [`ErrorKind::SessionExpired`]
    /// if the 32-bit sequence counter is exhausted.
    pub fn prepare_request(&mut self, request: &Value) -> Result<(i32, Vec<u8>), Error> {
        let json_bytes = serialize_bounded_json(request)?;
        self.cipher.encrypt_next(&json_bytes)
    }

    /// Verifies signature, decrypts response bytes for `seq`, and enforces JSON bounds.
    ///
    /// # Errors
    /// Rejects non-KLAP payloads, bad signatures, bad padding, and vendor error codes.
    pub fn decode_response(&self, seq: i32, frame: &[u8]) -> Result<Value, Error> {
        let plaintext = self.cipher.decrypt_for_seq(seq, frame)?;
        let value = parse_bounded_json(&plaintext)?;
        check_top_error(&value)?;
        Ok(value)
    }
}

impl fmt::Debug for KlapSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KlapSession")
            .field("version", &self.version)
            .field("seq", &self.cipher.current_seq())
            .finish_non_exhaustive()
    }
}

/// Builds the 16-byte `POST /app/handshake1` body using caller-supplied `local_seed`.
#[must_use]
pub fn start_handshake1(
    version: KlapVersion,
    local_seed: [u8; 16],
    credentials: &KlapCredentials,
) -> (Vec<u8>, KlapPendingHandshake1) {
    let auth_hash = match version {
        KlapVersion::V1 => klap_v1_auth_hash(credentials.email(), credentials.password()).to_vec(),
        KlapVersion::V2 => klap_v2_auth_hash(credentials.email(), credentials.password()).to_vec(),
    };
    let pending = KlapPendingHandshake1 {
        version,
        local_seed,
        auth_hash,
    };
    (local_seed.to_vec(), pending)
}

/// Verifies the 48-byte `handshake1` reply and constructs the 32-byte `handshake2` body.
///
/// Rejects HTTP text pages or false-positive payloads whose length is not 48 bytes or whose
/// server hash fails constant-time verification.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] for non-48-byte payloads and
/// [`ErrorKind::InvalidAccountSecret`] when the server hash does not match.
pub fn finish_handshake1(
    pending: KlapPendingHandshake1,
    response_bytes: &[u8],
    session_cookie: Option<String>,
) -> Result<(Vec<u8>, KlapPendingHandshake2), Error> {
    if response_bytes.len() != KLAP_HANDSHAKE1_RESPONSE_LEN {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let (remote_slice, server_hash) = response_bytes.split_at(16);
    let mut remote_seed = [0u8; 16];
    remote_seed.copy_from_slice(remote_slice);

    let expected_server_hash = match pending.version {
        KlapVersion::V1 => klap_v1_handshake1_server_hash(&pending.local_seed, &pending.auth_hash),
        KlapVersion::V2 => {
            klap_v2_handshake1_server_hash(&pending.local_seed, &remote_seed, &pending.auth_hash)
        }
    };
    if !bool::from(server_hash.ct_eq(&expected_server_hash)) {
        return Err(Error::new(ErrorKind::InvalidAccountSecret));
    }

    let client_hash = match pending.version {
        KlapVersion::V1 => klap_v1_handshake2_client_hash(&remote_seed, &pending.auth_hash),
        KlapVersion::V2 => {
            klap_v2_handshake2_client_hash(&pending.local_seed, &remote_seed, &pending.auth_hash)
        }
    };
    let next = KlapPendingHandshake2 {
        version: pending.version,
        local_seed: pending.local_seed,
        remote_seed,
        auth_hash: pending.auth_hash.clone(),
        session_cookie,
    };
    Ok((client_hash.to_vec(), next))
}

/// Finalizes a KLAP session once `POST /app/handshake2` returns HTTP 200.
///
/// # Errors
/// Returns [`ErrorKind::InvalidAccountSecret`] on 401/403 or [`ErrorKind::MalformedResponse`]
/// for any other non-200 status.
pub fn finish_handshake2(
    pending: KlapPendingHandshake2,
    http_status: u16,
) -> Result<KlapSession, Error> {
    if http_status == 401 || http_status == 403 {
        return Err(Error::with_http_status(
            ErrorKind::InvalidAccountSecret,
            http_status,
        ));
    }
    if http_status != 200 {
        return Err(Error::with_http_status(
            ErrorKind::MalformedResponse,
            http_status,
        ));
    }
    let cipher = KlapCipherSession::derive(
        &pending.local_seed,
        &pending.remote_seed,
        &pending.auth_hash,
    );
    Ok(KlapSession {
        version: pending.version,
        cipher,
        session_cookie: pending.session_cookie.clone().map(Zeroizing::new),
    })
}

/// Reports whether a KLAP v1 handshake failure is an expected v1 rejection warranting v2 fallback.
///
/// Network, timeout, cancellation, and suspension errors must not silently trigger v2 fallback.
#[must_use]
pub const fn should_fallback_v1_to_v2(http_status: Option<u16>, error: &Error) -> bool {
    if matches!(http_status, Some(400 | 401 | 403 | 404)) {
        return true;
    }
    matches!(error.kind(), ErrorKind::InvalidAccountSecret)
}

/// Extracts `TP_SESSIONID=<value>` from `Set-Cookie` header strings.
#[must_use]
pub fn extract_tp_session_cookie<'a>(headers: impl IntoIterator<Item = &'a str>) -> Option<String> {
    for raw in headers {
        let first_pair = raw.split(';').next()?.trim();
        if let Some(value) = first_pair.strip_prefix("TP_SESSIONID=")
            && !value.is_empty()
        {
            return Some(value.to_owned());
        }
    }
    None
}
