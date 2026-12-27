//! Fujifilm's compressed sensor data: adaptive Golomb codes of the difference between
//! each sample and a prediction from its neighbours, on independent vertical strips.
//!
//! See `references/fujifilm-raf/README.md` for the sources.

use rawshift_image_core::image::{Dimensions, XTransPattern};
use rawshift_image_core::{FormatError, RawError, RawResult};
use rawshift_image_ljpeg::BitPump;
use rayon::prelude::*;

/// The first bytes of compressed data.
pub(crate) const SIGNATURE: [u8; 2] = [0x49, 0x53];
const HEADER_SIZE: usize = 16;

/// Sensor columns of a strip. The last strip of a file may show fewer.
const STRIP_WIDTH: usize = 768;
/// Sensor rows of a line, the unit in which a strip is coded.
const LINE_HEIGHT: usize = 6;
/// Samples of one colour in a coded row. Three columns of an X-Trans sensor share two.
const ROW_WIDTH: usize = STRIP_WIDTH * 2 / 3;
/// A coded row, with one sample on each side that repeats the row above.
const STRIDE: usize = ROW_WIDTH + 2;

/// Odd samples follow the even ones at this distance, as they use both neighbours.
const LEAD: usize = 8;

/// The statistics of a context are halved at this count, so that they follow the image.
const MAX_COUNT: i32 = 0x40;
/// Contexts of the main quantiser, and of each quantiser for flat areas.
const CONTEXTS: usize = 41;
const FLAT_CONTEXTS: usize = 5;

const RED: usize = 0;
const GREEN: usize = 1;
const BLUE: usize = 2;

fn malformed(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Raf(message.into()))
}

/// Which even samples of a coded row are the prediction itself, with no difference
/// stored. The sensor has no pixel of that colour there.
#[derive(Clone, Copy)]
enum Interpolated {
    None,
    /// Samples 0, 4, 8, ...
    First,
    /// Samples 2, 6, 10, ...
    Second,
    All,
}

impl Interpolated {
    fn contains(self, x: usize) -> bool {
        match self {
            Self::None => false,
            Self::First => x % 4 == 0,
            Self::Second => x % 4 == 2,
            Self::All => true,
        }
    }
}

/// A coded row: its colour, its number among the rows of that colour in the line, and
/// which samples it leaves out.
type Row = (usize, usize, Interpolated);

/// The pairs of rows of a line. The samples of a pair are interleaved.
const PASSES: [[Row; 2]; 6] = [
    [(RED, 0, Interpolated::All), (GREEN, 0, Interpolated::None)],
    [(GREEN, 1, Interpolated::None), (BLUE, 0, Interpolated::All)],
    [(RED, 1, Interpolated::First), (GREEN, 2, Interpolated::All)],
    [
        (GREEN, 3, Interpolated::None),
        (BLUE, 1, Interpolated::Second),
    ],
    [
        (RED, 2, Interpolated::Second),
        (GREEN, 4, Interpolated::None),
    ],
    [
        (GREEN, 5, Interpolated::All),
        (BLUE, 2, Interpolated::First),
    ],
];

/// How differences and gradients are quantised, for an error of up to `error` in each
/// sample. Without an error the compression is lossless.
#[derive(Clone, Copy)]
struct Quantiser {
    error: i32,
    /// The distance between two values that a difference can have.
    step: i32,
    /// Number of values that a difference can have.
    values: i32,
    /// Bits of a difference that is stored without a Golomb code.
    raw_bits: u32,
}

impl Quantiser {
    fn new(error: u8, max: i32) -> Self {
        let error = i32::from(error);
        let step = 2 * error + 1;
        let values = (max + 2 * error) / step + 1;
        Self {
            error,
            step,
            values,
            raw_bits: (values as u32).next_power_of_two().trailing_zeros(),
        }
    }

    /// The level of a gradient, from -4 to 4.
    #[inline]
    fn level(&self, gradient: i32) -> i32 {
        let Self { error, .. } = *self;
        let size = gradient.abs();
        let level = i32::from(size > error)
            + i32::from(size >= 3 * error + 0x12)
            + i32::from(size >= 5 * error + 0x43)
            + i32::from(size >= 7 * error + 0x114);
        level * gradient.signum()
    }
}

/// The statistics of one context: the sum of the sizes of its differences and their
/// count, which give the parameter of the Golomb code.
#[derive(Clone, Copy)]
struct Context {
    sum: i32,
    count: i32,
}

impl Context {
    fn new(quantiser: &Quantiser) -> Self {
        Self {
            sum: ((quantiser.values + 0x20) >> 6).max(2),
            count: 1,
        }
    }

    #[inline]
    fn golomb_bits(self) -> u32 {
        (0..15)
            .find(|&bits| self.count << bits >= self.sum)
            .unwrap_or(15)
    }

    #[inline]
    fn update(&mut self, difference: i32) {
        self.sum += difference.abs();
        if self.count == MAX_COUNT {
            self.sum >>= 1;
            self.count >>= 1;
        }
        self.count += 1;
    }
}

/// Contexts for even and for odd samples, in three sets that the passes take in turn.
type Contexts<const N: usize> = [[[Context; N]; 3]; 2];

fn contexts<const N: usize>(quantiser: &Quantiser) -> Contexts<N> {
    [[[Context::new(quantiser); N]; 3]; 2]
}

/// The state of a strip.
struct Strip<'a> {
    pump: BitPump<'a>,
    max: i32,
    /// Most bits of a code, as four times the bit depth.
    max_bits: u32,
    quantiser: Quantiser,
    contexts: Contexts<CONTEXTS>,
    /// For flat areas of lossy files, with an error of 0, 1, and 2.
    flat: [(Quantiser, Contexts<FLAT_CONTEXTS>); 3],
    /// The last two rows of each colour in the previous line, then those of this line.
    rows: [Vec<u16>; 3],
}

impl<'a> Strip<'a> {
    fn new(data: &'a [u8], bit_depth: u8) -> Self {
        let max = (1 << bit_depth) - 1;
        let quantiser = Quantiser::new(0, max);
        Self {
            pump: BitPump::plain(data),
            max,
            max_bits: 4 * u32::from(bit_depth),
            quantiser,
            contexts: contexts(&quantiser),
            flat: [0, 1, 2].map(|error| {
                let quantiser = Quantiser::new(error, max);
                (quantiser, contexts(&quantiser))
            }),
            rows: [3, 6, 3].map(|rows| vec![0; (rows + 2) * STRIDE]),
        }
    }

    /// Sets the largest error of the next line. A new one starts the statistics over.
    fn set_error(&mut self, error: u8) {
        if self.quantiser.error != i32::from(error) {
            self.quantiser = Quantiser::new(error, self.max);
            self.contexts = contexts(&self.quantiser);
        }
    }

    /// Decodes the next line into [`rows`](Self::rows).
    fn decode_line(&mut self) -> RawResult<()> {
        for rows in &mut self.rows {
            let kept = rows.len() - 2 * STRIDE;
            rows.copy_within(kept.., 0);
        }
        for (pass, pair) in PASSES.iter().enumerate() {
            for &(color, row, _) in pair {
                let start = (row + 2) * STRIDE;
                let rows = &mut self.rows[color];
                rows[start] = rows[start - STRIDE + 1];
                rows[start + STRIDE - 1] = rows[start - 2];
            }
            let set = pass % 3;
            for x in (0..ROW_WIDTH + LEAD).step_by(2) {
                if x < ROW_WIDTH {
                    for &(color, row, interpolated) in pair {
                        self.decode_even(color, row, x, interpolated.contains(x), set)?;
                    }
                }
                if x >= LEAD {
                    for &(color, row, _) in pair {
                        self.decode_odd(color, row, x + 1 - LEAD, set)?;
                    }
                }
            }
        }
        if self.pump.overrun() {
            return Err(malformed("compressed strip ends before its last line"));
        }
        Ok(())
    }

    /// Decodes an even sample, predicted from the two rows above.
    #[inline]
    fn decode_even(
        &mut self,
        color: usize,
        row: usize,
        x: usize,
        interpolated: bool,
        set: usize,
    ) -> RawResult<()> {
        let rows = &mut self.rows[color];
        let i = (row + 2) * STRIDE + x + 1;
        let at = |i: usize| i32::from(rows[i]);
        let above = i - STRIDE;
        let (up, left, right) = (at(above), at(above - 1), at(above + 1));
        let far_up = at(above - STRIDE);

        let [to_left, to_right, to_far_up] = [left, right, far_up].map(|n| (n - up).abs());
        // Leave out the neighbour that differs most, if one does.
        let others = if to_left > to_far_up && to_left > to_right {
            far_up + right
        } else if to_right > to_left && to_right > to_far_up {
            far_up + left
        } else {
            left + right
        };
        let predicted = (others + 2 * up) >> 2;
        let sample = if interpolated {
            predicted as u16
        } else {
            self.decode_sample(predicted, [up - far_up, left - up], 0, set)?
        };
        self.rows[color][i] = sample;
        Ok(())
    }

    /// Decodes an odd sample, predicted from both neighbours and the row above.
    #[inline]
    fn decode_odd(&mut self, color: usize, row: usize, x: usize, set: usize) -> RawResult<()> {
        let rows = &mut self.rows[color];
        let i = (row + 2) * STRIDE + x + 1;
        let at = |i: usize| i32::from(rows[i]);
        let above = i - STRIDE;
        let (up, up_left, up_right) = (at(above), at(above - 1), at(above + 1));
        let (left, right) = (at(i - 1), at(i + 1));

        let is_extreme = (up > up_left && up > up_right) || (up < up_left && up < up_right);
        let predicted = if is_extreme {
            (left + right + 2 * up) >> 2
        } else {
            (left + right) >> 1
        };
        let sample = self.decode_sample(predicted, [up - up_left, up_left - left], 1, set)?;
        self.rows[color][i] = sample;
        Ok(())
    }

    /// Decodes a difference and adds it to `predicted`. The two `gradients` around the
    /// sample choose the context, and so does its position, `odd` or not.
    #[inline]
    fn decode_sample(
        &mut self,
        predicted: i32,
        gradients: [i32; 2],
        odd: usize,
        set: usize,
    ) -> RawResult<u16> {
        let activity = gradients[0].abs() + gradients[1].abs();
        let flat_quantisers = self.quantiser.error.min(3) as usize;
        let flat = self.flat[..flat_quantisers]
            .iter_mut()
            .find(|(quantiser, _)| activity <= quantiser.error + 5);
        let is_flat = flat.is_some();
        let (quantiser, contexts) = match flat {
            Some((quantiser, contexts)) => (&*quantiser, &mut contexts[odd][set][..]),
            None => (&self.quantiser, &mut self.contexts[odd][set][..]),
        };
        let [first, second] = gradients.map(|gradient| quantiser.level(gradient));
        // Flat areas only have levels of -1 to 1.
        let index = first * if is_flat { 3 } else { 9 } + second;
        let context = &mut contexts[index.unsigned_abs() as usize];

        let zeros = zero_run(&mut self.pump)?;
        let code = if zeros < self.max_bits - quantiser.raw_bits - 1 {
            let bits = context.golomb_bits();
            (zeros << bits) + self.pump.get_bits(bits)
        } else {
            self.pump.get_bits(quantiser.raw_bits) + 1
        } as i32;
        if code >= quantiser.values {
            return Err(malformed("difference out of range"));
        }
        // Even codes are the differences from zero up, and odd codes those below.
        let difference = if code % 2 == 0 {
            code / 2
        } else {
            -1 - code / 2
        };
        context.update(difference);

        let difference = if index < 0 { -difference } else { difference };
        let mut value = predicted + difference * quantiser.step;
        // Differences are taken modulo the range of a sample.
        let range = quantiser.values * quantiser.step;
        if value < -quantiser.error {
            value += range;
        } else if value > quantiser.error + self.max {
            value -= range;
        }
        Ok(value.clamp(0, self.max) as u16)
    }

    /// Copies the decoded line to the sensor rows it covers.
    fn write_line(&self, output: &mut [&mut [u16]], pattern: &XTransPattern) {
        for (y, (output, cells)) in output.iter_mut().zip(&pattern.cells).enumerate() {
            // The coded row that each of six columns comes from, and its first sample.
            // Red and blue share a coded row between two sensor rows.
            let sources: [(&[u16], usize); 6] = std::array::from_fn(|x| {
                let color = usize::from(cells[x]);
                let row = 2 + if color == GREEN { y } else { y / 2 };
                let sample = x / 3 * 2 + usize::from(x % 3 != 0);
                (&self.rows[color][row * STRIDE + 1..], sample)
            });
            for (group, output) in output.chunks_mut(6).enumerate() {
                for (output, (row, sample)) in output.iter_mut().zip(sources) {
                    *output = row[group * 4 + sample];
                }
            }
        }
    }
}

/// Reads zeros up to the next one, and returns their number.
#[inline]
fn zero_run(pump: &mut BitPump) -> RawResult<u32> {
    let mut zeros = 0;
    loop {
        let next = pump.peek(32).leading_zeros();
        if next < 32 {
            pump.consume(next + 1);
            return Ok(zeros + next);
        }
        pump.consume(32);
        zeros += 32;
        // No code is this long.
        if zeros > 64 {
            return Err(malformed("invalid code in compressed data"));
        }
    }
}

/// The header of compressed data.
struct Header {
    lossless: bool,
    bit_depth: u8,
    strips: usize,
    lines: usize,
}

impl Header {
    fn read(data: &[u8], size: Dimensions, bit_depth: u8) -> RawResult<Self> {
        let header: &[u8; HEADER_SIZE] = data
            .first_chunk()
            .ok_or_else(|| malformed("compressed data is truncated"))?;
        if header[..2] != SIGNATURE {
            return Err(malformed("compressed data without its signature"));
        }
        let field = |offset| u32::from(u16::from_be_bytes([header[offset], header[offset + 1]]));
        let lossless = match header[2] {
            0 => false,
            1 => true,
            other => return Err(RawError::Unsupported(format!("RAF compression {other}"))),
        };
        match header[3] {
            16 => {}
            0 => {
                return Err(RawError::Unsupported(
                    "RAF compressed data of a Bayer sensor".into(),
                ));
            }
            other => return Err(malformed(format!("compressed data of sensor type {other}"))),
        }
        let (width, height) = (size.width(), size.height());
        let header = Self {
            lossless,
            bit_depth: header[4],
            strips: header[13].into(),
            lines: field(14) as usize,
        };
        // The other fields follow from these.
        let is_consistent = matches!(header.bit_depth, 12 | 14 | 16)
            && header.bit_depth == bit_depth
            && (field(9), field(5)) == (width, height)
            && field(11) as usize == STRIP_WIDTH
            && header.strips == (width as usize).div_ceil(STRIP_WIDTH)
            && header.lines * LINE_HEIGHT == height as usize;
        if !is_consistent {
            return Err(malformed(format!(
                "compressed data does not describe {width}x{height} samples of {bit_depth} bits"
            )));
        }
        // Every camera file that proves this decoder has 14 bits.
        if header.bit_depth != 14 {
            return Err(RawError::Unsupported(format!(
                "RAF compressed data of {bit_depth} bits"
            )));
        }
        Ok(header)
    }
}

/// Splits `length` bytes off the front of `data`.
fn take<'a>(data: &mut &'a [u8], length: usize) -> RawResult<&'a [u8]> {
    data.split_off(..length)
        .ok_or_else(|| malformed("compressed data is truncated"))
}

/// Decodes compressed data of an X-Trans sensor.
///
/// # Errors
/// [`RawError::Unsupported`] for data of a Bayer sensor or of 12 or 16 bits, and
/// [`RawError::Format`] for data that is malformed, truncated, or of another size.
/// Strips too short for their size are refused before memory is reserved.
pub(crate) fn decode(
    mut data: &[u8],
    size: Dimensions,
    bit_depth: u8,
    pattern: Option<&XTransPattern>,
) -> RawResult<Vec<u16>> {
    let header = Header::read(data, size, bit_depth)?;
    let pattern = pattern.ok_or_else(|| malformed("X-Trans data without a colour layout"))?;
    take(&mut data, HEADER_SIZE)?;

    let sizes = take(&mut data, (header.strips * 4).next_multiple_of(16))?;
    let sizes = &sizes.as_chunks().0[..header.strips];
    // The largest error of each line, for each strip in turn.
    let errors = if header.lossless {
        None
    } else {
        let row = header.lines.next_multiple_of(16);
        Some(take(&mut data, header.strips * row)?.chunks_exact(row))
    };
    let mut errors = errors.into_iter().flatten();
    // Odd samples always have a code, of one bit or more.
    let min_strip = header.lines * PASSES.len() * ROW_WIDTH / 8;
    let mut strips = Vec::with_capacity(header.strips);
    for &strip in sizes {
        let strip = take(&mut data, u32::from_be_bytes(strip) as usize)?;
        if strip.len() < min_strip {
            return Err(malformed("compressed strip is too short for its size"));
        }
        strips.push((strip, errors.next()));
    }

    let width = size.width() as usize;
    let mut output = vec![0; width * size.height() as usize];
    let mut parts: Vec<Vec<&mut [u16]>> = strips.iter().map(|_| Vec::new()).collect();
    for row in output.chunks_exact_mut(width) {
        for (rows, part) in parts.iter_mut().zip(row.chunks_mut(STRIP_WIDTH)) {
            rows.push(part);
        }
    }
    parts
        .into_par_iter()
        .zip(strips)
        .try_for_each(|(mut rows, (data, errors))| {
            let mut strip = Strip::new(data, header.bit_depth);
            for (line, rows) in rows.as_chunks_mut::<LINE_HEIGHT>().0.iter_mut().enumerate() {
                if let Some(errors) = errors {
                    strip.set_error(errors[line]);
                }
                strip.decode_line()?;
                strip.write_line(rows, pattern);
            }
            RawResult::Ok(())
        })?;
    Ok(output)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Compressed data of `width` x 12 samples of 14 bits, whose strips hold `strip`.
    /// Lossy data has the same `error` for every line.
    pub(crate) fn build(width: u16, error: Option<u8>, strip: &[u8]) -> Vec<u8> {
        const LINES: u16 = 2;
        let strips = usize::from(width).div_ceil(STRIP_WIDTH);
        let mut data = SIGNATURE.to_vec();
        data.extend([error.is_none().into(), 16, 14]);
        for value in [
            LINES * LINE_HEIGHT as u16,
            (strips * STRIP_WIDTH) as u16,
            width,
            STRIP_WIDTH as u16,
        ] {
            data.extend(value.to_be_bytes());
        }
        data.push(strips as u8);
        data.extend(LINES.to_be_bytes());
        for _ in 0..strips {
            data.extend((strip.len() as u32).to_be_bytes());
        }
        data.resize(data.len().next_multiple_of(16), 0);
        if let Some(error) = error {
            for _ in 0..strips {
                data.extend([error; LINES as usize]);
                data.resize(data.len().next_multiple_of(16), 0);
            }
        }
        for _ in 0..strips {
            data.extend(strip);
        }
        data
    }

    fn decode_14(data: &[u8], width: u32) -> RawResult<Vec<u16>> {
        let size = Dimensions::new(width, 12).unwrap();
        decode(data, size, 14, Some(&XTransPattern::standard()))
    }

    /// Bytes without a pattern, from a linear congruential generator.
    fn noise(length: usize) -> Vec<u8> {
        let mut state = 1u32;
        let next = std::iter::repeat_with(|| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        });
        next.take(length).collect()
    }

    /// A code of `1` and zeros is no difference, so the image stays at the prediction
    /// from an empty sensor. The parameter of the code falls as the count rises.
    #[test]
    fn zero_differences_keep_the_prediction() {
        let mut bits = Vec::new();
        let mut contexts = contexts::<1>(&Quantiser::new(0, 0x3FFF));
        // Every sample has the context of a flat area.
        for _ in 0..2 {
            for (pass, pair) in PASSES.iter().enumerate() {
                let mut code = |odd: usize| {
                    let context: &mut Context = &mut contexts[odd][pass % 3][0];
                    bits.push(1);
                    bits.resize(bits.len() + context.golomb_bits() as usize, 0);
                    context.update(0);
                };
                for x in (0..ROW_WIDTH + LEAD).step_by(2) {
                    if x < ROW_WIDTH {
                        let coded = pair.iter().filter(|row| !row.2.contains(x));
                        coded.for_each(|_| code(0));
                    }
                    if x >= LEAD {
                        pair.iter().for_each(|_| code(1));
                    }
                }
            }
        }
        let strip: Vec<u8> = bits
            .chunks(8)
            .map(|byte| (0..8).fold(0, |all, i| all << 1 | byte.get(i).copied().unwrap_or(0)))
            .collect();
        for width in [6, 768, 1000] {
            let decoded = decode_14(&build(width, None, &strip), width.into()).unwrap();
            assert_eq!(decoded, vec![0; usize::from(width) * 12]);
        }
        // The stream is used up to its last byte.
        let short = &strip[..strip.len() - 1];
        assert!(decode_14(&build(6, None, short), 6).is_err());
    }

    /// The levels of rawspeed and LibRaw for an error of 0 and of 1, at each limit.
    #[test]
    fn gradients_are_quantised_symmetrically() {
        for (error, limits) in [(0, [1, 0x12, 0x43, 0x114]), (1, [2, 0x15, 0x48, 0x11B])] {
            let quantiser = Quantiser::new(error, 0x3FFF);
            assert_eq!(quantiser.level(0), 0);
            for (level, limit) in (1..).zip(limits) {
                assert_eq!(quantiser.level(limit), level);
                assert_eq!(quantiser.level(-limit), -level);
                assert_eq!(quantiser.level(limit - 1), level - 1);
            }
        }
    }

    #[test]
    fn a_context_adapts_its_code_and_forgets() {
        let mut context = Context { sum: 256, count: 1 };
        assert_eq!(context.golomb_bits(), 8);
        context.update(-257);
        assert_eq!((context.sum, context.count), (513, 2));
        assert_eq!(context.golomb_bits(), 9);
        context.count = MAX_COUNT;
        context.update(1);
        assert_eq!((context.sum, context.count), (257, 33));
        let steep = Context {
            sum: i32::MAX,
            count: 1,
        };
        assert_eq!(steep.golomb_bits(), 15);
    }

    #[test]
    fn zero_runs_cross_words_and_end() {
        let mut data = [0; 12];
        data[4] = 0b0001_0000;
        data[5] = 0b1000_0000;
        let mut pump = BitPump::plain(&data);
        assert_eq!(zero_run(&mut pump).unwrap(), 35);
        assert_eq!(zero_run(&mut pump).unwrap(), 4);
        assert!(zero_run(&mut pump).is_err());
    }

    #[test]
    fn a_header_that_contradicts_the_file_is_an_error() {
        let data = build(1000, None, &noise(4000));
        for (offset, value) in [
            (0, 0x4A),  // signature
            (3, 1),     // sensor
            (4, 12),    // bit depth
            (6, 13),    // height
            (10, 0xE9), // width
            (12, 1),    // strip width
            (13, 1),    // strips
            (15, 1),    // lines
        ] {
            let mut data = data.clone();
            data[offset] = value;
            let error = decode_14(&data, 1000).unwrap_err();
            assert!(!error.is_unsupported(), "byte {offset}: {error}");
        }
        let size = Dimensions::new(1000, 12).unwrap();
        assert!(decode(&data, size, 14, None).is_err());
        // Bayer, and a compression that nothing names.
        for (offset, value) in [(3, 0), (2, 2)] {
            let mut data = data.clone();
            data[offset] = value;
            assert!(decode_14(&data, 1000).unwrap_err().is_unsupported());
        }
    }

    /// The format has data of 12 and 16 bits, but no sample file proves them.
    #[test]
    fn bit_depths_without_a_sample_are_unsupported() {
        let size = Dimensions::new(1000, 12).unwrap();
        for lossy in [None, Some(1)] {
            let mut data = build(1000, lossy, &noise(20_000));
            for (bit_depth, unsupported) in [(12, true), (16, true), (13, false)] {
                data[4] = bit_depth;
                let pattern = Some(&XTransPattern::standard());
                let error = decode(&data, size, bit_depth, pattern).unwrap_err();
                assert_eq!(error.is_unsupported(), unsupported, "{bit_depth}: {error}");
            }
        }
    }

    /// Any data decodes or fails, and does not panic.
    #[test]
    fn arbitrary_and_truncated_data_never_panics() {
        for error in [None, Some(0), Some(1), Some(3), Some(255)] {
            for strip in [noise(20_000), vec![0xFF; 20_000], vec![0; 20_000]] {
                let _ = decode_14(&build(1000, error, &strip), 1000);
            }
            let data = build(1000, error, &noise(1000));
            for length in (0..data.len()).step_by(7) {
                assert!(decode_14(&data[..length], 1000).is_err(), "{length} bytes");
            }
        }
    }
}
