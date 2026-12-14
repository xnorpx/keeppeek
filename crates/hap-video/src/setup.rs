//! HomeKit setup URI, Bonjour TXT records, PIN validation, and QR SVG renderer.
//!
//! This module builds `X-HM://` HomeKit setup URIs, computes the Bonjour `sh`
//! setup hash and TXT key-value pairs, enforces the HAP section 4.2.1.2 banned
//! PIN blocklist, and renders a Version 2 ECC Level M (25x25) QR code SVG for
//! alphanumeric setup URIs.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha512};
use std::{error::Error as StdError, fmt};

const SETUP_URI_PREFIX: &str = "X-HM://";
const SETUP_PAYLOAD_WIDTH: usize = 9;
const SUPPORTS_IP_FLAG: u64 = 1 << 28;
const BANNED_CODES: [u32; 12] = [
    0, 11_111_111, 22_222_222, 33_333_333, 44_444_444, 55_555_555, 66_666_666, 77_777_777,
    88_888_888, 99_999_999, 12_345_678, 87_654_321,
];

/// HAP accessory category identifier advertised in Bonjour and setup URIs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum AccessoryCategory {
    /// HomeKit Bridge (`ci=2`).
    Bridge = 2,
    /// Standalone IP Camera (`ci=17`).
    IpCamera = 17,
}

/// Six-byte HAP accessory identifier formatted as `AA:BB:CC:DD:EE:FF`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessoryId([u8; 6]);

impl AccessoryId {
    /// Creates an accessory identifier from six raw address bytes.
    pub const fn new(bytes: [u8; 6]) -> Self {
        Self(bytes)
    }

    /// Parses a colon-separated `AA:BB:CC:DD:EE:FF` accessory identifier.
    ///
    /// # Errors
    ///
    /// Returns [`SetupError::InvalidAccessoryId`] if the format is invalid.
    pub fn parse(value: &str) -> Result<Self, SetupError> {
        let mut parts = value.split(':');
        let mut bytes = [0_u8; 6];
        for slot in &mut bytes {
            let part = parts.next().ok_or(SetupError::InvalidAccessoryId)?;
            if part.len() != 2 {
                return Err(SetupError::InvalidAccessoryId);
            }
            *slot = u8::from_str_radix(part, 16).map_err(|_| SetupError::InvalidAccessoryId)?;
        }
        if parts.next().is_some() {
            return Err(SetupError::InvalidAccessoryId);
        }
        Ok(Self(bytes))
    }

    /// Returns the six raw identifier bytes.
    pub const fn as_bytes(&self) -> &[u8; 6] {
        &self.0
    }
}

impl fmt::Display for AccessoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }
}

/// Validated 8-digit HomeKit setup PIN (`XXX-XX-XXX`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SetupCode(u32);

impl SetupCode {
    /// Parses a `XXX-XX-XXX` setup code and rejects HAP section 4.2.1.2 banned PINs.
    ///
    /// # Errors
    ///
    /// Returns [`SetupError::InvalidCode`] for malformed formatting or
    /// [`SetupError::UnsafeCode`] for a prohibited PIN.
    pub fn parse(value: &str) -> Result<Self, SetupError> {
        let bytes = value.as_bytes();
        if bytes.len() != 10 || bytes[3] != b'-' || bytes[6] != b'-' {
            return Err(SetupError::InvalidCode);
        }
        let mut code = 0_u32;
        for (index, &byte) in bytes.iter().enumerate() {
            if index == 3 || index == 6 {
                continue;
            }
            if !byte.is_ascii_digit() {
                return Err(SetupError::InvalidCode);
            }
            code = code * 10 + u32::from(byte - b'0');
        }
        if Self::is_banned(code) {
            return Err(SetupError::UnsafeCode);
        }
        Ok(Self(code))
    }

    /// Returns whether `code` is prohibited by HAP section 4.2.1.2.
    pub fn is_banned(code: u32) -> bool {
        code > 99_999_999 || BANNED_CODES.contains(&code)
    }

    /// Returns the numeric 8-digit PIN value.
    pub const fn as_u32(self) -> u32 {
        self.0
    }

    /// Formats the PIN in canonical `XXX-XX-XXX` form.
    pub fn formatted(self) -> String {
        let a = self.0 / 100_000;
        let b = (self.0 / 1_000) % 100;
        let c = self.0 % 1_000;
        format!("{a:03}-{b:02}-{c:03}")
    }
}

impl fmt::Debug for SetupCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SetupCode([redacted])")
    }
}

/// Four-character uppercase alphanumeric HomeKit setup identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupId(String);

impl SetupId {
    /// Parses a four-character uppercase ASCII alphanumeric setup identifier.
    ///
    /// # Errors
    ///
    /// Returns [`SetupError::InvalidSetupId`] if length or characters are invalid.
    pub fn parse(value: &str) -> Result<Self, SetupError> {
        if value.len() != 4
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
        {
            return Err(SetupError::InvalidSetupId);
        }
        Ok(Self(value.to_owned()))
    }

    /// Returns the four-character identifier string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Whether the accessory is available for initial Pair Setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum BonjourStatus {
    /// Accessory is already paired (`sf=0`).
    Paired = 0,
    /// Accessory is discoverable for initial pairing (`sf=1`).
    NotPaired = 1,
}

/// Stable setup material used by QR generation and HAP discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupPayload {
    code: SetupCode,
    setup_id: SetupId,
    accessory_id: AccessoryId,
    category: AccessoryCategory,
}

impl SetupPayload {
    /// Creates a setup payload from validated HomeKit setup material.
    pub const fn new(
        code: SetupCode,
        setup_id: SetupId,
        accessory_id: AccessoryId,
        category: AccessoryCategory,
    ) -> Self {
        Self {
            code,
            setup_id,
            accessory_id,
            category,
        }
    }

    /// Returns the setup PIN.
    pub const fn code(&self) -> SetupCode {
        self.code
    }

    /// Returns the setup identifier.
    pub const fn setup_id(&self) -> &SetupId {
        &self.setup_id
    }

    /// Returns the stable accessory identifier.
    pub const fn accessory_id(&self) -> AccessoryId {
        self.accessory_id
    }

    /// Returns the HomeKit setup URI (`X-HM://...`, 20 characters).
    pub fn uri(&self) -> String {
        let payload =
            u64::from(self.code.0) | SUPPORTS_IP_FLAG | (u64::from(self.category as u8) << 31);
        format!(
            "{SETUP_URI_PREFIX}{payload:0>width$}{}",
            self.setup_id.0,
            payload = base36(payload),
            width = SETUP_PAYLOAD_WIDTH,
        )
    }

    /// Computes the Bonjour `sh` setup hash (`base64(SHA-512(setup_id + id)[0..4])`).
    pub fn setup_hash(&self) -> String {
        let digest = Sha512::digest(format!("{}{}", self.setup_id.0, self.accessory_id));
        STANDARD.encode(&digest[..4])
    }

    /// Returns the HAP Bonjour TXT record entries as `key=value` strings.
    pub fn bonjour_txt(
        &self,
        name: &str,
        configuration_number: u32,
        status: BonjourStatus,
    ) -> Vec<String> {
        self.bonjour_txt_pairs(name, configuration_number, status)
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect()
    }

    /// Returns the HAP Bonjour TXT record entries as `(key, value)` pairs.
    pub fn bonjour_txt_pairs(
        &self,
        name: &str,
        configuration_number: u32,
        status: BonjourStatus,
    ) -> Vec<(&'static str, String)> {
        vec![
            ("c#", configuration_number.to_string()),
            ("ff", "0".to_owned()),
            ("id", self.accessory_id.to_string()),
            ("md", name.to_owned()),
            ("pv", "1.1".to_owned()),
            ("s#", "1".to_owned()),
            ("sf", (status as u8).to_string()),
            ("ci", (self.category as u8).to_string()),
            ("sh", self.setup_hash()),
        ]
    }

    /// Renders a Version 2 ECC Level M (25x25) QR code SVG for this setup URI.
    pub fn qr_svg(&self) -> String {
        render_qr_svg(&self.uri())
            .expect("HomeKit setup URI always fits Version 2 ECC Level M alphanumeric QR")
    }
}

/// Failure returned when parsing setup material or rendering a QR code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupError {
    /// Setup code did not use `XXX-XX-XXX` digits.
    InvalidCode,
    /// Setup code is prohibited by HAP section 4.2.1.2.
    UnsafeCode,
    /// Setup identifier was not four uppercase alphanumeric characters.
    InvalidSetupId,
    /// Accessory identifier did not use `AA:BB:CC:DD:EE:FF` hex.
    InvalidAccessoryId,
    /// QR input contained non-alphanumeric characters or exceeded 38 chars.
    InvalidQrInput,
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCode => f.write_str("setup code must use XXX-XX-XXX digits"),
            Self::UnsafeCode => f.write_str("setup code is prohibited by HAP"),
            Self::InvalidSetupId => {
                f.write_str("setup identifier must contain four uppercase letters or digits")
            }
            Self::InvalidAccessoryId => {
                f.write_str("accessory identifier must use AA:BB:CC:DD:EE:FF hex")
            }
            Self::InvalidQrInput => {
                f.write_str("QR payload must be at most 38 QR alphanumeric characters")
            }
        }
    }
}

impl StdError for SetupError {}

fn base36(mut value: u64) -> String {
    const DIGITS: &[u8; 36] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let mut encoded = [b'0'; 13];
    let mut offset = encoded.len();
    while value != 0 {
        offset -= 1;
        encoded[offset] = DIGITS[(value % 36) as usize];
        value /= 36;
    }
    String::from_utf8(encoded[offset..].to_vec()).expect("base36 output is ASCII")
}

const QR_SIZE: usize = 25;
const QR_QUIET_ZONE: usize = 4;
const QR_DATA_CODEWORDS: usize = 28;
const QR_EC_CODEWORDS: usize = 16;
const QR_MAX_ALNUM_CHARS: usize = 38;

/// Renders a Version 2 ECC Level M (25x25) QR code SVG for an alphanumeric string.
///
/// # Errors
///
/// Returns [`SetupError::InvalidQrInput`] if `payload` exceeds 38 characters
/// or contains characters outside the ISO/IEC 18004 alphanumeric table.
pub fn render_qr_svg(payload: &str) -> Result<String, SetupError> {
    let matrix = encode_qr_v2_m_matrix(payload)?;
    let total = QR_SIZE + 2 * QR_QUIET_ZONE;
    let mut path = String::new();
    for (row, line) in matrix.iter().enumerate() {
        for (col, &dark) in line.iter().enumerate() {
            if dark {
                let x = col + QR_QUIET_ZONE;
                let y = row + QR_QUIET_ZONE;
                path.push_str(&format!("M{x},{y}h1v1h-1z"));
            }
        }
    }
    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {total} {total}" shape-rendering="crispEdges"><rect width="{total}" height="{total}" fill="#fff"/><path fill="#000" d="{path}"/></svg>"##
    ))
}

fn encode_qr_v2_m_matrix(payload: &str) -> Result<[[bool; QR_SIZE]; QR_SIZE], SetupError> {
    let data = encode_alphanumeric_data(payload)?;
    let ec = rs_encode_16(&data);
    let mut codewords = [0_u8; QR_DATA_CODEWORDS + QR_EC_CODEWORDS];
    codewords[..QR_DATA_CODEWORDS].copy_from_slice(&data);
    codewords[QR_DATA_CODEWORDS..].copy_from_slice(&ec);

    let (base, is_function) = build_function_patterns();
    let placed = place_codewords(base, &is_function, &codewords);

    let mut best_matrix = placed;
    let mut best_penalty = u32::MAX;
    for mask in 0..8_u8 {
        let mut candidate = apply_mask(&placed, &is_function, mask);
        write_format_bits(&mut candidate, mask);
        let penalty = evaluate_penalty(&candidate);
        if penalty < best_penalty {
            best_penalty = penalty;
            best_matrix = candidate;
        }
    }
    Ok(best_matrix)
}

fn alnum_value(byte: u8) -> Option<u16> {
    match byte {
        b'0'..=b'9' => Some(u16::from(byte - b'0')),
        b'A'..=b'Z' => Some(u16::from(byte - b'A') + 10),
        b' ' => Some(36),
        b'$' => Some(37),
        b'%' => Some(38),
        b'*' => Some(39),
        b'+' => Some(40),
        b'-' => Some(41),
        b'.' => Some(42),
        b'/' => Some(43),
        b':' => Some(44),
        _ => None,
    }
}

fn encode_alphanumeric_data(payload: &str) -> Result<[u8; QR_DATA_CODEWORDS], SetupError> {
    let bytes = payload.as_bytes();
    if bytes.len() > QR_MAX_ALNUM_CHARS {
        return Err(SetupError::InvalidQrInput);
    }
    let mut bits = Vec::with_capacity(QR_DATA_CODEWORDS * 8);
    push_bits(&mut bits, 0b0010, 4);
    let len = u16::try_from(bytes.len()).map_err(|_| SetupError::InvalidQrInput)?;
    push_bits(&mut bits, len, 9);

    let (pairs, remainder) = bytes.as_chunks::<2>();
    for pair in pairs {
        let first = alnum_value(pair[0]).ok_or(SetupError::InvalidQrInput)?;
        let second = alnum_value(pair[1]).ok_or(SetupError::InvalidQrInput)?;
        push_bits(&mut bits, first * 45 + second, 11);
    }
    if let [last] = remainder {
        let value = alnum_value(*last).ok_or(SetupError::InvalidQrInput)?;
        push_bits(&mut bits, value, 6);
    }

    let capacity_bits = QR_DATA_CODEWORDS * 8;
    let terminator = (capacity_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, terminator);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }

    let mut out = [0_u8; QR_DATA_CODEWORDS];
    let byte_count = bits.len() / 8;
    for i in 0..byte_count {
        let mut value = 0_u8;
        for bit in 0..8 {
            value = (value << 1) | u8::from(bits[i * 8 + bit]);
        }
        out[i] = value;
    }
    let pads = [0xec_u8, 0x11_u8];
    for (idx, slot) in out[byte_count..].iter_mut().enumerate() {
        *slot = pads[idx % 2];
    }
    Ok(out)
}

fn push_bits(bits: &mut Vec<bool>, value: u16, width: usize) {
    for shift in (0..width).rev() {
        bits.push(((value >> shift) & 1) != 0);
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut acc = 0_u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            acc ^= a;
        }
        let carry = a & 0x80;
        a <<= 1;
        if carry != 0 {
            a ^= 0x1d;
        }
        b >>= 1;
    }
    acc
}

fn rs_generator_16() -> [u8; QR_EC_CODEWORDS] {
    let mut coeffs = [0_u8; QR_EC_CODEWORDS];
    coeffs[QR_EC_CODEWORDS - 1] = 1;
    let mut root = 1_u8;
    for _ in 0..QR_EC_CODEWORDS {
        for j in 0..QR_EC_CODEWORDS {
            coeffs[j] = gf_mul(coeffs[j], root);
            if j + 1 < QR_EC_CODEWORDS {
                coeffs[j] ^= coeffs[j + 1];
            }
        }
        root = gf_mul(root, 2);
    }
    coeffs
}

fn rs_encode_16(data: &[u8; QR_DATA_CODEWORDS]) -> [u8; QR_EC_CODEWORDS] {
    let generator = rs_generator_16();
    let mut rem = [0_u8; QR_EC_CODEWORDS];
    for &byte in data {
        let factor = byte ^ rem[0];
        rem.copy_within(1..QR_EC_CODEWORDS, 0);
        rem[QR_EC_CODEWORDS - 1] = 0;
        for j in 0..QR_EC_CODEWORDS {
            rem[j] ^= gf_mul(generator[j], factor);
        }
    }
    rem
}

fn build_function_patterns() -> ([[bool; QR_SIZE]; QR_SIZE], [[bool; QR_SIZE]; QR_SIZE]) {
    let mut modules = [[false; QR_SIZE]; QR_SIZE];
    let mut is_func = [[false; QR_SIZE]; QR_SIZE];

    for (top, left) in [(0_isize, 0_isize), (0, 18), (18, 0)] {
        draw_finder(&mut modules, &mut is_func, top, left);
    }
    draw_alignment(&mut modules, &mut is_func, 18, 18);

    for i in 8..17 {
        let dark = i % 2 == 0;
        modules[6][i] = dark;
        is_func[6][i] = true;
        modules[i][6] = dark;
        is_func[i][6] = true;
    }

    // Reserve format information cells and place the mandatory dark module.
    is_func[8][..=8].fill(true);
    for row in &mut is_func[..=8] {
        row[8] = true;
    }
    is_func[8][17..QR_SIZE].fill(true);
    for row in &mut is_func[17..QR_SIZE] {
        row[8] = true;
    }
    modules[17][8] = true;
    (modules, is_func)
}

fn draw_finder(
    modules: &mut [[bool; QR_SIZE]; QR_SIZE],
    is_func: &mut [[bool; QR_SIZE]; QR_SIZE],
    top: isize,
    left: isize,
) {
    for dr in -1..=7 {
        for dc in -1..=7 {
            let r = top + dr;
            let c = left + dc;
            if (0..QR_SIZE as isize).contains(&r) && (0..QR_SIZE as isize).contains(&c) {
                let in_outer = (0..=6).contains(&dr) && (0..=6).contains(&dc);
                let on_border = dr == 0 || dr == 6 || dc == 0 || dc == 6;
                let in_core = (2..=4).contains(&dr) && (2..=4).contains(&dc);
                modules[r as usize][c as usize] = in_outer && (on_border || in_core);
                is_func[r as usize][c as usize] = true;
            }
        }
    }
}

fn draw_alignment(
    modules: &mut [[bool; QR_SIZE]; QR_SIZE],
    is_func: &mut [[bool; QR_SIZE]; QR_SIZE],
    center_r: usize,
    center_c: usize,
) {
    for dr in -2_isize..=2 {
        for dc in -2_isize..=2 {
            let r = (center_r as isize + dr) as usize;
            let c = (center_c as isize + dc) as usize;
            let dist = dr.abs().max(dc.abs());
            modules[r][c] = dist == 0 || dist == 2;
            is_func[r][c] = true;
        }
    }
}

fn place_codewords(
    mut modules: [[bool; QR_SIZE]; QR_SIZE],
    is_func: &[[bool; QR_SIZE]; QR_SIZE],
    codewords: &[u8; QR_DATA_CODEWORDS + QR_EC_CODEWORDS],
) -> [[bool; QR_SIZE]; QR_SIZE] {
    let mut bit_index = 0_usize;
    let total_bits = codewords.len() * 8;
    let mut upward = true;
    let mut right = (QR_SIZE - 1) as isize;
    while right >= 1 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..QR_SIZE {
            let row = if upward { QR_SIZE - 1 - step } else { step };
            for dx in 0..=1_isize {
                let col = (right - dx) as usize;
                if !is_func[row][col] {
                    let dark = if bit_index < total_bits {
                        ((codewords[bit_index / 8] >> (7 - (bit_index % 8))) & 1) != 0
                    } else {
                        false
                    };
                    modules[row][col] = dark;
                    bit_index += 1;
                }
            }
        }
        upward = !upward;
        right -= 2;
    }
    modules
}

fn apply_mask(
    modules: &[[bool; QR_SIZE]; QR_SIZE],
    is_func: &[[bool; QR_SIZE]; QR_SIZE],
    mask: u8,
) -> [[bool; QR_SIZE]; QR_SIZE] {
    let mut out = *modules;
    for r in 0..QR_SIZE {
        for c in 0..QR_SIZE {
            if !is_func[r][c] && mask_bit(mask, r, c) {
                out[r][c] = !out[r][c];
            }
        }
    }
    out
}

const fn mask_bit(mask: u8, r: usize, c: usize) -> bool {
    match mask {
        0 => (r + c).is_multiple_of(2),
        1 => r.is_multiple_of(2),
        2 => c.is_multiple_of(3),
        3 => (r + c).is_multiple_of(3),
        4 => (r / 2 + c / 3).is_multiple_of(2),
        5 => ((r * c) % 2) + ((r * c) % 3) == 0,
        6 => (((r * c) % 2) + ((r * c) % 3)).is_multiple_of(2),
        _ => (((r + c) % 2) + ((r * c) % 3)).is_multiple_of(2),
    }
}

fn format_bits_for_level_m(mask: u8) -> u16 {
    let data = u16::from(mask & 0x07); // Level M indicator is 0b00.
    let mut rem = data << 10;
    for bit in (10..15).rev() {
        if ((rem >> bit) & 1) != 0 {
            rem ^= 0x537 << (bit - 10);
        }
    }
    ((data << 10) | rem) ^ 0x5412
}

fn write_format_bits(modules: &mut [[bool; QR_SIZE]; QR_SIZE], mask: u8) {
    let bits = format_bits_for_level_m(mask);
    let top_left = [
        (0, 8),
        (1, 8),
        (2, 8),
        (3, 8),
        (4, 8),
        (5, 8),
        (7, 8),
        (8, 8),
        (8, 7),
        (8, 5),
        (8, 4),
        (8, 3),
        (8, 2),
        (8, 1),
        (8, 0),
    ];
    let split = [
        (8, 24),
        (8, 23),
        (8, 22),
        (8, 21),
        (8, 20),
        (8, 19),
        (8, 18),
        (8, 17),
        (18, 8),
        (19, 8),
        (20, 8),
        (21, 8),
        (22, 8),
        (23, 8),
        (24, 8),
    ];
    for i in 0..15 {
        let dark = ((bits >> i) & 1) != 0;
        let (r1, c1) = top_left[i];
        let (r2, c2) = split[i];
        modules[r1][c1] = dark;
        modules[r2][c2] = dark;
    }
}

fn evaluate_penalty(modules: &[[bool; QR_SIZE]; QR_SIZE]) -> u32 {
    let mut penalty = 0_u32;
    for row in modules {
        penalty += line_run_penalty(row.iter().copied());
        penalty += finder_like_penalty(row.iter().copied());
    }
    for c in 0..QR_SIZE {
        penalty += line_run_penalty(modules.iter().map(|row| row[c]));
        penalty += finder_like_penalty(modules.iter().map(|row| row[c]));
    }
    for r in 0..QR_SIZE - 1 {
        for c in 0..QR_SIZE - 1 {
            let color = modules[r][c];
            if color == modules[r][c + 1]
                && color == modules[r + 1][c]
                && color == modules[r + 1][c + 1]
            {
                penalty += 3;
            }
        }
    }
    let dark_count = modules.iter().flatten().filter(|&&cell| cell).count() as i32;
    let total = (QR_SIZE * QR_SIZE) as i32;
    let k = ((dark_count * 20 - total * 10).abs() / total) as u32;
    penalty + k * 10
}

fn line_run_penalty(iter: impl Iterator<Item = bool>) -> u32 {
    let mut penalty = 0_u32;
    let mut prev = None;
    let mut run = 0_u32;
    for cell in iter {
        if prev == Some(cell) {
            run += 1;
        } else {
            if run >= 5 {
                penalty += run - 2;
            }
            prev = Some(cell);
            run = 1;
        }
    }
    if run >= 5 {
        penalty += run - 2;
    }
    penalty
}

fn finder_like_penalty(iter: impl Iterator<Item = bool>) -> u32 {
    let line: Vec<bool> = iter.collect();
    let p1 = [
        true, false, true, true, true, false, true, false, false, false, false,
    ];
    let p2 = [
        false, false, false, false, true, false, true, true, true, false, true,
    ];
    line.windows(11)
        .filter(|window| *window == p1 || *window == p2)
        .count() as u32
        * 40
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_homekit_setup_uri_and_bonjour_txt_vector() {
        let payload = SetupPayload::new(
            SetupCode::parse("031-45-154").unwrap(),
            SetupId::parse("7U1H").unwrap(),
            AccessoryId::parse("CC:22:3D:E3:CE:F6").unwrap(),
            AccessoryCategory::Bridge,
        );

        assert_eq!(payload.uri(), "X-HM://0023ISYWY7U1H");
        assert_eq!(payload.setup_hash(), "KW9mHw==");
        assert_eq!(
            payload.bonjour_txt("KeepPeek", 1, BonjourStatus::NotPaired),
            [
                "c#=1",
                "ff=0",
                "id=CC:22:3D:E3:CE:F6",
                "md=KeepPeek",
                "pv=1.1",
                "s#=1",
                "sf=1",
                "ci=2",
                "sh=KW9mHw==",
            ]
        );
    }

    #[test]
    fn rejects_invalid_and_banned_setup_codes_and_redacts_debug() {
        assert_eq!(SetupCode::parse("03145154"), Err(SetupError::InvalidCode));
        for banned in ["000-00-000", "111-11-111", "123-45-678", "876-54-321"] {
            assert_eq!(SetupCode::parse(banned), Err(SetupError::UnsafeCode));
        }
        assert_eq!(SetupId::parse("abcd"), Err(SetupError::InvalidSetupId));
        let valid = SetupCode::parse("031-45-154").unwrap();
        assert_eq!(valid.formatted(), "031-45-154");
        assert!(!format!("{valid:?}").contains("031"));
    }

    #[test]
    fn renders_valid_scannable_v2_m_qr_svg_with_zero_rs_syndrome() {
        let payload = SetupPayload::new(
            SetupCode::parse("031-45-154").unwrap(),
            SetupId::parse("7U1H").unwrap(),
            AccessoryId::new([0xCC, 0x22, 0x3D, 0xE3, 0xCE, 0xF6]),
            AccessoryCategory::IpCamera,
        );
        let uri = payload.uri();
        assert_eq!(uri.len(), 20);

        let svg = payload.qr_svg();
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("viewBox=\"0 0 33 33\""));
        assert!(svg.ends_with("</svg>"));

        // Independently decode the matrix, verify format BCH, RS syndrome, and payload.
        let matrix = encode_qr_v2_m_matrix(&uri).unwrap();
        assert!(matrix[17][8], "dark module must be set");
        let mut format = 0_u16;
        let coords = [
            (0, 8),
            (1, 8),
            (2, 8),
            (3, 8),
            (4, 8),
            (5, 8),
            (7, 8),
            (8, 8),
            (8, 7),
            (8, 5),
            (8, 4),
            (8, 3),
            (8, 2),
            (8, 1),
            (8, 0),
        ];
        for (i, &(r, c)) in coords.iter().enumerate() {
            if matrix[r][c] {
                format |= 1 << i;
            }
        }
        let unmasked_format = format ^ 0x5412;
        assert_eq!(unmasked_format >> 13, 0b00, "ECC level must be M");
        let mask = ((unmasked_format >> 10) & 0x07) as u8;
        assert_eq!(format, format_bits_for_level_m(mask));

        let (_, is_func) = build_function_patterns();
        let unmasked = apply_mask(&matrix, &is_func, mask);
        let mut bits = Vec::new();
        let mut upward = true;
        let mut right = (QR_SIZE - 1) as isize;
        while right >= 1 {
            if right == 6 {
                right -= 1;
            }
            for step in 0..QR_SIZE {
                let row = if upward { QR_SIZE - 1 - step } else { step };
                for dx in 0..=1_isize {
                    let col = (right - dx) as usize;
                    if !is_func[row][col] {
                        bits.push(unmasked[row][col]);
                    }
                }
            }
            upward = !upward;
            right -= 2;
        }
        assert_eq!(bits.len(), 359);
        let mut codewords = [0_u8; 44];
        for i in 0..44 {
            for b in 0..8 {
                codewords[i] = (codewords[i] << 1) | u8::from(bits[i * 8 + b]);
            }
        }
        // Verify all 16 Reed-Solomon syndromes evaluate to zero at alpha^0..alpha^15.
        let mut alpha = 1_u8;
        for _ in 0..16 {
            let mut eval = 0_u8;
            for &cw in &codewords {
                eval = gf_mul(eval, alpha) ^ cw;
            }
            assert_eq!(eval, 0, "Reed-Solomon syndrome must be zero");
            alpha = gf_mul(alpha, 2);
        }

        // Decode mode (4 bits) and length (9 bits) and alphanumeric pairs back to URI.
        let read = |start: usize, len: usize| -> u16 {
            let mut val = 0_u16;
            for i in 0..len {
                val = (val << 1) | u16::from(bits[start + i]);
            }
            val
        };
        assert_eq!(read(0, 4), 0b0010);
        assert_eq!(read(4, 9), 20);
        const ALNUM: &[u8; 45] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:";
        let mut decoded = String::new();
        let mut pos = 13;
        for _ in 0..10 {
            let pair = read(pos, 11);
            pos += 11;
            decoded.push(ALNUM[(pair / 45) as usize] as char);
            decoded.push(ALNUM[(pair % 45) as usize] as char);
        }
        assert_eq!(decoded, uri);
    }
}
