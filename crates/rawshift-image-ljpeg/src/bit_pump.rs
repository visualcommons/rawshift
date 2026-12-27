//! Optimized bit reader for entropy-coded data.
//!
//! This module provides a high-performance bit pump for reading bit streams,
//! particularly designed for JPEG entropy-coded data with byte stuffing support.

/// Bit reader for entropy-coded data.
///
/// Reads bits from a byte stream, first the highest bit of a byte.
///
/// [`new`](Self::new) handles JPEG byte stuffing (0xFF 0x00 → 0xFF) and restart
/// markers automatically, and the data ends at an EOI marker (0xFF 0xD9), or at the
/// end of the slice. [`plain`](Self::plain) takes every byte as data.
///
/// # Example
///
/// ```ignore
/// let mut pump = BitPump::new(&data);
/// let value = pump.get_bits(8); // Read 8 bits
/// ```
pub struct BitPump<'a> {
    data: &'a [u8],
    pos: usize,
    bits: u64,      // Bit buffer
    bits_left: u32, // Bits remaining in buffer
    overrun: bool,  // More bits were consumed than the data holds
    jpeg: bool,     // 0xFF starts a stuffed byte or a marker
}

impl<'a> BitPump<'a> {
    /// Create a new BitPump from a byte slice.
    ///
    /// The pump will immediately fill its internal buffer.
    pub fn new(data: &'a [u8]) -> Self {
        Self::start(data, true)
    }

    /// Creates a pump for data without JPEG byte stuffing and markers.
    pub fn plain(data: &'a [u8]) -> Self {
        Self::start(data, false)
    }

    fn start(data: &'a [u8], jpeg: bool) -> Self {
        let mut pump = Self {
            data,
            pos: 0,
            bits: 0,
            bits_left: 0,
            overrun: false,
            jpeg,
        };
        pump.fill();
        pump
    }

    /// Fill the bit buffer, handling JPEG byte stuffing (FF 00 -> FF).
    /// Optimized to read chunks of 8 bytes when possible.
    fn fill(&mut self) {
        while self.bits_left <= 56 {
            if self.pos >= self.data.len() {
                break;
            }

            // Optimization: Try to read multiple bytes at once
            // Only use fast path if we have enough data (8 bytes)
            // and we can consume at least 4 bytes to justify the overhead
            let remaining = self.data.len() - self.pos;
            if remaining >= 8 {
                let bytes_to_add = ((64 - self.bits_left) / 8) as usize;

                if bytes_to_add >= 4 {
                    // Safe to read 8 bytes due to remaining >= 8
                    let mut buf = [0u8; 8];
                    buf.copy_from_slice(&self.data[self.pos..self.pos + 8]);
                    let chunk = u64::from_be_bytes(buf);

                    // Check for 0xFF in the 8-byte chunk
                    // Logic: !chunk has 0x00 where chunk has 0xFF
                    // has_zero_byte(v) = (v - 0x01..) & !v & 0x80..
                    let v = !chunk;
                    let has_zero = (v.wrapping_sub(0x0101010101010101)) & (!v) & 0x8080808080808080;

                    if has_zero == 0 || !self.jpeg {
                        // No 0xFF markers, safe this consumes 'bytes_to_add'
                        // Extract top 'bytes_to_add' bytes
                        let shift = (8 - bytes_to_add) * 8;
                        let val = chunk >> shift;

                        let bits_added = bytes_to_add * 8;
                        if bits_added == 64 {
                            self.bits = val;
                        } else {
                            self.bits = (self.bits << bits_added) | val;
                        }
                        self.bits_left += (bytes_to_add * 8) as u32;
                        self.pos += bytes_to_add;
                        continue;
                    }
                }
            }

            let byte = self.data[self.pos] as u64;
            self.pos += 1;

            // Handle byte stuffing: 0xFF followed by 0x00 means literal 0xFF
            if self.jpeg && byte == 0xFF && self.pos < self.data.len() {
                let next = self.data[self.pos];
                if next == 0x00 {
                    self.pos += 1; // Skip the stuffed 0x00
                } else if (0xD0..=0xD7).contains(&next) {
                    // Restart marker - skip it
                    self.pos += 1;
                    continue;
                } else if next == 0xD9 {
                    // EOI - stay at the marker, so that later fills stop here too
                    self.pos -= 1;
                    break;
                }
            }

            self.bits = (self.bits << 8) | byte;
            self.bits_left += 8;
        }
    }

    /// Peek at the next n bits without consuming them.
    ///
    /// # Arguments
    /// * `n` - Number of bits to peek (0-32)
    ///
    /// # Returns
    /// The next `n` bits as a u32, with those past the end of the data as zeros.
    #[inline]
    pub fn peek(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        // Ensure we have enough bits
        if self.bits_left < n {
            self.fill();
        }
        if self.bits_left < n {
            // Not enough data - return what we have padded with zeros. The buffer
            // still holds consumed bits above the lowest `bits_left`.
            let left = self.bits & ((1u64 << self.bits_left) - 1);
            return (left << (n - self.bits_left)) as u32;
        }
        ((self.bits >> (self.bits_left - n)) & ((1u64 << n) - 1)) as u32
    }

    /// Consume n bits.
    ///
    /// Advances the read position by `n` bits.
    #[inline]
    pub fn consume(&mut self, n: u32) {
        if n <= self.bits_left {
            self.bits_left -= n;
        } else {
            self.bits_left = 0;
            self.overrun = true;
        }
        if self.bits_left < 32 {
            self.fill();
        }
    }

    /// Get n bits and consume them.
    ///
    /// Equivalent to `peek(n)` followed by `consume(n)`.
    ///
    /// # Arguments
    /// * `n` - Number of bits to read (0-32)
    ///
    /// # Returns
    /// The next `n` bits as a u32, with those past the end of the data as zeros.
    #[inline]
    pub fn get_bits(&mut self, n: u32) -> u32 {
        let val = self.peek(n);
        self.consume(n);
        val
    }

    /// Whether more bits were consumed than the data holds. The missing ones read
    /// as zeros.
    #[inline]
    pub fn overrun(&self) -> bool {
        self.overrun
    }

    /// Get the current byte position in the input data.
    #[inline]
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Get the number of bits remaining in the buffer.
    #[inline]
    pub fn bits_available(&self) -> u32 {
        self.bits_left
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bit_pump_basic() {
        let data = [0xAB, 0xCD];
        let mut pump = BitPump::new(&data);

        // 0xAB = 1010_1011
        assert_eq!(pump.get_bits(4), 0b1010);
        assert_eq!(pump.get_bits(4), 0b1011);

        // 0xCD = 1100_1101
        assert_eq!(pump.get_bits(8), 0xCD);
    }

    #[test]
    fn test_bit_pump_reports_an_overrun() {
        let mut pump = BitPump::new(&[0xAB]);
        pump.get_bits(8);
        assert!(!pump.overrun());
        pump.get_bits(1);
        assert!(pump.overrun());
    }

    /// Every read of 1 to 32 bits, after every count of bits already consumed.
    /// The data is mostly ones, so a consumed bit that is returned again shows.
    #[test]
    fn test_bit_pump_pads_short_reads_with_zeros() {
        let data = [0xFE; 5];
        // The 40 bits of data, then 32 zeros.
        let padded = 0xFE_FEFE_FEFEu128 << 32;
        for consumed in 0..=40 {
            for n in 1..=32 {
                let mut pump = BitPump::new(&data);
                for _ in 0..consumed {
                    pump.consume(1);
                }
                let expected = (padded >> (72 - consumed - n)) & ((1 << n) - 1);
                assert_eq!(
                    u128::from(pump.peek(n)),
                    expected,
                    "{n} bits after {consumed}"
                );
                assert_eq!(
                    u128::from(pump.get_bits(n)),
                    expected,
                    "{n} bits after {consumed}"
                );
                assert_eq!(pump.overrun(), consumed + n > 40);
            }
        }
    }

    #[test]
    fn test_bit_pump_empty_data_reads_zeros() {
        for n in 0..=32 {
            assert_eq!(BitPump::new(&[]).get_bits(n), 0, "{n} bits");
        }
    }

    /// The marker after each count of data bytes, so that both fill paths meet it,
    /// read in steps of every size. Data follows it, long enough for the fast path.
    #[test]
    fn test_bit_pump_stops_at_eoi() {
        for len in 0..=16 {
            let mut data = vec![0xAB; len];
            data.extend([0xFF, 0xD9]);
            data.extend([0xCD; 16]);
            let data_bits = 8 * len as u32;
            for n in 1..=32 {
                let mut pump = BitPump::new(&data);
                let mut read = 0;
                while read < data_bits + 128 {
                    let expected = (read..read + n).fold(0, |bits, i| {
                        let bit = i < data_bits && (0xAB >> (7 - i % 8)) & 1 == 1;
                        (bits << 1) | u32::from(bit)
                    });
                    assert_eq!(
                        pump.get_bits(n),
                        expected,
                        "{n} bits at {read} of {len} bytes"
                    );
                    read += n;
                    assert_eq!(pump.overrun(), read > data_bits);
                }
                assert_eq!(pump.position(), len);
            }
        }
    }

    #[test]
    fn test_bit_pump_byte_stuffing() {
        // 0xFF 0x00 should be read as just 0xFF
        let data = [0xFF, 0x00, 0xAB];
        let mut pump = BitPump::new(&data);

        assert_eq!(pump.get_bits(8), 0xFF);
        assert_eq!(pump.get_bits(8), 0xAB);
    }

    /// Lengths on both sides of the fast path, all of it bytes that JPEG escapes.
    #[test]
    fn test_plain_bit_pump_takes_every_byte_as_data() {
        for len in 0..=20 {
            let data: Vec<u8> = [0xFF, 0x00, 0xFF, 0xD9, 0xFF, 0xD0]
                .into_iter()
                .cycle()
                .take(len)
                .collect();
            for n in [1, 4, 8] {
                let mut pump = BitPump::plain(&data);
                for &byte in &data {
                    let read = (0..8 / n).fold(0, |bits, _| (bits << n) | pump.get_bits(n));
                    assert_eq!(read, u32::from(byte), "{n} bits of {len} bytes");
                }
                assert!(!pump.overrun());
                pump.consume(1);
                assert!(pump.overrun());
            }
        }
    }

    #[test]
    fn test_bit_pump_peek() {
        let data = [0xAB];
        let mut pump = BitPump::new(&data);

        // Peek should not consume bits
        assert_eq!(pump.peek(4), 0b1010);
        assert_eq!(pump.peek(4), 0b1010);
        assert_eq!(pump.get_bits(4), 0b1010);
        assert_eq!(pump.peek(4), 0b1011);
    }

    #[test]
    fn test_bit_pump_fast_path() {
        // 16 bytes of data, no 0xFF (uses fast path)
        let data: Vec<u8> = (0..16).map(|i| i as u8).collect();
        let mut pump = BitPump::new(&data);

        // consume 64 bits (8 bytes)
        // 00 01 02 03 04 05 06 07
        let val1 = pump.get_bits(32);
        let val2 = pump.get_bits(32);

        assert_eq!(val1, 0x00010203);
        assert_eq!(val2, 0x04050607);

        let val3 = pump.get_bits(32);
        let val4 = pump.get_bits(32);
        assert_eq!(val3, 0x08090A0B);
        assert_eq!(val4, 0x0C0D0E0F);
    }

    #[test]
    fn test_bit_pump_fast_path_with_stuffing() {
        // Fast path should detect 0xFF and fallback to slow path
        // 00 01 02 03 FF 00 05 06 ...
        // FF 00 -> FF literal
        let data = [
            0x00, 0x01, 0x02, 0x03, 0xFF, 0x00, 0x05, 0x06, 0x07, 0x08, 0x09,
        ];
        let mut pump = BitPump::new(&data);

        // read 32 bits: 00 01 02 03
        assert_eq!(pump.get_bits(32), 0x00010203);

        // read next 32 bits: FF 05 06 07
        // 0xFF 00 becomes just 0xFF
        assert_eq!(pump.get_bits(32), 0xFF050607);
    }
}
