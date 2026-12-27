//! Scales quantised coefficients back.

use rawshift_image_core::RawResult;

use super::entropy;
use super::malformed;

/// The step of six quantisers in a row, in 64ths of what it is for the quantisers from 36.
/// It doubles every six, as in HEVC, whose `levelScale` (ITU-T H.265, 8.6.4.2) has the
/// same six values.
const STEPS: [u32; 6] = [40, 45, 51, 57, 64, 72];

/// The highest quantiser: a byte holds none above it.
const MAX_QUANTISER: i32 = 255;

/// What a coefficient of version 2 is multiplied with, at most.
const MAX_SCALE: u32 = 0x16_8000;

/// Added to the quantisers of a map.
const MAP_OFFSET: i32 = 4;

/// A step from [`STEPS`], 1 for the quantiser 4, and at least 0.
pub(super) fn step(quantiser: i32) -> RawResult<u32> {
    let quantiser = quantiser.max(0);
    if quantiser > MAX_QUANTISER {
        return Err(malformed("Invalid quantiser in the sensor data"));
    }
    let step = u64::from(STEPS[quantiser as usize % 6]) << (quantiser / 6) >> 6;
    // The highest quantisers have no use: their steps leave no room for a sample.
    Ok(u32::try_from(step).unwrap_or(u32::MAX))
}

/// The scale of a coefficient where the map has `step`.
pub(super) fn map_scale(base: u32, factor: u16, step: u32) -> i32 {
    let scale = u64::from(step) * u64::from(factor) / 8 + u64::from(base);
    scale.clamp(1, MAX_SCALE.into()) as i32
}

/// The steps for one level of the wavelet transform.
pub(super) struct StepTable {
    width: usize,
    steps: Vec<u32>,
    /// How many columns of a subband share a step, as a power of 2.
    shift: u32,
}

impl StepTable {
    /// The steps of row `y` of a subband.
    pub fn row(&self, y: usize) -> &[u32] {
        let start = y * self.width;
        &self.steps[start..start + self.width]
    }

    pub fn shift(&self) -> u32 {
        self.shift
    }
}

/// The map of a tile of version 2: a quantiser for every 8 columns and 2 rows of a plane.
/// A coarser level of the transform takes the mean over the rows that one of its
/// coefficients covers.
pub(super) struct StepTables {
    /// From the coarsest level.
    levels: [StepTable; 3],
}

impl StepTables {
    /// Reads the map of a tile of `width` x `height` samples in a plane.
    pub fn read(data: &[u8], width: usize, height: usize) -> RawResult<Self> {
        let width = width.div_ceil(8);
        let height = height.div_ceil(2);
        let quantisers = entropy::read_quantisers(data, width, height)?;
        let table = |rows: usize, shift: u32| -> RawResult<StepTable> {
            let mut steps = Vec::with_capacity(width * height.div_ceil(rows));
            for y in (0..height).step_by(rows) {
                for x in 0..width {
                    let sum: i64 = (y..y + rows)
                        .map(|y| i64::from(quantisers[y.min(height - 1) * width + x]))
                        .map(|quantiser| quantiser + i64::from(MAP_OFFSET))
                        .sum();
                    let mean = sum / rows as i64;
                    let mean = i32::try_from(mean)
                        .map_err(|_| malformed("Invalid quantiser in the sensor data"))?;
                    steps.push(step(mean)?);
                }
            }
            Ok(StepTable {
                width,
                steps,
                shift,
            })
        };
        Ok(Self {
            levels: [table(4, 0)?, table(2, 1)?, table(1, 2)?],
        })
    }

    /// The bytes that the tables of a tile of `width` x `height` hold.
    pub fn memory(width: usize, height: usize) -> u64 {
        let height = height.div_ceil(2);
        let rows: usize = [4, 2, 1].map(|rows| height.div_ceil(rows)).iter().sum();
        width.div_ceil(8) as u64 * rows as u64 * size_of::<u32>() as u64
    }

    /// The steps for `level`, counted from the coarsest.
    pub fn level(&self, level: usize) -> &StepTable {
        &self.levels[level]
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_encoder;
    use super::*;

    #[test]
    fn steps_double_every_six_quantisers() {
        let steps = |range: std::ops::Range<i32>| -> Vec<_> {
            range.map(|quantiser| step(quantiser).unwrap()).collect()
        };
        assert_eq!(steps(36..42), STEPS);
        assert_eq!(steps(42..48), STEPS.map(|step| step * 2));
        // The quantisers of C-RAW files.
        assert_eq!(
            [4, 16, 22, 26, 32].map(|q| step(q).unwrap()),
            [1, 4, 8, 12, 25]
        );
        assert_eq!([-9, -1, 0, 3].map(|q| step(q).unwrap()), [0; 4]);
        assert_eq!(step(255).unwrap(), u32::MAX);
        assert!(step(256).is_err());
    }

    #[test]
    fn map_scales_stay_in_range() {
        assert_eq!(map_scale(0, 8, 25), 25);
        assert_eq!(map_scale(1, 4, 25), 13);
        assert_eq!(map_scale(0, 0, 25), 1);
        assert_eq!(map_scale(u32::MAX, u16::MAX, u32::MAX), MAX_SCALE as i32);
    }

    /// A map of 2 columns and 5 rows, for a plane of 9 to 16 columns and 9 or 10 rows.
    #[test]
    fn coarser_levels_take_the_mean_of_rows() {
        let map = [[32, 38], [32, 40], [32, 38], [38, 38], [44, 32]].map(Vec::from);
        let data = test_encoder::predicted(&map, false);
        let tables = StepTables::read(&data, 9, 9).unwrap();
        let rows = |level: usize| -> Vec<_> {
            let table = tables.level(level);
            (0..table.steps.len() / 2)
                .map(|y| table.row(y).to_vec())
                .collect()
        };
        // The offset of 4 is added first. The last row stands in for the missing ones.
        assert_eq!(
            rows(2),
            [[40, 80], [40, 102], [40, 80], [80, 80], [160, 40]]
        );
        assert_eq!(rows(1), [[40, 90], [57, 80], [160, 40]]);
        assert_eq!(rows(0), [[45, 80], [160, 40]]);
        assert_eq!(
            [0, 1, 2].map(|level| tables.level(level).shift()),
            [0, 1, 2]
        );
    }
}
