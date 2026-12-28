//! What a CRW file says about the values of its sensor data: the bit depth, the black
//! levels, and the white balance.
//!
//! See `references/canon-crw/README.md` for the sources.

/// The first word of an encrypted [`Properties::color_info_1`], and the keys that its words
/// are XORed with in turn.
const KEYS: [u16; 2] = [0x0410, 0x45F3];

/// Index in ShotInfo of the white balance setting of the camera.
const SHOT_INFO_WHITE_BALANCE: usize = 7;

/// Index in WhiteSample of the bits that a value has.
const WHITE_SAMPLE_BITS: usize = 5;

/// Index in WhiteSample of the black levels, behind 64 values of 12 bits.
const WHITE_SAMPLE_BLACK: usize = 55;

/// The size of ColorInfo1 in the EOS D30, in 16-bit words.
const D30_WORDS: usize = 384;

/// The first word of ColorInfo2 in the EOS D30, whose content is not known.
const D30_COLOR_INFO_2: u16 = 276;

/// The first word of ColorInfo2 is above this for a sensor with filters in complementary
/// colours: 769 in the PowerShot Pro90 IS, and 1028 in the G1.
const LAST_PRIMARY_COLOR_INFO_2: u16 = 512;

/// An array of 16-bit values, borrowed from the file.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Words<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) little_endian: bool,
}

impl Words<'_> {
    pub(crate) fn len(&self) -> usize {
        self.bytes.len() / 2
    }

    pub(crate) fn get(&self, index: usize) -> Option<u16> {
        let bytes = *self.bytes.get(index * 2..)?.first_chunk()?;
        Some(if self.little_endian {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }

    fn four(&self, start: usize) -> Option<[u16; 4]> {
        let mut values = [0; 4];
        for (at, value) in values.iter_mut().enumerate() {
            *value = self.get(start + at)?;
        }
        Some(values)
    }
}

/// The camera properties that the levels come from. Each body has some of them.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Properties<'a> {
    /// ShotInfo, tag `0x102a`.
    pub(crate) shot_info: Option<Words<'a>>,
    /// Tag `0x0032`: white balance presets of the EOS D30 and most PowerShots.
    pub(crate) color_info_1: Option<Words<'a>>,
    /// Tag `0x102c`: the white balance of the picture on early PowerShots.
    pub(crate) color_info_2: Option<Words<'a>>,
    /// ColorBalance, tag `0x10a9`: white balance presets of the EOS D60, 10D, and 300D.
    pub(crate) color_balance: Option<Words<'a>>,
    /// WhiteSample, tag `0x1030`.
    pub(crate) white_sample: Option<Words<'a>>,
}

impl Properties<'_> {
    /// Bits per sample. The upper ten are in the compressed stream, and a file of 12 bits
    /// also has the lower two. The bodies without a WhiteSample all store 12.
    pub(crate) fn bit_depth(&self) -> u8 {
        match self.white_sample.and_then(|s| s.get(WHITE_SAMPLE_BITS)) {
            Some(10) => 10,
            _ => 12,
        }
    }

    /// Whether the filters of the sensor are cyan, yellow, magenta, and green.
    pub(crate) fn has_complementary_filters(&self) -> bool {
        self.color_info_2
            .and_then(|info| info.get(0))
            .is_some_and(|kind| kind > LAST_PRIMARY_COLOR_INFO_2)
    }

    /// The black levels of red, both greens, and blue. PowerShots write zeros, which state
    /// nothing.
    pub(crate) fn black_levels(&self) -> Option<[u16; 4]> {
        let levels = match self.color_balance {
            Some(table) => table.four(table.len().checked_sub(4)?)?,
            None if self.bit_depth() == 12 => self.white_sample?.four(WHITE_SAMPLE_BLACK)?,
            None => return None,
        };
        let highest = (1 << self.bit_depth()) - 1;
        levels
            .iter()
            .all(|level| (1..highest).contains(level))
            .then_some(levels)
    }

    /// The camera's response to neutral light, with green at 1, in the white balance that
    /// the picture was taken with. `None` if the file does not state it.
    ///
    /// The EOS D30 and the PowerShots from the G3 on do not state what an automatic white
    /// balance came to. For the other settings without a set, see "White balance" in
    /// `references/canon-crw/README.md`.
    pub(crate) fn as_shot_neutral(&self) -> Option<[f64; 3]> {
        if self.has_complementary_filters() {
            return None;
        }
        let setting = self.shot_info?.get(SHOT_INFO_WHITE_BALANCE)?;
        if let Some(table) = self.color_balance {
            // The size of the table, sets of red, two greens, and blue, and the black levels.
            let sets = table.len().checked_sub(5)? / 4;
            let set = match setting {
                // Automatic, and the black and white mode.
                0 | 7 => 0,
                1 => 1,
                2 => 3,
                3 => 4,
                4 => 5,
                5 => 6,
                6 => 7,
                8 => 2,
                9 => 8,
                _ => return None,
            };
            if set >= sets {
                return None;
            }
            let [red, green, green_2, blue] = table.four(1 + 4 * set)?.map(f64::from);
            return neutral(red, (green + green_2) / 2.0, blue);
        }
        // The first word is not a size here.
        if let Some(info) = self.color_info_2
            && info.get(0)? != D30_COLOR_INFO_2
        {
            let [green, red, blue, green_2] = info.four(50)?.map(f64::from);
            return neutral(red, (green + green_2) / 2.0, blue);
        }
        let info = self.color_info_1?;
        if info.len() == D30_WORDS {
            if setting == 0 {
                return None;
            }
            // The levels of neutral light, and not the factors that make up for them.
            let factor = |level| 1.0 / f64::from(level);
            let [red, green, green_2, blue] = info.four(36)?.map(factor);
            return neutral(red, (green + green_2) / 2.0, blue);
        }
        let marker = info.get(0)?;
        let (keys, start) = match (marker, info.len()) {
            (0, 1024) => ([0; 2], 40),
            (0x0410, 1024) => (KEYS, 44),
            (0x0410, 1536) => (KEYS, 48),
            _ => return None,
        };
        let long = info.len() == 1536;
        let set = match setting {
            1 => 2,
            2 => 3,
            3 => 4,
            4 => 5,
            5 if long => 10,
            5 => 7,
            14 if long => 6,
            // Custom 1 and Custom 2.
            15 => 0,
            16 => 1,
            17 if long => 8,
            _ => return None,
        };
        let [green, red, blue, green_2] = info.four(start + 4 * set)?;
        let [green, red] = [green ^ keys[0], red ^ keys[1]].map(f64::from);
        let [blue, green_2] = [blue ^ keys[0], green_2 ^ keys[1]].map(f64::from);
        neutral(red, (green + green_2) / 2.0, blue)
    }
}

/// What neutral light reads as if the factors `red`, `green`, and `blue` balance it.
fn neutral(red: f64, green: f64, blue: f64) -> Option<[f64; 3]> {
    let neutral = [green / red, 1.0, green / blue];
    neutral
        .iter()
        .all(|level| level.is_finite() && *level > 0.0)
        .then_some(neutral)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(values: &[u16]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn words(bytes: &[u8]) -> Option<Words<'_>> {
        Some(Words {
            bytes,
            little_endian: true,
        })
    }

    fn shot_info(setting: u16) -> Vec<u8> {
        bytes(&[66, 0, 0, 0, 0, 0, 0, setting])
    }

    /// Asserts that `properties` state the factors `red` and `blue` over green at the camera
    /// setting, or nothing.
    #[track_caller]
    fn assert_balance(properties: Properties, setting: u16, expected: Option<(f64, f64)>) {
        let shot_info = shot_info(setting);
        let neutral = Properties {
            shot_info: words(&shot_info),
            ..properties
        }
        .as_shot_neutral();
        match (neutral, expected) {
            (None, None) => {}
            (Some([red, 1.0, blue]), Some(factors))
                if (1.0 / red - factors.0).abs() < 1e-9
                    && (1.0 / blue - factors.1).abs() < 1e-9 => {}
            _ => panic!("setting {setting}: {neutral:?} and not {expected:?}"),
        }
    }

    /// The values of `EOS_10D_table2.CRW`.
    #[test]
    fn color_balance_has_a_set_for_each_setting() {
        let mut table = vec![82];
        let sets: [[u16; 4]; 10] = [
            [1512, 832, 831, 1125],
            [1675, 832, 831, 976],
            [1992, 832, 831, 828],
            [1833, 832, 831, 892],
            [1195, 901, 899, 1611],
            [1475, 832, 831, 1342],
            [1862, 832, 831, 892],
            [1059, 945, 944, 1980],
            [1675, 832, 831, 975],
            [125, 124, 125, 124],
        ];
        table.extend(sets.iter().flatten());
        let table = bytes(&table);
        let properties = Properties {
            color_balance: words(&table),
            ..Properties::default()
        };
        assert_eq!(properties.black_levels(), Some([125, 124, 125, 124]));
        assert_eq!(properties.bit_depth(), 12);
        // ExifTool names the sets.
        for (setting, set) in [0, 1, 3, 4, 5, 6, 7, 0, 2, 8].into_iter().enumerate() {
            let [red, green, green_2, blue] = sets[set].map(f64::from);
            let green = (green + green_2) / 2.0;
            let expected = Some((red / green, blue / green));
            assert_balance(properties, setting as u16, expected);
        }
        for setting in 10..=u8::MAX.into() {
            assert_balance(properties, setting, None);
        }
        assert_eq!(properties.as_shot_neutral(), None, "no ShotInfo");
    }

    /// The EOS D60 has no set for a custom white balance, and the black levels come next.
    #[test]
    fn a_short_color_balance_has_no_custom_set() {
        let mut table = vec![66];
        table.extend((0..7).flat_map(|set| [1000 + set, 800, 800, 900]));
        table.extend([126, 127, 126, 126]);
        let table = bytes(&table);
        let properties = Properties {
            color_balance: words(&table),
            ..Properties::default()
        };
        assert_eq!(properties.black_levels(), Some([126, 127, 126, 126]));
        assert_balance(properties, 5, Some((1006.0 / 800.0, 900.0 / 800.0)));
        for setting in [6, 9] {
            assert_balance(properties, setting, None);
        }
        for length in 0..table.len() {
            let properties = Properties {
                color_balance: words(&table[..length]),
                ..Properties::default()
            };
            for setting in 0..10 {
                let shot_info = shot_info(setting);
                let _ = Properties {
                    shot_info: words(&shot_info),
                    ..properties
                }
                .as_shot_neutral();
            }
            let _ = properties.black_levels();
        }
    }

    /// The values of `EOS_D30.CRW`, which is set to an automatic white balance.
    #[test]
    fn the_d30_states_levels_but_not_for_an_automatic_balance() {
        let mut info_1 = vec![0; 384];
        info_1[36..40].copy_from_slice(&[648, 1011, 1036, 885]);
        let info_1 = bytes(&info_1);
        let info_2 = bytes(&[276, 1, 16]);
        let mut sample = vec![118, 8, 8, 0, 0, 12];
        sample.resize(54, 0);
        sample.extend([4, 127, 128, 128, 128]);
        let sample = bytes(&sample);
        let properties = Properties {
            color_info_1: words(&info_1),
            color_info_2: words(&info_2),
            white_sample: words(&sample),
            ..Properties::default()
        };
        assert_eq!(properties.black_levels(), Some([127, 128, 128, 128]));
        assert_eq!(properties.bit_depth(), 12);
        assert_balance(properties, 0, None);
        let green = (1.0 / 1011.0 + 1.0 / 1036.0) / 2.0;
        let expected = (1.0 / 648.0 / green, 1.0 / 885.0 / green);
        assert_balance(properties, 1, Some(expected));
    }

    /// Settings 15 and 16 are the custom white balances. No camera file with one was available.
    #[test]
    fn powershot_sets_are_found_by_setting() {
        let short = [(1, 2), (2, 3), (3, 4), (4, 5), (5, 7), (15, 0), (16, 1)];
        let long = [
            (1, 2),
            (2, 3),
            (3, 4),
            (4, 5),
            (5, 10),
            (14, 6),
            (15, 0),
            (16, 1),
            (17, 8),
        ];
        for (marker, length, start, settings) in [
            (0, 1024, 40, &short[..]),
            (0x0410, 1024, 44, &short),
            (0x0410, 1536, 48, &long),
        ] {
            let mut info = vec![0; length];
            for (set, values) in info[start..start + 44]
                .as_chunks_mut()
                .0
                .iter_mut()
                .enumerate()
            {
                let red = 1000 + set as u16;
                *values = [800, red, 1600, 800];
            }
            if marker != 0 {
                for [even, odd] in info.as_chunks_mut().0 {
                    *even ^= 0x0410;
                    *odd ^= 0x45F3;
                }
            }
            info[0] = marker;
            let info = bytes(&info);
            let properties = Properties {
                color_info_1: words(&info),
                ..Properties::default()
            };
            for setting in 0..=u8::MAX.into() {
                let expected = settings
                    .iter()
                    .find(|(known, _)| *known == setting)
                    .map(|(_, set)| (f64::from(1000 + set) / 800.0, 2.0));
                assert_balance(properties, setting, expected);
            }
        }
    }

    #[test]
    fn early_powershots_state_the_balance_of_the_picture() {
        let mut info_2 = vec![0; 128];
        info_2[0] = 272;
        info_2[50..54].copy_from_slice(&[400, 700, 600, 402]);
        let info_2 = bytes(&info_2);
        let mut sample = vec![102, 8, 8, 0, 0, 10];
        sample.resize(51, 1);
        let sample = bytes(&sample);
        let properties = Properties {
            color_info_2: words(&info_2),
            white_sample: words(&sample),
            ..Properties::default()
        };
        assert_balance(properties, 0, Some((700.0 / 401.0, 600.0 / 401.0)));
        assert_eq!(properties.bit_depth(), 10);
        assert_eq!(properties.black_levels(), None);
        assert!(!properties.has_complementary_filters());

        for kind in [769, 1028] {
            let info_2 = bytes(&[kind, 1, 16]);
            let properties = Properties {
                color_info_2: words(&info_2),
                ..properties
            };
            assert!(properties.has_complementary_filters());
            assert_balance(properties, 0, None);
        }
    }

    /// Zeros are what PowerShots write for the black levels.
    #[test]
    fn values_that_cannot_be_levels_are_not_stated() {
        for level in [0, 4095, u16::MAX] {
            let mut sample = vec![118, 8, 8, 0, 0, 12];
            sample.resize(55, 0);
            sample.extend([128, 128, level, 128]);
            let sample = bytes(&sample);
            let properties = Properties {
                white_sample: words(&sample),
                ..Properties::default()
            };
            assert_eq!(properties.black_levels(), None);
        }
        let table = bytes(&[0; 41]);
        let properties = Properties {
            color_balance: words(&table),
            ..Properties::default()
        };
        assert_balance(properties, 0, None);
    }
}
