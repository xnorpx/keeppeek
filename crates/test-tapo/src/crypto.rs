use aes::{
    Aes128Dec, Aes128Enc,
    cipher::{BlockDecrypt as _, BlockEncrypt as _, KeyInit as _},
};
use anyhow::Context;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use md5::{Digest as _, Md5};
use sha1::Sha1;
use sha2::Sha256;
use subtle::{ConstantTimeEq, ConstantTimeGreater};

const AES_BLOCK_SIZE: usize = 16;

/// Digest algorithm used by legacy `encrypt_type=3` login verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum LegacyHashAlg {
    /// Uppercase MD5 password digest.
    #[default]
    Md5,
    /// Uppercase SHA-256 password digest.
    Sha256,
}

/// Digest algorithm used by port 8800 HTTP Digest and media encryption.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum MediaDigestAlg {
    /// MD5 HTTP Digest (`algorithm=MD5`).
    #[default]
    Md5,
    /// SHA-256 HTTP Digest (`algorithm=SHA-256`).
    Sha256,
}

pub fn md5_bytes(data: &[u8]) -> [u8; 16] {
    Md5::digest(data).into()
}

pub fn md5_hex_upper(data: &[u8]) -> String {
    hex_upper(&md5_bytes(data))
}

pub fn sha1_bytes(data: &[u8]) -> [u8; 20] {
    Sha1::digest(data).into()
}

pub fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

pub fn sha256_hex_upper(data: &[u8]) -> String {
    hex_upper(&sha256_bytes(data))
}

pub fn hex_upper(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[usize::from(byte >> 4)] as char);
        out.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    out
}

pub fn ct_eq_str(left: &str, right: &str) -> bool {
    bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

pub fn ct_eq_bytes(left: &[u8], right: &[u8]) -> bool {
    bool::from(left.ct_eq(right))
}

pub fn encode_base64(input: &[u8]) -> String {
    BASE64.encode(input)
}

pub fn decode_base64(input: &str) -> anyhow::Result<Vec<u8>> {
    BASE64
        .decode(input.trim())
        .context("invalid base64 ciphertext")
}

/// Encrypts `plaintext` with AES-128-CBC and PKCS#7 padding.
///
/// # Errors
/// Returns an error if the padded payload length overflows `usize`.
pub fn aes128_cbc_encrypt(
    key: &[u8; 16],
    iv: &[u8; 16],
    plaintext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    let pad_len = AES_BLOCK_SIZE - (plaintext.len() % AES_BLOCK_SIZE);
    let pad_byte = u8::try_from(pad_len).expect("PKCS#7 padding length fits in 1..=16");
    let total_len = plaintext
        .len()
        .checked_add(pad_len)
        .context("aes cbc padded length overflow")?;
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
    Ok(out)
}

/// Decrypts `ciphertext` with AES-128-CBC and constant-time PKCS#7 padding validation.
///
/// # Errors
/// Returns an error if `ciphertext` is empty, misaligned, or has invalid PKCS#7 padding.
pub fn aes128_cbc_decrypt(
    key: &[u8; 16],
    iv: &[u8; 16],
    ciphertext: &[u8],
) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(
        !ciphertext.is_empty() && ciphertext.len().is_multiple_of(AES_BLOCK_SIZE),
        "ciphertext length must be a non-zero multiple of 16"
    );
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
    let last_block = &buf[buf.len() - AES_BLOCK_SIZE..];
    let pad_byte = last_block[AES_BLOCK_SIZE - 1];
    let block_size_u8 = u8::try_from(AES_BLOCK_SIZE).expect("block size fits in u8");
    let mut pad_ok = !pad_byte.ct_eq(&0) & !pad_byte.ct_gt(&block_size_u8);
    for (idx, &byte) in last_block.iter().enumerate() {
        let dist = u8::try_from(AES_BLOCK_SIZE - idx).expect("block offset fits in u8");
        let is_pad = !dist.ct_gt(&pad_byte);
        pad_ok &= (!is_pad) | byte.ct_eq(&pad_byte);
    }
    anyhow::ensure!(
        bool::from(pad_ok),
        "aes cbc decrypt or pkcs7 padding invalid"
    );
    buf.truncate(buf.len() - usize::from(pad_byte));
    Ok(buf)
}

pub fn legacy_password_hash(alg: LegacyHashAlg, password: &str) -> String {
    match alg {
        LegacyHashAlg::Md5 => md5_hex_upper(password.as_bytes()),
        LegacyHashAlg::Sha256 => sha256_hex_upper(password.as_bytes()),
    }
}

pub fn legacy_device_confirm(cnonce: &str, hashed_password: &str, nonce: &str) -> String {
    let input = format!("{cnonce}{hashed_password}{nonce}");
    format!("{}{nonce}{cnonce}", sha256_hex_upper(input.as_bytes()))
}

pub fn legacy_digest_passwd(hashed_password: &str, cnonce: &str, nonce: &str) -> String {
    let input = format!("{hashed_password}{cnonce}{nonce}");
    format!("{}{cnonce}{nonce}", sha256_hex_upper(input.as_bytes()))
}

pub fn legacy_session_keys(
    cnonce: &str,
    nonce: &str,
    hashed_password: &str,
) -> ([u8; 16], [u8; 16]) {
    let hashed_key = sha256_hex_upper(format!("{cnonce}{hashed_password}{nonce}").as_bytes());
    let lsk_full = sha256_bytes(format!("lsk{cnonce}{nonce}{hashed_key}").as_bytes());
    let ivb_full = sha256_bytes(format!("ivb{cnonce}{nonce}{hashed_key}").as_bytes());
    let mut lsk = [0_u8; 16];
    let mut ivb = [0_u8; 16];
    lsk.copy_from_slice(&lsk_full[..16]);
    ivb.copy_from_slice(&ivb_full[..16]);
    (lsk, ivb)
}

pub fn legacy_tapo_tag(
    hashed_password: &str,
    cnonce: &str,
    encrypted_request: &str,
    seq: u64,
) -> String {
    let pwd_cnonce = sha256_hex_upper(format!("{hashed_password}{cnonce}").as_bytes());
    sha256_hex_upper(format!("{pwd_cnonce}{encrypted_request}{seq}").as_bytes())
}

pub fn klap_v1_auth_hash(username: &str, password: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(32);
    buf.extend_from_slice(&md5_bytes(username.as_bytes()));
    buf.extend_from_slice(&md5_bytes(password.as_bytes()));
    md5_bytes(&buf).to_vec()
}

pub fn klap_v2_auth_hash(username: &str, password: &str) -> Vec<u8> {
    let mut buf = Vec::with_capacity(40);
    buf.extend_from_slice(&sha1_bytes(username.as_bytes()));
    buf.extend_from_slice(&sha1_bytes(password.as_bytes()));
    sha256_bytes(&buf).to_vec()
}

pub fn klap_v1_handshake1_hash(local_seed: &[u8], auth_hash: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(local_seed.len() + auth_hash.len());
    buf.extend_from_slice(local_seed);
    buf.extend_from_slice(auth_hash);
    sha256_bytes(&buf).to_vec()
}

pub fn klap_v1_handshake2_hash(remote_seed: &[u8], auth_hash: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(remote_seed.len() + auth_hash.len());
    buf.extend_from_slice(remote_seed);
    buf.extend_from_slice(auth_hash);
    sha256_bytes(&buf).to_vec()
}

pub fn klap_v2_handshake1_hash(local_seed: &[u8], remote_seed: &[u8], auth_hash: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(local_seed.len() + remote_seed.len() + auth_hash.len());
    buf.extend_from_slice(local_seed);
    buf.extend_from_slice(remote_seed);
    buf.extend_from_slice(auth_hash);
    sha256_bytes(&buf).to_vec()
}

pub fn klap_v2_handshake2_hash(remote_seed: &[u8], local_seed: &[u8], auth_hash: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(remote_seed.len() + local_seed.len() + auth_hash.len());
    buf.extend_from_slice(remote_seed);
    buf.extend_from_slice(local_seed);
    buf.extend_from_slice(auth_hash);
    sha256_bytes(&buf).to_vec()
}

pub struct KlapCipher {
    key: [u8; 16],
    iv_prefix: [u8; 12],
    sig: [u8; 28],
    pub initial_seq: i32,
}

impl KlapCipher {
    pub fn derive(local_seed: &[u8], remote_seed: &[u8], auth_hash: &[u8]) -> Self {
        let key_full = derive_klap_piece(b"lsk", local_seed, remote_seed, auth_hash);
        let iv_full = derive_klap_piece(b"iv", local_seed, remote_seed, auth_hash);
        let sig_full = derive_klap_piece(b"ldk", local_seed, remote_seed, auth_hash);
        let mut key = [0_u8; 16];
        let mut iv_prefix = [0_u8; 12];
        let mut sig = [0_u8; 28];
        let mut seq_bytes = [0_u8; 4];
        key.copy_from_slice(&key_full[..16]);
        iv_prefix.copy_from_slice(&iv_full[..12]);
        seq_bytes.copy_from_slice(&iv_full[28..32]);
        sig.copy_from_slice(&sig_full[..28]);
        Self {
            key,
            iv_prefix,
            sig,
            initial_seq: i32::from_be_bytes(seq_bytes),
        }
    }

    pub fn encrypt(&self, seq: i32, plaintext: &[u8]) -> anyhow::Result<Vec<u8>> {
        let iv = self.iv_for_seq(seq);
        let ciphertext = aes128_cbc_encrypt(&self.key, &iv, plaintext)?;
        let tag = self.signature(seq, &ciphertext);
        let mut frame = Vec::with_capacity(32 + ciphertext.len());
        frame.extend_from_slice(&tag);
        frame.extend_from_slice(&ciphertext);
        Ok(frame)
    }

    pub fn decrypt(&self, seq: i32, frame: &[u8]) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(frame.len() > 32, "klap encrypted frame too short");
        let (tag, ciphertext) = frame.split_at(32);
        let expected = self.signature(seq, ciphertext);
        anyhow::ensure!(ct_eq_bytes(tag, &expected), "klap frame signature mismatch");
        let iv = self.iv_for_seq(seq);
        aes128_cbc_decrypt(&self.key, &iv, ciphertext)
    }

    fn iv_for_seq(&self, seq: i32) -> [u8; 16] {
        let mut iv = [0_u8; 16];
        iv[..12].copy_from_slice(&self.iv_prefix);
        iv[12..16].copy_from_slice(&seq.to_be_bytes());
        iv
    }

    fn signature(&self, seq: i32, ciphertext: &[u8]) -> [u8; 32] {
        let mut input = Vec::with_capacity(self.sig.len() + 4 + ciphertext.len());
        input.extend_from_slice(&self.sig);
        input.extend_from_slice(&seq.to_be_bytes());
        input.extend_from_slice(ciphertext);
        sha256_bytes(&input)
    }
}

fn derive_klap_piece(
    label: &[u8],
    local_seed: &[u8],
    remote_seed: &[u8],
    auth_hash: &[u8],
) -> [u8; 32] {
    let mut buf =
        Vec::with_capacity(label.len() + local_seed.len() + remote_seed.len() + auth_hash.len());
    buf.extend_from_slice(label);
    buf.extend_from_slice(local_seed);
    buf.extend_from_slice(remote_seed);
    buf.extend_from_slice(auth_hash);
    sha256_bytes(&buf)
}

pub fn media_aes_key_iv(username: &str, password: &str, nonce: &str) -> ([u8; 16], [u8; 16]) {
    let key = md5_bytes(format!("{nonce}:{password}").as_bytes());
    let iv = md5_bytes(format!("{username}:{nonce}").as_bytes());
    (key, iv)
}
