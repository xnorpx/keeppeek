/// Little-endian wire magic for standard Baichuan headers.
pub const BC_MAGIC: u32 = 0x0ABC_DEF0;

pub const BC_MAGIC_BYTES: [u8; 4] = [0xf0, 0xde, 0xbc, 0x0a];

/// Reversed-endian magic in JPEG snapshot reply headers.
pub const JPEG_MAGIC: u32 = 0x0FED_CBA0;

pub const JPEG_MAGIC_BYTES: [u8; 4] = [0xa0, 0xcb, 0xed, 0x0f];

pub(crate) const fn is_header_magic(magic: u32) -> bool {
    magic == BC_MAGIC || magic == JPEG_MAGIC
}

pub(crate) fn has_header_magic(data: &[u8]) -> bool {
    data.starts_with(&BC_MAGIC_BYTES) || data.starts_with(&JPEG_MAGIC_BYTES)
}

pub const HEADER_LEN_SHORT: usize = 20;

/// Header length with the 4-byte extension field.
pub const HEADER_LEN_EXTENDED: usize = 24;

// The header packs `response_code` (bytes 16..18 LE) and `class` (bytes 18..20 LE)
// into `status_class = (class << 16) | response_code`. The class selects header length
// and payload format.

/// Legacy binary class (20-byte header, no extension field).
pub const BC_CLASS_LEGACY: u16 = 0x6514;

/// Modern XML class without extension (20-byte header) for nonce replies, pings, and
/// simple messages.
pub const BC_CLASS_MODERN_SHORT: u16 = 0x6614;

/// Modern XML class with extension (24-byte header, includes `payload_offset`).
pub const BC_CLASS_MODERN_EXT: u16 = 0x6414;

#[inline]
pub const fn make_status(class: u16, response_code: u16) -> u32 {
    ((class as u32) << 16) | (response_code as u32)
}
