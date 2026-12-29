// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cryptographic helpers for TURN REST credentials and STUN/TURN integrity.

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use hmac::{Hmac, KeyInit, Mac};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use sha2::Sha256;

type HmacSha1 = Hmac<Sha1>;
type HmacSha256 = Hmac<Sha256>;

/// Derives an ephemeral TURN REST password: `Base64(HMAC-SHA1(secret, username))`.
#[must_use]
pub fn derive_rest_password(secret: &[u8], username: &str) -> String {
    let mac = hmac_sha1(secret, username.as_bytes());
    BASE64_STANDARD.encode(mac)
}

/// Computes RFC 5389 long-term key `MD5(username ":" realm ":" password)`.
#[must_use]
pub fn compute_ha1_md5(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(username.as_bytes());
    hasher.update(b":");
    hasher.update(realm.as_bytes());
    hasher.update(b":");
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

/// Computes RFC 8489 long-term key `SHA-256(username ":" realm ":" password)`.
#[must_use]
pub fn compute_ha1_sha256(username: &str, realm: &str, password: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(username.as_bytes());
    hasher.update(b":");
    hasher.update(realm.as_bytes());
    hasher.update(b":");
    hasher.update(password.as_bytes());
    hasher.finalize().into()
}

/// Computes HMAC-SHA1 over `message` using `key`.
#[must_use]
pub fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    // HMAC accepts any key length; creation cannot fail.
    let mut mac = HmacSha1::new_from_slice(key).expect("HMAC-SHA1 accepts any key length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// Computes HMAC-SHA256 over `message` using `key`.
#[must_use]
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    // HMAC accepts any key length; creation cannot fail.
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts any key length");
    mac.update(message);
    mac.finalize().into_bytes().into()
}

/// Compares two byte slices in constant time when lengths match.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&lhs, &rhs) in a.iter().zip(b.iter()) {
        diff |= lhs ^ rhs;
    }
    diff == 0
}
