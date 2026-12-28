//! The compressed stream of CRW sensor data: the entropy coding of baseline JPEG, on
//! differences between pixels instead of frequency coefficients.
//!
//! See `references/canon-crw/README.md` for the sources.

use rawshift_image_core::image::Dimensions;
use rawshift_image_core::{RawError, RawResult};
use rawshift_image_ljpeg::{BitPump, HuffmanTable};

use crate::decoder::crw_error;

/// Pixels in a block. The blocks follow the reading order of the sensor, and run from one
/// row into the next.
pub(crate) const BLOCK: usize = 64;

/// What the predictors of a row start at, in the middle of the 10 bits of a value.
const ROW_START: i32 = 512;

/// The highest value of the stream.
const HIGHEST: i32 = (1 << 10) - 1;

/// The fewest bits that a block takes: two codes, and no table has one of less than two bits.
const MIN_BLOCK_BITS: usize = 4;

/// The width of sensors whose values below [`FIVE_MEGAPIXEL_START`] are 2 too low. Nobody
/// knows why, and every decoder adds it back.
const FIVE_MEGAPIXEL_WIDTH: u32 = 2672;
const FIVE_MEGAPIXEL_START: u16 = 512;

/// Symbols in the order of their codes, by the length of the code.
type Codes = [(u8, &'static [u8])];

/// The tables that the file picks by number: one for the first value of a block, and one
/// for the other 63. A symbol holds a count of zeros to skip in its upper four bits, and the
/// size of a difference in the lower ones.
///
/// The PowerShot G5 and G6 also write the ones they use in front of the stream.
#[rustfmt::skip]
const TABLES: [[&Codes; 2]; 3] = [
    // Table 0.
    [
        &[
            (2, &[0x04]),
            (3, &[0x03, 0x05, 0x06, 0x02]),
            (4, &[0x07, 0x01]),
            (5, &[0x08, 0x09, 0x00]),
            (6, &[0x0A]),
            (7, &[0x0B]),
        ],
        &[
            (2, &[0x03, 0x04]),
            (3, &[0x02, 0x05]),
            (4, &[0x01, 0x06]),
            (5, &[0x07]),
            (6, &[0x08, 0x12, 0x13, 0x11]),
            (7, &[0x14, 0x09]),
            (8, &[0x15]),
            (9, &[0x22, 0x00]),
            (10, &[0x21, 0x16, 0x0A, 0xF0, 0x23]),
            (11, &[0x17]),
            (12, &[0x24]),
            (16, &[
                0x31, 0x32, 0x18, 0x19, 0x33, 0x25, 0x41, 0x34, 0x42, 0x35, 0x51, 0x36,
                0x37, 0x38, 0x29, 0x79, 0x26, 0x1A, 0x39, 0x56, 0x57, 0x28, 0x27, 0x52,
                0x55, 0x58, 0x43, 0x76, 0x59, 0x77, 0x54, 0x61, 0xF9, 0x71, 0x78, 0x75,
                0x96, 0x97, 0x49, 0xB7, 0x53, 0xD7, 0x74, 0xB6, 0x98, 0x47, 0x48, 0x95,
                0x69, 0x99, 0x91, 0xFA, 0xB8, 0x68, 0xB5, 0xB9, 0xD6, 0xF7, 0xD8, 0x67,
                0x46, 0x45, 0x94, 0x89, 0xF8, 0x81, 0xD5, 0xF6, 0xB4, 0x88, 0xB1, 0x2A,
                0x44, 0x72, 0xD9, 0x87, 0x66, 0xD4, 0xF5, 0x3A, 0xA7, 0x73, 0xA9, 0xA8,
                0x86, 0x62, 0xC7, 0x65, 0xC8, 0xC9, 0xA1, 0xF4, 0xD1, 0xE9, 0x5A, 0x92,
                0x85, 0xA6, 0xE7, 0x93, 0xE8, 0xC1, 0xC6, 0x7A, 0x64, 0xE1, 0x4A, 0x6A,
                0xE6, 0xB3, 0xF1, 0xD3, 0xA5, 0x8A, 0xB2, 0x9A, 0xBA, 0x84, 0xA4, 0x63,
                0xE5, 0xC5, 0xF3, 0xD2, 0xC4, 0x82, 0xAA, 0xDA, 0xE4, 0xF2, 0xCA, 0x83,
                0xA3, 0xA2, 0xC3, 0xEA, 0xC2, 0xE2, 0xE3,
            ]),
        ],
    ],
    // Table 1.
    [
        &[
            (2, &[0x03, 0x02]),
            (3, &[0x04, 0x01]),
            (4, &[0x05, 0x00, 0x06]),
            (5, &[0x07]),
            (6, &[0x09]),
            (7, &[0x08]),
            (8, &[0x0A]),
            (9, &[0x0B]),
        ],
        &[
            (2, &[0x02, 0x03]),
            (3, &[0x01, 0x04]),
            (4, &[0x05]),
            (5, &[0x12, 0x11, 0x06, 0x13]),
            (6, &[0x07]),
            (7, &[0x08, 0x14, 0x22, 0x09]),
            (8, &[0x21]),
            (9, &[0x00, 0x23, 0x15]),
            (10, &[0x31, 0x32, 0x0A]),
            (11, &[0x16]),
            (16, &[
                0xF0, 0x24, 0x33, 0x41, 0x42, 0x19, 0x17, 0x25, 0x18, 0x51, 0x34, 0x43,
                0x52, 0x29, 0x35, 0x61, 0x39, 0x71, 0x62, 0x36, 0x53, 0x26, 0x38, 0x1A,
                0x37, 0x81, 0x27, 0x91, 0x79, 0x55, 0x45, 0x28, 0x72, 0x59, 0xA1, 0xB1,
                0x44, 0x69, 0x54, 0x58, 0xD1, 0xFA, 0x57, 0xE1, 0xF1, 0xB9, 0x49, 0x47,
                0x63, 0x6A, 0xF9, 0x56, 0x46, 0xA8, 0x2A, 0x4A, 0x78, 0x99, 0x3A, 0x75,
                0x74, 0x86, 0x65, 0xC1, 0x76, 0xB6, 0x96, 0xD6, 0x89, 0x85, 0xC9, 0xF5,
                0x95, 0xB4, 0xC7, 0xF7, 0x8A, 0x97, 0xB8, 0x73, 0xB7, 0xD8, 0xD9, 0x87,
                0xA7, 0x7A, 0x48, 0x82, 0x84, 0xEA, 0xF4, 0xA6, 0xC5, 0x5A, 0x94, 0xA4,
                0xC6, 0x92, 0xC3, 0x68, 0xB5, 0xC8, 0xE4, 0xE5, 0xE6, 0xE9, 0xA2, 0xA3,
                0xE3, 0xC2, 0x66, 0x67, 0x93, 0xAA, 0xD4, 0xD5, 0xE7, 0xF8, 0x88, 0x9A,
                0xD7, 0x77, 0xC4, 0x64, 0xE2, 0x98, 0xA5, 0xCA, 0xDA, 0xE8, 0xF3, 0xF6,
                0xA9, 0xB2, 0xB3, 0xF2, 0xD2, 0x83, 0xBA, 0xD3,
            ]),
        ],
    ],
    // Table 2.
    [
        &[
            (3, &[0x06, 0x05, 0x07, 0x04, 0x08, 0x03]),
            (4, &[0x09, 0x02, 0x00]),
            (5, &[0x0A]),
            (6, &[0x01]),
            (7, &[0x0B]),
        ],
        &[
            (3, &[0x04, 0x05, 0x03, 0x06, 0x02, 0x07]),
            (4, &[0x01, 0x08]),
            (5, &[0x09]),
            (6, &[0x12, 0x13, 0x14]),
            (7, &[0x11, 0x15, 0x0A]),
            (8, &[0x16, 0x17]),
            (9, &[0xF0, 0x00, 0x22, 0x21, 0x18]),
            (10, &[0x23]),
            (11, &[0x19, 0x24]),
            (12, &[0x32, 0x31]),
            (13, &[0x25, 0x33, 0x38, 0x37, 0x34, 0x35, 0x36, 0x39]),
            (14, &[0x79, 0x57, 0x58, 0x59, 0x28, 0x56, 0x78, 0x27, 0x41, 0x29]),
            (16, &[
                0x77, 0x26, 0x42, 0x76, 0x99, 0x1A, 0x55, 0x98, 0x97, 0xF9, 0x48, 0x54,
                0x96, 0x89, 0x47, 0xB7, 0x49, 0xFA, 0x75, 0x68, 0xB6, 0x67, 0x69, 0xB9,
                0xB8, 0xD8, 0x52, 0xD7, 0x88, 0xB5, 0x74, 0x51, 0x46, 0xD9, 0xF8, 0x3A,
                0xD6, 0x87, 0x45, 0x7A, 0x95, 0xD5, 0xF6, 0x86, 0xB4, 0xA9, 0x94, 0x53,
                0x2A, 0xA8, 0x43, 0xF5, 0xF7, 0xD4, 0x66, 0xA7, 0x5A, 0x44, 0x8A, 0xC9,
                0xE8, 0xC8, 0xE7, 0x9A, 0x6A, 0x73, 0x4A, 0x61, 0xC7, 0xF4, 0xC6, 0x65,
                0xE9, 0x72, 0xE6, 0x71, 0x91, 0x93, 0xA6, 0xDA, 0x92, 0x85, 0x62, 0xF3,
                0xC5, 0xB2, 0xA4, 0x84, 0xBA, 0x64, 0xA5, 0xB3, 0xD2, 0x81, 0xE5, 0xD3,
                0xAA, 0xC4, 0xCA, 0xF2, 0xB1, 0xE4, 0xD1, 0x83, 0x63, 0xEA, 0xC3, 0xE2,
                0x82, 0xF1, 0xA3, 0xC2, 0xA1, 0xC1, 0xE3, 0xA2, 0xE1,
            ]),
        ],
    ],
];

/// The heap memory that a [`HuffmanTable`] of `symbols` symbols takes: the symbols, and an
/// entry for every value of a byte.
const fn table_memory(symbols: usize) -> usize {
    symbols + 256 * size_of::<(i32, u8)>()
}

/// The bytes that [`decode`] takes besides the samples it returns.
pub(crate) const MEMORY: usize = table_memory(12) + table_memory(162);

/// The number of codes of each length and the symbols of `codes`, as a JPEG file lists them.
/// They are put into `symbols`, whose used part is returned.
fn list<'a>(codes: &Codes, symbols: &'a mut [u8; 162]) -> ([u8; 16], &'a [u8]) {
    let mut counts = [0; 16];
    let mut used = 0;
    for &(length, of_length) in codes {
        counts[usize::from(length) - 1] = of_length.len() as u8;
        symbols[used..used + of_length.len()].copy_from_slice(of_length);
        used += of_length.len();
    }
    (counts, &symbols[..used])
}

fn build(codes: &Codes) -> HuffmanTable {
    let mut symbols = [0; 162];
    let (counts, symbols) = list(codes, &mut symbols);
    HuffmanTable::new(&counts, symbols)
}

/// Reads the differences of a block, or returns `None` for an invalid code and for a run
/// that leaves the block.
#[inline]
fn read_block(tables: &[HuffmanTable; 2], pump: &mut BitPump) -> Option<[i32; BLOCK]> {
    let mut block = [0; BLOCK];
    let mut table = &tables[0];
    let mut at = 0;
    while at < BLOCK {
        let symbol = table.symbol(pump)?;
        // Only the first value may be 0 and followed by others.
        if symbol == 0 && at > 0 {
            break;
        }
        at += usize::from(symbol >> 4);
        if at >= BLOCK {
            return None;
        }
        let size = u32::from(symbol & 15);
        if size > 0 {
            let bits = pump.get_bits(size) as i32;
            // The lower half of the values stands for negative differences.
            let negative = bits >> (size - 1) == 0;
            block[at] = if negative {
                bits - (1 << size) + 1
            } else {
                bits
            };
        }
        at += 1;
        table = &tables[1];
    }
    Some(block)
}

/// Decodes a compressed `stream` with the tables of number `table` into the samples of a
/// sensor of `size`: 12 bits each with the packed `low_bits`, four pixels to a byte, and 10
/// bits without. `low_bits` must hold as many as the sensor.
///
/// What this holds at once is the result and [`MEMORY`].
///
/// # Errors
/// [`RawError::Format`](rawshift_image_core::RawError::Format) for data that is cut short or
/// malformed, and [`RawError::Unsupported`] for another table number.
pub(crate) fn decode(
    size: Dimensions,
    table: u32,
    stream: &[u8],
    low_bits: Option<&[u8]>,
) -> RawResult<Vec<u16>> {
    let tables = usize::try_from(table)
        .ok()
        .and_then(|table| TABLES.get(table))
        .ok_or_else(|| RawError::Unsupported(format!("CRW decoder table {table}")))?
        .map(build);
    let width = size.width() as usize;
    let pixels = width * size.height() as usize;
    if !pixels.is_multiple_of(BLOCK) {
        return Err(crw_error(format!(
            "{}x{} pixels are not whole blocks of {BLOCK}",
            size.width(),
            size.height()
        )));
    }
    // This bounds the memory by the length of the file.
    if pixels / BLOCK > stream.len() * 8 / MIN_BLOCK_BITS {
        return Err(crw_error("the compressed data is too short for the sensor"));
    }
    let raised = low_bits.is_some() && size.width() == FIVE_MEGAPIXEL_WIDTH;

    let mut pump = BitPump::new(stream);
    let mut output = vec![0; pixels];
    let mut low_bits = low_bits.map(|low_bits| low_bits.as_chunks::<{ BLOCK / 4 }>().0.iter());
    // The predictors of the even and odd columns, the first difference of the last block,
    // and the pixels left in the row.
    let mut previous = [0; 2];
    let mut first = 0;
    let mut row = 0;
    for samples in output.as_chunks_mut::<BLOCK>().0 {
        let mut block = read_block(&tables, &mut pump)
            .ok_or_else(|| crw_error("invalid code in the compressed data"))?;
        block[0] += first;
        first = block[0];
        let mut out_of_range = false;
        for (at, (sample, difference)) in samples.iter_mut().zip(block).enumerate() {
            if row == 0 {
                previous = [ROW_START; 2];
                row = width;
            }
            row -= 1;
            // Sensors have an even width, so this is the parity of the column.
            let value = previous[at % 2] + difference;
            previous[at % 2] = value;
            out_of_range |= !(0..=HIGHEST).contains(&value);
            *sample = value as u16;
        }
        if pump.overrun() {
            return Err(crw_error("the compressed data ends before the sensor"));
        }
        // Checked before the next block, so that the sums stay small.
        if out_of_range {
            return Err(crw_error("a value of the compressed data is out of range"));
        }
        if let Some(packed) = low_bits.as_mut().and_then(Iterator::next) {
            for (samples, packed) in samples.as_chunks_mut::<4>().0.iter_mut().zip(packed) {
                for (at, sample) in samples.iter_mut().enumerate() {
                    *sample = *sample << 2 | u16::from(packed >> (2 * at) & 3);
                    if raised && *sample < FIVE_MEGAPIXEL_START {
                        *sample += 2;
                    }
                }
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The code of `symbol` in `codes`, with its length.
    fn code(codes: &Codes, symbol: u8) -> (u32, u32) {
        let mut code = 0;
        let mut last = 0;
        for &(length, symbols) in codes {
            code <<= length - last;
            last = length;
            if let Some(at) = symbols.iter().position(|&other| other == symbol) {
                return (code + at as u32, length.into());
            }
            code += symbols.len() as u32;
        }
        panic!("no code for {symbol:#x}");
    }

    /// Writes bits as JPEG does, with a zero behind each `0xff`.
    #[derive(Default)]
    struct BitWriter {
        data: Vec<u8>,
        bits: u64,
        count: u32,
    }

    impl BitWriter {
        fn put(&mut self, (value, count): (u32, u32)) {
            self.bits = self.bits << count | u64::from(value);
            self.count += count;
            while self.count >= 8 {
                self.count -= 8;
                let byte = (self.bits >> self.count) as u8;
                self.data.push(byte);
                if byte == 0xFF {
                    self.data.push(0);
                }
            }
        }

        fn finish(mut self) -> Vec<u8> {
            self.put((0x7F, 7));
            self.data
        }
    }

    /// Compresses 10-bit `values` of rows of `width`.
    pub(crate) fn encode(table: usize, width: usize, values: &[u16]) -> Vec<u8> {
        let mut writer = BitWriter::default();
        let mut previous = [ROW_START; 2];
        let mut first = 0;
        for (index, block) in values.as_chunks::<BLOCK>().0.iter().enumerate() {
            let mut run = 0;
            for (at, &value) in block.iter().enumerate() {
                if (index * BLOCK + at).is_multiple_of(width) {
                    previous = [ROW_START; 2];
                }
                let mut difference = i32::from(value) - previous[at % 2];
                previous[at % 2] = value.into();
                if at == 0 {
                    difference -= first;
                    first += difference;
                }
                let size = 32 - difference.unsigned_abs().leading_zeros();
                if at > 0 && size == 0 {
                    run += 1;
                    continue;
                }
                let codes = TABLES[table][usize::from(at > 0)];
                while run >= 16 {
                    writer.put(code(codes, 0xF0));
                    run -= 16;
                }
                writer.put(code(codes, run << 4 | size as u8));
                run = 0;
                let bits = if difference < 0 {
                    difference + (1 << size) - 1
                } else {
                    difference
                };
                writer.put((bits as u32, size));
            }
            if run > 0 {
                writer.put(code(TABLES[table][1], 0));
            }
        }
        writer.finish()
    }

    /// Values from 0 to 1023 with flat areas, small steps, and jumps across the range.
    pub(crate) fn picture(pixels: usize) -> Vec<u16> {
        let mut state = 1u32;
        let mut value = 512;
        (0..pixels)
            .map(|at| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let random = (state >> 16) as i32;
                match at / 90 % 4 {
                    0 => {}
                    1 => value = (value + random % 7 - 3).clamp(0, 1023),
                    2 if random % 23 == 0 => value = random % 1024,
                    3 => value = [0, 1023, random % 1024][random as usize % 3],
                    _ => {}
                }
                value as u16
            })
            .collect()
    }

    fn size(width: u32, height: u32) -> Dimensions {
        Dimensions::new(width, height).unwrap()
    }

    #[test]
    fn the_tables_have_the_symbols_of_jpeg() {
        for [first, others] in TABLES {
            let sorted = |codes: &Codes| {
                let mut symbols: Vec<u8> = codes.iter().flat_map(|c| c.1).copied().collect();
                symbols.sort_unstable();
                symbols
            };
            assert_eq!(sorted(first), (0..12).collect::<Vec<u8>>());
            let mut expected = vec![0x00, 0xF0];
            expected.extend((0..16).flat_map(|run| (1..=10).map(move |size| run << 4 | size)));
            expected.sort_unstable();
            assert_eq!(sorted(others), expected);
        }
    }

    #[test]
    fn pictures_survive_compression() {
        for table in 0..3 {
            // Blocks that end with the rows, and ones that run into the next.
            for (width, height) in [(64, 3), (128, 8), (88, 16), (24, 64), (2672, 12)] {
                let pixels = (width * height) as usize;
                let values = picture(pixels);
                let data = encode(table, width as usize, &values);
                let table = table as u32;
                let decoded = decode(size(width, height), table, &data, None).unwrap();
                assert!(decoded == values, "table {table}, {width}x{height}");

                let low_bits: Vec<u8> = (0..pixels / 4).map(|at| (at * 37) as u8).collect();
                let decoded = decode(size(width, height), table, &data, Some(&low_bits)).unwrap();
                for (at, (sample, value)) in decoded.into_iter().zip(&values).enumerate() {
                    let low = low_bits[at / 4] >> (2 * (at % 4)) & 3;
                    let mut expected = value << 2 | u16::from(low);
                    if width == 2672 && expected < 512 {
                        expected += 2;
                    }
                    assert_eq!(sample, expected, "table {table}, {width}x{height}, {at}");
                }
            }
        }
    }

    #[test]
    fn data_that_ends_early_is_an_error() {
        let values = picture(256 * 8);
        let data = encode(0, 256, &values);
        for length in 0..data.len() - 1 {
            let result = decode(size(256, 8), 0, &data[..length], None);
            assert!(matches!(result, Err(RawError::Format(_))), "{length} bytes");
        }
    }

    #[test]
    fn a_short_stream_does_not_size_the_output() {
        let error = decode(size(65_472, 65_472), 0, &[0; 100], None).unwrap_err();
        assert!(error.to_string().contains("too short"), "{error}");
    }

    #[test]
    fn changed_bits_do_not_panic() {
        let values = picture(256 * 8);
        for table in 0..3 {
            let mut data = encode(table, 256, &values);
            let mut refused = 0;
            for bit in 0..data.len() * 8 {
                data[bit / 8] ^= 1 << (bit % 8);
                match decode(size(256, 8), table as u32, &data, None) {
                    Ok(samples) => assert_eq!(samples.len(), values.len()),
                    Err(_) => refused += 1,
                }
                data[bit / 8] ^= 1 << (bit % 8);
            }
            assert!(refused > data.len(), "{refused} of {} bits", data.len() * 8);
        }
    }

    #[test]
    fn malformed_blocks_are_errors() {
        let flat = code(TABLES[0][0], 0);
        let end = code(TABLES[0][1], 0);
        let skip = code(TABLES[0][1], 0xF0);
        let stream = |codes: &[(u32, u32)]| {
            let mut writer = BitWriter::default();
            for &code in codes {
                writer.put(code);
            }
            let mut data = writer.finish();
            data.extend([0; 8]);
            decode(size(64, 1), 0, &data, None)
        };
        assert_eq!(stream(&[flat, end]).unwrap(), [512; 64]);
        for (name, codes) in [
            // The code of all ones is not used.
            ("no first code", vec![(0xFFFF, 16)]),
            ("no other code", vec![flat, (0xFFFF, 16)]),
            ("a run past the block", vec![flat, skip, skip, skip, skip]),
            // 11 bits of ones are 2047.
            (
                "a value past 10 bits",
                vec![code(TABLES[0][0], 11), (2047, 11), end],
            ),
            (
                "a negative value",
                vec![code(TABLES[0][0], 11), (0, 11), end],
            ),
        ] {
            let result = stream(&codes);
            assert!(matches!(result, Err(RawError::Format(_))), "{name}");
        }
    }

    #[test]
    fn unknown_shapes_are_refused() {
        let error = decode(size(64, 1), 3, &[0; 100], None).unwrap_err();
        assert!(error.is_unsupported(), "{error}");
        let error = decode(size(60, 1), 0, &[0; 100], None).unwrap_err();
        assert!(error.to_string().contains("whole blocks"), "{error}");
    }

    #[test]
    fn the_memory_of_the_tables_is_counted() {
        let held: usize = TABLES[0]
            .map(build)
            .iter()
            .map(|table| {
                table.huffval.capacity() + table.lookup.capacity() * size_of::<(i32, u8)>()
            })
            .sum();
        assert_eq!(held, MEMORY);
    }
}
