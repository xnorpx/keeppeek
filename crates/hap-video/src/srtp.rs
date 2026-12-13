//! RFC 3711 `AES_CM_128_HMAC_SHA1_80` SRTP and SRTCP protection.
//!
//! This module derives RFC 3711 session keys from a 16-byte master key and
//! 14-byte master salt using `aws-lc-rs` AES-128-CTR and HMAC-SHA1. Both
//! `protect` and `unprotect` are provided for SRTP and SRTCP so the accessory
//! can encrypt outbound media/RTCP SR and authenticate inbound controller RTCP
//! Receiver Reports.

use aws_lc_rs::{
    cipher::{AES_128, EncryptingKey, EncryptionContext, UnboundCipherKey},
    hmac::{Context as HmacContext, HMAC_SHA1_FOR_LEGACY_USE_ONLY, Key as HmacKey},
    iv::FixedLength,
};
use std::{error::Error as StdError, fmt};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// Length in bytes of the truncated HMAC-SHA1 authentication tag.
pub const AUTH_TAG_LEN: usize = 10;

const RTP_FIXED_HEADER_LEN: usize = 12;
const RTCP_FIXED_HEADER_LEN: usize = 8;
const SRTCP_INDEX_LEN: usize = 4;
const SRTCP_TRAILER_LEN: usize = SRTCP_INDEX_LEN + AUTH_TAG_LEN;
const LABEL_ENCRYPTION: u8 = 0;
const LABEL_AUTHENTICATION: u8 = 1;
const LABEL_SALT: u8 = 2;
const LABEL_RTCP_ENCRYPTION: u8 = 3;
const LABEL_RTCP_AUTHENTICATION: u8 = 4;
const LABEL_RTCP_SALT: u8 = 5;
const SRTCP_ENCRYPTED_FLAG: u32 = 1 << 31;
const SRTCP_MAX_INDEX: u32 = 0x7FFF_FFFF;

/// Failure returned while protecting or unprotecting an SRTP or SRTCP packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrtpError {
    /// The buffer is shorter than the required header or trailer.
    ShortPacket,
    /// The packet does not carry an RTP version 2 header.
    NotRtp,
    /// The packet does not carry a valid RTCP version 2 header.
    NotRtcp,
    /// HMAC-SHA1 authentication failed.
    Authenticate,
    /// The 32-bit ROC or 31-bit SRTCP index space is exhausted.
    IndexExhausted,
    /// Underlying AES-128-CTR cipher invocation failed.
    Cipher,
}

impl fmt::Display for SrtpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShortPacket => f.write_str("packet is shorter than its header or trailer"),
            Self::NotRtp => f.write_str("packet is not RTP version 2"),
            Self::NotRtcp => f.write_str("packet is not RTCP version 2"),
            Self::Authenticate => f.write_str("SRTP/SRTCP authentication failed"),
            Self::IndexExhausted => f.write_str("SRTP/SRTCP packet index space is exhausted"),
            Self::Cipher => f.write_str("AES-128-CTR cipher operation failed"),
        }
    }
}

impl StdError for SrtpError {}

/// SRTP `AES_CM_128_HMAC_SHA1_80` session context for one media stream.
pub struct SrtpSession {
    session_key: [u8; 16],
    session_salt: [u8; 14],
    auth_key: [u8; 20],
    roc: u32,
    last_sequence: Option<u16>,
}

impl Zeroize for SrtpSession {
    fn zeroize(&mut self) {
        self.session_key.zeroize();
        self.session_salt.zeroize();
        self.auth_key.zeroize();
        self.roc.zeroize();
        self.last_sequence = None;
    }
}

impl Drop for SrtpSession {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for SrtpSession {}

impl fmt::Debug for SrtpSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtpSession")
            .field("roc", &self.roc)
            .field("last_sequence", &self.last_sequence)
            .finish_non_exhaustive()
    }
}

impl SrtpSession {
    /// Derives SRTP session keys from a 16-byte master key and 14-byte salt.
    ///
    /// # Errors
    ///
    /// Returns [`SrtpError::Cipher`] if AES-128-CTR key derivation fails.
    pub fn new(master_key: &[u8; 16], master_salt: &[u8; 14]) -> Result<Self, SrtpError> {
        let mut session_key = [0_u8; 16];
        let mut auth_key = [0_u8; 20];
        let mut session_salt = [0_u8; 14];
        derive_key(master_key, master_salt, LABEL_ENCRYPTION, &mut session_key)?;
        derive_key(master_key, master_salt, LABEL_AUTHENTICATION, &mut auth_key)?;
        derive_key(master_key, master_salt, LABEL_SALT, &mut session_salt)?;
        Ok(Self {
            session_key,
            session_salt,
            auth_key,
            roc: 0,
            last_sequence: None,
        })
    }

    /// Encrypts an RTP packet payload in place and appends the 10-byte tag.
    ///
    /// # Errors
    ///
    /// Returns [`SrtpError::ShortPacket`], [`SrtpError::NotRtp`],
    /// [`SrtpError::IndexExhausted`], or [`SrtpError::Cipher`].
    pub fn protect(&mut self, packet: &mut Vec<u8>) -> Result<(), SrtpError> {
        if packet.len() < RTP_FIXED_HEADER_LEN {
            return Err(SrtpError::ShortPacket);
        }
        if packet[0] >> 6 != 2 {
            return Err(SrtpError::NotRtp);
        }
        let header_len = rtp_header_len(packet)?;
        let sequence = u16::from_be_bytes([packet[2], packet[3]]);
        let ssrc = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
        let (roc, next_roc, next_seq) = self.estimate_roc(sequence)?;
        let index = (u64::from(roc) << 16) | u64::from(sequence);

        let iv = counter_iv(&self.session_salt, ssrc, index);
        aes_128_ctr_xor(&self.session_key, iv, &mut packet[header_len..])?;

        let tag = compute_srtp_tag(&self.auth_key, packet, roc);
        packet.extend_from_slice(&tag);
        self.roc = next_roc;
        self.last_sequence = Some(next_seq);
        Ok(())
    }

    /// Authenticates an SRTP packet, strips the 10-byte tag, and decrypts in place.
    ///
    /// Rollover state is updated only after authentication succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`SrtpError::ShortPacket`], [`SrtpError::NotRtp`],
    /// [`SrtpError::Authenticate`], [`SrtpError::IndexExhausted`], or
    /// [`SrtpError::Cipher`].
    pub fn unprotect(&mut self, packet: &mut Vec<u8>) -> Result<(), SrtpError> {
        if packet.len() < RTP_FIXED_HEADER_LEN + AUTH_TAG_LEN {
            return Err(SrtpError::ShortPacket);
        }
        if packet[0] >> 6 != 2 {
            return Err(SrtpError::NotRtp);
        }
        let auth_end = packet.len() - AUTH_TAG_LEN;
        let header_len = rtp_header_len(&packet[..auth_end])?;
        let sequence = u16::from_be_bytes([packet[2], packet[3]]);
        let ssrc = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
        let (roc, next_roc, next_seq) = self.estimate_roc(sequence)?;

        let expected_tag = compute_srtp_tag(&self.auth_key, &packet[..auth_end], roc);
        let received_tag = &packet[auth_end..];
        if !bool::from(received_tag.ct_eq(&expected_tag)) {
            return Err(SrtpError::Authenticate);
        }

        let index = (u64::from(roc) << 16) | u64::from(sequence);
        let iv = counter_iv(&self.session_salt, ssrc, index);
        aes_128_ctr_xor(&self.session_key, iv, &mut packet[header_len..auth_end])?;
        packet.truncate(auth_end);
        self.roc = next_roc;
        self.last_sequence = Some(next_seq);
        Ok(())
    }

    /// Estimates the packet ROC using RFC 3711 section 3.3.1 signed delta math.
    const fn estimate_roc(&self, sequence: u16) -> Result<(u32, u32, u16), SrtpError> {
        let Some(last) = self.last_sequence else {
            return Ok((self.roc, self.roc, sequence));
        };
        let delta = sequence.wrapping_sub(last) as i16;
        if delta > 0 {
            if sequence < last {
                match self.roc.checked_add(1) {
                    Some(wrapped) => Ok((wrapped, wrapped, sequence)),
                    None => Err(SrtpError::IndexExhausted),
                }
            } else {
                Ok((self.roc, self.roc, sequence))
            }
        } else if delta < 0 && sequence > last {
            match self.roc.checked_sub(1) {
                Some(previous) => Ok((previous, self.roc, last)),
                None => Err(SrtpError::IndexExhausted),
            }
        } else {
            Ok((self.roc, self.roc, last))
        }
    }
}

/// SRTCP `AES_CM_128_HMAC_SHA1_80` session context for one media stream.
pub struct SrtcpSession {
    session_key: [u8; 16],
    session_salt: [u8; 14],
    auth_key: [u8; 20],
    next_index: u32,
}

impl Zeroize for SrtcpSession {
    fn zeroize(&mut self) {
        self.session_key.zeroize();
        self.session_salt.zeroize();
        self.auth_key.zeroize();
        self.next_index.zeroize();
    }
}

impl Drop for SrtcpSession {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for SrtcpSession {}

impl fmt::Debug for SrtcpSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SrtcpSession")
            .field("next_index", &self.next_index)
            .finish_non_exhaustive()
    }
}

impl SrtcpSession {
    /// Derives SRTCP session keys from a 16-byte master key and 14-byte salt.
    ///
    /// # Errors
    ///
    /// Returns [`SrtpError::Cipher`] if AES-128-CTR key derivation fails.
    pub fn new(master_key: &[u8; 16], master_salt: &[u8; 14]) -> Result<Self, SrtpError> {
        let mut session_key = [0_u8; 16];
        let mut auth_key = [0_u8; 20];
        let mut session_salt = [0_u8; 14];
        derive_key(
            master_key,
            master_salt,
            LABEL_RTCP_ENCRYPTION,
            &mut session_key,
        )?;
        derive_key(
            master_key,
            master_salt,
            LABEL_RTCP_AUTHENTICATION,
            &mut auth_key,
        )?;
        derive_key(master_key, master_salt, LABEL_RTCP_SALT, &mut session_salt)?;
        Ok(Self {
            session_key,
            session_salt,
            auth_key,
            next_index: 1,
        })
    }

    /// Encrypts an RTCP compound packet and appends the 4-byte E|index and 10-byte tag.
    ///
    /// # Errors
    ///
    /// Returns [`SrtpError::ShortPacket`], [`SrtpError::NotRtcp`],
    /// [`SrtpError::IndexExhausted`] once the 31-bit SRTCP index reaches
    /// `0x8000_0000`, or [`SrtpError::Cipher`].
    pub fn protect(&mut self, packet: &mut Vec<u8>) -> Result<(), SrtpError> {
        if packet.len() < RTCP_FIXED_HEADER_LEN {
            return Err(SrtpError::ShortPacket);
        }
        if packet[0] >> 6 != 2 || !(192..=223).contains(&packet[1]) {
            return Err(SrtpError::NotRtcp);
        }
        if self.next_index > SRTCP_MAX_INDEX {
            return Err(SrtpError::IndexExhausted);
        }
        let index = self.next_index;
        let ssrc = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
        let iv = counter_iv(&self.session_salt, ssrc, u64::from(index));
        aes_128_ctr_xor(&self.session_key, iv, &mut packet[RTCP_FIXED_HEADER_LEN..])?;

        packet.extend_from_slice(&(index | SRTCP_ENCRYPTED_FLAG).to_be_bytes());
        let tag = compute_srtcp_tag(&self.auth_key, packet);
        packet.extend_from_slice(&tag);
        self.next_index += 1;
        Ok(())
    }

    /// Authenticates an inbound SRTCP packet, decrypts it if encrypted, and
    /// strips the 4-byte E|index and 10-byte authentication tag in place.
    ///
    /// # Errors
    ///
    /// Returns [`SrtpError::ShortPacket`], [`SrtpError::NotRtcp`],
    /// [`SrtpError::Authenticate`], or [`SrtpError::Cipher`].
    pub fn unprotect(&mut self, packet: &mut Vec<u8>) -> Result<(), SrtpError> {
        if packet.len() < RTCP_FIXED_HEADER_LEN + SRTCP_TRAILER_LEN {
            return Err(SrtpError::ShortPacket);
        }
        if packet[0] >> 6 != 2 || !(192..=223).contains(&packet[1]) {
            return Err(SrtpError::NotRtcp);
        }
        let auth_end = packet.len() - AUTH_TAG_LEN;
        let expected_tag = compute_srtcp_tag(&self.auth_key, &packet[..auth_end]);
        let received_tag = &packet[auth_end..];
        if !bool::from(received_tag.ct_eq(&expected_tag)) {
            return Err(SrtpError::Authenticate);
        }

        let index_offset = auth_end - SRTCP_INDEX_LEN;
        let index_word = u32::from_be_bytes([
            packet[index_offset],
            packet[index_offset + 1],
            packet[index_offset + 2],
            packet[index_offset + 3],
        ]);
        let encrypted = (index_word & SRTCP_ENCRYPTED_FLAG) != 0;
        let index = index_word & !SRTCP_ENCRYPTED_FLAG;
        if encrypted {
            let ssrc = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
            let iv = counter_iv(&self.session_salt, ssrc, u64::from(index));
            aes_128_ctr_xor(
                &self.session_key,
                iv,
                &mut packet[RTCP_FIXED_HEADER_LEN..index_offset],
            )?;
        }
        packet.truncate(index_offset);
        Ok(())
    }
}

fn rtp_header_len(packet: &[u8]) -> Result<usize, SrtpError> {
    let csrc_count = usize::from(packet[0] & 0x0f);
    let mut length = RTP_FIXED_HEADER_LEN + csrc_count * 4;
    if packet[0] & 0x10 != 0 {
        if packet.len() < length + 4 {
            return Err(SrtpError::ShortPacket);
        }
        let words = usize::from(u16::from_be_bytes([packet[length + 2], packet[length + 3]]));
        length = length
            .checked_add(4 + words * 4)
            .ok_or(SrtpError::ShortPacket)?;
    }
    if packet.len() < length {
        return Err(SrtpError::ShortPacket);
    }
    Ok(length)
}

fn derive_key(
    master_key: &[u8; 16],
    master_salt: &[u8; 14],
    label: u8,
    output: &mut [u8],
) -> Result<(), SrtpError> {
    let mut iv = [0_u8; 16];
    iv[..14].copy_from_slice(master_salt);
    // RFC 3711 section 4.3.1: key_id = label || index_div_kdr (kdr = 0).
    iv[7] ^= label;
    output.fill(0);
    aes_128_ctr_xor(master_key, iv, output)
}

fn counter_iv(salt: &[u8; 14], ssrc: u32, index: u64) -> [u8; 16] {
    let mut iv = [0_u8; 16];
    iv[..14].copy_from_slice(salt);
    for (offset, byte) in ssrc.to_be_bytes().iter().enumerate() {
        iv[4 + offset] ^= byte;
    }
    for (offset, byte) in index.to_be_bytes()[2..].iter().enumerate() {
        iv[8 + offset] ^= byte;
    }
    iv
}

fn aes_128_ctr_xor(key: &[u8; 16], iv: [u8; 16], data: &mut [u8]) -> Result<(), SrtpError> {
    if data.is_empty() {
        return Ok(());
    }
    let unbound = UnboundCipherKey::new(&AES_128, key).map_err(|_| SrtpError::Cipher)?;
    let cipher = EncryptingKey::ctr(unbound).map_err(|_| SrtpError::Cipher)?;
    cipher
        .less_safe_encrypt(data, EncryptionContext::Iv128(FixedLength::from(iv)))
        .map_err(|_| SrtpError::Cipher)?;
    Ok(())
}

fn compute_srtp_tag(auth_key: &[u8; 20], authenticated: &[u8], roc: u32) -> [u8; AUTH_TAG_LEN] {
    let key = HmacKey::new(HMAC_SHA1_FOR_LEGACY_USE_ONLY, auth_key);
    let mut ctx = HmacContext::with_key(&key);
    ctx.update(authenticated);
    ctx.update(&roc.to_be_bytes());
    let digest = ctx.sign();
    let mut tag = [0_u8; AUTH_TAG_LEN];
    tag.copy_from_slice(&digest.as_ref()[..AUTH_TAG_LEN]);
    tag
}

fn compute_srtcp_tag(auth_key: &[u8; 20], authenticated: &[u8]) -> [u8; AUTH_TAG_LEN] {
    let key = HmacKey::new(HMAC_SHA1_FOR_LEGACY_USE_ONLY, auth_key);
    let mut ctx = HmacContext::with_key(&key);
    ctx.update(authenticated);
    let digest = ctx.sign();
    let mut tag = [0_u8; AUTH_TAG_LEN];
    tag.copy_from_slice(&digest.as_ref()[..AUTH_TAG_LEN]);
    tag
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER_KEY: [u8; 16] = [
        0xE1, 0xF9, 0x7A, 0x0D, 0x3E, 0x01, 0x8B, 0xE0, 0xD6, 0x4F, 0xA3, 0x2C, 0x06, 0xDE, 0x41,
        0x39,
    ];
    const MASTER_SALT: [u8; 14] = [
        0x0E, 0xC6, 0x75, 0xAD, 0x49, 0x8A, 0xFE, 0xEB, 0xB6, 0x96, 0x0B, 0x3A, 0xAB, 0xE6,
    ];

    fn make_rtp(sequence: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x80, 0x60];
        out.extend_from_slice(&sequence.to_be_bytes());
        out.extend_from_slice(&0_u32.to_be_bytes());
        out.extend_from_slice(&0xDEAD_BEEF_u32.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn derives_rfc3711_appendix_b2_session_keys() {
        let session = SrtpSession::new(&MASTER_KEY, &MASTER_SALT).unwrap();
        assert_eq!(
            session.session_key,
            [
                0xC6, 0x1E, 0x7A, 0x93, 0x74, 0x4F, 0x39, 0xEE, 0x10, 0x73, 0x4A, 0xFE, 0x3F, 0xF7,
                0xA0, 0x87
            ]
        );
        assert_eq!(
            session.session_salt,
            [
                0x30, 0xCB, 0xBC, 0x08, 0x86, 0x3D, 0x8C, 0x85, 0xD4, 0x9D, 0xB3, 0x4A, 0x9A, 0xE1
            ]
        );
        assert_eq!(
            session.auth_key,
            [
                0xCE, 0xBE, 0x32, 0x1F, 0x6F, 0xF7, 0x71, 0x6B, 0x6F, 0xD4, 0xAB, 0x49, 0xAF, 0x25,
                0x6A, 0x15, 0x6D, 0x38, 0xBA, 0xA4
            ]
        );
    }

    #[test]
    fn matches_libsrtp_srtp_and_srtcp_vectors_and_unprotects_cleanly() {
        let plain_rtp = vec![
            0x80, 0x0f, 0x12, 0x34, 0xde, 0xca, 0xfb, 0xad, 0xca, 0xfe, 0xba, 0xbe, 0xab, 0xab,
            0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab,
        ];
        let expected_rtp = [
            0x80, 0x0f, 0x12, 0x34, 0xde, 0xca, 0xfb, 0xad, 0xca, 0xfe, 0xba, 0xbe, 0x4e, 0x55,
            0xdc, 0x4c, 0xe7, 0x99, 0x78, 0xd8, 0x8c, 0xa4, 0xd2, 0x15, 0x94, 0x9d, 0x24, 0x02,
            0xb7, 0x8d, 0x6a, 0xcc, 0x99, 0xea, 0x17, 0x9b, 0x8d, 0xbb,
        ];
        let mut rtp = plain_rtp.clone();
        SrtpSession::new(&MASTER_KEY, &MASTER_SALT)
            .unwrap()
            .protect(&mut rtp)
            .unwrap();
        assert_eq!(rtp, expected_rtp);

        let mut receiver = SrtpSession::new(&MASTER_KEY, &MASTER_SALT).unwrap();
        let mut tampered = rtp.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(
            receiver.unprotect(&mut tampered),
            Err(SrtpError::Authenticate)
        );
        receiver.unprotect(&mut rtp).unwrap();
        assert_eq!(rtp, plain_rtp);

        let plain_rtcp = vec![
            0x81, 0xc8, 0x00, 0x0b, 0xca, 0xfe, 0xba, 0xbe, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab,
            0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab,
        ];
        let expected_rtcp = [
            0x81, 0xc8, 0x00, 0x0b, 0xca, 0xfe, 0xba, 0xbe, 0x71, 0x28, 0x03, 0x5b, 0xe4, 0x87,
            0xb9, 0xbd, 0xbe, 0xf8, 0x90, 0x41, 0xf9, 0x77, 0xa5, 0xa8, 0x80, 0x00, 0x00, 0x01,
            0x99, 0x3e, 0x08, 0xcd, 0x54, 0xd6, 0xc1, 0x23, 0x07, 0x98,
        ];
        let mut rtcp = plain_rtcp.clone();
        SrtcpSession::new(&MASTER_KEY, &MASTER_SALT)
            .unwrap()
            .protect(&mut rtcp)
            .unwrap();
        assert_eq!(rtcp, expected_rtcp);

        let mut rtcp_rx = SrtcpSession::new(&MASTER_KEY, &MASTER_SALT).unwrap();
        let mut bad_rtcp = rtcp.clone();
        *bad_rtcp.last_mut().unwrap() ^= 0x80;
        assert_eq!(
            rtcp_rx.unprotect(&mut bad_rtcp),
            Err(SrtpError::Authenticate)
        );
        rtcp_rx.unprotect(&mut rtcp).unwrap();
        assert_eq!(rtcp, plain_rtcp);
    }

    #[test]
    fn handles_out_of_order_packets_and_roc_rollover_correctly() {
        let mut tx = SrtpSession::new(&MASTER_KEY, &MASTER_SALT).unwrap();
        let mut rx = SrtpSession::new(&MASTER_KEY, &MASTER_SALT).unwrap();

        let mut p1 = make_rtp(65_534, b"a");
        let mut p2 = make_rtp(65_535, b"b");
        let mut p3 = make_rtp(0, b"c");
        let mut p4 = make_rtp(1, b"d");

        tx.protect(&mut p1).unwrap();
        tx.protect(&mut p2).unwrap();
        tx.protect(&mut p3).unwrap();
        tx.protect(&mut p4).unwrap();
        assert_eq!(tx.roc, 1);

        // Deliver out of order across the 16-bit sequence rollover boundary!
        rx.unprotect(&mut p1).unwrap();
        rx.unprotect(&mut p3).unwrap();
        assert_eq!(rx.roc, 1);
        rx.unprotect(&mut p2).unwrap(); // Late packet from ROC 0!
        assert_eq!(rx.roc, 1);
        rx.unprotect(&mut p4).unwrap();
        assert_eq!(&p2[12..], b"b");
        assert_eq!(&p4[12..], b"d");
    }

    #[test]
    fn refuses_roc_and_srtcp_index_overflow() {
        let mut srtp = SrtpSession::new(&MASTER_KEY, &MASTER_SALT).unwrap();
        srtp.roc = u32::MAX;
        srtp.last_sequence = Some(65_535);
        let mut p = make_rtp(0, b"wrap");
        assert_eq!(srtp.protect(&mut p), Err(SrtpError::IndexExhausted));

        let mut srtcp = SrtcpSession::new(&MASTER_KEY, &MASTER_SALT).unwrap();
        srtcp.next_index = 0x8000_0000;
        let mut rtcp = vec![0x80, 200, 0, 1, 0, 0, 0, 1];
        assert_eq!(srtcp.protect(&mut rtcp), Err(SrtpError::IndexExhausted));
    }
}
