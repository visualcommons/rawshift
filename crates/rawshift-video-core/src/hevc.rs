//! HEVC parameter sets and slice headers, as far as they tell where a picture belongs, and
//! what a configuration record states. The section numbers are those of ITU-T H.265.

use std::collections::HashMap;

use crate::bits::Bits;

/// The parameter sets that a stream has stated so far, as far as slice headers need them.
#[derive(Debug, Clone, Default)]
pub struct Headers {
    /// By their numbers, of which there are 16 and 64 (§7.4.3).
    sequences: HashMap<u32, Sequence>,
    pictures: HashMap<u32, Picture>,
}

/// What a sequence parameter set says.
#[derive(Debug, Clone)]
pub struct Sequence {
    pub temporal_layers: u8,
    pub is_temporal_nested: bool,
    /// The profile, tier, and level, in the layout that an `hvcC` record has as well.
    pub profile: [u8; 12],
    pub chroma: u32,
    /// Of luma and chroma.
    pub bit_depths: [u32; 2],
    separate_planes: bool,
    order_bits: u32,
}

/// What a picture parameter set says about slice headers.
#[derive(Debug, Clone)]
struct Picture {
    sequence: u32,
    states_output: bool,
    extra_bits: u32,
}

/// The low bits of the place in the order of display that a slice states, and the number that
/// they start again after.
#[derive(Debug, PartialEq, Eq)]
pub struct Slice {
    pub low: u32,
    pub limit: u32,
}

/// The type of a NAL unit (§7.3.1.2), or `None` for one of another layer than the base one.
pub fn unit_type(unit: &[u8]) -> Option<u8> {
    let &[first, second, ..] = unit else {
        return None;
    };
    (first & 0x81 == 0 && second >> 3 == 0).then_some(first >> 1)
}

impl Headers {
    /// Keeps `unit` if it is a parameter set that can be read. It replaces the one with the
    /// same number.
    pub fn read_parameters(&mut self, unit: &[u8]) {
        match unit_type(unit) {
            Some(33) => {
                if let Some((id, sequence)) = Sequence::read(unit) {
                    self.sequences.insert(id, sequence);
                }
            }
            Some(34) => {
                if let Some((id, picture)) = Picture::read(unit) {
                    self.pictures.insert(id, picture);
                }
            }
            _ => {}
        }
    }

    /// Reads the header of the first slice of a picture (§7.3.6.1) up to its place in the
    /// order of display. `None` where it is cut short or damaged, belongs to a later slice, or
    /// its parameter sets are missing.
    pub fn slice(&self, unit: &[u8]) -> Option<Slice> {
        let kind = unit_type(unit)?;
        let mut bits = Bits::new(&unit[1..]);
        let is_first = bits.flag()?;
        if !is_first {
            return None;
        }
        if matches!(kind, 16..=23) {
            bits.flag()?;
        }
        let picture = self.pictures.get(&bits.unsigned()?)?;
        let sequence = self.sequences.get(&picture.sequence)?;
        bits.take(picture.extra_bits)?;
        bits.unsigned()?;
        if picture.states_output {
            bits.flag()?;
        }
        if sequence.separate_planes {
            bits.take(2)?;
        }
        Some(Slice {
            // An IDR picture is always number 0.
            low: if matches!(kind, 19 | 20) {
                0
            } else {
                bits.take(sequence.order_bits)?
            },
            limit: 1 << sequence.order_bits,
        })
    }
}

/// The number of a picture parameter set.
pub fn picture_number(unit: &[u8]) -> Option<u32> {
    Bits::new(unit.get(1..)?).unsigned().filter(|&id| id < 64)
}

impl Sequence {
    /// Reads a sequence parameter set (§7.3.2.2), and its number.
    pub fn read(unit: &[u8]) -> Option<(u32, Self)> {
        let mut bits = Bits::new(unit.get(1..)?);
        bits.take(4)?;
        let layers = bits.take(3)?;
        let is_temporal_nested = bits.flag()?;
        // `profile_tier_level` (§7.3.3).
        let mut profile = [0; 12];
        for byte in &mut profile {
            *byte = bits.take(8)? as u8;
        }
        if layers > 0 {
            let mut stated = 0;
            for layer in 0..8 {
                let (has_profile, has_level) = (bits.flag()?, bits.flag()?);
                if layer < layers {
                    stated += 88 * u32::from(has_profile) + 8 * u32::from(has_level);
                }
            }
            for _ in 0..stated / 8 {
                bits.take(8)?;
            }
        }
        let id = bits.unsigned().filter(|&id| id < 16)?;
        let chroma = bits.unsigned().filter(|&chroma| chroma <= 3)?;
        let separate_planes = chroma == 3 && bits.flag()?;
        bits.skip(2)?;
        if bits.flag()? {
            bits.skip(4)?;
        }
        let mut depth = || bits.unsigned().filter(|&extra| extra <= 8).map(|e| e + 8);
        let sequence = Self {
            temporal_layers: layers as u8 + 1,
            is_temporal_nested,
            profile,
            chroma,
            bit_depths: [depth()?, depth()?],
            separate_planes,
            order_bits: bits.unsigned().filter(|&extra| extra <= 12)? + 4,
        };
        Some((id, sequence))
    }
}

impl Picture {
    /// Reads a picture parameter set (§7.3.2.3), and its number.
    fn read(unit: &[u8]) -> Option<(u32, Self)> {
        let mut bits = Bits::new(unit.get(1..)?);
        let id = bits.unsigned().filter(|&id| id < 64)?;
        let sequence = bits.unsigned()?;
        bits.flag()?;
        let picture = Self {
            sequence,
            states_output: bits.flag()?,
            extra_bits: bits.take(3)?,
        };
        Some((id, picture))
    }
}
