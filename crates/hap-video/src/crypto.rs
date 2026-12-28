//! HAP cryptographic primitives in pure Rust.
//!
//! Wraps HKDF-SHA512, 12-byte HAP nonces, ChaCha20-Poly1305 AEAD, Ed25519, and X25519, storing
//! secret keys and decrypted plaintexts in [`Zeroizing`].

use chacha20poly1305::{ChaCha20Poly1305, aead::AeadInOut as _};
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use hmac::{Hmac, KeyInit as HmacKeyInit, Mac as _};
use sha2::Sha512;
use std::{error::Error as StdError, fmt};
use subtle::ConstantTimeEq;
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret as X25519StaticSecret};
use zeroize::Zeroizing;

type HmacSha512 = Hmac<Sha512>;

const HKDF_HASH_LEN: usize = 64;
const HKDF_MAX_BLOCKS: usize = 255;
const HKDF_MAX_OUTPUT_LEN: usize = HKDF_HASH_LEN * HKDF_MAX_BLOCKS;
const AEAD_TAG_LEN: usize = 16;

const _: () = {
    assert!(HKDF_HASH_LEN == 64);
    assert!(HKDF_MAX_OUTPUT_LEN == 16_320);
    assert!(AEAD_TAG_LEN == 16);
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    KeyDerivation,
    Encrypt,
    Authenticate,
    /// Ed25519 or X25519 key is invalid or non-contributory.
    InvalidKey,
}

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyDerivation => f.write_str("HKDF-SHA512 key derivation failed"),
            Self::Encrypt => f.write_str("ChaCha20-Poly1305 encryption failed"),
            Self::Authenticate => f.write_str("cryptographic authentication failed"),
            Self::InvalidKey => f.write_str("invalid cryptographic key material"),
        }
    }
}

impl StdError for CryptoError {}

/// Derives a fixed-size key with RFC 5869 HKDF-SHA512.
///
/// # Errors
/// Returns [`CryptoError::KeyDerivation`] if `N` exceeds the HKDF-SHA512 limit.
pub fn derive<const N: usize>(
    input_key_material: &[u8],
    salt: &[u8],
    info: &[u8],
) -> Result<Zeroizing<[u8; N]>, CryptoError> {
    if N > HKDF_MAX_OUTPUT_LEN {
        return Err(CryptoError::KeyDerivation);
    }
    let zero_salt = [0_u8; HKDF_HASH_LEN];
    let extract_key = if salt.is_empty() {
        &zero_salt[..]
    } else {
        salt
    };
    let mut extract_mac =
        HmacSha512::new_from_slice(extract_key).map_err(|_| CryptoError::KeyDerivation)?;
    extract_mac.update(input_key_material);
    let prk = Zeroizing::new(<[u8; HKDF_HASH_LEN]>::from(
        extract_mac.finalize().into_bytes(),
    ));

    let mut output = Zeroizing::new([0_u8; N]);
    if N == 0 {
        return Ok(output);
    }

    let mut prev_block = Zeroizing::new([0_u8; HKDF_HASH_LEN]);
    let mut written = 0_usize;
    let block_count = N.div_ceil(HKDF_HASH_LEN);
    for block_index in 1..=block_count {
        let counter = u8::try_from(block_index).map_err(|_| CryptoError::KeyDerivation)?;
        let mut expand_mac =
            HmacSha512::new_from_slice(&*prk).map_err(|_| CryptoError::KeyDerivation)?;
        if block_index > 1 {
            expand_mac.update(&*prev_block);
        }
        expand_mac.update(info);
        expand_mac.update(&[counter]);
        *prev_block = expand_mac.finalize().into_bytes().into();
        let take = (N - written).min(HKDF_HASH_LEN);
        output[written..written + take].copy_from_slice(&prev_block[..take]);
        written += take;
    }
    assert_eq!(written, N, "HKDF-SHA512 must fill the entire output buffer");
    Ok(output)
}

/// Builds a 12-byte HAP nonce with four leading zero bytes and an 8-byte label.
pub const fn label_nonce(label: &[u8; 8]) -> [u8; 12] {
    [
        0, 0, 0, 0, label[0], label[1], label[2], label[3], label[4], label[5], label[6], label[7],
    ]
}

/// Builds a 12-byte HAP session nonce from a little-endian 64-bit counter.
pub const fn counter_nonce(counter: u64) -> [u8; 12] {
    let bytes = counter.to_le_bytes();
    [
        0, 0, 0, 0, bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]
}

/// Encrypts `plaintext` with ChaCha20-Poly1305 and appends the 16-byte tag.
///
/// # Errors
/// Returns [`CryptoError::Encrypt`] if AEAD encryption fails.
pub fn seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let cipher = ChaCha20Poly1305::new(key.into());
    let mut buffer = Vec::with_capacity(plaintext.len() + AEAD_TAG_LEN);
    buffer.extend_from_slice(plaintext);
    cipher
        .encrypt_in_place(nonce.into(), aad, &mut buffer)
        .map_err(|_| CryptoError::Encrypt)?;
    Ok(buffer)
}

/// Authenticates and decrypts `ciphertext` with ChaCha20-Poly1305.
///
/// # Errors
/// Returns [`CryptoError::Authenticate`] if the tag is missing or invalid.
pub fn open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if ciphertext.len() < AEAD_TAG_LEN {
        return Err(CryptoError::Authenticate);
    }
    let cipher = ChaCha20Poly1305::new(key.into());
    let mut buffer = Zeroizing::new(ciphertext.to_vec());
    cipher
        .decrypt_in_place(nonce.into(), aad, &mut *buffer)
        .map_err(|_| CryptoError::Authenticate)?;
    Ok(buffer)
}

/// Derives the 32-byte Ed25519 public key from a 32-byte seed.
///
/// # Errors
/// Returns [`CryptoError::InvalidKey`] if key derivation fails.
pub fn ed25519_public_key(seed: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    Ok(SigningKey::from_bytes(seed).verifying_key().to_bytes())
}

/// Signs `message` with a 32-byte Ed25519 seed.
///
/// # Errors
/// Returns [`CryptoError::InvalidKey`] if key derivation fails.
pub fn ed25519_sign(seed: &[u8; 32], message: &[u8]) -> Result<[u8; 64], CryptoError> {
    Ok(SigningKey::from_bytes(seed).sign(message).to_bytes())
}

/// Verifies an Ed25519 signature over `message` under strict RFC 8032 rules.
///
/// # Errors
/// Returns [`CryptoError::Authenticate`] if the public key or signature fails verification.
pub fn ed25519_verify(
    public_key: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> Result<(), CryptoError> {
    let verifier = VerifyingKey::from_bytes(public_key).map_err(|_| CryptoError::Authenticate)?;
    let sig = Signature::from_bytes(signature);
    verifier
        .verify_strict(message, &sig)
        .map_err(|_| CryptoError::Authenticate)
}

/// Computes the X25519 public key for a 32-byte private scalar.
///
/// # Errors
/// Returns [`CryptoError::InvalidKey`] if key derivation fails.
pub fn x25519_public_key(secret: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    let private = X25519StaticSecret::from(*secret);
    Ok(X25519PublicKey::from(&private).to_bytes())
}

/// Computes X25519 key agreement and rejects all-zero shared secrets.
///
/// # Errors
/// Returns [`CryptoError::InvalidKey`] if either key is invalid or the shared secret is all zeros.
pub fn x25519_diffie_hellman(
    secret: &[u8; 32],
    peer_public: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let private = X25519StaticSecret::from(*secret);
    let shared = private.diffie_hellman(&X25519PublicKey::from(*peer_public));
    let shared_bytes = Zeroizing::new(shared.to_bytes());
    if !shared.was_contributory() || bool::from(shared_bytes.ct_eq(&[0_u8; 32])) {
        return Err(CryptoError::InvalidKey);
    }
    Ok(shared_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_and_counter_nonces_have_hap_layout() {
        assert_eq!(label_nonce(b"PV-Msg02"), *b"\0\0\0\0PV-Msg02");
        assert_eq!(
            counter_nonce(0x0807_0605_0403_0201),
            [0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn seal_and_open_authenticate_aad_and_ciphertext() {
        let key = [7_u8; 32];
        let nonce = label_nonce(b"PV-Msg02");
        let sealed = seal(&key, &nonce, b"aad", b"plaintext").unwrap();

        assert_eq!(&*open(&key, &nonce, b"aad", &sealed).unwrap(), b"plaintext");
        assert_eq!(
            open(&key, &nonce, b"other", &sealed),
            Err(CryptoError::Authenticate)
        );
        assert_eq!(
            open(&key, &nonce, b"aad", &sealed[..15]),
            Err(CryptoError::Authenticate)
        );
    }

    #[test]
    fn ed25519_signs_and_rejects_tampered_or_malleable_signatures() {
        let seed = [0x11_u8; 32];
        let public = ed25519_public_key(&seed).unwrap();
        let signature = ed25519_sign(&seed, b"hap-message").unwrap();

        assert!(ed25519_verify(&public, b"hap-message", &signature).is_ok());
        assert_eq!(
            ed25519_verify(&public, b"tampered", &signature),
            Err(CryptoError::Authenticate)
        );

        let mut high_s = signature;
        high_s[63] |= 0xf0;
        assert_eq!(
            ed25519_verify(&public, b"hap-message", &high_s),
            Err(CryptoError::Authenticate)
        );
    }

    #[test]
    fn x25519_agrees_symmetrically_and_rejects_zero_peer() {
        let a_secret = [0x22_u8; 32];
        let b_secret = [0x33_u8; 32];
        let a_public = x25519_public_key(&a_secret).unwrap();
        let b_public = x25519_public_key(&b_secret).unwrap();

        let shared_ab = x25519_diffie_hellman(&a_secret, &b_public).unwrap();
        let shared_ba = x25519_diffie_hellman(&b_secret, &a_public).unwrap();
        assert_eq!(*shared_ab, *shared_ba);
        assert_eq!(
            x25519_diffie_hellman(&a_secret, &[0_u8; 32]),
            Err(CryptoError::InvalidKey)
        );
    }

    #[test]
    fn hkdf_sha512_expands_multiple_blocks_and_enforces_rfc5869_bounds() {
        let ikm = [0x0b_u8; 22];
        let salt = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c,
        ];
        let info = [0xf0, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9];

        let okm_80 = derive::<80>(&ikm, &salt, &info).unwrap();
        let okm_32 = derive::<32>(&ikm, &salt, &info).unwrap();
        assert_eq!(&okm_80[..32], &okm_32[..]);
        assert_ne!(&okm_80[..16], &okm_80[64..80]);

        let empty_salt = derive::<32>(&ikm, &[], &info).unwrap();
        let zero_salt = derive::<32>(&ikm, &[0_u8; HKDF_HASH_LEN], &info).unwrap();
        assert_eq!(*empty_salt, *zero_salt);

        assert_eq!(
            derive::<{ HKDF_MAX_OUTPUT_LEN + 1 }>(&ikm, &salt, &info),
            Err(CryptoError::KeyDerivation)
        );
    }
}
