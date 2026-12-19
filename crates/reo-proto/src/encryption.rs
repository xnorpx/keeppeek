use aes::Aes128;
use cfb_mode::{
    Decryptor as CfbDecryptor, Encryptor as CfbEncryptor,
    cipher::{InnerIvInit, KeyInit},
};
use md5::{Digest, Md5};

const BC_XOR_KEY: [u8; 8] = [0x1F, 0x2D, 0x3C, 0x4B, 0x5A, 0x69, 0x78, 0xFF];

const AES_IV: [u8; 16] = *b"0123456789abcdef";

/// Applies the BCEncrypt XOR cipher in place.
///
/// Cycles the 8-byte key from `channel_id % 8` and XORs each byte with `channel_id`.
pub fn bc_xor(data: &mut [u8], channel_id: u8) {
    let skip = (channel_id as usize) & 7;
    let mut rotated = [0u8; 8];
    for (idx, slot) in rotated.iter_mut().enumerate() {
        *slot = BC_XOR_KEY[(skip + idx) & 7] ^ channel_id;
    }
    let key64 = u64::from_ne_bytes(rotated);
    let (chunks, remainder) = data.as_chunks_mut::<8>();
    for chunk in chunks {
        let word = u64::from_ne_bytes(*chunk) ^ key64;
        *chunk = word.to_ne_bytes();
    }
    for (byte, &mask) in remainder.iter_mut().zip(rotated.iter()) {
        *byte ^= mask;
    }
}

/// Derives a 16-byte AES key from the first 16 uppercase hex characters of
/// `MD5("{nonce}-{password}")`.
pub fn derive_aes_key(nonce: &str, password: &str) -> [u8; 16] {
    let mut hasher = Md5::new();
    hasher.update(nonce.as_bytes());
    hasher.update(b"-");
    hasher.update(password.as_bytes());
    let digest = hasher.finalize();

    let mut hex_buf = [0u8; 32];
    hex_encode_upper(&digest, &mut hex_buf);

    let mut key = [0u8; 16];
    key.copy_from_slice(&hex_buf[..16]);
    key
}

/// Computes the 31-character uppercase hex prefix of `MD5("{value}{nonce}")` for modern login.
pub fn credential_hash(nonce: &str, value: &str) -> [u8; 31] {
    let mut hasher = Md5::new();
    hasher.update(value.as_bytes());
    hasher.update(nonce.as_bytes());
    let digest = hasher.finalize();

    let mut hex_buf = [0u8; 32];
    hex_encode_upper(&digest, &mut hex_buf);

    let mut result = [0u8; 31];
    result.copy_from_slice(&hex_buf[..31]);
    result
}

/// Holds a derived 16-byte key and expanded AES-128 schedule for CFB encryption and decryption.
#[derive(Clone)]
pub struct AesCipherState {
    key: [u8; 16],
    cipher: Aes128,
}

impl std::fmt::Debug for AesCipherState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AesCipherState(..)")
    }
}

impl AesCipherState {
    pub fn new(key: [u8; 16]) -> Self {
        let cipher = Aes128::new((&key).into());
        Self { key, cipher }
    }

    pub fn from_credentials(nonce: &str, password: &str) -> Self {
        Self::new(derive_aes_key(nonce, password))
    }

    pub const fn key(&self) -> &[u8; 16] {
        &self.key
    }

    /// Encrypts `data` in place with AES-128-CFB using a fresh fixed IV.
    pub fn encrypt(&self, data: &mut [u8]) {
        let encryptor =
            CfbEncryptor::<Aes128>::inner_iv_init(self.cipher.clone(), (&AES_IV).into());
        encryptor.encrypt(data);
    }

    /// Decrypts `data` in place with AES-128-CFB using a fresh fixed IV.
    pub fn decrypt(&self, data: &mut [u8]) {
        let decryptor =
            CfbDecryptor::<Aes128>::inner_iv_init(self.cipher.clone(), (&AES_IV).into());
        decryptor.decrypt(data);
    }
}

pub fn encrypt_body_xor(data: &mut [u8], channel_id: u8) {
    bc_xor(data, channel_id);
}

pub fn decrypt_body_xor(data: &mut [u8], channel_id: u8) {
    bc_xor(data, channel_id);
}

/// Encrypts `data[encryption_offset..]` in place with AES-128-CFB.
pub fn encrypt_body_aes(cipher: &AesCipherState, data: &mut [u8], encryption_offset: usize) {
    if encryption_offset < data.len() {
        cipher.encrypt(&mut data[encryption_offset..]);
    }
}

/// Decrypts `data[encryption_offset..]` in place with AES-128-CFB.
pub fn decrypt_body_aes(cipher: &AesCipherState, data: &mut [u8], encryption_offset: usize) {
    if encryption_offset < data.len() {
        cipher.decrypt(&mut data[encryption_offset..]);
    }
}

fn hex_encode_upper(bytes: &[u8], out: &mut [u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xor_roundtrip() {
        let original = b"Hello, Baichuan!".to_vec();
        let mut data = original.clone();
        bc_xor(&mut data, 0);
        assert_ne!(data, original);
        bc_xor(&mut data, 0);
        assert_eq!(data, original);
    }

    #[test]
    fn xor_with_channel() {
        let original = vec![0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF];
        let mut data = original.clone();
        encrypt_body_xor(&mut data, 1);
        assert_ne!(data, original);
        decrypt_body_xor(&mut data, 1);
        assert_eq!(data, original);
    }

    #[test]
    fn xor_channel_affects_output() {
        let mut data_ch0 = [0u8; 8];
        let mut data_ch1 = [0u8; 8];
        bc_xor(&mut data_ch0, 0);
        bc_xor(&mut data_ch1, 1);
        assert_ne!(data_ch0, data_ch1);
    }

    #[test]
    fn aes_key_derivation() {
        let key = derive_aes_key("ABCDEF123456", "admin123");
        assert_eq!(key.len(), 16);
        for &b in &key {
            assert!(
                b.is_ascii_hexdigit() && (b.is_ascii_uppercase() || b.is_ascii_digit()),
                "key byte {b:02x} is not uppercase hex"
            );
        }
    }

    #[test]
    fn aes_encrypt_decrypt_roundtrip() {
        let cipher = AesCipherState::from_credentials("testnonce", "testpass");
        let original = b"This is a test XML body for Baichuan protocol.".to_vec();
        let mut data = original.clone();

        cipher.encrypt(&mut data);
        assert_ne!(data, original);

        cipher.decrypt(&mut data);
        assert_eq!(data, original);
    }

    #[test]
    fn aes_body_with_offset() {
        let cipher = AesCipherState::from_credentials("nonce123", "password");
        let mut data = vec![0u8; 32];
        for (i, b) in data.iter_mut().enumerate() {
            *b = i as u8;
        }
        let original = data.clone();

        encrypt_body_aes(&cipher, &mut data, 8);
        assert_eq!(&data[..8], &original[..8]);
        assert_ne!(&data[8..], &original[8..]);

        decrypt_body_aes(&cipher, &mut data, 8);
        assert_eq!(data, original);
    }

    #[test]
    fn credential_hash_length_and_format() {
        let hash = credential_hash("ABCDEF", "admin");
        assert_eq!(hash.len(), 31);
        for &b in &hash {
            assert!(
                b.is_ascii_hexdigit() && (b.is_ascii_uppercase() || b.is_ascii_digit()),
                "hash byte {b:02x} is not uppercase hex"
            );
        }
    }

    #[test]
    fn credential_hash_deterministic() {
        let h1 = credential_hash("nonce", "pass");
        let h2 = credential_hash("nonce", "pass");
        assert_eq!(h1, h2);
    }

    #[test]
    fn credential_hash_differs_with_different_inputs() {
        let h1 = credential_hash("nonce1", "pass");
        let h2 = credential_hash("nonce2", "pass");
        assert_ne!(h1, h2);
    }

    #[test]
    fn xor_known_answer_zeros() {
        let mut data = [0u8; 8];
        bc_xor(&mut data, 0);
        assert_eq!(data, BC_XOR_KEY);
    }

    #[test]
    fn xor_known_answer_hello() {
        let mut data = *b"Hello, B";
        bc_xor(&mut data, 0);
        assert_eq!(data, [0x57, 0x48, 0x50, 0x27, 0x35, 0x45, 0x58, 0xBD]);
    }

    #[test]
    fn aes_key_derivation_known_answer() {
        // First 16 uppercase hex chars of MD5("ABCDEF123456-admin123").
        let key = derive_aes_key("ABCDEF123456", "admin123");
        assert_eq!(&key, b"5A9DCD3CB12CAFF4");
    }

    #[test]
    fn credential_hash_known_answer() {
        // First 31 uppercase hex chars of MD5("adminABCDEF").
        let hash = credential_hash("ABCDEF", "admin");
        assert_eq!(&hash, b"69B3F7A9B9DA9CC372FA63F07BF26D1");
    }

    #[test]
    fn aes_encrypt_empty_data() {
        let cipher = AesCipherState::from_credentials("n", "p");
        let mut data = vec![];
        cipher.encrypt(&mut data);
        assert!(data.is_empty());
        cipher.decrypt(&mut data);
        assert!(data.is_empty());
    }

    #[test]
    fn aes_body_offset_beyond_len() {
        let cipher = AesCipherState::from_credentials("n", "p");
        let mut data = vec![1, 2, 3, 4];
        let original = data.clone();
        encrypt_body_aes(&cipher, &mut data, 100);
        assert_eq!(data, original);
        decrypt_body_aes(&cipher, &mut data, 100);
        assert_eq!(data, original);
    }

    #[test]
    fn aes_key_accessor() {
        let key = [0x41u8; 16];
        let cipher = AesCipherState::new(key);
        assert_eq!(cipher.key(), &key);
    }
}
