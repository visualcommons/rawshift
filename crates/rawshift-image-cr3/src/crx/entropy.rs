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
struct Escape {
    zeros: u32,
    /// The size of the value.
    bits: u32,
}

const COEFFICIENT_ESCAPE: Escape = Escape {
    zeros: 41,
    bits: 21,
};
const QUANTISER_ESCAPE: Escape = Escape { zeros: 23, bits: 8 };

/// The highest Golomb parameter of coefficients, and of quantisers.
const MAX_COEFFICIENT_PARAMETER: u32 = 15;
const MAX_QUANTISER_PARAMETER: u32 = 7;

/// The states of the run mode, whose run length is 2 to the power of [`run_bits`].
const LAST_RUN_STATE: u32 = 31;

/// The exponent of the run length in `state`, which T.87 A.7.1.2 calls J: it grows by one
/// every four states up to 4, then every two up to 8, and then with every state.
fn run_bits(state: u32) -> u32 {
    match state {
        0..16 => state / 4,
        16..24 => state / 2 - 4,
        _ => state - 16,
    }
}

/// Adaptive Golomb-Rice codes.
struct Codes<'a> {
    pump: BitPump<'a>,
    parameter: u32,
    max_parameter: u32,
    escape: Escape,
}

impl<'a> Codes<'a> {
    fn new(data: &'a [u8], max_parameter: u32, escape: Escape) -> Self {
        Self {
            pump: BitPump::plain(data),
            parameter: 0,
            max_parameter,
            escape,
        }
    }

    /// Reads a code.
    #[inline]
    fn next(&mut self) -> RawResult<u32> {
        let mut zeros = self.pump.peek(32).leading_zeros();
        if zeros == 32 {
            self.pump.consume(32);
            let more = self.pump.peek(32).leading_zeros();
            // No code is this long.
            if more == 32 {
                return Err(malformed("Invalid code in the sensor data"));
            }
            self.pump.consume(more + 1);
            zeros += more;
        } else {
            self.pump.consume(zeros + 1);
        }
        Ok(if zeros >= self.escape.zeros {
            self.pump.get_bits(self.escape.bits)
        } else {
            zeros << self.parameter | self.pump.get_bits(self.parameter)
        })
    }

    /// Moves the parameter towards the size of `code`.
    #[inline]
    fn adapt(&mut self, code: u32) {
        let scaled = code >> self.parameter;
        let too_large = code < (1 << self.parameter) >> 1;
        self.parameter =
            (self.parameter - u32::from(too_large) + u32::from(scaled > 2) + u32::from(scaled > 5))
                .min(self.max_parameter);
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
fn predict(left: i32, above: i32, above_left: i32) -> i32 {
    left.wrapping_add(above)
        .wrapping_sub(above_left)
        .clamp(left.min(above), left.max(above))
}

/// What a code tells about the next one, together with the slope of the row above there.
#[inline]
fn blend(code: u32, above: i32, next_above: i32) -> u32 {
    let slope = next_above.wrapping_sub(above).unsigned_abs();
    (code.saturating_add(slope.saturating_mul(2))) >> 1
}

/// The decoder of one subband.
pub(super) struct Subband<'a> {
    codes: Codes<'a>,
    run_state: u32,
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
            run_state: 0,
            above: vec![0; width + 1],
            row: vec![0; width + 1],
            parameters: (!predicted).then(|| vec![0; width]),
            first_row: true,
        }
    }

    /// Decodes the next row.
    pub fn next(&mut self) -> RawResult<&[i32]> {
        if self.parameters.is_some() {
            self.plain_row()?;
        } else {
            self.predicted_row()?;
        }
        self.codes.check()?;
        self.first_row = false;
        std::mem::swap(&mut self.above, &mut self.row);
        Ok(&self.above[1..])
    }

    fn predicted_row(&mut self) -> RawResult<()> {
        let width = self.row.len() - 1;
        self.row[0] = self.above[1];
        let mut x = 0;
        while x < width {
            let left = self.row[x];
            let above = self.above[x + 1];
            let next_above = self.above.get(x + 2).copied();
            let mut prediction = predict(left, above, self.above[x]);
            // A flat neighbourhood starts a run of the value on the left. The value that
            // ends it is predicted from above. The last column never starts one.
            if left == above && next_above == Some(left) {
                let run = self.run(width - x)?;
                self.row[x + 1..=x + run].fill(left);
                x += run;
                if x == width {
                    break;
                }
                prediction = self.above[x + 1];
            }
            let code = self.codes.next()?;
            self.row[x + 1] = prediction.wrapping_add(signed(code));
            self.codes.adapt(match self.above.get(x + 2) {
                Some(&next) if !self.first_row => blend(code, self.above[x + 1], next),
                _ => code,
            });
            x += 1;
        }
        Ok(())
    }

    fn plain_row(&mut self) -> RawResult<()> {
        let width = self.row.len() - 1;
        let mut x = 0;
        while x < width {
            let mut after_run = 0;
            // Zeros around start a run of zeros. The value that ends it is not zero, so its
            // code is one less. The last column never starts a run.
            if x + 1 < width && self.row[x] | self.above[x + 1] | self.above[x + 2] == 0 {
                let run = self.run(width - x)?;
                self.row[x + 1..=x + run].fill(0);
                if let Some(parameters) = &mut self.parameters {
                    parameters[x..x + run].fill(0);
                }
                x += run;
                if x == width {
                    break;
                }
                after_run = 1;
            }
            let code = self.codes.next()?;
            self.row[x + 1] = signed(code + after_run);
            self.codes.adapt(code);
            if let Some(parameters) = &mut self.parameters {
                // Where the row above needed a much larger parameter, come closer to it.
                if let Some(&next) = parameters.get(x + 1)
                    && next > self.codes.parameter + 1
                {
                    self.codes.parameter += 1;
                }
                parameters[x] = self.codes.parameter;
            }
            x += 1;
        }
        Ok(())
    }

    /// Reads the length of a run, which `left` columns have room for.
    fn run(&mut self, left: usize) -> RawResult<usize> {
        let pump = &mut self.codes.pump;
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
