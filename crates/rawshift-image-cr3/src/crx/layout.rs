//! The header of the sensor data, and the sizes of the subbands.
//!
//! The header lists the tiles, the planes of each tile, and the subbands of each plane, as
//! records of a marker, a length, and that many bytes. A record states the size of its
//! data, and the data of all subbands follow each other in the same order.

use rawshift_image_core::RawResult;

use super::{Config, PLANES, Version, malformed, unsupported};

/// The subbands of a plane that was transformed `levels` times.
fn subband_count(levels: u8) -> usize {
    3 * usize::from(levels) + 1
}

/// A tile, in samples of a plane.
pub(super) struct Tile<'a> {
    pub width: usize,
    pub height: usize,
    /// The quantisers of a tile of version 2.
    pub quantiser_map: Option<&'a [u8]>,
    /// The subbands of each plane, from the lowest one.
    pub planes: Vec<Vec<Subband<'a>>>,
    pub levels: Vec<Level>,
}

impl Tile<'_> {
    /// The bytes that [`read`] allocates for a tile, with its place in the list of tiles.
    pub fn memory(levels: u8) -> u64 {
        let subbands = PLANES * subband_count(levels) * size_of::<Subband<'_>>();
        let levels = usize::from(levels) * size_of::<Level>();
        let planes = PLANES * size_of::<Vec<Subband<'_>>>();
        (size_of::<Self>() + planes + subbands + levels) as u64
    }
}

/// Where a subband is, and how its coefficients were quantised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Subband<'a> {
    pub data: &'a [u8],
    pub scale: Scale,
}

/// What a coefficient is multiplied with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scale {
    /// The step of one quantiser, for the whole subband.
    Quantiser(u8),
    /// `base` and `factor` eighths of the step that the map of the tile has there.
    Map { base: u32, factor: u16 },
}

/// One level of the wavelet transform. A level joins two halves of its columns, and two of
/// its rows, into the lower half of the next finer level, or into the plane.
///
/// Next to another tile, the subbands go on over the border by as many columns as the
/// filter reaches, so that each tile decodes by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Level {
    /// Columns of the subbands with the low horizontal frequencies.
    pub low_width: usize,
    /// Columns of the ones with the high frequencies, including the one before the border.
    pub high_width: usize,
    /// Whether the high frequencies start one column before the border on the left.
    pub starts_early: bool,
    pub low_height: usize,
    pub high_height: usize,
}

impl Level {
    /// The levels of a plane of `width` x `height` in this tile, from the coarsest.
    pub fn all(width: usize, height: usize, levels: u8, left: bool, right: bool) -> Vec<Self> {
        let (mut width, mut height) = (width, height);
        let mut all: Vec<_> = (0..levels)
            .map(|level| {
                let coarsest = level + 1 == levels;
                let (low_width, high_width) = if right {
                    // The last sample needs the next coefficient of each half. A coarser
                    // level turns `n` of each into 2n - 1 samples, and all are kept.
                    let halves = width / 2 + 1;
                    let low = if coarsest { halves } else { halves / 2 * 2 + 1 };
                    (low, halves)
                } else {
                    (width.div_ceil(2), width / 2)
                };
                let level = Self {
                    low_width,
                    high_width: high_width + usize::from(left),
                    starts_early: left,
                    low_height: height.div_ceil(2),
                    high_height: height / 2,
                };
                (width, height) = (low_width, level.low_height);
                level
            })
            .collect();
        all.reverse();
        all
    }
}

/// The bytes of the header that one tile takes: a record for it, for each plane, and for each
/// subband, with 4 bytes before each body.
fn tile_records(version: Version, levels: u8) -> usize {
    let (tile, plane, subband) = match version {
        Version::V1 => (12, 12, 12),
        Version::V2 => (20, 12, 20),
    };
    tile + PLANES * (plane + subband_count(levels) * subband)
}

/// Reads fields from the header.
struct Records<'a> {
    rest: &'a [u8],
    version: Version,
}

impl<'a> Records<'a> {
    /// The next record, which must be of `kind` (1 for a tile, 2 for a plane, and 3 for a
    /// subband) and hold `N` bytes, the first four of which are the size of its data.
    fn next<const N: usize>(&mut self, kind: u16) -> RawResult<(usize, &'a [u8; N])> {
        let marker = match self.version {
            Version::V1 => 0xFF00,
            Version::V2 => 0xFF10,
        } | kind;
        let error = || malformed(format!("Expected record {marker:#x} in the sensor data"));
        let (&[m0, m1, l0, l1], rest) = self.rest.split_first_chunk().ok_or_else(error)?;
        let (body, rest) = rest.split_first_chunk::<N>().ok_or_else(error)?;
        if u16::from_be_bytes([m0, m1]) != marker || usize::from(u16::from_be_bytes([l0, l1])) != N
        {
            return Err(error());
        }
        self.rest = rest;
        Ok((be_u32(body, 0) as usize, body))
    }
}

fn be_u32(bytes: &[u8], at: usize) -> u32 {
    bytes[at..at + 4]
        .iter()
        .fold(0, |value, byte| value << 8 | u32::from(*byte))
}

fn be_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]])
}

/// Splits `size` bytes off the start of `data`.
fn take<'a>(data: &mut &'a [u8], size: usize) -> RawResult<&'a [u8]> {
    let (taken, rest) = data
        .split_at_checked(size)
        .ok_or_else(|| malformed("The sensor data is shorter than its header states"))?;
    *data = rest;
    Ok(taken)
}

/// Fails if a record of `kind` is not the one that is due. That is damage, while a field
/// with an unknown value may be a variant that no file has shown yet.
fn check_index(kind: &str, stated: u32, due: u32) -> RawResult<()> {
    if stated == due {
        return Ok(());
    }
    Err(malformed(format!(
        "Expected {kind} {due} in the sensor data, and found {stated}"
    )))
}

/// Reads the `header` of an image that is one row of tiles. `data` is what follows it.
pub(super) fn read<'a>(
    config: &Config,
    version: Version,
    header: &'a [u8],
    mut data: &'a [u8],
) -> RawResult<Vec<Tile<'a>>> {
    let (count, last_width) = config.tiles();
    let height = config.height as usize / 2;
    let mut records = Records {
        rest: header,
        version,
    };
    // The number of tiles follows from the image, but each one takes bytes of the header.
    if header.len() / tile_records(version, config.levels) < count as usize {
        return Err(malformed("The sensor data has fewer tiles than the image"));
    }
    let mut tiles = Vec::with_capacity(count as usize);
    for index in 0..count {
        let last = index + 1 == count;
        let width = if last { last_width } else { config.tile_width } as usize / 2;
        let mut quantiser_map = None;
        let mut tile_data = match version {
            Version::V1 => {
                let (size, body) = records.next::<8>(1)?;
                check_index("tile", be_u16(body, 4).into(), index)?;
                if be_u16(body, 6) != 0 {
                    return Err(unsupported("sensor data with an unknown kind of tile"));
                }
                take(&mut data, size)?
            }
            Version::V2 => {
                let (size, body) = records.next::<16>(1)?;
                check_index("tile", be_u16(body, 4).into(), index)?;
                if be_u16(body, 6) != 0x4000 || be_u16(body, 14) != 0 {
                    return Err(unsupported("sensor data with an unknown kind of tile"));
                }
                let mut tile_data = take(&mut data, size)?;
                quantiser_map = Some(take(&mut tile_data, be_u32(body, 8) as usize)?);
                // Padding.
                take(&mut tile_data, be_u16(body, 12).into())?;
                tile_data
            }
        };
        // `Tile::memory` counts on the exact capacities, which `collect` does not give for
        // results.
        let mut planes = Vec::with_capacity(PLANES);
        for plane in 0..PLANES {
            let (size, body) = records.next::<8>(2)?;
            let mut plane_data = take(&mut tile_data, size)?;
            let fields = be_u32(body, 4);
            check_index("plane", fields >> 28, plane as u32)?;
            // Bit 27 tells that the lowest subband is predicted from the row above. The two
            // below it would drop bits of the samples.
            if fields & 0xFFF_FFFF != 1 << 27 {
                return Err(unsupported("sensor data with an unknown kind of plane"));
            }
            let count = subband_count(config.levels);
            let mut subbands = Vec::with_capacity(count);
            for index in 0..count {
                subbands.push(read_subband(&mut records, index, &mut plane_data)?);
            }
            planes.push(subbands);
        }
        tiles.push(Tile {
            width,
            height,
            quantiser_map,
            planes,
            levels: Level::all(width, height, config.levels, index > 0, !last),
        });
    }
    Ok(tiles)
}

fn read_subband<'a>(
    records: &mut Records<'_>,
    index: usize,
    plane_data: &mut &'a [u8],
) -> RawResult<Subband<'a>> {
    let unknown = || unsupported("sensor data with an unknown kind of subband");
    let (size, unused, scale) = match records.version {
        Version::V1 => {
            let (size, body) = records.next::<8>(3)?;
            let fields = be_u32(body, 4);
            check_index("subband", fields >> 28, index as u32)?;
            // Bit 27 would tell that the quantiser changes with each row.
            if fields & 1 << 27 != 0 {
                return Err(unknown());
            }
            let quantiser = (fields >> 19) as u8;
            (size, fields & 0x7_FFFF, Scale::Quantiser(quantiser))
        }
        Version::V2 => {
            let (size, body) = records.next::<16>(3)?;
            let fields = be_u16(body, 4);
            check_index("subband", u32::from(fields >> 12), index as u32)?;
            if fields & 0xFFF != 0 || be_u16(body, 14) != 0 {
                return Err(unknown());
            }
            let scale = Scale::Map {
                base: be_u32(body, 8),
                factor: be_u16(body, 6),
            };
            (size, be_u16(body, 12).into(), scale)
        }
    };
    let data = take(plane_data, size)?;
    let used = size
        .checked_sub(unused as usize)
        .ok_or_else(|| malformed("A subband has fewer bytes than it leaves unused"))?;
    Ok(Subband {
        data: &data[..used],
        scale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Between two tiles, a level needs enough coefficients to give the coarser half of the
    /// next one, and all of them.
    #[test]
    fn subbands_reach_over_the_border() {
        let columns = |width, right| {
            Level::all(width, 64, 3, false, right)
                .iter()
                .rev()
                .flat_map(|level| [level.low_width, level.high_width])
                .collect::<Vec<_>>()
        };
        assert_eq!(columns(1572, false), [786, 786, 393, 393, 197, 196]);
        assert_eq!(columns(1572, true), [787, 787, 395, 394, 198, 198]);
        assert_eq!(columns(80, true), [41, 41, 21, 21, 11, 11]);
        assert_eq!(columns(82, true), [43, 42, 23, 22, 12, 12]);
        assert_eq!(columns(85, true), [43, 43, 23, 22, 12, 12]);

        let level = Level::all(1572, 2028, 1, true, false)[0];
        assert_eq!((level.low_width, level.high_width), (786, 787));
        assert_eq!((level.low_height, level.high_height), (1014, 1014));
    }
}
