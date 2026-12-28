//! Reading the bits of a NAL unit.

/// The bits of a NAL unit after the first byte of its header, without emulation prevention
/// (ITU-T H.264 §7.4.1, and the same in H.265).
pub(crate) struct Bits<'a> {
    rest: &'a [u8],
    zeros: u32,
    byte: u8,
    left: u32,
}

impl<'a> Bits<'a> {
    pub fn new(unit: &'a [u8]) -> Self {
        Self {
            rest: unit.get(1..).unwrap_or_default(),
            zeros: 0,
            byte: 0,
            left: 0,
        }
    }

    pub fn flag(&mut self) -> Option<bool> {
        if self.left == 0 {
            let mut next = self.rest.split_first()?;
            if self.zeros >= 2 && *next.0 == 3 {
                self.zeros = 0;
                next = next.1.split_first()?;
            }
            (self.byte, self.rest) = (*next.0, next.1);
            self.zeros = if self.byte == 0 { self.zeros + 1 } else { 0 };
            self.left = 8;
        }
        self.left -= 1;
        Some(self.byte >> self.left & 1 == 1)
    }

    /// A number of `count` bits, at most 32.
    pub fn take(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | u32::from(self.flag()?)))
    }

    /// An Exp-Golomb code (§9.1). One of a signed number has the same length.
    pub fn unsigned(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros == 32 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.take(zeros)?)
    }

    /// An Exp-Golomb code of a signed number (§9.1.1), modulo 256.
    pub fn signed_byte(&mut self) -> Option<u8> {
        let code = self.unsigned()?;
        let size = code.div_ceil(2) as u8;
        Some(if code % 2 == 1 {
            size
        } else {
            size.wrapping_neg()
        })
    }

    /// An Exp-Golomb code of a signed number (§9.1.1).
    pub fn signed(&mut self) -> Option<i32> {
        let code = i64::from(self.unsigned()?);
        let value = if code % 2 == 1 {
            code / 2 + 1
        } else {
            -(code / 2)
        };
        i32::try_from(value).ok()
    }

    /// Passes over `count` Exp-Golomb codes.
    pub fn skip(&mut self, count: u32) -> Option<()> {
        (0..count).try_for_each(|_| self.unsigned().map(drop))
    }

    /// Passes over a scaling list (§7.3.2.1.1.1).
    pub fn scaling_list(&mut self, size: u32) -> Option<()> {
        let mut last = 8u8;
        for _ in 0..size {
            let next = last.wrapping_add(self.signed_byte()?);
            if next == 0 {
                break;
            }
            last = next;
        }
        Some(())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    /// Writes the bits of a NAL unit.
    #[derive(Default)]
    pub struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        pub fn put(mut self, count: u32, value: u32) -> Self {
            self.bits
                .extend((0..count).rev().map(|at| value >> at & 1 == 1));
            self
        }

        /// Exp-Golomb codes.
        pub fn codes(mut self, values: &[u32]) -> Self {
            for &value in values {
                let length = (value + 1).ilog2();
                self = self.put(length, 0).put(length + 1, value + 1);
            }
            self
        }

        /// The unit behind `header`, with a stop bit and emulation prevention.
        pub fn unit(self, header: u8) -> Vec<u8> {
            let mut out = vec![header];
            let mut zeros = 0;
            for byte in self.put(1, 1).bits.chunks(8) {
                let bits = byte.iter().zip((0..8).rev());
                let byte = bits.fold(0, |byte, (&bit, at)| byte | u8::from(bit) << at);
                if zeros == 2 && byte <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if byte == 0 { zeros + 1 } else { 0 };
                out.push(byte);
            }
            out
        }
    }
}
