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
        if codec == VideoCodecId::H264 && !record.is_empty() {
            sets.views.read_record(&stored_units);
        }
        sets.keep_all(&stored_units);
        // Of the same number, the ones in the stream count.
        let first_units: Vec<_> = units(framing, &first, true).map(|(unit, _)| unit).collect();
        sets.keep_all(&first_units);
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
                // Parameter sets come before the first slice.
                if is_whole || found.iter().any(|(unit, _)| is_slice(codec, unit)) {
                    let found: Vec<_> = found.into_iter().map(|(unit, _)| unit).collect();
                    sets.keep_all(&found);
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
        match &mut out.headers {
            Headers::H264(headers) => headers.read_configuration(out.config.as_bytes()),
            Headers::Hevc(headers) => configuration_units(codec, out.config.as_bytes())
                .into_iter()
                .for_each(|unit| headers.read_parameters(unit)),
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

    /// As [`place`](Self::place) for a seek, which looks for a start: `None` where decoding
    /// cannot start on the next access unit. That is known from its own first slice, so
    /// nothing after it is read then.
    ///
    /// `left` is how many bytes the seek may still read. It goes down by what is read here,
    /// and the last read can go past it. Once it is used up, the answer is `None` too.
    ///
    /// # Errors
    ///
    /// Those of `read`.
    pub fn place_start(
        &mut self,
        left: &mut u64,
        mut read: impl FnMut(u64, usize) -> VideoResult<Option<Vec<u8>>>,
    ) -> VideoResult<Option<Placement>> {
        let mut is_cut_short = false;
        let mut read = |at, most| {
            if *left == 0 {
                is_cut_short = true;
                return Ok(None);
            }
            let data = read(at, most)?;
            let size = data.as_ref().map_or(0, Vec::len);
            *left = left.saturating_sub(size as u64);
            Ok(data)
        };
        let place = match self.look_ahead(0, &mut read)? {
            Some(Look { starts: true, .. }) => self.place(&mut read)?,
            _ => return Ok(None),
        };
        Ok((place.is_start && !is_cut_short).then_some(place))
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
            if !is_slice(self.codec, unit) {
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
                is_idr: self.codec == VideoCodecId::H264 && unit[0] & 0x1f == 5,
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

/// Whether `unit` is a slice of the picture itself, and not of another layer.
fn is_slice(codec: VideoCodecId, unit: &[u8]) -> bool {
    match codec {
        VideoCodecId::H264 => matches!(unit.first().map(|header| header & 0x1f), Some(1 | 2 | 5)),
        _ => matches!(hevc::unit_type(unit), Some(0..=31)),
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
    /// Which views of an H.264 stream the sets belong to.
    views: h264::Views,
}

impl ParameterSets {
    fn new(codec: VideoCodecId) -> Self {
        Self {
            codec,
            units: Vec::new(),
            views: h264::Views::default(),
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

    /// Keeps the parameter sets among the units of a record or an access unit, except for those
    /// of other views, which a decoder of the base view refuses.
    fn keep_all(&mut self, units: &[&[u8]]) {
        if self.codec != VideoCodecId::H264 {
            units.iter().for_each(|unit| self.keep(unit));
            return;
        }
        units.iter().for_each(|unit| self.views.read_sequence(unit));
        let views = self.views.clone();
        for (unit, is_kept) in views.choose(units.iter().copied()) {
            if is_kept {
                self.keep(unit);
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bits::testing::Writer;
    use crate::nal::is_random_access_point;

    const I: u32 = 7;
    const P: u32 = 0;
    const B: u32 = 1;
    /// A recovery point that is exact from its picture on.
    const RECOVERY: [u8; 5] = [6, 6, 1, 0xc4, 0x80];

    /// Main profile, a `frame_num` of 4 bits, 4 references, and a count of pictures of the
    /// given type, whose number has 6 bits.
    fn sequence(count_type: u32) -> Vec<u8> {
        let set = Writer::default()
            .put(24, 77 << 16 | 30)
            .codes(&[0, 0, count_type]);
        let set = match count_type {
            0 => set.codes(&[2]),
            1 => set.put(1, 1).codes(&[0, 0, 0]),
            _ => set,
        };
        let set = set.codes(&[4]).put(1, 0).codes(&[7, 3]);
        set.put(1, 1).unit(0x67)
    }

    fn picture_set() -> Vec<u8> {
        let set = Writer::default().codes(&[0, 0]).put(2, 0).codes(&[0, 0, 0]);
        let set = set.put(3, 0).codes(&[0, 0, 0]).put(3, 0b100);
        set.unit(0x68)
    }

    /// A slice of picture `order`, which only the low 6 bits are stated of.
    fn slice(header: u8, kind: u32, order: u32) -> Vec<u8> {
        let slice = Writer::default().codes(&[0, kind, 0]).put(4, 0);
        let slice = if header & 0x1f == 5 {
            slice.codes(&[0])
        } else {
            slice
        };
        // No commands for references, and some data.
        slice
            .put(6, order % 64)
            .put(12, 0)
            .put(8, 0xa5)
            .unit(header)
    }

    fn hevc_sets() -> [Vec<u8>; 3] {
        let video = Writer::default().put(8, 1).put(16, 0x0c01).unit(0x40);
        let sequence = Writer::default().put(8, 1).put(8, 1);
        // Main 10, level 3.
        let sequence = [2, 0x20, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 90]
            .iter()
            .fold(sequence, |set, &byte| set.put(8, byte));
        let sequence = sequence.codes(&[0, 1, 64, 64]).put(1, 0);
        let sequence = sequence.codes(&[2, 2, 2]).put(16, 0).unit(0x42);
        let picture = Writer::default().put(8, 1).codes(&[0, 0]).put(5, 0);
        [video, sequence, picture.put(16, 0).unit(0x44)]
    }

    /// The first slice of a picture of type `kind`, in temporal layer `layer`.
    fn hevc_slice(kind: u8, layer: u32, order: u32) -> Vec<u8> {
        let slice = Writer::default().put(8, layer + 1).put(1, 1);
        let slice = if matches!(kind, 16..=23) {
            slice.put(1, 0)
        } else {
            slice
        };
        let slice = slice.codes(&[0, 1]);
        let slice = if matches!(kind, 19 | 20) {
            slice
        } else {
            slice.put(6, order % 64)
        };
        slice.put(8, 0xa5).unit(kind << 1)
    }

    /// An access unit with start codes, the first one longer.
    fn coded(units: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0];
        for unit in units {
            out.extend([0, 0, 1]);
            out.extend(unit);
        }
        out
    }

    fn prefixed(units: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in units {
            out.extend((unit.len() as u32).to_be_bytes());
            out.extend(unit);
        }
        out
    }

    /// Reads from access units in memory, as a demuxer does from a file.
    fn reader(
        stream: &[Vec<u8>],
    ) -> impl FnMut(u64, usize) -> VideoResult<Option<Vec<u8>>> + Copy + '_ {
        |at, most| {
            let unit = stream.get(at as usize);
            Ok(unit.map(|unit| unit[..unit.len().min(most)].to_vec()))
        }
    }

    fn open(codec: VideoCodecId, stored: &[u8], stream: &[Vec<u8>]) -> NalStream {
        let opened = NalStream::open(codec, stored, reader(stream)).unwrap();
        opened.expect("a codec with NAL units")
    }

    /// Where each picture from `from` on is shown, and whether decoding can start there.
    fn places(nal: &mut NalStream, stream: &[Vec<u8>], from: usize) -> Vec<(Option<u64>, bool)> {
        nal.restart(from as u64);
        let place = |_| {
            let place = nal.place(reader(stream)).unwrap();
            nal.advance();
            (place.shown, place.is_start)
        };
        (from..stream.len()).map(place).collect()
    }

    /// `(place, is a start)` of pictures whose places are all known.
    fn known(places: &[(u64, bool)]) -> Vec<(Option<u64>, bool)> {
        places
            .iter()
            .map(|&(at, start)| (Some(at), start))
            .collect()
    }

    /// What [`NalStream::place_start`] says about picture `at` with `left` bytes to read, and
    /// the number of each picture it read, and what is left.
    fn start(
        nal: &mut NalStream,
        stream: &[Vec<u8>],
        at: u64,
        mut left: u64,
    ) -> (Option<Placement>, Vec<u64>, u64) {
        let mut asked = Vec::new();
        nal.restart(at);
        let place = nal.place_start(&mut left, |at, most| {
            asked.push(at);
            reader(stream)(at, most)
        });
        (place.unwrap(), asked, left)
    }

    /// An IDR picture, and then an open group of pictures.
    fn h264_stream() -> Vec<Vec<u8>> {
        let sets = [sequence(0), picture_set()];
        let first = [&sets[..], &[slice(0x65, I, 0)]].concat();
        let open = [RECOVERY.to_vec(), slice(0x61, I, 12)];
        vec![
            coded(&first),
            coded(&[slice(0x61, P, 6)]),
            coded(&[slice(0x01, B, 2)]),
            coded(&[slice(0x01, B, 4)]),
            coded(&open),
            coded(&[slice(0x01, B, 8)]),
            coded(&[slice(0x01, B, 10)]),
            coded(&[slice(0x61, P, 18)]),
        ]
    }

    #[test]
    fn a_stream_with_start_codes_gets_a_record_and_lengths() {
        let stream = h264_stream();
        let nal = open(VideoCodecId::H264, &[], &stream);
        let [sequence, picture] = [sequence(0), picture_set()];
        let mut record = vec![1, 77, 0, 30, 0xff, 0xe1, 0, sequence.len() as u8];
        record.extend(&sequence);
        record.extend([1, 0, picture.len() as u8]);
        record.extend(&picture);
        assert_eq!(nal.config().as_bytes(), record);

        let whole = [sequence, picture, slice(0x65, I, 0)];
        // Zeros behind a unit belong to none.
        let padded = [&stream[0][..], &[0; 5]].concat();
        let packet = nal.into_packet(padded.clone());
        assert_eq!(packet, prefixed(&whole));
        assert!(nal.is_start(&padded) && !nal.is_start(&stream[1]));
        let is_start = is_random_access_point(VideoCodecId::H264, nal.config(), &packet);
        assert_eq!(is_start, Some(true));
        // Damage is not hidden.
        assert_eq!(nal.into_packet(vec![5, 6]), [0, 0, 0, 2, 5, 6]);
        assert!(nal.into_packet(Vec::new()).is_empty());
    }

    /// The record is for a decoder of the base view, and the packets keep everything.
    #[test]
    fn the_record_has_nothing_of_a_second_view() {
        let [sequence, picture] = [sequence(0), picture_set()];
        // Number 1 is of the second view, or number 0 is of both. Then the set after the slice
        // has other content than the one before it.
        let subset = |id| {
            let set = Writer::default().put(24, 118 << 16 | 30).codes(&[id, 1]);
            set.put(16, 0).unit(0x6f)
        };
        let naming = |id, sequence| {
            let set = Writer::default().codes(&[id, sequence]).put(2, 0b11);
            let set = set.codes(&[0, 3, 3]).put(3, 0).codes(&[0, 0, 0]);
            set.put(3, 0b100).unit(0x68)
        };
        let (idr, second) = (slice(0x65, I, 0), slice(0x74, I, 0));
        let [sequence, picture] = [&sequence, &picture].map(Vec::clone);
        let plain = [sequence.clone(), picture.clone(), idr.clone()];
        let expected = open(VideoCodecId::H264, &[], &[coded(&plain)]);
        for units in [
            vec![
                sequence.clone(),
                subset(1),
                picture.clone(),
                naming(1, 1),
                idr.clone(),
                second.clone(),
            ],
            vec![
                sequence.clone(),
                picture.clone(),
                idr.clone(),
                subset(0),
                naming(0, 0),
                second.clone(),
            ],
            // The same without the slice of the second view, as where that is in the next unit.
            vec![
                sequence.clone(),
                picture.clone(),
                idr.clone(),
                subset(0),
                naming(0, 0),
            ],
            // The set of the picture has the number of another one.
            vec![
                sequence.clone(),
                subset(1),
                picture.clone(),
                naming(0, 1),
                idr.clone(),
                second.clone(),
            ],
        ] {
            let mut stream = vec![coded(&units)];
            stream.extend_from_slice(&h264_stream()[1..]);
            let mut nal = open(VideoCodecId::H264, &[], &stream);
            assert_eq!(nal.config(), expected.config());
            assert_eq!(nal.into_packet(stream[0].clone()), prefixed(&units));
            let mut plain = open(VideoCodecId::H264, &[], &h264_stream());
            let expected = places(&mut plain, &h264_stream(), 0);
            assert_eq!(places(&mut nal, &stream, 0), expected);
        }

        // A record that the container has stays as it is. Its last set names a sequence
        // parameter set that it does not have, so the order is read with the one before.
        let mut record = expected.config().as_bytes().to_vec();
        let count_at = 8 + sequence.len();
        assert_eq!(record[count_at], 1);
        record[count_at] = 2;
        let other = naming(0, 1);
        record.extend([0, other.len() as u8]);
        record.extend(other);
        let mut stream = h264_stream();
        stream[0] = coded(&[idr]);
        // Beside packets with start codes it is built again, from the sets of the base view.
        let nal = open(VideoCodecId::H264, &record, &stream);
        assert_eq!(nal.framing, Framing::StartCodes);
        assert_eq!(nal.config(), expected.config());
        let stream: Vec<_> = stream
            .iter()
            .map(|unit| expected.into_packet(unit.clone()))
            .collect();
        let mut nal = open(VideoCodecId::H264, &record, &stream);
        assert_eq!(nal.config().as_bytes(), record);
        let mut plain = open(VideoCodecId::H264, &[], &h264_stream());
        let expected = places(&mut plain, &h264_stream(), 0);
        assert_eq!(places(&mut nal, &stream, 0), expected);
    }

    #[test]
    fn a_high_profile_states_its_format_in_the_record() {
        // 4:2:2 at 10 bits.
        let set = Writer::default()
            .put(24, 122 << 16 | 30)
            .codes(&[0, 2, 2, 2]);
        let set = set.put(2, 0).codes(&[0, 0, 2, 4]).put(1, 0).codes(&[7, 3]);
        let sets = [set.put(1, 1).unit(0x67), picture_set()];
        let stream = [coded(&[&sets[..], &[slice(0x65, I, 0)]].concat())];
        let nal = open(VideoCodecId::H264, &[], &stream);
        assert!(nal.config().as_bytes().ends_with(&[0xfe, 0xfa, 0xfa, 0]));
    }

    #[test]
    fn pictures_are_shown_in_the_order_they_state() {
        let stream = h264_stream();
        let mut nal = open(VideoCodecId::H264, &[], &stream);
        let all = known(&[
            (0, true),
            (3, false),
            (1, false),
            (2, false),
            (6, true),
            (4, false),
            (5, false),
            (7, false),
        ]);
        assert_eq!(places(&mut nal, &stream, 0), all);
        // The same from the open group on, with the pictures that are shown before it.
        assert_eq!(places(&mut nal, &stream, 4), all[4..]);
    }

    /// Only a start is compared with the pictures after it.
    #[test]
    fn a_picture_that_is_no_start_is_refused_by_its_own_slice() {
        let stream = h264_stream();
        let mut nal = open(VideoCodecId::H264, &[], &stream);
        for at in 0..stream.len() as u64 {
            nal.restart(at);
            let expected = nal.place(reader(&stream)).unwrap();
            let (found, asked, _) = start(&mut nal, &stream, at, u64::MAX);
            assert_eq!(found, expected.is_start.then_some(expected), "{at}");
            if !expected.is_start {
                assert_eq!(asked, [at]);
            }
        }
        // A recovery point still needs the pictures that are shown before it.
        let (_, asked, _) = start(&mut nal, &stream, 4, u64::MAX);
        assert_eq!(asked, [4, 5, 6, 7, 8]);
    }

    #[test]
    fn a_search_for_a_start_ends_with_its_bytes() {
        let stream = h264_stream();
        let mut nal = open(VideoCodecId::H264, &[], &stream);
        let needed: usize = stream[4..].iter().map(Vec::len).sum();
        let needed = needed as u64;
        let (found, _, left) = start(&mut nal, &stream, 4, needed + 1);
        assert_eq!((found.unwrap().shown, left), (Some(6), 1));
        // Its place would be a guess without the last picture.
        let less = needed - stream[7].len() as u64;
        let (found, asked, left) = start(&mut nal, &stream, 4, less);
        assert_eq!((found, left), (None, 0));
        assert_eq!(asked, [4, 5, 6]);
        assert_eq!(start(&mut nal, &stream, 0, 0), (None, vec![], 0));
    }

    #[test]
    fn the_order_goes_on_where_its_number_starts_again() {
        let sets = [sequence(0), picture_set()];
        let mut stream = vec![coded(&[&sets[..], &[slice(0x65, I, 0)]].concat())];
        let mut expected = vec![(0, true)];
        for at in 0..60 {
            stream.push(coded(&[slice(0x61, P, 4 * at + 4)]));
            stream.push(coded(&[slice(0x01, B, 4 * at + 2)]));
            let at = u64::from(at) * 2;
            expected.extend([(at + 2, false), (at + 1, false)]);
        }
        let mut nal = open(VideoCodecId::H264, &[], &stream);
        assert_eq!(places(&mut nal, &stream, 0), known(&expected));
    }

    #[test]
    fn other_counts_of_pictures_are_the_order_of_storage_or_unknown() {
        for (count_type, second) in [(2, Some(1)), (1, None)] {
            let sets = [sequence(count_type), picture_set()];
            let no_order = |header, kind| {
                let slice = Writer::default().codes(&[0, kind, 0]).put(4, 0);
                let slice = if header == 0x65 {
                    slice.codes(&[0])
                } else {
                    slice
                };
                slice.put(20, 0).put(8, 0xa5).unit(header)
            };
            let open_group = [RECOVERY.to_vec(), no_order(0x61, I)];
            let stream = [
                coded(&[&sets[..], &[no_order(0x65, I)]].concat()),
                coded(&open_group),
            ];
            let mut nal = open(VideoCodecId::H264, &[], &stream);
            let places = places(&mut nal, &stream, 0);
            // An IDR picture needs no order to be a start, and any other does.
            let expected = [(second.map(|_| 0), true), (second, second.is_some())];
            assert_eq!(places, expected, "type {count_type}");
        }
    }

    #[test]
    fn hevc_streams_get_a_record_and_an_order() {
        let sets = hevc_sets();
        let first = [&sets[..], &[hevc_slice(19, 0, 0)]].concat();
        let stream = vec![
            coded(&first),
            coded(&[hevc_slice(1, 0, 4)]),
            coded(&[hevc_slice(0, 1, 2)]),
            // An open group: a CRA picture, and one that is shown before it.
            coded(&[hevc_slice(21, 0, 8)]),
            coded(&[hevc_slice(8, 1, 6)]),
            coded(&[hevc_slice(1, 0, 12)]),
        ];
        let mut nal = open(VideoCodecId::Hevc, &[], &stream);
        let order = [(0, true), (2, false), (1, false), (4, true), (3, false)];
        let order = known(&[&order[..], &[(5, false)]].concat());
        assert_eq!(places(&mut nal, &stream, 0), order);

        let record = nal.config().as_bytes();
        let profile = [1, 2, 0x20, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 90];
        assert_eq!(record[..13], profile);
        assert_eq!(
            record[13..23],
            [0xf0, 0, 0xfc, 0xfd, 0xfa, 0xfa, 0, 0, 0x0f, 3]
        );
        let units = configuration_units(VideoCodecId::Hevc, record);
        assert_eq!(units, sets);
        assert_eq!(nal.into_packet(stream[0].clone()), prefixed(&first));
    }

    #[test]
    fn parameter_sets_are_looked_for_in_what_is_stored_and_in_later_units() {
        let sets = [sequence(0), picture_set()];
        let bare = coded(&[slice(0x41, P, 2)]);
        let first = coded(&[slice(0x65, I, 0)]);
        // Next to the stream, with start codes or in a record.
        let built = open(
            VideoCodecId::H264,
            &coded(&sets),
            std::slice::from_ref(&first),
        );
        assert!(!built.config().is_empty());
        let record = built.config().as_bytes();
        let same = open(VideoCodecId::H264, record, std::slice::from_ref(&first));
        assert_eq!(same.config(), built.config());
        // A recording that starts in the middle. The set is far into its unit.
        let filler = [&[6, 5][..], &[0xff; 6000]].concat();
        let late = [&[filler], &sets[..], &[slice(0x65, I, 0)]].concat();
        let stream = [bare.clone(), bare.clone(), coded(&late)];
        let mut nal = open(VideoCodecId::H264, &[], &stream);
        assert_eq!(nal.config(), built.config());
        let starts: Vec<_> = places(&mut nal, &stream, 0).iter().map(|p| p.1).collect();
        assert_eq!(starts, [false, false, true]);
        // None at all. The packets stay as they are, and a decoder refuses the track.
        let stream = vec![bare.clone(); 3];
        let nal = open(VideoCodecId::H264, &[], &stream);
        assert!(nal.config().is_empty());
        assert_eq!(nal.into_packet(bare.clone()), bare);
    }

    /// The search reads a bounded part of a stream that has none.
    #[test]
    fn the_search_for_parameter_sets_ends() {
        let mut bytes = 0;
        let endless = |_, most: usize| {
            let size = most.min(10_000);
            bytes += size;
            Ok(Some([&[0, 0, 1, 0x41][..], &vec![0xaa; size - 4]].concat()))
        };
        let nal = NalStream::open(VideoCodecId::H264, &[], endless).unwrap();
        assert!(nal.unwrap().config().is_empty());
        assert!(bytes <= 10_000 + 512 * FIRST_LOOK, "{bytes}");
    }

    #[test]
    fn the_first_set_of_a_number_describes_a_stream_that_changes() {
        let mut stream = h264_stream();
        let other = [sequence(2), picture_set(), slice(0x65, I, 0)];
        stream.push(coded(&other));
        let mut nal = open(VideoCodecId::H264, &[], &stream);
        let units = configuration_units(VideoCodecId::H264, nal.config().as_bytes());
        assert_eq!(units[0], sequence(0));
        // The later one is in its packet, and counts from there on.
        assert_eq!(nal.into_packet(stream[8].clone()), prefixed(&other));
        assert_eq!(places(&mut nal, &stream, 0)[8], (Some(8), true));
    }

    #[test]
    fn units_with_lengths_stay_as_they_are() {
        // Two sizes of lengths, and a unit of 256 to 511 bytes, whose length looks like a
        // start code.
        let sets = [sequence(0), picture_set()];
        let mut large = slice(0x65, I, 0);
        large.resize(300, 0xaa);
        let start_codes = open(VideoCodecId::H264, &coded(&sets), &[]);
        let data = prefixed(&[large.clone()]);
        assert_eq!(data[..3], [0, 0, 1]);
        let nal = open(
            VideoCodecId::H264,
            start_codes.config().as_bytes(),
            std::slice::from_ref(&data),
        );
        assert_eq!(
            nal.framing,
            Framing::Lengths(NalLengthSize::new(4).unwrap())
        );
        assert_eq!(nal.into_packet(data.clone()), data);

        let mut record = start_codes.config().as_bytes().to_vec();
        record[4] = 0xfd;
        let short = [&(large.len() as u16).to_be_bytes()[..], &large].concat();
        let nal = open(VideoCodecId::H264, &record, std::slice::from_ref(&short));
        assert_eq!(nal.config().as_bytes(), record);
        assert_eq!(nal.into_packet(short.clone()), short);
        // The record is wrong about a stream that has start codes. It is built again.
        let first = coded(&[large]);
        let mut nal = open(VideoCodecId::H264, &record, std::slice::from_ref(&first));
        assert_eq!(nal.config(), start_codes.config());
        assert_eq!(places(&mut nal, &[first], 0), known(&[(0, true)]));
    }

    #[test]
    fn other_codecs_have_no_such_stream() {
        let opened = NalStream::open(VideoCodecId::ProRes, &[], reader(&[]));
        assert!(opened.unwrap().is_none());
    }

    #[test]
    fn damaged_streams_do_not_panic() {
        let hevc = [&hevc_sets()[..], &[hevc_slice(19, 0, 0)]].concat();
        for (codec, first) in [
            (VideoCodecId::H264, h264_stream()[0].clone()),
            (VideoCodecId::Hevc, coded(&hevc)),
        ] {
            let record = open(codec, &[], std::slice::from_ref(&first));
            let record = record.config().as_bytes().to_vec();
            let check = |stored: &[u8], unit: Vec<u8>| {
                let stream = [unit.clone(), unit.clone()];
                let mut nal = open(codec, stored, &stream);
                places(&mut nal, &stream, 0);
                assert!(nal.into_packet(unit.clone()).len() <= 2 * unit.len() + 4);
            };
            for at in 0..first.len() {
                check(&[], first[..at].to_vec());
                for bit in 0..8 {
                    let mut damaged = first.clone();
                    damaged[at] ^= 1 << bit;
                    check(&[], damaged);
                }
            }
            for at in 0..record.len() {
                check(&record[..at], first.clone());
                let mut damaged = record.clone();
                damaged[at] ^= 0xff;
                check(&damaged, first.clone());
            }
        }
    }
}
