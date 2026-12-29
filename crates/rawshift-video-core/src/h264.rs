//! H.264 parameter sets and slice headers, as far as they tell where a picture belongs.
//!
//! This reads what the order of the pictures and the names of earlier ones need, and nothing
//! of the pictures themselves. The section numbers are those of ITU-T H.264.

use std::collections::HashMap;

use crate::bits::Bits;
use crate::id::VideoCodecId;
use crate::nal::configuration_units;

/// The parameter sets that a stream has stated so far, as far as slice headers need them.
#[derive(Debug, Clone, Default)]
pub struct Headers {
    /// By their numbers, of which there are 32 and 256 (§7.4.2).
    sequences: HashMap<u32, Sequence>,
    pictures: HashMap<u32, Picture>,
    /// Whether a sequence parameter set was read, and whether any so far lets pictures be
    /// shown in another order, or could not be read.
    has_sequence: bool,
    may_reorder: bool,
}

/// What a sequence parameter set says about slice headers, and about the samples.
#[derive(Debug, Clone)]
pub(crate) struct Sequence {
    /// `chroma_format_idc`, where the profile is one that states it, and the bit depths of
    /// luma and chroma.
    pub(crate) format: Option<(u32, [u32; 2])>,
    separate_planes: bool,
    has_chroma: bool,
    frame_num_bits: u32,
    /// The type of the picture order count, and how it is coded.
    order_type: u32,
    order_bits: u32,
    order_deltas: bool,
    frames_only: bool,
    /// Whether every picture is an intra picture by the profile, which rules reordering out.
    is_intra: bool,
}

/// What a picture parameter set says about them.
#[derive(Debug, Clone)]
struct Picture {
    sequence: u32,
    bottom_order: bool,
    /// The number of reference pictures in each list, unless a slice states its own.
    references: [u32; 2],
    weighted_pred: bool,
    weighted_bipred: bool,
    redundant: bool,
}

/// What a slice header says about the order of the pictures and about earlier ones.
#[derive(Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Slice {
    /// Counts the reference pictures.
    pub frame_num: u32,
    /// The number that `frame_num` starts again after.
    pub frame_num_limit: u32,
    /// How many reference pictures back the pictures are that this one makes a decoder
    /// forget.
    pub forgotten: Vec<u32>,
    /// Whether it makes a decoder forget every picture before this one.
    pub all: bool,
    /// Whether the picture is one field of a frame.
    pub is_field: bool,
    /// Whether that is the bottom field.
    pub is_bottom: bool,
    /// The place in the order of display.
    pub order: OrderCount,
}

/// How a slice states its place in the order of display (§8.2.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OrderCount {
    /// By the low bits of a number.
    Coded {
        /// The low bits.
        low: u32,
        /// The number that they start again after.
        limit: u32,
        /// How much later than the top field of the frame its bottom field is.
        bottom: i32,
    },
    /// The pictures are shown in the order they are stored in.
    Stored,
    /// By the sum of numbers in the parameter set, which is not read here.
    #[default]
    Unknown,
}

impl Headers {
    /// Keeps the parameter sets of an `avcC` record.
    pub fn read_configuration(&mut self, record: &[u8]) {
        for unit in configuration_units(VideoCodecId::H264, record) {
            self.read_parameters(unit);
        }
    }

    /// Keeps `unit` if it is a parameter set that can be read. It replaces the one with the
    /// same number.
    pub fn read_parameters(&mut self, unit: &[u8]) {
        match unit.first().map(|header| header & 0x1f) {
            Some(7) => {
                let sequence = Sequence::read(unit);
                self.has_sequence = true;
                self.may_reorder |= !sequence.as_ref().is_some_and(|(_, sequence)| {
                    // Type 2 is the order of storage (§8.2.1.3).
                    sequence.order_type == 2 || sequence.is_intra
                });
                if let Some((id, sequence)) = sequence {
                    self.sequences.insert(id, sequence);
                }
            }
            Some(8) => {
                if let Some((id, picture)) = Picture::read(&mut Bits::new(unit)) {
                    self.pictures.insert(id, picture);
                }
            }
            _ => {}
        }
    }

    /// Whether the stream is sure to show its pictures in the order they are stored in, by
    /// every sequence parameter set so far. `false` where one could not be read, or there was
    /// none.
    ///
    /// The Baseline profile alone is no such sign, although it has no B pictures: P pictures
    /// can be reordered too.
    #[must_use]
    pub fn keeps_storage_order(&self) -> bool {
        self.has_sequence && !self.may_reorder
    }

    /// Reads a slice header (§7.3.3) up to the pictures it names. `None` where it is cut
    /// short or damaged, or its parameter sets are missing.
    #[must_use]
    pub fn slice(&self, unit: &[u8]) -> Option<Slice> {
        let is_reference = unit.first()? & 0x60 != 0;
        let is_idr = unit.first()? & 0x1f == 5;
        let mut bits = Bits::new(unit);
        let _first_block = bits.unsigned()?;
        let kind = bits.unsigned()? % 5;
        let (is_b, is_intra) = (kind == 1, matches!(kind, 2 | 4));
        let picture = self.pictures.get(&bits.unsigned()?)?;
        let sequence = self.sequences.get(&picture.sequence)?;
        if sequence.separate_planes {
            bits.take(2)?;
        }
        let mut slice = Slice {
            frame_num: bits.take(sequence.frame_num_bits)?,
            frame_num_limit: 1 << sequence.frame_num_bits,
            ..Slice::default()
        };
        let is_field = !sequence.frames_only && bits.flag()?;
        slice.is_field = is_field;
        if is_field {
            slice.is_bottom = bits.flag()?;
        }
        if is_idr {
            bits.unsigned()?;
        }
        match sequence.order_type {
            0 => {
                let low = bits.take(sequence.order_bits)?;
                let has_bottom = picture.bottom_order && !is_field;
                slice.order = OrderCount::Coded {
                    low,
                    limit: 1 << sequence.order_bits,
                    bottom: if has_bottom { bits.signed()? } else { 0 },
                };
            }
            1 if sequence.order_deltas => {
                bits.unsigned()?;
                if picture.bottom_order && !is_field {
                    bits.unsigned()?;
                }
            }
            2 => slice.order = OrderCount::Stored,
            _ => {}
        }
        if picture.redundant {
            bits.unsigned()?;
        }
        if is_b {
            bits.flag()?;
        }
        let lists = if is_intra { 0 } else { 1 + usize::from(is_b) };
        let mut references = picture.references;
        if lists > 0 && bits.flag()? {
            for count in &mut references[..lists] {
                *count = bits.unsigned()?.checked_add(1)?;
            }
        }
        // `ref_pic_list_modification` (§7.3.3.1).
        for _ in 0..lists {
            if bits.flag()? {
                while bits.unsigned()? != 3 {
                    bits.unsigned()?;
                }
            }
        }
        // `pred_weight_table` (§7.3.3.2).
        if !is_intra
            && (if is_b {
                picture.weighted_bipred
            } else {
                picture.weighted_pred
            })
        {
            bits.unsigned()?;
            if sequence.has_chroma {
                bits.unsigned()?;
            }
            for &count in &references[..lists] {
                for _ in 0..count {
                    let luma = if bits.flag()? { 2 } else { 0 };
                    bits.skip(luma)?;
                    let chroma = if sequence.has_chroma && bits.flag()? {
                        4
                    } else {
                        0
                    };
                    bits.skip(chroma)?;
                }
            }
        }
        // `dec_ref_pic_marking` (§7.3.3.3).
        if is_idr {
            bits.take(2)?;
        } else if is_reference && bits.flag()? {
            loop {
                match bits.unsigned()? {
                    0 => break,
                    operation @ (1 | 3) => {
                        // The two fields of a frame have a number each (§8.2.4.1).
                        let back = bits.unsigned()?.checked_add(1)?;
                        slice.forgotten.push(if is_field { back / 2 } else { back });
                        if operation == 3 {
                            bits.unsigned()?;
                        }
                    }
                    2 | 4 | 6 => {
                        bits.unsigned()?;
                    }
                    5 => slice.all = true,
                    _ => return None,
                }
            }
        }
        Some(slice)
    }
}

/// The number of a picture parameter set.
pub(crate) fn picture_number(unit: &[u8]) -> Option<u32> {
    Bits::new(unit).unsigned().filter(|&id| id < 256)
}

impl Sequence {
    /// Reads a sequence parameter set (§7.3.2.1.1), and its number.
    pub(crate) fn read(unit: &[u8]) -> Option<(u32, Self)> {
        let bits = &mut Bits::new(unit);
        let profile = bits.take(8)?;
        let constraints = bits.take(8)?;
        bits.take(8)?;
        let id = bits.unsigned().filter(|&id| id < 32)?;
        let (mut chroma, mut separate_planes, mut format) = (1, false, None);
        // 144 is a High 4:4:4 profile that was withdrawn, and that FFmpeg decodes.
        if matches!(
            profile,
            44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244
        ) {
            chroma = bits.unsigned()?;
            separate_planes = chroma == 3 && bits.flag()?;
            let mut depth = || bits.unsigned().filter(|&extra| extra <= 6).map(|e| e + 8);
            format = Some((chroma, [depth()?, depth()?]));
            bits.flag()?;
            if bits.flag()? {
                for list in 0..if chroma == 3 { 12 } else { 8 } {
                    if bits.flag()? {
                        bits.scaling_list(if list < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }
        let frame_num_bits = bits.unsigned()?.checked_add(4).filter(|&bits| bits <= 16)?;
        let order_type = bits.unsigned()?;
        let (mut order_bits, mut order_deltas) = (0, false);
        match order_type {
            0 => order_bits = bits.unsigned()?.checked_add(4).filter(|&bits| bits <= 16)?,
            1 => {
                order_deltas = !bits.flag()?;
                bits.skip(2)?;
                let count = bits.unsigned()?;
                bits.skip(count)?;
            }
            _ => {}
        }
        bits.unsigned()?;
        bits.flag()?;
        bits.skip(2)?;
        let sequence = Self {
            format,
            separate_planes,
            has_chroma: chroma != 0 && !separate_planes,
            frame_num_bits,
            order_type,
            order_bits,
            order_deltas,
            frames_only: bits.flag()?,
            // The profiles and the flag, `constraint_set3_flag`, for which §E.2.1 infers that
            // no picture is reordered.
            is_intra: matches!(profile, 44 | 86 | 100 | 110 | 122 | 244) && constraints & 0x10 != 0,
        };
        Some((id, sequence))
    }
}

impl Picture {
    /// Reads a picture parameter set (§7.3.2.2), and its number.
    fn read(bits: &mut Bits<'_>) -> Option<(u32, Self)> {
        let id = bits.unsigned().filter(|&id| id < 256)?;
        let sequence = bits.unsigned()?;
        bits.flag()?;
        let bottom_order = bits.flag()?;
        // Groups of slices, which FFmpeg does not decode.
        if bits.unsigned()? != 0 {
            return None;
        }
        let references = [
            bits.unsigned()?.checked_add(1)?,
            bits.unsigned()?.checked_add(1)?,
        ];
        let weighted_pred = bits.flag()?;
        let weighted_bipred = bits.take(2)? == 1;
        bits.skip(3)?;
        bits.take(2)?;
        let picture = Self {
            sequence,
            bottom_order,
            references,
            weighted_pred,
            weighted_bipred,
            redundant: bits.flag()?,
        };
        Some((id, picture))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bits::testing::Writer;

    /// Main profile, a `frame_num` of 4 bits, an order count of 6 bits, 4 references.
    fn sequence(frames_only: bool) -> Vec<u8> {
        Writer::default()
            .put(24, 77 << 16 | 30)
            .codes(&[0, 0, 0, 2, 4])
            .put(1, 0)
            .codes(&[7, 3])
            .put(1, frames_only.into())
            .unit(0x67)
    }

    /// Number `id`, with two references for P pictures and one for B pictures.
    fn picture(id: u32, weighted: bool) -> Vec<u8> {
        Writer::default()
            .codes(&[id, 0])
            .put(2, 0b10)
            .codes(&[0, 1, 0])
            .put(1, weighted.into())
            .put(2, u32::from(weighted))
            .codes(&[0, 0, 0])
            .put(3, 0b100)
            .unit(0x68)
    }

    fn headers(units: &[Vec<u8>]) -> Headers {
        let mut out = Headers::default();
        units.iter().for_each(|unit| out.read_parameters(unit));
        out
    }

    #[test]
    fn every_part_of_a_header_is_passed_over() {
        let headers = headers(&[sequence(true), picture(1, true)]);
        // Lists of its own length and order, and weights for luma and chroma.
        let unit = Writer::default()
            .codes(&[0, 6, 1])
            .put(4, 15)
            .put(6, 0)
            .put(2, 0b11)
            .codes(&[1, 0])
            .put(1, 1)
            .codes(&[0, 5, 1, 9, 2, 1, 3])
            .put(1, 0)
            .codes(&[5, 5])
            // The first list has two entries.
            .put(1, 1)
            .codes(&[40, 3])
            .put(1, 1)
            .codes(&[1, 2, 3, 4])
            .put(2, 0)
            // And the second has one.
            .put(2, 0b01)
            .codes(&[0, 0, 0, 0])
            .put(1, 1)
            .codes(&[1, 1, 0])
            .unit(0x41);
        let slice = headers.slice(&unit).expect("a whole header");
        let expected = Slice {
            frame_num: 15,
            frame_num_limit: 16,
            forgotten: vec![2],
            all: false,
            is_field: false,
            is_bottom: false,
            order: OrderCount::Coded {
                low: 0,
                limit: 64,
                bottom: 0,
            },
        };
        assert_eq!(slice, expected);
        for end in 0..unit.len() - 1 {
            assert_eq!(headers.slice(&unit[..end]), None, "{end}");
        }
    }

    #[test]
    fn only_a_stream_that_rules_reordering_out_keeps_the_order_of_storage() {
        // A set of a profile with its constraint flags, and a type of order count.
        let set = |id, profile: u32, constraints: u32, kind| {
            let mut set = Writer::default().put(24, profile << 16 | constraints << 8 | 30);
            set = set.codes(&[id]);
            if profile >= 100 || profile == 44 || profile == 86 {
                set = set.codes(&[1, 0, 0]).put(2, 0);
            }
            let set = set.codes(&[0, kind]);
            let set = if kind == 0 { set.codes(&[2]) } else { set };
            set.codes(&[4])
                .put(1, 0)
                .codes(&[7, 3])
                .put(1, 1)
                .unit(0x67)
        };
        let keeps = |units: &[Vec<u8>]| headers(units).keeps_storage_order();
        assert!(!keeps(&[]));
        assert!(!keeps(&[picture(0, false)]));
        for profile in [66, 77, 88, 100] {
            assert!(keeps(&[set(0, profile, 0, 2)]), "{profile}");
            assert!(!keeps(&[set(0, profile, 0, 0)]), "{profile}");
        }
        for profile in [44, 86, 100, 110, 122, 244] {
            assert!(keeps(&[set(0, profile, 0x10, 0)]), "{profile}");
            assert!(!keeps(&[set(0, profile, 0xec, 0)]), "{profile}");
        }
        // In the older profiles, the same flag has to do with the level.
        for profile in [66, 77, 88] {
            assert!(!keeps(&[set(0, profile, 0x10, 0)]), "{profile}");
        }
        // One set that does not rule it out is enough, even once it is replaced.
        let (stored, coded) = (set(0, 66, 0, 2), set(1, 66, 0, 0));
        assert!(keeps(&[stored.clone(), stored.clone()]));
        assert!(!keeps(&[stored.clone(), coded.clone()]));
        assert!(!keeps(&[coded, set(1, 66, 0, 2)]));
        // So is one that cannot be read.
        assert!(!keeps(&[stored.clone(), stored[..5].to_vec()]));
        assert!(!keeps(&[stored[..5].to_vec(), stored]));
    }

    #[test]
    fn parameter_sets_do_not_pile_up() {
        let mut headers = Headers::default();
        for id in 0..1_000 {
            let sequence = Writer::default().put(24, 77 << 16).codes(&[id, 0, 2, 4]);
            let sequence = sequence.put(1, 0).codes(&[7, 3]).put(1, 1).unit(0x67);
            headers.read_parameters(&sequence);
            headers.read_parameters(&picture(id, false));
        }
        assert_eq!((headers.sequences.len(), headers.pictures.len()), (32, 256));
    }

    #[test]
    fn a_high_profile_states_its_chroma_and_scaling_lists() {
        // 4:4:4 in separate planes, with a list that ends early, one of 64, and an order
        // count of the second type.
        let mut writer = Writer::default().put(24, 244 << 16).codes(&[2, 3]);
        writer = writer.put(1, 1).codes(&[0, 0]).put(2, 0b01).put(1, 1);
        writer = writer.codes(&[16]).put(5, 0).put(1, 1).codes(&[1; 64]);
        writer = writer
            .put(5, 0)
            .codes(&[5, 1])
            .put(1, 0)
            .codes(&[1, 2, 2, 7, 8]);
        let unit = writer
            .codes(&[4])
            .put(1, 0)
            .codes(&[7, 3])
            .put(1, 1)
            .unit(0x67);
        let (id, sequence) = Sequence::read(&unit).expect("a whole set");
        assert_eq!(
            (id, sequence.frame_num_bits, sequence.order_type),
            (2, 9, 1)
        );
        assert!(sequence.separate_planes && !sequence.has_chroma);
        assert!(sequence.order_deltas && sequence.frames_only);
        assert_eq!(sequence.format, Some((3, [8, 8])));
    }

    #[test]
    fn bytes_against_emulation_are_no_part_of_the_numbers() {
        let unit = Writer::default().put(32, 1).put(32, 0x0102_0000).unit(0);
        assert!(unit.windows(3).any(|bytes| bytes == [0, 0, 3]));
        let mut bits = Bits::new(&unit);
        assert_eq!((bits.take(32), bits.take(32)), (Some(1), Some(0x0102_0000)));
        // A code of 32 zeros does not fit, and neither does one that is cut off.
        assert_eq!(Bits::new(&[0; 9]).unsigned(), None);
        assert_eq!(Bits::new(&[0, 0x01]).unsigned(), None);
        assert_eq!(Bits::new(&[]).flag(), None);
    }

    #[test]
    fn a_slice_states_its_place_in_the_order_of_display() {
        let order = |low, bottom| OrderCount::Coded {
            low,
            limit: 64,
            bottom,
        };
        // A picture parameter set by which frames place their bottom field themselves.
        let bottoms = Writer::default()
            .codes(&[3, 0])
            .put(2, 0b01)
            .codes(&[0, 0, 0])
            .put(3, 0)
            .codes(&[0, 0, 0])
            .put(3, 0b100)
            .unit(0x68);
        let coded = headers(&[sequence(false), picture(0, false), bottoms]);
        // An IDR frame, which has a number of its own before the place.
        let idr = Writer::default().codes(&[0, 7, 3]).put(5, 0).codes(&[1]);
        let idr = idr.put(6, 9).codes(&[2]).put(2, 0).unit(0x65);
        let slice = coded.slice(&idr).unwrap();
        assert_eq!((slice.is_field, slice.order), (false, order(9, -1)));
        // The bottom field of another picture.
        let field = Writer::default().codes(&[0, 7, 3]).put(4, 1).put(2, 0b11);
        let field = field.put(6, 20).put(1, 0).unit(0x61);
        let slice = coded.slice(&field).unwrap();
        assert_eq!((slice.is_field, slice.order), (true, order(20, 0)));
        assert!(slice.is_bottom);

        // The two other types of count.
        let of_type = |kind, rest: &[u32]| {
            let set = Writer::default().put(24, 66 << 16).codes(&[0, 0, kind]);
            let set = if kind == 1 { set.put(1, 1) } else { set };
            let set = set.codes(rest).codes(&[1]).put(1, 0).codes(&[7, 3]);
            let headers = headers(&[set.put(1, 1).unit(0x67), picture(0, false)]);
            let unit = Writer::default().codes(&[0, 7, 0]).put(5, 0);
            headers.slice(&unit.unit(0x61)).unwrap().order
        };
        assert_eq!(of_type(2, &[]), OrderCount::Stored);
        assert_eq!(of_type(1, &[0, 0, 0]), OrderCount::Unknown);
    }
}
