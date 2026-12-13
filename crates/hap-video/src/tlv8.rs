//! Bounded HomeKit Accessory Protocol (HAP) TLV8 encoder and decoder.
//!
//! This module encodes and decodes HAP TLV8 byte streams with explicit limits
//! on logical item count and reassembled value length. Values longer than 255
//! bytes are fragmented into consecutive items with the same type tag and
//! reassembled during decoding.

use std::{error::Error as StdError, fmt};

const FRAGMENT_SIZE_BYTES: usize = u8::MAX as usize;
const LIST_SEPARATOR: u8 = 0x00;
const PAIRING_SEPARATOR: u8 = 0xff;

/// Failure returned when decoding or reading a TLV8 value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tlv8Error {
    /// Input ended before the declared item value completed.
    UnexpectedEnd,
    /// A logical value exceeded the caller-supplied byte limit.
    ValueTooLarge {
        /// Maximum logical value size in bytes.
        maximum: usize,
    },
    /// The input contained more logical items than the caller allowed.
    TooManyItems {
        /// Maximum number of logical items allowed.
        maximum: usize,
    },
    /// An integer field did not have the expected byte width.
    InvalidIntegerWidth {
        /// Expected width in bytes.
        expected: usize,
        /// Actual width in bytes.
        actual: usize,
    },
    /// A boolean field carried a value other than `0` or `1`.
    InvalidBool(u8),
    /// A tag expected to be unique appeared more than once.
    DuplicateType(u8),
}

impl fmt::Display for Tlv8Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEnd => f.write_str("TLV8 item extends beyond the input"),
            Self::ValueTooLarge { maximum } => {
                write!(f, "TLV8 logical value exceeds {maximum} bytes")
            }
            Self::TooManyItems { maximum } => {
                write!(f, "TLV8 item count exceeds {maximum}")
            }
            Self::InvalidIntegerWidth { expected, actual } => {
                write!(f, "TLV8 integer has {actual} bytes; expected {expected}")
            }
            Self::InvalidBool(value) => write!(f, "TLV8 boolean has invalid value {value}"),
            Self::DuplicateType(item_type) => {
                write!(f, "TLV8 type {item_type} occurs more than once")
            }
        }
    }
}

impl StdError for Tlv8Error {}

/// Ordered sequence of decoded HAP TLV8 items.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tlv8Map {
    items: Vec<(u8, Vec<u8>)>,
}

impl Tlv8Map {
    /// Parses a TLV8 byte slice with explicit logical value and item limits.
    ///
    /// Consecutive items with the same tag after a 255-byte fragment are
    /// reassembled into one logical item. Both `0x00` and `0xff` zero-length
    /// separators are preserved as empty items.
    ///
    /// # Errors
    ///
    /// Returns [`Tlv8Error::UnexpectedEnd`] if an item header or payload is
    /// truncated, [`Tlv8Error::ValueTooLarge`] if any logical value exceeds
    /// `max_value_bytes`, or [`Tlv8Error::TooManyItems`] if the item count
    /// exceeds `max_items`.
    pub fn parse_bounded(
        bytes: &[u8],
        max_value_bytes: usize,
        max_items: usize,
    ) -> Result<Self, Tlv8Error> {
        let mut items: Vec<(u8, Vec<u8>)> = Vec::new();
        let mut open_fragment_type = None;
        let mut offset = 0;

        while offset < bytes.len() {
            let item_type = bytes[offset];
            let length = usize::from(*bytes.get(offset + 1).ok_or(Tlv8Error::UnexpectedEnd)?);
            let value_start = offset + 2;
            let value_end = value_start
                .checked_add(length)
                .filter(|end| *end <= bytes.len())
                .ok_or(Tlv8Error::UnexpectedEnd)?;
            let value = &bytes[value_start..value_end];
            offset = value_end;

            if open_fragment_type == Some(item_type) {
                let existing = &mut items
                    .last_mut()
                    .expect("open fragment must have a preceding item")
                    .1;
                let combined = existing
                    .len()
                    .checked_add(value.len())
                    .filter(|len| *len <= max_value_bytes)
                    .ok_or(Tlv8Error::ValueTooLarge {
                        maximum: max_value_bytes,
                    })?;
                existing.reserve(combined - existing.len());
                existing.extend_from_slice(value);
            } else {
                if items.len() >= max_items {
                    return Err(Tlv8Error::TooManyItems { maximum: max_items });
                }
                if value.len() > max_value_bytes {
                    return Err(Tlv8Error::ValueTooLarge {
                        maximum: max_value_bytes,
                    });
                }
                items.push((item_type, value.to_vec()));
            }

            open_fragment_type = (length == FRAGMENT_SIZE_BYTES).then_some(item_type);
        }

        Ok(Self { items })
    }

    /// Returns all decoded `(tag, value)` items in wire order.
    pub fn items(&self) -> &[(u8, Vec<u8>)] {
        &self.items
    }

    /// Returns the value for `item_type` if it appears at most once.
    ///
    /// # Errors
    ///
    /// Returns [`Tlv8Error::DuplicateType`] if `item_type` appears more than once.
    pub fn get_unique(&self, item_type: u8) -> Result<Option<&[u8]>, Tlv8Error> {
        let mut values = self
            .items
            .iter()
            .filter(|(candidate, _)| *candidate == item_type)
            .map(|(_, value)| value.as_slice());
        let first = values.next();
        if values.next().is_some() {
            return Err(Tlv8Error::DuplicateType(item_type));
        }
        Ok(first)
    }

    /// Returns a unique 1-byte boolean field (`0` = `false`, `1` = `true`).
    ///
    /// # Errors
    ///
    /// Returns [`Tlv8Error::DuplicateType`], [`Tlv8Error::InvalidIntegerWidth`],
    /// or [`Tlv8Error::InvalidBool`].
    pub fn get_bool(&self, item_type: u8) -> Result<Option<bool>, Tlv8Error> {
        match self.get_u8(item_type)? {
            None => Ok(None),
            Some(0) => Ok(Some(false)),
            Some(1) => Ok(Some(true)),
            Some(other) => Err(Tlv8Error::InvalidBool(other)),
        }
    }

    /// Returns a unique 1-byte unsigned integer field.
    ///
    /// # Errors
    ///
    /// Returns [`Tlv8Error::DuplicateType`] or [`Tlv8Error::InvalidIntegerWidth`].
    pub fn get_u8(&self, item_type: u8) -> Result<Option<u8>, Tlv8Error> {
        let Some(value) = self.get_unique(item_type)? else {
            return Ok(None);
        };
        let [byte] = value else {
            return Err(Tlv8Error::InvalidIntegerWidth {
                expected: 1,
                actual: value.len(),
            });
        };
        Ok(Some(*byte))
    }

    /// Returns a unique 2-byte little-endian unsigned integer field.
    ///
    /// # Errors
    ///
    /// Returns [`Tlv8Error::DuplicateType`] or [`Tlv8Error::InvalidIntegerWidth`].
    pub fn get_u16(&self, item_type: u8) -> Result<Option<u16>, Tlv8Error> {
        let Some(value) = self.get_unique(item_type)? else {
            return Ok(None);
        };
        let bytes: [u8; 2] = value
            .try_into()
            .map_err(|_| Tlv8Error::InvalidIntegerWidth {
                expected: 2,
                actual: value.len(),
            })?;
        Ok(Some(u16::from_le_bytes(bytes)))
    }

    /// Returns a unique 4-byte little-endian unsigned integer field.
    ///
    /// # Errors
    ///
    /// Returns [`Tlv8Error::DuplicateType`] or [`Tlv8Error::InvalidIntegerWidth`].
    pub fn get_u32(&self, item_type: u8) -> Result<Option<u32>, Tlv8Error> {
        let Some(value) = self.get_unique(item_type)? else {
            return Ok(None);
        };
        let bytes: [u8; 4] = value
            .try_into()
            .map_err(|_| Tlv8Error::InvalidIntegerWidth {
                expected: 4,
                actual: value.len(),
            })?;
        Ok(Some(u32::from_le_bytes(bytes)))
    }

    /// Splits the decoded items on zero-length `0x00` and `0xff` separators.
    ///
    /// Empty groups produced by leading, trailing, or consecutive separators
    /// are omitted.
    pub fn split_delimited(&self) -> Vec<&[(u8, Vec<u8>)]> {
        self.items
            .split(|(tag, value)| {
                value.is_empty() && (*tag == LIST_SEPARATOR || *tag == PAIRING_SEPARATOR)
            })
            .filter(|group| !group.is_empty())
            .collect()
    }
}

/// Appends HAP TLV8 items onto a caller-owned byte buffer.
pub struct Tlv8Writer<'a> {
    output: &'a mut Vec<u8>,
}

impl<'a> Tlv8Writer<'a> {
    /// Creates a writer that appends encoded items to `output`.
    pub const fn new(output: &'a mut Vec<u8>) -> Self {
        Self { output }
    }

    /// Appends one logical TLV8 item, fragmenting values larger than 255 bytes.
    ///
    /// When `value.len()` is a non-zero multiple of 255 bytes, a trailing
    /// zero-length `[item_type, 0]` terminator fragment is written so adjacent
    /// items with the same tag cannot merge.
    pub fn push(&mut self, item_type: u8, value: &[u8]) {
        if value.is_empty() {
            self.output.extend_from_slice(&[item_type, 0]);
            return;
        }

        let mut final_length = 0;
        for fragment in value.chunks(FRAGMENT_SIZE_BYTES) {
            let fragment_len = u8::try_from(fragment.len())
                .expect("TLV8 fragment length must not exceed 255 bytes");
            self.output.push(item_type);
            self.output.push(fragment_len);
            self.output.extend_from_slice(fragment);
            final_length = fragment.len();
        }
        if final_length == FRAGMENT_SIZE_BYTES {
            self.output.extend_from_slice(&[item_type, 0]);
        }
    }

    /// Appends a 1-byte boolean item (`0` or `1`).
    pub fn push_bool(&mut self, item_type: u8, value: bool) {
        self.push_u8(item_type, u8::from(value));
    }

    /// Appends a 1-byte unsigned integer item.
    pub fn push_u8(&mut self, item_type: u8, value: u8) {
        self.push(item_type, &[value]);
    }

    /// Appends a 2-byte little-endian unsigned integer item.
    pub fn push_u16(&mut self, item_type: u8, value: u16) {
        self.push(item_type, &value.to_le_bytes());
    }

    /// Appends a 4-byte little-endian unsigned integer item.
    pub fn push_u32(&mut self, item_type: u8, value: u32) {
        self.push(item_type, &value.to_le_bytes());
    }

    /// Appends a UTF-8 string item.
    pub fn push_str(&mut self, item_type: u8, value: &str) {
        self.push(item_type, value.as_bytes());
    }

    /// Appends the HAP characteristic list separator (`0x00, 0x00`).
    pub fn push_list_separator(&mut self) {
        self.push(LIST_SEPARATOR, &[]);
    }

    /// Appends the HAP pairing separator (`0xff, 0x00`).
    pub fn push_pairing_separator(&mut self) {
        self.push(PAIRING_SEPARATOR, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragments_and_reassembles_values_over_255_bytes() {
        let value = vec![0x5a; 510];
        let mut encoded = Vec::new();
        Tlv8Writer::new(&mut encoded).push(7, &value);

        let parsed = Tlv8Map::parse_bounded(&encoded, 510, 4).unwrap();
        assert_eq!(parsed.items(), &[(7, value)]);
        assert_eq!(&encoded[0..2], &[7, 255]);
        assert_eq!(&encoded[257..259], &[7, 255]);
        assert_eq!(&encoded[514..516], &[7, 0]);
    }

    #[test]
    fn fragments_non_multiple_values_without_zero_terminator() {
        let value = vec![0x33; 300];
        let mut encoded = Vec::new();
        Tlv8Writer::new(&mut encoded).push(3, &value);

        assert_eq!(encoded.len(), 2 + 255 + 2 + 45);
        let parsed = Tlv8Map::parse_bounded(&encoded, 300, 2).unwrap();
        assert_eq!(parsed.get_unique(3).unwrap(), Some(value.as_slice()));
    }

    #[test]
    fn encodes_and_decodes_typed_scalars() {
        let mut encoded = Vec::new();
        let mut writer = Tlv8Writer::new(&mut encoded);
        writer.push_bool(1, true);
        writer.push_bool(2, false);
        writer.push_u8(3, 42);
        writer.push_u16(4, 0x1234);
        writer.push_u32(5, 0x1122_3344);
        writer.push_u8(6, 2);

        let parsed = Tlv8Map::parse_bounded(&encoded, 16, 16).unwrap();
        assert_eq!(parsed.get_bool(1).unwrap(), Some(true));
        assert_eq!(parsed.get_bool(2).unwrap(), Some(false));
        assert_eq!(parsed.get_u8(3).unwrap(), Some(42));
        assert_eq!(parsed.get_u16(4).unwrap(), Some(0x1234));
        assert_eq!(parsed.get_u32(5).unwrap(), Some(0x1122_3344));
        assert_eq!(parsed.get_bool(6), Err(Tlv8Error::InvalidBool(2)));
        assert_eq!(
            parsed.get_u16(3),
            Err(Tlv8Error::InvalidIntegerWidth {
                expected: 2,
                actual: 1
            })
        );
    }

    #[test]
    fn splits_both_list_and_pairing_separators() {
        let mut encoded = Vec::new();
        let mut writer = Tlv8Writer::new(&mut encoded);
        writer.push_u8(1, 10);
        writer.push_list_separator();
        writer.push_u8(1, 20);
        writer.push_pairing_separator();
        writer.push_u8(1, 30);

        let parsed = Tlv8Map::parse_bounded(&encoded, 16, 16).unwrap();
        let groups = parsed.split_delimited();
        assert_eq!(groups.len(), 3);
        assert_eq!(groups[0], &[(1, vec![10])]);
        assert_eq!(groups[1], &[(1, vec![20])]);
        assert_eq!(groups[2], &[(1, vec![30])]);
    }

    #[test]
    fn enforces_value_and_item_bounds() {
        let value = vec![0x5a; 256];
        let mut encoded = Vec::new();
        Tlv8Writer::new(&mut encoded).push(7, &value);
        assert_eq!(
            Tlv8Map::parse_bounded(&encoded, 255, 8),
            Err(Tlv8Error::ValueTooLarge { maximum: 255 })
        );

        let many = [1, 1, 1, 2, 1, 2, 3, 1, 3];
        assert_eq!(
            Tlv8Map::parse_bounded(&many, 16, 2),
            Err(Tlv8Error::TooManyItems { maximum: 2 })
        );
        assert_eq!(
            Tlv8Map::parse_bounded(&[1, 2, 10], 16, 8),
            Err(Tlv8Error::UnexpectedEnd)
        );
    }

    #[test]
    fn rejects_duplicate_unique_tag() {
        let parsed = Tlv8Map::parse_bounded(&[1, 1, 10, 1, 1, 20], 16, 8).unwrap();
        assert_eq!(parsed.get_unique(1), Err(Tlv8Error::DuplicateType(1)));
    }
}
