//! The decoded picture buffer of H.264 and HEVC: order counts, reference marking, reference
//! lists, and output order. **Safe Rust only**, and no platform types: a picture is the number
//! of a surface here, and what is shown of it is whatever the caller hands over.
//!
//! Both buffers work the same way. `begin` takes the headers of a picture, and says which
//! surface it decodes into and which ones it refers to. The caller decodes it, and gives the
//! frame to `finish`, or reports with `lose` that there is none. `next_output` then gives the
//! frames that are due, in output order.
//!
//! The caller reads the samples back as soon as a picture is decoded, so a surface is taken
//! only as long as other pictures can refer to it.
//!
//! # Pictures that cannot be decoded
//!
//! A picture that refers to one that is known to be missing fails. After a picture is lost that
//! others can refer to, everything up to the next random access point is dropped, as
//! [`HwVideoDecoder`](crate::HwVideoDecoder) says. Frames that wait for output still come out.
//!
//! H.264 and HEVC do not always tell that a picture is missing. Others then decode with the
//! wrong references, and can come out in the wrong order, without an error:
//!
//! - In H.264, `frame_num` is a small number that starts again. After a lost IDR picture, or
//!   where two streams were joined, the next one can be the number that was due.
//! - An H.264 stream can allow gaps in `frame_num`. A lost picture is one more of them, and the
//!   lists of B slices leave it out (§8.2.4.2.3), as they do for a frame that was never sent.
//! - HEVC codes only the low bits of the order count, as few as 4. After a lost IDR picture,
//!   the count made from them can fit, and older pictures then pass for the references.
//!
//! Order counts can then go back behind frames that were already output. A check for that
//! would find only some of these cases, and none is made.
//!
//! Section numbers are those of ITU-T H.264 (V14, 08/2021) and H.265 (V9, 09/2023).

use std::cmp::Reverse;
use std::collections::VecDeque;

use super::bits::{OutOfScope, PResult, ParseError};
use super::{h264, hevc};

/// A frame that is due for output.
#[derive(Debug, PartialEq, Eq)]
pub struct Output<F> {
    pub frame: F,
    /// The order count. It rises from one random access point to the next.
    pub order_count: i32,
}

/// Where decoding stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Everything up to a random access point is dropped.
    Waiting,
    Running,
}

/// How a picture is marked (H.264 §8.2.5, H.265 §8.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marking {
    Unused,
    ShortTerm,
    /// With `LongTermFrameIdx` in H.264, and 0 in HEVC.
    LongTerm(u32),
}

/// Where the samples of a picture are that others can refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Samples {
    Surface(usize),
    /// Of a "non-existing" frame, which stands for a gap in `frame_num`.
    LeftOut,
    /// Of a picture from before the recovery point that decoding started on.
    NotDecoded,
}

/// A picture in the buffer.
#[derive(Debug)]
struct Entry<F> {
    marking: Marking,
    samples: Samples,
    /// `frame_num`, in H.264.
    frame_num: u32,
    /// Of both fields. The same twice in HEVC.
    order_counts: [i32; 2],
    /// There while the frame waits for output.
    frame: Option<F>,
    /// `PicLatencyCount`, in HEVC.
    latency: u32,
}

impl<F> Entry<F> {
    /// `PicOrderCnt()` of a frame.
    fn order_count(&self) -> i32 {
        self.order_counts[0].min(self.order_counts[1])
    }

    fn is_reference(&self) -> bool {
        self.marking != Marking::Unused
    }
}

/// The pictures, and the frames on their way out.
#[derive(Debug)]
struct Pictures<F> {
    entries: Vec<Entry<F>>,
    ready: VecDeque<Output<F>>,
    /// What to add to an order count, since counts start again at a picture with
    /// `memory_management_control_operation` 5, which is no random access point.
    base: i32,
    /// Set by such a picture, until the first frame from it on is output.
    is_rebased: bool,
    /// The last order count that was output since counts last started at a random access
    /// point.
    last_output: Option<i32>,
}

impl<F> Pictures<F> {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            ready: VecDeque::new(),
            base: 0,
            is_rebased: false,
            last_output: None,
        }
    }

    fn references(&self) -> impl Iterator<Item = &Entry<F>> {
        self.entries.iter().filter(|e| e.is_reference())
    }

    fn waiting(&self) -> impl Iterator<Item = &Entry<F>> {
        self.entries.iter().filter(|e| e.frame.is_some())
    }

    fn output(&mut self, frame: F, order_count: i32) {
        if std::mem::take(&mut self.is_rebased) {
            let next = self.last_output.map_or(0, |last| last.saturating_add(1));
            self.base = next.saturating_sub(order_count);
        }
        let order_count = order_count.saturating_add(self.base);
        self.last_output = Some(order_count);
        self.ready.push_back(Output { frame, order_count });
    }

    /// Outputs the first of the frames that wait, and returns whether there was one.
    fn bump(&mut self) -> bool {
        let waiting = self.entries.iter_mut().filter(|e| e.frame.is_some());
        let Some(entry) = waiting.min_by_key(|e| e.order_count()) else {
            return false;
        };
        let order_count = entry.order_count();
        if let Some(frame) = entry.frame.take() {
            self.output(frame, order_count);
        }
        self.drop_unused();
        true
    }

    /// Removes the pictures that are kept for nothing.
    fn drop_unused(&mut self) {
        self.entries
            .retain(|e| e.frame.is_some() || e.is_reference());
    }

    /// Empties the buffer. The frames that wait are output, or thrown away with `discard`.
    fn clear(&mut self, discard: bool) {
        for entry in &mut self.entries {
            entry.marking = Marking::Unused;
        }
        if discard {
            self.entries.clear();
        }
        self.drop_unused();
        while self.bump() {}
    }

    /// Order counts start at a random access point.
    fn restart_count(&mut self) {
        self.base = 0;
        self.is_rebased = false;
        self.last_output = None;
    }

    /// The first surface that no reference picture is in.
    fn free_surface(&self) -> usize {
        let is_free = |&surface: &usize| {
            self.references()
                .all(|e| e.samples != Samples::Surface(surface))
        };
        // One of the first numbers is free, as there are more than pictures.
        let numbers = self.entries.len();
        (0..numbers).find(is_free).unwrap_or(numbers)
    }
}

/// The reference pictures of a list, by their positions in the `references` of a plan.
pub type List = Vec<u8>;

// ── H.264 ───────────────────────────────────────────────────────────────────

/// A picture that another one can refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct H264Reference {
    pub surface: usize,
    pub is_long_term: bool,
    /// `LongTermFrameIdx` of a long-term picture, and `frame_num` of any other.
    pub number: u32,
    pub order_counts: [i32; 2],
}

/// How to decode an H.264 picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct H264Plan {
    /// How many surfaces the sequence needs.
    pub surfaces: usize,
    /// The one to decode into.
    pub surface: usize,
    /// `TopFieldOrderCnt` and `BottomFieldOrderCnt`.
    pub order_counts: [i32; 2],
    /// Every decoded reference picture: short-term ones from the latest on, then long-term
    /// ones.
    pub references: Vec<H264Reference>,
    /// `RefPicList0` and `RefPicList1` of each slice.
    pub lists: Vec<[List; 2]>,
}

/// What order counts (§8.2.1) and gaps (§8.2.5.2) depend on.
#[derive(Debug, Clone, Copy, Default)]
struct Counters {
    /// `prevPicOrderCntMsb` and `prevPicOrderCntLsb`.
    msb: i32,
    lsb: i32,
    /// `frame_num` and `FrameNumOffset` of the last picture.
    frame_num: u32,
    frame_num_offset: i32,
    /// `PrevRefFrameNum`.
    reference_frame_num: u32,
}

impl Counters {
    /// Goes on to the next picture, and returns its order counts.
    fn advance(
        &mut self,
        sps: &h264::Sps,
        header: &h264::SliceHeader,
        is_reference: bool,
    ) -> [i32; 2] {
        let deltas = header.order_count_deltas;
        if self.frame_num > header.frame_num {
            let max = 1 << sps.frame_num_bits;
            self.frame_num_offset = self.frame_num_offset.wrapping_add(max);
        }
        self.frame_num = header.frame_num;
        let frame_num = self.frame_num_offset.wrapping_add(header.frame_num as i32);

        match &sps.order_count {
            h264::OrderCountCoding::Lsb { bits } => {
                let (lsb, max) = (header.order_count_lsb as i32, 1i32 << bits);
                let msb = next_msb((self.msb, self.lsb), lsb, max);
                if is_reference {
                    (self.msb, self.lsb) = (msb, lsb);
                }
                let top = msb.wrapping_add(lsb);
                [top, top.wrapping_add(deltas[0])]
            }
            h264::OrderCountCoding::Cycle {
                offset_for_non_ref_pic,
                offset_for_top_to_bottom_field,
                offsets,
                ..
            } => {
                let sum = |offsets: &[i32]| offsets.iter().fold(0i32, |s, &o| s.wrapping_add(o));
                let mut frames = if offsets.is_empty() { 0 } else { frame_num };
                if !is_reference && frames > 0 {
                    frames -= 1;
                }
                let mut top = 0;
                if frames > 0 {
                    // At most 255 offsets.
                    let length = offsets.len() as i32;
                    let (cycles, last) = ((frames - 1) / length, (frames - 1) % length);
                    top = cycles
                        .wrapping_mul(sum(offsets))
                        .wrapping_add(sum(&offsets[..=last as usize]));
                }
                if !is_reference {
                    top = top.wrapping_add(*offset_for_non_ref_pic);
                }
                top = top.wrapping_add(deltas[0]);
                let bottom = top
                    .wrapping_add(*offset_for_top_to_bottom_field)
                    .wrapping_add(deltas[1]);
                [top, bottom]
            }
            h264::OrderCountCoding::FrameNum => {
                let count = frame_num.wrapping_mul(2);
                [count.wrapping_sub(i32::from(!is_reference)); 2]
            }
        }
    }
}

/// The high part of an order count whose low part is `lsb`, modulo `max`: the one that puts it
/// closest to the count before (H.264 §8.2.1.1, H.265 §8.3.1).
fn next_msb((previous_msb, previous_lsb): (i32, i32), lsb: i32, max: i32) -> i32 {
    if lsb < previous_lsb && previous_lsb - lsb >= max / 2 {
        previous_msb.wrapping_add(max)
    } else if lsb > previous_lsb && lsb - previous_lsb > max / 2 {
        previous_msb.wrapping_sub(max)
    } else {
        previous_msb
    }
}

/// How many frames the buffer holds: `MaxDpbFrames` (§A.3.1), or fewer if the stream says so.
fn frame_buffers(sps: &h264::Sps) -> usize {
    // Level 1b, of the profiles that have no number of its own for it.
    let is_1b = sps.level_idc == 11
        && sps.constraint_flags & 0x10 != 0
        && matches!(sps.profile_idc, 66 | 77 | 88);
    // `MaxDpbMbs` (Table A-1).
    let macroblocks = match sps.level_idc {
        9 | 10 => 396,
        11 if is_1b => 396,
        11 => 900,
        12 | 13 | 20 => 2376,
        21 => 4752,
        22 | 30 => 8100,
        31 => 18000,
        32 => 20480,
        40 | 41 => 32768,
        42 => 34816,
        50 => 110_400,
        51 | 52 => 184_320,
        // Also of levels that are not known.
        _ => 696_320,
    };
    let of_level = (macroblocks / (sps.width_in_mbs * sps.height_in_mbs)).min(16);
    let stated = sps.reordering.map_or(16, |r| r.max_dec_frame_buffering);
    // A stream that keeps more reference frames than its level has room for still decodes.
    (of_level.min(stated) as usize).max(sps.max_num_ref_frames.max(1).into())
}

/// How many frames can come before a frame in decoding order and after it in output order.
fn reordered_frames(sps: &h264::Sps) -> usize {
    if sps.order_count == h264::OrderCountCoding::FrameNum {
        return 0;
    }
    match sps.reordering {
        Some(reordering) => reordering.max_num_reorder_frames as usize,
        // Intra profiles.
        None if sps.constraint_flags & 0x10 != 0 && sps.profile_idc == 100 => 0,
        None => usize::MAX,
    }
}

/// The numbers from `next` up to `frame_num` that a gap leaves out: the last ones, as many as
/// the stream keeps. Those before them would only leave the buffer again.
fn numbers_left_out(sps: &h264::Sps, next: u32, frame_num: u32) -> impl Iterator<Item = u32> {
    let max = 1 << sps.frame_num_bits;
    let missing = (frame_num + max - next) % max;
    let kept = missing.min(sps.max_num_ref_frames.max(1).into());
    (1..=kept)
        .rev()
        .map(move |back| (frame_num + max - back) % max)
}

/// What is known of a picture between `begin` and `finish`.
#[derive(Debug)]
struct H264Current {
    samples: Samples,
    is_reference: bool,
    frame_num: u32,
    order_counts: [i32; 2],
    marking: h264::Marking,
}

/// What to do with a picture.
enum Step<P> {
    Decode(P),
    /// It refers to pictures from before the start of decoding.
    Drop,
    /// It refers to pictures from before a cut in the stream.
    Cut,
}

/// The decoded picture buffer of an H.264 stream without field pictures.
#[derive(Debug)]
pub struct H264Buffer<F> {
    state: State,
    pictures: Pictures<F>,
    /// The active one.
    sps: Option<h264::Sps>,
    counters: Counters,
    /// The order count of the recovery point that decoding started on. A picture before it in
    /// output order can refer to ones that were never decoded.
    start: Option<i32>,
    /// Whether decoding started there because the stream is cut, which nothing has told the
    /// caller.
    is_cut: bool,
    current: Option<H264Current>,
}

impl<F> H264Buffer<F> {
    pub fn new() -> Self {
        Self {
            state: State::Waiting,
            pictures: Pictures::new(),
            sps: None,
            counters: Counters::default(),
            start: None,
            is_cut: false,
            current: None,
        }
    }

    /// Whether everything up to a random access point is dropped.
    pub fn is_waiting(&self) -> bool {
        self.state == State::Waiting
    }

    /// The next frame that is due.
    pub fn next_output(&mut self) -> Option<Output<F>> {
        self.pictures.ready.pop_front()
    }

    /// Ends the sequence: what waits is due now, and decoding goes on from the next random
    /// access point.
    pub fn flush(&mut self) {
        self.pictures.clear(false);
        self.current = None;
        self.state = State::Waiting;
    }

    /// Reports a picture that `begin` was not given, or that did not decode.
    pub fn lose(&mut self, is_reference: bool) {
        self.current = None;
        if is_reference {
            self.flush();
        }
    }

    /// Prepares the decoding of `picture`. `None` means that it is dropped, because decoding
    /// started after what it refers to.
    ///
    /// The buffer is ready for the next picture after an error too.
    pub fn begin(&mut self, picture: &h264::Picture<'_>) -> PResult<Option<H264Plan>> {
        self.current = None;
        match self.try_begin(picture) {
            Ok(Step::Decode(plan)) => Ok(Some(plan)),
            Ok(Step::Drop) => Ok(None),
            // Those from the recovery point on do not refer to it.
            Ok(Step::Cut) => Err(ParseError(
                "an H.264 picture that refers to others from before a cut in the stream",
            )),
            Err(error) => {
                self.lose(picture.is_reference);
                Err(error)
            }
        }
    }

    fn try_begin(&mut self, picture: &h264::Picture<'_>) -> PResult<Step<H264Plan>> {
        let (sps, header) = (&picture.sps, picture.header());
        if let h264::Marking::Idr {
            no_output_of_prior_pics,
            ..
        } = header.marking
        {
            self.pictures.clear(no_output_of_prior_pics);
            self.start_at(picture, false);
        } else if self.state == State::Waiting {
            if !picture.is_random_access_point {
                return Ok(Step::Drop);
            }
            self.start_at(picture, false);
        } else {
            self.follow(picture)?;
        }

        let is_start = self.start == Some(i32::MIN);
        let order_counts = self.counters.advance(sps, header, picture.is_reference);
        let order_count = order_counts[0].min(order_counts[1]);
        let mut current = H264Current {
            samples: Samples::NotDecoded,
            is_reference: picture.is_reference,
            frame_num: header.frame_num,
            order_counts,
            marking: header.marking.clone(),
        };
        if is_start {
            self.start = Some(order_count);
        } else if self.start.is_some_and(|start| order_count < start) {
            if current.is_reference {
                self.store(current, None)?;
            }
            return Ok(if self.is_cut { Step::Cut } else { Step::Drop });
        }

        let has_number =
            |e: &Entry<F>| e.marking == Marking::ShortTerm && e.frame_num == header.frame_num;
        if picture.is_reference && self.pictures.entries.iter().any(has_number) {
            return Err(ParseError(
                "an H.264 reference picture with the number of another one",
            ));
        }

        let positions = self.reference_positions();
        let references: Vec<_> = positions
            .iter()
            .filter_map(|&i| self.reference(i))
            .collect();
        let slices = picture.slices.iter();
        let lists = slices.map(|slice| self.lists(sps, &slice.header, order_count, &positions));
        let lists = lists.collect::<PResult<_>>()?;
        let surface = self.pictures.free_surface();
        current.samples = Samples::Surface(surface);
        self.current = Some(current);
        Ok(Step::Decode(H264Plan {
            surfaces: usize::from(sps.max_num_ref_frames.max(1)) + 1,
            surface,
            order_counts,
            references,
            lists,
        }))
    }

    /// Decoding starts at `picture`, with nothing before it.
    fn start_at(&mut self, picture: &h264::Picture<'_>, is_cut: bool) {
        let frame_num = picture.header().frame_num;
        self.state = State::Running;
        self.sps = Some(picture.sps.clone());
        self.pictures.restart_count();
        self.counters = Counters {
            frame_num,
            reference_frame_num: frame_num,
            ..Counters::default()
        };
        // The order count comes later.
        self.start = (!picture.is_idr()).then_some(i32::MIN);
        self.is_cut = is_cut;
    }

    /// Goes on to `picture`, which is no IDR picture, from the one before.
    fn follow(&mut self, picture: &h264::Picture<'_>) -> PResult<()> {
        let (sps, frame_num) = (&picture.sps, picture.header().frame_num);
        let is_other = self.sps.as_ref() != Some(sps);
        // The number of a reference frame is one more than that of the last one.
        let previous = self.counters.reference_frame_num;
        let max = 1 << sps.frame_num_bits;
        let next = (previous + 1) % max;
        let is_gap = ![previous, next].contains(&frame_num);
        if !is_other && !is_gap {
            return Ok(());
        }
        if !is_other && sps.gaps_in_frame_num_allowed {
            return self.fill_gap(sps, next, frame_num);
        }
        if !picture.is_random_access_point {
            // Also after a picture that nothing refers to.
            self.flush();
            return Err(ParseError(if is_other {
                "H.264 parameters that change within a sequence"
            } else {
                "pictures are missing before an H.264 picture"
            }));
        }
        // Pictures are lost, or two streams were joined.
        self.pictures.clear(false);
        self.start_at(picture, true);
        Ok(())
    }

    /// Adds the "non-existing" frames from the number `next` up to `frame_num` (§8.2.5.2).
    fn fill_gap(&mut self, sps: &h264::Sps, next: u32, frame_num: u32) -> PResult<()> {
        let (msb, lsb) = (self.counters.msb, self.counters.lsb);
        for number in numbers_left_out(sps, next, frame_num) {
            let header = h264::SliceHeader::of_frame_left_out(number);
            let order_counts = self.counters.advance(sps, &header, true);
            let left_out = H264Current {
                samples: Samples::LeftOut,
                is_reference: true,
                frame_num: header.frame_num,
                order_counts,
                marking: header.marking,
            };
            self.store(left_out, None)?;
        }
        // Order counts of type 0 go on from the last picture that is there (§8.2.1.1).
        (self.counters.msb, self.counters.lsb) = (msb, lsb);
        Ok(())
    }

    /// What a decoder has to know of the reference picture at `position`, if that was decoded.
    fn reference(&self, position: usize) -> Option<H264Reference> {
        let entry = &self.pictures.entries[position];
        let Samples::Surface(surface) = entry.samples else {
            return None;
        };
        let (is_long_term, number) = match entry.marking {
            Marking::LongTerm(index) => (true, index),
            _ => (false, entry.frame_num),
        };
        Some(H264Reference {
            surface,
            is_long_term,
            number,
            order_counts: entry.order_counts,
        })
    }

    /// Where the reference pictures are: short-term ones from the highest `PicNum` down, then
    /// long-term ones from the lowest index up.
    fn reference_positions(&self) -> Vec<usize> {
        let entries = &self.pictures.entries;
        let mut positions: Vec<_> = (0..entries.len())
            .filter(|&i| entries[i].is_reference())
            .collect();
        positions.sort_by_key(|&i| match entries[i].marking {
            Marking::LongTerm(index) => (1, i64::from(index)),
            _ => (0, -self.pic_num(&entries[i])),
        });
        positions
    }

    /// `PicNum` of a short-term picture (§8.2.4.1), as the current picture sees it.
    fn pic_num(&self, entry: &Entry<F>) -> i64 {
        let max = self
            .sps
            .as_ref()
            .map_or(0, |sps| 1i64 << sps.frame_num_bits);
        let is_before_wrap = entry.frame_num > self.counters.frame_num;
        i64::from(entry.frame_num) - if is_before_wrap { max } else { 0 }
    }

    /// `RefPicList0` and `RefPicList1` of a slice (§8.2.4). `positions` are those of the
    /// reference pictures.
    fn lists(
        &self,
        sps: &h264::Sps,
        header: &h264::SliceHeader,
        order_count: i32,
        positions: &[usize],
    ) -> PResult<[List; 2]> {
        let entries = &self.pictures.entries;
        let (short, long): (Vec<_>, Vec<_>) = positions
            .iter()
            .partition(|&&i| entries[i].marking == Marking::ShortTerm);
        let mut initial = [Vec::new(), Vec::new()];
        match header.kind {
            h264::SliceKind::B => {
                let count = |i: &usize| entries[*i].order_count();
                // A frame of a gap has no order count of type 0.
                let is_lsb = matches!(sps.order_count, h264::OrderCountCoding::Lsb { .. });
                let has_count = |i: &usize| !(is_lsb && entries[*i].samples == Samples::LeftOut);
                let (mut before, mut after): (Vec<usize>, Vec<usize>) = short
                    .into_iter()
                    .filter(has_count)
                    .partition(|i| count(i) < order_count);
                before.sort_by_key(|i| Reverse(count(i)));
                after.sort_by_key(count);
                initial = [
                    [&before[..], &after, &long].concat(),
                    [&after[..], &before, &long].concat(),
                ];
                if initial[1].len() > 1 && initial[0] == initial[1] {
                    initial[1].swap(0, 1);
                }
            }
            h264::SliceKind::P => initial[0] = [short, long].concat(),
            _ => return Ok([List::new(), List::new()]),
        }

        let mut lists = [List::new(), List::new()];
        for (which, initial) in initial.into_iter().enumerate() {
            let count = header.ref_counts[which] as usize;
            let modifications = &header.list_modifications[which];
            for entry in self.modify(sps, initial, count, modifications)? {
                let position = entry.ok_or(ParseError(
                    "an H.264 picture refers to one that is not there",
                ))?;
                match entries[position].samples {
                    Samples::Surface(_) => {}
                    // The stream is legal if it does not predict from that frame (§8.2.5.2), but
                    // this cannot tell, nor whether the frame was lost.
                    Samples::LeftOut => {
                        return Err(OutOfScope(
                            "an H.264 picture that lists a frame that the stream left out",
                        ));
                    }
                    Samples::NotDecoded => {
                        return Err(ParseError(
                            "an H.264 picture refers to one from before the start of decoding",
                        ));
                    }
                }
                // The position among those that were decoded, at most 16.
                let decoded = positions
                    .iter()
                    .take_while(|&&p| p != position)
                    .filter(|&&p| matches!(entries[p].samples, Samples::Surface(_)));
                lists[which].push(decoded.count() as u8);
            }
        }
        Ok(lists)
    }

    /// Changes an initial list as a slice says (§8.2.4.3), and gives it `count` entries.
    fn modify(
        &self,
        sps: &h264::Sps,
        initial: Vec<usize>,
        count: usize,
        modifications: &[h264::ListModification],
    ) -> PResult<Vec<Option<usize>>> {
        use h264::ListModification::{Add, LongTerm, Subtract};
        let entries = &self.pictures.entries;
        let max = 1i64 << sps.frame_num_bits;
        let current = i64::from(self.counters.frame_num);
        let mut list: Vec<_> = initial.into_iter().map(Some).collect();
        list.resize(count, None);

        let mut predicted = current;
        for (at, modification) in modifications.iter().take(count).enumerate() {
            let found = match *modification {
                LongTerm(number) => entries
                    .iter()
                    .position(|e| e.marking == Marking::LongTerm(number)),
                Subtract(difference) | Add(difference) => {
                    if i64::from(difference) > max {
                        return Err(ParseError("H.264 list modification out of range"));
                    }
                    let is_add = matches!(modification, Add(_));
                    let difference = i64::from(difference) * if is_add { 1 } else { -1 };
                    predicted = (predicted + difference).rem_euclid(max);
                    let number = predicted - if predicted > current { max } else { 0 };
                    entries
                        .iter()
                        .position(|e| e.marking == Marking::ShortTerm && self.pic_num(e) == number)
                }
            };
            let found = found.ok_or(ParseError(
                "an H.264 picture names a reference that is not there",
            ))?;
            // It moves to `at` from further back, or pushes the last one out.
            let from = list[at..].iter().position(|&entry| entry == Some(found));
            let from = from.map_or(count - 1, |offset| at + offset);
            list[at..=from].rotate_right(1);
            list[at] = Some(found);
        }
        Ok(list)
    }

    /// Takes the frame of the picture that `begin` prepared.
    ///
    /// The buffer is ready for the next picture after an error too.
    pub fn finish(&mut self, frame: F) -> PResult<()> {
        let Some(current) = self.current.take() else {
            return Ok(());
        };
        let result = self.store(current, Some(frame));
        if result.is_err() {
            self.flush();
        }
        result
    }

    /// Marks the reference pictures (§8.2.5), and puts the current one in the buffer
    /// (§C.4.4 and §C.4.5).
    fn store(&mut self, current: H264Current, frame: Option<F>) -> PResult<()> {
        let Some(sps) = &self.sps else {
            return Ok(());
        };
        let most = usize::from(sps.max_num_ref_frames.max(1));
        let (capacity, reordered) = (frame_buffers(sps), reordered_frames(sps));

        let mut entry = Entry {
            marking: Marking::Unused,
            samples: current.samples,
            frame_num: current.frame_num,
            order_counts: current.order_counts,
            frame,
            latency: 0,
        };
        if current.is_reference {
            entry.marking = Marking::ShortTerm;
            self.counters.reference_frame_num = current.frame_num;
        }
        match current.marking {
            h264::Marking::None => {}
            h264::Marking::Idr {
                long_term_reference,
                ..
            } => {
                if long_term_reference {
                    entry.marking = Marking::LongTerm(0);
                }
            }
            h264::Marking::SlidingWindow => {
                if self.pictures.references().count() >= most {
                    self.slide()?;
                }
            }
            h264::Marking::Adaptive(operations) => {
                for operation in operations {
                    self.mark(operation, &mut entry);
                }
            }
        }
        self.pictures.drop_unused();
        if self.pictures.references().count() + usize::from(entry.is_reference()) > most {
            return Err(ParseError(
                "an H.264 stream with more reference pictures than it states",
            ));
        }
        self.insert(entry, capacity, reordered);
        Ok(())
    }

    /// Forgets the short-term picture with the lowest number (§8.2.5.3).
    fn slide(&mut self) -> PResult<()> {
        let positions = self.reference_positions();
        let entries = &mut self.pictures.entries;
        let last = positions
            .into_iter()
            .rfind(|&i| entries[i].marking == Marking::ShortTerm)
            .ok_or(ParseError("an H.264 reference picture without room for it"))?;
        entries[last].marking = Marking::Unused;
        Ok(())
    }

    /// Does one `memory_management_control_operation` (§8.2.5.4) of the picture `current`.
    ///
    /// One that names a picture that is not there does nothing. That happens after a recovery
    /// point, where a stream forgets the pictures before it.
    fn mark(&mut self, operation: h264::MarkingOperation, current: &mut Entry<F>) {
        use h264::MarkingOperation as Operation;
        // `picNumX`.
        let number = |back: u32| i64::from(current.frame_num) - i64::from(back);
        match operation {
            Operation::ForgetShortTerm(back) => {
                if let Some(position) = self.short_term(number(back)) {
                    self.pictures.entries[position].marking = Marking::Unused;
                }
            }
            Operation::ForgetLongTerm(index) => self.forget_long_term(|i| i == index),
            Operation::MakeLongTerm { back, frame_index } => {
                self.forget_long_term(|i| i == frame_index);
                if let Some(position) = self.short_term(number(back)) {
                    self.pictures.entries[position].marking = Marking::LongTerm(frame_index);
                }
            }
            Operation::LimitLongTerm(count) => self.forget_long_term(|i| i >= count),
            Operation::ForgetAll => {
                // As at an IDR picture, the frames before this one come out first.
                self.pictures.clear(false);
                self.pictures.is_rebased = true;
                self.start = None;
                let first = current.order_count();
                current.order_counts = current.order_counts.map(|c| c.wrapping_sub(first));
                current.frame_num = 0;
                self.counters = Counters {
                    lsb: current.order_counts[0],
                    ..Counters::default()
                };
            }
            Operation::CurrentIsLongTerm { frame_index } => {
                self.forget_long_term(|i| i == frame_index);
                current.marking = Marking::LongTerm(frame_index);
            }
        }
    }

    fn short_term(&self, number: i64) -> Option<usize> {
        let mut entries = self.pictures.entries.iter();
        entries.position(|e| e.marking == Marking::ShortTerm && self.pic_num(e) == number)
    }

    fn forget_long_term(&mut self, is_forgotten: impl Fn(u32) -> bool) {
        for entry in &mut self.pictures.entries {
            if matches!(entry.marking, Marking::LongTerm(index) if is_forgotten(index)) {
                entry.marking = Marking::Unused;
            }
        }
    }

    /// Puts a picture in the buffer, and outputs frames until there is room (§C.4.5.3).
    ///
    /// A stream can state how many frames wait at most. More than that are output at once,
    /// as this cannot change the order.
    fn insert(&mut self, mut entry: Entry<F>, capacity: usize, reordered: usize) {
        let pictures = &mut self.pictures;
        while pictures.entries.len() >= capacity {
            let first = pictures.waiting().map(Entry::order_count).min();
            let is_first = first.is_none_or(|first| entry.order_count() < first);
            if !entry.is_reference() && is_first {
                // Without a place in the buffer.
                if let Some(frame) = entry.frame.take() {
                    pictures.output(frame, entry.order_count());
                }
                return;
            }
            if !pictures.bump() {
                break;
            }
        }
        pictures.entries.push(entry);
        pictures.drop_unused();
        while pictures.waiting().count() > reordered {
            pictures.bump();
        }
    }
}

// ── HEVC ────────────────────────────────────────────────────────────────────

/// What a reference picture is to the picture that decodes (H.265 §8.3.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// In `RefPicSetStCurrBefore`.
    Before,
    /// In `RefPicSetStCurrAfter`.
    After,
    /// In `RefPicSetLtCurr`.
    LongTerm,
    /// For later pictures only.
    Later,
}

/// A picture that another one can refer to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HevcReference {
    pub surface: usize,
    pub order_count: i32,
    pub is_long_term: bool,
    pub role: Role,
}

/// How to decode an HEVC picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HevcPlan {
    /// How many surfaces the sequence needs.
    pub surfaces: usize,
    /// The one to decode into.
    pub surface: usize,
    /// `PicOrderCntVal`.
    pub order_count: i32,
    /// At most 15.
    pub references: Vec<HevcReference>,
    /// `RefPicList0` and `RefPicList1` of each slice segment.
    pub lists: Vec<[List; 2]>,
}

impl HevcPlan {
    /// For a picture that refers to no other, by itself.
    pub fn still(slices: usize) -> Self {
        Self {
            surfaces: 1,
            surface: 0,
            order_count: 0,
            references: Vec::new(),
            lists: vec![[List::new(), List::new()]; slices],
        }
    }
}

/// What is known of a picture between `begin` and `finish`.
#[derive(Debug)]
struct HevcCurrent {
    surface: usize,
    order_count: i32,
    is_output: bool,
}

/// The decoded picture buffer of an HEVC stream.
#[derive(Debug)]
pub struct HevcBuffer<F> {
    state: State,
    pictures: Pictures<F>,
    /// The active one.
    sps: Option<hevc::Sps>,
    /// The order count of `prevTid0Pic`.
    previous: i32,
    /// Whether RASL pictures refer to pictures from before the start of decoding:
    /// `NoRaslOutputFlag` of the last random access point.
    drops_rasl: bool,
    /// As in [`H264Buffer`].
    is_cut: bool,
    /// Whether the last picture ended its sequence.
    is_at_end: bool,
    current: Option<HevcCurrent>,
}

impl<F> HevcBuffer<F> {
    pub fn new() -> Self {
        Self {
            state: State::Waiting,
            pictures: Pictures::new(),
            sps: None,
            previous: 0,
            drops_rasl: false,
            is_cut: false,
            is_at_end: false,
            current: None,
        }
    }

    /// Whether everything up to a random access point is dropped.
    pub fn is_waiting(&self) -> bool {
        self.state == State::Waiting
    }

    /// The next frame that is due.
    pub fn next_output(&mut self) -> Option<Output<F>> {
        self.pictures.ready.pop_front()
    }

    /// Ends the sequence: what waits is due now, and decoding goes on from the next random
    /// access point.
    pub fn flush(&mut self) {
        self.pictures.clear(false);
        self.current = None;
        self.state = State::Waiting;
        self.is_at_end = false;
    }

    /// Takes note of a NAL unit that ends the sequence.
    pub fn end_sequence(&mut self) {
        self.is_at_end = true;
    }

    /// Reports a picture that `begin` was not given, or that did not decode.
    pub fn lose(&mut self, is_reference: bool) {
        self.current = None;
        if is_reference {
            self.flush();
        }
    }

    /// Prepares the decoding of `picture`. `None` means that it is dropped, because decoding
    /// started after what it refers to.
    ///
    /// The buffer is ready for the next picture after an error too.
    pub fn begin(&mut self, picture: &hevc::Picture<'_>) -> PResult<Option<HevcPlan>> {
        self.current = None;
        match self.try_begin(picture) {
            Ok(Step::Decode(plan)) => Ok(Some(plan)),
            Ok(Step::Drop) => Ok(None),
            Ok(Step::Cut) => Err(ParseError(
                "an HEVC picture that refers to others from before a cut in the stream",
            )),
            Err(error) => {
                self.lose(picture.is_needed());
                Err(error)
            }
        }
    }

    fn try_begin(&mut self, picture: &hevc::Picture<'_>) -> PResult<Step<HevcPlan>> {
        let (sps, header) = (&picture.sps, picture.header());
        let max = 1i32 << sps.log2_max_pic_order_cnt_lsb;
        let lsb = header.order_count_lsb as i32;
        let is_irap = hevc::is_irap(picture.nal_type);
        let is_at_end = std::mem::take(&mut self.is_at_end);

        // Whether a sequence starts here: `NoRaslOutputFlag`.
        let mut starts = is_irap && (!picture.is_cra() || is_at_end);
        let mut is_cut = false;
        if self.state == State::Waiting {
            if !is_irap {
                return Ok(Step::Drop);
            }
            starts = true;
        } else if starts {
            // `NoOutputOfPriorPicsFlag` (§C.5.2.2).
            let discard = picture.is_cra() || header.no_output_of_prior_pics;
            self.pictures.clear(discard);
        } else {
            let previous = (self.previous & !(max - 1), self.previous & (max - 1));
            let order_count = next_msb(previous, lsb, max).wrapping_add(lsb);
            let mut entries = self.pictures.entries.iter();
            let is_repeated = entries.any(|e| e.order_count() == order_count);
            let is_other = is_at_end || self.sps.as_ref() != Some(sps);
            if is_other || is_repeated {
                if !is_irap {
                    self.flush();
                    return Err(ParseError(if is_other {
                        "an HEVC sequence that does not start at a random access point"
                    } else {
                        "two HEVC pictures with the same order count"
                    }));
                }
                // Two streams were joined.
                self.pictures.clear(false);
                (starts, is_cut) = (true, true);
            }
        }
        if starts {
            self.state = State::Running;
            self.sps = Some(sps.clone());
            self.pictures.restart_count();
            self.previous = 0;
            self.is_cut = is_cut;
        }
        if is_irap {
            self.drops_rasl = starts && !hevc::is_idr(picture.nal_type);
        } else if !picture.is_leading() {
            // One that comes later belongs to a random access point that is missing.
            self.drops_rasl = false;
        } else if picture.is_rasl() && self.drops_rasl {
            return Ok(if self.is_cut { Step::Cut } else { Step::Drop });
        }

        let msb = if starts {
            0
        } else {
            let previous = (self.previous & !(max - 1), self.previous & (max - 1));
            next_msb(previous, lsb, max)
        };
        let order_count = msb.wrapping_add(lsb);
        if picture.is_order_anchor() {
            self.previous = order_count;
        }

        let roles = self.reference_roles(picture, order_count, max)?;
        self.pictures.drop_unused();
        let most = usize::from(sps.sps_max_dec_pic_buffering_minus1);
        // `finish` output those that wait for too long or for too many.
        while self.pictures.entries.len() > most && self.pictures.bump() {}
        if self.pictures.entries.len() > most {
            return Err(ParseError(
                "an HEVC stream with more reference pictures than it states",
            ));
        }

        // Pictures that wait for output only are left out, as `roles` is about references.
        let references: Vec<_> = self
            .pictures
            .references()
            .filter_map(|entry| {
                let Samples::Surface(surface) = entry.samples else {
                    return None;
                };
                let order_count = entry.order_count();
                let role = roles.iter().find(|(count, _)| *count == order_count);
                Some(HevcReference {
                    surface,
                    order_count,
                    is_long_term: matches!(entry.marking, Marking::LongTerm(_)),
                    role: role.map_or(Role::Later, |&(_, role)| role),
                })
            })
            .collect();
        let lists = picture
            .slices
            .iter()
            .map(|slice| hevc_lists(&slice.header, &references, &roles))
            .collect::<PResult<_>>()?;
        let surface = self.pictures.free_surface();
        self.current = Some(HevcCurrent {
            surface,
            order_count,
            is_output: header.is_output,
        });
        Ok(Step::Decode(HevcPlan {
            surfaces: most + 1,
            surface,
            order_count,
            references,
            lists,
        }))
    }

    /// Marks the pictures that `picture` or later ones refer to (§8.3.2). Returns the order
    /// counts of those that `picture` does, in the order of the reference picture sets.
    fn reference_roles(
        &mut self,
        picture: &hevc::Picture<'_>,
        order_count: i32,
        max: i32,
    ) -> PResult<Vec<(i32, Role)>> {
        let header = picture.header();
        let entries = &mut self.pictures.entries;
        let mut markings = vec![Marking::Unused; entries.len()];
        let mut roles = Vec::new();
        let mut is_missing = false;

        // Long-term ones first: a picture that was one never becomes a short-term one again.
        for reference in &header.long_term {
            let lsb = reference.order_count_lsb as i32;
            let position = match reference.msb_cycle {
                Some(cycle) => {
                    let cycles = (cycle as i32).wrapping_mul(max);
                    let count = (order_count & !(max - 1))
                        .wrapping_sub(cycles)
                        .wrapping_add(lsb);
                    let is_it = |e: &Entry<F>| e.is_reference() && e.order_count() == count;
                    entries.iter().position(is_it)
                }
                None => entries
                    .iter()
                    .position(|e| e.is_reference() && e.order_count() & (max - 1) == lsb),
            };
            if let Some(position) = position {
                markings[position] = Marking::LongTerm(0);
                if reference.is_used {
                    roles.push((entries[position].order_count(), Role::LongTerm));
                }
            }
            is_missing |= reference.is_used && position.is_none();
        }
        let long_term = std::mem::take(&mut roles);
        let sets = [
            (&header.short_term.before, Role::Before),
            (&header.short_term.after, Role::After),
        ];
        for (set, role) in sets {
            for reference in set {
                let count = order_count.wrapping_add(reference.delta);
                let position = entries
                    .iter()
                    .position(|e| e.marking == Marking::ShortTerm && e.order_count() == count);
                if let Some(position) = position {
                    if markings[position] == Marking::Unused {
                        markings[position] = Marking::ShortTerm;
                    }
                    if reference.is_used {
                        roles.push((count, role));
                    }
                }
                is_missing |= reference.is_used && position.is_none();
            }
        }
        roles.extend(long_term);

        for (entry, marking) in entries.iter_mut().zip(markings) {
            entry.marking = marking;
        }
        // Intra slices refer to none, whatever the set says.
        let mut slices = picture.slices.iter();
        if is_missing && slices.any(|s| s.header.slice_type != hevc::SLICE_I) {
            return Err(ParseError(
                "an HEVC picture refers to one that is not there",
            ));
        }
        Ok(roles)
    }

    /// Whether a frame has waited for as many pictures as it can.
    fn is_late(&self, sps: &hevc::Sps) -> bool {
        // `SpsMaxLatencyPictures`.
        let Some(increase) = sps.max_latency_increase_plus1.checked_sub(1) else {
            return false;
        };
        let most = u32::from(sps.max_num_reorder).saturating_add(increase);
        self.pictures.waiting().any(|e| e.latency >= most)
    }

    /// Takes the frame of the picture that `begin` prepared (§C.5.2.3).
    pub fn finish(&mut self, frame: F) {
        let (Some(current), Some(sps)) = (self.current.take(), self.sps.take()) else {
            return;
        };
        if current.is_output {
            for entry in &mut self.pictures.entries {
                if entry.frame.is_some() && entry.order_count() > current.order_count {
                    entry.latency += 1;
                }
            }
        }
        self.pictures.entries.push(Entry {
            marking: Marking::ShortTerm,
            samples: Samples::Surface(current.surface),
            frame_num: 0,
            order_counts: [current.order_count; 2],
            frame: current.is_output.then_some(frame),
            latency: 0,
        });
        let reordered = usize::from(sps.max_num_reorder);
        while self.pictures.waiting().count() > reordered || self.is_late(&sps) {
            self.pictures.bump();
        }
        self.sps = Some(sps);
    }
}

/// `RefPicList0` and `RefPicList1` of a slice (H.265 §8.3.4).
fn hevc_lists(
    header: &hevc::SliceHeader,
    references: &[HevcReference],
    roles: &[(i32, Role)],
) -> PResult<[List; 2]> {
    let mut lists = [List::new(), List::new()];
    let orders = [
        [Role::Before, Role::After, Role::LongTerm],
        [Role::After, Role::Before, Role::LongTerm],
    ];
    for (which, order) in orders.into_iter().enumerate() {
        let count = usize::from(header.ref_counts[which]);
        if count == 0 {
            continue;
        }
        let candidates: Vec<i32> = order
            .into_iter()
            .flat_map(|wanted| roles.iter().filter(move |(_, role)| *role == wanted))
            .map(|&(order_count, _)| order_count)
            .collect();
        for i in 0..count {
            let entry = match &header.list_entries[which] {
                Some(entries) => entries.get(i).copied().map(usize::from),
                // The candidates repeat until the list is full.
                None => i.checked_rem(candidates.len()),
            };
            let position = entry
                .and_then(|entry| candidates.get(entry))
                .and_then(|count| references.iter().position(|r| r.order_count == *count));
            let position = position.ok_or(ParseError(
                "an HEVC slice refers to a picture that is not there",
            ))?;
            // At most 15 references.
            lists[which].push(position as u8);
        }
    }
    Ok(lists)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── H.264 ───────────────────────────────────────────────────────────────

    use h264::ListModification::{Add, LongTerm as LongTermNumber, Subtract};
    use h264::MarkingOperation as Operation;
    use h264::{OrderCountCoding, SliceHeader, SliceKind};

    const IDR: &[u8] = &[0x65];
    const REFERENCE: &[u8] = &[0x41];
    const UNUSED: &[u8] = &[0x01];

    /// 4 bits of `frame_num`, 6 of the order count, and `references`. Two frames are reordered
    /// in a buffer of four.
    fn avc_sps(references: u8) -> h264::Sps {
        let sps = h264::parse_sps(h264::tests::SPS_GOP).expect("reads");
        h264::Sps {
            max_num_ref_frames: references,
            ..sps
        }
    }

    fn coded(kind: SliceKind, frame_num: u32, lsb: u32, ref_counts: [u32; 2]) -> SliceHeader {
        SliceHeader {
            kind,
            order_count_lsb: lsb,
            ref_counts,
            ..SliceHeader::of_frame_left_out(frame_num)
        }
    }

    fn avc(sps: &h264::Sps, nal: &'static [u8], mut header: SliceHeader) -> h264::Picture<'static> {
        let is_reference = nal != UNUSED;
        if !is_reference {
            header.marking = h264::Marking::None;
        }
        if nal == IDR && !matches!(header.marking, h264::Marking::Idr { .. }) {
            header.marking = h264::Marking::Idr {
                no_output_of_prior_pics: false,
                long_term_reference: false,
            };
        }
        let pps = h264::parse_pps(h264::tests::PPS_PLAIN, sps).expect("reads");
        h264::Picture {
            sps: sps.clone(),
            pps,
            slices: vec![h264::Slice { nal, header }],
            is_reference,
            is_random_access_point: nal == IDR,
        }
    }

    /// Decodes `picture` into the frame `name`. Gives the plan, which never decodes over a
    /// picture that others refer to.
    fn send(
        buffer: &mut H264Buffer<u32>,
        picture: &h264::Picture<'_>,
        name: u32,
    ) -> PResult<Option<H264Plan>> {
        let plan = buffer.begin(picture)?;
        if let Some(plan) = &plan {
            assert!(plan.surface < plan.surfaces);
            assert!(plan.references.iter().all(|r| r.surface != plan.surface));
            assert_eq!(plan.lists.len(), picture.slices.len());
            buffer.finish(name)?;
        }
        Ok(plan)
    }

    fn drain(buffer: &mut H264Buffer<u32>) -> Vec<(u32, i32)> {
        std::iter::from_fn(|| buffer.next_output())
            .map(|output| (output.frame, output.order_count))
            .collect()
    }

    fn names(buffer: &mut H264Buffer<u32>) -> Vec<u32> {
        drain(buffer).into_iter().map(|(name, _)| name).collect()
    }

    /// The numbers of the pictures in a list.
    fn numbers(plan: &H264Plan, list: usize) -> Vec<u32> {
        let positions = plan.lists[0][list].iter();
        positions
            .map(|&at| plan.references[usize::from(at)].number)
            .collect()
    }

    use SliceKind::{B, I, P};

    #[test]
    fn order_counts_of_all_three_types() {
        /// `frame_num`, low bits, deltas, whether it is a reference, and both counts.
        type Row = (u32, u32, [i32; 2], bool, [i32; 2]);
        let check = |order_count: OrderCountCoding, rows: &[Row]| {
            let sps = h264::Sps {
                order_count,
                ..avc_sps(3)
            };
            let mut counters = Counters::default();
            for &(frame_num, lsb, deltas, is_reference, expected) in rows {
                let header = SliceHeader {
                    order_count_deltas: deltas,
                    ..coded(P, frame_num, lsb, [1, 0])
                };
                let counts = counters.advance(&sps, &header, is_reference);
                assert_eq!(counts, expected, "{frame_num} {lsb}");
            }
        };
        // 4 bits. Half of the range away is still ahead, and one more is behind.
        check(
            OrderCountCoding::Lsb { bits: 4 },
            &[
                (0, 0, [3, 0], true, [0, 3]),
                (1, 8, [0, 0], true, [8, 8]),
                (2, 0, [-1, 0], true, [16, 15]),
                (3, 9, [0, 0], false, [9, 9]),
                (3, 15, [0, 0], false, [15, 15]),
                (3, 8, [0, 0], true, [24, 24]),
                // Only reference pictures count for the next one.
                (4, 0, [0, 0], false, [32, 32]),
                (4, 7, [0, 0], true, [23, 23]),
                (5, 0, [0, 0], true, [16, 16]),
            ],
        );
        // A cycle of 4 and 6. The third reference picture is one whole cycle and 4.
        let cycle = |offsets| OrderCountCoding::Cycle {
            no_deltas: false,
            offset_for_non_ref_pic: -3,
            offset_for_top_to_bottom_field: 2,
            offsets,
        };
        check(
            cycle(vec![4, 6]),
            &[
                (0, 0, [0, 0], true, [0, 2]),
                (1, 0, [0, 0], true, [4, 6]),
                (2, 0, [0, 0], false, [1, 3]),
                (2, 0, [0, 0], true, [10, 12]),
                (3, 0, [100, 20], true, [114, 136]),
                (15, 0, [0, 0], true, [74, 76]),
                // `frame_num` wraps at 16.
                (0, 0, [0, 0], true, [80, 82]),
                (1, 0, [0, 0], false, [77, 79]),
            ],
        );
        check(cycle(vec![]), &[(5, 0, [1, 0], true, [1, 3])]);
        check(
            OrderCountCoding::FrameNum,
            &[
                (0, 0, [0, 0], true, [0, 0]),
                (1, 0, [0, 0], false, [1, 1]),
                (1, 0, [0, 0], true, [2, 2]),
                (15, 0, [0, 0], true, [30, 30]),
                (0, 0, [0, 0], false, [31, 31]),
                (0, 0, [0, 0], true, [32, 32]),
            ],
        );
    }

    /// An IDR picture and three P pictures, with the numbers 13 to 15 and 0.
    fn four_references(sps: &h264::Sps) -> H264Buffer<u32> {
        let mut buffer = H264Buffer::new();
        let start = avc(sps, IDR, coded(I, 0, 0, [0, 0]));
        send(&mut buffer, &start, 0).expect("decodes");
        for number in 1..=16 {
            let picture = avc(sps, REFERENCE, coded(P, number % 16, number * 2, [1, 0]));
            send(&mut buffer, &picture, number).expect("decodes");
        }
        buffer
    }

    #[test]
    fn the_window_slides_and_lists_go_back_in_decoding_order() {
        let sps = avc_sps(4);
        let mut buffer = four_references(&sps);
        let picture = avc(&sps, REFERENCE, coded(P, 1, 34, [4, 0]));
        let plan = send(&mut buffer, &picture, 17)
            .expect("decodes")
            .expect("a plan");
        // Over the wrap of `frame_num`.
        assert_eq!(numbers(&plan, 0), [0, 15, 14, 13]);
        assert_eq!(plan.surfaces, 5);
        assert_eq!(plan.references[1].order_counts, [30, 30]);
        // Number 13 left as the oldest one.
        let picture = avc(&sps, REFERENCE, coded(P, 2, 36, [4, 0]));
        let plan = send(&mut buffer, &picture, 18)
            .expect("decodes")
            .expect("a plan");
        assert_eq!(numbers(&plan, 0), [1, 0, 15, 14]);
    }

    #[test]
    fn a_list_is_changed_as_the_slice_says() {
        let sps = avc_sps(4);
        for (count, modifications, expected) in [
            (2, vec![], vec![0, 15]),
            // Relative to the current number 1, and then to the one before.
            (4, vec![Subtract(3), Add(1)], vec![14, 15, 0, 13]),
            // A picture from past the end of the list, and one twice.
            (2, vec![Subtract(4)], vec![13, 0]),
            (3, vec![Subtract(2), Subtract(16)], vec![15, 15, 0]),
            // Over the wrap, forward.
            (4, vec![Add(13)], vec![14, 0, 15, 13]),
        ] {
            let mut buffer = four_references(&sps);
            let mut header = coded(P, 1, 34, [count, 0]);
            header.list_modifications[0] = modifications.clone();
            let plan = send(&mut buffer, &avc(&sps, REFERENCE, header), 17);
            let plan = plan.expect("decodes").expect("a plan");
            assert_eq!(numbers(&plan, 0), expected, "{modifications:?}");
        }
        // Pictures that are not there, and a step past the largest number, to one that is.
        for modification in [Subtract(5), LongTermNumber(0), Add(31)] {
            let mut buffer = four_references(&sps);
            let mut header = coded(P, 1, 34, [2, 0]);
            header.list_modifications[0] = vec![modification];
            let error = send(&mut buffer, &avc(&sps, REFERENCE, header), 17);
            assert!(matches!(error, Err(ParseError(_))), "{error:?}");
        }
    }

    /// Pictures at 0, 8, 4, and 2, each a reference but the last. That is a hierarchy.
    #[test]
    fn b_pictures_list_by_output_order_and_come_out_in_it() {
        let sps = avc_sps(3);
        let mut buffer = H264Buffer::new();
        let mut plans = Vec::new();
        for (name, (nal, header)) in [
            (IDR, coded(I, 0, 0, [0, 0])),
            (REFERENCE, coded(P, 1, 16, [1, 0])),
            (REFERENCE, coded(B, 2, 8, [1, 1])),
            (UNUSED, coded(B, 3, 4, [3, 3])),
            (UNUSED, coded(B, 3, 12, [3, 3])),
            // After every reference, so that both lists would be the same.
            (UNUSED, coded(B, 3, 20, [3, 3])),
        ]
        .into_iter()
        .enumerate()
        {
            let plan = send(&mut buffer, &avc(&sps, nal, header), name as u32);
            plans.push(plan.expect("decodes").expect("a plan"));
        }
        let lists: Vec<_> = plans
            .iter()
            .map(|p| [numbers(p, 0), numbers(p, 1)])
            .collect();
        assert_eq!(lists[2], [vec![0], vec![1]]);
        assert_eq!(lists[3], [vec![0, 2, 1], vec![2, 1, 0]]);
        assert_eq!(lists[4], [vec![2, 0, 1], vec![1, 2, 0]]);
        assert_eq!(lists[5], [vec![1, 2, 0], vec![2, 1, 0]]);
        // Two frames wait at most.
        assert_eq!(drain(&mut buffer), [(0, 0), (3, 4), (2, 8), (4, 12)]);
        buffer.flush();
        assert_eq!(drain(&mut buffer), [(1, 16), (5, 20)]);
    }

    #[test]
    fn frames_wait_as_long_as_the_stream_can_reorder_them() {
        let stated = |frames, buffering| {
            Some(h264::Reordering {
                max_num_reorder_frames: frames,
                max_dec_frame_buffering: buffering,
            })
        };
        let base = h264::Sps {
            reordering: stated(2, 4),
            ..avc_sps(1)
        };
        // 63 macroblocks. Level 1 has room for 396 of them, and level 1.1 for 900.
        let of_level = |level_idc, constraint_flags, profile_idc| h264::Sps {
            reordering: None,
            level_idc,
            constraint_flags,
            profile_idc,
            ..base.clone()
        };
        for (sps, buffers, waiting) in [
            (base.clone(), 4, 2),
            (
                h264::Sps {
                    reordering: stated(0, 1),
                    ..base.clone()
                },
                1,
                0,
            ),
            (of_level(10, 0, 77), 6, usize::MAX),
            (of_level(11, 0, 77), 14, usize::MAX),
            // Level 1b in Main, and High 10 has no such thing.
            (of_level(11, 0x10, 77), 6, usize::MAX),
            (of_level(11, 0x10, 100), 14, 0),
            (of_level(40, 0, 100), 16, usize::MAX),
            (
                h264::Sps {
                    max_num_ref_frames: 9,
                    ..of_level(10, 0, 77)
                },
                9,
                usize::MAX,
            ),
            (
                h264::Sps {
                    order_count: OrderCountCoding::FrameNum,
                    ..of_level(10, 0, 77)
                },
                6,
                0,
            ),
        ] {
            assert_eq!(
                frame_buffers(&sps),
                buffers,
                "{} {}",
                sps.level_idc,
                sps.profile_idc
            );
            assert_eq!(reordered_frames(&sps), waiting, "{}", sps.level_idc);
        }

        // Without a statement, the frames wait until the buffer is full.
        let sps = h264::Sps {
            level_idc: 10,
            reordering: None,
            ..avc_sps(1)
        };
        let mut buffer = H264Buffer::new();
        send(&mut buffer, &avc(&sps, IDR, coded(I, 0, 0, [0, 0])), 0).expect("decodes");
        for name in 1..=5 {
            let picture = avc(&sps, UNUSED, coded(P, 1, 20 - 2 * name, [1, 0]));
            send(&mut buffer, &picture, name).expect("decodes");
        }
        assert_eq!(names(&mut buffer), []);
        // The next one that nothing refers to is the first of all but the IDR picture.
        let picture = avc(&sps, UNUSED, coded(P, 1, 8, [1, 0]));
        send(&mut buffer, &picture, 6).expect("decodes");
        assert_eq!(names(&mut buffer), [0, 6]);
        buffer.flush();
        assert_eq!(names(&mut buffer), [5, 4, 3, 2, 1]);
    }

    /// Each row is what a fifth picture does to the numbers 13, 14, 15, and 0, and what a P
    /// picture after it can list. Long-term pictures are 100 and their index.
    #[test]
    fn marking_operations_forget_and_keep_pictures() {
        let sps = avc_sps(4);
        let kept = |plan: &H264Plan| -> Vec<u32> {
            let number = |r: &H264Reference| r.number + 100 * u32::from(r.is_long_term);
            plan.references.iter().map(number).collect()
        };
        let long = |back, frame_index| Operation::MakeLongTerm { back, frame_index };
        for (operations, expected) in [
            (vec![Operation::ForgetShortTerm(1)], vec![1, 15, 14, 13]),
            (vec![Operation::ForgetShortTerm(4)], vec![1, 0, 15, 14]),
            (
                vec![long(2, 1), Operation::ForgetShortTerm(1)],
                vec![1, 14, 13, 101],
            ),
            // The second one takes the index of the first.
            (vec![long(2, 1), long(3, 1)], vec![1, 0, 13, 101]),
            (
                vec![long(2, 0), long(3, 2), Operation::LimitLongTerm(2)],
                vec![1, 0, 13, 100],
            ),
            (
                vec![long(2, 3), Operation::ForgetLongTerm(3)],
                vec![1, 0, 14, 13],
            ),
            // Long-term ones come in the order of their indices.
            (
                vec![long(2, 3), long(3, 0), Operation::ForgetShortTerm(1)],
                vec![1, 13, 100, 103],
            ),
            // The current picture.
            (
                vec![
                    Operation::ForgetShortTerm(1),
                    Operation::CurrentIsLongTerm { frame_index: 2 },
                ],
                vec![15, 14, 13, 102],
            ),
            (
                vec![long(4, 2), Operation::CurrentIsLongTerm { frame_index: 2 }],
                vec![0, 15, 14, 102],
            ),
            // One that is not there: nothing happens, and one of the others has to go.
            (
                vec![Operation::ForgetShortTerm(9), Operation::ForgetShortTerm(2)],
                vec![1, 0, 14, 13],
            ),
        ] {
            let mut buffer = four_references(&sps);
            let mut header = coded(P, 1, 34, [1, 0]);
            header.marking = h264::Marking::Adaptive(operations.clone());
            send(&mut buffer, &avc(&sps, REFERENCE, header), 17).expect("decodes");
            let next = avc(&sps, UNUSED, coded(P, 2, 36, [4, 0]));
            let plan = send(&mut buffer, &next, 18)
                .expect("decodes")
                .expect("a plan");
            assert_eq!(kept(&plan), expected, "{operations:?}");
            // The list is in the same order.
            assert_eq!(plan.lists[0][0], [0, 1, 2, 3]);
        }

        // A list that asks for a long-term picture by its index.
        let mut buffer = four_references(&sps);
        let mut header = coded(P, 1, 34, [1, 0]);
        header.marking = h264::Marking::Adaptive(vec![long(4, 5), Operation::ForgetShortTerm(1)]);
        send(&mut buffer, &avc(&sps, REFERENCE, header), 17).expect("decodes");
        let mut header = coded(P, 2, 36, [2, 0]);
        header.list_modifications[0] = vec![LongTermNumber(5)];
        let plan = send(&mut buffer, &avc(&sps, UNUSED, header), 18);
        let plan = plan.expect("decodes").expect("a plan");
        assert_eq!(numbers(&plan, 0), [5, 1]);
    }

    #[test]
    fn a_buffer_that_is_full_of_references_is_an_error() {
        let sps = avc_sps(4);
        // An operation that frees nothing.
        let mut buffer = four_references(&sps);
        let mut header = coded(P, 1, 34, [1, 0]);
        header.marking = h264::Marking::Adaptive(vec![Operation::ForgetShortTerm(9)]);
        let error = send(&mut buffer, &avc(&sps, REFERENCE, header), 17);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("more reference")),
            "{error:?}"
        );
        assert!(buffer.is_waiting());

        // One long-term picture and a window that has nothing to slide over.
        let sps = avc_sps(1);
        let mut buffer = H264Buffer::new();
        let mut header = coded(I, 0, 0, [0, 0]);
        header.marking = h264::Marking::Idr {
            no_output_of_prior_pics: false,
            long_term_reference: true,
        };
        let plan = send(&mut buffer, &avc(&sps, IDR, header), 0);
        plan.expect("decodes");
        let next = avc(&sps, UNUSED, coded(P, 1, 2, [1, 0]));
        let plan = send(&mut buffer, &next, 1)
            .expect("decodes")
            .expect("a plan");
        assert!(plan.references[0].is_long_term);
        let next = avc(&sps, REFERENCE, coded(P, 1, 4, [1, 0]));
        let error = send(&mut buffer, &next, 1);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("without room")),
            "{error:?}"
        );
    }

    #[test]
    fn counting_starts_again_after_operation_5() {
        let sps = avc_sps(3);
        let mut buffer = H264Buffer::new();
        let mut header = coded(P, 2, 12, [1, 0]);
        header.marking = h264::Marking::Adaptive(vec![Operation::ForgetAll]);
        header.order_count_deltas = [2, 0];
        let mut plans = Vec::new();
        for (name, picture) in [
            avc(&sps, IDR, coded(I, 0, 0, [0, 0])),
            avc(&sps, REFERENCE, coded(P, 1, 8, [1, 0])),
            avc(&sps, UNUSED, coded(B, 2, 4, [1, 1])),
            avc(&sps, REFERENCE, header),
            // `frame_num` goes on from 0, and so do the low bits of the order count.
            avc(&sps, REFERENCE, coded(P, 1, 8, [1, 0])),
            avc(&sps, UNUSED, coded(B, 2, 4, [1, 1])),
        ]
        .iter()
        .enumerate()
        {
            let plan = send(&mut buffer, picture, name as u32);
            plans.push(plan.expect("decodes").expect("a plan"));
        }
        // The picture itself decodes with its count from before.
        assert_eq!(plans[3].order_counts, [12, 14]);
        let first = &plans[4].references;
        assert_eq!(first.len(), 1, "the others are gone");
        assert_eq!((first[0].number, first[0].order_counts), (0, [0, 2]));
        assert_eq!(plans[5].order_counts, [4, 4]);
        // The counts of the output go on rising.
        buffer.flush();
        assert_eq!(
            drain(&mut buffer),
            [(0, 0), (2, 4), (1, 8), (3, 9), (5, 13), (4, 17)]
        );

        // They start again at the next random access point, even at one with the operation.
        let mut header = coded(I, 2, 12, [0, 0]);
        header.marking = h264::Marking::Adaptive(vec![Operation::ForgetAll]);
        // The low bits go on from those of the top field, 2 after the bottom one.
        header.order_count_deltas = [-2, 0];
        let start = h264::Picture {
            is_random_access_point: true,
            ..avc(&sps, REFERENCE, header)
        };
        send(&mut buffer, &start, 0)
            .expect("decodes")
            .expect("a plan");
        let next = avc(&sps, REFERENCE, coded(P, 1, 33, [1, 0]));
        let plan = send(&mut buffer, &next, 1)
            .expect("decodes")
            .expect("a plan");
        assert_eq!(plan.references[0].order_counts, [2, 0]);
        assert_eq!(plan.order_counts, [33, 33], "31 ahead and not 33");
        buffer.flush();
        assert_eq!(drain(&mut buffer), [(0, 0), (1, 33)]);
    }

    #[test]
    fn frames_that_a_gap_leaves_out_are_never_used() {
        let sps = h264::Sps {
            gaps_in_frame_num_allowed: true,
            ..avc_sps(3)
        };
        let start = || {
            let mut buffer = H264Buffer::new();
            for (name, nal, header) in [
                (0, IDR, coded(I, 0, 0, [0, 0])),
                (1, REFERENCE, coded(P, 1, 2, [1, 0])),
            ] {
                send(&mut buffer, &avc(&sps, nal, header), name).expect("decodes");
            }
            buffer
        };
        // Number 2 is missing: 1 and 0 are still there, and the list starts with 2.
        let mut buffer = start();
        let error = send(&mut buffer, &avc(&sps, UNUSED, coded(P, 3, 6, [1, 0])), 2);
        assert!(matches!(error, Err(OutOfScope(_))), "{error:?}");
        assert!(!buffer.is_waiting(), "nothing refers to it");
        let mut header = coded(P, 3, 6, [1, 0]);
        header.list_modifications[0] = vec![Subtract(2)];
        let plan = send(&mut buffer, &avc(&sps, REFERENCE, header), 2);
        let plan = plan.expect("decodes").expect("a plan");
        assert_eq!(numbers(&plan, 0), [1]);
        assert_eq!(plan.references.len(), 2, "only what was decoded");

        // B lists leave it out, if it has no order count.
        let mut buffer = start();
        let plan = send(&mut buffer, &avc(&sps, UNUSED, coded(B, 3, 1, [1, 1])), 2);
        let plan = plan.expect("decodes").expect("a plan");
        assert_eq!([numbers(&plan, 0), numbers(&plan, 1)], [[0], [1]]);

        // Two of them push number 0 out of the three.
        for (back, is_there) in [(3, true), (4, false)] {
            let mut buffer = start();
            let mut header = coded(P, 4, 6, [1, 0]);
            header.list_modifications[0] = vec![Subtract(back)];
            let plan = send(&mut buffer, &avc(&sps, UNUSED, header), 2);
            assert_eq!(plan.is_ok(), is_there, "{plan:?}");
        }

        // A gap of as many as the buffer holds leaves nothing.
        let mut buffer = start();
        let error = send(
            &mut buffer,
            &avc(&sps, REFERENCE, coded(P, 9, 6, [1, 0])),
            2,
        );
        assert!(matches!(error, Err(OutOfScope(_))), "{error:?}");
        assert!(buffer.is_waiting());
        // An I picture needs none of them, and the frames before it still come out.
        let mut buffer = start();
        let picture = avc(&sps, REFERENCE, coded(I, 9, 6, [0, 0]));
        send(&mut buffer, &picture, 2)
            .expect("decodes")
            .expect("a plan");
        buffer.flush();
        assert_eq!(names(&mut buffer), [0, 1, 2]);
    }

    /// A frame of a gap has no order count of type 0, so the count of the picture after it goes
    /// on from the one before it.
    #[test]
    fn order_counts_go_on_after_a_gap() {
        let sps = h264::Sps {
            gaps_in_frame_num_allowed: true,
            ..avc_sps(3)
        };
        let OrderCountCoding::Lsb { bits: 6 } = sps.order_count else {
            panic!("{:?}", sps.order_count);
        };
        let mut buffer = H264Buffer::new();
        // 40 is closer to 20 than 40 - 64 is, but not to 0, where the frames of a gap leave the
        // low part. After 40, in the upper half, they also raise the high part by 64.
        for (nal, frame_num, lsb, expected) in [
            (IDR, 0, 0, 0),
            (REFERENCE, 1, 20, 20),
            (REFERENCE, 3, 40, 40),
            (REFERENCE, 5, 44, 44),
        ] {
            let picture = avc(&sps, nal, coded(I, frame_num, lsb, [0, 0]));
            let plan = send(&mut buffer, &picture, lsb).expect("decodes");
            assert_eq!(plan.expect("a plan").order_counts, [expected; 2]);
        }
        buffer.flush();
        assert_eq!(names(&mut buffer), [0, 20, 40, 44]);
    }

    /// However long a gap is, only as many frames are added as the stream keeps.
    #[test]
    fn a_long_gap_adds_no_more_frames_than_the_stream_keeps() {
        let sps = h264::Sps {
            frame_num_bits: 16,
            ..avc_sps(3)
        };
        let left_out = |next, frame_num| -> Vec<_> {
            // One more than what is right is enough to fail.
            numbers_left_out(&sps, next, frame_num).take(4).collect()
        };
        assert_eq!(left_out(2, 4), [2, 3]);
        assert_eq!(left_out(2, 65_535), [65_532, 65_533, 65_534]);
        // Past the highest number.
        assert_eq!(left_out(3, 1), [65_534, 65_535, 0]);
        // A stream that keeps none has one all the same.
        let none = h264::Sps {
            max_num_ref_frames: 0,
            ..sps.clone()
        };
        assert_eq!(numbers_left_out(&none, 2, 9).collect::<Vec<_>>(), [8]);
    }

    #[test]
    fn a_gap_that_the_stream_rules_out_stops_until_a_random_access_point() {
        let sps = avc_sps(3);
        let mut buffer = H264Buffer::new();
        let mut send = |nal, header, name| send(&mut buffer, &avc(&sps, nal, header), name);
        assert_eq!(
            send(REFERENCE, coded(P, 7, 2, [1, 0]), 9),
            Ok(None),
            "nothing to start at"
        );
        assert!(send(IDR, coded(I, 0, 0, [0, 0]), 0).is_ok());
        let error = send(UNUSED, coded(P, 2, 4, [1, 0]), 9);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("missing")),
            "{error:?}"
        );
        assert_eq!(send(REFERENCE, coded(P, 1, 6, [1, 0]), 9), Ok(None));
        assert!(send(IDR, coded(I, 0, 0, [0, 0]), 1).is_ok());
        assert_eq!(names(&mut buffer), [0], "it does not wait for the end");
        buffer.flush();
        assert_eq!(names(&mut buffer), [1]);
    }

    #[test]
    fn a_missing_reference_is_an_error() {
        let sps = avc_sps(3);
        let start = || {
            let mut buffer = H264Buffer::new();
            let start = avc(&sps, IDR, coded(I, 0, 0, [0, 0]));
            send(&mut buffer, &start, 0).expect("decodes");
            buffer
        };
        // Two references where there is one.
        for (nal, header, stops) in [
            (UNUSED, coded(P, 1, 4, [2, 0]), false),
            (REFERENCE, coded(P, 1, 4, [2, 0]), true),
            (UNUSED, coded(B, 1, 4, [1, 2]), false),
        ] {
            let mut buffer = start();
            let error = send(&mut buffer, &avc(&sps, nal, header), 1);
            assert!(matches!(error, Err(ParseError(_))), "{error:?}");
            assert_eq!(buffer.is_waiting(), stops);
            buffer.flush();
            assert_eq!(names(&mut buffer), [0]);
        }
        // The same of a picture that the driver did not decode.
        for (is_reference, expected) in [(false, vec![1, 0]), (true, vec![0])] {
            let mut buffer = start();
            let picture = avc(&sps, REFERENCE, coded(P, 1, 4, [1, 0]));
            assert!(buffer.begin(&picture).expect("prepares").is_some());
            buffer.lose(is_reference);
            assert_eq!(buffer.is_waiting(), is_reference);
            // Without `begin`, there is nothing to finish.
            assert_eq!(buffer.finish(7), Ok(()));
            let next = avc(&sps, UNUSED, coded(P, 1, 6, [1, 0]));
            let plan = send(&mut buffer, &next, 1).expect("no error");
            assert_eq!(plan.is_some(), !is_reference);
            buffer.flush();
            assert_eq!(names(&mut buffer).len(), expected.len());
        }
        // Two references with one number, and other parameters without an IDR picture.
        let mut buffer = start();
        let error = send(
            &mut buffer,
            &avc(&sps, REFERENCE, coded(P, 0, 4, [1, 0])),
            1,
        );
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("number")),
            "{error:?}"
        );
        let mut buffer = start();
        let other = avc(&avc_sps(2), UNUSED, coded(P, 1, 4, [1, 0]));
        let error = send(&mut buffer, &other, 1);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("parameters")),
            "{error:?}"
        );
        assert!(buffer.is_waiting());
    }

    /// An I picture at a recovery point, whose number and order count do not start at 0. A
    /// reference before it in output order, and one that is not.
    #[test]
    fn a_recovery_point_starts_decoding_without_the_pictures_before_it() {
        let sps = avc_sps(3);
        let recovery = || h264::Picture {
            is_random_access_point: true,
            ..avc(&sps, REFERENCE, coded(I, 5, 24, [0, 0]))
        };
        let leading = avc(&sps, REFERENCE, coded(B, 6, 16, [1, 1]));
        let skipped = avc(&sps, UNUSED, coded(B, 7, 12, [1, 1]));
        let next = |number, count| avc(&sps, REFERENCE, coded(P, number, 40, [count, 0]));

        let mut buffer = H264Buffer::new();
        send(&mut buffer, &recovery(), 0)
            .expect("decodes")
            .expect("a plan");
        assert_eq!(send(&mut buffer, &leading, 1), Ok(None));
        assert_eq!(send(&mut buffer, &skipped, 2), Ok(None));
        // The one that was dropped is the first in the list.
        let error = buffer.begin(&next(7, 1)).expect_err("not decoded");
        assert!(
            matches!(error, ParseError(m) if m.contains("before the start")),
            "{error:?}"
        );
        assert!(buffer.is_waiting());

        // An encoder leaves it out there, and forgets pictures from before the start.
        let mut buffer = H264Buffer::new();
        send(&mut buffer, &recovery(), 0).expect("decodes");
        send(&mut buffer, &leading, 1).expect("dropped");
        let mut picture = next(7, 1);
        let header = &mut picture.slices[0].header;
        header.list_modifications[0] = vec![Subtract(2)];
        let forgotten = vec![Operation::ForgetShortTerm(5), Operation::ForgetShortTerm(1)];
        header.marking = h264::Marking::Adaptive(forgotten);
        let plan = send(&mut buffer, &picture, 3)
            .expect("decodes")
            .expect("a plan");
        assert_eq!(numbers(&plan, 0), [5]);
        buffer.flush();
        // Six bits of 24 are below half of the range.
        assert_eq!(drain(&mut buffer), [(0, 24), (3, 40)]);

        // The same picture in a stream that goes on: nothing is dropped.
        let mut buffer = H264Buffer::new();
        for number in 0..5 {
            let kind = if number == 0 { I } else { P };
            let nal = if number == 0 { IDR } else { REFERENCE };
            let picture = avc(
                &sps,
                nal,
                coded(kind, number, 2 * number, [number.min(1), 0]),
            );
            send(&mut buffer, &picture, 10 + number).expect("decodes");
        }
        for (name, picture) in [(0, recovery()), (1, leading), (2, skipped)] {
            let plan = send(&mut buffer, &picture, name);
            assert!(plan.expect("decodes").is_some());
        }
        buffer.flush();
        assert_eq!(names(&mut buffer), [10, 11, 12, 13, 14, 2, 1, 0]);
    }

    /// Two streams joined at a recovery point. The caller did not ask for that, so what cannot
    /// be decoded is an error there.
    #[test]
    fn a_cut_before_a_recovery_point_is_not_silent() {
        let sps = avc_sps(3);
        let mut buffer = H264Buffer::new();
        let start = avc(&sps, IDR, coded(I, 0, 0, [0, 0]));
        send(&mut buffer, &start, 0).expect("decodes");
        let recovery = h264::Picture {
            is_random_access_point: true,
            ..avc(&sps, REFERENCE, coded(I, 9, 24, [0, 0]))
        };
        send(&mut buffer, &recovery, 1)
            .expect("decodes")
            .expect("a plan");
        assert_eq!(names(&mut buffer), [0]);
        let leading = avc(&sps, UNUSED, coded(B, 10, 16, [1, 1]));
        let error = send(&mut buffer, &leading, 2);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("cut")),
            "{error:?}"
        );
        let next = avc(&sps, UNUSED, coded(P, 10, 30, [1, 0]));
        assert!(send(&mut buffer, &next, 3).expect("decodes").is_some());
    }

    #[test]
    fn an_idr_picture_can_throw_away_what_waits() {
        let sps = avc_sps(3);
        for (no_output_of_prior_pics, expected) in [(false, vec![0, 1, 2]), (true, vec![2])] {
            let mut buffer = H264Buffer::new();
            for (name, nal, header) in [
                (0, IDR, coded(I, 0, 0, [0, 0])),
                (1, REFERENCE, coded(P, 1, 8, [1, 0])),
            ] {
                send(&mut buffer, &avc(&sps, nal, header), name).expect("decodes");
            }
            let mut header = coded(I, 0, 0, [0, 0]);
            header.marking = h264::Marking::Idr {
                no_output_of_prior_pics,
                long_term_reference: false,
            };
            let plan = send(&mut buffer, &avc(&sps, IDR, header), 2);
            let plan = plan.expect("decodes").expect("a plan");
            assert_eq!(plan.references, []);
            buffer.flush();
            assert_eq!(names(&mut buffer), expected);
        }
    }

    // ── HEVC ────────────────────────────────────────────────────────────────

    const TRAIL_N: u8 = 0;
    const TRAIL_R: u8 = 1;
    const RADL_N: u8 = 6;
    const RASL_N: u8 = 8;
    const RASL_R: u8 = 9;

    /// 4 bits of the order count, `most` pictures beside the current one, and two reordered.
    fn hevc_sps(most: u8) -> hevc::Sps {
        hevc::Sps {
            log2_max_pic_order_cnt_lsb: 4,
            sps_max_dec_pic_buffering_minus1: most,
            max_num_reorder: 2,
            ..Default::default()
        }
    }

    /// A picture whose count ends in `lsb`. `deltas` are its short-term references, the
    /// closest first on each side, and all used.
    fn hevc_picture(
        sps: &hevc::Sps,
        nal_type: u8,
        lsb: u32,
        deltas: &[i32],
        ref_counts: [u8; 2],
    ) -> hevc::Picture<'static> {
        let half = |is_before: bool| {
            let deltas = deltas.iter().filter(|&&delta| (delta < 0) == is_before);
            let used = |&delta: &i32| hevc::ShortTermReference {
                delta,
                is_used: true,
            };
            deltas.map(used).collect()
        };
        let header = hevc::SliceHeader {
            slice_type: match ref_counts {
                [0, 0] => hevc::SLICE_I,
                [_, 0] => hevc::SLICE_P,
                _ => hevc::SLICE_B,
            },
            is_output: true,
            order_count_lsb: lsb,
            short_term: hevc::ShortTermSet {
                before: half(true),
                after: half(false),
            },
            ref_counts,
            ..Default::default()
        };
        hevc::Picture {
            sps: sps.clone(),
            pps: hevc::Pps::default(),
            slices: vec![hevc::Slice { nal: &[], header }],
            nal_type,
            temporal_id: 0,
        }
    }

    fn header_of<'a>(picture: &'a mut hevc::Picture<'static>) -> &'a mut hevc::SliceHeader {
        &mut picture.slices[0].header
    }

    fn send_hevc(
        buffer: &mut HevcBuffer<u32>,
        picture: &hevc::Picture<'_>,
        name: u32,
    ) -> PResult<Option<HevcPlan>> {
        let plan = buffer.begin(picture)?;
        if let Some(plan) = &plan {
            assert!(plan.surface < plan.surfaces);
            assert!(plan.references.iter().all(|r| r.surface != plan.surface));
            assert_eq!(plan.lists.len(), picture.slices.len());
            buffer.finish(name);
        }
        Ok(plan)
    }

    fn drain_hevc(buffer: &mut HevcBuffer<u32>) -> Vec<(u32, i32)> {
        std::iter::from_fn(|| buffer.next_output())
            .map(|output| (output.frame, output.order_count))
            .collect()
    }

    fn hevc_names(buffer: &mut HevcBuffer<u32>) -> Vec<u32> {
        let frames = drain_hevc(buffer).into_iter();
        frames.map(|(name, _)| name).collect()
    }

    /// The order counts of the pictures in a list.
    fn counts(plan: &HevcPlan, list: usize) -> Vec<i32> {
        let positions = plan.lists[0][list].iter();
        positions
            .map(|&at| plan.references[usize::from(at)].order_count)
            .collect()
    }

    /// IDR, then a hierarchy: 8, 4, 2, 6.
    #[test]
    fn hevc_lists_follow_the_reference_picture_sets() {
        let sps = hevc_sps(4);
        let mut buffer = HevcBuffer::new();
        let mut plans = Vec::new();
        for (name, picture) in [
            hevc_picture(&sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0]),
            hevc_picture(&sps, TRAIL_R, 8, &[-8], [1, 0]),
            hevc_picture(&sps, TRAIL_R, 4, &[-4, 4], [1, 1]),
            hevc_picture(&sps, TRAIL_N, 2, &[-2, 2, 6], [2, 3]),
            hevc_picture(&sps, TRAIL_N, 6, &[-2, -6, 2], [5, 2]),
        ]
        .iter()
        .enumerate()
        {
            let plan = send_hevc(&mut buffer, picture, name as u32);
            plans.push(plan.expect("decodes").expect("a plan"));
        }
        assert_eq!(plans[4].surfaces, 5);
        assert_eq!([counts(&plans[2], 0), counts(&plans[2], 1)], [[0], [8]]);
        assert_eq!(counts(&plans[3], 0), [0, 4]);
        assert_eq!(counts(&plans[3], 1), [4, 8, 0]);
        // The candidates repeat.
        assert_eq!(counts(&plans[4], 0), [4, 0, 8, 4, 0]);
        assert_eq!(counts(&plans[4], 1), [8, 4]);
        let role = |count| plans[4].references.iter().find(|r| r.order_count == count);
        assert_eq!(role(8).map(|r| r.role), Some(Role::After));
        assert_eq!(role(0).map(|r| r.role), Some(Role::Before));
        assert_eq!(role(2).map(|r| r.role), None, "in no set, so gone");
        assert_eq!(hevc_names(&mut buffer), [0, 3, 2]);
        buffer.flush();
        assert_eq!(drain_hevc(&mut buffer), [(4, 6), (1, 8)]);
    }

    #[test]
    fn hevc_list_entries_choose_among_the_candidates() {
        let sps = hevc_sps(4);
        let mut buffer = HevcBuffer::new();
        for (name, picture) in [
            hevc_picture(&sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0]),
            hevc_picture(&sps, TRAIL_R, 8, &[-8], [1, 0]),
        ]
        .iter()
        .enumerate()
        {
            send_hevc(&mut buffer, picture, name as u32).expect("decodes");
        }
        let mut picture = hevc_picture(&sps, TRAIL_N, 4, &[-4, 4], [3, 1]);
        header_of(&mut picture).list_entries = [Some(vec![1, 1, 0]), Some(vec![1])];
        let plan = send_hevc(&mut buffer, &picture, 2);
        let plan = plan.expect("decodes").expect("a plan");
        assert_eq!(counts(&plan, 0), [8, 8, 0]);
        assert_eq!(counts(&plan, 1), [0]);
        header_of(&mut picture).list_entries[0] = Some(vec![2, 0, 0]);
        header_of(&mut picture).order_count_lsb = 5;
        assert!(buffer.begin(&picture).is_err());
    }

    /// Counts go on over the wrap at 16, from pictures that all sub-layers have.
    #[test]
    fn hevc_order_counts_follow_the_lowest_sub_layer() {
        let sps = hevc_sps(4);
        let mut buffer = HevcBuffer::new();
        let start = hevc_picture(&sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0]);
        send_hevc(&mut buffer, &start, 0).expect("decodes");
        for (nal_type, temporal_id, lsb, expected) in [
            (TRAIL_R, 0, 7, 7),
            // Neither a higher sub-layer nor a picture that its own does not refer to counts.
            (TRAIL_R, 1, 14, 14),
            (TRAIL_N, 0, 13, 13),
            (RADL_N, 0, 12, 12),
            (TRAIL_R, 1, 0, 0),
            (TRAIL_R, 0, 15, 15),
            (TRAIL_R, 0, 6, 22),
            (TRAIL_N, 0, 14, 14 + 16),
            (TRAIL_N, 0, 15, 15),
        ] {
            let mut picture = hevc_picture(&sps, nal_type, lsb, &[], [0, 0]);
            picture.temporal_id = temporal_id;
            if expected == 0 {
                // The same count as that of the start, which went out of the buffer.
                buffer.pictures.clear(false);
            }
            let plan = send_hevc(&mut buffer, &picture, 1).expect("decodes");
            assert_eq!(plan.expect("a plan").order_count, expected, "{lsb}");
        }
    }

    #[test]
    fn hevc_long_term_pictures_are_found_by_low_bits_or_whole_counts() {
        let sps = hevc_sps(4);
        let start = || {
            let mut buffer = HevcBuffer::new();
            let start = hevc_picture(&sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0]);
            send_hevc(&mut buffer, &start, 0).expect("decodes");
            for (count, deltas) in [(7, &[-7][..]), (14, &[-7, -14]), (20, &[-6, -13, -20])] {
                let picture = hevc_picture(&sps, TRAIL_R, count % 16, deltas, [1, 0]);
                send_hevc(&mut buffer, &picture, count).expect("decodes");
            }
            buffer
        };
        let long = |order_count_lsb, msb_cycle, is_used| hevc::LongTermReference {
            order_count_lsb,
            msb_cycle,
            is_used,
        };
        for (reference, expected) in [
            (long(7, None, true), Some(7)),
            (long(0, Some(1), true), Some(0)),
            (long(14, Some(1), true), Some(14)),
            (long(14, Some(0), true), None),
            (long(3, None, true), None),
        ] {
            let mut buffer = start();
            let mut picture = hevc_picture(&sps, TRAIL_R, 6, &[-2], [2, 0]);
            header_of(&mut picture).long_term = vec![reference];
            let plan = send_hevc(&mut buffer, &picture, 22);
            let Some(expected) = expected else {
                assert!(matches!(plan, Err(ParseError(_))), "{plan:?}");
                continue;
            };
            let plan = plan.expect("decodes").expect("a plan");
            // Short-term ones come first.
            assert_eq!(counts(&plan, 0), [20, expected]);
            let found = plan.references.iter().find(|r| r.order_count == expected);
            let found = found.expect("in the buffer");
            assert_eq!((found.is_long_term, found.role), (true, Role::LongTerm));

            // It never becomes a short-term one again.
            let delta = expected - 23;
            let next = hevc_picture(&sps, TRAIL_R, 7, &[delta], [1, 0]);
            assert!(send_hevc(&mut buffer, &next, 23).is_err());
        }

        // Kept for later, and then used.
        let mut buffer = start();
        let mut picture = hevc_picture(&sps, TRAIL_R, 6, &[-2], [1, 0]);
        header_of(&mut picture).long_term = vec![long(7, None, false)];
        let plan = send_hevc(&mut buffer, &picture, 22);
        let plan = plan.expect("decodes").expect("a plan");
        assert_eq!(counts(&plan, 0), [20]);
        let later = plan.references.iter().find(|r| r.order_count == 7);
        assert_eq!(
            later.map(|r| (r.role, r.is_long_term)),
            Some((Role::Later, true))
        );
        let mut picture = hevc_picture(&sps, TRAIL_R, 8, &[], [1, 0]);
        header_of(&mut picture).long_term = vec![long(7, None, true)];
        let plan = send_hevc(&mut buffer, &picture, 24);
        assert_eq!(counts(&plan.expect("decodes").expect("a plan"), 0), [7]);
    }

    #[test]
    fn a_missing_hevc_reference_is_an_error_only_where_it_is_used() {
        let sps = hevc_sps(4);
        let start = || {
            let mut buffer = HevcBuffer::new();
            let start = hevc_picture(&sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0]);
            send_hevc(&mut buffer, &start, 0).expect("decodes");
            buffer
        };
        for (nal_type, stops) in [(TRAIL_R, true), (TRAIL_N, false)] {
            let mut buffer = start();
            let picture = hevc_picture(&sps, nal_type, 4, &[-4, -1], [1, 0]);
            let error = send_hevc(&mut buffer, &picture, 1);
            assert!(matches!(error, Err(ParseError(_))), "{error:?}");
            assert_eq!(buffer.is_waiting(), stops, "{nal_type}");
        }
        // Kept for a later picture only, and in the set of an intra picture.
        let mut buffer = start();
        let mut picture = hevc_picture(&sps, TRAIL_R, 4, &[-1, -4], [1, 0]);
        header_of(&mut picture).short_term.before[0].is_used = false;
        let plan = send_hevc(&mut buffer, &picture, 1);
        assert_eq!(counts(&plan.expect("decodes").expect("a plan"), 0), [0]);
        let picture = hevc_picture(&sps, TRAIL_R, 5, &[-2], [0, 0]);
        assert!(
            send_hevc(&mut buffer, &picture, 2)
                .expect("decodes")
                .is_some()
        );

        // The same count twice, and other parameters without a random access point.
        let mut buffer = start();
        let error = send_hevc(&mut buffer, &hevc_picture(&sps, TRAIL_R, 0, &[], [0, 0]), 1);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("same order")),
            "{error:?}"
        );
        let mut buffer = start();
        let other = hevc_picture(&hevc_sps(3), TRAIL_N, 4, &[-4], [1, 0]);
        let error = send_hevc(&mut buffer, &other, 1);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("does not start")),
            "{error:?}"
        );
        assert!(buffer.is_waiting());
    }

    #[test]
    fn hevc_frames_wait_for_order_latency_and_room() {
        let frames = |sps: &hevc::Sps, coded: &[(u32, &[i32])]| {
            let mut buffer = HevcBuffer::new();
            let start = hevc_picture(sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0]);
            send_hevc(&mut buffer, &start, 0).expect("decodes");
            let mut output = vec![hevc_names(&mut buffer)];
            for &(count, deltas) in coded {
                let picture = hevc_picture(sps, TRAIL_R, count, deltas, [0, 0]);
                send_hevc(&mut buffer, &picture, count).expect("decodes");
                output.push(hevc_names(&mut buffer));
            }
            output
        };
        let coded: [(u32, &[i32]); 3] = [(4, &[-4]), (2, &[-2, 2]), (6, &[-2])];
        // Two wait.
        let sps = hevc_sps(4);
        assert_eq!(frames(&sps, &coded), [vec![], vec![], vec![0], vec![2]]);
        let none = hevc::Sps {
            max_num_reorder: 0,
            ..sps.clone()
        };
        assert_eq!(frames(&none, &coded[1..]), [[0], [2], [6]]);
        // Four could, but none for longer than one picture after it in output order.
        let latency = hevc::Sps {
            max_num_reorder: 1,
            max_latency_increase_plus1: 1,
            ..sps.clone()
        };
        assert_eq!(
            frames(&latency, &[(4, &[-4]), (6, &[-2])]),
            [vec![], vec![0], vec![4]]
        );
        let latency = hevc::Sps {
            max_num_reorder: 4,
            max_latency_increase_plus1: 1,
            ..sps.clone()
        };
        // 0 and 2 leave as the fifth that wait. Then 8 and 9 have waited for four pictures that
        // come before them. The wait of 8 for 9 does not count.
        let before: Vec<(u32, &[i32])> = [8, 9, 2, 3, 4, 5].map(|count| (count, &[][..])).to_vec();
        let output = frames(&latency, &before);
        let expected = [
            vec![],
            vec![],
            vec![],
            vec![],
            vec![0],
            vec![2],
            vec![3, 4, 5, 8, 9],
        ];
        assert_eq!(output, expected);
        // A picture that is not output does not count.
        let mut buffer = HevcBuffer::new();
        for (count, is_output) in [(8, true), (2, true), (3, false), (4, true), (5, true)] {
            let nal_type = if count == 8 { hevc::NAL_CRA } else { TRAIL_R };
            let mut picture = hevc_picture(&latency, nal_type, count, &[], [0, 0]);
            header_of(&mut picture).is_output = is_output;
            send_hevc(&mut buffer, &picture, count).expect("decodes");
        }
        assert_eq!(hevc_names(&mut buffer), []);
        let rising: Vec<(u32, &[i32])> = (1..=5).map(|count| (count, &[][..])).collect();
        // Three beside the current one. The first goes to make room, not earlier.
        let room = hevc::Sps {
            max_num_reorder: 4,
            ..hevc_sps(3)
        };
        assert_eq!(frames(&room, &rising).concat(), [0, 1]);
    }

    #[test]
    fn hevc_streams_that_keep_too_many_pictures_are_an_error() {
        let sps = hevc_sps(2);
        let mut buffer = HevcBuffer::new();
        let start = hevc_picture(&sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0]);
        send_hevc(&mut buffer, &start, 0).expect("decodes");
        for (count, deltas) in [(1, &[-1][..]), (2, &[-1, -2])] {
            let picture = hevc_picture(&sps, TRAIL_R, count, deltas, [1, 0]);
            send_hevc(&mut buffer, &picture, count).expect("decodes");
        }
        let picture = hevc_picture(&sps, TRAIL_R, 3, &[-1, -2, -3], [1, 0]);
        let error = send_hevc(&mut buffer, &picture, 3);
        assert!(
            matches!(error, Err(ParseError(m)) if m.contains("more")),
            "{error:?}"
        );
        assert_eq!(hevc_names(&mut buffer), [0, 1, 2], "nothing is lost");
    }

    /// A random access point at 8, RASL and RADL pictures before it, and one after it.
    fn after_hevc_random_access(
        buffer: &mut HevcBuffer<u32>,
        nal_type: u8,
    ) -> Vec<PResult<Option<Vec<i32>>>> {
        let sps = hevc_sps(4);
        // It keeps the picture at 0 for the RASL ones.
        let start = hevc_picture(&sps, nal_type, 8, &[-8], [0, 0]);
        let mut results = Vec::new();
        for (name, picture) in [
            (108, start),
            (104, hevc_picture(&sps, RASL_R, 4, &[-4, 4], [1, 1])),
            (102, hevc_picture(&sps, RASL_N, 2, &[-2, 2, 6], [1, 1])),
            (107, hevc_picture(&sps, RADL_N, 7, &[1], [1, 0])),
            (109, hevc_picture(&sps, TRAIL_R, 9, &[-1], [1, 0])),
        ] {
            let plan = send_hevc(buffer, &picture, name);
            results.push(plan.map(|plan| plan.map(|plan| counts(&plan, 0))));
        }
        results
    }

    fn hevc_running() -> HevcBuffer<u32> {
        let mut buffer = HevcBuffer::new();
        let start = hevc_picture(&hevc_sps(4), hevc::NAL_IDR_N_LP, 0, &[], [0, 0]);
        send_hevc(&mut buffer, &start, 0).expect("decodes");
        buffer
    }

    /// Its RASL pictures would refer to it, and to nothing that decoding started after.
    #[test]
    fn a_lost_cra_picture_is_not_silent() {
        let sps = hevc_sps(4);
        let leading = hevc_picture(&sps, RASL_N, 14, &[-6, 2], [1, 1]);
        for coded in [
            vec![hevc_picture(&sps, hevc::NAL_IDR_N_LP, 0, &[], [0, 0])],
            vec![
                hevc_picture(&sps, hevc::NAL_CRA, 4, &[], [0, 0]),
                hevc_picture(&sps, TRAIL_R, 8, &[-4], [1, 0]),
            ],
        ] {
            let mut buffer = HevcBuffer::new();
            for picture in &coded {
                let plan = send_hevc(&mut buffer, picture, 0);
                assert!(plan.expect("decodes").is_some());
            }
            let error = send_hevc(&mut buffer, &leading, 1);
            assert!(matches!(error, Err(ParseError(_))), "{error:?}");
        }
    }

    #[test]
    fn rasl_pictures_decode_only_where_the_stream_goes_on() {
        let dropped = [
            Ok(Some(vec![])),
            Ok(None),
            Ok(None),
            Ok(Some(vec![8])),
            Ok(Some(vec![8])),
        ];
        // The start of decoding, also after a flush or a loss.
        let mut buffer = HevcBuffer::new();
        let results = after_hevc_random_access(&mut buffer, hevc::NAL_CRA);
        assert_eq!(results, dropped);
        buffer.flush();
        assert_eq!(drain_hevc(&mut buffer), [(107, 7), (108, 8), (109, 9)]);
        for is_lost in [false, true] {
            let mut buffer = hevc_running();
            if is_lost {
                buffer.lose(true);
            } else {
                buffer.flush();
            }
            assert_eq!(
                after_hevc_random_access(&mut buffer, hevc::NAL_CRA),
                dropped
            );
            buffer.flush();
            assert_eq!(hevc_names(&mut buffer), [0, 107, 108, 109]);
        }
        // A picture that is lost and that nothing needs changes nothing.
        let mut buffer = hevc_running();
        buffer.lose(false);
        assert!(!buffer.is_waiting());

        // A CRA picture within a sequence.
        let results = after_hevc_random_access(&mut buffer, hevc::NAL_CRA);
        let decoded = [vec![], vec![0], vec![0], vec![8], vec![8]];
        assert_eq!(results, decoded.map(|counts| Ok(Some(counts))));
        buffer.flush();
        assert_eq!(hevc_names(&mut buffer), [0, 102, 104, 107, 108, 109]);

        // A BLA picture, and a CRA picture after the end of a sequence, which throws away
        // what waits.
        let mut buffer = hevc_running();
        assert_eq!(
            after_hevc_random_access(&mut buffer, hevc::NAL_BLA_W_LP),
            dropped
        );
        buffer.flush();
        assert_eq!(hevc_names(&mut buffer), [0, 107, 108, 109]);
        let mut buffer = hevc_running();
        buffer.end_sequence();
        assert_eq!(
            after_hevc_random_access(&mut buffer, hevc::NAL_CRA),
            dropped
        );
        buffer.flush();
        assert_eq!(hevc_names(&mut buffer), [107, 108, 109]);
    }

    /// Two streams joined at a CRA picture, whose count the first one has already.
    #[test]
    fn a_cut_before_a_cra_picture_is_not_silent() {
        let sps = hevc_sps(4);
        let mut buffer = hevc_running();
        let picture = hevc_picture(&sps, TRAIL_R, 8, &[-8], [1, 0]);
        send_hevc(&mut buffer, &picture, 1).expect("decodes");
        let results = after_hevc_random_access(&mut buffer, hevc::NAL_CRA);
        assert_eq!(results[0], Ok(Some(vec![])));
        for result in &results[1..3] {
            assert!(
                matches!(result, Err(ParseError(m)) if m.contains("cut")),
                "{result:?}"
            );
        }
        assert_eq!(results[3..], [Ok(Some(vec![8])), Ok(Some(vec![8]))]);
        buffer.flush();
        assert_eq!(hevc_names(&mut buffer), [0, 1, 107, 108, 109]);

        // A sequence that ends goes on at a random access point only.
        let mut buffer = hevc_running();
        buffer.end_sequence();
        let picture = hevc_picture(&sps, TRAIL_N, 8, &[-8], [1, 0]);
        assert!(send_hevc(&mut buffer, &picture, 1).is_err());
        assert!(buffer.is_waiting());
    }

    #[test]
    fn an_hevc_random_access_point_can_throw_away_what_waits() {
        for nal_type in [hevc::NAL_IDR_N_LP, hevc::NAL_BLA_W_LP] {
            for (discards, expected) in [(false, vec![0, 1]), (true, vec![1])] {
                let mut buffer = hevc_running();
                let mut picture = hevc_picture(&hevc_sps(4), nal_type, 0, &[], [0, 0]);
                header_of(&mut picture).no_output_of_prior_pics = discards;
                let plan = send_hevc(&mut buffer, &picture, 1).expect("decodes");
                assert_eq!(plan.expect("a plan").references, []);
                buffer.flush();
                assert_eq!(hevc_names(&mut buffer), expected);
            }
        }
        // A picture that is not for output still serves as a reference.
        let mut buffer = hevc_running();
        let mut picture = hevc_picture(&hevc_sps(4), TRAIL_R, 1, &[-1], [1, 0]);
        header_of(&mut picture).is_output = false;
        send_hevc(&mut buffer, &picture, 1).expect("decodes");
        let picture = hevc_picture(&hevc_sps(4), TRAIL_R, 2, &[-1], [1, 0]);
        let plan = send_hevc(&mut buffer, &picture, 2).expect("decodes");
        assert_eq!(counts(&plan.expect("a plan"), 0), [1]);
        buffer.flush();
        assert_eq!(hevc_names(&mut buffer), [0, 2]);
    }
}
