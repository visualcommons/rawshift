//! The entropy coder of a subband.
//!
//! It resembles JPEG-LS (ITU-T T.87): the median edge prediction, the run mode, and
//! Golomb-Rice codes with a parameter that follows the data. But one parameter serves the
//! whole subband, and it follows the last code instead of the mean of a context.

use rawshift_image_core::RawResult;
use rawshift_image_ljpeg::BitPump;

use super::malformed;

/// A code that starts with this many zeros or more holds its value in full.
#[derive(Clone, Copy)]
pub(super) struct Escape {
    pub zeros: u32,
    /// The size of the value.
    pub bits: u32,
}

pub(super) const COEFFICIENT_ESCAPE: Escape = Escape {
    zeros: 41,
    bits: 21,
};
pub(super) const QUANTISER_ESCAPE: Escape = Escape { zeros: 23, bits: 8 };

/// The highest Golomb parameter of coefficients, and of quantisers.
pub(super) const MAX_COEFFICIENT_PARAMETER: u32 = 15;
pub(super) const MAX_QUANTISER_PARAMETER: u32 = 7;

/// The states of the run mode, whose run length is 2 to the power of [`run_bits`].
const LAST_RUN_STATE: u32 = 31;

/// The exponent of the run length in `state`, which T.87 A.7.1.2 calls J: it grows by one
/// every four states up to 4, then every two up to 8, and then with every state.
pub(super) fn run_bits(state: u32) -> u32 {
    match state {
        0..16 => state / 4,
        16..24 => state / 2 - 4,
        _ => state - 16,
    }
}

/// Adaptive Golomb-Rice codes.
pub(super) struct Codes<'a> {
    pump: BitPump<'a>,
    pub parameter: u32,
    max_parameter: u32,
    pub escape: Escape,
    pub run_state: u32,
}

impl<'a> Codes<'a> {
    pub fn new(data: &'a [u8], max_parameter: u32, escape: Escape) -> Self {
        Self {
            pump: BitPump::plain(data),
            parameter: 0,
            max_parameter,
            escape,
            run_state: 0,
        }
    }

    /// Reads a code: a number of zeros, a one, and the lowest bits of the value.
    #[inline]
    fn next(&mut self) -> RawResult<u32> {
        let word = self.pump.peek(32);
        let zeros = word.leading_zeros();
        let length = zeros + 1 + self.parameter;
        if zeros < self.escape.zeros && length <= 32 {
            self.pump.consume(length);
            let low = word >> (32 - length) & ((1 << self.parameter) - 1);
            return Ok(zeros << self.parameter | low);
        }
        self.next_long()
    }

    /// Reads a code that is an escape, or does not fit in 32 bits.
    #[cold]
    fn next_long(&mut self) -> RawResult<u32> {
        let mut zeros = 0;
        loop {
            let more = self.pump.peek(32).leading_zeros();
            zeros += more;
            if more < 32 {
                self.pump.consume(more + 1);
                break;
            }
            self.pump.consume(32);
            // No code is this long.
            if zeros >= 64 {
                return Err(malformed("Invalid code in the sensor data"));
            }
        }
        Ok(if zeros >= self.escape.zeros {
            self.pump.get_bits(self.escape.bits)
        } else {
            zeros << self.parameter | self.pump.get_bits(self.parameter)
        })
    }

    /// Moves the parameter towards the size of `code`.
    #[inline]
    pub fn adapt(&mut self, code: u32) {
        let scaled = code >> self.parameter;
        let too_large = code < (1 << self.parameter) >> 1;
        self.parameter =
            (self.parameter - u32::from(too_large) + u32::from(scaled > 2) + u32::from(scaled > 5))
                .min(self.max_parameter);
    }

    /// Reads the length of a run, which `left` columns have room for.
    fn run(&mut self, left: usize) -> RawResult<usize> {
        let pump = &mut self.pump;
        if pump.get_bits(1) == 0 {
            return Ok(0);
        }
        let mut run = 1;
        while run < left && pump.get_bits(1) == 1 {
            run += 1usize << run_bits(self.run_state);
            if run > left {
                return Ok(left);
            }
            self.run_state = (self.run_state + 1).min(LAST_RUN_STATE);
        }
        if run < left {
            run += pump.get_bits(run_bits(self.run_state)) as usize;
            self.run_state = self.run_state.saturating_sub(1);
        }
        if run > left {
            return Err(malformed("A run in the sensor data leaves its row"));
        }
        Ok(run)
    }

    /// Fails once codes were read from past the end of the data.
    fn check(&self) -> RawResult<()> {
        if self.pump.overrun() {
            return Err(malformed("The sensor data is cut short"));
        }
        Ok(())
    }
}

/// The value of a code, whose lowest bit is the sign: 0, -1, 1, -2, 2.
#[inline]
fn signed(code: u32) -> i32 {
    (code >> 1) as i32 ^ -((code & 1) as i32)
}

/// The median edge prediction of T.87 A.4.1, from the neighbours on the left, above, and
/// above on the left.
#[inline]
pub(super) fn predict(left: i32, above: i32, above_left: i32) -> i32 {
    left.wrapping_add(above)
        .wrapping_sub(above_left)
        .clamp(left.min(above), left.max(above))
}

/// What a code tells about the next one, together with the slope of the row above there.
#[inline]
pub(super) fn blend(code: u32, above: i32, next_above: i32) -> u32 {
    let slope = next_above.wrapping_sub(above).unsigned_abs();
    (code.saturating_add(slope.saturating_mul(2))) >> 1
}

/// The decoder of one subband.
pub(super) struct Subband<'a> {
    codes: Codes<'a>,
    /// The row that was decoded last, and room for the next one. Both start one value
    /// before the first column.
    above: Vec<i32>,
    row: Vec<i32>,
    /// For a subband without prediction, the parameter after each column of the row above.
    parameters: Option<Vec<u32>>,
    first_row: bool,
}

impl<'a> Subband<'a> {
    /// The rows of `width` values in `data`. `predicted` ones are coded as differences,
    /// which holds for samples and for the lowest subband of a wavelet transform.
    pub fn new(data: &'a [u8], width: usize, predicted: bool) -> Self {
        Self {
            codes: Codes::new(data, MAX_COEFFICIENT_PARAMETER, COEFFICIENT_ESCAPE),
            above: vec![0; width + 1],
            row: vec![0; width + 1],
            parameters: (!predicted).then(|| vec![0; width]),
            first_row: true,
        }
    }

    /// The bytes that [`new`](Self::new) allocates.
    pub fn memory(width: usize, predicted: bool) -> u64 {
        let width = width as u64;
        let parameters = if predicted { 0 } else { width };
        (2 * (width + 1) + parameters) * size_of::<i32>() as u64
    }

    /// Decodes the next row.
    pub fn next(&mut self) -> RawResult<&[i32]> {
        match self.parameters.take() {
            Some(mut parameters) => {
                self.plain_row(&mut parameters)?;
                self.parameters = Some(parameters);
            }
            None => self.predicted_row()?,
        }
        self.codes.check()?;
        self.first_row = false;
        std::mem::swap(&mut self.above, &mut self.row);
        Ok(&self.above[1..])
    }

    fn predicted_row(&mut self) -> RawResult<()> {
        let Self { codes, .. } = self;
        let width = self.row.len() - 1;
        let (above, row) = (&self.above[..width + 1], &mut self.row[..width + 1]);
        let mut left = above[1];
        row[0] = left;
        let mut x = 0;
        while x < width {
            let mut here = above[x + 1];
            let mut prediction = predict(left, here, above[x]);
            // A flat neighbourhood starts a run of the value on the left. The value that
            // ends it is predicted from above. The last column never starts one.
            if left == here && above.get(x + 2) == Some(&left) {
                let run = codes.run(width - x)?;
                row[x + 1..=x + run].fill(left);
                x += run;
                if x == width {
                    break;
                }
                here = above[x + 1];
                prediction = here;
            }
            let code = codes.next()?;
            left = prediction.wrapping_add(signed(code));
            row[x + 1] = left;
            codes.adapt(match above.get(x + 2) {
                Some(&next) if !self.first_row => blend(code, here, next),
                _ => code,
            });
            x += 1;
        }
        Ok(())
    }

    fn plain_row(&mut self, parameters: &mut [u32]) -> RawResult<()> {
        let Self { codes, .. } = self;
        let width = parameters.len();
        let (above, row) = (&self.above[1..=width], &mut self.row[1..=width]);
        let mut left = 0;
        let mut x = 0;
        while x < width {
            let mut after_run = 0;
            // Zeros around start a run of zeros. The value that ends it is not zero, so its
            // code is one less. The last column never starts a run.
            if left == 0 && above[x] == 0 && above.get(x + 1) == Some(&0) {
                let run = codes.run(width - x)?;
                row[x..x + run].fill(0);
                parameters[x..x + run].fill(0);
                x += run;
                if x == width {
                    break;
                }
                after_run = 1;
            }
            let code = codes.next()?;
            left = signed(code + after_run);
            row[x] = left;
            codes.adapt(code);
            // Where the row above needed a much larger parameter, come closer to it.
            if let Some(&next) = parameters.get(x + 1)
                && next > codes.parameter + 1
            {
                codes.parameter += 1;
            }
            parameters[x] = codes.parameter;
            x += 1;
        }
        Ok(())
    }
}

/// Decodes `rows` rows of `width` quantisers. They are predicted as coefficients are, and
/// have no runs.
pub(super) fn read_quantisers(data: &[u8], width: usize, rows: usize) -> RawResult<Vec<i32>> {
    let mut codes = Codes::new(data, MAX_QUANTISER_PARAMETER, QUANTISER_ESCAPE);
    let mut above = vec![0; width + 1];
    let mut row = vec![0; width + 1];
    let mut values = Vec::with_capacity(width * rows);
    for y in 0..rows {
        row[0] = above[1];
        for x in 0..width {
            let code = codes.next()?;
            row[x + 1] = predict(row[x], above[x + 1], above[x]).wrapping_add(signed(code));
            codes.adapt(match above.get(x + 2) {
                Some(&next) if y > 0 => blend(code, above[x + 1], next),
                _ => code,
            });
        }
        codes.check()?;
        values.extend_from_slice(&row[1..]);
        std::mem::swap(&mut above, &mut row);
    }
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::super::test_encoder;
    use super::*;

    /// ITU-T T.87, A.7.1.2.
    #[test]
    fn run_lengths_grow_as_in_jpeg_ls() {
        let j: Vec<_> = (0..=LAST_RUN_STATE).map(run_bits).collect();
        assert_eq!(
            j,
            [
                0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 9, 10,
                11, 12, 13, 14, 15
            ]
        );
    }

    #[test]
    fn signs_alternate() {
        assert_eq!([0, 1, 2, 3, 4].map(signed), [0, -1, 1, -2, 2]);
    }

    #[test]
    fn predictions_follow_edges() {
        assert_eq!(predict(10, 20, 15), 15);
        assert_eq!(predict(10, 20, 5), 20);
        assert_eq!(predict(10, 20, 25), 10);
        assert_eq!(blend(3, 10, 4), 7);
        // Corrupt data can leave the range, which is not a panic.
        predict(i32::MAX, i32::MAX, i32::MIN);
        blend(u32::MAX, i32::MIN, i32::MAX);
    }

    #[test]
    fn codes_and_their_parameter() {
        // 00001 is 4. It is more than 2 times the size, so the parameter grows by 1. Then
        // 01 and 1 is 3, and 1 and 0 is 0, which makes the parameter smaller again.
        let mut codes = Codes::new(&[0b0000_1011, 0b1000_0000], 15, COEFFICIENT_ESCAPE);
        let mut next = || {
            let code = codes.next().unwrap();
            codes.adapt(code);
            (code, codes.parameter)
        };
        assert_eq!(next(), (4, 1));
        assert_eq!(next(), (3, 1));
        assert_eq!(next(), (0, 0));

        // 41 zeros, a one, and 21 bits.
        let bits = (1u64 << 21 | 0x12345) << 1;
        let data = bits.to_be_bytes();
        let mut codes = Codes::new(&data, 15, COEFFICIENT_ESCAPE);
        assert_eq!(codes.next().unwrap(), 0x12345);
        // The parameter grows by 2 at most, up to its limit.
        codes.adapt(0x12345);
        assert_eq!(codes.parameter, 2);
        for _ in 0..10 {
            codes.adapt(u32::MAX);
        }
        assert_eq!(codes.parameter, 15);
    }

    fn rows(width: usize) -> Vec<Vec<i32>> {
        test_encoder::picture(width, 40)
            .chunks(width)
            .map(|row| row.iter().map(|value| i32::from(*value) - 512).collect())
            .collect()
    }

    #[test]
    fn rows_survive_encoding() {
        for width in [1, 2, 3, 5, 97, 2000] {
            let rows = rows(width);
            for (data, is_predicted) in [
                (test_encoder::predicted(&rows, true), true),
                (test_encoder::plain(&rows), false),
            ] {
                let mut subband = Subband::new(&data, width, is_predicted);
                for (y, row) in rows.iter().enumerate() {
                    assert_eq!(subband.next().unwrap(), row, "{width} {is_predicted} {y}");
                }
                // Nothing is left for another row that is not zero.
                let cut = &data[..data.len() - 1];
                let mut subband = Subband::new(cut, width, is_predicted);
                assert!((0..rows.len()).any(|_| subband.next().is_err()));
            }
        }
    }

    #[test]
    fn quantisers_survive_encoding() {
        let rows: Vec<Vec<i32>> = (0..20)
            .map(|y| (0..33).map(|x| (x * y) % 13 + y / 5 * 40).collect())
            .collect();
        let data = test_encoder::predicted(&rows, false);
        assert_eq!(read_quantisers(&data, 33, 20).unwrap(), rows.concat());
        assert!(read_quantisers(&data[..data.len() - 1], 33, 20).is_err());
    }

    #[test]
    fn a_run_past_its_row_is_an_error() {
        // A run of 1, and then 1 bit that adds 1 to it, in a row of 2 columns with 1 left.
        let mut codes = Codes::new(&[0b1000_0000], 15, COEFFICIENT_ESCAPE);
        codes.run_state = 31;
        codes.pump = BitPump::plain(&[0b1011_1111, 0xFF, 0xFF]);
        assert!(codes.run(100).is_err());
    }
}
