//! Samples packed at their bit depth.

/// Writes each sample in `bit_depth` bits, most significant bit first, with no padding
/// between samples or rows. Only the last byte is filled up, with zeros.
///
/// Returns `None` if `bit_depth` is not 1 to 16, or a sample does not fit in it.
pub fn pack(samples: &[u16], bit_depth: u8) -> Option<Vec<u8>> {
    if !(1..=16).contains(&bit_depth) {
        return None;
    }
    let bits = u32::from(bit_depth);
    let mut packed = Vec::with_capacity((samples.len() * bits as usize).div_ceil(8));
    // The lowest `pending` bits of `buffer` are not written yet. They are never more than
    // 7 + 16, and older bits are shifted out at the top.
    let mut buffer = 0u32;
    let mut pending = 0;
    for &sample in samples {
        if u32::from(sample) >> bits != 0 {
            return None;
        }
        buffer = buffer << bits | u32::from(sample);
        pending += bits;
        while pending >= 8 {
            pending -= 8;
            packed.push((buffer >> pending) as u8);
        }
    }
    if pending > 0 {
        packed.push((buffer << (8 - pending)) as u8);
    }
    Some(packed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_across_byte_boundaries() {
        assert_eq!(pack(&[0xabc, 0x123], 12).unwrap(), [0xab, 0xc1, 0x23]);
        // 11111111111111 00000000000001 1010... and four bits of padding.
        assert_eq!(
            pack(&[0x3fff, 1, 0x2000], 14).unwrap(),
            [0xff, 0xfc, 0x00, 0x18, 0x00, 0x00]
        );
        assert_eq!(pack(&[1, 0, 1], 1).unwrap(), [0b1010_0000]);
    }

    #[test]
    fn sixteen_bits_are_big_endian() {
        assert_eq!(
            pack(&[0x1234, 0xffff], 16).unwrap(),
            [0x12, 0x34, 0xff, 0xff]
        );
    }

    #[test]
    fn length_is_the_bit_count_rounded_up() {
        for bit_depth in 1..=16 {
            for count in 0..20 {
                let packed = pack(&vec![0; count], bit_depth).unwrap();
                assert_eq!(packed.len(), (count * usize::from(bit_depth)).div_ceil(8));
            }
        }
    }

    #[test]
    fn refuses_what_does_not_fit() {
        assert_eq!(pack(&[4095, 4096], 12), None);
        assert_eq!(pack(&[0], 0), None);
        assert_eq!(pack(&[0], 17), None);
    }
}
