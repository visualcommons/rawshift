//! Sony's lossy ARW 2 sensor data ("Compressed RAW", one byte per pixel).
//!
//! The layout, and who worked it out, is in `references/sony-arw/README.md`.

/// Columns that one pair of interleaved blocks covers. A row is whole pairs.
pub(crate) const COLUMNS_PER_PAIR: usize = 32;

/// Bytes in one block, which holds 16 pixels of one colour.
const BLOCK: usize = 16;

/// Largest value an 11-bit sample takes.
const MAX_SAMPLE: u16 = 0x7FF;

/// Maps an 11-bit sample to its linear value.
///
/// The values are on a 14-bit scale, but the last ones can be above 16383: with the
/// points of an ILCE-7M4 the curve ends at 17204.
pub(crate) struct ToneCurve(Vec<u16>);

impl ToneCurve {
    /// Builds the curve from the four points of `SonyToneCurve` (0x7010).
    ///
    /// The curve is piecewise linear over 12-bit codes. Its slope is 1 up to the
    /// first point and doubles after each one. The tag scales the points to 14
    /// bits, and a sample is half its code.
    pub(crate) fn new(points: [u16; 4]) -> Self {
        let mut value = 0u16;
        let mut curve = vec![0];
        for code in 1..=MAX_SAMPLE * 2 {
            // At most 4094 steps of 16, so this cannot overflow.
            value += 1 << points.iter().filter(|&&point| point >> 2 < code).count();
            if code % 2 == 0 {
                curve.push(value);
            }
        }
        Self(curve)
    }
}

/// Decodes consecutive rows, each a multiple of [`COLUMNS_PER_PAIR`] pixels wide.
///
/// Such a row is whole pairs of blocks and has as many bytes as pixels, so the
/// row length itself is not needed.
pub(crate) fn decode(data: &[u8], curve: &ToneCurve) -> Vec<u16> {
    let mut output = vec![0u16; data.len()];
    let (pairs, _) = data.as_chunks::<COLUMNS_PER_PAIR>();
    let (groups, _) = output.as_chunks_mut::<COLUMNS_PER_PAIR>();
    for (pair, pixels) in pairs.iter().zip(groups) {
        // The first block holds the even columns, the second the odd ones.
        for (parity, block) in pair.as_chunks::<BLOCK>().0.iter().enumerate() {
            let samples = decode_block(*block);
            for (pixel, sample) in pixels.iter_mut().skip(parity).step_by(2).zip(samples) {
                *pixel = curve.0[usize::from(sample)];
            }
        }
    }
    output
}

/// Unpacks the 16 samples of one block.
fn decode_block(block: [u8; BLOCK]) -> [u16; 16] {
    let bits = u128::from_le_bytes(block);
    let field = |at: u32, mask: u16| (bits >> at) as u16 & mask;
    let max = field(0, MAX_SAMPLE);
    let min = field(11, MAX_SAMPLE);
    let max_at = usize::from(field(22, 0xF));
    let min_at = usize::from(field(26, 0xF));

    let range = i32::from(max) - i32::from(min);
    let shift = (0..4).find(|&s| 0x80 << s > range).unwrap_or(4);

    let mut offsets = bits >> 30;
    std::array::from_fn(|i| {
        if i == max_at {
            max
        } else if i == min_at {
            min
        } else {
            let offset = (offsets & 0x7F) as u16;
            offsets >>= 7;
            (min + (offset << shift)).min(MAX_SAMPLE)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packs a block from its fields; `offsets` fill the 14 free positions.
    fn block(max: u16, min: u16, max_at: u8, min_at: u8, offsets: [u8; 14]) -> [u8; 16] {
        let mut bits = u128::from(max)
            | u128::from(min) << 11
            | u128::from(max_at) << 22
            | u128::from(min_at) << 26;
        for (i, offset) in offsets.into_iter().enumerate() {
            bits |= u128::from(offset) << (30 + 7 * i);
        }
        bits.to_le_bytes()
    }

    #[test]
    fn curve_follows_the_points_of_a_real_file() {
        // The points of an ILCE-7M4, in 12-bit codes: 2000, 2600, 3225, 3525.
        let curve = ToneCurve::new([8000, 10400, 12900, 14100]).0;
        assert_eq!(curve.len(), 2048);
        assert_eq!(curve[0], 0);
        assert_eq!(curve[1], 2);
        assert_eq!(curve[1000], 2000);
        assert_eq!(curve[1300], 2000 + 600 * 2);
        // 3224 is one code short of the third point.
        assert_eq!(curve[1612], 3200 + 624 * 4);
        assert_eq!(curve[1762], 5700 + 299 * 8);
        assert_eq!(curve[2047], 8100 + 569 * 16);
    }

    #[test]
    fn curve_with_the_steepest_slope_does_not_overflow() {
        assert_eq!(ToneCurve::new([0; 4]).0[2047], 4094 * 16);
    }

    #[test]
    fn block_places_the_extremes_and_scales_the_offsets() {
        let offsets = std::array::from_fn(|i| i as u8);
        // A range of 0x7F needs no shift; the extremes sit at 3 and 0.
        let samples = decode_block(block(0x17F, 0x100, 3, 0, offsets));
        assert_eq!(samples[..6], [0x100, 0x100, 0x101, 0x17F, 0x102, 0x103]);
        assert_eq!(samples[15], 0x10D);
        // One more doubles the step.
        let samples = decode_block(block(0x180, 0x100, 3, 0, offsets));
        assert_eq!(samples[..6], [0x100, 0x100, 0x102, 0x180, 0x104, 0x106]);
        // The widest range shifts by 4, and the sum is clamped to 11 bits.
        let samples = decode_block(block(0x7FF, 0x010, 0, 1, [0x7F; 14]));
        assert_eq!(samples[..3], [0x7FF, 0x010, 0x7FF]);
        let samples = decode_block(block(0x7FF, 0x001, 0, 1, [0x01; 14]));
        assert_eq!(samples[2], 0x011);
    }

    #[test]
    fn block_with_impossible_fields_is_still_decoded() {
        // One position for both extremes leaves 15 pixels and 14 offsets, and a
        // maximum below the minimum gives a negative range.
        let samples = decode_block(block(5, 9, 2, 2, [1; 14]));
        assert_eq!(samples[2], 5);
        assert_eq!(samples[14], 10);
        assert_eq!(samples[15], 9);
    }

    #[test]
    fn blocks_interleave_even_and_odd_columns() {
        // An all-zero curve point set maps sample n to 32 n.
        let curve = ToneCurve::new([0; 4]);
        let flat = |v| block(v, v, 0, 1, [0; 14]);
        let row = [flat(1), flat(2), flat(3), flat(4)].concat();
        let pixels = decode(&row, &curve);
        assert_eq!(pixels[..4], [32, 64, 32, 64]);
        assert_eq!(pixels[30..34], [32, 64, 96, 128]);
        assert_eq!(pixels.len(), 64);
    }
}
