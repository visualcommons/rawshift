//! Nikon's compressed sensor data: differences coded with fixed Huffman tables, and
//! for lossy data a curve that expands the decoded values.
//!
//! The parameters are in the linearization block of the MakerNote. See
//! `references/nikon-nef/README.md` for the sources.

use gamut_ifd::ByteOrder;
use rawshift_image_core::image::Dimensions;
use rawshift_image_core::{FormatError, RawError, RawResult};
use rawshift_image_ljpeg::{BitPump, HuffmanTable};

/// The fewest bits that a sample takes: every table starts with codes of two bits.
const MIN_SAMPLE_BITS: u64 = 2;

/// Offset in the linearization block of the row where lossy data switches tables.
const SPLIT_ROW: usize = 562;

/// A Huffman table as a DHT segment lists it: the number of codes of 1 to 16 bits, then
/// the symbols in the order of their codes. A symbol is the bit length of a difference.
type Codes = ([u8; 16], &'static [u8]);

const LOSSY_12: Codes = (
    [0, 1, 5, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0],
    &[5, 4, 3, 6, 2, 7, 1, 0, 8, 9, 11, 10, 12],
);
const LOSSLESS_12: Codes = (
    [0, 1, 4, 2, 3, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    &[5, 4, 6, 3, 7, 2, 8, 1, 9, 0, 10, 11, 12],
);
const LOSSY_14: Codes = (
    [0, 1, 4, 3, 1, 1, 1, 1, 1, 2, 0, 0, 0, 0, 0, 0],
    &[5, 6, 4, 7, 8, 3, 9, 2, 1, 0, 10, 11, 12, 13, 14],
);
const LOSSLESS_14: Codes = (
    [0, 1, 4, 2, 2, 3, 1, 2, 0, 0, 0, 0, 0, 0, 0, 0],
    &[7, 6, 8, 5, 9, 4, 10, 3, 11, 12, 2, 0, 1, 13, 14],
);

fn malformed(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Nef(message.into()))
}

/// What the linearization block says about the compressed data.
struct Parameters {
    codes: Codes,
    /// The predictors of the first two pixels, for even and for odd rows.
    predictors: [[i32; 2]; 2],
    /// The sample that each decoded value stands for.
    curve: Vec<u16>,
}

impl Parameters {
    fn read(block: &[u8], order: ByteOrder, bit_depth: u8, height: u32) -> RawResult<Self> {
        let value = |offset: usize| {
            block
                .get(offset..)
                .and_then(<[u8]>::first_chunk)
                .map(|&bytes| order.u16(bytes))
                .ok_or_else(|| malformed("linearization block is truncated"))
        };
        let version = block
            .first_chunk::<2>()
            .ok_or_else(|| malformed("linearization block is truncated"))?;
        let codes = match (version, bit_depth) {
            ([0x44, 0x20], 12) => LOSSY_12,
            ([0x44, 0x20], 14) => LOSSY_14,
            ([0x46, 0x30], 12) => LOSSLESS_12,
            ([0x46, 0x30], 14) => LOSSLESS_14,
            ([major, minor], _) => {
                return Err(RawError::Unsupported(format!(
                    "NEF compression version {major:02x}{minor:02x} at {bit_depth} bits"
                )));
            }
        };
        let predictor = |index: usize| value(2 + index * 2).map(i32::from);
        let predictors = [
            [predictor(0)?, predictor(1)?],
            [predictor(2)?, predictor(3)?],
        ];

        let range = 1usize << bit_depth;
        if version[0] == 0x46 {
            return Ok(Self {
                codes,
                predictors,
                curve: (0..range).map(|value| value as u16).collect(),
            });
        }

        let split = u32::from(value(SPLIT_ROW)?);
        if (1..height).contains(&split) {
            return Err(RawError::Unsupported(
                "NEF lossy compression with a second Huffman table".into(),
            ));
        }
        // Evenly spaced points of the curve, the last of them just past its end.
        let count = usize::from(value(10)?);
        let segments = count.saturating_sub(1);
        if segments == 0 || !range.is_multiple_of(segments) {
            return Err(malformed(format!("linearization curve of {count} points")));
        }
        let step = range / segments;
        let mut curve = Vec::with_capacity(range);
        for segment in 0..segments {
            let from = usize::from(value(12 + segment * 2)?);
            let to = usize::from(value(14 + segment * 2)?);
            curve.extend((0..step).map(|i| ((from * (step - i) + to * i) / step) as u16));
        }
        Ok(Self {
            codes,
            predictors,
            curve,
        })
    }
}

/// Decodes `data`, compressed with the parameters in `linearization`.
///
/// # Errors
/// [`RawError::Unsupported`] for a version of the compression that no sample file
/// proves, and [`RawError::Format`] for malformed or truncated data. Data too short for
/// `size` is refused before memory is reserved.
pub(crate) fn decode(
    data: &[u8],
    linearization: &[u8],
    order: ByteOrder,
    size: Dimensions,
    bit_depth: u8,
) -> RawResult<Vec<u16>> {
    let Parameters {
        codes: (counts, symbols),
        mut predictors,
        curve,
    } = Parameters::read(linearization, order, bit_depth, size.height())?;

    let samples = u64::from(size.width()) * u64::from(size.height());
    if samples.saturating_mul(MIN_SAMPLE_BITS) > data.len() as u64 * 8 {
        return Err(malformed("compressed data is too short for its size"));
    }

    let table = HuffmanTable::new(&counts, symbols);
    let mut pump = BitPump::plain(data);
    let last = curve.len() as i32 - 1;
    let mut output = vec![0; samples as usize];
    for (y, row) in output.chunks_exact_mut(size.width() as usize).enumerate() {
        // Each colour follows the pixel two to the left, and the first two of a row
        // follow the same pixels of the row two above.
        let start = &mut predictors[y % 2];
        let mut current = *start;
        for (x, sample) in row.iter_mut().enumerate() {
            let bits = table
                .symbol(&mut pump)
                .ok_or_else(|| malformed("invalid Huffman code"))?;
            let value = &mut current[x % 2];
            *value = value.wrapping_add(difference(&mut pump, bits.into()));
            if x < 2 {
                start[x] = *value;
            }
            *sample = curve[(*value).clamp(0, last) as usize];
        }
        if pump.overrun() {
            return Err(malformed("compressed data ends before the last row"));
        }
    }
    Ok(output)
}

/// Reads a difference of `bits` bits. One without its highest bit is negative.
#[inline]
fn difference(pump: &mut BitPump, bits: u32) -> i32 {
    if bits == 0 {
        return 0;
    }
    let value = pump.get_bits(bits) as i32;
    if value >> (bits - 1) == 0 {
        value - (1 << bits) + 1
    } else {
        value
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A lossless linearization block with the same predictor everywhere.
    pub(crate) fn lossless_block(order: ByteOrder, predictor: u16) -> Vec<u8> {
        let mut block = vec![0x46, 0x30];
        block.extend([order.pack_u16(predictor); 4].as_flattened());
        block
    }

    fn lossy_block(order: ByteOrder, points: &[u16], split: u16) -> Vec<u8> {
        let mut block = vec![0x44, 0x20];
        block.extend([[0; 2]; 4].as_flattened());
        block.extend(order.pack_u16(points.len() as u16));
        block.extend(points.iter().flat_map(|&point| order.pack_u16(point)));
        block.resize(SPLIT_ROW, 0);
        block.extend(order.pack_u16(split));
        block
    }

    /// Codes `differences` with `codes`, as a camera would.
    pub(crate) fn encode((counts, symbols): Codes, differences: &[i32]) -> Vec<u8> {
        let mut codes = [(0u32, 0u32); 15];
        let (mut code, mut symbol) = (0, symbols.iter());
        for (length, &count) in (1..).zip(&counts) {
            for _ in 0..count {
                codes[usize::from(*symbol.next().unwrap())] = (code, length);
                code += 1;
            }
            code <<= 1;
        }
        let mut bits = Vec::new();
        let mut put = |value: u32, length: u32| {
            bits.extend((0..length).rev().map(|i| (value >> i) as u8 & 1));
        };
        for &difference in differences {
            let length = 32 - difference.unsigned_abs().leading_zeros();
            let (code, code_length) = codes[length as usize];
            put(code, code_length);
            let value = if difference < 0 {
                difference + (1 << length) - 1
            } else {
                difference
            };
            put(value as u32, length);
        }
        bits.chunks(8)
            .map(|byte| (0..8).fold(0, |all, i| all << 1 | byte.get(i).copied().unwrap_or(0)))
            .collect()
    }

    pub(crate) fn encode_lossless_14(differences: &[i32]) -> Vec<u8> {
        encode(LOSSLESS_14, differences)
    }

    fn size(width: u32, height: u32) -> Dimensions {
        Dimensions::new(width, height).unwrap()
    }

    /// Rows start from the row two above, and pixels from the one two to the left.
    #[test]
    fn prediction_stays_within_a_colour() {
        let differences = [1, 2, 10, 20, -3, 4, 0, -4000, 5, 6, 7, 8];
        let expected = [
            101, 102, 111, 122, // from the predictors
            97, 104, 97, 0, // the last one is held to the range
            106, 108, 113, 116, // from the first row
        ];
        for order in [ByteOrder::LittleEndian, ByteOrder::BigEndian] {
            for (bit_depth, codes) in [(12, LOSSLESS_12), (14, LOSSLESS_14)] {
                let data = encode(codes, &differences);
                let block = lossless_block(order, 100);
                let decoded = decode(&data, &block, order, size(4, 3), bit_depth).unwrap();
                assert_eq!(decoded, expected, "{order:?}, {bit_depth} bits");
            }
        }
    }

    /// Every bit length of a difference, in both directions.
    #[test]
    fn every_symbol_decodes() {
        for (bit_depth, codes) in [
            (12, LOSSY_12),
            (12, LOSSLESS_12),
            (14, LOSSY_14),
            (14, LOSSLESS_14),
        ] {
            let table = HuffmanTable::new(&codes.0, codes.1);
            let differences: Vec<i32> = (0..=bit_depth)
                .flat_map(|bits| [(1 << bits) - 1, 1 - (1 << bits), 1 << bits >> 1])
                .collect();
            let data = encode(codes, &differences);
            let mut pump = BitPump::plain(&data);
            for expected in differences {
                let bits = table.symbol(&mut pump).unwrap();
                assert_eq!(difference(&mut pump, bits.into()), expected);
            }
        }
    }

    #[test]
    fn lossy_values_go_through_the_interpolated_curve() {
        let order = ByteOrder::BigEndian;
        // Two segments of 2048: 0 to 1000, and 1000 to 4095.
        let block = lossy_block(order, &[0, 1000, 4095], 0);
        let data = encode(LOSSY_12, &[1024, 2048, 2048, 2047]);
        let decoded = decode(&data, &block, order, size(4, 1), 12).unwrap();
        assert_eq!(decoded, [500, 1000, 1000 + 3095 / 2, 4093]);
    }

    #[test]
    fn versions_without_a_sample_are_unsupported() {
        let order = ByteOrder::BigEndian;
        let refused = |block: &[u8], bit_depth| {
            let error = decode(&[0; 64], block, order, size(4, 3), bit_depth).unwrap_err();
            assert!(error.is_unsupported(), "{error}");
        };
        for version in [[0x44, 0x10], [0x44, 0x40], [0x49, 0x30]] {
            let mut block = lossy_block(order, &[0, 4095], 0);
            block[..2].copy_from_slice(&version);
            refused(&block, 12);
        }
        refused(&lossy_block(order, &[0, 4095], 2), 12);
        refused(&lossless_block(order, 0), 16);
        // A split past the last row never happens.
        let block = lossy_block(order, &[0, 4095], 3);
        assert!(decode(&[0; 64], &block, order, size(4, 3), 12).is_ok());
    }

    #[test]
    fn malformed_data_is_an_error() {
        let order = ByteOrder::LittleEndian;
        let is_malformed = |result: RawResult<Vec<u16>>| {
            assert!(matches!(result, Err(RawError::Format(FormatError::Nef(_)))));
        };
        let block = lossless_block(order, 0);
        for length in 0..block.len() {
            is_malformed(decode(&[0; 64], &block[..length], order, size(4, 3), 14));
        }
        for points in [&[][..], &[0], &[0, 1, 2, 3]] {
            let block = lossy_block(order, points, 0);
            is_malformed(decode(&[0; 64], &block, order, size(4, 3), 12));
        }
        // Refused by its length, by an invalid code, and at its end.
        is_malformed(decode(&[0; 2], &block, order, size(4, 3), 14));
        let lossy = lossy_block(order, &[0, 4095], 0);
        is_malformed(decode(&[0xFF; 64], &lossy, order, size(4, 3), 12));
        is_malformed(decode(&[0; 3], &block, order, size(4, 3), 14));
        let huge = size(u32::MAX, u32::MAX);
        is_malformed(decode(&[0; 64], &block, order, huge, 14));
    }
}
