//! Canon's CRX codec, which holds the sensor data of a CR3.
//!
//! The four colours of the CFA are coded apart, as planes of half the width and height.
//! Lossless data codes the samples of a plane. Lossy data (C-RAW) codes the quantised
//! coefficients of a wavelet transform of it, one subband after another:
//!
//! - [`layout`] reads the header that lists tiles, planes, and subbands, and derives the
//!   size of each subband.
//! - [`entropy`] decodes the rows of a subband.
//! - [`quant`] scales the coefficients back.
//! - [`wavelet`] joins the subbands of a plane, row by row.
//!
//! The format is described, with its sources, in `references/canon-cr3/README.md`.

mod entropy;
mod layout;
mod quant;
#[cfg(test)]
pub(crate) mod test_encoder;
mod wavelet;

use gamut_core::DecodeLimits;
use rayon::prelude::*;

use rawshift_image_core::image::{CfaPattern, Dimensions};
use rawshift_image_core::{FormatError, RawError, RawResult};
use rawshift_image_ifd as ifd;

use quant::StepTables;
use wavelet::PlaneRows;

fn malformed(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Cr3(message.into()))
}

fn unsupported(message: impl std::fmt::Display) -> RawError {
    RawError::Unsupported(format!("CR3 {message}"))
}

/// The planes of an image: one for each position of the CFA.
const PLANES: usize = 4;

/// Rows of a plane that are decoded before they are written to the image.
const BATCH_ROWS: usize = 32;

/// Rows of coefficients that the decoder of a lossy plane keeps, at most, counted in rows
/// of the plane.
const WAVELET_ROWS: usize = 24;

/// The smallest side of a tile. Other decoders refuse smaller ones too.
const MIN_TILE: u32 = 44;

/// The two versions of the header at the start of the sensor data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Version {
    /// `0x100`: one quantiser for each subband.
    V1,
    /// `0x200`: a quantiser that varies over the image.
    V2,
}

/// The codec configuration, in the `CMP1` box of a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Config {
    version: u16,
    width: u32,
    height: u32,
    tile_width: u32,
    tile_height: u32,
    bit_depth: u8,
    planes: u8,
    cfa: u8,
    encoding: u8,
    levels: u8,
    header_size: u32,
}

impl Config {
    /// Reads the body of a `CMP1` box, or `None` if it is cut short.
    pub fn read(cmp1: &[u8]) -> Option<Self> {
        let cmp1: &[u8; 32] = cmp1.first_chunk()?;
        let u32_at =
            |at: usize| u32::from_be_bytes([cmp1[at], cmp1[at + 1], cmp1[at + 2], cmp1[at + 3]]);
        Some(Self {
            version: u16::from_be_bytes([cmp1[4], cmp1[5]]),
            width: u32_at(8),
            height: u32_at(12),
            tile_width: u32_at(16),
            tile_height: u32_at(20),
            bit_depth: cmp1[24],
            planes: cmp1[25] >> 4,
            cfa: cmp1[25] & 15,
            encoding: cmp1[26] >> 4,
            levels: cmp1[26] & 15,
            header_size: u32_at(28),
        })
    }

    /// The size of the sensor, or `None` if a side is 0.
    pub fn size(&self) -> Option<Dimensions> {
        Dimensions::new(self.width, self.height).ok()
    }

    pub fn pixels(&self) -> u64 {
        u64::from(self.width) * u64::from(self.height)
    }

    pub fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    /// The colours of the first 2x2 block of the sensor.
    pub fn cfa_pattern(&self) -> Option<CfaPattern> {
        [
            CfaPattern::Rggb,
            CfaPattern::Grbg,
            CfaPattern::Gbrg,
            CfaPattern::Bggr,
        ]
        .get(usize::from(self.cfa))
        .copied()
    }

    /// Refuses what no camera file has confirmed yet, and what contradicts itself.
    fn check(&self) -> RawResult<Version> {
        let version = match self.version {
            0x100 => Version::V1,
            0x200 => Version::V2,
            other => return Err(unsupported(format!("codec version {other:#x}"))),
        };
        if self.encoding == 3 {
            return Err(unsupported("RAW burst (encoding type 3)"));
        }
        if self.encoding != 0 {
            return Err(unsupported(format!("encoding type {}", self.encoding)));
        }
        if usize::from(self.planes) != PLANES {
            return Err(unsupported(format!("data of {} planes", self.planes)));
        }
        if self.cfa_pattern().is_none() {
            return Err(malformed(format!("Invalid CFA order {}", self.cfa)));
        }
        if !(9..=14).contains(&self.bit_depth) {
            return Err(unsupported(format!("samples of {} bits", self.bit_depth)));
        }
        match (version, self.levels) {
            (_, 3) | (Version::V1, 0) => {}
            (_, levels) => {
                return Err(unsupported(format!(
                    "data of version {:#x} with {levels} wavelet levels",
                    self.version
                )));
            }
        }
        let sides = [self.width, self.height, self.tile_width, self.tile_height];
        if sides
            .iter()
            .any(|side| !side.is_multiple_of(2) || *side < MIN_TILE)
            || self.tile_width > self.width
            || self.tile_height > self.height
        {
            return Err(malformed(format!(
                "Invalid image of {}x{} in tiles of {}x{}",
                self.width, self.height, self.tile_width, self.tile_height
            )));
        }
        if self.tile_height != self.height {
            return Err(unsupported("data with several rows of tiles"));
        }
        if version == Version::V2 && self.tile_width != self.width {
            return Err(unsupported("data of version 0x200 with several tiles"));
        }
        Ok(version)
    }

    /// Where the plane `index` (red, the green of the red rows, the green of the blue rows,
    /// blue) starts in a 2x2 block.
    fn position(&self, index: usize) -> (usize, usize) {
        let first = usize::from(self.cfa);
        let position = index ^ first;
        (position & 1, position >> 1)
    }
}

/// The rows of one plane in one tile, and room for a batch of them.
struct Unit<'a> {
    rows: PlaneRows<'a>,
    width: usize,
    batch: Vec<i32>,
}

/// Decodes the sensor data `data` that `config` describes into rows of samples. The caller
/// holds it to a budget with [`check_budget`].
///
/// # Errors
/// [`RawError::Unsupported`] for data that no file confirms the decoding of, and
/// [`RawError::Format`] for malformed data.
pub(crate) fn decode(config: &Config, data: &[u8]) -> RawResult<Vec<u16>> {
    let version = config.check()?;

    let header_size = config.header_size as usize;
    let (header, data) = data
        .split_at_checked(header_size)
        .ok_or_else(|| malformed("The header of the sensor data is cut short"))?;
    let tiles = layout::read(config, version, header, data)?;
    let steps = tiles
        .iter()
        .map(|tile| match tile.quantiser_map {
            Some(map) => StepTables::read(map, tile.width, tile.height).map(Some),
            None => Ok(None),
        })
        .collect::<RawResult<Vec<_>>>()?;

    let height = tiles[0].height;
    let mut units = Vec::with_capacity(PLANES * tiles.len());
    for plane in 0..PLANES {
        for (tile, steps) in tiles.iter().zip(&steps) {
            units.push(Unit {
                rows: PlaneRows::new(tile, plane, steps.as_ref())?,
                width: tile.width,
                batch: vec![0; tile.width * BATCH_ROWS.min(height)],
            });
        }
    }

    let width = config.width as usize;
    let mut image = Vec::new();
    let middle = 1 << (config.bit_depth - 1);
    let highest = (1 << config.bit_depth) - 1;
    for start in (0..height).step_by(BATCH_ROWS) {
        let rows = BATCH_ROWS.min(height - start);
        units.par_iter_mut().try_for_each(|unit| {
            unit.batch
                .chunks_exact_mut(unit.width)
                .take(rows)
                .try_for_each(|row| unit.rows.next(row))
        })?;
        // Only now, so that data which holds nothing takes no image.
        if image.is_empty() {
            image = vec![0u16; width * config.height as usize];
        }
        image[2 * width * start..][..2 * width * rows]
            .par_chunks_exact_mut(width)
            .enumerate()
            .for_each(|(y, output)| {
                for (plane, units) in units.chunks_exact(tiles.len()).enumerate() {
                    let (x, row) = config.position(plane);
                    if row != y % 2 {
                        continue;
                    }
                    let mut output = output[x..].iter_mut().step_by(2);
                    for unit in units {
                        let from = y / 2 * unit.width;
                        for (value, to) in
                            unit.batch[from..from + unit.width].iter().zip(&mut output)
                        {
                            *to = value.saturating_add(middle).clamp(0, highest) as u16;
                        }
                    }
                }
            });
    }
    Ok(image)
}

/// Holds everything that [`decode`] takes at once to `limits`: the samples, the `data`
/// bytes, and the rows and tables in between. Fails first for what it does not support.
pub(crate) fn check_budget(config: &Config, data: u64, limits: DecodeLimits) -> RawResult<()> {
    config.check()?;
    ifd::check_budget("CR3 decode", config.width, config.height, limits)?;
    let row = u64::from(config.width) * 2;
    let samples = row * u64::from(config.height);
    // Four planes of half the width, in 4 bytes for each value.
    let rows = row * 2 * (BATCH_ROWS + WAVELET_ROWS) as u64;
    // Less than one value of 4 bytes for every 8 of a plane.
    let tables = if config.levels == 0 { 0 } else { samples / 16 };
    let bytes = (samples + rows + tables).saturating_add(data);
    if limits.admits_bytes(bytes) {
        return Ok(());
    }
    Err(RawError::LimitExceeded {
        context: "CR3 decode",
        reason: format!(
            "{}x{} takes {bytes} bytes, past the budget",
            config.width, config.height
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_encoder::{encode, picture};

    fn encoded(mut config: Config) -> (Config, Vec<u16>, Vec<u8>) {
        let samples = picture(config.width as usize, config.height as usize);
        let data = encode(&mut config, &samples);
        (config, samples, data)
    }

    #[test]
    fn images_survive_encoding() {
        // Every width of a tile and height of an image, as a remainder of 8 in a plane.
        for extra in 0..8 {
            let height = 96 + 2 * extra;
            let mut configs = vec![
                Config::test(0x100, 0, 200, height, 200),
                Config::test(0x100, 3, 200 + 2 * extra, height, 200 + 2 * extra),
                Config::test(0x200, 3, 200 + 2 * extra, height, 200 + 2 * extra),
            ];
            for last in 0..8 {
                let tile = 64 + 2 * extra;
                let width = 2 * tile + 48 + 2 * last;
                configs.push(Config::test(0x100, 3, width, height, tile));
                configs.push(Config::test(0x100, 0, width, height, tile));
            }
            for config in configs {
                let (config, samples, data) = encoded(config);
                let decoded = decode(&config, &data);
                assert!(decoded.unwrap() == samples, "{config:?}");
            }
        }
    }

    #[test]
    fn planes_go_to_the_place_of_their_colour() {
        for (cfa, pattern) in [
            (0, CfaPattern::Rggb),
            (1, CfaPattern::Grbg),
            (2, CfaPattern::Gbrg),
            (3, CfaPattern::Bggr),
        ] {
            let mut config = Config::test(0x100, 0, 64, 64, 64);
            config.cfa = cfa;
            assert_eq!(config.cfa_pattern(), Some(pattern));
            let colours = pattern.to_array();
            for (plane, colour) in [0, 1, 1, 2].into_iter().enumerate() {
                let (x, y) = config.position(plane);
                assert_eq!(colours[2 * y + x], colour);
                // The first green is the one next to red.
                let red_row = colours.iter().position(|c| *c == 0).unwrap() / 2;
                assert_eq!(y == red_row, plane < 2);
            }
            let (config, samples, data) = encoded(config);
            assert_eq!(decode(&config, &data).unwrap(), samples);
        }
    }

    #[test]
    fn the_configuration_survives_reading() {
        let mut config = Config::test(0x200, 3, 6000, 4000, 3000);
        config.header_size = 872;
        config.cfa = 2;
        let body = config.cmp1();
        assert_eq!(Config::read(&body), Some(config));
        assert_eq!(Config::read(&body[..31]), None);
    }

    #[test]
    fn data_that_no_file_confirms_is_unsupported() {
        let edits: [fn(&mut Config); 10] = [
            |config| config.encoding = 1,
            |config| config.encoding = 3,
            |config| config.version = 0x300,
            |config| config.planes = 1,
            |config| config.bit_depth = 8,
            |config| config.bit_depth = 15,
            |config| config.levels = 1,
            |config| config.levels = 15,
            |config| (config.version, config.levels) = (0x200, 0),
            |config| config.tile_height = 48,
        ];
        for (index, edit) in edits.into_iter().enumerate() {
            let (mut config, _, data) = encoded(Config::test(0x100, 3, 96, 96, 96));
            edit(&mut config);
            let error = decode(&config, &data).unwrap_err();
            assert!(error.is_unsupported(), "{index}: {error}");
        }
        let (mut config, _, data) = encoded(Config::test(0x200, 3, 96, 96, 96));
        config.tile_width = 48;
        assert!(decode(&config, &data).unwrap_err().is_unsupported());
    }

    #[test]
    fn records_that_no_file_confirms_are_unsupported() {
        // Offsets in the header: a tile takes 12 bytes in version 1, and 20 in version 2.
        for (version, at, bits) in [
            // The bits that a plane drops, and prediction from the row above.
            (0x100, 12 + 8, 0x02),
            (0x100, 12 + 8, 0x08),
            // A quantiser for each row.
            (0x100, 24 + 8, 0x08),
            (0x200, 20 + 8, 0x02),
            (0x200, 32 + 8, 0x08),
        ] {
            let (config, _, mut data) = encoded(Config::test(version, 3, 96, 96, 96));
            data[at] ^= bits;
            let error = decode(&config, &data).unwrap_err();
            assert!(error.is_unsupported(), "{version:#x} {at}: {error}");
        }
    }

    #[test]
    fn contradicting_sizes_are_errors() {
        let edits: [fn(&mut Config); 8] = [
            |config| config.width = 0,
            |config| config.width = 95,
            |config| config.tile_width = 0,
            |config| config.tile_width = 2,
            |config| config.tile_width = 98,
            |config| config.tile_width = 60,
            |config| config.cfa = 4,
            |config| config.header_size = u32::MAX,
        ];
        for (index, edit) in edits.into_iter().enumerate() {
            let (mut config, _, data) = encoded(Config::test(0x100, 3, 96, 96, 96));
            edit(&mut config);
            let error = decode(&config, &data).unwrap_err();
            assert!(!error.is_unsupported(), "{index}: {error}");
        }
    }

    /// Cut anywhere, the data is an error, and changed anywhere, it does not panic.
    #[test]
    fn damaged_data_does_not_panic() {
        for config in [
            Config::test(0x100, 0, 96, 48, 48),
            Config::test(0x100, 3, 96, 48, 48),
            Config::test(0x200, 3, 96, 48, 96),
        ] {
            let (config, _, data) = encoded(config);
            for length in (0..data.len()).step_by(7) {
                assert!(decode(&config, &data[..length]).is_err(), "{length}");
            }
            for at in 0..data.len() {
                // The header matters most.
                if at >= config.header_size as usize && at % 13 != 0 {
                    continue;
                }
                for bits in [0xFF, 0x80, 0x01] {
                    let mut damaged = data.clone();
                    damaged[at] ^= bits;
                    let _ = decode(&config, &damaged);
                }
            }
        }
    }

    #[test]
    fn the_budget_covers_everything() {
        let config = Config::test(0x100, 3, 6000, 4000, 3000);
        let samples = 6000 * 4000 * 2;
        let check = |bytes| {
            let limits = DecodeLimits::new().with_max_image_bytes(bytes);
            check_budget(&config, 1_000_000, limits)
        };
        assert!(check(2 * samples).is_ok());
        for bytes in [0, samples - 1, samples + 1_000_000] {
            assert!(matches!(check(bytes), Err(RawError::LimitExceeded { .. })));
        }
        let limits = DecodeLimits::new().with_max_width(5999);
        assert!(check_budget(&config, 0, limits).is_err());
        assert!(check_budget(&config, u64::MAX, DecodeLimits::new()).is_ok());
    }
}
