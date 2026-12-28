//! Which H.264 packets tell a decoder to forget pictures from before a recovery point.
//!
//! A picture can name earlier reference pictures that are not needed any more (ITU-T H.264
//! §8.2.5.4). Where decoding started on a recovery point, the decoder never had those from
//! before it. FFmpeg cannot tell such a name from one of a picture that was lost, and refuses
//! both. The numbers in the stream can: `frame_num` counts the reference pictures, and a name
//! says how far back the picture is. One that is further back than the recovery point is no
//! sign of damage.
//!
//! For that, this reads the headers of slices up to those names, and of parameter sets what it
//! takes to get there.

use std::collections::HashMap;

use rawshift_video_core::{CodecConfig, NalLengthSize, VideoCodecId, split_length_prefixed};

/// Follows a stream packet by packet.
pub struct References {
    length_size: Option<NalLengthSize>,
    /// By their numbers, of which there are 32 and 256 (§7.4.2).
    sequences: HashMap<u32, Sequence>,
    pictures: HashMap<u32, Picture>,
    /// The recovery point that decoding went through last, unless every picture from before
    /// it is forgotten since.
    recovery: Option<Recovery>,
}

struct Recovery {
    /// The `frame_num` of the last picture.
    frame_num: u32,
    /// How many reference pictures it is after the recovery point.
    since: u32,
}

/// What a sequence parameter set says about slice headers.
struct Sequence {
    separate_planes: bool,
    has_chroma: bool,
    frame_num_bits: u32,
    /// The type of the picture order count, and how it is coded.
    order_type: u32,
    order_bits: u32,
    order_deltas: bool,
    frames_only: bool,
}

/// What a picture parameter set says about them.
struct Picture {
    sequence: u32,
    bottom_order: bool,
    /// The number of reference pictures in each list, unless a slice states its own.
    references: [u32; 2],
    weighted_pred: bool,
    weighted_bipred: bool,
    redundant: bool,
}

/// What a slice header says about reference pictures.
#[derive(Debug, Default, PartialEq, Eq)]
struct Slice {
    frame_num: u32,
    /// The number that `frame_num` starts again after.
    frame_num_limit: u32,
    /// How many reference pictures back the forgotten pictures are.
    forgotten: Vec<u32>,
    /// Whether every picture before this one is forgotten.
    all: bool,
}

impl References {
    /// For a track with this `avcC` record.
    pub fn new(config: &CodecConfig) -> Self {
        let mut this = Self {
            length_size: NalLengthSize::from_config(VideoCodecId::H264, config),
            sequences: HashMap::new(),
            pictures: HashMap::new(),
            recovery: None,
        };
        this.configuration(config.as_bytes());
        this
    }

    /// Reads the parameter sets of an `avcC` record (ISO/IEC 14496-15 §5.3.3.1).
    fn configuration(&mut self, record: &[u8]) -> Option<()> {
        let mut rest = record.get(5..)?;
        for mask in [0x1f, 0xff] {
            let (&count, mut units) = rest.split_first()?;
            for _ in 0..count & mask {
                let (size, tail) = units.split_first_chunk()?;
                let (unit, tail) = tail.split_at_checked(u16::from_be_bytes(*size).into())?;
                self.parameters(unit);
                units = tail;
            }
            rest = units;
        }
        Some(())
    }

    /// Keeps a parameter set.
    fn parameters(&mut self, unit: &[u8]) -> Option<()> {
        match unit.first()? & 0x1f {
            7 => {
                let (id, sequence) = Sequence::read(&mut Bits::new(unit))?;
                self.sequences.insert(id, sequence);
            }
            8 => {
                let (id, picture) = Picture::read(&mut Bits::new(unit))?;
                self.pictures.insert(id, picture);
            }
            _ => {}
        }
        Some(())
    }

    /// Forgets where in the stream this is, as before a seek.
    pub fn reset(&mut self) {
        self.recovery = None;
    }

    /// Whether a packet names a picture from before the last recovery point. `starts` is
    /// whether the packet itself is a point that decoding can start on.
    ///
    /// Not where a slice header cannot be read, whatever the other slices name: a decoder that
    /// stays strict reports that damage.
    pub fn names_earlier(&mut self, packet: &[u8], starts: bool) -> bool {
        let Some(length_size) = self.length_size else {
            return false;
        };
        let mut starts = starts;
        let mut earlier = false;
        for unit in split_length_prefixed(packet, length_size) {
            match unit.first().map(|header| header & 0x1f) {
                Some(7 | 8) => {
                    self.parameters(unit);
                }
                // An IDR picture forgets all others itself.
                Some(5) => {
                    self.recovery = None;
                    starts = false;
                }
                Some(1) if starts || self.recovery.is_some() => match self.slice(unit) {
                    Some(slice) => {
                        earlier |= self.follow(&slice, starts);
                        starts = false;
                    }
                    None => return false,
                },
                _ => {}
            }
        }
        earlier
    }

    /// Goes on to a slice, and tells whether it names an earlier picture than the recovery
    /// point.
    fn follow(&mut self, slice: &Slice, starts: bool) -> bool {
        let since = match &self.recovery {
            Some(last) if !starts => {
                let step = slice.frame_num.wrapping_sub(last.frame_num) % slice.frame_num_limit;
                last.since.saturating_add(step)
            }
            _ => 0,
        };
        self.recovery = (!slice.all).then_some(Recovery {
            frame_num: slice.frame_num,
            since,
        });
        slice.forgotten.iter().any(|&back| back > since)
    }

    /// Reads a slice header (§7.3.3) up to the pictures it names.
    fn slice(&self, unit: &[u8]) -> Option<Slice> {
        let is_reference = unit.first()? & 0x60 != 0;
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
        if is_field {
            bits.flag()?;
        }
        match sequence.order_type {
            0 => {
                bits.take(sequence.order_bits)?;
                if picture.bottom_order && !is_field {
                    bits.unsigned()?;
                }
            }
            1 if sequence.order_deltas => {
                bits.unsigned()?;
                if picture.bottom_order && !is_field {
                    bits.unsigned()?;
                }
            }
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
        if is_reference && bits.flag()? {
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

impl Sequence {
    /// Reads a sequence parameter set (§7.3.2.1.1), and its number.
    fn read(bits: &mut Bits<'_>) -> Option<(u32, Self)> {
        let profile = bits.take(8)?;
        bits.take(16)?;
        let id = bits.unsigned().filter(|&id| id < 32)?;
        let (mut chroma, mut separate_planes) = (1, false);
        // 144 is a High 4:4:4 profile that was withdrawn, and that FFmpeg decodes.
        if matches!(
            profile,
            44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244
        ) {
            chroma = bits.unsigned()?;
            separate_planes = chroma == 3 && bits.flag()?;
            bits.skip(2)?;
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
            separate_planes,
            has_chroma: chroma != 0 && !separate_planes,
            frame_num_bits,
            order_type,
            order_bits,
            order_deltas,
            frames_only: bits.flag()?,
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

/// The bits of a NAL unit after its header, without emulation prevention (§7.4.1).
struct Bits<'a> {
    rest: &'a [u8],
    zeros: u32,
    byte: u8,
    left: u32,
}

impl<'a> Bits<'a> {
    fn new(unit: &'a [u8]) -> Self {
        Self {
            rest: unit.get(1..).unwrap_or_default(),
            zeros: 0,
            byte: 0,
            left: 0,
        }
    }

    fn flag(&mut self) -> Option<bool> {
        if self.left == 0 {
            let mut next = self.rest.split_first()?;
            if self.zeros >= 2 && *next.0 == 3 {
                self.zeros = 0;
                next = next.1.split_first()?;
            }
            (self.byte, self.rest) = (*next.0, next.1);
            self.zeros = if self.byte == 0 { self.zeros + 1 } else { 0 };
            self.left = 8;
        }
        self.left -= 1;
        Some(self.byte >> self.left & 1 == 1)
    }

    /// A number of `count` bits, at most 32.
    fn take(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0, |value, _| Some(value << 1 | u32::from(self.flag()?)))
    }

    /// An Exp-Golomb code (§9.1). One of a signed number has the same length.
    fn unsigned(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while !self.flag()? {
            zeros += 1;
            if zeros == 32 {
                return None;
            }
        }
        Some((1 << zeros) - 1 + self.take(zeros)?)
    }

    /// An Exp-Golomb code of a signed number (§9.1.1), modulo 256.
    fn signed_byte(&mut self) -> Option<u8> {
        let code = self.unsigned()?;
        let size = code.div_ceil(2) as u8;
        Some(if code % 2 == 1 {
            size
        } else {
            size.wrapping_neg()
        })
    }

    /// Passes over `count` Exp-Golomb codes.
    fn skip(&mut self, count: u32) -> Option<()> {
        (0..count).try_for_each(|_| self.unsigned().map(drop))
    }

    /// Passes over a scaling list (§7.3.2.1.1.1).
    fn scaling_list(&mut self, size: u32) -> Option<()> {
        let mut last = 8u8;
        for _ in 0..size {
            let next = last.wrapping_add(self.signed_byte()?);
            if next == 0 {
                break;
            }
            last = next;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes the bits of a NAL unit.
    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn put(mut self, count: u32, value: u32) -> Self {
            self.bits
                .extend((0..count).rev().map(|at| value >> at & 1 == 1));
            self
        }

        /// Exp-Golomb codes.
        fn codes(mut self, values: &[u32]) -> Self {
            for &value in values {
                let length = (value + 1).ilog2();
                self = self.put(length, 0).put(length + 1, value + 1);
            }
            self
        }

        /// The unit behind `header`, with a stop bit and emulation prevention.
        fn unit(self, header: u8) -> Vec<u8> {
            let mut out = vec![header];
            let mut zeros = 0;
            for byte in self.put(1, 1).bits.chunks(8) {
                let bits = byte.iter().zip((0..8).rev());
                let byte = bits.fold(0, |byte, (&bit, at)| byte | u8::from(bit) << at);
                if zeros == 2 && byte <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if byte == 0 { zeros + 1 } else { 0 };
                out.push(byte);
            }
            out
        }
    }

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

    /// The parameter sets, in an `avcC` record.
    fn config(frames_only: bool) -> CodecConfig {
        let mut record = vec![1, 77, 0, 30, 0xff, 0xe1];
        let mut push = |unit: Vec<u8>| {
            record.extend((unit.len() as u16).to_be_bytes());
            record.extend(unit);
        };
        push(sequence(frames_only));
        let pictures = [picture(0, false), picture(1, true)];
        let mut tail = vec![2];
        for unit in pictures {
            tail.extend((unit.len() as u16).to_be_bytes());
            tail.extend(unit);
        }
        record.extend(tail);
        CodecConfig::new(record)
    }

    fn packet(units: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in units {
            out.extend((unit.len() as u32).to_be_bytes());
            out.extend(unit);
        }
        out
    }

    const P: u32 = 5;
    const B: u32 = 6;
    const I: u32 = 7;

    /// A reference picture that applies `operations` to the ones before it.
    fn slice(kind: u32, frame_num: u32, operations: &[u32]) -> Vec<u8> {
        let writer = Writer::default().codes(&[0, kind, 0]);
        let mut writer = writer.put(4, frame_num).put(6, 0);
        if kind != I {
            // One list, no number of its own, and in the usual order.
            writer = writer.put(2, 0);
        }
        writer = writer.put(1, u32::from(!operations.is_empty()));
        if !operations.is_empty() {
            writer = writer.codes(operations).codes(&[0]);
        }
        // Some data of the slice.
        writer.put(24, 0xabcdef).unit(0x61)
    }

    /// Forgets the picture that is `back` reference pictures before.
    fn forget(back: u32) -> [u32; 2] {
        [1, back - 1]
    }

    #[test]
    fn only_a_name_from_before_the_recovery_point_counts() {
        let mut stream = References::new(&config(true));
        let mut names = |unit: Vec<u8>, starts| stream.names_earlier(&packet(&[unit]), starts);
        // From the start of the stream there is nothing before it.
        assert!(!names(vec![0x65, 0x88], true));
        assert!(!names(slice(P, 1, &forget(3)), false));
        // The recovery point is picture 14, and the numbers start again after 15.
        assert!(!names(slice(I, 14, &[]), true));
        assert!(names(slice(P, 15, &forget(2)), false));
        assert!(!names(slice(P, 15, &forget(1)), false));
        assert!(!names(slice(P, 0, &[]), false));
        assert!(!names(slice(P, 1, &forget(3)), false));
        assert!(names(slice(P, 1, &forget(4)), false));
        // To a long-term picture, with others that are not from before it.
        assert!(names(slice(P, 1, &[1, 0, 2, 0, 3, 7, 0, 4, 1]), false));
        assert!(!names(slice(P, 1, &[1, 0, 2, 0, 3, 1, 0, 4, 1]), false));
        // The next one can also name earlier pictures itself.
        assert!(names(slice(I, 2, &forget(1)), true));
        assert!(names(slice(P, 3, &forget(2)), false));
        // A reset leaves the point behind, and so does an IDR picture.
        stream.reset();
        let mut names = |unit: Vec<u8>, starts| stream.names_earlier(&packet(&[unit]), starts);
        assert!(!names(slice(P, 3, &forget(2)), false));
        assert!(!names(slice(I, 4, &[]), true));
        assert!(!names(vec![0x65, 0x88], true));
        assert!(!names(slice(P, 1, &forget(2)), false));
        // So does a picture that forgets all others.
        assert!(!names(slice(I, 4, &[]), true));
        assert!(!names(slice(P, 5, &[5]), false));
        assert!(!names(slice(P, 1, &forget(9)), false));
    }

    #[test]
    fn a_header_that_cannot_be_read_names_no_picture() {
        let unknown = Writer::default().codes(&[0, P, 9]).unit(0x61);
        let cut = slice(P, 15, &forget(1))[..3].to_vec();
        for unit in [unknown, cut, vec![0x61]] {
            let mut stream = References::new(&config(true));
            let unit = packet(&[unit]);
            assert!(!stream.names_earlier(&unit, false));
            assert!(!stream.names_earlier(&packet(&[slice(I, 14, &[])]), true));
            assert!(!stream.names_earlier(&unit, false));
        }
        // Nor do the slices around it.
        let (names, cut) = (
            slice(P, 15, &forget(2)),
            slice(P, 15, &forget(2))[..3].to_vec(),
        );
        for (units, earlier) in [
            (vec![names.clone(), names.clone()], true),
            (vec![names.clone(), cut.clone()], false),
            (vec![cut, names], false),
        ] {
            let mut stream = References::new(&config(true));
            assert!(!stream.names_earlier(&packet(&[slice(I, 14, &[])]), true));
            assert_eq!(stream.names_earlier(&packet(&units), false), earlier);
        }
        // A damaged record is no reason to fail, and the packets can bring the same.
        for record in [vec![], vec![1; 6], vec![0xff; 40]] {
            let mut stream = References::new(&CodecConfig::new(record));
            let units = [sequence(true), picture(0, false), slice(I, 14, &[])];
            stream.names_earlier(&packet(&units), true);
        }
    }

    #[test]
    fn the_fields_of_a_frame_count_as_one_picture() {
        let field = |bottom: u32, back: u32| {
            Writer::default()
                .codes(&[0, P, 0])
                .put(4, 3)
                .put(2, 2 | bottom)
                .put(6, 0)
                .put(3, 1)
                .codes(&[1, back - 1, 0])
                .unit(0x61)
        };
        // Both fields of the recovery point, and its number in frames.
        for (back, earlier) in [(1, false), (2, false), (3, false), (4, true), (5, true)] {
            let mut stream = References::new(&config(false));
            let start = Writer::default()
                .codes(&[0, I, 0])
                .put(4, 2)
                .put(9, 0)
                .unit(0x61);
            assert!(!stream.names_earlier(&packet(&[start]), true));
            // One frame later. Its first field is `2 * 3 + 1`.
            let units = packet(&[field(0, back)]);
            assert_eq!(stream.names_earlier(&units, false), earlier, "{back}");
            let units = packet(&[field(0, 1), field(1, back)]);
            assert_eq!(stream.names_earlier(&units, false), earlier, "{back}");
        }
    }

    #[test]
    fn every_part_of_a_header_is_passed_over() {
        let mut stream = References::new(&config(true));
        stream.names_earlier(&packet(&[slice(I, 14, &[])]), true);
        // Lists of its own length and order, and weights for luma and chroma.
        let unit = Writer::default()
            .codes(&[0, B, 1])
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
        let slice = stream.slice(&unit).expect("a whole header");
        let expected = Slice {
            frame_num: 15,
            frame_num_limit: 16,
            forgotten: vec![2],
            all: false,
        };
        assert_eq!(slice, expected);
        assert!(stream.names_earlier(&packet(&[unit]), false));
    }

    #[test]
    fn parameter_sets_do_not_pile_up() {
        let mut stream = References::new(&CodecConfig::new(vec![1, 77, 0, 30, 0xff, 0xe0, 0]));
        for id in 0..1_000 {
            let sequence = Writer::default().put(24, 77 << 16).codes(&[id, 0, 2, 4]);
            let sequence = sequence.put(1, 0).codes(&[7, 3]).put(1, 1).unit(0x67);
            stream.names_earlier(&packet(&[sequence, picture(id, false)]), false);
        }
        assert_eq!((stream.sequences.len(), stream.pictures.len()), (32, 256));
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
        let (id, sequence) = Sequence::read(&mut Bits::new(&unit)).expect("a whole set");
        assert_eq!(
            (id, sequence.frame_num_bits, sequence.order_type),
            (2, 9, 1)
        );
        assert!(sequence.separate_planes && !sequence.has_chroma);
        assert!(sequence.order_deltas && sequence.frames_only);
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
}
