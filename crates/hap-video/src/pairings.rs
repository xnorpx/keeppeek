//! Sans-I/O HAP `/pairings` administration state machine.
//!
//! This module decodes encrypted `/pairings` requests (Add Pairing, Remove
//! Pairing, List Pairings), enforces administrator permissions, caps pairing
//! lists at 256 entries, and signals when removing the final administrator
//! requires clearing all remaining pairings.

use crate::{
    pair_verify::ControllerPairing,
    tlv8::{Tlv8Map, Tlv8Writer},
};
use std::{collections::VecDeque, error::Error as StdError, fmt};

/// Maximum number of controller pairings encoded in one List Pairings response.
pub const MAX_LISTED_PAIRINGS: usize = 256;

const METHOD: u8 = 0x00;
const IDENTIFIER: u8 = 0x01;
const PUBLIC_KEY: u8 = 0x03;
const STATE: u8 = 0x06;
const ERROR: u8 = 0x07;
const PERMISSIONS: u8 = 0x0b;

const METHOD_ADD: u8 = 3;
const METHOD_REMOVE: u8 = 4;
const METHOD_LIST: u8 = 5;

const STATE_M1: u8 = 1;
const STATE_M2: u8 = 2;

const ERROR_UNKNOWN: u8 = 0x01;
const ERROR_AUTHENTICATION: u8 = 0x02;
const ERROR_MAX_PEERS: u8 = 0x04;

const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_TLV_ITEMS: usize = 32;
const MAX_IDENTIFIER_BYTES: usize = 256;

/// Progress of one encrypted `/pairings` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingsState {
    /// Waiting for a controller request.
    AwaitingRequest,
    /// Waiting for an add operation to complete.
    AwaitingAdd,
    /// Waiting for a remove operation to complete.
    AwaitingRemove,
    /// Waiting for the caller to list stored pairings.
    AwaitingList,
    /// Request completed.
    Complete,
}

/// Result of a pairing add or remove persistence action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairingsStoreResult {
    /// Requested change was stored.
    Stored,
    /// Final administrator pairing was removed; clear all remaining pairings.
    RemovedFinalAdmin,
    /// Existing controller identifier had a mismatched Ed25519 public key.
    AuthenticationFailed,
    /// No additional controller can be added.
    MaxPeers,
    /// Persistence failed for another reason.
    Failed,
}

/// Input applied to [`Pairings`].
#[derive(Debug)]
pub enum PairingsInput<'a> {
    /// Decrypted TLV8 request body.
    Message(&'a [u8]),
    /// Result of an add or remove persistence action.
    StoreResult(PairingsStoreResult),
    /// Result of a list persistence action.
    PairingList(&'a [ControllerPairing]),
}

/// Output produced by [`Pairings::poll_output`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingsOutput {
    /// No output remains.
    Idle,
    /// Add or update a controller pairing.
    AddPairing {
        /// Pairing to persist.
        pairing: ControllerPairing,
    },
    /// Remove a controller pairing by identifier.
    RemovePairing {
        /// Pairing identifier to remove.
        identifier: Vec<u8>,
    },
    /// Load all stored controller pairings.
    ListPairings,
    /// Plaintext TLV8 response body for the encrypted HAP session.
    Response {
        /// Encoded M2 TLV8 response bytes.
        body: Vec<u8>,
        /// True when removing the final admin requires removing all pairings.
        remove_all_pairings: bool,
    },
}

/// Sans-I/O HAP pairing administration state machine.
pub struct Pairings {
    requester_is_administrator: bool,
    state: PairingsState,
    outputs: VecDeque<PairingsOutput>,
}

impl Pairings {
    /// Creates a request handler scoped to the authenticated controller.
    pub const fn new(requester_is_administrator: bool) -> Self {
        Self {
            requester_is_administrator,
            state: PairingsState::AwaitingRequest,
            outputs: VecDeque::new(),
        }
    }

    /// Returns the current request state.
    pub const fn state(&self) -> PairingsState {
        self.state
    }

    /// Applies one request or persistence result.
    ///
    /// Invalid methods, permissions, fields, or non-administrator requests
    /// emit a HAP M2 TLV8 error response instead of forcing connection drop.
    ///
    /// # Errors
    ///
    /// Returns [`PairingsError::OutputNotDrained`] if unread outputs exist,
    /// [`PairingsError::MessageTooLarge`] if the request exceeds 16 KiB,
    /// [`PairingsError::InputNotExpected`] if input does not match the current
    /// state, or [`PairingsError::TooManyPairings`] if a pairing list exceeds
    /// [`MAX_LISTED_PAIRINGS`].
    pub fn handle_input(&mut self, input: PairingsInput<'_>) -> Result<(), PairingsError> {
        if !self.outputs.is_empty() {
            return Err(PairingsError::OutputNotDrained);
        }
        match input {
            PairingsInput::Message(message) => self.handle_message(message),
            PairingsInput::StoreResult(result) => self.handle_store_result(result),
            PairingsInput::PairingList(pairings) => self.handle_pairing_list(pairings),
        }
    }

    /// Polls one output until [`PairingsOutput::Idle`] is returned.
    pub fn poll_output(&mut self) -> PairingsOutput {
        self.outputs.pop_front().unwrap_or(PairingsOutput::Idle)
    }

    fn handle_message(&mut self, message: &[u8]) -> Result<(), PairingsError> {
        if self.state != PairingsState::AwaitingRequest {
            return Err(PairingsError::InputNotExpected(self.state));
        }
        if message.len() > MAX_MESSAGE_BYTES {
            return Err(PairingsError::MessageTooLarge(message.len()));
        }
        let Ok(map) = Tlv8Map::parse_bounded(message, MAX_MESSAGE_BYTES, MAX_TLV_ITEMS) else {
            self.finish_with_error(ERROR_UNKNOWN);
            return Ok(());
        };
        if map.get_u8(STATE).ok().flatten() != Some(STATE_M1) {
            self.finish_with_error(ERROR_UNKNOWN);
            return Ok(());
        }
        if !self.requester_is_administrator {
            self.finish_with_error(ERROR_AUTHENTICATION);
            return Ok(());
        }
        match map.get_u8(METHOD).ok().flatten() {
            Some(METHOD_ADD) => self.add_pairing(&map),
            Some(METHOD_REMOVE) => self.remove_pairing(&map),
            Some(METHOD_LIST) => {
                self.state = PairingsState::AwaitingList;
                self.outputs.push_back(PairingsOutput::ListPairings);
            }
            _ => self.finish_with_error(ERROR_UNKNOWN),
        }
        Ok(())
    }

    fn add_pairing(&mut self, map: &Tlv8Map) {
        let Some(identifier) = map
            .get_unique(IDENTIFIER)
            .ok()
            .flatten()
            .filter(|id| !id.is_empty() && id.len() <= MAX_IDENTIFIER_BYTES)
        else {
            self.finish_with_error(ERROR_UNKNOWN);
            return;
        };
        let Some(public_key): Option<[u8; 32]> = map
            .get_unique(PUBLIC_KEY)
            .ok()
            .flatten()
            .and_then(|bytes| bytes.try_into().ok())
        else {
            self.finish_with_error(ERROR_UNKNOWN);
            return;
        };
        let administrator = match map.get_u8(PERMISSIONS).ok().flatten() {
            Some(0) => false,
            Some(1) => true,
            _ => {
                self.finish_with_error(ERROR_UNKNOWN);
                return;
            }
        };
        self.state = PairingsState::AwaitingAdd;
        self.outputs.push_back(PairingsOutput::AddPairing {
            pairing: ControllerPairing {
                identifier: identifier.to_vec(),
                public_key,
                administrator,
            },
        });
    }

    fn remove_pairing(&mut self, map: &Tlv8Map) {
        let Some(identifier) = map
            .get_unique(IDENTIFIER)
            .ok()
            .flatten()
            .filter(|id| !id.is_empty() && id.len() <= MAX_IDENTIFIER_BYTES)
        else {
            self.finish_with_error(ERROR_UNKNOWN);
            return;
        };
        self.state = PairingsState::AwaitingRemove;
        self.outputs.push_back(PairingsOutput::RemovePairing {
            identifier: identifier.to_vec(),
        });
    }

    fn handle_store_result(&mut self, result: PairingsStoreResult) -> Result<(), PairingsError> {
        if !matches!(
            self.state,
            PairingsState::AwaitingAdd | PairingsState::AwaitingRemove
        ) {
            return Err(PairingsError::InputNotExpected(self.state));
        }
        match result {
            PairingsStoreResult::Stored => self.finish_with_response(success_response(), false),
            PairingsStoreResult::RemovedFinalAdmin => {
                self.finish_with_response(success_response(), true);
            }
            PairingsStoreResult::AuthenticationFailed => {
                self.finish_with_error(ERROR_AUTHENTICATION);
            }
            PairingsStoreResult::MaxPeers => self.finish_with_error(ERROR_MAX_PEERS),
            PairingsStoreResult::Failed => self.finish_with_error(ERROR_UNKNOWN),
        }
        Ok(())
    }

    fn handle_pairing_list(&mut self, pairings: &[ControllerPairing]) -> Result<(), PairingsError> {
        if self.state != PairingsState::AwaitingList {
            return Err(PairingsError::InputNotExpected(self.state));
        }
        if pairings.len() > MAX_LISTED_PAIRINGS {
            return Err(PairingsError::TooManyPairings(pairings.len()));
        }
        let mut response = Vec::new();
        let mut writer = Tlv8Writer::new(&mut response);
        writer.push_u8(STATE, STATE_M2);
        for (index, pairing) in pairings.iter().enumerate() {
            if pairing.identifier.is_empty() || pairing.identifier.len() > MAX_IDENTIFIER_BYTES {
                return Err(PairingsError::InvalidIdentifierLength(
                    pairing.identifier.len(),
                ));
            }
            if index > 0 {
                writer.push_pairing_separator();
            }
            writer.push(IDENTIFIER, &pairing.identifier);
            writer.push(PUBLIC_KEY, &pairing.public_key);
            writer.push_u8(PERMISSIONS, u8::from(pairing.administrator));
        }
        self.finish_with_response(response, false);
        Ok(())
    }

    fn finish_with_error(&mut self, error: u8) {
        let mut response = Vec::new();
        let mut writer = Tlv8Writer::new(&mut response);
        writer.push_u8(STATE, STATE_M2);
        writer.push_u8(ERROR, error);
        self.finish_with_response(response, false);
    }

    fn finish_with_response(&mut self, body: Vec<u8>, remove_all_pairings: bool) {
        self.state = PairingsState::Complete;
        self.outputs.push_back(PairingsOutput::Response {
            body,
            remove_all_pairings,
        });
    }
}

/// Caller error returned by [`Pairings`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingsError {
    /// Caller supplied input before draining previous outputs.
    OutputNotDrained,
    /// Input message exceeded the 16 KiB bound.
    MessageTooLarge(usize),
    /// Input did not match the active state.
    InputNotExpected(PairingsState),
    /// Listed pairing count exceeded [`MAX_LISTED_PAIRINGS`].
    TooManyPairings(usize),
    /// Stored pairing identifier had an invalid length.
    InvalidIdentifierLength(usize),
}

impl fmt::Display for PairingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutputNotDrained => f.write_str("pending outputs must be drained before input"),
            Self::MessageTooLarge(size) => write!(f, "pairings message has {size} bytes"),
            Self::InputNotExpected(state) => {
                write!(f, "pairings input is invalid while {state:?}")
            }
            Self::TooManyPairings(count) => {
                write!(
                    f,
                    "pairing list has {count} entries; maximum is {MAX_LISTED_PAIRINGS}"
                )
            }
            Self::InvalidIdentifierLength(length) => {
                write!(f, "pairing identifier has invalid length {length}")
            }
        }
    }
}

impl StdError for PairingsError {}

fn success_response() -> Vec<u8> {
    let mut response = Vec::new();
    Tlv8Writer::new(&mut response).push_u8(STATE, STATE_M2);
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn add_request(id: &[u8], key: &[u8; 32], perms: u8) -> Vec<u8> {
        let mut msg = Vec::new();
        let mut writer = Tlv8Writer::new(&mut msg);
        writer.push_u8(STATE, STATE_M1);
        writer.push_u8(METHOD, METHOD_ADD);
        writer.push(IDENTIFIER, id);
        writer.push(PUBLIC_KEY, key);
        writer.push_u8(PERMISSIONS, perms);
        msg
    }

    fn remove_request(id: &[u8]) -> Vec<u8> {
        let mut msg = Vec::new();
        let mut writer = Tlv8Writer::new(&mut msg);
        writer.push_u8(STATE, STATE_M1);
        writer.push_u8(METHOD, METHOD_REMOVE);
        writer.push(IDENTIFIER, id);
        msg
    }

    #[test]
    fn rejects_non_admin_and_invalid_permissions_with_tlv8_errors() {
        let mut non_admin = Pairings::new(false);
        non_admin
            .handle_input(PairingsInput::Message(&add_request(b"c1", &[1; 32], 1)))
            .unwrap();
        let PairingsOutput::Response {
            body,
            remove_all_pairings,
        } = non_admin.poll_output()
        else {
            panic!("expected error response");
        };
        assert!(!remove_all_pairings);
        let parsed = Tlv8Map::parse_bounded(&body, 64, 8).unwrap();
        assert_eq!(parsed.get_u8(ERROR).unwrap(), Some(ERROR_AUTHENTICATION));

        let mut bad_perm = Pairings::new(true);
        bad_perm
            .handle_input(PairingsInput::Message(&add_request(b"c1", &[1; 32], 9)))
            .unwrap();
        let PairingsOutput::Response { body, .. } = bad_perm.poll_output() else {
            panic!("expected TLV8 error for bad permission");
        };
        let parsed = Tlv8Map::parse_bounded(&body, 64, 8).unwrap();
        assert_eq!(parsed.get_u8(ERROR).unwrap(), Some(ERROR_UNKNOWN));
    }

    #[test]
    fn reports_ltpk_mismatch_as_authentication_error() {
        let mut handler = Pairings::new(true);
        handler
            .handle_input(PairingsInput::Message(&add_request(b"c1", &[2; 32], 1)))
            .unwrap();
        assert!(matches!(
            handler.poll_output(),
            PairingsOutput::AddPairing { .. }
        ));
        handler
            .handle_input(PairingsInput::StoreResult(
                PairingsStoreResult::AuthenticationFailed,
            ))
            .unwrap();
        let PairingsOutput::Response {
            body,
            remove_all_pairings,
        } = handler.poll_output()
        else {
            panic!("expected error response");
        };
        assert!(!remove_all_pairings);
        let parsed = Tlv8Map::parse_bounded(&body, 64, 8).unwrap();
        assert_eq!(parsed.get_u8(ERROR).unwrap(), Some(ERROR_AUTHENTICATION));
    }

    #[test]
    fn signals_remove_all_pairings_when_final_admin_is_removed() {
        let mut handler = Pairings::new(true);
        handler
            .handle_input(PairingsInput::Message(&remove_request(b"admin-1")))
            .unwrap();
        assert_eq!(
            handler.poll_output(),
            PairingsOutput::RemovePairing {
                identifier: b"admin-1".to_vec()
            }
        );
        handler
            .handle_input(PairingsInput::StoreResult(
                PairingsStoreResult::RemovedFinalAdmin,
            ))
            .unwrap();
        let PairingsOutput::Response {
            body,
            remove_all_pairings,
        } = handler.poll_output()
        else {
            panic!("expected response");
        };
        assert!(remove_all_pairings);
        let parsed = Tlv8Map::parse_bounded(&body, 64, 8).unwrap();
        assert_eq!(parsed.get_u8(STATE).unwrap(), Some(STATE_M2));
        assert_eq!(parsed.get_u8(ERROR).unwrap(), None);
    }

    #[test]
    fn lists_pairings_with_pairing_separator_and_enforces_256_cap() {
        let mut handler = Pairings::new(true);
        let mut req = Vec::new();
        let mut writer = Tlv8Writer::new(&mut req);
        writer.push_u8(STATE, STATE_M1);
        writer.push_u8(METHOD, METHOD_LIST);
        handler.handle_input(PairingsInput::Message(&req)).unwrap();
        assert_eq!(handler.poll_output(), PairingsOutput::ListPairings);

        let pairings = vec![
            ControllerPairing {
                identifier: b"c1".to_vec(),
                public_key: [1; 32],
                administrator: true,
            },
            ControllerPairing {
                identifier: b"c2".to_vec(),
                public_key: [2; 32],
                administrator: false,
            },
        ];
        handler
            .handle_input(PairingsInput::PairingList(&pairings))
            .unwrap();
        let PairingsOutput::Response { body, .. } = handler.poll_output() else {
            panic!("expected list response");
        };
        let parsed = Tlv8Map::parse_bounded(&body, 1024, 32).unwrap();
        let groups = parsed.split_delimited();
        assert_eq!(groups.len(), 2);

        let mut capped = Pairings::new(true);
        capped.handle_input(PairingsInput::Message(&req)).unwrap();
        let _ = capped.poll_output();
        let too_many = vec![pairings[0].clone(); MAX_LISTED_PAIRINGS + 1];
        assert_eq!(
            capped.handle_input(PairingsInput::PairingList(&too_many)),
            Err(PairingsError::TooManyPairings(MAX_LISTED_PAIRINGS + 1))
        );
    }
}
