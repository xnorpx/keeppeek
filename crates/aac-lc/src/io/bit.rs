//! High-throughput MSB-first bitstream reader for AAC-LC frames.

use std::io;

#[cold]
#[inline(never)]
pub fn end_of_bitstream_error<T>() -> io::Result<T> {
    Err(io::Error::other("unexpected end of bitstream"))
}

/// MSB-first bit reader backed by a 64-bit refillable bit cache.
///
/// Invariant: the top `n_bits_left` bits of `bits` hold the next unread bits,
/// all lower `64 - n_bits_left` bits are zero, and
/// `cur_bit = (next_byte << 3) - n_bits_left as usize`.
pub struct BitReaderLtr<'a> {
    buf: &'a [u8],
    next_byte: usize,
    bits: u64,
    n_bits_left: u32,
}

impl<'a> BitReaderLtr<'a> {
    /// Creates a new reader positioned at bit 0 of `buf`.
    #[inline(always)]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            next_byte: 0,
            bits: 0,
            n_bits_left: 0,
        }
    }

    /// Returns the total unread bits remaining in the underlying buffer.
    #[inline(always)]
    pub const fn bits_left(&self) -> u64 {
        ((self.buf.len() - self.next_byte) as u64) * 8 + self.n_bits_left as u64
    }

    /// Returns the current left-aligned 64-bit cache.
    #[inline(always)]
    pub const fn get_bits(&self) -> u64 {
        self.bits
    }

    /// Returns the number of valid bits currently cached.
    #[inline(always)]
    pub const fn num_bits_left(&self) -> u32 {
        self.n_bits_left
    }

    /// Replaces the cache with `(bits, n_bits_left)` after register-hoisted reads.
    #[inline(always)]
    pub fn set_cache(&mut self, bits: u64, n_bits_left: u32) {
        debug_assert!(n_bits_left <= 64 && (n_bits_left as usize) <= (self.next_byte << 3));
        self.bits = bits;
        self.n_bits_left = n_bits_left;
    }

    /// Refills local register copies `(bits, n_bits)` directly from the underlying buffer.
    #[inline(always)]
    pub fn refill_regs(&mut self, bits: &mut u64, n_bits: &mut u32) {
        let cur_bit = (self.next_byte << 3).wrapping_sub(*n_bits as usize);
        let byte_idx = cur_bit >> 3;
        let bit_off = (cur_bit & 7) as u32;
        if let Some(chunk_slice) = self.buf.get(byte_idx..byte_idx.wrapping_add(8)) {
            let chunk: [u8; 8] = chunk_slice.try_into().expect("8-byte slice fits [u8; 8]");
            *bits = u64::from_be_bytes(chunk).wrapping_shl(bit_off);
            *n_bits = 64u32.wrapping_sub(bit_off);
            self.next_byte = byte_idx.wrapping_add(8);
        } else {
            self.refill_tail_regs(byte_idx, bit_off, bits, n_bits);
        }
    }

    #[cold]
    #[inline(never)]
    fn refill_tail_regs(
        &mut self,
        byte_idx: usize,
        bit_off: u32,
        bits: &mut u64,
        n_bits: &mut u32,
    ) {
        let rem = self.buf.len().saturating_sub(byte_idx);
        let mut tmp = [0u8; 8];
        tmp[..rem].copy_from_slice(&self.buf[byte_idx..byte_idx + rem]);
        *bits = u64::from_be_bytes(tmp).wrapping_shl(bit_off);
        *n_bits = ((rem as u32) << 3).saturating_sub(bit_off);
        self.next_byte = self.buf.len();
    }

    /// Refills the bit cache to 57..=64 bits when at least 8 unread bytes remain.
    #[inline(always)]
    pub fn refill(&mut self) {
        let mut bits = self.bits;
        let mut n_bits = self.n_bits_left;
        self.refill_regs(&mut bits, &mut n_bits);
        self.bits = bits;
        self.n_bits_left = n_bits;
    }

    /// Discards 0..=7 bits to align the reader to the next byte boundary.
    #[inline(always)]
    pub const fn realign(&mut self) {
        let skip = self.n_bits_left & 7;
        self.bits <<= skip;
        self.n_bits_left -= skip;
    }

    /// Skips `num_bits` bits from the stream.
    #[inline(always)]
    pub fn ignore_bits(&mut self, num_bits: u32) -> io::Result<()> {
        if num_bits <= self.n_bits_left {
            if num_bits == 64 {
                self.bits = 0;
                self.n_bits_left = 0;
            } else {
                self.bits <<= num_bits;
                self.n_bits_left -= num_bits;
            }
            return Ok(());
        }

        let cur_bit = (self.next_byte << 3) - (self.n_bits_left as usize);
        let Some(target_bit) = cur_bit.checked_add(num_bits as usize) else {
            return end_of_bitstream_error();
        };
        if target_bit > (self.buf.len() << 3) {
            return end_of_bitstream_error();
        }
        let byte_idx = target_bit >> 3;
        let bit_off = (target_bit & 7) as u32;
        if bit_off == 0 {
            self.next_byte = byte_idx;
            self.bits = 0;
            self.n_bits_left = 0;
        } else {
            let b = self.buf[byte_idx];
            self.next_byte = byte_idx + 1;
            self.bits = u64::from(b) << (56 + bit_off);
            self.n_bits_left = 8 - bit_off;
        }
        Ok(())
    }

    /// Reads a single bit as a boolean.
    #[inline(always)]
    pub fn read_bool(&mut self) -> io::Result<bool> {
        if self.n_bits_left == 0 {
            self.refill();
            if self.n_bits_left == 0 {
                return end_of_bitstream_error();
            }
        }
        let bit = (self.bits as i64) < 0;
        self.bits <<= 1;
        self.n_bits_left -= 1;
        Ok(bit)
    }

    /// Reads up to 32 bits as an unsigned integer.
    #[inline(always)]
    pub fn read_bits_leq32(&mut self, bit_width: u32) -> io::Result<u32> {
        debug_assert!(bit_width <= u32::BITS);
        if bit_width == 0 {
            return Ok(0);
        }
        if self.n_bits_left < bit_width {
            self.refill();
            if self.n_bits_left < bit_width {
                return end_of_bitstream_error();
            }
        }
        let val = self.bits.wrapping_shr(64u32.wrapping_sub(bit_width)) as u32;
        self.bits = self.bits.wrapping_shl(bit_width);
        self.n_bits_left = self.n_bits_left.wrapping_sub(bit_width);
        Ok(val)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bit_reader_refill_align_and_ignore_match_bit_sequence() {
        let data = [
            0xFF, 0xA5, 0x0F, 0xF0, 0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE,
        ];
        let mut br = BitReaderLtr::new(&data);
        assert_eq!(br.bits_left(), (data.len() * 8) as u64);

        // First 10 bits: 0xFF (8 ones) + top 2 bits of 0xA5 (10).
        assert_eq!(br.read_bits_leq32(10).unwrap(), 0x3FE);
        assert_eq!(br.bits_left(), (data.len() * 8 - 10) as u64);

        // Next 6 bits of 0xA5: 10_0101 = 0x25.
        assert_eq!(br.read_bits_leq32(6).unwrap(), 0x25);
        assert_eq!(br.read_bits_leq32(8).unwrap(), 0x0F);

        // Test unaligned ignore across multiple bytes.
        assert!(br.read_bool().unwrap()); // bit 0 of 0xF0 = 1
        br.ignore_bits(11).unwrap(); // remaining 7 bits of 0xF0 + top 4 bits of 0x12 (=0x1)
        assert_eq!(br.read_bits_leq32(4).unwrap(), 0x2);

        // Test realign when already aligned vs unaligned.
        br.realign();
        assert_eq!(br.read_bits_leq32(1).unwrap(), 0); // top bit of 0x34
        br.realign(); // skips remaining 7 bits of 0x34
        assert_eq!(br.read_bits_leq32(24).unwrap(), 0x56_789A);
        assert_eq!(br.read_bits_leq32(16).unwrap(), 0xBCDE);
        assert_eq!(br.bits_left(), 0);
        assert!(br.read_bool().is_err());
    }
}
