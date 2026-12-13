//! HAP cryptographic primitives backed by `aws-lc-rs`.
//!
//! This module wraps HKDF-SHA512, 12-byte HAP nonces, ChaCha20-Poly1305 AEAD,
//! Ed25519 signatures, and X25519 key agreement. Secret keys and decrypted
//! plaintexts are wrapped in [`Zeroizing`].

use aws_lc_rs::{
    aead::{Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey},
    agreement::{
        self, PrivateKey as AgreementPrivateKey, UnparsedPublicKey as AgreementPublicKey, X25519,
    },
    hkdf::{HKDF_SHA512, KeyType, Salt},
    signature::{ED25519, Ed25519KeyPair, KeyPair, UnparsedPublicKey as SignaturePublicKey},
};
use std::{error::Error as StdError, fmt};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

/// Failure returned by a HAP cryptographic primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoError {
    /// HKDF-SHA512 key derivation failed.
    KeyDerivation,
    /// ChaCha20-Poly1305 encryption failed.
    Encrypt,
    /// AEAD authentication or signature verification failed.
    Authenticate,
    /// An Ed25519 or X25519 key was invalid or non-contributory.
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

struct OutputLen(usize);

impl KeyType for OutputLen {
    fn len(&self) -> usize {
        self.0
    }
}

/// Derives a fixed-size key with HKDF-SHA512.
///
/// # Errors
///
/// Returns [`CryptoError::KeyDerivation`] if `N` exceeds the HKDF-SHA512 limit.
pub fn derive<const N: usize>(
    input_key_material: &[u8],
    salt: &[u8],
    info: &[u8],
) -> Result<Zeroizing<[u8; N]>, CryptoError> {
    let prk = Salt::new(HKDF_SHA512, salt).extract(input_key_material);
    let info_slices = [info];
    let okm = prk
        .expand(&info_slices, OutputLen(N))
        .map_err(|_| CryptoError::KeyDerivation)?;
    let mut output = Zeroizing::new([0_u8; N]);
    okm.fill(&mut *output)
        .map_err(|_| CryptoError::KeyDerivation)?;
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
///
/// Returns [`CryptoError::Encrypt`] if key setup or AEAD encryption fails.
pub fn seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, key).map_err(|_| CryptoError::Encrypt)?;
    let aead_key = LessSafeKey::new(unbound);
    let mut buffer = Vec::with_capacity(plaintext.len() + CHACHA20_POLY1305.tag_len());
    buffer.extend_from_slice(plaintext);
    aead_key
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(aad),
            &mut buffer,
        )
        .map_err(|_| CryptoError::Encrypt)?;
    Ok(buffer)
}

/// Authenticates and decrypts `ciphertext` with ChaCha20-Poly1305.
///
/// # Errors
///
/// Returns [`CryptoError::Authenticate`] if the tag is missing or invalid.
pub fn open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    if ciphertext.len() < CHACHA20_POLY1305.tag_len() {
        return Err(CryptoError::Authenticate);
    }
    let unbound =
        UnboundKey::new(&CHACHA20_POLY1305, key).map_err(|_| CryptoError::Authenticate)?;
    let aead_key = LessSafeKey::new(unbound);
    let mut buffer = Zeroizing::new(ciphertext.to_vec());
    let plaintext_len = aead_key
        .open_in_place(
            Nonce::assume_unique_for_key(*nonce),
            Aad::from(aad),
            &mut buffer,
        )
        .map_err(|_| CryptoError::Authenticate)?
        .len();
    buffer.truncate(plaintext_len);
    Ok(buffer)
}

/// Derives the 32-byte Ed25519 public key from a 32-byte seed.
///
/// # Errors
///
/// Returns [`CryptoError::InvalidKey`] if the seed cannot be parsed.
pub fn ed25519_public_key(seed: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| CryptoError::InvalidKey)?;
    pair.public_key()
        .as_ref()
        .try_into()
        .map_err(|_| CryptoError::InvalidKey)
}

/// Signs `message` with an Ed25519 32-byte seed.
///
/// # Errors
///
/// Returns [`CryptoError::InvalidKey`] if the seed cannot be parsed.
pub fn ed25519_sign(seed: &[u8; 32], message: &[u8]) -> Result<[u8; 64], CryptoError> {
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).map_err(|_| CryptoError::InvalidKey)?;
    pair.sign(message)
        .as_ref()
        .try_into()
        .map_err(|_| CryptoError::InvalidKey)
}

/// Verifies an Ed25519 signature over `message`.
///
/// # Errors
///
/// Returns [`CryptoError::Authenticate`] if the public key or signature fails
/// strict RFC 8032 verification.
pub fn ed25519_verify(
    public_key: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> Result<(), CryptoError> {
    SignaturePublicKey::new(&ED25519, public_key)
        .verify(message, signature)
        .map_err(|_| CryptoError::Authenticate)
}

/// Computes the X25519 public key for a 32-byte private scalar.
///
/// # Errors
///
/// Returns [`CryptoError::InvalidKey`] if the private scalar is rejected.
pub fn x25519_public_key(secret: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    let private = AgreementPrivateKey::from_private_key(&X25519, secret)
        .map_err(|_| CryptoError::InvalidKey)?;
    let public = private
        .compute_public_key()
        .map_err(|_| CryptoError::InvalidKey)?;
    public
        .as_ref()
        .try_into()
        .map_err(|_| CryptoError::InvalidKey)
}

/// Performs X25519 key agreement and rejects all-zero shared secrets.
///
/// # Errors
///
/// Returns [`CryptoError::InvalidKey`] if either key is invalid or the shared
/// secret is all zeros.
pub fn x25519_diffie_hellman(
    secret: &[u8; 32],
    peer_public: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let private = AgreementPrivateKey::from_private_key(&X25519, secret)
        .map_err(|_| CryptoError::InvalidKey)?;
    let shared = agreement::agree(
        &private,
        AgreementPublicKey::new(&X25519, peer_public),
        CryptoError::InvalidKey,
        |raw| {
            let bytes: [u8; 32] = raw.try_into().map_err(|_| CryptoError::InvalidKey)?;
            Ok(Zeroizing::new(bytes))
        },
    )?;
    if bool::from(shared.ct_eq(&[0_u8; 32])) {
        return Err(CryptoError::InvalidKey);
    }
    Ok(shared)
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
}
