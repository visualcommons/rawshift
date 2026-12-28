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
    /// Also `true` after a recovery point where a slice header cannot be read, because then
    /// this cannot tell.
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
                    None => return true,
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
        let id = bits.unsigned()?;
        let (mut chroma, mut separate_planes) = (1, false);
        if matches!(
            profile,
            44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 244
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
        let id = bits.unsigned()?;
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
