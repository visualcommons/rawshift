//! What the MakerNote of a Canon file says about the sensor data, for the CR2 and CR3
//! decoders, and the part of it that CRW files share.
//!
//! See `references/canon-cr2/README.md` and `references/canon-cr3/README.md` for the
//! sources.

use gamut_ifd::{IfdReader, Value};

use rawshift_image_core::image::{CfaPattern, Rect, white_level_from_bit_depth};

/// MakerNote tags.
pub mod note_tags {
    /// The sensor size and the borders of the picture on it.
    pub const SENSOR_INFO: u16 = 0x00E0;
    /// Levels and white balance, in a layout that depends on the body.
    pub const COLOR_DATA: u16 = 0x4001;
}

/// The bit depth that most levels in the MakerNote are stated at, whatever the samples
/// have.
const MAKER_NOTE_DEPTH: u8 = 14;

/// Where a version of ColorData keeps the levels, as indices of 16-bit values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LevelLayout {
    /// The first of four black levels.
    black: usize,
    /// Whether black is on the scale of the samples, and not of [`MAKER_NOTE_DEPTH`].
    black_at_sample_depth: bool,
    /// The highest level at which the sensor is linear. ExifTool calls it
    /// `SpecularWhiteLevel`. Early versions do not state it.
    white: Option<usize>,
}

impl LevelLayout {
    /// Finds the layout by the number of 16-bit values and the version, which is the first value
    /// except in the two oldest layouts. `None` if it is unknown.
    ///
    /// See `references/canon-cr2/README.md` and `references/canon-cr3/README.md` for the
    /// sources.
    fn find(count: usize, version: i16) -> Option<Self> {
        let at_sample_depth = |black, white| Self {
            black,
            black_at_sample_depth: true,
            white,
        };
        let at_14_bits = |black, white| Self {
            black,
            black_at_sample_depth: false,
            white,
        };
        Some(match (count, version) {
            (582, _) => at_sample_depth(0xA6, None),
            (653, _) => at_sample_depth(0x11E, None),
            (_, 1) => at_sample_depth(0xC4, None),
            (_, 2 | 3) => at_14_bits(0xE7, None),
            (_, 4 | 5) => at_14_bits(0x2B4, Some(0x2B9)),
            (_, 6 | 7) => at_14_bits(0x2CB, Some(0x2D0)),
            (_, 9) => at_14_bits(0x2CF, Some(0x2D4)),
            (_, -3) => at_sample_depth(0x108, Some(0x296)),
            (_, -4) => at_14_bits(0x14D, Some(0x56A)),
            (1273 | 1275, 10) => at_14_bits(0x1DF, Some(0x1E4)),
            (_, 10) => at_14_bits(0x1F8, Some(0x1FD)),
            (_, 11) => at_14_bits(0x2D8, Some(0x2DD)),
            (_, 12 | 13 | 15) => at_14_bits(0x30A, Some(0x30F)),
            (_, 14) => at_14_bits(0x22C, Some(0x231)),
            // From here on in CR3.
            (_, 16..=19) => at_14_bits(0x149, Some(0x31D)),
            (_, 32 | 33) => at_14_bits(0x157, Some(0x32B)),
            (_, 34 | 48) => at_14_bits(0x16B, Some(0x281)),
            (_, 64..=67) => at_14_bits(0x17F, Some(0x295)),
            _ => return None,
        })
    }
}

/// What the MakerNote says about the sensor data.
#[derive(Debug, Default)]
pub struct MakerNote {
    /// The part of the sensor that is the picture, without the masked borders.
    pub image_area: Option<Rect>,
    /// The values of ColorData, whose first one is mostly its version.
    pub color_data: Vec<u32>,
}

impl MakerNote {
    /// Reads the MakerNote directory at `offset` of `reader`, which counts the offsets of
    /// its values from the start of the same stream. One that is missing or malformed
    /// states nothing.
    pub fn read(reader: &mut IfdReader<&[u8]>, offset: u64) -> Self {
        let Ok(note) = reader.read_ifd(offset) else {
            return Self::default();
        };
        let order = reader.order();
        let mut values = |tag| match reader.value(note.entry(tag)?).ok()? {
            // PowerShot and EOS M bodies store ColorData as bytes.
            Value::Undefined(bytes) => {
                let values = bytes.as_chunks().0.iter();
                Some(values.map(|&value| order.u16(value).into()).collect())
            }
            value => value.as_u32_vec(),
        };
        Self {
            image_area: values(note_tags::SENSOR_INFO).and_then(|info| image_area(&info)),
            color_data: values(note_tags::COLOR_DATA).unwrap_or_default(),
        }
    }

    /// The black level for each position of a 2x2 block of `pattern`, and the white level,
    /// for samples of `bit_depth`. What the note does not state, or states out of range,
    /// is 0 or the highest value.
    pub fn levels(&self, bit_depth: u8, pattern: CfaPattern) -> ([u16; 4], u16) {
        let highest = white_level_from_bit_depth(bit_depth);
        let data = &self.color_data;
        let Some(layout) = data
            .first()
            .and_then(|&version| LevelLayout::find(data.len(), version as i16))
        else {
            return ([0; 4], highest);
        };
        let shift = MAKER_NOTE_DEPTH.saturating_sub(bit_depth);
        let level = |index: usize, shift: u8| {
            let level = u16::try_from(*data.get(index)? >> shift).ok()?;
            (level <= highest).then_some(level)
        };
        let black_shift = if layout.black_at_sample_depth {
            0
        } else {
            shift
        };
        let black = |color| level(layout.black + color, black_shift);
        let black = [black(0), black(1), black(2), black(3)];
        let black = match black {
            [Some(red), Some(green_r), Some(green_b), Some(blue)] => match pattern {
                CfaPattern::Rggb => [red, green_r, green_b, blue],
                CfaPattern::Bggr => [blue, green_b, green_r, red],
                CfaPattern::Grbg => [green_r, red, blue, green_b],
                CfaPattern::Gbrg => [green_b, blue, red, green_r],
            },
            _ => [0; 4],
        };
        let white = layout
            .white
            .and_then(|index| level(index, shift))
            .filter(|white| black.iter().all(|black| black < white));
        (black, white.unwrap_or(highest))
    }
}

/// The image area in the values of SensorInfo, whose borders belong to the picture. A CRW
/// file has the same values outside of a MakerNote.
pub fn image_area(info: &[u32]) -> Option<Rect> {
    let &[left, top, right, bottom] = info.get(5..9)? else {
        return None;
    };
    let width = right.checked_sub(left)?.checked_add(1)?;
    let height = bottom.checked_sub(top)?.checked_add(1)?;
    Rect::from_coords(left, top, width, height)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The layouts of CR3 files, with the indices that ExifTool reads. The tests of the CR2
    /// decoder cover the others.
    #[test]
    fn cr3_level_layouts() {
        for (count, versions, black, white) in [
            (1816, 16..=19, 0x149, 0x31D),
            (3656, 32..=33, 0x157, 0x32B),
            (3973, 34..=34, 0x16B, 0x281),
            (3778, 48..=48, 0x16B, 0x281),
            (4528, 64..=67, 0x17F, 0x295),
        ] {
            for version in versions {
                let mut color_data = vec![0; count];
                color_data[0] = version;
                color_data[black..black + 4].copy_from_slice(&[2048, 2052, 2056, 2060]);
                color_data[white] = 14008;
                let note = MakerNote {
                    image_area: None,
                    color_data,
                };
                assert_eq!(
                    note.levels(14, CfaPattern::Rggb),
                    ([2048, 2052, 2056, 2060], 14008),
                    "version {version}"
                );
                assert_eq!(
                    note.levels(12, CfaPattern::Rggb),
                    ([512, 513, 514, 515], 3502),
                    "version {version}"
                );
            }
        }
        for version in [20, 31, 35, 47, 49, 63, 68] {
            assert!(LevelLayout::find(3778, version).is_none(), "{version}");
        }
    }
}
