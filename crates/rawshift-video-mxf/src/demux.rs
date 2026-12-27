//! The MXF demuxer.

use std::io::{Read, Seek};
use std::time::Duration;

use rawshift_core::metadata::URational;
use rawshift_video_core::{
    ContainerId, Demuxer, Packet, SeekMode, SeekTo, Track, TrackId, VideoError, VideoMetadata,
    VideoResult,
};

use crate::header::{EssenceTrack, Sets};
use crate::index::{IndexTable, Segment};
use crate::klv::{Klv, Source};
use crate::partition::{self, Span};

/// The name that appears in [`VideoError::Container`] messages.
const CONTAINER_NAME: &str = "MXF";

/// How many samples a packet holds at most, for PCM that is read in parts.
const PCM_SAMPLES: u64 = 4096;

/// A demuxer for MXF files.
///
/// Opening reads the header metadata and the index tables, and not the essence.
/// Frames are read on demand.
pub struct MxfDemuxer<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    essence: Vec<EssenceTrack>,
    containers: Vec<Container>,
    /// The next unit of each track: a sample for PCM, and otherwise an element.
    units: Vec<u64>,
    metadata: VideoMetadata,
}

/// One essence container, which a file spreads over its partitions.
struct Container {
    /// The tracks in it, as positions in [`MxfDemuxer::essence`].
    slots: Vec<usize>,
    spans: Vec<Span>,
    index: IndexTable,
    /// Content packages per second, as a fraction.
    rate: Option<(u32, u32)>,
    /// The next item to read, and the span it is in.
    position: u64,
    span: usize,
    clip: Option<Clip>,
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
    end: u64,
    /// Where the element starts in the stream that the index describes.
    stream: u64,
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

        let containers = containers(&essence, sets, parts.spans, parts.index);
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
        Ok(Self {
            source,
            metadata: sets.metadata(&essence),
            tracks: essence.iter().map(|track| track.track.clone()).collect(),
            units: vec![0; essence.len()],
            essence,
            containers,
        })
    }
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
            rate: None,
            position: 0,
            span: 0,
            clip: None,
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
    }
    out.into_iter().map(|(_, container)| container).collect()
}

impl Container {
    fn rewind(&mut self) {
        self.clip = None;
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
        while let Some(span) = self.spans.get(self.span) {
            let Some(klv) = source.klv(self.position, span.end)? else {
                self.go_to(self.span + 1);
                continue;
            };
            self.position = klv.end;
            if let Some(slot) = self.slot_of(&klv, essence) {
                return Ok(Some((slot, klv)));
            }
        }
        Ok(None)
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
                return Ok(package);
            }
        }
        self.walk_to_package(source, package)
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
                return Ok(None);
            };
            let track = &self.essence[slot];
            let unit = self.units[slot];
            if container.is_clip(&klv, track) {
                let span = container.spans[container.span];
                container.clip = Some(Clip {
                    slot,
                    start: klv.value,
                    end: klv.end.min(self.source.len()),
                    stream: span.body_offset,
                });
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
                continue;
            }
            let data = self.source.read(klv.value, klv.end)?;
            return Ok(Some(self.packet(at, slot, unit, count, data)));
        }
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
            return Err(malformed(
                "a track is stored in one piece, and no index table says where its frames are",
            ));
        } else {
            let place = |unit| {
                let offset = container.index.offset(unit)?;
                offset.checked_sub(clip.stream)
            };
            let Some(start) = place(unit) else {
                return Ok(None);
            };
            (start, place(unit + 1).unwrap_or(len).min(len), 1)
        };
        if start >= end {
            return Ok(None);
        }
        let data = self.source.read(clip.start + start, clip.start + end)?;
        self.units[clip.slot] = unit + count;
        Ok(Some(self.packet(at, clip.slot, unit, count, data)))
    }

    /// Wrap `data`, which is `count` units of a track from `unit` on.
    fn packet(&self, at: usize, slot: usize, unit: u64, count: u64, data: Vec<u8>) -> Packet {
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
        packet
    }

    /// Move container `at` to `time`, in ticks of the track `slot` in it. Returns
    /// where that track landed.
    fn seek_container(&mut self, at: usize, slot: usize, time: i64) -> VideoResult<i64> {
        let container = &mut self.containers[at];
        let time_base = |slot: usize| self.essence[slot].track.time_base();
        container.rewind();

        let wrapped = container
            .next_element(&mut self.source, &self.essence)?
            .is_some_and(|(slot, klv)| container.is_clip(&klv, &self.essence[slot]));
        container.rewind();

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
            // Land where the pictures can be decoded from, whichever track asks.
            let video = container
                .slots
                .iter()
                .find(|&&slot| self.essence[slot].track.as_video().is_some());
            let package = match video {
                Some(&video) if !self.essence[video].is_intra => {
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

        for &other in &container.slots {
            let essence = &self.essence[other];
            self.units[other] = if wrapped || essence.sample_size.is_none() {
                landed
            } else {
                container.first_sample(landed, time_base(other))
            };
        }
        let unit = self.units[slot];
        let shown = if self.essence[slot].track.as_video().is_some() && !self.essence[slot].is_intra
        {
            let index = &container.index;
            index.display_time(unit).unwrap_or(index.decode_time(unit))
        } else {
            i64::try_from(unit).unwrap_or(i64::MAX)
        };
        Ok(shown)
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
        let landed = self.seek_container(home, slot, target)?;
        for at in 0..self.containers.len() {
            if at != home {
                let other = self.containers[at].slots[0];
                let there = rescale(landed, time_base, self.tracks[other].time_base());
                self.seek_container(at, other, there)?;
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
            rate: Some(rate),
            position: 0,
            span: 0,
            clip: None,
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
