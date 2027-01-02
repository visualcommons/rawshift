//! An estimate of the noise in one picture, without a reference. The method and its limits
//! are in `docs/RAW_COMPRESSION.md`.

/// Samples of one colour along each side of a block.
const BLOCK: usize = 16;

/// Blocks of one colour are sorted by brightness and split into at most this many levels.
const MAX_LEVELS: usize = 32;
/// Fewer levels are used rather than fewer blocks than this in each.
const MIN_BLOCKS_PER_LEVEL: usize = 64;

/// The share of a level's blocks that is taken to be free of detail.
const SMOOTH_SHARE: f64 = 0.1;
/// The normal quantile of [`SMOOTH_SHARE`].
const SMOOTH_Z: f64 = -1.281_551_565_544_6;

/// How the colours repeat across the samples.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mosaic {
    width: usize,
    height: usize,
    /// The colour of each position of the repeating tile, row by row.
    colours: Vec<u8>,
}

impl Mosaic {
    /// A 2x2 colour filter. Its four positions count as four colours, so the two greens may
    /// differ.
    pub fn bayer() -> Self {
        Self {
            width: 2,
            height: 2,
            colours: vec![0, 1, 2, 3],
        }
    }

    /// A 6x6 X-Trans colour filter.
    pub fn xtrans(cells: &[[u8; 6]; 6]) -> Self {
        Self {
            width: 6,
            height: 6,
            colours: cells.concat(),
        }
    }

    /// Three samples per pixel, one of each colour. Widths then count samples, not pixels.
    pub fn rgb() -> Self {
        Self {
            width: 3,
            height: 1,
            colours: vec![0, 1, 2],
        }
    }
}

/// A rectangle of samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}

/// The estimate for one picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Noise {
    /// Standard deviation of the noise, as the median over the blocks.
    pub sigma: f64,
    /// Entropy of the noise, as the mean over the blocks.
    pub bits_per_sample: f64,
    /// The share of blocks that were measured. The others hold a clipped sample.
    pub measured: f64,
}

struct Block {
    mean: f64,
    variance: f64,
}

/// The measured blocks of one colour, and which values their samples use.
struct Colour {
    blocks: Vec<Block>,
    used: Vec<bool>,
}

/// Blocks of one colour and a similar brightness.
struct Level {
    /// Variance of the noise.
    variance: f64,
    entropy: f64,
    blocks: usize,
}

/// Estimates the noise of `samples`, which are rows of `stride`, inside `area`. A sample of
/// `white_level` or more is clipped.
///
/// Returns `None` if no block can be measured, or `area` is not inside the samples.
pub fn estimate(
    samples: &[u16],
    stride: usize,
    area: Area,
    mosaic: &Mosaic,
    white_level: u16,
) -> Option<Noise> {
    let right = area.left.checked_add(area.width)?;
    let bottom = area.top.checked_add(area.height)?;
    if right > stride || bottom.checked_mul(stride)? > samples.len() {
        return None;
    }

    let count = mosaic
        .colours
        .iter()
        .max()
        .map_or(0, |&c| usize::from(c) + 1);
    let mut colours: Vec<Colour> = (0..count)
        .map(|_| Colour {
            blocks: Vec::new(),
            used: vec![false; 1 << 16],
        })
        .collect();
    let mut total = 0usize;
    // Each position of the tile is a picture of one colour, with a sample per tile.
    let (block_width, block_height) = (BLOCK * mosaic.width, BLOCK * mosaic.height);
    for top in (area.top..bottom).step_by(block_height) {
        for left in (area.left..right).step_by(block_width) {
            if left + block_width > right || top + block_height > bottom {
                continue;
            }
            for y in top..top + mosaic.height {
                for x in left..left + mosaic.width {
                    total += 1;
                    let values: [[u16; BLOCK]; BLOCK] = std::array::from_fn(|row| {
                        let start = (y + row * mosaic.height) * stride + x;
                        std::array::from_fn(|column| samples[start + column * mosaic.width])
                    });
                    if values.as_flattened().iter().any(|&v| v >= white_level) {
                        continue;
                    }
                    let tile = (y % mosaic.height) * mosaic.width + x % mosaic.width;
                    let colour = &mut colours[usize::from(mosaic.colours[tile])];
                    colour.blocks.push(measure(&values));
                    for &value in values.as_flattened() {
                        colour.used[usize::from(value)] = true;
                    }
                }
            }
        }
    }

    let mut levels: Vec<Level> = colours.iter_mut().flat_map(split_into_levels).collect();
    levels.sort_by(|a, b| a.variance.total_cmp(&b.variance));
    let measured: usize = levels.iter().map(|level| level.blocks).sum();
    let mut below = 0;
    let median = levels.iter().find(|level| {
        below += level.blocks;
        2 * below >= measured
    })?;
    let bits: f64 = levels
        .iter()
        .map(|level| level.entropy * level.blocks as f64)
        .sum();
    Some(Noise {
        sigma: median.variance.sqrt(),
        bits_per_sample: bits / measured as f64,
        measured: measured as f64 / total as f64,
    })
}

fn split_into_levels(colour: &mut Colour) -> Vec<Level> {
    let blocks = &mut colour.blocks;
    if blocks.is_empty() {
        return Vec::new();
    }
    blocks.sort_by(|a, b| a.mean.total_cmp(&b.mean));
    let count = (blocks.len() / MIN_BLOCKS_PER_LEVEL).clamp(1, MAX_LEVELS);
    let size = blocks.len().div_ceil(count);
    blocks
        .chunks_mut(size)
        .map(|level| {
            let brightness = level[level.len() / 2].mean;
            let rank = ((level.len() - 1) as f64 * SMOOTH_SHARE) as usize;
            level.select_nth_unstable_by(rank, |a, b| a.variance.total_cmp(&b.variance));
            let variance = level[rank].variance / smooth_quantile();
            Level {
                variance,
                entropy: entropy(variance, step(&colour.used, brightness, variance.sqrt())),
                blocks: level.len(),
            }
        })
        .collect()
}

/// The mean distance between the values that samples use, within three standard deviations
/// of `brightness`. It is above 1 where a file stores fewer values than its bit depth has,
/// as a lossy tone curve does.
fn step(used: &[bool], brightness: f64, sigma: f64) -> f64 {
    let first = (brightness - 3.0 * sigma).floor().max(0.0) as usize;
    let last = ((brightness + 3.0 * sigma).ceil() as usize).min(used.len() - 1);
    let window = &used[first..=last];
    window.len() as f64 / window.iter().filter(|&&used| used).count().max(1) as f64
}

/// The mean of a block, and the variance that is left once every pattern of the form
/// `f(x) + g(y)` is removed, such as a gradient or a straight horizontal or vertical edge.
///
/// The filter is the product of two second differences (Immerkaer, "Fast Noise Variance
/// Estimation", 1996). White noise of variance v leaves it with a variance of 36 v.
fn measure(values: &[[u16; BLOCK]; BLOCK]) -> Block {
    let sum: u32 = values.as_flattened().iter().map(|&v| u32::from(v)).sum();
    let mut squares = 0i64;
    for rows in values.windows(3) {
        let across = |row: &[u16; BLOCK], x: usize| {
            i64::from(row[x]) - 2 * i64::from(row[x + 1]) + i64::from(row[x + 2])
        };
        for x in 0..BLOCK - 2 {
            let residual = across(&rows[0], x) - 2 * across(&rows[1], x) + across(&rows[2], x);
            squares += residual * residual;
        }
    }
    Block {
        mean: f64::from(sum) / (BLOCK * BLOCK) as f64,
        variance: squares as f64 / (36 * RESIDUALS) as f64,
    }
}

/// Filter outputs in one block.
const RESIDUALS: usize = (BLOCK - 2) * (BLOCK - 2);

/// Where the [`SMOOTH_SHARE`] quantile of the blocks' variances lies if all of them hold
/// only white noise of variance 1.
///
/// The outputs of the filter overlap, so a block has fewer degrees of freedom than outputs:
/// fewer by the sum of the squared autocorrelation, which is (1 + 2 (4/9 + 1/36))^2. The
/// quantile of the chi-squared distribution is Wilson and Hilferty's approximation.
fn smooth_quantile() -> f64 {
    let overlap = (1.0 + 2.0 * (4.0 / 9.0 + 1.0 / 36.0_f64)).powi(2);
    let spread = 2.0 * overlap / (9.0 * RESIDUALS as f64);
    (1.0 - spread + SMOOTH_Z * spread.sqrt()).powi(3)
}

/// The entropy in bits of normal noise of this variance, in samples `step` apart. The
/// formula is negative for noise far below one step, and the result then 0.
fn entropy(variance: f64, step: f64) -> f64 {
    let steps = variance / (step * step);
    let bits = 0.5 * (2.0 * std::f64::consts::PI * std::f64::consts::E * steps).log2();
    bits.max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = 1024;
    const HEIGHT: usize = 768;
    const ALL: Area = Area {
        left: 0,
        top: 0,
        width: WIDTH,
        height: HEIGHT,
    };
    const WHITE: u16 = 16383;
    const XTRANS: [[u8; 6]; 6] = [
        [1, 1, 0, 1, 1, 2],
        [1, 1, 2, 1, 1, 0],
        [2, 0, 1, 0, 2, 1],
        [1, 1, 2, 1, 1, 0],
        [1, 1, 0, 1, 1, 2],
        [0, 2, 1, 2, 0, 1],
    ];

    /// Normal random numbers, the same ones on every run.
    struct Random(u64);

    impl Random {
        /// SplitMix64, as a number above 0 and at most 1.
        fn uniform(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (((z ^ (z >> 31)) >> 11) + 1) as f64 / (1u64 << 53) as f64
        }

        /// Box-Muller.
        fn normal(&mut self) -> f64 {
            let radius = (-2.0 * self.uniform().ln()).sqrt();
            radius * (std::f64::consts::TAU * self.uniform()).cos()
        }
    }

    /// A picture from a function that gives the signal and the noise's standard deviation.
    fn picture(at: impl Fn(usize, usize) -> (f64, f64)) -> Vec<u16> {
        let mut random = Random(1);
        (0..WIDTH * HEIGHT)
            .map(|i| {
                let (signal, sigma) = at(i % WIDTH, i / WIDTH);
                (signal + sigma * random.normal()).round() as u16
            })
            .collect()
    }

    fn bits(sigma: f64) -> f64 {
        entropy(sigma * sigma, 1.0)
    }

    #[track_caller]
    fn assert_noise(noise: Option<Noise>, sigma: f64, bits: f64) {
        let noise = noise.unwrap();
        assert!((noise.sigma / sigma - 1.0).abs() < 0.03, "{noise:?}");
        assert!((noise.bits_per_sample - bits).abs() < 0.05, "{noise:?}");
    }

    #[test]
    fn entropy_of_normal_noise() {
        // log2(sqrt(2 pi e)).
        assert!((entropy(1.0, 1.0) - 2.047_095_585).abs() < 1e-9);
        // Four times the standard deviation is two bits more, and a step of 2 one bit less.
        assert!((entropy(16.0, 1.0) - 4.047_095_585).abs() < 1e-9);
        assert!((entropy(16.0, 2.0) - 3.047_095_585).abs() < 1e-9);
        assert_eq!(entropy(0.0, 1.0), 0.0);
    }

    /// The distance between the colours is not noise, for any mosaic.
    #[test]
    fn white_noise_over_a_mosaic() {
        for mosaic in [Mosaic::bayer(), Mosaic::rgb(), Mosaic::xtrans(&XTRANS)] {
            let samples = picture(|x, y| {
                let tile = y % mosaic.height * mosaic.width + x % mosaic.width;
                (2000.0 + 1500.0 * f64::from(mosaic.colours[tile]), 10.0)
            });
            let noise = estimate(&samples, WIDTH, ALL, &mosaic, WHITE);
            assert_noise(noise, 10.0, bits(10.0));
            assert_eq!(noise.unwrap().measured, 1.0);
        }
    }

    #[test]
    fn a_picture_without_noise_has_none() {
        let samples = picture(|x, y| ((3 * x + 2 * y) as f64, 0.0));
        let noise = estimate(&samples, WIDTH, ALL, &Mosaic::bayer(), WHITE).unwrap();
        assert_eq!((noise.sigma, noise.bits_per_sample), (0.0, 0.0));
    }

    /// Only every eighth value is used. Rounding to it adds 8^2 / 12 to the variance, and
    /// the eight times coarser step takes three bits away.
    #[test]
    fn values_that_are_not_used_hold_no_noise() {
        let mut samples = picture(|x, _| (3000.0 + x as f64, 10.0));
        for sample in &mut samples {
            *sample = (*sample + 4) / 8 * 8;
        }
        let noise = estimate(&samples, WIDTH, ALL, &Mosaic::bayer(), WHITE);
        let sigma = (100.0 + 64.0 / 12.0_f64).sqrt();
        assert_noise(noise, sigma, bits(sigma) - 3.0);
    }

    /// Three quarters of the picture is fine detail that is far stronger than the noise, at
    /// the same brightness as the rest.
    #[test]
    fn detail_is_not_noise() {
        let samples = picture(|x, y| {
            let detail = if x >= WIDTH * 3 / 4 {
                0.0
            } else if (x / 2 + y / 2) % 2 == 0 {
                300.0
            } else {
                -300.0
            };
            (4000.0 + detail, 8.0)
        });
        let noise = estimate(&samples, WIDTH, ALL, &Mosaic::bayer(), WHITE).unwrap();
        // Above the true value, because a tenth of all blocks is more than a third of the
        // smooth ones.
        assert!((8.0..9.5).contains(&noise.sigma), "{noise:?}");
    }

    /// Shot noise: the variance is proportional to the signal, which differs by 16 times.
    #[test]
    fn noise_that_grows_with_the_signal() {
        let signal = |x: usize| 500.0 * f64::from(1u32 << (4 * x / WIDTH * 4 / 3));
        let samples = picture(|x, _| (signal(x), signal(x).sqrt()));
        let noise = estimate(&samples, WIDTH, ALL, &Mosaic::bayer(), WHITE).unwrap();
        let expected = (0..WIDTH).map(|x| bits(signal(x).sqrt())).sum::<f64>() / WIDTH as f64;
        assert!(
            (noise.bits_per_sample - expected).abs() < 0.05,
            "{noise:?}, expected {expected}"
        );
    }

    #[test]
    fn clipped_blocks_are_left_out() {
        let samples = picture(|x, _| {
            if x < WIDTH / 2 {
                (f64::from(WHITE), 0.0)
            } else {
                (3000.0, 10.0)
            }
        });
        let noise = estimate(&samples, WIDTH, ALL, &Mosaic::bayer(), WHITE);
        assert_noise(noise, 10.0, bits(10.0));
        assert_eq!(noise.unwrap().measured, 0.5);

        let left = Area {
            width: WIDTH / 2,
            ..ALL
        };
        assert_eq!(
            estimate(&samples, WIDTH, left, &Mosaic::bayer(), WHITE),
            None
        );
    }

    /// Masked borders have another noise, and the area may start anywhere in the tile.
    #[test]
    fn only_the_area_is_measured() {
        let samples = picture(|x, y| {
            if x < 301 || y < 101 {
                (500.0, 0.0)
            } else {
                (3000.0 + 1000.0 * (x % 2 + y % 2) as f64, 10.0)
            }
        });
        let area = Area {
            left: 301,
            top: 101,
            width: WIDTH - 301,
            height: HEIGHT - 101,
        };
        let noise = estimate(&samples, WIDTH, area, &Mosaic::bayer(), WHITE);
        assert_noise(noise, 10.0, bits(10.0));
    }

    /// The colours repeat from the first sample, not from the area's corner. They are equally
    /// bright here, so only their noise shows if they are mixed up.
    #[test]
    fn colours_do_not_shift_with_the_area() {
        let sigmas = [5.0, 10.0, 20.0];
        let samples = picture(|x, y| (3000.0, sigmas[usize::from(XTRANS[y % 6][x % 6])]));
        // 8 of the 36 positions are red, 20 green, and 8 blue.
        let expected = (8.0 * bits(5.0) + 20.0 * bits(10.0) + 8.0 * bits(20.0)) / 36.0;
        for (left, top) in [(16, 21), (6, 13), (16, 0)] {
            let area = Area {
                left,
                top,
                width: WIDTH - left,
                height: HEIGHT - top,
            };
            let noise = estimate(&samples, WIDTH, area, &Mosaic::xtrans(&XTRANS), WHITE);
            assert_noise(noise, 10.0, expected);
        }
    }

    #[test]
    fn refuses_an_area_outside_the_samples() {
        let samples = vec![0; WIDTH * HEIGHT];
        for area in [
            Area { left: 1, ..ALL },
            Area { top: 1, ..ALL },
            Area {
                left: usize::MAX,
                ..ALL
            },
        ] {
            let noise = estimate(&samples, WIDTH, area, &Mosaic::bayer(), WHITE);
            assert_eq!(noise, None, "{area:?}");
        }
        let small = Area {
            width: 31,
            height: 31,
            ..ALL
        };
        let noise = estimate(&samples, WIDTH, small, &Mosaic::bayer(), WHITE);
        assert_eq!(noise, None);
    }
}
