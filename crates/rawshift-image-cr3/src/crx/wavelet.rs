//! Joins the subbands of a plane.
//!
//! The transform is the reversible 5/3 filter of JPEG 2000 (ITU-T T.800, F.3): the even
//! samples follow from the low frequencies and the high ones on both sides, and then the
//! odd samples from the high frequencies and the even samples on both sides. At a border
//! of the image, the neighbour that is missing is the one on the other side.
//!
//! Each level asks the coarser one for a row when it needs it, so a plane takes the memory
//! of a few rows.

use rawshift_image_core::RawResult;

use super::entropy::Subband;
use super::layout::{self, Level, Scale, Tile};
use super::malformed;
use super::quant::{self, StepTable, StepTables};

/// The even sample between two high coefficients.
#[inline]
fn even(low: i32, before: i32, after: i32) -> i32 {
    low.wrapping_sub(before.wrapping_add(after).wrapping_add(2) >> 2)
}

/// The odd sample between two even ones.
#[inline]
fn odd(high: i32, before: i32, after: i32) -> i32 {
    high.wrapping_add(before.wrapping_add(after) >> 1)
}

/// The rows of a subband, scaled back.
pub(super) struct Coefficients<'a> {
    subband: Subband<'a>,
    scale: RowScale<'a>,
    y: usize,
}

enum RowScale<'a> {
    Fixed(i32),
    Map {
        base: u32,
        factor: u16,
        table: &'a StepTable,
    },
}

impl<'a> Coefficients<'a> {
    fn new(
        subband: &layout::Subband<'a>,
        width: usize,
        predicted: bool,
        table: Option<&'a StepTable>,
    ) -> RawResult<Self> {
        let scale = match (subband.scale, table) {
            (Scale::Quantiser(quantiser), _) => {
                let step = quant::step(quantiser.into())?.max(1);
                RowScale::Fixed(i32::try_from(step).unwrap_or(i32::MAX))
            }
            (Scale::Map { base, factor }, Some(table)) => RowScale::Map {
                base,
                factor,
                table,
            },
            (Scale::Map { .. }, None) => {
                return Err(malformed("The sensor data has no map of quantisers"));
            }
        };
        Ok(Self {
            subband: Subband::new(subband.data, width, predicted),
            scale,
            y: 0,
        })
    }

    fn next(&mut self, output: &mut [i32]) -> RawResult<()> {
        output.copy_from_slice(self.subband.next()?);
        match self.scale {
            RowScale::Fixed(1) => {}
            RowScale::Fixed(scale) => {
                for value in output {
                    *value = value.wrapping_mul(scale);
                }
            }
            RowScale::Map {
                base,
                factor,
                table,
            } => {
                let shared = 1 << table.shift();
                for (values, step) in output.chunks_mut(shared).zip(table.row(self.y)) {
                    let scale = quant::map_scale(base, factor, *step);
                    for value in values {
                        *value = value.wrapping_mul(scale);
                    }
                }
            }
        }
        self.y += 1;
        Ok(())
    }
}

/// The rows of one plane of a tile.
pub(super) enum PlaneRows<'a> {
    /// Samples, or the lowest subband.
    Subband(Coefficients<'a>),
    Joined(Box<Join<'a>>),
}

impl<'a> PlaneRows<'a> {
    pub fn new(tile: &Tile<'a>, plane: usize, steps: Option<&'a StepTables>) -> RawResult<Self> {
        let subbands = &tile.planes[plane];
        let table = |level| steps.map(|steps| steps.level(level));
        let width = tile.levels.first().map_or(tile.width, |l| l.low_width);
        let lowest = Coefficients::new(&subbands[0], width, true, table(0))?;
        let mut rows = Self::Subband(lowest);
        for (index, (level, subbands)) in tile
            .levels
            .iter()
            .zip(subbands[1..].as_chunks::<3>().0)
            .enumerate()
        {
            let high = |subband, width| Coefficients::new(subband, width, false, table(index));
            let (width, height) = match tile.levels.get(index + 1) {
                Some(finer) => (finer.low_width, finer.low_height),
                None => (tile.width, tile.height),
            };
            rows = Self::Joined(Box::new(Join {
                low_low: rows,
                high_low: high(&subbands[0], level.high_width)?,
                low_high: high(&subbands[1], level.low_width)?,
                high_high: high(&subbands[2], level.high_width)?,
                level: *level,
                height,
                y: 0,
                low: vec![0; level.low_width],
                high: vec![0; level.high_width],
                joined: vec![0; width],
                above: vec![0; width],
                below: vec![0; width],
                difference: vec![0; width],
            }));
        }
        Ok(rows)
    }

    /// The bytes that [`new`](Self::new) allocates for a tile of `width` with `levels`.
    pub fn memory(width: usize, levels: &[Level]) -> u64 {
        let lowest = levels.first().map_or(width, |level| level.low_width);
        let mut bytes = Subband::memory(lowest, true);
        for (index, level) in levels.iter().enumerate() {
            let width = levels.get(index + 1).map_or(width, |finer| finer.low_width);
            let values = level.low_width as u64 + level.high_width as u64 + 4 * width as u64;
            bytes += size_of::<Join<'_>>() as u64
                + 2 * Subband::memory(level.high_width, false)
                + Subband::memory(level.low_width, false)
                + values * size_of::<i32>() as u64;
        }
        bytes
    }

    /// Decodes the next row into `output`, which is as wide as it.
    pub fn next(&mut self, output: &mut [i32]) -> RawResult<()> {
        match self {
            Self::Subband(coefficients) => coefficients.next(output),
            Self::Joined(join) => join.next(output),
        }
    }
}

/// The inverse of one level of the transform.
pub(super) struct Join<'a> {
    /// The subbands, named by their horizontal and then their vertical frequencies.
    low_low: PlaneRows<'a>,
    high_low: Coefficients<'a>,
    low_high: Coefficients<'a>,
    high_high: Coefficients<'a>,
    level: Level,
    /// The rows that this level has.
    height: usize,
    /// The next one of them.
    y: usize,
    /// Rows of coefficients, from which one row is joined.
    low: Vec<i32>,
    high: Vec<i32>,
    joined: Vec<i32>,
    /// The even rows above and below the next odd one, and the high frequencies of it.
    above: Vec<i32>,
    below: Vec<i32>,
    difference: Vec<i32>,
}

impl Join<'_> {
    fn next(&mut self, output: &mut [i32]) -> RawResult<()> {
        let y = self.y;
        self.y += 1;
        if y == 0 {
            // `below` is the even row that comes next.
            self.even_row(0)?;
        }
        if y.is_multiple_of(2) {
            output.copy_from_slice(&self.below);
            return Ok(());
        }
        std::mem::swap(&mut self.above, &mut self.below);
        // `even_row` replaces the high frequencies, so the odd row takes them first.
        output.copy_from_slice(&self.difference);
        if y + 1 < self.height {
            self.even_row(y / 2 + 1)?;
        } else {
            self.below.copy_from_slice(&self.above);
        }
        for ((value, above), below) in output.iter_mut().zip(&self.above).zip(&self.below) {
            *value = odd(*value, *above, *below);
        }
        Ok(())
    }

    /// Decodes the even row `index` into `below`, and the high frequencies of the odd row
    /// after it.
    fn even_row(&mut self, index: usize) -> RawResult<()> {
        self.low_low.next(&mut self.low)?;
        self.high_low.next(&mut self.high)?;
        join_row(
            &self.low,
            &self.high,
            self.level.starts_early,
            &mut self.below,
        );

        let has_next = index < self.level.high_height;
        if has_next {
            self.low_high.next(&mut self.low)?;
            self.high_high.next(&mut self.high)?;
            join_row(
                &self.low,
                &self.high,
                self.level.starts_early,
                &mut self.joined,
            );
        }
        for ((value, before), next) in self
            .below
            .iter_mut()
            .zip(&self.difference)
            .zip(&self.joined)
        {
            let (before, after) = match (index > 0, has_next) {
                (true, true) => (*before, *next),
                (true, false) => (*before, *before),
                (false, _) => (*next, *next),
            };
            *value = even(*value, before, after);
        }
        if has_next {
            std::mem::swap(&mut self.difference, &mut self.joined);
        }
        Ok(())
    }
}

/// Joins a row of low and one of high coefficients into `output`. With `starts_early`, the
/// first high coefficient belongs to the sample before the row.
fn join_row(low: &[i32], high: &[i32], starts_early: bool, output: &mut [i32]) {
    let (before, high) = match high {
        [first, rest @ ..] if starts_early => (*first, rest),
        _ => (high.first().copied().unwrap_or(0), high),
    };
    let last = high.last().copied().unwrap_or(before);
    let mut before = before;
    let mut left = 0;
    for (x, &low) in low.iter().enumerate() {
        let after = high.get(x).copied().unwrap_or(last);
        let sample = even(low, before, after);
        if x > 0
            && let Some(value) = output.get_mut(2 * x - 1)
        {
            *value = odd(before, left, sample);
        }
        if let Some(value) = output.get_mut(2 * x) {
            *value = sample;
        }
        (before, left) = (after, sample);
    }
    // The last sample of an even row has no neighbour on the right.
    if output.len() == 2 * low.len() {
        output[2 * low.len() - 1] = odd(before, left, left);
    }
}
