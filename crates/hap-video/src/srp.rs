//! RFC 5054 3072-bit SRP-6a server for HAP Pair Setup.
//!
//! This module implements accessory-side SRP-6a with the RFC 5054 3072-bit
//! safe prime (`srp_3072.bin`), generator `g = 5`, SHA-512, and fixed username
//! `"Pair-Setup"`. All modular arithmetic uses fixed-width zeroized integers
//! with no external big-integer crate.

use sha2::{Digest, Sha512};
use std::{error::Error as StdError, fmt};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const MODULUS_BYTES: &[u8; 384] = include_bytes!("srp_3072.bin");
const LIMBS: usize = 48;
const GENERATOR: u8 = 5;
const USERNAME: &[u8] = b"Pair-Setup";

/// Failure returned by the SRP-6a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SrpError {
    /// The caller supplied an all-zero or degenerate private exponent.
    InvalidPrivateKey,
    /// The controller public key was empty, oversized, or zero modulo `N`.
    InvalidControllerPublicKey,
    /// The computed SRP scrambling parameter `u` was zero.
    InvalidScrambler,
    /// The controller proof `M1` did not match the expected digest.
    ProofMismatch,
}

impl fmt::Display for SrpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPrivateKey => f.write_str("SRP private exponent is zero"),
            Self::InvalidControllerPublicKey => f.write_str("SRP controller public key is invalid"),
            Self::InvalidScrambler => f.write_str("SRP scrambling parameter is zero"),
            Self::ProofMismatch => f.write_str("SRP controller proof does not match"),
        }
    }
}

impl StdError for SrpError {}

/// Verified SRP-6a exchange outputs produced after validating controller `M1`.
pub struct SrpVerified {
    /// Accessory proof `M2` sent in Pair Setup M4.
    pub proof: [u8; 64],
    /// Derived 64-byte SRP session key `K = SHA-512(PAD(S))`.
    pub session_key: Zeroizing<[u8; 64]>,
}

/// Accessory-side RFC 5054 3072-bit SRP-6a server state.
pub struct SrpServer {
    ctx: MontCtx,
    salt: [u8; 16],
    verifier: Big3072,
    private_bytes: [u8; 32],
    public: Big3072,
}

impl Zeroize for SrpServer {
    fn zeroize(&mut self) {
        self.salt.zeroize();
        self.verifier.zeroize();
        self.private_bytes.zeroize();
        self.public.zeroize();
    }
}

impl Drop for SrpServer {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for SrpServer {}

impl SrpServer {
    /// Creates an SRP-6a server from a setup code, 16-byte salt, and 32-byte
    /// private exponent `b`.
    ///
    /// # Errors
    ///
    /// Returns [`SrpError::InvalidPrivateKey`] if `private_bytes` is all zeros
    /// or yields a zero public key modulo `N`.
    pub fn new(password: &[u8], salt: [u8; 16], private_bytes: [u8; 32]) -> Result<Self, SrpError> {
        if bool::from(private_bytes.ct_eq(&[0_u8; 32])) {
            return Err(SrpError::InvalidPrivateKey);
        }
        let ctx = MontCtx::new(Big3072::from_be_bytes(MODULUS_BYTES));
        let generator = Big3072::from_u64(u64::from(GENERATOR));
        let x_bytes = compute_x(&salt, password);
        let verifier = ctx.mod_pow(&generator, &*x_bytes);
        let multiplier = compute_multiplier(&ctx.modulus);
        let kv = ctx.mod_mul(&multiplier, &verifier);
        let gb = ctx.mod_pow(&generator, &private_bytes);
        let public = ctx.add_mod(&kv, &gb);
        if public.is_zero() {
            return Err(SrpError::InvalidPrivateKey);
        }
        Ok(Self {
            ctx,
            salt,
            verifier,
            private_bytes,
            public,
        })
    }

    /// Returns the 16-byte SRP salt sent in Pair Setup M2.
    pub const fn salt(&self) -> &[u8; 16] {
        &self.salt
    }

    /// Returns the 384-byte padded accessory SRP public key `B`.
    pub fn public_key(&self) -> [u8; 384] {
        self.public.to_be_bytes()
    }

    /// Verifies controller public key `A` and proof `M1`, returning `M2` and `K`.
    ///
    /// # Errors
    ///
    /// Returns [`SrpError::InvalidControllerPublicKey`] if `A` is empty,
    /// longer than 384 bytes, or `0 mod N`; [`SrpError::InvalidScrambler`] if
    /// `u == 0`; or [`SrpError::ProofMismatch`] if `M1` fails constant-time
    /// verification.
    pub fn verify(
        &self,
        controller_public_bytes: &[u8],
        controller_proof: &[u8],
    ) -> Result<SrpVerified, SrpError> {
        if controller_public_bytes.is_empty() || controller_public_bytes.len() > MODULUS_BYTES.len()
        {
            return Err(SrpError::InvalidControllerPublicKey);
        }
        let raw_a = Big3072::from_be_bytes(controller_public_bytes);
        let controller_public = self.ctx.reduce_once(&raw_a);
        if controller_public.is_zero() {
            return Err(SrpError::InvalidControllerPublicKey);
        }
        let a_padded = controller_public.to_be_bytes();
        let b_padded = self.public.to_be_bytes();
        let scrambler = compute_scrambler(&a_padded, &b_padded);
        if bool::from(scrambler.ct_eq(&[0_u8; 64])) {
            return Err(SrpError::InvalidScrambler);
        }

        let verifier_power = self.ctx.mod_pow(&self.verifier, &scrambler);
        let premaster_base = self.ctx.mod_mul(&controller_public, &verifier_power);
        let premaster = Zeroizing::new(self.ctx.mod_pow(&premaster_base, &self.private_bytes));
        let padded_premaster = Zeroizing::new(premaster.to_be_bytes());
        let session_key = Zeroizing::new(sha512_array(&*padded_premaster));

        let expected = proof_m1(&self.salt, &a_padded, &b_padded, &session_key);
        if controller_proof.len() != expected.len()
            || !bool::from(controller_proof.ct_eq(&expected))
        {
            return Err(SrpError::ProofMismatch);
        }

        let proof = proof_m2(&a_padded, controller_proof, &session_key);
        Ok(SrpVerified { proof, session_key })
    }
}

fn sha512_array(bytes: &[u8]) -> [u8; 64] {
    let digest = Sha512::digest(bytes);
    let mut out = [0_u8; 64];
    out.copy_from_slice(&digest);
    out
}

fn compute_x(salt: &[u8; 16], password: &[u8]) -> Zeroizing<[u8; 64]> {
    let mut identity = Sha512::new();
    identity.update(USERNAME);
    identity.update(b":");
    identity.update(password);
    let mut id_digest = Zeroizing::new([0_u8; 64]);
    id_digest.copy_from_slice(&identity.finalize());

    let mut private = Sha512::new();
    private.update(salt);
    private.update(*id_digest);
    let mut x = Zeroizing::new([0_u8; 64]);
    x.copy_from_slice(&private.finalize());
    x
}

fn compute_multiplier(modulus: &Big3072) -> Big3072 {
    let mut padded_g = [0_u8; 384];
    padded_g[383] = GENERATOR;
    let mut hash = Sha512::new();
    hash.update(modulus.to_be_bytes());
    hash.update(padded_g);
    Big3072::from_be_bytes(&hash.finalize())
}

fn compute_scrambler(a_padded: &[u8; 384], b_padded: &[u8; 384]) -> [u8; 64] {
    let mut hash = Sha512::new();
    hash.update(a_padded);
    hash.update(b_padded);
    let digest = hash.finalize();
    let mut out = [0_u8; 64];
    out.copy_from_slice(&digest);
    out
}

fn proof_m1(
    salt: &[u8; 16],
    a_padded: &[u8; 384],
    b_padded: &[u8; 384],
    session_key: &[u8; 64],
) -> [u8; 64] {
    let modulus_hash = Sha512::digest(MODULUS_BYTES);
    let generator_hash = Sha512::digest([GENERATOR]);
    let mut xor_hash = [0_u8; 64];
    for (slot, (left, right)) in xor_hash
        .iter_mut()
        .zip(modulus_hash.iter().zip(generator_hash.iter()))
    {
        *slot = left ^ right;
    }
    let username_hash = Sha512::digest(USERNAME);
    let mut proof = Sha512::new();
    proof.update(xor_hash);
    proof.update(username_hash);
    proof.update(salt);
    proof.update(a_padded);
    proof.update(b_padded);
    proof.update(session_key);
    let digest = proof.finalize();
    let mut out = [0_u8; 64];
    out.copy_from_slice(&digest);
    out
}

fn proof_m2(a_padded: &[u8; 384], controller_proof: &[u8], session_key: &[u8; 64]) -> [u8; 64] {
    let mut proof = Sha512::new();
    proof.update(a_padded);
    proof.update(controller_proof);
    proof.update(session_key);
    let digest = proof.finalize();
    let mut out = [0_u8; 64];
    out.copy_from_slice(&digest);
    out
}

/// Fixed-width 3072-bit unsigned integer stored in little-endian 64-bit limbs.
#[derive(Clone, PartialEq, Eq)]
struct Big3072([u64; LIMBS]);

impl Zeroize for Big3072 {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl Big3072 {
    const ZERO: Self = Self([0; LIMBS]);

    const fn from_u64(value: u64) -> Self {
        let mut limbs = [0_u64; LIMBS];
        limbs[0] = value;
        Self(limbs)
    }

    fn from_be_bytes(bytes: &[u8]) -> Self {
        assert!(
            bytes.len() <= LIMBS * 8,
            "Big3072 input exceeds 384 bytes: got {}",
            bytes.len()
        );
        let mut padded = [0_u8; LIMBS * 8];
        let start = padded.len() - bytes.len();
        padded[start..].copy_from_slice(bytes);
        let mut limbs = [0_u64; LIMBS];
        for (i, limb) in limbs.iter_mut().enumerate() {
            let byte_offset = (LIMBS - 1 - i) * 8;
            let chunk: [u8; 8] = padded[byte_offset..byte_offset + 8]
                .try_into()
                .expect("8-byte chunk within 384-byte buffer");
            *limb = u64::from_be_bytes(chunk);
        }
        padded.zeroize();
        Self(limbs)
    }

    fn to_be_bytes(&self) -> [u8; 384] {
        let mut out = [0_u8; 384];
        for (i, limb) in self.0.iter().enumerate() {
            let byte_offset = (LIMBS - 1 - i) * 8;
            out[byte_offset..byte_offset + 8].copy_from_slice(&limb.to_be_bytes());
        }
        out
    }

    fn is_zero(&self) -> bool {
        self.0.iter().all(|&limb| limb == 0)
    }

    fn ge(&self, other: &Self) -> bool {
        for i in (0..LIMBS).rev() {
            if self.0[i] != other.0[i] {
                return self.0[i] > other.0[i];
            }
        }
        true
    }

    fn add_with_carry(&self, other: &Self) -> (Self, bool) {
        let mut out = [0_u64; LIMBS];
        let mut carry = 0_u128;
        for (slot, (&lhs, &rhs)) in out.iter_mut().zip(self.0.iter().zip(other.0.iter())) {
            let sum = u128::from(lhs) + u128::from(rhs) + carry;
            *slot = sum as u64;
            carry = sum >> 64;
        }
        (Self(out), carry != 0)
    }

    fn sub_with_borrow(&self, other: &Self) -> (Self, bool) {
        let mut out = [0_u64; LIMBS];
        let mut borrow = 0_u64;
        for (slot, (&lhs, &rhs)) in out.iter_mut().zip(self.0.iter().zip(other.0.iter())) {
            let (diff1, b1) = lhs.overflowing_sub(rhs);
            let (diff2, b2) = diff1.overflowing_sub(borrow);
            *slot = diff2;
            borrow = u64::from(b1 || b2);
        }
        (Self(out), borrow != 0)
    }
}

/// Montgomery arithmetic context for an odd 3072-bit modulus with top bit set.
struct MontCtx {
    modulus: Big3072,
    n0_inv: u64,
    r1: Big3072,
    r2: Big3072,
}

impl MontCtx {
    fn new(modulus: Big3072) -> Self {
        assert!(modulus.0[0] & 1 == 1, "Montgomery modulus must be odd");
        assert!(
            modulus.0[LIMBS - 1] >> 63 == 1,
            "RFC 5054 3072-bit modulus must have its top bit set"
        );
        let n0_inv = mont_neg_inv(modulus.0[0]);
        // Because 2^3071 < N < 2^3072, R mod N = 2^3072 - N.
        let (r1, _) = Big3072::ZERO.sub_with_borrow(&modulus);
        let mut ctx = Self {
            modulus,
            n0_inv,
            r1: r1.clone(),
            r2: Big3072::ZERO,
        };
        let mut r2 = r1;
        for _ in 0..(LIMBS * 64) {
            r2 = ctx.add_mod(&r2, &r2);
        }
        ctx.r2 = r2;
        ctx
    }

    /// Reduces any 3072-bit value modulo `N`. Valid because `2^3072 < 2 * N`.
    fn reduce_once(&self, value: &Big3072) -> Big3072 {
        if value.ge(&self.modulus) {
            value.sub_with_borrow(&self.modulus).0
        } else {
            value.clone()
        }
    }

    fn add_mod(&self, a: &Big3072, b: &Big3072) -> Big3072 {
        let (sum, carry) = a.add_with_carry(b);
        if carry || sum.ge(&self.modulus) {
            sum.sub_with_borrow(&self.modulus).0
        } else {
            sum
        }
    }

    /// Computes `a * b * R^-1 mod N` via CIOS Montgomery multiplication.
    fn mont_mul(&self, a: &Big3072, b: &Big3072) -> Big3072 {
        let mut t = [0_u64; LIMBS + 2];
        for &limb in &a.0 {
            let ai = u128::from(limb);
            let mut carry = 0_u128;
            for (slot, &b_limb) in t[..LIMBS].iter_mut().zip(&b.0) {
                let prod = u128::from(*slot) + ai * u128::from(b_limb) + carry;
                *slot = prod as u64;
                carry = prod >> 64;
            }
            let sum = u128::from(t[LIMBS]) + carry;
            t[LIMBS] = sum as u64;
            t[LIMBS + 1] = (sum >> 64) as u64;

            let m = t[0].wrapping_mul(self.n0_inv);
            let m_wide = u128::from(m);
            let mut red_carry = (u128::from(t[0]) + m_wide * u128::from(self.modulus.0[0])) >> 64;
            for j in 1..LIMBS {
                let prod = u128::from(t[j]) + m_wide * u128::from(self.modulus.0[j]) + red_carry;
                t[j - 1] = prod as u64;
                red_carry = prod >> 64;
            }
            let hi = u128::from(t[LIMBS]) + red_carry;
            t[LIMBS - 1] = hi as u64;
            t[LIMBS] = t[LIMBS + 1] + (hi >> 64) as u64;
            t[LIMBS + 1] = 0;
        }

        let mut result = Big3072([0_u64; LIMBS]);
        result.0.copy_from_slice(&t[..LIMBS]);
        let overflow = t[LIMBS] != 0;
        t.zeroize();
        if overflow || result.ge(&self.modulus) {
            result.sub_with_borrow(&self.modulus).0
        } else {
            result
        }
    }

    fn mod_mul(&self, a: &Big3072, b: &Big3072) -> Big3072 {
        let a_m = self.mont_mul(a, &self.r2);
        let b_m = self.mont_mul(b, &self.r2);
        let prod_m = self.mont_mul(&a_m, &b_m);
        self.mont_mul(&prod_m, &Big3072::from_u64(1))
    }

    fn mod_pow(&self, base: &Big3072, exp_be: &[u8]) -> Big3072 {
        let base_m = self.mont_mul(&self.reduce_once(base), &self.r2);
        let mut acc = self.r1.clone();
        for &byte in exp_be {
            for bit in (0..8).rev() {
                acc = self.mont_mul(&acc, &acc);
                if (byte >> bit) & 1 == 1 {
                    acc = self.mont_mul(&acc, &base_m);
                }
            }
        }
        self.mont_mul(&acc, &Big3072::from_u64(1))
    }
}

const fn mont_neg_inv(n0: u64) -> u64 {
    let mut inv = 1_u64;
    let mut step = 0;
    while step < 6 {
        inv = inv.wrapping_mul(2_u64.wrapping_sub(n0.wrapping_mul(inv)));
        step += 1;
    }
    inv.wrapping_neg()
}

#[cfg(test)]
pub(crate) fn test_controller_exchange(
    password: &[u8],
    salt: &[u8; 16],
    private: &[u8],
    accessory_public_bytes: &[u8],
) -> ([u8; 384], [u8; 64], [u8; 64]) {
    let ctx = MontCtx::new(Big3072::from_be_bytes(MODULUS_BYTES));
    let generator = Big3072::from_u64(u64::from(GENERATOR));
    let controller_public = ctx.mod_pow(&generator, private);
    let accessory_public = ctx.reduce_once(&Big3072::from_be_bytes(accessory_public_bytes));
    let a_padded = controller_public.to_be_bytes();
    let b_padded = accessory_public.to_be_bytes();

    let multiplier = compute_multiplier(&ctx.modulus);
    let x_bytes = compute_x(salt, password);
    let scrambler = compute_scrambler(&a_padded, &b_padded);
    let gx = ctx.mod_pow(&generator, &*x_bytes);
    let kgx = ctx.mod_mul(&multiplier, &gx);
    let base = sub_mod(&ctx, &accessory_public, &kgx);

    // Compute a + u * x in plain big-endian bytes (max 129 bytes).
    let exponent = add_mul_be(private, &scrambler, &*x_bytes);
    let premaster = ctx.mod_pow(&base, &exponent);
    let session_key = sha512_array(&premaster.to_be_bytes());
    let proof = proof_m1(salt, &a_padded, &b_padded, &session_key);
    (a_padded, proof, session_key)
}

#[cfg(test)]
pub(crate) fn test_accessory_proof(
    controller_public: &[u8; 384],
    controller_proof: &[u8; 64],
    session_key: &[u8; 64],
) -> [u8; 64] {
    proof_m2(controller_public, controller_proof, session_key)
}

#[cfg(test)]
fn sub_mod(ctx: &MontCtx, a: &Big3072, b: &Big3072) -> Big3072 {
    if a.ge(b) {
        a.sub_with_borrow(b).0
    } else {
        let (diff, _) = b.sub_with_borrow(a);
        ctx.modulus.sub_with_borrow(&diff).0
    }
}

#[cfg(test)]
fn add_mul_be(a_be: &[u8], u_be: &[u8], x_be: &[u8]) -> Vec<u8> {
    let mut acc = vec![0_u8; u_be.len() + x_be.len() + 1];
    for (i, &ub) in u_be.iter().rev().enumerate() {
        let mut carry = 0_u16;
        for (j, &xb) in x_be.iter().rev().enumerate() {
            let idx = acc.len() - 1 - (i + j);
            let val = u16::from(acc[idx]) + u16::from(ub) * u16::from(xb) + carry;
            acc[idx] = val as u8;
            carry = val >> 8;
        }
        let mut pos = acc.len() - 1 - (i + x_be.len());
        while carry > 0 {
            let val = u16::from(acc[pos]) + carry;
            acc[pos] = val as u8;
            carry = val >> 8;
            if pos == 0 {
                break;
            }
            pos -= 1;
        }
    }
    let mut carry = 0_u16;
    for (i, &ab) in a_be.iter().rev().enumerate() {
        let idx = acc.len() - 1 - i;
        let val = u16::from(acc[idx]) + u16::from(ab) + carry;
        acc[idx] = val as u8;
        carry = val >> 8;
    }
    let mut pos = acc.len() - 1 - a_be.len();
    while carry > 0 {
        let val = u16::from(acc[pos]) + carry;
        acc[pos] = val as u8;
        carry = val >> 8;
        if pos == 0 {
            break;
        }
        pos -= 1;
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_and_controller_agree_on_session_and_proofs() {
        let server = SrpServer::new(b"031-45-154", [0x11; 16], [0x5a; 32]).unwrap();
        let (controller_public, controller_proof, expected_key) = test_controller_exchange(
            b"031-45-154",
            server.salt(),
            &[0x37; 32],
            &server.public_key(),
        );
        let verified = server
            .verify(&controller_public, &controller_proof)
            .unwrap();

        assert_eq!(*verified.session_key, expected_key);
        assert_eq!(
            verified.proof,
            test_accessory_proof(&controller_public, &controller_proof, &expected_key)
        );
    }

    #[test]
    fn wrong_setup_code_rejects_proof() {
        let server = SrpServer::new(b"031-45-154", [0x11; 16], [0x5a; 32]).unwrap();
        let (controller_public, controller_proof, _) = test_controller_exchange(
            b"999-99-999",
            server.salt(),
            &[0x37; 32],
            &server.public_key(),
        );

        assert_eq!(
            server.verify(&controller_public, &controller_proof).err(),
            Some(SrpError::ProofMismatch)
        );
    }

    #[test]
    fn rejects_zero_private_key_and_zero_mod_n_controller_public() {
        assert_eq!(
            SrpServer::new(b"031-45-154", [0x11; 16], [0; 32]).err(),
            Some(SrpError::InvalidPrivateKey)
        );
        let server = SrpServer::new(b"031-45-154", [0x11; 16], [0x5a; 32]).unwrap();
        assert_eq!(
            server.verify(&[0], &[0; 64]).err(),
            Some(SrpError::InvalidControllerPublicKey)
        );
        assert_eq!(
            server.verify(MODULUS_BYTES, &[0; 64]).err(),
            Some(SrpError::InvalidControllerPublicKey)
        );
        assert_eq!(
            server.verify(&[], &[0; 64]).err(),
            Some(SrpError::InvalidControllerPublicKey)
        );
        assert_eq!(
            server.verify(&[1; 385], &[0; 64]).err(),
            Some(SrpError::InvalidControllerPublicKey)
        );
    }
}
