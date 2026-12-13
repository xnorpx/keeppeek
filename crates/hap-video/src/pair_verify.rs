//! Accessory-side HAP Pair Verify M1-M4 state machine.
//!
//! This module establishes encrypted HAP session keys using X25519 key
//! agreement and Ed25519 signatures backed by `aws-lc-rs`. Authentication
//! failures during M3 emit a HAP M4 TLV8 `ERROR_AUTHENTICATION` response
//! instead of forcing the caller to drop the TCP connection.

use crate::{
    crypto,
    record::SessionKeys,
    tlv8::{Tlv8Map, Tlv8Writer},
};
use std::{collections::VecDeque, error::Error as StdError, fmt};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

const IDENTIFIER: u8 = 0x01;
const PUBLIC_KEY: u8 = 0x03;
const ENCRYPTED_DATA: u8 = 0x05;
const STATE: u8 = 0x06;
const ERROR: u8 = 0x07;
const SIGNATURE: u8 = 0x0a;

const STATE_M1: u8 = 1;
const STATE_M2: u8 = 2;
const STATE_M3: u8 = 3;
const STATE_M4: u8 = 4;

const ERROR_UNKNOWN: u8 = 0x01;
const ERROR_AUTHENTICATION: u8 = 0x02;

const PAIR_VERIFY_SALT: &[u8] = b"Pair-Verify-Encrypt-Salt";
const PAIR_VERIFY_INFO: &[u8] = b"Pair-Verify-Encrypt-Info";
const NONCE_M2: &[u8; 8] = b"PV-Msg02";
const NONCE_M3: &[u8; 8] = b"PV-Msg03";
const MAX_IDENTIFIER_BYTES: usize = 256;
const MAX_PAIR_VERIFY_BYTES: usize = 16 * 1024;
const MAX_TLV_ITEMS: usize = 32;

/// Long-term identity presented by the HomeKit accessory.
#[derive(Clone)]
pub struct AccessoryIdentity {
    identifier: Vec<u8>,
    signing_seed: [u8; 32],
    public_key: [u8; 32],
}

impl Zeroize for AccessoryIdentity {
    fn zeroize(&mut self) {
        self.identifier.zeroize();
        self.signing_seed.zeroize();
        self.public_key.zeroize();
    }
}

impl Drop for AccessoryIdentity {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for AccessoryIdentity {}

impl AccessoryIdentity {
    /// Creates an identity from a persistent pairing identifier and Ed25519 seed.
    ///
    /// # Errors
    ///
    /// Returns [`PairVerifyError::InvalidIdentifierLength`] if `identifier` is
    /// empty or longer than 256 bytes, or [`PairVerifyError::InvalidPublicKey`]
    /// if the Ed25519 seed is rejected.
    pub fn new(identifier: Vec<u8>, signing_seed: [u8; 32]) -> Result<Self, PairVerifyError> {
        validate_identifier(&identifier)?;
        let public_key = crypto::ed25519_public_key(&signing_seed)
            .map_err(|_| PairVerifyError::InvalidPublicKey)?;
        Ok(Self {
            identifier,
            signing_seed,
            public_key,
        })
    }

    /// Returns the accessory persistent pairing identifier.
    pub fn identifier(&self) -> &[u8] {
        &self.identifier
    }

    /// Returns the accessory Ed25519 long-term public key.
    pub const fn public_key(&self) -> [u8; 32] {
        self.public_key
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Result<[u8; 64], crypto::CryptoError> {
        crypto::ed25519_sign(&self.signing_seed, message)
    }
}

impl fmt::Debug for AccessoryIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AccessoryIdentity")
            .field("identifier", &String::from_utf8_lossy(&self.identifier))
            .finish_non_exhaustive()
    }
}

/// Controller identity loaded after a pairing lookup action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControllerPairing {
    /// Persistent controller pairing identifier.
    pub identifier: Vec<u8>,
    /// Controller Ed25519 long-term public key.
    pub public_key: [u8; 32],
    /// Whether this controller can administer pairings.
    pub administrator: bool,
}

/// Current progress of one Pair Verify exchange.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairVerifyState {
    /// Waiting for controller M1.
    AwaitingM1,
    /// Accessory M2 was emitted; waiting for controller M3.
    AwaitingM3,
    /// M3 was decrypted; persistent pairing data is needed.
    AwaitingPairing,
    /// Exchange ended successfully or with a TLV8 error response.
    Complete,
}

/// Input applied to [`PairVerify`].
#[derive(Debug)]
pub enum PairVerifyInput<'a> {
    /// Controller M1 or M3 TLV8 message.
    Message(&'a [u8]),
    /// Result of loading the controller requested by
    /// [`PairVerifyOutput::PairingRequired`].
    Pairing(Option<&'a ControllerPairing>),
}

/// Output produced by [`PairVerify::poll_output`].
pub enum PairVerifyOutput {
    /// No output remains; the caller may wait for another input.
    Idle,
    /// Plaintext Pair Verify response to send on the HAP connection.
    Response(Vec<u8>),
    /// Persistent pairing data is required to authenticate M3.
    PairingRequired {
        /// Controller identifier decrypted from M3.
        identifier: Vec<u8>,
    },
    /// Send plaintext M4 before switching the connection to these keys.
    Verified {
        /// Plaintext M4 response.
        response: Vec<u8>,
        /// Directional encrypted-control keys.
        session_keys: SessionKeys,
        /// Authenticated controller metadata.
        controller: ControllerPairing,
    },
}

impl fmt::Debug for PairVerifyOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Idle => f.write_str("Idle"),
            Self::Response(response) => f
                .debug_tuple("Response")
                .field(&format_args!("{} bytes", response.len()))
                .finish(),
            Self::PairingRequired { identifier } => f
                .debug_struct("PairingRequired")
                .field("identifier", &String::from_utf8_lossy(identifier))
                .finish(),
            Self::Verified { controller, .. } => f
                .debug_struct("Verified")
                .field("controller", controller)
                .finish_non_exhaustive(),
        }
    }
}

struct SessionCrypto {
    controller_ephemeral_public: [u8; 32],
    accessory_ephemeral_public: [u8; 32],
    shared_secret: [u8; 32],
    pair_verify_key: [u8; 32],
}

impl Zeroize for SessionCrypto {
    fn zeroize(&mut self) {
        self.controller_ephemeral_public.zeroize();
        self.accessory_ephemeral_public.zeroize();
        self.shared_secret.zeroize();
        self.pair_verify_key.zeroize();
    }
}

impl Drop for SessionCrypto {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for SessionCrypto {}

struct PendingPairing {
    identifier: Vec<u8>,
    signature: [u8; 64],
}

impl Zeroize for PendingPairing {
    fn zeroize(&mut self) {
        self.identifier.zeroize();
        self.signature.zeroize();
    }
}

impl Drop for PendingPairing {
    fn drop(&mut self) {
        self.zeroize();
    }
}

impl ZeroizeOnDrop for PendingPairing {}

/// Accessory-side Pair Verify M1-M4 state machine.
pub struct PairVerify<'a> {
    identity: &'a AccessoryIdentity,
    ephemeral_secret: Option<Zeroizing<[u8; 32]>>,
    state: PairVerifyState,
    crypto: Option<SessionCrypto>,
    pending_pairing: Option<PendingPairing>,
    outputs: VecDeque<PairVerifyOutput>,
}

impl<'a> PairVerify<'a> {
    /// Creates an exchange with caller-generated X25519 ephemeral secret bytes.
    pub fn new(identity: &'a AccessoryIdentity, ephemeral_secret: [u8; 32]) -> Self {
        Self {
            identity,
            ephemeral_secret: Some(Zeroizing::new(ephemeral_secret)),
            state: PairVerifyState::AwaitingM1,
            crypto: None,
            pending_pairing: None,
            outputs: VecDeque::new(),
        }
    }

    /// Returns the current exchange state.
    pub const fn state(&self) -> PairVerifyState {
        self.state
    }

    /// Applies one controller message or pairing lookup result.
    ///
    /// M3 decryption, sub-TLV, lookup, and signature failures emit a HAP M4
    /// TLV8 `ERROR_AUTHENTICATION` (`0x02`) response instead of returning an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns [`PairVerifyError::OutputNotDrained`] if unread outputs exist,
    /// [`PairVerifyError::MessageTooLarge`] if the input exceeds 16 KiB, or
    /// [`PairVerifyError::PairingNotExpected`] on an unexpected lookup event.
    pub fn handle_input(&mut self, input: PairVerifyInput<'_>) -> Result<(), PairVerifyError> {
        if !self.outputs.is_empty() {
            return Err(PairVerifyError::OutputNotDrained);
        }
        match input {
            PairVerifyInput::Message(message) => self.handle_message(message),
            PairVerifyInput::Pairing(pairing) => self.handle_pairing(pairing),
        }
    }

    /// Polls one output until [`PairVerifyOutput::Idle`] is returned.
    pub fn poll_output(&mut self) -> PairVerifyOutput {
        self.outputs.pop_front().unwrap_or(PairVerifyOutput::Idle)
    }

    fn handle_message(&mut self, message: &[u8]) -> Result<(), PairVerifyError> {
        if message.len() > MAX_PAIR_VERIFY_BYTES {
            return Err(PairVerifyError::MessageTooLarge(message.len()));
        }
        let error_state = match self.state {
            PairVerifyState::AwaitingM1 => STATE_M2,
            PairVerifyState::AwaitingM3
            | PairVerifyState::AwaitingPairing
            | PairVerifyState::Complete => STATE_M4,
        };
        let Ok(map) = Tlv8Map::parse_bounded(message, MAX_PAIR_VERIFY_BYTES, MAX_TLV_ITEMS) else {
            self.fail_protocol(error_state, ERROR_UNKNOWN);
            return Ok(());
        };
        let Ok(Some(message_state)) = map.get_u8(STATE) else {
            self.fail_protocol(error_state, ERROR_UNKNOWN);
            return Ok(());
        };
        match (self.state, message_state) {
            (PairVerifyState::AwaitingM1, STATE_M1) => self.handle_m1(&map),
            (PairVerifyState::AwaitingM3, STATE_M3) => self.handle_m3(&map),
            _ => {
                self.fail_protocol(error_state, ERROR_UNKNOWN);
                Ok(())
            }
        }
    }

    fn handle_m1(&mut self, map: &Tlv8Map) -> Result<(), PairVerifyError> {
        let Some(controller_ephemeral_public): Option<[u8; 32]> = map
            .get_unique(PUBLIC_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| bytes.try_into().ok())
        else {
            self.fail_protocol(STATE_M2, ERROR_UNKNOWN);
            return Ok(());
        };
        let ephemeral_secret = self
            .ephemeral_secret
            .take()
            .ok_or(PairVerifyError::MissingEphemeralSecret)?;
        let accessory_ephemeral_public = crypto::x25519_public_key(&ephemeral_secret)
            .map_err(|_| PairVerifyError::InvalidPublicKey)?;
        let Ok(shared_secret) =
            crypto::x25519_diffie_hellman(&ephemeral_secret, &controller_ephemeral_public)
        else {
            self.fail_protocol(STATE_M2, ERROR_AUTHENTICATION);
            return Ok(());
        };
        let pair_verify_key = derive_pair_verify_key(&shared_secret)?;

        let mut signed = Vec::with_capacity(
            accessory_ephemeral_public.len()
                + self.identity.identifier().len()
                + controller_ephemeral_public.len(),
        );
        signed.extend_from_slice(&accessory_ephemeral_public);
        signed.extend_from_slice(self.identity.identifier());
        signed.extend_from_slice(&controller_ephemeral_public);
        let signature = self
            .identity
            .sign(&signed)
            .map_err(|_| PairVerifyError::Encrypt)?;

        let mut sub_tlv = Zeroizing::new(Vec::new());
        let mut sub_writer = Tlv8Writer::new(&mut sub_tlv);
        sub_writer.push(IDENTIFIER, self.identity.identifier());
        sub_writer.push(SIGNATURE, &signature);
        let encrypted = seal(&pair_verify_key, NONCE_M2, &sub_tlv)?;

        let mut response = Vec::new();
        let mut writer = Tlv8Writer::new(&mut response);
        writer.push_u8(STATE, STATE_M2);
        writer.push(PUBLIC_KEY, &accessory_ephemeral_public);
        writer.push(ENCRYPTED_DATA, &encrypted);

        self.crypto = Some(SessionCrypto {
            controller_ephemeral_public,
            accessory_ephemeral_public,
            shared_secret: *shared_secret,
            pair_verify_key: *pair_verify_key,
        });
        self.state = PairVerifyState::AwaitingM3;
        self.outputs.push_back(PairVerifyOutput::Response(response));
        Ok(())
    }

    fn handle_m3(&mut self, map: &Tlv8Map) -> Result<(), PairVerifyError> {
        let Ok(Some(encrypted)) = map.get_unique(ENCRYPTED_DATA) else {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        };
        let crypto = self
            .crypto
            .as_ref()
            .ok_or(PairVerifyError::MissingSessionCrypto)?;
        let Ok(plaintext) = open(&crypto.pair_verify_key, NONCE_M3, encrypted) else {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        };
        let Ok(sub_tlv) = Tlv8Map::parse_bounded(&plaintext, MAX_PAIR_VERIFY_BYTES, MAX_TLV_ITEMS)
        else {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        };
        let Some(identifier) = sub_tlv
            .get_unique(IDENTIFIER)
            .ok()
            .flatten()
            .filter(|id| !id.is_empty() && id.len() <= MAX_IDENTIFIER_BYTES)
        else {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        };
        let Some(signature): Option<[u8; 64]> = sub_tlv
            .get_unique(SIGNATURE)
            .ok()
            .flatten()
            .and_then(|bytes| bytes.try_into().ok())
        else {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        };

        let identifier = identifier.to_vec();
        self.pending_pairing = Some(PendingPairing {
            identifier: identifier.clone(),
            signature,
        });
        self.state = PairVerifyState::AwaitingPairing;
        self.outputs
            .push_back(PairVerifyOutput::PairingRequired { identifier });
        Ok(())
    }

    fn handle_pairing(
        &mut self,
        pairing: Option<&ControllerPairing>,
    ) -> Result<(), PairVerifyError> {
        if self.state != PairVerifyState::AwaitingPairing {
            return Err(PairVerifyError::PairingNotExpected(self.state));
        }
        let pending = self
            .pending_pairing
            .take()
            .ok_or(PairVerifyError::MissingPendingPairing)?;
        let Some(pairing) = pairing.filter(|candidate| candidate.identifier == pending.identifier)
        else {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        };
        if validate_identifier(&pairing.identifier).is_err() {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        }
        let crypto = self
            .crypto
            .take()
            .ok_or(PairVerifyError::MissingSessionCrypto)?;

        let mut signed = Vec::with_capacity(
            crypto.controller_ephemeral_public.len()
                + pairing.identifier.len()
                + crypto.accessory_ephemeral_public.len(),
        );
        signed.extend_from_slice(&crypto.controller_ephemeral_public);
        signed.extend_from_slice(&pairing.identifier);
        signed.extend_from_slice(&crypto.accessory_ephemeral_public);
        if crypto::ed25519_verify(&pairing.public_key, &signed, &pending.signature).is_err() {
            self.fail_protocol(STATE_M4, ERROR_AUTHENTICATION);
            return Ok(());
        }

        let session_keys = SessionKeys::derive(&crypto.shared_secret)
            .map_err(|_| PairVerifyError::KeyDerivation)?;
        let response = state_response(STATE_M4);
        self.state = PairVerifyState::Complete;
        self.outputs.push_back(PairVerifyOutput::Verified {
            response,
            session_keys,
            controller: pairing.clone(),
        });
        Ok(())
    }

    fn fail_protocol(&mut self, response_state: u8, error: u8) {
        let mut response = Vec::new();
        let mut writer = Tlv8Writer::new(&mut response);
        writer.push_u8(STATE, response_state);
        writer.push_u8(ERROR, error);
        self.ephemeral_secret = None;
        self.crypto = None;
        self.pending_pairing = None;
        self.state = PairVerifyState::Complete;
        self.outputs.push_back(PairVerifyOutput::Response(response));
    }
}

/// Pair Verify caller or internal cryptographic failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairVerifyError {
    /// Caller supplied input before draining previous outputs.
    OutputNotDrained,
    /// Input message exceeded the 16 KiB Pair Verify bound.
    MessageTooLarge(usize),
    /// Accessory or controller pairing identifier length was invalid.
    InvalidIdentifierLength(usize),
    /// Caller supplied a pairing lookup outside `AwaitingPairing`.
    PairingNotExpected(PairVerifyState),
    /// Ephemeral secret was already consumed.
    MissingEphemeralSecret,
    /// Session cryptographic context was missing.
    MissingSessionCrypto,
    /// Pending pairing lookup state was missing.
    MissingPendingPairing,
    /// Local identity or ephemeral key was invalid.
    InvalidPublicKey,
    /// HKDF-SHA512 key derivation failed.
    KeyDerivation,
    /// ChaCha20-Poly1305 encryption or Ed25519 signing failed.
    Encrypt,
}

impl fmt::Display for PairVerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputNotDrained => f.write_str("pending outputs must be drained before input"),
            Self::MessageTooLarge(size) => write!(f, "pair-verify message has {size} bytes"),
            Self::InvalidIdentifierLength(length) => {
                write!(f, "pairing identifier has invalid length {length}")
            }
            Self::PairingNotExpected(state) => {
                write!(f, "pairing lookup result is invalid while {state:?}")
            }
            Self::MissingEphemeralSecret => f.write_str("ephemeral secret was already consumed"),
            Self::MissingSessionCrypto => f.write_str("pair-verify session crypto is missing"),
            Self::MissingPendingPairing => f.write_str("pending controller pairing is missing"),
            Self::InvalidPublicKey => f.write_str("invalid accessory cryptographic key"),
            Self::KeyDerivation => f.write_str("unable to derive pair-verify key"),
            Self::Encrypt => f.write_str("unable to encrypt pair-verify response"),
        }
    }
}

impl StdError for PairVerifyError {}

const fn validate_identifier(identifier: &[u8]) -> Result<(), PairVerifyError> {
    if identifier.is_empty() || identifier.len() > MAX_IDENTIFIER_BYTES {
        return Err(PairVerifyError::InvalidIdentifierLength(identifier.len()));
    }
    Ok(())
}

fn derive_pair_verify_key(
    shared_secret: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>, PairVerifyError> {
    crypto::derive(shared_secret, PAIR_VERIFY_SALT, PAIR_VERIFY_INFO)
        .map_err(|_| PairVerifyError::KeyDerivation)
}

fn seal(
    key: &[u8; 32],
    nonce_label: &[u8; 8],
    plaintext: &[u8],
) -> Result<Vec<u8>, PairVerifyError> {
    crypto::seal(key, &crypto::label_nonce(nonce_label), &[], plaintext)
        .map_err(|_| PairVerifyError::Encrypt)
}

fn open(
    key: &[u8; 32],
    nonce_label: &[u8; 8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, crypto::CryptoError> {
    crypto::open(key, &crypto::label_nonce(nonce_label), &[], ciphertext)
}

fn state_response(state: u8) -> Vec<u8> {
    let mut response = Vec::new();
    Tlv8Writer::new(&mut response).push_u8(STATE, state);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCESSORY_ID: &[u8] = b"11:22:33:44:55:66";
    const CONTROLLER_ID: &[u8] = b"controller-1";

    fn m1(controller_public: [u8; 32]) -> Vec<u8> {
        let mut msg = Vec::new();
        let mut writer = Tlv8Writer::new(&mut msg);
        writer.push_u8(STATE, STATE_M1);
        writer.push(PUBLIC_KEY, &controller_public);
        msg
    }

    fn m3(
        controller_secret: [u8; 32],
        controller_signing_seed: [u8; 32],
        m2: &[u8],
    ) -> (Vec<u8>, ControllerPairing) {
        let map = Tlv8Map::parse_bounded(m2, 1024, 16).unwrap();
        let accessory_public: [u8; 32] = map
            .get_unique(PUBLIC_KEY)
            .unwrap()
            .unwrap()
            .try_into()
            .unwrap();
        let controller_public = crypto::x25519_public_key(&controller_secret).unwrap();
        let shared_secret =
            crypto::x25519_diffie_hellman(&controller_secret, &accessory_public).unwrap();
        let pair_verify_key = derive_pair_verify_key(&shared_secret).unwrap();

        let accessory_proof = open(
            &pair_verify_key,
            NONCE_M2,
            map.get_unique(ENCRYPTED_DATA).unwrap().unwrap(),
        )
        .unwrap();
        let accessory_proof = Tlv8Map::parse_bounded(&accessory_proof, 1024, 16).unwrap();
        let accessory_signature: [u8; 64] = accessory_proof
            .get_unique(SIGNATURE)
            .unwrap()
            .unwrap()
            .try_into()
            .unwrap();
        let mut accessory_signed = Vec::new();
        accessory_signed.extend_from_slice(&accessory_public);
        accessory_signed.extend_from_slice(ACCESSORY_ID);
        accessory_signed.extend_from_slice(&controller_public);
        let accessory_ltpk = crypto::ed25519_public_key(&[1; 32]).unwrap();
        crypto::ed25519_verify(&accessory_ltpk, &accessory_signed, &accessory_signature).unwrap();

        let mut controller_signed = Vec::new();
        controller_signed.extend_from_slice(&controller_public);
        controller_signed.extend_from_slice(CONTROLLER_ID);
        controller_signed.extend_from_slice(&accessory_public);
        let signature = crypto::ed25519_sign(&controller_signing_seed, &controller_signed).unwrap();

        let mut proof = Vec::new();
        let mut proof_writer = Tlv8Writer::new(&mut proof);
        proof_writer.push(IDENTIFIER, CONTROLLER_ID);
        proof_writer.push(SIGNATURE, &signature);
        let encrypted = seal(&pair_verify_key, NONCE_M3, &proof).unwrap();

        let mut msg = Vec::new();
        let mut writer = Tlv8Writer::new(&mut msg);
        writer.push_u8(STATE, STATE_M3);
        writer.push(ENCRYPTED_DATA, &encrypted);
        (
            msg,
            ControllerPairing {
                identifier: CONTROLLER_ID.to_vec(),
                public_key: crypto::ed25519_public_key(&controller_signing_seed).unwrap(),
                administrator: true,
            },
        )
    }

    fn drain_response(pair_verify: &mut PairVerify<'_>) -> Vec<u8> {
        let PairVerifyOutput::Response(response) = pair_verify.poll_output() else {
            panic!("expected pair-verify response");
        };
        assert!(matches!(pair_verify.poll_output(), PairVerifyOutput::Idle));
        response
    }

    #[test]
    fn completes_accessory_pair_verify_without_io() {
        let identity = AccessoryIdentity::new(ACCESSORY_ID.to_vec(), [1; 32]).unwrap();
        let controller_secret = [2; 32];
        let controller_public = crypto::x25519_public_key(&controller_secret).unwrap();
        let mut pair_verify = PairVerify::new(&identity, [3; 32]);

        pair_verify
            .handle_input(PairVerifyInput::Message(&m1(controller_public)))
            .unwrap();
        let m2 = drain_response(&mut pair_verify);
        let (third, pairing) = m3(controller_secret, [4; 32], &m2);
        pair_verify
            .handle_input(PairVerifyInput::Message(&third))
            .unwrap();
        let PairVerifyOutput::PairingRequired { identifier } = pair_verify.poll_output() else {
            panic!("expected pairing lookup");
        };
        assert_eq!(identifier, CONTROLLER_ID);
        pair_verify
            .handle_input(PairVerifyInput::Pairing(Some(&pairing)))
            .unwrap();
        let PairVerifyOutput::Verified {
            response,
            session_keys: _,
            controller,
        } = pair_verify.poll_output()
        else {
            panic!("expected verified session");
        };
        assert_eq!(
            Tlv8Map::parse_bounded(&response, 64, 8)
                .unwrap()
                .get_u8(STATE)
                .unwrap(),
            Some(STATE_M4)
        );
        assert_eq!(controller, pairing);
        assert_eq!(pair_verify.state(), PairVerifyState::Complete);
    }

    #[test]
    fn returns_m4_authentication_error_on_bad_m3_ciphertext_and_unknown_pairing() {
        let identity = AccessoryIdentity::new(ACCESSORY_ID.to_vec(), [1; 32]).unwrap();
        let controller_secret = [2; 32];
        let controller_public = crypto::x25519_public_key(&controller_secret).unwrap();

        let mut pv_bad_m3 = PairVerify::new(&identity, [3; 32]);
        pv_bad_m3
            .handle_input(PairVerifyInput::Message(&m1(controller_public)))
            .unwrap();
        let _ = drain_response(&mut pv_bad_m3);
        let mut bad_m3 = Vec::new();
        let mut writer = Tlv8Writer::new(&mut bad_m3);
        writer.push_u8(STATE, STATE_M3);
        writer.push(ENCRYPTED_DATA, &[0xff; 32]);
        pv_bad_m3
            .handle_input(PairVerifyInput::Message(&bad_m3))
            .unwrap();
        let resp = Tlv8Map::parse_bounded(&drain_response(&mut pv_bad_m3), 64, 8).unwrap();
        assert_eq!(resp.get_u8(STATE).unwrap(), Some(STATE_M4));
        assert_eq!(resp.get_u8(ERROR).unwrap(), Some(ERROR_AUTHENTICATION));

        let mut pv_unknown = PairVerify::new(&identity, [3; 32]);
        pv_unknown
            .handle_input(PairVerifyInput::Message(&m1(controller_public)))
            .unwrap();
        let m2 = drain_response(&mut pv_unknown);
        let (third, _) = m3(controller_secret, [4; 32], &m2);
        pv_unknown
            .handle_input(PairVerifyInput::Message(&third))
            .unwrap();
        let _ = pv_unknown.poll_output();
        pv_unknown
            .handle_input(PairVerifyInput::Pairing(None))
            .unwrap();
        let resp = Tlv8Map::parse_bounded(&drain_response(&mut pv_unknown), 64, 8).unwrap();
        assert_eq!(resp.get_u8(STATE).unwrap(), Some(STATE_M4));
        assert_eq!(resp.get_u8(ERROR).unwrap(), Some(ERROR_AUTHENTICATION));
    }

    #[test]
    fn rejects_noncontributory_x25519_key_with_m2_auth_error() {
        let identity = AccessoryIdentity::new(ACCESSORY_ID.to_vec(), [1; 32]).unwrap();
        let mut pair_verify = PairVerify::new(&identity, [3; 32]);
        pair_verify
            .handle_input(PairVerifyInput::Message(&m1([0; 32])))
            .unwrap();
        let resp = Tlv8Map::parse_bounded(&drain_response(&mut pair_verify), 64, 8).unwrap();
        assert_eq!(resp.get_u8(STATE).unwrap(), Some(STATE_M2));
        assert_eq!(resp.get_u8(ERROR).unwrap(), Some(ERROR_AUTHENTICATION));
    }
}
