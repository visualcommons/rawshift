//! The MXF demuxer.

use std::io::{Read, Seek};
use std::time::Duration;

use rawshift_core::metadata::URational;
use rawshift_video_core::{
    ContainerId, Demuxer, NalStream, Packet, SeekMode, SeekTo, Track, TrackId, VideoError,
    VideoMetadata, VideoResult,
};

use crate::header::{EssenceTrack, Sets};
use crate::index::{IndexTable, Segment};
use crate::klv::{Klv, Source};
use crate::partition::{self, Span};

/// The name that appears in [`VideoError::Container`] messages.
const CONTAINER_NAME: &str = "MXF";

/// How many samples a packet holds at most, for PCM that is read in parts.
const PCM_SAMPLES: u64 = 4096;

/// How many frames of a track one seek looks at to find one that decoding can start on.
const SEEK_FRAMES: usize = 4096;
/// How many bytes of frames one seek reads for that, in all tracks together.
const SEEK_BYTES: u64 = 256 << 20;

/// A demuxer for MXF files.
///
/// Opening reads the header metadata and the index tables, and of the essence only the first
/// frame of an H.264 or HEVC track, or a few more until one has parameter sets. Frames are
/// read on demand.
pub struct MxfDemuxer<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    essence: Vec<EssenceTrack>,
    containers: Vec<Container>,
    /// The next unit of each track: a sample for PCM, and otherwise an element.
    units: Vec<u64>,
    /// What describes each H.264 or HEVC track in place of the file, and how far it has read
    /// ahead.
    coded: Vec<Option<(NalStream, Ahead)>>,
    metadata: VideoMetadata,
    /// Whether the end of the file has been looked at for missing frames, or an error has already
    /// told of some, since the start or the last seek.
    is_reported: bool,
}

/// One essence container, which a file spreads over its partitions.
struct Container {
    /// The tracks in it, as positions in [`MxfDemuxer::essence`].
    slots: Vec<usize>,
    spans: Vec<Span>,
    index: IndexTable,
    /// How many frames the first track has, if it says so and has no fewer than the index has
    /// entries.
    duration: Option<u64>,
    /// Content packages per second, as a fraction.
    rate: Option<(u32, u32)>,
    /// The next item to read, and the span it is in.
    position: u64,
    span: usize,
    clip: Option<Clip>,
    /// Whether frames are missing if no other clip follows the one before.
    is_short: bool,
    /// Whether elements are read in parts, once the first one has told.
    in_parts: Option<bool>,
    /// How many PCM samples the clips before this one hold.
    samples_before: u64,
}

/// An element that is read in parts.
#[derive(Clone, Copy)]
struct Clip {
    slot: usize,
    start: u64,
    /// Where it ends, or the file does.
    end: u64,
    /// Whether the file ends first.
    is_cut_off: bool,
    /// Where the element starts in the stream that the index describes.
    stream: u64,
}

/// Where the frames of a track are read ahead of the packets.
#[derive(Clone, Copy, Default)]
struct Ahead {
    span: usize,
    position: u64,
    /// The number of the next element of the track from there on.
    unit: u64,
    /// The element before that.
    last: Option<Klv>,
}

impl<R: Read + Seek + Send> MxfDemuxer<R> {
    /// Open an MXF file.
    ///
    /// # Errors
    ///
    /// [`VideoError::Container`] for a file that does not start with a partition
    /// pack, describes no essence, or stores several tracks of one essence
    /// container in one piece each, and [`VideoError::Io`] for a reader failure.
    pub fn open(source: R) -> VideoResult<Self> {
        let mut source = Source::new(source)?;
        let parts = partition::read(&mut source)?;
        if parts.metadata.is_empty() {
            return Err(malformed("no partition pack at the start"));
        }
        let (sets, essence) = parts
            .metadata
            .iter()
            .map(|sets| (sets, sets.tracks()))
            .find(|(_, tracks)| !tracks.is_empty())
            .ok_or_else(|| malformed("no track with essence in this file"))?;

        let mut containers = containers(&essence, sets, parts.spans, parts.index);
        // The index has one unit for all the tracks of a container, so it does
        // not say where the frames of each are.
        if containers.iter().any(|container| {
            let mut slots = container.slots.iter();
            container.slots.len() > 1 && slots.any(|&at| essence[at].clip_wrapped == Some(true))
        }) {
            return Err(malformed(
                "several tracks share an essence container, and not frame by frame",
            ));
        }
        let mut essence = essence;
        for container in &containers {
            for &slot in &container.slots {
                if let Track::Video(video) = &mut essence[slot].track
                    && video.frame_count.is_none()
                {
                    video.frame_count = container.index.len();
                }
            }
        }
        let mut coded: Vec<_> = essence.iter().map(|_| None).collect();
        for container in &mut containers {
            let clip = container.first_clip(&mut source, &essence)?;
            for &slot in &container.slots {
                coded[slot] = describe(&mut source, container, &essence, slot, clip)?;
                if let Some((stream, _)) = &coded[slot]
                    && let Track::Video(video) = &mut essence[slot].track
                {
                    let stated = (video.bit_depth, video.chroma);
                    *video = video.clone().with_codec_config(stream.config().clone());
                    video.bit_depth = video.bit_depth.or(stated.0);
                    video.chroma = video.chroma.or(stated.1);
                }
            }
        }
        Ok(Self {
            source,
            metadata: sets.metadata(&essence),
            tracks: essence.iter().map(|track| track.track.clone()).collect(),
            units: vec![0; essence.len()],
            essence,
            containers,
            coded,
            is_reported: false,
        })
    }
}

/// Reads what the file does not say about an H.264 or HEVC track out of its frames. `None` for
/// any other track, and for one whose frames cannot be told apart.
fn describe<R: Read + Seek>(
    source: &mut Source<R>,
    container: &Container,
    essence: &[EssenceTrack],
    slot: usize,
    clip: Option<Clip>,
) -> VideoResult<Option<(NalStream, Ahead)>> {
    let Some(video) = essence[slot].track.as_video() else {
        return Ok(None);
    };
    if clip.is_some() && container.index.is_empty() {
        return Ok(None);
    }
    let start = container.ahead_from(0);
    let mut ahead = start;
    let stream = NalStream::open(video.codec, &[], |unit, most| {
        container.read_ahead(source, essence, slot, clip, &mut ahead, unit, most)
    })?;
    Ok(stream.map(|stream| (stream, start)))
}

/// Whether a footer or a random index pack comes after `position`, which only a file that was
/// written to its end has.
fn is_finished<R: Read + Seek>(source: &mut Source<R>, mut position: u64) -> VideoResult<bool> {
    const FOOTER: u8 = 0x04;

    while let Some(klv) = source.klv(position, u64::MAX)? {
        if klv.is_random_index() || (klv.is_partition() && klv.key[13] == FOOTER) {
            return Ok(true);
        }
        position = klv.end;
    }
    Ok(false)
}

/// Sort the tracks, the partitions, and the index by essence container.
fn containers(
    essence: &[EssenceTrack],
    sets: &Sets,
    spans: Vec<Span>,
    index: Vec<Segment>,
) -> Vec<Container> {
    let mut out: Vec<(u32, Container)> = Vec::new();
    for (slot, track) in essence.iter().enumerate() {
        if let Some((_, container)) = out.iter_mut().find(|(sid, _)| *sid == track.body_sid) {
            container.slots.push(slot);
            continue;
        }
        let container = Container {
            slots: vec![slot],
            spans: Vec::new(),
            index: IndexTable::default(),
            duration: None,
            rate: None,
            position: 0,
            span: 0,
            clip: None,
            is_short: false,
            in_parts: None,
            samples_before: 0,
        };
        out.push((track.body_sid, container));
    }
    for (sid, container) in &mut out {
        container.spans = spans
            .iter()
            .filter(|span| span.body_sid == *sid)
            .copied()
            .collect();
        container.rewind();
        let segments: Vec<_> = index
            .iter()
            .filter(|segment| match segment.body_sid {
                0 => sets.body_of_index(segment.index_sid) == Some(*sid),
                body => body == *sid,
            })
            .cloned()
            .collect();
        let video = container
            .slots
            .iter()
            .find(|&&slot| essence[slot].track.as_video().is_some());
        container.rate = match video {
            Some(&slot) => Some(essence[slot].edit_rate),
            None => segments.iter().find_map(|segment| {
                segment
                    .rate
                    .filter(|&(units, seconds)| units != 0 && seconds != 0)
            }),
        };
        container.index = IndexTable::new(segments);
        let least = container.index.len().unwrap_or(1);
        let duration = essence[container.slots[0]].duration;
        container.duration = duration.filter(|&frames| frames >= least);
    }
    out.into_iter().map(|(_, container)| container).collect()
}

impl Container {
    fn rewind(&mut self) {
        self.clip = None;
        self.is_short = false;
        self.samples_before = 0;
        self.go_to(0);
    }

    /// Go to the start of span `at`.
    fn go_to(&mut self, at: usize) {
        self.span = at;
        self.position = self.spans.get(at).map_or(0, |span| span.start);
    }

    /// Where the next item is, or `None` when all have been read.
    fn next_position(&self) -> Option<u64> {
        self.spans.get(self.span).map(|_| self.position)
    }

    /// The next element of a track in this container, with its track.
    ///
    /// Leaves the position behind the element, which can run past the end of a
    /// recording that was cut off.
    fn next_element<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        essence: &[EssenceTrack],
    ) -> VideoResult<Option<(usize, Klv)>> {
        let (mut span, mut position) = (self.span, self.position);
        let found = self.element_from(source, essence, &mut span, &mut position);
        (self.span, self.position) = (span, position);
        found
    }

    /// The same from another place, which this moves on.
    fn element_from<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        essence: &[EssenceTrack],
        at: &mut usize,
        position: &mut u64,
    ) -> VideoResult<Option<(usize, Klv)>> {
        while let Some(span) = self.spans.get(*at) {
            let Some(klv) = source.klv(*position, span.end)? else {
                *at += 1;
                *position = self.spans.get(*at).map_or(0, |span| span.start);
                continue;
            };
            *position = klv.end;
            if let Some(slot) = self.slot_of(&klv, essence) {
                return Ok(Some((slot, klv)));
            }
        }
        Ok(None)
    }

    /// Reading ahead from the current position, where the next element of the track is number
    /// `unit`.
    fn ahead_from(&self, unit: u64) -> Ahead {
        Ahead {
            span: self.span,
            position: self.position,
            unit,
            last: None,
        }
    }

    /// At most `most` bytes from the start of frame `unit` of a track, or `None` past the last
    /// one. The numbers never go down, except to a frame that was just read.
    #[expect(clippy::too_many_arguments)]
    fn read_ahead<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        essence: &[EssenceTrack],
        slot: usize,
        clip: Option<Clip>,
        ahead: &mut Ahead,
        unit: u64,
        most: usize,
    ) -> VideoResult<Option<Vec<u8>>> {
        let (start, end) = if let Some(clip) = clip {
            let Some((start, end)) = self.frame_in(clip, unit) else {
                return Ok(None);
            };
            (clip.start + start, clip.start + end)
        } else {
            while ahead.unit <= unit {
                let Ahead { span, position, .. } = ahead;
                let Some((found, klv)) = self.element_from(source, essence, span, position)? else {
                    return Ok(None);
                };
                if found == slot {
                    ahead.last = Some(klv);
                    ahead.unit += 1;
                }
            }
            match &ahead.last {
                Some(klv) if klv.end <= source.len() => (klv.value, klv.end),
                _ => return Ok(None),
            }
        };
        let most = u64::try_from(most).unwrap_or(u64::MAX);
        source
            .read(start, end.min(start.saturating_add(most)))
            .map(Some)
    }

    /// How many frames there are at least by both the index and the track, for a track in one
    /// piece. `None` if the track does not say. The index alone can state too many, and no
    /// frame may be left out for that.
    fn promised(&self) -> Option<u64> {
        self.duration
            .map(|frames| frames.min(self.index.promised()))
    }

    /// Where frame `unit` starts and ends in a clip, by the index. `None` for one that is not
    /// in the clip, or not whole, or whose end is not known.
    fn frame_in(&self, clip: Clip, unit: u64) -> Option<(u64, u64)> {
        let len = clip.end.saturating_sub(clip.start);
        let start = self.index.offset(unit)?.checked_sub(clip.stream)?;
        let next = unit.checked_add(1)?;
        let end = match self.index.offset(next) {
            Some(end) if end >= clip.stream => end - clip.stream,
            // The last frame goes on to the end of the clip. Behind the last one that a
            // damaged index has, there are more.
            None if self.promised().is_some_and(|frames| next < frames) => return None,
            _ if clip.is_cut_off => return None,
            _ => len,
        };
        if clip.is_cut_off && end > len {
            return None;
        }
        let end = end.min(len);
        (start < end).then_some((start, end))
    }

    /// Whether frames are missing when `unit` is the first that is not in `clip`, and no other
    /// clip has it. If the track does not say how many it has, this goes by the index alone:
    /// every frame has come out by then, and the last may have others behind it.
    fn misses(&self, clip: Clip, unit: u64) -> bool {
        let promised = self.promised().unwrap_or(self.index.promised());
        if promised == 0 {
            // Units of one size, whose number only the length of the clip says.
            return clip.is_cut_off;
        }
        // An entry for the end of the clip is of no frame.
        let len = clip.end.saturating_sub(clip.start);
        let end = clip.stream.saturating_add(len);
        let is_end = unit + 1 == promised && self.index.offset(unit) == Some(end);
        unit < promised && (clip.is_cut_off || !is_end)
    }

    /// The clip that `klv` is, or `None` if it is one frame.
    fn clip_of(&mut self, slot: usize, klv: &Klv, track: &EssenceTrack, len: u64) -> Option<Clip> {
        let is_clip = self.is_clip(klv, track);
        let span = self.spans.get(self.span)?;
        is_clip.then_some(Clip {
            slot,
            start: klv.value,
            end: klv.end.min(len),
            is_cut_off: klv.end > len,
            stream: span.body_offset,
        })
    }

    /// Goes to the start, and tells which clip is there, unless the first element is a frame.
    fn first_clip<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        essence: &[EssenceTrack],
    ) -> VideoResult<Option<Clip>> {
        self.rewind();
        let mut clip = None;
        if let Some((slot, klv)) = self.next_element(source, essence)? {
            // Whatever the label says, the only element has all the frames, if the track has
            // several by its own duration too. A damaged index can be too short to tell by the
            // size of the first.
            if self.in_parts.is_none()
                && self.slots.len() == 1
                && self.promised().is_some_and(|frames| frames > 1)
                && self.index.offset(1).is_none()
            {
                let (mut span, mut position) = (self.span, self.position);
                let next = self.element_from(source, essence, &mut span, &mut position)?;
                self.in_parts = next.is_none().then_some(true);
            }
            clip = self.clip_of(slot, &klv, &essence[slot], source.len());
        }
        self.rewind();
        Ok(clip)
    }

    /// The bytes of essence in this container.
    fn size(&self) -> u64 {
        let ends = self.spans.iter().map(|span| {
            let size = span.end.saturating_sub(span.start);
            span.body_offset.saturating_add(size)
        });
        ends.max().unwrap_or(0)
    }

    /// The track that `klv` is an element of.
    fn slot_of(&self, klv: &Klv, essence: &[EssenceTrack]) -> Option<usize> {
        let number = klv.element()?;
        match self.slots[..] {
            // Some writers leave the number of an only track out.
            [only] if essence[only].number == [0; 4] => Some(only),
            _ => self
                .slots
                .iter()
                .copied()
                .find(|&slot| essence[slot].number == number),
        }
    }

    /// Whether the elements of this container are read in parts, because one is
    /// more than one frame of its track, or can be.
    ///
    /// `first` is the first element. Later ones are not asked, because frames
    /// differ in size.
    fn is_clip(&mut self, first: &Klv, track: &EssenceTrack) -> bool {
        if let Some(known) = self.in_parts {
            return known;
        }
        let in_parts = self.is_first_a_clip(first, track);
        self.in_parts = Some(in_parts);
        in_parts
    }

    fn is_first_a_clip(&self, klv: &Klv, track: &EssenceTrack) -> bool {
        if track.clip_wrapped == Some(true) {
            return true;
        }
        if self.slots.len() > 1 {
            return false;
        }
        // PCM can be split anywhere, whatever an element of it stands for.
        if track.sample_size.is_some() {
            return true;
        }
        // Labels are wrong about this in the OP-Atom files of some writers. An
        // element of one frame fits into the first unit of the index, so one
        // that does not is a whole track.
        self.index
            .offset(1)
            .zip(self.index.offset(0))
            .and_then(|(next, first)| next.checked_sub(first))
            .is_some_and(|size| size != 0 && klv.len() > size)
    }

    /// Whether something of an element can be read in a file of `len` bytes: all of it, or a
    /// sample where it is read in parts. Pictures in one piece have errors of their own.
    fn is_readable(&self, klv: &Klv, track: &EssenceTrack, len: u64) -> bool {
        let least = track.sample_size.map_or(0, u64::from);
        let is_in_parts = self.in_parts == Some(true);
        klv.end <= len || (is_in_parts && len.saturating_sub(klv.value) >= least)
    }

    /// The first sample of content package `package`, for PCM at `time_base`.
    ///
    /// A package rarely holds a whole number of samples on average, and writers
    /// spread the rest by rounding to the nearest.
    fn first_sample(&self, package: u64, time_base: URational) -> u64 {
        let Some((units, seconds)) = self.rate else {
            return 0;
        };
        let up = u128::from(package) * u128::from(seconds) * u128::from(time_base.denominator);
        let down = u128::from(units) * u128::from(time_base.numerator);
        u64::try_from(up.saturating_mul(2).saturating_add(down) / (2 * down)).unwrap_or(u64::MAX)
    }

    /// The last content package at or before `sample`.
    fn package_of_sample(&self, sample: i64, time_base: URational) -> i64 {
        let Some((units, seconds)) = self.rate else {
            return 0;
        };
        let down = i128::from(seconds) * i128::from(time_base.denominator);
        let package = i128::from(sample)
            .saturating_mul(i128::from(units) * i128::from(time_base.numerator))
            .div_euclid(down);
        let package = i64::try_from(package.max(0)).unwrap_or(i64::MAX);
        // The start of the next one can be rounded down to this sample.
        let next = package.saturating_add(1);
        if i128::from(self.first_sample(next as u64, time_base)) <= i128::from(sample) {
            next
        } else {
            package
        }
    }

    /// Move to stored unit `package`, or to the last one before it that exists.
    /// Returns the unit moved to.
    fn go_to_package<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        package: u64,
    ) -> VideoResult<u64> {
        if self.go_by_index(source, package)? {
            return Ok(package);
        }
        self.walk_to_package(source, package)
    }

    /// Move to stored unit `package`, if the index knows where it is.
    fn go_by_index<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        package: u64,
    ) -> VideoResult<bool> {
        if let Some(offset) = self.index.offset(package)
            && let Some(at) = self.spans.iter().rposition(|s| s.body_offset <= offset)
        {
            let span = self.spans[at];
            let position = span.start.saturating_add(offset - span.body_offset);
            if source
                .klv(position, span.end)?
                .is_some_and(|klv| klv.is_essence())
            {
                self.span = at;
                self.position = position;
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Find a unit without an index, by counting from the start.
    fn walk_to_package<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        package: u64,
    ) -> VideoResult<u64> {
        // Every package starts with the same key.
        let mut first = None;
        let mut found: Option<(u64, usize, u64)> = None;
        'spans: for (at, span) in self.spans.iter().enumerate() {
            let mut position = span.start;
            while let Some(klv) = source.klv(position, span.end)? {
                position = klv.end;
                if !klv.is_essence() || *first.get_or_insert(klv.key) != klv.key {
                    continue;
                }
                let count = found.map_or(0, |(count, ..)| count + 1);
                found = Some((count, at, klv.start));
                if count == package {
                    break 'spans;
                }
            }
        }
        let Some((count, span, position)) = found else {
            self.rewind();
            return Ok(0);
        };
        self.span = span;
        self.position = position;
        Ok(count)
    }
}

impl<R: Read + Seek + Send> MxfDemuxer<R> {
    /// The next packet of container `at`, or `None` when it has no more.
    fn read_container(&mut self, at: usize) -> VideoResult<Option<Packet>> {
        loop {
            if let Some(clip) = self.containers[at].clip {
                match self.read_clip(at, clip)? {
                    Some(packet) => return Ok(Some(packet)),
                    None => {
                        self.containers[at].clip = None;
                        continue;
                    }
                }
            }
            let container = &mut self.containers[at];
            let Some((slot, klv)) = container.next_element(&mut self.source, &self.essence)? else {
                // Reported once. This container is not asked again.
                if std::mem::take(&mut container.is_short) {
                    self.is_reported = true;
                    return Err(malformed(
                        "frames are missing at the end of a track that is stored in one piece, \
                         because its index table is damaged or the file was cut off",
                    ));
                }
                return Ok(None);
            };
            let track = &self.essence[slot];
            let unit = self.units[slot];
            container.clip = container.clip_of(slot, &klv, track, self.source.len());
            if container.clip.is_some() {
                continue;
            }
            if klv.end > self.source.len() {
                // The recording was cut off here.
                container.span = container.spans.len();
                return Ok(None);
            }
            let count = match track.sample_size {
                Some(size) => klv.len() / u64::from(size),
                None => 1,
            };
            self.units[slot] = unit.saturating_add(count);
            if klv.len() == 0 {
                if let Some((stream, _)) = &mut self.coded[slot] {
                    stream.advance();
                }
                continue;
            }
            let data = self.source.read(klv.value, klv.end)?;
            return self.packet(at, slot, unit, count, None, data).map(Some);
        }
    }

    /// Whether a track has no whole element because the file was cut off.
    ///
    /// This looks at the start of each container, and not at the packets that came out, so it is
    /// the same after a seek. A track that states a duration of 0 has lost nothing. A track can
    /// also be declared and never written. The end of a finished file tells that apart, and so
    /// does an element of another track that comes again, whole or not: by then, each track had
    /// its turn. Without either, only pictures and sound count as lost, because not every
    /// recorder that declares a data track writes it. A first element that is cut off counts for
    /// every track.
    fn has_lost_track(&mut self) -> VideoResult<bool> {
        let mut is_complete = false;
        'containers: for container in &self.containers {
            let mut missing = container.slots.clone();
            let mut cut_off = None;
            let mut position = container.spans.first().map_or(0, |span| span.start);
            let mut span = 0;
            while let Some((slot, klv)) =
                container.element_from(&mut self.source, &self.essence, &mut span, &mut position)?
            {
                if klv.len() == 0 {
                    continue;
                }
                let Some(at) = missing.iter().position(|&other| other == slot) else {
                    continue 'containers;
                };
                if !container.is_readable(&klv, &self.essence[slot], self.source.len()) {
                    cut_off = Some(slot);
                    break;
                }
                missing.swap_remove(at);
                if missing.is_empty() {
                    continue 'containers;
                }
            }
            missing.retain(|&slot| {
                let track = &self.essence[slot];
                let is_data = matches!(track.track, Track::Other(_));
                track.duration != Some(0) && (cut_off == Some(slot) || !is_data)
            });
            if missing.is_empty() {
                continue;
            }
            if cut_off.is_some() {
                return Ok(true);
            }
            // The same for all containers, so the file is asked once.
            if !is_complete {
                let spans = self.containers.iter().flat_map(|other| &other.spans);
                let end = spans.map(|span| span.end).max().unwrap_or(0);
                is_complete = is_finished(&mut self.source, end)?;
                if !is_complete {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// The next part of a clip, or `None` at its end.
    fn read_clip(&mut self, at: usize, clip: Clip) -> VideoResult<Option<Packet>> {
        let container = &mut self.containers[at];
        let unit = self.units[clip.slot];
        let len = clip.end.saturating_sub(clip.start);
        let (start, end, count) = if let Some(size) = self.essence[clip.slot].sample_size {
            let size = u64::from(size);
            // After a seek, the first unit can be anywhere in the clip.
            let start = unit
                .saturating_sub(container.samples_before)
                .saturating_mul(size);
            let count = (len.saturating_sub(start) / size).min(PCM_SAMPLES);
            if count == 0 {
                container.samples_before += len / size;
            }
            (start, start.saturating_add(count * size), count)
        } else if container.index.is_empty() {
            // Reported once. The next call goes on behind the clip.
            container.clip = None;
            self.is_reported = true;
            return Err(malformed(
                "a track is stored in one piece, and no index table says where its frames are",
            ));
        } else {
            let Some((start, end)) = container.frame_in(clip, unit) else {
                container.is_short = container.misses(clip, unit);
                return Ok(None);
            };
            (start, end, 1)
        };
        if start >= end {
            return Ok(None);
        }
        let data = self.source.read(clip.start + start, clip.start + end)?;
        self.units[clip.slot] = unit + count;
        self.packet(at, clip.slot, unit, count, Some(clip), data)
            .map(Some)
    }

    /// Wrap `data`, which is `count` units of a track from `unit` on, and of `clip` if it is
    /// stored in one.
    fn packet(
        &mut self,
        at: usize,
        slot: usize,
        unit: u64,
        count: u64,
        clip: Option<Clip>,
        data: Vec<u8>,
    ) -> VideoResult<Packet> {
        let track = &self.essence[slot];
        let index = &self.containers[at].index;
        let stored = i64::try_from(unit).unwrap_or(i64::MAX);

        let mut packet = Packet::new(track.track.id(), data);
        packet.duration = Some(count);
        packet.pts = Some(stored);
        packet.dts = Some(stored);
        packet.is_keyframe = true;
        if track.track.as_video().is_some() && !track.is_intra {
            packet.pts = index.display_time(unit);
            packet.dts = Some(index.decode_time(unit));
            packet.is_keyframe = index.is_sync(unit).unwrap_or(unit == 0);
        }
        if let Some((stream, _)) = &mut self.coded[slot] {
            // The frame itself tells what it is, whatever the index says.
            packet.is_keyframe = stream.is_start(&packet.data);
            packet.data = stream.into_packet(packet.data);
            let place = if index.states_order() {
                Ok((packet.pts, packet.is_keyframe))
            } else {
                self.place(at, slot, unit, clip, None)
            };
            // Also after an error, so that the next packet gets its own time.
            if let Some((stream, _)) = &mut self.coded[slot] {
                stream.advance();
            }
            (packet.pts, packet.is_keyframe) = place?;
        }
        Ok(packet)
    }

    /// When the next frame of an H.264 or HEVC track, which is number `unit`, is shown, by the
    /// bitstream, and whether decoding can start on it. A seek gives the bytes it has `left`
    /// to read, and gets a time only for a frame that decoding can start on.
    fn place(
        &mut self,
        at: usize,
        slot: usize,
        unit: u64,
        clip: Option<Clip>,
        left: Option<&mut u64>,
    ) -> VideoResult<(Option<i64>, bool)> {
        let Some((stream, ahead)) = &mut self.coded[slot] else {
            return Ok((None, false));
        };
        let container = &self.containers[at];
        let read = |unit, most| {
            let (source, essence) = (&mut self.source, &self.essence);
            container.read_ahead(source, essence, slot, clip, ahead, unit, most)
        };
        let place = match left {
            None => stream.place(read)?,
            Some(left) => match stream.place_start(left, read)? {
                Some(place) => place,
                None => return Ok((None, false)),
            },
        };
        // The label of an AVC-Intra track tells that nothing is moved, also where its
        // parameter sets are missing.
        let stored = self.essence[slot].is_intra.then_some(unit);
        let shown = place.shown.or(stored);
        let shown = shown.map(|at| i64::try_from(at).unwrap_or(i64::MAX));
        Ok((shown, place.is_start))
    }

    /// Prepares the H.264 or HEVC track `slot` for reading on from frame `unit`, which is the
    /// next in container `at`.
    fn restart(&mut self, at: usize, slot: usize, unit: u64) {
        self.units[slot] = unit;
        if let Some((stream, ahead)) = &mut self.coded[slot] {
            stream.restart(unit);
            *ahead = self.containers[at].ahead_from(unit);
        }
    }

    /// The last frame of an H.264 or HEVC track that is shown at `time` or before, and that
    /// decoding can start on, or the first frame. Leaves the container at any place.
    ///
    /// The index says which to look at, and each has to confirm it, for which `left` bytes may
    /// be read. Without an index only an
    /// intra track has any but the first.
    fn find_start(
        &mut self,
        at: usize,
        slot: usize,
        clip: Option<Clip>,
        time: i64,
        left: &mut u64,
    ) -> VideoResult<u64> {
        let container = &mut self.containers[at];
        let candidates: Vec<_> = if container.index.is_empty() {
            let is_intra = self.essence[slot].is_intra && clip.is_none();
            let target = u64::try_from(time).unwrap_or(0);
            is_intra
                .then(|| container.go_to_package(&mut self.source, target))
                .into_iter()
                .collect::<VideoResult<_>>()?
        } else {
            let starts = container.index.starts_back_from(time, container.size());
            starts.take(SEEK_FRAMES).collect()
        };
        for unit in candidates {
            let container = &mut self.containers[at];
            if clip.is_none()
                && !container.index.is_empty()
                && !container.go_by_index(&mut self.source, unit)?
            {
                continue;
            }
            self.restart(at, slot, unit);
            let (by_stream, is_start) = self.place(at, slot, unit, clip, Some(&mut *left))?;
            let index = &self.containers[at].index;
            let shown = if index.states_order() {
                index.display_time(unit)
            } else {
                by_stream.or(i64::try_from(unit).ok())
            };
            if is_start && shown.is_some_and(|shown| shown <= time) {
                return Ok(unit);
            }
        }
        Ok(0)
    }

    /// Move container `at` to `time`, in ticks of the track `slot` in it. Returns
    /// where that track landed. `left` is how many bytes may be read to find a start.
    fn seek_container(
        &mut self,
        at: usize,
        slot: usize,
        time: i64,
        left: &mut u64,
    ) -> VideoResult<i64> {
        let container = &mut self.containers[at];
        let clip = container.first_clip(&mut self.source, &self.essence)?;
        let wrapped = clip.is_some();
        // Land where the pictures can be decoded from, whichever track asks.
        let is_video = |slot: usize| self.essence[slot].track.as_video().is_some();
        let video = container.slots.iter().copied().find(|&at| is_video(at));
        let time_base = |slot: usize| self.essence[slot].track.time_base();

        let target = time.max(0);
        let is_pcm = self.essence[slot].sample_size.is_some();
        let landed = if wrapped && is_pcm {
            // Every sample is a place to start. The end of the track is, too.
            let last = self.essence[slot].duration.and_then(|units| {
                let ticks = i64::try_from(units).ok()?;
                let from = crate::header::seconds(self.essence[slot].edit_rate);
                Some(
                    rescale(ticks, from, time_base(slot))
                        .saturating_sub(1)
                        .max(0),
                )
            });
            last.map_or(target, |last| target.min(last)) as u64
        } else {
            let package = if is_pcm {
                container.package_of_sample(target, time_base(slot))
            } else {
                target
            };
            let package = match video {
                Some(video) if self.coded[video].is_some() => {
                    let package = self.find_start(at, video, clip, package, left)?;
                    self.containers[at].rewind();
                    package
                }
                Some(video) if !self.essence[video].is_intra => {
                    if container.index.has_entries() {
                        container.index.sync_at_or_before(package)
                    } else if container.index.is_empty() {
                        0
                    } else {
                        package as u64
                    }
                }
                _ => package as u64,
            };
            let container = &mut self.containers[at];
            let package = match container.index.len() {
                Some(count) => package.min(count - 1),
                None => package,
            };
            if wrapped {
                package
            } else {
                container.go_to_package(&mut self.source, package)?
            }
        };

        for position in 0..self.containers[at].slots.len() {
            let container = &self.containers[at];
            let other = container.slots[position];
            let essence = &self.essence[other];
            let unit = if wrapped || essence.sample_size.is_none() {
                landed
            } else {
                container.first_sample(landed, essence.track.time_base())
            };
            self.restart(at, other, unit);
        }
        let unit = self.units[slot];
        let stored = i64::try_from(unit).unwrap_or(i64::MAX);
        let index = &self.containers[at].index;
        if self.coded[slot].is_some() && !index.states_order() {
            let (shown, _) = self.place(at, slot, unit, clip, None)?;
            return Ok(shown.unwrap_or(stored));
        }
        if self.essence[slot].track.as_video().is_none() || self.essence[slot].is_intra {
            return Ok(stored);
        }
        Ok(index.display_time(unit).unwrap_or(index.decode_time(unit)))
    }
}

fn malformed(message: &str) -> VideoError {
    VideoError::container(CONTAINER_NAME, message)
}

/// `time` in ticks of `time_base`, rounded down.
fn duration_to_ticks(time: Duration, time_base: URational) -> i64 {
    let ticks = time.as_nanos().saturating_mul(time_base.denominator.into())
        / (u128::from(time_base.numerator.max(1)) * 1_000_000_000);
    i64::try_from(ticks).unwrap_or(i64::MAX)
}

/// `ticks` of `from`, in ticks of `to`, rounded down.
fn rescale(ticks: i64, from: URational, to: URational) -> i64 {
    let up = i128::from(from.numerator) * i128::from(to.denominator);
    let down = i128::from(from.denominator) * i128::from(to.numerator);
    let there = i128::from(ticks).saturating_mul(up).div_euclid(down.max(1));
    i64::try_from(there).unwrap_or(i64::MAX)
}

impl<R: Read + Seek + Send> Demuxer for MxfDemuxer<R> {
    fn container(&self) -> ContainerId {
        ContainerId::Mxf
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &VideoMetadata {
        &self.metadata
    }

    fn next_packet(&mut self) -> VideoResult<Option<Packet>> {
        // The container that comes first in the file, as it was written.
        while let Some((at, _)) = self
            .containers
            .iter()
            .enumerate()
            .filter_map(|(at, container)| Some((at, container.next_position()?)))
            .min_by_key(|&(_, position)| position)
        {
            if let Some(packet) = self.read_container(at)? {
                return Ok(Some(packet));
            }
        }
        if !std::mem::replace(&mut self.is_reported, true) && self.has_lost_track()? {
            return Err(malformed(
                "a track has no whole frame in this file, which may be cut off",
            ));
        }
        Ok(None)
    }

    /// Both modes land on the same packet: a decoder cannot resume anywhere
    /// else. A track that is stored in one piece with pictures lands with them,
    /// so a seek of a sound track can land up to a keyframe interval early.
    fn seek(&mut self, track: TrackId, to: SeekTo, _mode: SeekMode) -> VideoResult<i64> {
        let Some(slot) = self.tracks.iter().position(|t| t.id() == track) else {
            return Err(VideoError::NoSuchTrack { id: track });
        };
        let time_base = self.tracks[slot].time_base();
        let target = match to {
            SeekTo::Timestamp(timestamp) => timestamp,
            SeekTo::Time(time) => duration_to_ticks(time, time_base),
            other => {
                return Err(VideoError::container(
                    CONTAINER_NAME,
                    format!("unsupported seek target: {other:?}"),
                ));
            }
        };
        let home = self
            .containers
            .iter()
            .position(|container| container.slots.contains(&slot))
            .filter(|&at| !self.containers[at].spans.is_empty())
            .ok_or_else(|| malformed("track has no packets to seek within"))?;
        self.is_reported = false;
        let mut left = SEEK_BYTES;
        let landed = self.seek_container(home, slot, target, &mut left)?;
        for at in 0..self.containers.len() {
            if at != home {
                let other = self.containers[at].slots[0];
                let there = rescale(landed, time_base, self.tracks[other].time_base());
                self.seek_container(at, other, there, &mut left)?;
            }
        }
        Ok(landed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(rate: (u32, u32)) -> Container {
        Container {
            slots: vec![0],
            spans: Vec::new(),
            index: IndexTable::default(),
            duration: None,
            rate: Some(rate),
            position: 0,
            span: 0,
            clip: None,
            is_short: false,
            in_parts: None,
            samples_before: 0,
        }
    }

    #[test]
    fn samples_spread_over_packages_as_writers_do_it() {
        let ntsc = container((30_000, 1001));
        let hz = URational::new(1, 48_000);
        let starts: Vec<_> = (0..6).map(|at| ntsc.first_sample(at, hz)).collect();
        assert_eq!(starts, [0, 1602, 3203, 4805, 6406, 8008]);
        for (package, &start) in (0i64..).zip(&starts) {
            let start = start as i64;
            assert_eq!(ntsc.package_of_sample(start, hz), package);
            assert_eq!(ntsc.package_of_sample(start + 1, hz), package);
            if package > 0 {
                assert_eq!(ntsc.package_of_sample(start - 1, hz), package - 1);
            }
        }
        assert_eq!(ntsc.package_of_sample(-5, hz), 0);
        assert!(ntsc.package_of_sample(i64::MAX, hz) > 0);
    }

    #[test]
    fn times_convert_between_tracks() {
        let frames = URational::new(1001, 30_000);
        let samples = URational::new(1, 48_000);
        assert_eq!(rescale(30, frames, samples), 48_048);
        assert_eq!(rescale(48_047, samples, frames), 29);
        assert_eq!(duration_to_ticks(Duration::from_millis(1_001), frames), 30);
        assert_eq!(duration_to_ticks(Duration::MAX, samples), i64::MAX);
    }
}
