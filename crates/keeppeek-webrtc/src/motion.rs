//! KeepPeek 4-byte `motion` RTP header extension (`u32` object class code).
//!
//! Negotiated at RFC 8285 one-byte ID `9` under URI `https://keeppeek.app/rtp-ext/motion-v1`.
//! Payload is a fixed 4-byte big-endian unsigned integer (`u32`).
//! Both sender and receiver share the exact code table below:
//! - `0`: none / idle (also emitted fail-closed under privacy mode or after TTL expiry)
//! - `1`: `"motion"` (generic motion)
//! - `2..=81`: COCO-80 labels in canonical 0-indexed order (`code = coco_index + 2`)
//! - `82..=89`: KeepPeek camera event classes (`vehicle`, `animal`, `package`, `face`,
//!   `doorbell_press`, `line_crossing`, `intrusion`, `tamper`)
//! - `90..=0xFFFF_FFFE`: reserved for future common objects
//! - `0xFFFF_FFFF` (`u32::MAX`): `"other"` (active object without a dedicated code)

use str0m::rtp::{ExtensionSerializer, ExtensionValues};

use super::stream_metadata::{
    HINT_ANIMAL, HINT_DOORBELL_PRESS, HINT_INTRUSION, HINT_LINE_CROSSING, HINT_MOTION,
    HINT_PACKAGE, HINT_PERSON, HINT_TAMPER, HINT_VEHICLE,
};

/// RFC 8285 one-byte header extension ID reserved for the KeepPeek `motion` extension.
pub const MOTION_EXTENSION_ID: u8 = 9;
/// SDP `extmap` URI for the KeepPeek 4-byte `motion` RTP header extension.
pub const MOTION_EXTENSION_URI: &str = "https://keeppeek.app/rtp-ext/motion-v1";
/// Fixed encoded payload length (`u32`, big-endian).
pub const MOTION_EXTENSION_BYTES: usize = 4;

pub const MOTION_NONE: u32 = 0;
pub const MOTION_GENERIC: u32 = 1;
pub const MOTION_COCO_OFFSET: u32 = 2;
pub const MOTION_VEHICLE: u32 = 82;
pub const MOTION_ANIMAL: u32 = 83;
pub const MOTION_PACKAGE: u32 = 84;
pub const MOTION_FACE: u32 = 85;
pub const MOTION_DOORBELL_PRESS: u32 = 86;
pub const MOTION_LINE_CROSSING: u32 = 87;
pub const MOTION_INTRUSION: u32 = 88;
pub const MOTION_TAMPER: u32 = 89;
pub const MOTION_OTHER: u32 = u32::MAX;

/// Canonical COCO-80 labels mapped to wire codes `2..=81` (`code = index + 2`).
pub const COCO80_LABELS: [&str; 80] = [
    "person",
    "bicycle",
    "car",
    "motorcycle",
    "airplane",
    "bus",
    "train",
    "truck",
    "boat",
    "traffic light",
    "fire hydrant",
    "stop sign",
    "parking meter",
    "bench",
    "bird",
    "cat",
    "dog",
    "horse",
    "sheep",
    "cow",
    "elephant",
    "bear",
    "zebra",
    "giraffe",
    "backpack",
    "umbrella",
    "handbag",
    "tie",
    "suitcase",
    "frisbee",
    "skis",
    "snowboard",
    "sports ball",
    "kite",
    "baseball bat",
    "baseball glove",
    "skateboard",
    "surfboard",
    "tennis racket",
    "bottle",
    "wine glass",
    "cup",
    "fork",
    "knife",
    "spoon",
    "bowl",
    "banana",
    "apple",
    "sandwich",
    "orange",
    "broccoli",
    "carrot",
    "hot dog",
    "pizza",
    "donut",
    "cake",
    "chair",
    "couch",
    "potted plant",
    "bed",
    "dining table",
    "toilet",
    "tv",
    "laptop",
    "mouse",
    "remote",
    "keyboard",
    "cell phone",
    "microwave",
    "oven",
    "toaster",
    "sink",
    "refrigerator",
    "book",
    "clock",
    "vase",
    "scissors",
    "teddy bear",
    "hair drier",
    "toothbrush",
];

/// Four-byte big-endian live motion / detected object class carried in RTP header extension ID 9.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MotionExtension(pub u32);

impl MotionExtension {
    pub const NONE: Self = Self(MOTION_NONE);
    pub const GENERIC: Self = Self(MOTION_GENERIC);
    pub const OTHER: Self = Self(MOTION_OTHER);

    /// Returns the raw `u32` wire code.
    #[must_use]
    pub const fn code(self) -> u32 {
        self.0
    }

    /// Returns `true` when any motion or object class is active (`code != 0`).
    #[must_use]
    pub const fn is_active(self) -> bool {
        self.0 != MOTION_NONE
    }

    /// Encodes the code as a 4-byte big-endian payload.
    #[must_use]
    pub const fn encode(self) -> [u8; MOTION_EXTENSION_BYTES] {
        self.0.to_be_bytes()
    }

    /// Decodes a 4-byte big-endian payload, rejecting wrong lengths.
    #[must_use]
    pub const fn decode(buf: &[u8]) -> Option<Self> {
        if buf.len() != MOTION_EXTENSION_BYTES {
            return None;
        }
        Some(Self(u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]])))
    }

    /// Constructs a code from a 0-based COCO-80 class index (`0..80`).
    #[must_use]
    pub const fn from_coco_index(index: u8) -> Option<Self> {
        if index < 80 {
            Some(Self(MOTION_COCO_OFFSET + index as u32))
        } else {
            None
        }
    }

    /// Returns the 0-based COCO-80 class index if this code is in `2..=81`.
    #[must_use]
    pub const fn coco_index(self) -> Option<u8> {
        if self.0 >= MOTION_COCO_OFFSET && self.0 < MOTION_COCO_OFFSET + 80 {
            Some((self.0 - MOTION_COCO_OFFSET) as u8)
        } else {
            None
        }
    }

    /// Resolves a canonical object or event label onto its `u32` wire code.
    /// Matching is case-insensitive and normalizes underscores to spaces.
    #[must_use]
    pub fn from_label(label: &str) -> Option<Self> {
        let normalized = label.trim().to_ascii_lowercase().replace('_', " ");
        match normalized.as_str() {
            "" | "none" => Some(Self::NONE),
            "motion" | "generic" => Some(Self::GENERIC),
            "vehicle" => Some(Self(MOTION_VEHICLE)),
            "animal" => Some(Self(MOTION_ANIMAL)),
            "package" => Some(Self(MOTION_PACKAGE)),
            "face" => Some(Self(MOTION_FACE)),
            "doorbell press" => Some(Self(MOTION_DOORBELL_PRESS)),
            "line crossing" => Some(Self(MOTION_LINE_CROSSING)),
            "intrusion" => Some(Self(MOTION_INTRUSION)),
            "tamper" => Some(Self(MOTION_TAMPER)),
            "other" => Some(Self::OTHER),
            "hair dryer" => Some(Self(MOTION_COCO_OFFSET + 78)),
            candidate => COCO80_LABELS
                .iter()
                .position(|&name| name == candidate)
                .map(|index| Self(MOTION_COCO_OFFSET + index as u32)),
        }
    }

    /// Returns the canonical label for assigned codes, or `None` for `0` and reserved `90..=0xFFFF_FFFE`.
    #[must_use]
    pub const fn label(self) -> Option<&'static str> {
        match self.0 {
            MOTION_NONE => None,
            MOTION_GENERIC => Some("motion"),
            code @ MOTION_COCO_OFFSET..=81 => {
                Some(COCO80_LABELS[(code - MOTION_COCO_OFFSET) as usize])
            }
            MOTION_VEHICLE => Some("vehicle"),
            MOTION_ANIMAL => Some("animal"),
            MOTION_PACKAGE => Some("package"),
            MOTION_FACE => Some("face"),
            MOTION_DOORBELL_PRESS => Some("doorbell_press"),
            MOTION_LINE_CROSSING => Some("line_crossing"),
            MOTION_INTRUSION => Some("intrusion"),
            MOTION_TAMPER => Some("tamper"),
            MOTION_OTHER => Some("other"),
            _ => None,
        }
    }

    /// Extracts the parsed [`MotionExtension`] from `str0m` RTP extension values, if present.
    #[must_use]
    pub fn from_extension_values(ev: &ExtensionValues) -> Option<Self> {
        ev.user_values.get::<Self>().copied()
    }
}

/// Maps the live camera hint bitmask onto the highest-priority `motion` code.
#[must_use]
pub const fn hint_flags_to_motion(flags: u16) -> MotionExtension {
    if flags & HINT_PERSON != 0 {
        MotionExtension(MOTION_COCO_OFFSET)
    } else if flags & HINT_DOORBELL_PRESS != 0 {
        MotionExtension(MOTION_DOORBELL_PRESS)
    } else if flags & HINT_PACKAGE != 0 {
        MotionExtension(MOTION_PACKAGE)
    } else if flags & HINT_VEHICLE != 0 {
        MotionExtension(MOTION_VEHICLE)
    } else if flags & HINT_ANIMAL != 0 {
        MotionExtension(MOTION_ANIMAL)
    } else if flags & HINT_INTRUSION != 0 {
        MotionExtension(MOTION_INTRUSION)
    } else if flags & HINT_LINE_CROSSING != 0 {
        MotionExtension(MOTION_LINE_CROSSING)
    } else if flags & HINT_TAMPER != 0 {
        MotionExtension(MOTION_TAMPER)
    } else if flags & HINT_MOTION != 0 {
        MotionExtension::GENERIC
    } else {
        MotionExtension::NONE
    }
}

/// `str0m` RTP header extension serializer/parser for [`MotionExtension`].
#[derive(Debug, Default)]
pub struct MotionExtensionSerializer;

impl ExtensionSerializer for MotionExtensionSerializer {
    fn write_to(&self, buf: &mut [u8], ev: &ExtensionValues) -> usize {
        let Some(motion) = ev.user_values.get::<MotionExtension>() else {
            return 0;
        };
        if buf.len() < MOTION_EXTENSION_BYTES {
            return 0;
        }
        buf[..MOTION_EXTENSION_BYTES].copy_from_slice(&motion.encode());
        MOTION_EXTENSION_BYTES
    }

    fn parse_value(&self, buf: &[u8], ev: &mut ExtensionValues) -> bool {
        let Some(motion) = MotionExtension::decode(buf) else {
            return false;
        };
        ev.user_values.set(motion);
        true
    }

    fn is_video(&self) -> bool {
        true
    }

    fn is_audio(&self) -> bool {
        false
    }

    fn requires_two_byte_form(&self, _ev: &ExtensionValues) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coco80_table_round_trips_and_matches_indices() {
        assert_eq!(COCO80_LABELS.len(), 80);
        assert_eq!(COCO80_LABELS[0], "person");
        assert_eq!(COCO80_LABELS[16], "dog");
        assert_eq!(COCO80_LABELS[79], "toothbrush");
        for (index, &name) in COCO80_LABELS.iter().enumerate() {
            let ext = MotionExtension::from_coco_index(index as u8).unwrap();
            assert_eq!(ext.code(), MOTION_COCO_OFFSET + index as u32);
            assert_eq!(ext.coco_index(), Some(index as u8));
            assert_eq!(ext.label(), Some(name));
            assert_eq!(MotionExtension::from_label(name), Some(ext));
        }
        assert_eq!(MotionExtension::from_coco_index(80), None);
        assert_eq!(
            MotionExtension::from_label("HAIR_DRYER"),
            Some(MotionExtension(80))
        );
    }

    #[test]
    fn reserved_and_special_codes_round_trip() {
        assert_eq!(MotionExtension::NONE.label(), None);
        assert!(!MotionExtension::NONE.is_active());
        assert_eq!(MotionExtension::GENERIC.label(), Some("motion"));
        assert_eq!(MotionExtension(82).label(), Some("vehicle"));
        assert_eq!(MotionExtension(89).label(), Some("tamper"));
        assert_eq!(MotionExtension(90).label(), None);
        assert_eq!(MotionExtension(100_000).label(), None);
        assert_eq!(MotionExtension(u32::MAX - 1).label(), None);
        assert_eq!(MotionExtension::OTHER.label(), Some("other"));
        assert_eq!(
            MotionExtension::from_label("doorbell_press"),
            Some(MotionExtension(MOTION_DOORBELL_PRESS))
        );
        assert_eq!(
            hint_flags_to_motion(HINT_MOTION | HINT_VEHICLE | HINT_PERSON),
            MotionExtension(2)
        );
        assert_eq!(hint_flags_to_motion(0), MotionExtension::NONE);
    }

    #[test]
    fn serializer_accepts_only_four_byte_big_endian_payloads() {
        let serializer = MotionExtensionSerializer;
        let mut src = ExtensionValues::default();
        src.user_values.set(MotionExtension(0x0102_0304));
        let mut buf = [0u8; 4];
        assert_eq!(serializer.write_to(&mut buf, &src), 4);
        assert_eq!(buf, [0x01, 0x02, 0x03, 0x04]);

        let mut dst = ExtensionValues::default();
        assert!(serializer.parse_value(&buf, &mut dst));
        assert_eq!(
            MotionExtension::from_extension_values(&dst),
            Some(MotionExtension(0x0102_0304))
        );
        assert!(!serializer.parse_value(&[], &mut dst));
        assert!(!serializer.parse_value(&[1], &mut dst));
        assert!(!serializer.parse_value(&[1, 2, 3], &mut dst));
        assert!(!serializer.parse_value(&[1, 2, 3, 4, 5], &mut dst));
    }
}
