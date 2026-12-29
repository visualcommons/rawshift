//! H.264 parameter sets and slice headers, as far as they tell where a picture belongs.
//!
//! This reads what the order of the pictures and the names of earlier ones need, and nothing
//! of the pictures themselves. The section numbers are those of ITU-T H.264.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::bits::Bits;
use crate::id::VideoCodecId;
use crate::nal::{NalLengthSize, configuration_units, split_length_prefixed};
use crate::track::CodecConfig;

/// Leaves out of a stream what makes a decoder of the base view refuse it.
///
/// A stream can have more views than one, as for stereo video (MVC, Annex H), or more layers
/// (SVC, Annex G). The base view is a stream of its own, and the units of the others have types
/// that its decoder passes over. Only their picture parameter sets have the same type as its
/// own, 8. They name a sequence parameter set of type 15, which the decoder does not have.
///
/// This takes those sets out, of the configuration record and of the packets, and nothing else.
/// Which ones they are is told by the sequence parameter set that they name. If its number
/// belongs to the base view and to another one, the slices that follow in the packet tell.
#[derive(Debug, Clone)]
pub struct BaseView {
    views: Views,
    length_size: Option<NalLengthSize>,
}

impl BaseView {
    /// For a track with this `avcC` record. Also returns the record of the base view, which is
    /// the same one if it has nothing of another view, or is damaged.
    #[must_use]
    pub fn new(config: &CodecConfig) -> (Self, CodecConfig) {
        let units = configuration_units(VideoCodecId::H264, config.as_bytes());
        let mut views = Views::default();
        views.read_record(&units);
        let record = views.record(config.as_bytes(), &units);
        let this = Self {
            views,
            length_size: NalLengthSize::from_config(VideoCodecId::H264, config),
        };
        (
            this,
            record.map_or_else(|| config.clone(), CodecConfig::new),
        )
    }

    /// What a decoder of the base view gets of the next packet. The packet is only copied where
    /// something is left out of it.
    ///
    /// `None` where the whole packet belongs to other views, as in files that store those in
    /// packets of their own. It is not to be sent then: there is no picture in it, which a
    /// decoder reports as damage. A packet whose units do not fill it is damaged, and never
    /// `None`.
    pub fn packet<'a>(&mut self, packet: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        let Some(size) = self.length_size else {
            return Some(Cow::Borrowed(packet));
        };
        let (mut has_base, mut has_other, mut has_pictures) = (false, false, false);
        let mut end = 0;
        for unit in split_length_prefixed(packet, size) {
            end += size.get() + unit.len();
            self.views.read_sequence(unit);
            match unit_type(unit) {
                1..=5 | 7 => has_base = true,
                8 => has_pictures = true,
                15 | 20 | 21 => has_other = true,
                _ => {}
            }
        }
        let is_whole = end == packet.len();
        if !has_pictures || !self.views.has_other() {
            let is_other = has_other && !has_base && !has_pictures && is_whole;
            return (!is_other).then_some(Cow::Borrowed(packet));
        }

        let mut out: Option<Vec<u8>> = None;
        let mut at = 0;
        for (unit, is_kept) in self.views.choose(split_length_prefixed(packet, size)) {
            let end = at + size.get() + unit.len();
            if is_kept {
                has_base |= unit_type(unit) == 8;
                if let Some(out) = &mut out {
                    out.extend_from_slice(&packet[at..end]);
                }
            } else {
                out.get_or_insert_with(|| packet[..at].to_vec());
            }
            at = end;
        }
        let Some(mut out) = out else {
            return Some(Cow::Borrowed(packet));
        };
        // Damage at the end stays, so that a decoder can say so.
        out.extend_from_slice(&packet[at..]);
        (has_base || !is_whole).then_some(Cow::Owned(out))
    }
}

/// Which views the sequence parameter sets so far belong to. Each number is a bit.
#[derive(Debug, Clone, Default)]
pub(crate) struct Views {
    /// Those of type 7.
    base: u32,
    /// Those of type 15.
    other: u32,
    /// Those that a configuration record names in a picture parameter set and does not have. A
    /// writer that does not know type 15 leaves such a record. They count as another view's
    /// until there is one of type 7.
    missing: u32,
}

impl Views {
    /// Notes a sequence parameter set, of any view. Ignores any other unit.
    pub(crate) fn read_sequence(&mut self, unit: &[u8]) {
        let of_type = match unit_type(unit) {
            7 => &mut self.base,
            15 => &mut self.other,
            _ => return,
        };
        let mut bits = Bits::new(unit);
        // The profile, the constraints, and the level come first.
        let id = bits.take(24).and_then(|_| bits.unsigned());
        if let Some(bit) = id.and_then(number_bit) {
            *of_type |= bit;
            self.missing &= !self.base;
        }
    }

    /// Notes what the units of a configuration record say.
    pub(crate) fn read_record(&mut self, units: &[&[u8]]) {
        units.iter().for_each(|unit| self.read_sequence(unit));
        // Without any set of the base view, the record is damaged.
        if self.base != 0 {
            let named = units.iter().filter_map(|unit| named_sequence(unit));
            self.missing |= named.fold(0, |all, bit| all | bit) & !(self.base | self.other);
        }
    }

    /// Whether any number belongs to another view.
    fn has_other(&self) -> bool {
        self.other | self.missing != 0
    }

    /// Goes through the units of a packet, and tells which are for a decoder of the base view.
    ///
    /// A packet can be made of parameter sets alone, so this takes time in proportion to its
    /// units, however many of them are sets: it looks for each slice once.
    pub(crate) fn choose<'a>(
        &self,
        mut units: impl Iterator<Item = &'a [u8]> + Clone,
    ) -> impl Iterator<Item = (&'a [u8], bool)> {
        // Whether a slice of the base view came before in the same access unit.
        let mut after_slice = false;
        // Whether the next slice is one of the base view, once that was looked for. `None` in
        // it if no slice follows.
        let mut next: Option<Option<bool>> = None;
        std::iter::from_fn(move || {
            let unit = units.next()?;
            if of_base_slice(unit).is_some() {
                next = None;
            }
            match unit_type(unit) {
                1..=5 => after_slice = true,
                // Another access unit, as the second field of a frame is.
                9 => after_slice = false,
                _ => {}
            }
            let is_kept = self.keeps(unit, || {
                let next = next.get_or_insert_with(|| units.clone().find_map(of_base_slice));
                next.unwrap_or(!after_slice)
            });
            Some((unit, is_kept))
        })
    }

    /// Whether `unit` is for a decoder of the base view, which is every unit but a picture
    /// parameter set of another view. One that cannot be read is damaged, and stays.
    ///
    /// `is_before_base` is for a number that two views have a sequence parameter set of. The set
    /// is then for the view of the next slice, and this tells whether that is the base view.
    fn keeps(&self, unit: &[u8], is_before_base: impl FnOnce() -> bool) -> bool {
        let others = self.other | self.missing;
        let Some(bit) = named_sequence(unit).filter(|bit| others & bit != 0) else {
            return true;
        };
        self.base & bit != 0 && is_before_base()
    }

    /// An `avcC` record, whose units are given, without the picture parameter sets of other
    /// views. `None` where it has none, or is cut short.
    fn record(&self, record: &[u8], units: &[&[u8]]) -> Option<Vec<u8>> {
        // The number of sequence parameter sets has five bits (ISO/IEC 14496-15 §5.3.3.1).
        let sequences = usize::from(record.get(5)? & 0x1f);
        let (sequences, pictures) = units.split_at_checked(sequences)?;
        let size = |units: &[&[u8]]| units.iter().map(|unit| 2 + unit.len()).sum::<usize>();
        let count_at = 6 + size(sequences);
        if usize::from(*record.get(count_at)?) != pictures.len() {
            return None;
        }
        let keeps = |unit: &&&[u8]| self.keeps(unit, || true);
        let kept: Vec<_> = pictures.iter().filter(keeps).collect();
        if kept.len() == pictures.len() {
            return None;
        }
        let mut out = record[..count_at].to_vec();
        out.push(kept.len() as u8);
        for unit in kept {
            out.extend((unit.len() as u16).to_be_bytes());
            out.extend_from_slice(unit);
        }
        out.extend_from_slice(&record[count_at + 1 + size(pictures)..]);
        Some(out)
    }
}

/// `nal_unit_type` (§7.4.1), and 0, which is no type in use, for an empty unit.
fn unit_type(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |header| header & 0x1f)
}

/// Whether a slice is one of the base view. `None` for a unit that is no slice.
fn of_base_slice(unit: &[u8]) -> Option<bool> {
    match unit_type(unit) {
        1..=5 => Some(true),
        20 | 21 => Some(false),
        _ => None,
    }
}

/// The bit of the sequence parameter set with this number, of which there are 32.
fn number_bit(id: u32) -> Option<u32> {
    1u32.checked_shl(id)
}

/// The bit of the sequence parameter set that a picture parameter set names. `None` for any
/// other unit.
fn named_sequence(unit: &[u8]) -> Option<u32> {
    if unit_type(unit) != 8 {
        return None;
    }
    let mut bits = Bits::new(unit);
    bits.unsigned()?;
    number_bit(bits.unsigned()?)
}

/// The parameter sets that the base view of a stream has stated so far, as far as slice headers
/// need them.
#[derive(Debug, Clone, Default)]
pub struct Headers {
    /// By their numbers, of which there are 32 and 256 (§7.4.2).
    sequences: HashMap<u32, Sequence>,
    pictures: HashMap<u32, Picture>,
    /// Whether a sequence parameter set was read, and whether any so far lets pictures be
    /// shown in another order, or could not be read.
    has_sequence: bool,
    may_reorder: bool,
    views: Views,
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
        let units = configuration_units(VideoCodecId::H264, record);
        self.views.read_record(&units);
        for unit in units {
            self.read_parameters(unit);
        }
    }

    /// Keeps `unit` if it is a parameter set that can be read, and not one of another view, as
    /// far as the sets before it tell. It replaces the one with the same number.
    pub fn read_parameters(&mut self, unit: &[u8]) {
        self.views.read_sequence(unit);
        match unit_type(unit) {
            7 => {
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
            8 if self.views.keeps(unit, || true) => {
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

    /// A sequence parameter set of the base view with this number, and one of another view.
    fn base(id: u32) -> Vec<u8> {
        let set = Writer::default().put(24, 77 << 16 | 30);
        let set = set.codes(&[id, 0, 0, 2, 4]).put(1, 0).codes(&[7, 3]);
        set.put(1, 1).unit(0x67)
    }

    fn other(id: u32) -> Vec<u8> {
        let set = Writer::default().put(24, 118 << 16 | 30).codes(&[id, 1]);
        set.put(16, 0).unit(0x6f)
    }

    /// Picture parameter set `id`, which names the sequence parameter set `sequence`.
    fn naming(id: u32, sequence: u32) -> Vec<u8> {
        let set = Writer::default().codes(&[id, sequence]).put(2, 0);
        let set = set.codes(&[0, 0, 0]).put(3, 0).codes(&[0, 0, 0]);
        set.put(3, 0b100).unit(0x68)
    }

    const DELIMITER: [u8; 2] = [9, 0xf0];
    const PREFIX: [u8; 4] = [0x6e, 0x40, 0, 0x80];
    const IDR: [u8; 3] = [0x65, 0x88, 0x80];
    const SLICE: [u8; 3] = [0x41, 0x9a, 0x80];
    const OTHER_SLICE: [u8; 5] = [0x74, 0x40, 0, 0x88, 0x80];

    fn packet(units: &[&[u8]]) -> Vec<u8> {
        let prefixed = |unit: &&[u8]| [&(unit.len() as u32).to_be_bytes()[..], unit].concat();
        units.iter().flat_map(prefixed).collect()
    }

    /// An `avcC` record of a High profile, with the fields after the sets.
    fn record(sequences: &[&[u8]], pictures: &[&[u8]]) -> CodecConfig {
        let mut out = vec![1, 100, 0, 30, 0xff];
        for (mask, sets) in [(0xe0, sequences), (0, pictures)] {
            out.push(mask | sets.len() as u8);
            for set in sets {
                out.extend((set.len() as u16).to_be_bytes());
                out.extend_from_slice(set);
            }
        }
        out.extend([0xfd, 0xf8, 0xf8, 0]);
        CodecConfig::new(out)
    }

    /// Sends packets in turn. For each, the units that come out of it are those that do not
    /// have `true` beside them, and a packet that is `None` has none.
    fn check(config: &CodecConfig, packets: &[&[(&[u8], bool)]]) {
        let (mut view, _) = BaseView::new(config);
        for (at, units) in packets.iter().enumerate() {
            let all: Vec<_> = units.iter().map(|(unit, _)| *unit).collect();
            let left = units.iter().filter(|(_, is_dropped)| !is_dropped);
            let left: Vec<_> = left.map(|(unit, _)| *unit).collect();
            let (all, left) = (packet(&all), packet(&left));
            let out = view.packet(&all).expect("a picture of the base view");
            assert_eq!(*out, left, "packet {at}");
            // Nothing is copied without need.
            assert_eq!(matches!(out, Cow::Borrowed(_)), all == left, "packet {at}");
        }
    }

    #[test]
    fn only_the_picture_parameter_sets_of_other_views_are_left_out_of_packets() {
        let config = record(&[&base(0)], &[&naming(0, 0)]);
        // The numbers of the conformance streams, and the set before the one it names.
        check(
            &config,
            &[
                &[
                    (&base(0), false),
                    (&other(1), false),
                    (&naming(0, 0), false),
                    (&naming(1, 1), true),
                    (&PREFIX, false),
                    (&IDR, false),
                    (&OTHER_SLICE, false),
                ],
                &[(&SLICE, false), (&OTHER_SLICE, false)],
                &[(&naming(1, 1), true), (&SLICE, false)],
            ],
        );
        check(
            &config,
            &[&[
                (&naming(1, 1), true),
                (&other(1), false),
                (&IDR, false),
                (&OTHER_SLICE, false),
            ]],
        );
        // Without another view, also where a set names one that is missing.
        check(
            &config,
            &[&[
                (&naming(1, 1), false),
                (&naming(0, 0), false),
                (&IDR, false),
            ]],
        );
    }

    #[test]
    fn views_that_share_a_number_are_told_apart_by_the_next_slice() {
        let config = record(&[&base(0)], &[&naming(0, 0)]);
        let shared = naming(0, 0);
        check(
            &config,
            &[
                &[
                    (&DELIMITER, false),
                    (&base(0), false),
                    (&shared, false),
                    (&IDR, false),
                    (&other(0), false),
                    (&shared, true),
                    (&OTHER_SLICE, false),
                ],
                // Two fields, each with both views.
                &[
                    (&SLICE, false),
                    (&shared, true),
                    (&OTHER_SLICE, false),
                    (&shared, false),
                    (&SLICE, false),
                    (&OTHER_SLICE, false),
                ],
                // Without a slice behind it.
                &[(&SLICE, false), (&shared, true)],
                &[(&SLICE, false), (&DELIMITER, false), (&shared, false)],
                &[(&shared, false)],
            ],
        );
    }

    /// A small packet has room for many sets, and the next slice can be far behind each.
    #[test]
    fn many_sets_with_a_shared_number_cost_no_more_than_their_units() {
        type Units<'a> = &'a [&'a [u8]];
        const SETS: usize = 5_000;
        let config = record(&[&base(0)], &[&naming(0, 0)]);
        let (own, second, set) = (base(0), other(0), naming(0, 0));
        // What comes before the sets, between them, and after them, and which of them stay.
        let cases: [(Units<'_>, Units<'_>, Units<'_>, bool); 6] = [
            (&[], &[], &[&IDR], true),
            (&[], &[], &[&OTHER_SLICE], false),
            (&[], &[], &[], true),
            (&[&IDR], &[], &[], false),
            (&[], &[&IDR], &[&IDR], true),
            (&[], &[&OTHER_SLICE], &[&OTHER_SLICE], false),
        ];
        for (at, (before, between, after, stays)) in cases.into_iter().enumerate() {
            let mut units: Vec<&[u8]> = vec![&own, &second];
            units.extend(before);
            for _ in 0..SETS {
                units.push(&set);
                units.extend(between);
            }
            units.extend(after);
            let mut views = Views::default();
            units.iter().for_each(|unit| views.read_sequence(unit));
            let read = std::cell::Cell::new(0);
            let counted = units.iter().copied().inspect(|_| read.set(read.get() + 1));
            let is_other = |unit: &[u8]| unit == set && !stays;
            for (unit, is_kept) in views.choose(counted) {
                assert_eq!(is_kept, !is_other(unit), "case {at}");
            }
            // Once to go through them, and once to look ahead.
            assert!(read.get() <= 2 * units.len(), "case {at}: {}", read.get());

            let (mut view, _) = BaseView::new(&config);
            let left: Vec<_> = units
                .iter()
                .copied()
                .filter(|unit| !is_other(unit))
                .collect();
            let data = packet(&units);
            assert!(*view.packet(&data).unwrap() == packet(&left), "case {at}");
        }
    }

    #[test]
    fn a_packet_of_another_view_is_left_out_as_a_whole() {
        let config = record(&[&base(0)], &[&naming(0, 0)]);
        let (mut view, _) = BaseView::new(&config);
        let is_none = |view: &mut BaseView, units: &[&[u8]]| view.packet(&packet(units)).is_none();
        assert!(is_none(&mut view, &[&OTHER_SLICE]));
        assert!(is_none(
            &mut view,
            &[&other(1), &naming(1, 1), &OTHER_SLICE]
        ));
        assert!(is_none(&mut view, &[&naming(1, 1)]));
        assert!(is_none(
            &mut view,
            &[&other(0), &naming(0, 0), &OTHER_SLICE]
        ));
        // Parameter sets of the base view, other units, and nothing.
        assert!(!is_none(&mut view, &[&base(0), &OTHER_SLICE]));
        assert!(!is_none(&mut view, &[&naming(2, 2), &OTHER_SLICE]));
        assert!(!is_none(&mut view, &[&[6, 5, 0, 0x80]]));
        assert!(!is_none(&mut view, &[]));
        // Damage has to reach the decoder.
        for units in [&[&OTHER_SLICE[..]][..], &[&naming(1, 1), &OTHER_SLICE]] {
            let mut cut = packet(units);
            cut.pop();
            let left = view.packet(&cut).expect("a damaged packet");
            assert!(left.ends_with(&cut[cut.len() - 8..]));
        }
        // Also behind a whole unit of the other view, and with nothing else in the packet.
        let cut = packet(&[&OTHER_SLICE, &SLICE]);
        let cut = &cut[..cut.len() - 1];
        assert!(matches!(view.packet(cut), Some(Cow::Borrowed(left)) if left == cut));
        let cut = packet(&[&naming(1, 1), &SLICE]);
        let cut = &cut[..cut.len() - 1];
        assert_eq!(*view.packet(cut).unwrap(), packet(&[&SLICE])[..6]);
        // Sets that are cut short stay too.
        let short = packet(&[&[0x68], &[0x6f, 118], &SLICE]);
        assert!(matches!(view.packet(&short), Some(Cow::Borrowed(_))));
    }

    #[test]
    fn a_record_gets_only_the_sets_of_the_base_view() {
        let (own, second) = (naming(0, 0), naming(1, 1));
        let expected = record(&[&base(0)], &[&own]);
        // As FFmpeg writes it, which leaves type 15 out.
        let bare = record(&[&base(0)], &[&own, &second]);
        let (mut view, config) = BaseView::new(&bare);
        assert_eq!(config, expected);
        // The number counts as the other view's until the base view defines it.
        let set = packet(&[&second, &SLICE]);
        assert_eq!(*view.packet(&set).unwrap(), packet(&[&SLICE]));
        let defined = packet(&[&base(1), &second, &IDR]);
        assert!(matches!(view.packet(&defined), Some(Cow::Borrowed(_))));
        assert!(matches!(view.packet(&set), Some(Cow::Borrowed(_))));

        let both = record(&[&base(0), &other(1)], &[&second, &own]);
        let expected = record(&[&base(0), &other(1)], &[&own]);
        assert_eq!(BaseView::new(&both).1, expected);
        let shared = record(&[&base(0), &other(0)], &[&own]);
        assert_eq!(BaseView::new(&shared).1, shared);
        // A record without a sequence parameter set of the base view is damaged, and so is one
        // that is cut short. A decoder gets them as they are.
        let lost = record(&[], &[&own]);
        assert_eq!(BaseView::new(&lost).1, lost);
        let sets = bare.as_bytes().len() - 4;
        for end in 0..sets {
            let cut = CodecConfig::new(bare.as_bytes()[..end].to_vec());
            assert_eq!(BaseView::new(&cut).1, cut, "{end}");
        }
    }

    #[test]
    fn slice_headers_are_read_with_the_sets_of_the_base_view() {
        // Set 0 of the other view would say that the order is not stated.
        let fields = Writer::default().codes(&[0, 0, 0]).put(4, 3).codes(&[0]);
        let slice = fields.put(6, 9).put(12, 0).unit(0x65);
        let mut headers = headers(&[base(0), naming(0, 0)]);
        let expected = headers.slice(&slice);
        assert!(expected.is_some());
        headers.read_parameters(&other(1));
        headers.read_parameters(&naming(0, 1));
        assert_eq!(headers.slice(&slice), expected);
        let mut headers = Headers::default();
        let config = record(&[&base(0)], &[&naming(0, 0), &naming(0, 1)]);
        headers.read_configuration(config.as_bytes());
        assert_eq!(headers.slice(&slice), expected);
    }

    #[test]
    fn another_view_does_not_change_whether_the_order_of_storage_is_kept() {
        let stored = Writer::default().put(24, 66 << 16).codes(&[0, 0, 2, 4]);
        let stored = stored.put(1, 0).codes(&[7, 3]).put(1, 1).unit(0x67);
        assert!(headers(&[stored.clone(), other(1), naming(1, 1)]).keeps_storage_order());
        assert!(!headers(&[stored, base(1)]).keeps_storage_order());
        assert!(!headers(&[other(1)]).keeps_storage_order());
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
