//! H.264 and HEVC streams from containers that store them as they are broadcast.
//!
//! AVI and MXF normally store access units with start codes, state no configuration record,
//! and AVI does not say when a frame is shown. A [`NalStream`] makes up for all of that from
//! the bitstream, for the demuxers of both.

use std::collections::VecDeque;

use crate::error::VideoResult;
use crate::h264::{self, OrderCount};
use crate::hevc;
use crate::id::VideoCodecId;
use crate::nal::{
    NalLengthSize, configuration_units, split_length_prefixed, split_start_codes, starts_decoding,
};
use crate::track::CodecConfig;

/// How much of an access unit is read to find its first slice header. Parameter sets and
/// messages come before it.
const FIRST_LOOK: usize = 4 << 10;
/// How much is read where that is not enough. What takes longer than this is not looked for.
const SECOND_LOOK: usize = 256 << 10;

/// How many access units are searched for parameter sets, where the first has none.
const MOST_SEARCHED: u64 = 512;

/// How many pictures can be stored before one, and be shown after it. That is the size of the
/// picture buffer in both codecs.
const MOST_REORDERED: usize = 16;

/// How many access units ahead one is compared with. Longer runs than this of pictures that
/// are shown before an earlier one do not occur.
const MOST_AHEAD: usize = 128;

/// The parameter sets of the two codecs.
#[derive(Debug, Clone)]
enum Headers {
    H264(h264::Headers),
    Hevc(hevc::Headers),
}

/// How the access units of a stream are divided into NAL units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Framing {
    StartCodes,
    Lengths(NalLengthSize),
}

/// What one access unit says about itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Look {
    /// Whether decoding can start here.
    starts: bool,
    /// Whether it refers to nothing before it, and nothing after it does either.
    is_idr: bool,
    is_field: bool,
    order: Order,
}

/// The place of a picture in the order of display.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Order {
    #[default]
    Unknown,
    /// The same as in storage.
    Stored,
    /// A period, and the place in it. Every picture of a period is shown before all of the
    /// next.
    Coded(u32, i64),
}

/// Where the last look left the count of pictures (H.264 §8.2.1.1, H.265 §8.3.1).
#[derive(Debug, Clone, Copy, Default)]
struct Count {
    period: u32,
    /// The number of the last picture that others may refer to, in its high and low part.
    /// `None` where the count starts.
    last: Option<(i64, u32)>,
}

/// Where an access unit belongs, as [`NalStream::place`] finds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Placement {
    /// The access unit in whose place this one is shown, counted in the order of storage.
    ///
    /// The order of display is a permutation of the order of storage. The first picture that
    /// is shown takes the place of the first one stored, and so on. `None` where the bitstream
    /// does not tell: a damaged slice header, parameter sets that are missing, or a picture
    /// order count of type 1 in H.264.
    pub shown: Option<u64>,
    /// Whether decoding can start here, and gives this picture and everything shown after it
    /// exactly. As [`is_random_access_point`](crate::is_random_access_point), except that an
    /// H.264 picture whose place is not known has to be an IDR picture. After any other,
    /// pictures can follow that are shown before it and cannot be decoded, and nothing would
    /// tell which those are.
    pub is_start: bool,
}

/// An H.264 or HEVC stream whose container leaves its description to the bitstream.
///
/// It does three things:
///
/// - It tells how the access units are divided, by start codes or by lengths, and
///   [`into_packet`](Self::into_packet) gives them the lengths that a
///   [`Packet`](crate::Packet) has.
/// - It builds the configuration record from the first parameter sets. Later ones stay in the
///   packets, where a decoder finds those that change in the middle of a stream.
/// - [`place`](Self::place) finds the order of display, and where decoding can start, by
///   looking a few access units ahead. That reads the start of each one once more.
///
/// It does no I/O itself. Methods that need data take a function that reads: the number of an
/// access unit and how many bytes of it are wanted at most, to the bytes from its start, or
/// `None` past the last one. Numbers start at 0 and go up by one, except that the same
/// one can be asked for twice.
#[derive(Debug, Clone)]
pub struct NalStream {
    codec: VideoCodecId,
    framing: Framing,
    config: CodecConfig,
    headers: Headers,
    count: Count,
    /// The number of the next access unit.
    next: u64,
    /// What has been read ahead, from `next` on.
    ahead: VecDeque<Look>,
    /// The last places in the order of display of the pictures since the last start.
    shown_last: Vec<(u32, i64)>,
}

impl NalStream {
    /// Looks at the start of a stream. `None` for a codec without NAL units.
    ///
    /// `stored` is what the container keeps apart from the access units: a configuration
    /// record, parameter sets with start codes, or nothing.
    ///
    /// Reads the first access unit, and where neither that nor `stored` has a whole set of
    /// parameter sets, the start of some more.
    ///
    /// # Errors
    ///
    /// Those of `read`.
    pub fn open(
        codec: VideoCodecId,
        stored: &[u8],
        mut read: impl FnMut(u64, usize) -> VideoResult<Option<Vec<u8>>>,
    ) -> VideoResult<Option<Self>> {
        let headers = match codec {
            VideoCodecId::H264 => Headers::H264(h264::Headers::default()),
            VideoCodecId::Hevc => Headers::Hevc(hevc::Headers::default()),
            _ => return Ok(None),
        };
        let first = read(0, usize::MAX)?.unwrap_or_default();
        // Both records start with their version, 1, and parameter sets with a zero.
        let record = CodecConfig::new(if stored.first() == Some(&1) {
            stored.to_vec()
        } else {
            Vec::new()
        });
        let framing = framing(NalLengthSize::from_config(codec, &record), &first);

        let mut sets = ParameterSets::new(codec);
        let stored_units = if record.is_empty() {
            split_start_codes(stored).collect()
        } else {
            configuration_units(codec, record.as_bytes())
        };
        stored_units.into_iter().for_each(|unit| sets.keep(unit));
        // Of the same number, the ones in the stream count.
        units(framing, &first, true).for_each(|(unit, _)| sets.keep(unit));
        let keeps_record = !record.is_empty() && framing != Framing::StartCodes;
        'search: for at in 1..MOST_SEARCHED {
            if keeps_record || sets.is_whole() {
                break;
            }
            for wanted in [FIRST_LOOK, SECOND_LOOK] {
                let Some(data) = read(at, wanted)? else {
                    break 'search;
                };
                let is_whole = data.len() < wanted || wanted == SECOND_LOOK;
                let found: Vec<_> = units(framing, &data, is_whole).collect();
                let is_cut = !is_whole
                    && found.iter().any(|&(unit, reaches_end)| {
                        reaches_end && ParameterSets::kind(codec, unit).is_some()
                    });
                if !is_cut {
                    found.into_iter().for_each(|(unit, _)| sets.keep(unit));
                    break;
                }
            }
        }

        let mut out = Self {
            codec,
            framing,
            config: if keeps_record {
                record
            } else {
                sets.record().unwrap_or_default()
            },
            headers,
            count: Count::default(),
            next: 0,
            ahead: VecDeque::new(),
            shown_last: Vec::new(),
        };
        for unit in configuration_units(codec, out.config.as_bytes()) {
            out.headers.read_parameters(unit);
        }
        Ok(Some(out))
    }

    /// The configuration record: the one the container has, or one built from the parameter
    /// sets. Empty where they were not found, as in some AVC-Intra streams, which leave them
    /// to the decoder.
    #[must_use]
    pub fn config(&self) -> &CodecConfig {
        &self.config
    }

    /// An access unit as a [`Packet`](crate::Packet) holds it, with a length before each NAL
    /// unit. It stays as it is where there is no record to state the size of the lengths.
    #[must_use]
    pub fn into_packet(&self, access_unit: Vec<u8>) -> Vec<u8> {
        if self.framing != Framing::StartCodes || self.config.is_empty() {
            return access_unit;
        }
        let mut out = Vec::with_capacity(access_unit.len() + 16);
        let push = |out: &mut Vec<u8>, unit: &[u8]| {
            // A unit of 4 GB does not fit into a packet of any container here.
            let size = u32::try_from(unit.len()).unwrap_or(u32::MAX);
            out.extend_from_slice(&size.to_be_bytes());
            out.extend_from_slice(unit);
        };
        split_start_codes(&access_unit).for_each(|unit| push(&mut out, unit));
        // Damaged data is not dropped, so that a decoder can say so.
        if out.is_empty() && !access_unit.is_empty() {
            push(&mut out, &access_unit);
        }
        out
    }

    /// Goes to access unit `at`, as for a seek.
    pub fn restart(&mut self, at: u64) {
        self.next = at;
        self.ahead.clear();
        self.shown_last.clear();
        self.count = Count::default();
    }

    /// Finds the place of the next access unit, without going past it.
    ///
    /// # Errors
    ///
    /// Those of `read`.
    pub fn place(
        &mut self,
        mut read: impl FnMut(u64, usize) -> VideoResult<Option<Vec<u8>>>,
    ) -> VideoResult<Placement> {
        let Some(this) = self.look_ahead(0, &mut read)? else {
            return Ok(Placement {
                shown: None,
                is_start: false,
            });
        };
        let shown = match this.order {
            Order::Unknown => None,
            Order::Stored => Some(self.next),
            Order::Coded(period, place) => {
                let place = (period, place);
                // As if it were shown when it is stored. Then the pictures move it that are on
                // the other side of it in the order of display.
                let earlier = if this.starts {
                    0
                } else {
                    let after = |&&other: &&(u32, i64)| other > place;
                    self.shown_last.iter().filter(after).count()
                };
                let (mut before, mut after) = (0, 0);
                // Two fields are one picture in the buffer.
                let most = MOST_REORDERED * if this.is_field { 2 } else { 1 };
                for at in 1..MOST_AHEAD {
                    if after == most {
                        break;
                    }
                    match self.look_ahead(at, &mut read)? {
                        // What is stored before a start is shown before all that follows.
                        None | Some(Look { starts: true, .. }) => break,
                        Some(Look {
                            order: Order::Coded(period, number),
                            ..
                        }) => {
                            if (period, number) < place {
                                before += 1;
                            } else {
                                after += 1;
                            }
                        }
                        Some(_) => {}
                    }
                }
                Some((self.next + before).saturating_sub(earlier as u64))
            }
        };
        let needs_order = self.codec == VideoCodecId::H264;
        Ok(Placement {
            shown,
            is_start: this.starts && (this.is_idr || shown.is_some() || !needs_order),
        })
    }

    /// Goes on to the access unit after the one that [`place`](Self::place) found the place of.
    pub fn advance(&mut self) {
        self.next += 1;
        let Some(passed) = self.ahead.pop_front() else {
            return;
        };
        if passed.starts {
            self.shown_last.clear();
        }
        if let Order::Coded(period, place) = passed.order {
            let place = (period, place);
            let at = self.shown_last.partition_point(|&other| other < place);
            self.shown_last.insert(at, place);
            if self.shown_last.len() > 2 * MOST_REORDERED {
                self.shown_last.remove(0);
            }
        }
    }

    /// Whether decoding can start on `access_unit`, which is as the container stores it. It
    /// tells what [`is_random_access_point`](crate::is_random_access_point) does.
    #[must_use]
    pub fn is_start(&self, access_unit: &[u8]) -> bool {
        starts_decoding(
            self.codec,
            units(self.framing, access_unit, true).map(|(unit, _)| unit),
        )
    }

    /// What the access unit `at` places after the next one says, or `None` past the end.
    fn look_ahead(
        &mut self,
        at: usize,
        read: &mut impl FnMut(u64, usize) -> VideoResult<Option<Vec<u8>>>,
    ) -> VideoResult<Option<Look>> {
        while self.ahead.len() <= at {
            let number = self.next + self.ahead.len() as u64;
            let mut look = None;
            for wanted in [FIRST_LOOK, SECOND_LOOK] {
                let Some(data) = read(number, wanted)? else {
                    return Ok(None);
                };
                let is_whole = data.len() < wanted || wanted == SECOND_LOOK;
                look = self.look(&data, is_whole);
                if look.is_some() || is_whole {
                    break;
                }
            }
            self.ahead.push_back(look.unwrap_or_default());
        }
        Ok(self.ahead.get(at).copied())
    }

    /// Reads an access unit up to its first slice header. `None` where that takes more of it
    /// than `data`, which cannot be if `is_whole`.
    fn look(&mut self, data: &[u8], is_whole: bool) -> Option<Look> {
        let mut before = Vec::new();
        for (unit, reaches_end) in units(self.framing, data, is_whole) {
            let kind = match self.codec {
                VideoCodecId::H264 => unit.first().map(|header| header & 0x1f),
                _ => hevc::unit_type(unit),
            };
            let is_slice = match self.codec {
                VideoCodecId::H264 => matches!(kind, Some(1 | 2 | 5)),
                _ => matches!(kind, Some(0..=31)),
            };
            if !is_slice {
                if reaches_end && !is_whole {
                    return None;
                }
                self.headers.read_parameters(unit);
                before.push(unit);
                continue;
            }
            let units = before.iter().copied().chain([unit]);
            let starts = starts_decoding(self.codec, units);
            let stated = match &self.headers {
                Headers::H264(headers) => headers.slice(unit).map(|slice| {
                    let is_reference = unit[0] & 0x60 != 0;
                    let order = self.count.h264(&slice, starts, is_reference);
                    (order, slice.is_field)
                }),
                Headers::Hevc(headers) => headers.slice(unit).map(|slice| {
                    // A picture of the lowest temporal layer that is no leading picture, and
                    // that others of its layer can refer to.
                    let kind = unit[0] >> 1;
                    let is_leading = matches!(kind, 6..=9);
                    let is_unused = kind < 16 && kind % 2 == 0;
                    let counts = unit[1] & 7 == 1 && !is_leading && !is_unused;
                    let order = self.count.next(slice.low, slice.limit, 0, starts, counts);
                    (order, false)
                }),
            };
            if stated.is_none() && !is_whole {
                return None;
            }
            let (order, is_field) = stated.unwrap_or_default();
            return Some(Look {
                starts,
                is_idr: self.codec == VideoCodecId::H264 && kind == Some(5),
                is_field,
                order,
            });
        }
        is_whole.then(Look::default)
    }
}

impl Headers {
    fn read_parameters(&mut self, unit: &[u8]) {
        match self {
            Self::H264(headers) => headers.read_parameters(unit),
            Self::Hevc(headers) => headers.read_parameters(unit),
        }
    }
}

impl Count {
    /// The place of an H.264 picture.
    fn h264(&mut self, slice: &h264::Slice, starts: bool, is_reference: bool) -> Order {
        match slice.order {
            OrderCount::Coded { low, limit, bottom } => {
                // The earlier field of a frame counts.
                let bottom = i64::from(bottom).min(0);
                if slice.all {
                    // The count starts again with this picture (§8.2.1), at its top field.
                    self.period = self.period.wrapping_add(1);
                    self.last = Some((0, u32::try_from(-bottom).unwrap_or(0) % limit));
                    return Order::Coded(self.period, 0);
                }
                self.next(low, limit, bottom, starts, is_reference)
            }
            OrderCount::Stored => Order::Stored,
            OrderCount::Unknown => Order::Unknown,
        }
    }

    /// The place of a picture whose number ends in `low`, plus `offset`. `counts` is whether
    /// the next picture's number is to be close to this one.
    fn next(&mut self, low: u32, limit: u32, offset: i64, starts: bool, counts: bool) -> Order {
        let high = match self.last.filter(|_| !starts) {
            None => 0,
            Some((high, last)) if low < last && last - low >= limit / 2 => high + i64::from(limit),
            Some((high, last)) if low > last && low - last > limit / 2 => high - i64::from(limit),
            Some((high, _)) => high,
        };
        if counts || starts || self.last.is_none() {
            self.last = Some((high, low));
        }
        Order::Coded(self.period, high + i64::from(low) + offset)
    }
}

/// How `first`, a whole access unit, is divided. `stated` is what a configuration record says.
fn framing(stated: Option<NalLengthSize>, first: &[u8]) -> Framing {
    // A length can look like a start code. That lengths lead exactly to the end is no accident.
    let fits = |size| {
        let mut left = first.len();
        let units = split_length_prefixed(first, size);
        for unit in units {
            match unit.first() {
                Some(header) if header & 0x80 == 0 => left -= size.get() + unit.len(),
                _ => return false,
            }
        }
        left == 0
    };
    if let Some(size) = stated.or(NalLengthSize::new(4))
        && !first.is_empty()
        && fits(size)
    {
        return Framing::Lengths(size);
    }
    let zeros = first.iter().take_while(|&&byte| byte == 0).count();
    match stated {
        Some(size) if zeros < 2 || first.get(zeros) != Some(&1) => Framing::Lengths(size),
        _ => Framing::StartCodes,
    }
}

/// The NAL units of `data`, and whether each reaches the end of it. Unless `is_whole`, the
/// last can be cut short.
fn units(
    framing: Framing,
    data: &[u8],
    is_whole: bool,
) -> impl Iterator<Item = (&[u8], bool)> + '_ {
    let end = data.as_ptr_range().end;
    let mut coded = split_start_codes(data);
    let mut at = 0;
    std::iter::from_fn(move || {
        let Framing::Lengths(size) = framing else {
            return coded.next();
        };
        let mut rest = split_length_prefixed(data.get(at..)?, size);
        if let Some(unit) = rest.next() {
            at += size.get() + unit.len();
            return Some(unit);
        }
        let cut = data.get(at + size.get()..).filter(|_| !is_whole)?;
        at = data.len();
        Some(cut)
    })
    .map(move |unit| (unit, unit.as_ptr_range().end == end))
}

/// The parameter sets that go into a configuration record.
struct ParameterSets {
    codec: VideoCodecId,
    /// Each with its place in the record, which is its kind, and its number.
    units: Vec<((usize, u32), Vec<u8>)>,
}

impl ParameterSets {
    fn new(codec: VideoCodecId) -> Self {
        Self {
            codec,
            units: Vec::new(),
        }
    }

    /// The type of each kind, in the order of the record.
    fn types(codec: VideoCodecId) -> &'static [u8] {
        match codec {
            VideoCodecId::H264 => &[7, 8],
            _ => &[32, 33, 34],
        }
    }

    /// The kind of `unit`, or `None` if it is no parameter set.
    fn kind(codec: VideoCodecId, unit: &[u8]) -> Option<usize> {
        let kind = match codec {
            VideoCodecId::H264 => unit.first()? & 0x1f,
            _ => hevc::unit_type(unit)?,
        };
        Self::types(codec).iter().position(|&known| known == kind)
    }

    /// Keeps `unit` if it is a parameter set, in the place of one with the same number.
    fn keep(&mut self, unit: &[u8]) {
        let Some(kind) = Self::kind(self.codec, unit) else {
            return;
        };
        let number = match (self.codec, kind) {
            (VideoCodecId::H264, 0) => h264::Sequence::read(unit).map(|(id, _)| id),
            (VideoCodecId::H264, _) => h264::picture_number(unit),
            (_, 0) => unit.get(2).map(|byte| u32::from(byte >> 4)),
            (_, 1) => hevc::Sequence::read(unit).map(|(id, _)| id),
            _ => hevc::picture_number(unit),
        };
        // The record has 16 bits for the length.
        let Some(number) = number.filter(|_| u16::try_from(unit.len()).is_ok()) else {
            return;
        };
        let key = (kind, number);
        match self.units.binary_search_by_key(&key, |(key, _)| *key) {
            Ok(at) => self.units[at].1 = unit.to_vec(),
            Err(at) => self.units.insert(at, (key, unit.to_vec())),
        }
    }

    fn of_kind(&self, kind: usize) -> impl ExactSizeIterator<Item = &[u8]> {
        let start = self.units.partition_point(|((other, _), _)| *other < kind);
        let end = self.units.partition_point(|((other, _), _)| *other <= kind);
        self.units[start..end]
            .iter()
            .map(|(_, unit)| unit.as_slice())
    }

    /// Whether there is one of each kind.
    fn is_whole(&self) -> bool {
        (0..Self::types(self.codec).len()).all(|kind| self.of_kind(kind).len() > 0)
    }

    /// The configuration record, with lengths of four bytes. `None` unless there is a parameter
    /// set of each kind.
    fn record(&self) -> Option<CodecConfig> {
        if !self.is_whole() {
            return None;
        }
        let out = match self.codec {
            VideoCodecId::H264 => self.avcc()?,
            _ => self.hvcc()?,
        };
        Some(CodecConfig::new(out))
    }

    /// ISO/IEC 14496-15 §5.3.3.1.
    fn avcc(&self) -> Option<Vec<u8>> {
        let first = self.of_kind(0).next()?;
        let &[_, profile, constraints, level, ..] = first else {
            return None;
        };
        let mut out = vec![1, profile, constraints, level, 0xff];
        // The field has five bits, so the last of 32 is left to the stream.
        let sequences = self.of_kind(0).len().min(31);
        out.push(0xe0 | sequences as u8);
        push_units(&mut out, self.of_kind(0).take(sequences));
        let pictures = self.of_kind(1).len().min(255);
        out.push(pictures as u8);
        push_units(&mut out, self.of_kind(1).take(pictures));
        let (_, sequence) = h264::Sequence::read(first)?;
        if let Some((chroma, [luma, other])) = sequence.format {
            let depth = |bits: u32| 0xf8 | (bits - 8) as u8;
            out.extend([0xfc | (chroma & 3) as u8, depth(luma), depth(other), 0]);
        }
        Some(out)
    }

    /// ISO/IEC 14496-15 §8.3.3.1.
    fn hvcc(&self) -> Option<Vec<u8>> {
        let (_, sequence) = hevc::Sequence::read(self.of_kind(1).next()?)?;
        let mut out = vec![1];
        out.extend(sequence.profile);
        // No limit on the segmentation, and no statement about parallel decoding.
        out.extend([0xf0, 0, 0xfc]);
        out.push(0xfc | sequence.chroma as u8);
        out.extend(sequence.bit_depths.map(|bits| 0xf8 | (bits - 8) as u8));
        // No statement about the frame rate either.
        out.extend([0, 0]);
        let nested = u8::from(sequence.is_temporal_nested);
        out.push(sequence.temporal_layers << 3 | nested << 2 | 3);
        let types = Self::types(self.codec);
        out.push(types.len() as u8);
        for (kind, unit_type) in types.iter().enumerate() {
            // The high bit would say that the stream itself has none.
            out.push(*unit_type);
            out.extend((self.of_kind(kind).len() as u16).to_be_bytes());
            push_units(&mut out, self.of_kind(kind));
        }
        Some(out)
    }
}

/// Adds units, each with its length in two bytes.
fn push_units<'a>(out: &mut Vec<u8>, units: impl Iterator<Item = &'a [u8]>) {
    for unit in units {
        out.extend((unit.len() as u16).to_be_bytes());
        out.extend(unit);
    }
}
