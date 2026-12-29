//! Deterministic cryptographic primitives for Tapo legacy HTTPS, KLAP, and port 8800.

use std::fmt;

use aes::{
    Aes128Dec, Aes128Enc,
    cipher::{BlockDecrypt as _, BlockEncrypt as _, KeyInit as _},
};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use sha2::Sha256;
use subtle::{ConstantTimeEq, ConstantTimeGreater};
use zeroize::{Zeroize, Zeroizing};

use crate::credentials::MediaSecret;
use crate::error::{Error, ErrorKind};

const AES_BLOCK_SIZE: usize = 16;

/// Password digest algorithm negotiated by Tapo legacy login or port 8800 Key-Exchange.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HashAlgorithm {
    /// Uppercase hexadecimal MD5 password digest.
    Md5,
    /// Uppercase hexadecimal SHA-256 password digest.
    Sha256,
}

/// AES-128-CBC session key and IV (`lsk` and `ivb`) for legacy `securePassthrough`.
#[derive(Clone)]
pub struct LegacySessionKeys {
    lsk: [u8; 16],
    ivb: [u8; 16],
}

impl Drop for LegacySessionKeys {
    fn drop(&mut self) {
        self.lsk.zeroize();
        self.ivb.zeroize();
    }
}

impl LegacySessionKeys {
    /// Constructs session keys from explicit 16-byte `lsk` and `ivb` slices.
    #[must_use]
    pub const fn from_bytes(lsk: [u8; 16], ivb: [u8; 16]) -> Self {
        Self { lsk, ivb }
    }
}

impl fmt::Debug for LegacySessionKeys {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("LegacySessionKeys([REDACTED])")
    }
}

/// Computes the legacy uppercase MD5 password hash (`MD5(password).upper()`).
#[must_use]
pub fn legacy_old_password_hash(password: &str) -> Zeroizing<String> {
    upper_hex(&Md5::digest(password.as_bytes()))
}

/// Computes the legacy uppercase SHA-256 password hash (`SHA256(password).upper()`).
#[must_use]
pub fn legacy_sha256_password_hash(password: &str) -> Zeroizing<String> {
    upper_hex(&Sha256::digest(password.as_bytes()))
}

/// Computes the password hash for the selected [`HashAlgorithm`].
#[must_use]
pub fn legacy_password_hash(password: &str, algorithm: HashAlgorithm) -> Zeroizing<String> {
    match algorithm {
        HashAlgorithm::Md5 => legacy_old_password_hash(password),
        HashAlgorithm::Sha256 => legacy_sha256_password_hash(password),
    }
}

/// Validates `device_confirm` and detects whether the camera used SHA-256 or MD5.
///
/// # Errors
/// Returns [`ErrorKind::InvalidCameraAccount`] when neither SHA-256 nor MD5 matches,
/// or [`ErrorKind::MalformedResponse`] when nonces are empty.
pub fn validate_device_confirm(
    cnonce: &str,
    device_nonce: &str,
    device_confirm: &str,
    password: &str,
) -> Result<HashAlgorithm, Error> {
    if cnonce.is_empty() || device_nonce.is_empty() {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let sha_expected = build_device_confirm(cnonce, device_nonce, password, HashAlgorithm::Sha256);
    if constant_time_str_eq(device_confirm, &sha_expected) {
        return Ok(HashAlgorithm::Sha256);
    }
    let md5_expected = build_device_confirm(cnonce, device_nonce, password, HashAlgorithm::Md5);
    if constant_time_str_eq(device_confirm, &md5_expected) {
        return Ok(HashAlgorithm::Md5);
    }
    Err(Error::new(ErrorKind::InvalidCameraAccount))
}

fn build_device_confirm(
    cnonce: &str,
    device_nonce: &str,
    password: &str,
    algorithm: HashAlgorithm,
) -> Zeroizing<String> {
    let pw_hash = legacy_password_hash(password, algorithm);
    let mut hasher = Sha256::new();
    hasher.update(cnonce.as_bytes());
    hasher.update(pw_hash.as_bytes());
    hasher.update(device_nonce.as_bytes());
    let prefix = upper_hex(&hasher.finalize());
    Zeroizing::new(format!("{}{device_nonce}{cnonce}", prefix.as_str()))
}

/// Computes the `digest_passwd` parameter sent in step 2 of `encrypt_type=3` login.
#[must_use]
pub fn compute_digest_passwd(
    cnonce: &str,
    device_nonce: &str,
    password: &str,
    algorithm: HashAlgorithm,
) -> Zeroizing<String> {
    let pw_hash = legacy_password_hash(password, algorithm);
    let mut hasher = Sha256::new();
    hasher.update(pw_hash.as_bytes());
    hasher.update(cnonce.as_bytes());
    hasher.update(device_nonce.as_bytes());
    let prefix = upper_hex(&hasher.finalize());
    Zeroizing::new(format!("{}{cnonce}{device_nonce}", prefix.as_str()))
}

/// Derives `lsk` and `ivb` AES-128-CBC keys for legacy `securePassthrough`.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if `cnonce` or `device_nonce` is empty.
pub fn derive_legacy_session_keys(
    cnonce: &str,
    device_nonce: &str,
    password: &str,
    algorithm: HashAlgorithm,
) -> Result<LegacySessionKeys, Error> {
    if cnonce.is_empty() || device_nonce.is_empty() {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let pw_hash = legacy_password_hash(password, algorithm);
    let mut key_hasher = Sha256::new();
    key_hasher.update(cnonce.as_bytes());
    key_hasher.update(pw_hash.as_bytes());
    key_hasher.update(device_nonce.as_bytes());
    let hashed_key = upper_hex(&key_hasher.finalize());

    let lsk = derive_token_16(b"lsk", cnonce, device_nonce, &hashed_key);
    let ivb = derive_token_16(b"ivb", cnonce, device_nonce, &hashed_key);
    Ok(LegacySessionKeys { lsk, ivb })
}

fn derive_token_16(label: &[u8], cnonce: &str, device_nonce: &str, hashed_key: &str) -> [u8; 16] {
    let mut hasher = Sha256::new();
    hasher.update(label);
    hasher.update(cnonce.as_bytes());
    hasher.update(device_nonce.as_bytes());
    hasher.update(hashed_key.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 16];
    out.copy_from_slice(&digest[..16]);
    out
}

/// Encrypts a legacy `securePassthrough` payload with AES-128-CBC and PKCS#7 padding.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if the cipher rejects the key or payload.
pub fn encrypt_secure_passthrough(
    keys: &LegacySessionKeys,
    plaintext: &[u8],
) -> Result<Vec<u8>, Error> {
    encrypt_aes_128_cbc_pkcs7(&keys.lsk, &keys.ivb, plaintext)
}

/// Decrypts a legacy `securePassthrough` payload with strict PKCS#7 unpadding.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] when ciphertext is empty, misaligned, or corrupt.
pub fn decrypt_secure_passthrough(
    keys: &LegacySessionKeys,
    ciphertext: &[u8],
) -> Result<Vec<u8>, Error> {
    decrypt_aes_128_cbc_pkcs7(&keys.lsk, &keys.ivb, ciphertext)
}

/// Computes the `Tapo_tag` header over the wire request JSON and monotonic `seq`.
#[must_use]
pub fn compute_tapo_tag(
    cnonce: &str,
    password: &str,
    algorithm: HashAlgorithm,
    wire_request_json: &str,
    seq: u64,
) -> Zeroizing<String> {
    let pw_hash = legacy_password_hash(password, algorithm);
    let mut inner = Sha256::new();
    inner.update(pw_hash.as_bytes());
    inner.update(cnonce.as_bytes());
    let inner_hex = upper_hex(&inner.finalize());

    let mut outer = Sha256::new();
    outer.update(inner_hex.as_bytes());
    outer.update(wire_request_json.as_bytes());
    outer.update(seq.to_string().as_bytes());
    upper_hex(&outer.finalize())
}

/// Computes the KLAP v1 authentication hash (`MD5(MD5(email) || MD5(password))`).
#[must_use]
pub fn klap_v1_auth_hash(email: &str, password: &str) -> Zeroizing<[u8; 16]> {
    let user_md5 = Md5::digest(email.as_bytes());
    let pass_md5 = Md5::digest(password.as_bytes());
    let mut hasher = Md5::new();
    hasher.update(user_md5);
    hasher.update(pass_md5);
    Zeroizing::new(hasher.finalize().into())
}

/// Computes the KLAP v2 authentication hash (`SHA256(SHA1(email) || SHA1(password))`).
#[must_use]
pub fn klap_v2_auth_hash(email: &str, password: &str) -> Zeroizing<[u8; 32]> {
    let user_sha1 = Sha1::digest(email.as_bytes());
    let pass_sha1 = Sha1::digest(password.as_bytes());
    let mut hasher = Sha256::new();
    hasher.update(user_sha1);
    hasher.update(pass_sha1);
    Zeroizing::new(hasher.finalize().into())
}

/// Computes the expected KLAP v1 `handshake1` server proof (`SHA256(local_seed || auth_hash)`).
#[must_use]
pub fn klap_v1_handshake1_server_hash(local_seed: &[u8; 16], auth_hash: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(local_seed);
    hasher.update(auth_hash);
    hasher.finalize().into()
}

/// Computes the KLAP v1 `handshake2` client proof (`SHA256(remote_seed || auth_hash)`).
#[must_use]
pub fn klap_v1_handshake2_client_hash(remote_seed: &[u8; 16], auth_hash: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(remote_seed);
    hasher.update(auth_hash);
    hasher.finalize().into()
}

/// Computes the expected KLAP v2 `handshake1` server proof (`SHA256(local_seed || remote_seed || auth_hash)`).
#[must_use]
pub fn klap_v2_handshake1_server_hash(
    local_seed: &[u8; 16],
    remote_seed: &[u8; 16],
    auth_hash: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(local_seed);
    hasher.update(remote_seed);
    hasher.update(auth_hash);
    hasher.finalize().into()
}

/// Computes the KLAP v2 `handshake2` client proof (`SHA256(remote_seed || local_seed || auth_hash)`).
#[must_use]
pub fn klap_v2_handshake2_client_hash(
    local_seed: &[u8; 16],
    remote_seed: &[u8; 16],
    auth_hash: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(remote_seed);
    hasher.update(local_seed);
    hasher.update(auth_hash);
    hasher.finalize().into()
}

/// Derived KLAP session cipher state tracking AES key, IV prefix, signature key, and sequence.
#[derive(Clone)]
pub struct KlapCipherSession {
    key: [u8; 16],
    iv_prefix: [u8; 12],
    sig_key: [u8; 28],
    seq: i32,
}

impl Drop for KlapCipherSession {
    fn drop(&mut self) {
        self.key.zeroize();
        self.iv_prefix.zeroize();
        self.sig_key.zeroize();
        self.seq.zeroize();
    }
}

impl KlapCipherSession {
    /// Derives KLAP session cipher parameters from seeds and `auth_hash`.
    #[must_use]
    pub fn derive(local_seed: &[u8; 16], remote_seed: &[u8; 16], auth_hash: &[u8]) -> Self {
        let key_digest = klap_kdf(b"lsk", local_seed, remote_seed, auth_hash);
        let iv_digest = klap_kdf(b"iv", local_seed, remote_seed, auth_hash);
        let sig_digest = klap_kdf(b"ldk", local_seed, remote_seed, auth_hash);

        let mut key = [0u8; 16];
        key.copy_from_slice(&key_digest[..16]);
        let mut iv_prefix = [0u8; 12];
        iv_prefix.copy_from_slice(&iv_digest[..12]);
        let seq = i32::from_be_bytes([iv_digest[28], iv_digest[29], iv_digest[30], iv_digest[31]]);
        let mut sig_key = [0u8; 28];
        sig_key.copy_from_slice(&sig_digest[..28]);
        Self {
            key,
            iv_prefix,
            sig_key,
            seq,
        }
    }

    /// Returns the current sequence number before the next increment.
    #[must_use]
    pub const fn current_seq(&self) -> i32 {
        self.seq
    }

    /// Increments the sequence number, encrypts `plaintext`, and prepends the 32-byte signature.
    ///
    /// # Errors
    /// Returns [`ErrorKind::SessionExpired`] when the 32-bit sequence counter would wrap,
    /// or [`ErrorKind::MalformedResponse`] on encryption failure.
    pub fn encrypt_next(&mut self, plaintext: &[u8]) -> Result<(i32, Vec<u8>), Error> {
        let next_seq = self
            .seq
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::SessionExpired))?;
        self.seq = next_seq;
        let iv = self.iv_for_seq(next_seq);
        let ciphertext = encrypt_aes_128_cbc_pkcs7(&self.key, &iv, plaintext)?;
        let sig = self.compute_signature(next_seq, &ciphertext);
        let mut frame = Vec::with_capacity(32 + ciphertext.len());
        frame.extend_from_slice(&sig);
        frame.extend_from_slice(&ciphertext);
        Ok((next_seq, frame))
    }

    /// Verifies the 32-byte signature for `seq` and decrypts a KLAP response frame.
    ///
    /// # Errors
    /// Returns [`ErrorKind::MalformedResponse`] if framing, signature, or padding is invalid.
    pub fn decrypt_for_seq(&self, seq: i32, frame: &[u8]) -> Result<Vec<u8>, Error> {
        if frame.len() < 48 || !(frame.len() - 32).is_multiple_of(AES_BLOCK_SIZE) {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        let (received_sig, ciphertext) = frame.split_at(32);
        let expected_sig = self.compute_signature(seq, ciphertext);
        if !bool::from(received_sig.ct_eq(&expected_sig)) {
            return Err(Error::new(ErrorKind::MalformedResponse));
        }
        let iv = self.iv_for_seq(seq);
        decrypt_aes_128_cbc_pkcs7(&self.key, &iv, ciphertext)
    }

    fn iv_for_seq(&self, seq: i32) -> [u8; 16] {
        let mut iv = [0u8; 16];
        iv[..12].copy_from_slice(&self.iv_prefix);
        iv[12..16].copy_from_slice(&seq.to_be_bytes());
        iv
    }

    fn compute_signature(&self, seq: i32, ciphertext: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(self.sig_key);
        hasher.update(seq.to_be_bytes());
        hasher.update(ciphertext);
        hasher.finalize().into()
    }
}

impl fmt::Debug for KlapCipherSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KlapCipherSession")
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

fn klap_kdf(
    label: &[u8],
    local_seed: &[u8; 16],
    remote_seed: &[u8; 16],
    auth_hash: &[u8],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(label);
    hasher.update(local_seed);
    hasher.update(remote_seed);
    hasher.update(auth_hash);
    hasher.finalize().into()
}

/// Parsed parameters from a TCP 8800 `Key-Exchange` response header.
#[derive(Clone, Eq, PartialEq)]
pub struct KeyExchangeParams {
    /// Server nonce string used for AES key/IV derivation.
    pub nonce: String,
    /// Username echoed by the camera (rejects `"none"`).
    pub username: String,
    /// Password hash algorithm indicated by `encrypt_type` (defaults to MD5 when omitted).
    pub algorithm: HashAlgorithm,
}

impl fmt::Debug for KeyExchangeParams {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeyExchangeParams")
            .field("algorithm", &self.algorithm)
            .finish_non_exhaustive()
    }
}

/// Parses an `encrypt_type` challenge or `Key-Exchange` parameter into a [`HashAlgorithm`].
///
/// Recognizes quoted or unquoted `encrypt_type="3"` / `encrypt_type=3` as SHA-256 and explicit
/// MD5 values (`"0"`, `"1"`, `"2"`) as MD5. Returns `None` when absent.
#[must_use]
pub fn parse_encrypt_type_param(header: &str) -> Option<HashAlgorithm> {
    for token in header.split([',', ';', ' ', '\t']) {
        let Some((key, raw_val)) = token.trim().split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("encrypt_type") {
            continue;
        }
        let val = raw_val.trim().trim_matches('"');
        if val == "3" {
            return Some(HashAlgorithm::Sha256);
        }
        if matches!(val, "0" | "1" | "2") {
            return Some(HashAlgorithm::Md5);
        }
    }
    None
}

/// Parses a port 8800 `Key-Exchange` header and rejects `"none"` (CVE-2022-37255).
///
/// Defaults `encrypt_type` to MD5 when absent. Use [`parse_key_exchange_with_fallback`] when the
/// `401 WWW-Authenticate` challenge already negotiated an algorithm.
///
/// # Errors
/// Returns [`ErrorKind::InvalidMediaSecret`] if `username="none"` is present, or
/// [`ErrorKind::MalformedResponse`] if `nonce` is missing or empty.
pub fn parse_key_exchange(header: &str) -> Result<KeyExchangeParams, Error> {
    parse_key_exchange_with_fallback(header, HashAlgorithm::Md5)
}

/// Parses a port 8800 `Key-Exchange` header, falling back to `fallback` when `encrypt_type` is
/// absent.
///
/// # Errors
/// Returns [`ErrorKind::InvalidMediaSecret`] if `username="none"` is present, or
/// [`ErrorKind::MalformedResponse`] if `nonce` is missing or empty.
pub fn parse_key_exchange_with_fallback(
    header: &str,
    fallback: HashAlgorithm,
) -> Result<KeyExchangeParams, Error> {
    let trimmed = header.trim();
    if !trimmed.is_empty() && !trimmed.contains('=') {
        return Ok(KeyExchangeParams {
            nonce: trimmed.trim_matches('"').to_owned(),
            username: "admin".to_owned(),
            algorithm: fallback,
        });
    }
    let mut nonce: Option<String> = None;
    let mut username: Option<String> = None;
    let mut algorithm = fallback;

    for token in header.split([',', ' ']) {
        let token = token.trim();
        let Some((key, raw_val)) = token.split_once('=') else {
            continue;
        };
        let val = raw_val.trim().trim_matches('"');
        match key.trim() {
            "nonce" if !val.is_empty() => nonce = Some(val.to_owned()),
            "username" if val.eq_ignore_ascii_case("none") => {
                return Err(Error::new(ErrorKind::InvalidMediaSecret));
            }
            "username" if !val.is_empty() => username = Some(val.to_owned()),
            _ => {}
        }
    }
    if let Some(explicit) = parse_encrypt_type_param(header) {
        algorithm = explicit;
    }

    let nonce = nonce.ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let username = username.unwrap_or_else(|| "admin".to_owned());
    Ok(KeyExchangeParams {
        nonce,
        username,
        algorithm,
    })
}

/// Computes or validates the uppercase hex digest for a [`MediaSecret`].
///
/// # Errors
/// Returns [`ErrorKind::InvalidMediaSecret`] if a pre-derived MD5/SHA-256 secret does not
/// match the required `algorithm`.
pub fn media_password_digest(
    secret: &MediaSecret,
    algorithm: HashAlgorithm,
) -> Result<Zeroizing<String>, Error> {
    match (secret, algorithm) {
        (MediaSecret::Raw(pw), HashAlgorithm::Md5) => Ok(legacy_old_password_hash(pw)),
        (MediaSecret::Raw(pw), HashAlgorithm::Sha256) => Ok(legacy_sha256_password_hash(pw)),
        (MediaSecret::Md5Hex(hex), HashAlgorithm::Md5)
        | (MediaSecret::Sha256Hex(hex), HashAlgorithm::Sha256) => Ok(hex.clone()),
        (MediaSecret::Md5Hex(_), HashAlgorithm::Sha256)
        | (MediaSecret::Sha256Hex(_), HashAlgorithm::Md5) => {
            Err(Error::new(ErrorKind::InvalidMediaSecret))
        }
    }
}

/// AES-128-CBC session key and IV derived from port 8800 `Key-Exchange`.
#[derive(Clone)]
pub struct MediaSessionKeys {
    key: [u8; 16],
    iv: [u8; 16],
}

impl Drop for MediaSessionKeys {
    fn drop(&mut self) {
        self.key.zeroize();
        self.iv.zeroize();
    }
}

impl MediaSessionKeys {
    /// Derives `key = MD5(nonce + ":" + digest_hex)` and `iv = MD5(username + ":" + nonce)`.
    ///
    /// # Errors
    /// Returns [`ErrorKind::InvalidMediaSecret`] for `"none"` usernames or empty inputs.
    pub fn derive(username: &str, nonce: &str, digest_hex: &str) -> Result<Self, Error> {
        if username.is_empty()
            || username.eq_ignore_ascii_case("none")
            || nonce.is_empty()
            || digest_hex.is_empty()
        {
            return Err(Error::new(ErrorKind::InvalidMediaSecret));
        }
        let mut key_hasher = Md5::new();
        key_hasher.update(nonce.as_bytes());
        key_hasher.update(b":");
        key_hasher.update(digest_hex.as_bytes());

        let mut iv_hasher = Md5::new();
        iv_hasher.update(username.as_bytes());
        iv_hasher.update(b":");
        iv_hasher.update(nonce.as_bytes());

        Ok(Self {
            key: key_hasher.finalize().into(),
            iv: iv_hasher.finalize().into(),
        })
    }
}

impl fmt::Debug for MediaSessionKeys {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("MediaSessionKeys([REDACTED])")
    }
}

/// Encrypts a port 8800 media or JSON part with AES-128-CBC and PKCS#7 padding.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if encryption fails.
pub fn encrypt_media_payload(keys: &MediaSessionKeys, plaintext: &[u8]) -> Result<Vec<u8>, Error> {
    encrypt_aes_128_cbc_pkcs7(&keys.key, &keys.iv, plaintext)
}

/// Decrypts a port 8800 media or JSON part with strict PKCS#7 padding validation.
///
/// # Errors
/// Returns [`ErrorKind::MalformedResponse`] if ciphertext is empty, misaligned, or corrupt.
pub fn decrypt_media_payload(keys: &MediaSessionKeys, ciphertext: &[u8]) -> Result<Vec<u8>, Error> {
    decrypt_aes_128_cbc_pkcs7(&keys.key, &keys.iv, ciphertext)
}

fn encrypt_aes_128_cbc_pkcs7(
    key: &[u8; 16],
    iv: &[u8; 16],
    plaintext: &[u8],
) -> Result<Vec<u8>, Error> {
    assert!(
        key.len() == AES_BLOCK_SIZE && iv.len() == AES_BLOCK_SIZE,
        "AES-128-CBC requires 16-byte key and IV"
    );
    let pad_len = AES_BLOCK_SIZE - (plaintext.len() % AES_BLOCK_SIZE);
    let pad_byte = u8::try_from(pad_len).expect("PKCS#7 padding length fits in 1..=16");
    let total_len = plaintext
        .len()
        .checked_add(pad_len)
        .ok_or_else(|| Error::new(ErrorKind::MalformedResponse))?;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(plaintext);
    out.resize(total_len, pad_byte);

    let cipher = Aes128Enc::new(key.into());
    let mut prev = *iv;
    let (blocks, remainder) = out.as_chunks_mut::<AES_BLOCK_SIZE>();
    assert!(remainder.is_empty(), "PKCS#7 buffer must align to 16 bytes");
    for block in blocks {
        for (byte, &mask) in block.iter_mut().zip(&prev) {
            *byte ^= mask;
        }
        cipher.encrypt_block(block.into());
        prev = *block;
    }
    assert!(
        !out.is_empty() && out.len().is_multiple_of(AES_BLOCK_SIZE),
        "PKCS#7 ciphertext must be a nonzero multiple of 16 bytes"
    );
    Ok(out)
}

fn decrypt_aes_128_cbc_pkcs7(
    key: &[u8; 16],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> Result<Vec<u8>, Error> {
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(AES_BLOCK_SIZE) {
        return Err(Error::new(ErrorKind::MalformedResponse));
    }
    let cipher = Aes128Dec::new(key.into());
    let mut buf = ciphertext.to_vec();
    let mut prev = *iv;
    let (blocks, remainder) = buf.as_chunks_mut::<AES_BLOCK_SIZE>();
    assert!(remainder.is_empty(), "validated 16-byte block alignment");
    for block in blocks {
        let next_prev = *block;
        cipher.decrypt_block(block.into());
        for (byte, &mask) in block.iter_mut().zip(&prev) {
            *byte ^= mask;
        }
        prev = next_prev;
    }
    let plain_len = validate_pkcs7_unpad_len(&buf).ok_or_else(|| {
        buf.zeroize();
        Error::new(ErrorKind::MalformedResponse)
    })?;
    buf.truncate(plain_len);
    Ok(buf)
}

fn validate_pkcs7_unpad_len(buf: &[u8]) -> Option<usize> {
    assert!(
        !buf.is_empty() && buf.len().is_multiple_of(AES_BLOCK_SIZE),
        "PKCS#7 buffer must contain at least one 16-byte block"
    );
    let last_block = &buf[buf.len() - AES_BLOCK_SIZE..];
    let pad_byte = last_block[AES_BLOCK_SIZE - 1];
    let block_size_u8 = u8::try_from(AES_BLOCK_SIZE).expect("block size fits in u8");
    let mut pad_ok = !pad_byte.ct_eq(&0) & !pad_byte.ct_gt(&block_size_u8);
    for (idx, &byte) in last_block.iter().enumerate() {
        let dist = u8::try_from(AES_BLOCK_SIZE - idx).expect("block offset fits in u8");
        let is_pad = !dist.ct_gt(&pad_byte);
        pad_ok &= (!is_pad) | byte.ct_eq(&pad_byte);
    }
    bool::from(pad_ok).then(|| buf.len() - usize::from(pad_byte))
}

fn upper_hex(bytes: &[u8]) -> Zeroizing<String> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = Zeroizing::new(String::with_capacity(bytes.len() * 2));
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

fn constant_time_str_eq(lhs: &str, rhs: &str) -> bool {
    lhs.len() == rhs.len() && bool::from(lhs.as_bytes().ct_eq(rhs.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_128_cbc_pkcs7_matches_nist_sp800_38a_and_rejects_bad_padding() {
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let block1 = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let expected_c1 = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        let ct = encrypt_aes_128_cbc_pkcs7(&key, &iv, &block1).unwrap();
        assert_eq!(ct.len(), 32);
        assert_eq!(&ct[..16], &expected_c1);
        assert_eq!(decrypt_aes_128_cbc_pkcs7(&key, &iv, &ct).unwrap(), block1);

        for len in [0_usize, 1, 15, 16, 17, 31, 32, 63, 64] {
            let plain: Vec<u8> = (0..len)
                .map(|i| u8::try_from((i * 29 + 7) & 0xff).unwrap())
                .collect();
            let enc = encrypt_aes_128_cbc_pkcs7(&key, &iv, &plain).unwrap();
            assert_eq!(decrypt_aes_128_cbc_pkcs7(&key, &iv, &enc).unwrap(), plain);
        }

        assert!(decrypt_aes_128_cbc_pkcs7(&key, &iv, &[]).is_err());
        assert!(decrypt_aes_128_cbc_pkcs7(&key, &iv, &[0_u8; 15]).is_err());
        assert!(validate_pkcs7_unpad_len(&[0_u8; 16]).is_none());
        assert!(validate_pkcs7_unpad_len(&[17_u8; 16]).is_none());
        let mut mismatch = [4_u8; 16];
        mismatch[13] = 3;
        assert!(validate_pkcs7_unpad_len(&mismatch).is_none());
    }
}
