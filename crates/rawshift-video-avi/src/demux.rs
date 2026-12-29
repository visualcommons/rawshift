//! The AVI demuxer.

use std::io::{Read, Seek};
use std::time::Duration;

use rawshift_core::metadata::URational;
use rawshift_core::{MetadataNamespace, MetadataValue};
use rawshift_video_core::{
    ContainerId, Demuxer, NalStream, Packet, SeekMode, SeekTo, Track, TrackId, VideoError,
    VideoMetadata, VideoResult, VideoTrack,
};

use crate::header::{self, Stream};
use crate::index::{self, Layout, StreamIndex};
use crate::riff::{Source, u32_at};

/// The name that appears in [`VideoError::Container`] messages.
const CONTAINER_NAME: &str = "AVI";

/// A chunk id has two digits for the stream.
const MAX_STREAMS: usize = 100;

/// No text or header chunk comes near this size.
const MAX_HEADER: u32 = 1 << 20;

/// How many frames of a track one seek looks at to find one that decoding can start on.
const SEEK_FRAMES: usize = 4096;
/// How many bytes of frames one seek reads for that, in all tracks together.
const SEEK_BYTES: u64 = 256 << 20;

/// A demuxer for AVI files, OpenDML ones over 2 GB included.
///
/// Opening reads the headers and an index, and of an H.264 or HEVC stream the first frame,
/// or a few more until one has parameter sets. Frames are read on demand.
pub struct AviDemuxer<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    streams: Vec<Stream>,
    indices: Vec<StreamIndex>,
    /// What describes each H.264 or HEVC stream in place of the file.
    coded: Vec<Option<NalStream>>,
    /// The next sample of each track.
    cursors: Vec<usize>,
    metadata: VideoMetadata,
}

/// What the chunks outside of `movi` say.
#[derive(Default)]
struct Headers {
    streams: Vec<Stream>,
    layout: Layout,
    /// The frame duration in the main header, in microseconds.
    frame_micros: u32,
    /// When the file was recorded, which cameras write beside the headers.
    recorded: Option<String>,
    info: Vec<([u8; 4], String)>,
}

impl<R: Read + Seek + Send> AviDemuxer<R> {
    /// Open an AVI file.
    ///
    /// # Errors
    ///
    /// [`VideoError::Container`] for a file with no stream headers or no media
    /// list, and [`VideoError::Io`] for a reader failure.
    pub fn open(source: R) -> VideoResult<Self> {
        let mut source = Source::new(source)?;
        let mut headers = Headers::default();
        headers.file(&mut source)?;
        if headers.streams.is_empty() {
            return Err(malformed("no stream headers"));
        }
        if headers.layout.movies.is_empty() {
            return Err(malformed("no `movi` list"));
        }

        let indices = index::build(&mut source, &headers.streams, &headers.layout)?;
        let mut tracks = Vec::with_capacity(headers.streams.len());
        let mut coded = Vec::with_capacity(headers.streams.len());
        for (stream, index) in headers.streams.iter().zip(&indices) {
            let mut track = finish_track(stream, index);
            let described = match &mut track {
                Track::Video(video) => describe(&mut source, stream, index, video)?,
                _ => None,
            };
            tracks.push(track);
            coded.push(described);
        }
        Ok(Self {
            source,
            cursors: vec![0; tracks.len()],
            metadata: metadata(&headers, &tracks),
            tracks,
            streams: headers.streams,
            indices,
            coded,
        })
    }
}

/// Reads what the headers do not say about an H.264 or HEVC stream out of its frames, and
/// adds it to `track`. `None` for any other codec.
fn describe<R: Read + Seek>(
    source: &mut Source<R>,
    stream: &Stream,
    index: &StreamIndex,
    track: &mut VideoTrack,
) -> VideoResult<Option<NalStream>> {
    let coded = NalStream::open(track.codec, &stream.extra, |at, most| {
        read_start(source, index, at, most)
    })?;
    if let Some(coded) = &coded {
        *track = track.clone().with_codec_config(coded.config().clone());
    }
    Ok(coded)
}

/// At most `most` bytes of sample `at`, or `None` past the last one.
fn read_start<R: Read + Seek>(
    source: &mut Source<R>,
    index: &StreamIndex,
    at: u64,
    most: usize,
) -> VideoResult<Option<Vec<u8>>> {
    let sample = usize::try_from(at)
        .ok()
        .and_then(|at| index.samples.get(at));
    let Some(sample) = sample else {
        return Ok(None);
    };
    let size = u32::try_from(most).map_or(sample.size, |most| sample.size.min(most));
    source.read(sample.offset, size).map(Some)
}

fn malformed(message: &str) -> VideoError {
    VideoError::container(CONTAINER_NAME, message)
}

impl Headers {
    /// Walk the `RIFF` chunks: one, and in an OpenDML file one more per
    /// gigabyte.
    fn file<R: Read + Seek>(&mut self, source: &mut Source<R>) -> VideoResult<()> {
        let mut position = 0;
        while let Some(riff) = source.chunk(position, u64::MAX)? {
            let end = riff.list_end(source.len());
            if riff.id != *b"RIFF" || end - riff.body < 4 {
                break;
            }
            match &source.four(riff.body)? {
                b"AVI " | b"AVIX" => self.lists(source, riff.body + 4, end)?,
                _ => break,
            }
            position = end + (end & 1);
        }
        Ok(())
    }

    /// Read the chunks of one `RIFF` chunk.
    fn lists<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        mut position: u64,
        end: u64,
    ) -> VideoResult<()> {
        while let Some(chunk) = source.chunk(position, end)? {
            position = chunk.next();
            if chunk.id == *b"idx1" && self.layout.idx1.is_none() {
                self.layout.idx1 = Some((chunk.body, chunk.size));
            }
            let list_end = chunk.list_end(end);
            if chunk.id != *b"LIST" || list_end - chunk.body < 4 {
                continue;
            }
            let body = chunk.body + 4;
            match &source.four(chunk.body)? {
                b"hdrl" if self.streams.is_empty() => self.stream_lists(source, body, list_end)?,
                b"INFO" => self.info(source, body, list_end)?,
                b"movi" => {
                    self.layout.movies.push((chunk.body, list_end));
                    position = list_end + (list_end & 1);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Read `hdrl`: the main header, and a list per stream.
    fn stream_lists<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        mut position: u64,
        end: u64,
    ) -> VideoResult<()> {
        while let Some(chunk) = source.chunk(position, end)? {
            position = chunk.next();
            match &chunk.id {
                b"avih" => {
                    let header = source.read(chunk.body, chunk.size.min(MAX_HEADER))?;
                    self.frame_micros = u32_at(&header, 0).unwrap_or(0);
                }
                b"IDIT" => {
                    let date = source.read(chunk.body, chunk.size.min(MAX_HEADER))?;
                    self.recorded = text(&date);
                }
                b"LIST"
                    if chunk.end() <= end
                        && chunk.size >= 4
                        && source.four(chunk.body)? == *b"strl"
                        && self.streams.len() < MAX_STREAMS =>
                {
                    let stream = self.stream(source, chunk.body + 4, chunk.end())?;
                    self.streams.push(stream);
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Read one `strl` list.
    fn stream<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        mut position: u64,
        end: u64,
    ) -> VideoResult<Stream> {
        let (mut strh, mut strf, mut index) = (Vec::new(), Vec::new(), None);
        while let Some(chunk) = source.chunk(position, end)? {
            position = chunk.next();
            match &chunk.id {
                b"strh" => strh = source.read(chunk.body, chunk.size.min(MAX_HEADER))?,
                b"strf" => strf = source.read(chunk.body, chunk.size.min(MAX_HEADER))?,
                b"indx" => index = Some(source.read(chunk.body, chunk.size)?),
                _ => {}
            }
        }
        let slot = self.streams.len() as u32;
        let mut stream = header::stream(slot, self.frame_micros, &strh, &strf)
            .ok_or_else(|| malformed("a stream header is too short"))?;
        stream.index = index;
        Ok(stream)
    }

    /// Read an `INFO` list: one text per chunk.
    fn info<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        mut position: u64,
        end: u64,
    ) -> VideoResult<()> {
        while let Some(chunk) = source.chunk(position, end)? {
            position = chunk.next();
            if chunk.end() > end || chunk.size > MAX_HEADER {
                break;
            }
            let value = source.read(chunk.body, chunk.size)?;
            if let Some(value) = text(&value)
                && chunk.id.iter().all(u8::is_ascii_graphic)
            {
                self.info.push((chunk.id, value));
            }
        }
        Ok(())
    }
}

/// A zero-terminated text, or `None` for an empty one.
fn text(bytes: &[u8]) -> Option<String> {
    let bytes = bytes.split(|&byte| byte == 0).next()?.trim_ascii();
    (!bytes.is_empty()).then(|| String::from_utf8_lossy(bytes).into_owned())
}

/// The track of `stream`, with what only the index knows.
fn finish_track(stream: &Stream, index: &StreamIndex) -> Track {
    let mut track = stream.track.clone();
    let duration = Packet::timestamp_to_duration(index.end, track.time_base());
    match &mut track {
        Track::Video(video) => {
            video.duration = duration;
            video.frame_count = Some(index.samples.len() as u64);
        }
        Track::Audio(audio) => audio.duration = duration,
        Track::Other(other) => other.duration = duration,
        _ => {}
    }
    track
}

fn metadata(headers: &Headers, tracks: &[Track]) -> VideoMetadata {
    let mut out = VideoMetadata::default();
    out.container.container = Some(ContainerId::Avi);
    out.container.duration = tracks
        .iter()
        .filter_map(|track| match track {
            Track::Video(video) => video.duration,
            Track::Audio(audio) => audio.duration,
            Track::Other(other) => other.duration,
            _ => None,
        })
        .max();
    let created = headers.info.iter().find(|(id, _)| id == b"ICRD");
    out.container.creation_time = headers
        .recorded
        .clone()
        .or_else(|| created.map(|(_, value)| value.clone()));
    for (id, value) in &headers.info {
        out.push_container_entry(
            MetadataNamespace::Other,
            format!("riff.INFO.{}", id.escape_ascii()),
            MetadataValue::Text(value.clone()),
        );
    }
    out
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

impl<R: Read + Seek + Send> AviDemuxer<R> {
    /// The sample of the track in `slot` that a seek to `time` lands on, and its time: the
    /// last one that decoding can start on, or the first.
    ///
    /// For H.264 and HEVC a frame that the index marks has to say so itself, and is asked when
    /// it is shown. `left` is how many bytes may be read for that.
    fn landing(
        &mut self,
        slot: usize,
        time: i64,
        left: &mut u64,
    ) -> VideoResult<(usize, Option<i64>)> {
        let index = &self.indices[slot];
        let shown = |at: usize| index.samples.get(at).map(|sample| sample.time);
        let Some(coded) = &mut self.coded[slot] else {
            let at = index.sync_at_or_before(time);
            return Ok((at, shown(at)));
        };
        let mut read = |at, most| read_start(&mut self.source, index, at, most);
        for at in index.starts_back_from(time).take(SEEK_FRAMES) {
            coded.restart(at as u64);
            let Some(place) = coded.place_start(left, &mut read)? else {
                continue;
            };
            let time_shown = place.shown.map_or(shown(at), |at| shown(at as usize));
            if time_shown.is_some_and(|shown| shown <= time) {
                return Ok((at, time_shown));
            }
        }
        coded.restart(0);
        let place = coded.place(&mut read)?;
        Ok((0, shown(place.shown.unwrap_or(0) as usize)))
    }

    fn go_to(&mut self, slot: usize, at: usize) {
        self.cursors[slot] = at;
        if let Some(coded) = &mut self.coded[slot] {
            coded.restart(at as u64);
        }
    }
}

impl<R: Read + Seek + Send> Demuxer for AviDemuxer<R> {
    fn container(&self) -> ContainerId {
        ContainerId::Avi
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &VideoMetadata {
        &self.metadata
    }

    fn next_packet(&mut self) -> VideoResult<Option<Packet>> {
        // The sample that comes first in the file, as it was written.
        let next = self
            .indices
            .iter()
            .zip(&self.cursors)
            .enumerate()
            .filter_map(|(slot, (index, &cursor))| Some((slot, *index.samples.get(cursor)?)))
            .min_by_key(|(_, sample)| sample.offset);
        let Some((slot, sample)) = next else {
            return Ok(None);
        };
        self.cursors[slot] += 1;

        let data = self.source.read(sample.offset, sample.size)?;
        let id = self.tracks[slot].id();
        let mut packet = if let Some(coded) = &mut self.coded[slot] {
            let index = &self.indices[slot];
            let place = coded.place(|at, most| read_start(&mut self.source, index, at, most));
            // Also after an error, so that the next packet gets its own time.
            coded.advance();
            let place = place?;
            let shown = place.shown.and_then(|at| usize::try_from(at).ok());
            let mut packet = Packet::new(id, coded.into_packet(data));
            packet.pts = shown.and_then(|at| Some(index.samples.get(at)?.time));
            packet.is_keyframe = place.is_start;
            packet
        } else {
            let mut packet = Packet::new(id, data);
            packet.pts = self.streams[slot].display_order.then_some(sample.time);
            packet.is_keyframe = sample.is_sync;
            packet
        };
        packet.dts = Some(sample.time);
        packet.duration = Some(sample.ticks.into());
        Ok(Some(packet))
    }

    /// Both modes land on the same packet: a decoder cannot resume anywhere
    /// else. The time counts in the order of display for H.264, HEVC, and codecs that
    /// never reorder frames, and in the order of storage for the rest.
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
        let mut left = SEEK_BYTES;
        let (landing, landed) = self.landing(slot, target, &mut left)?;
        let Some(landed) = landed else {
            return Err(malformed("track has no packets to seek within"));
        };

        // The other tracks go to the same moment.
        for other in 0..self.tracks.len() {
            let there = rescale(landed, time_base, self.tracks[other].time_base());
            let at = if other == slot {
                landing
            } else {
                self.landing(other, there, &mut left)?.0
            };
            self.go_to(other, at);
        }
        Ok(landed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_convert_between_tracks() {
        let frames = URational::new(1001, 30_000);
        let samples = URational::new(1, 48_000);
        assert_eq!(rescale(30, frames, samples), 48_048);
        assert_eq!(rescale(48_047, samples, frames), 29);
        assert_eq!(rescale(i64::MAX, frames, samples), i64::MAX);
        assert_eq!(duration_to_ticks(Duration::from_millis(1_001), frames), 30);
        assert_eq!(duration_to_ticks(Duration::MAX, samples), i64::MAX);
    }

    #[test]
    fn text_ends_at_its_terminator() {
        assert_eq!(text(b"Lavf61\0\0"), Some("Lavf61".to_owned()));
        assert_eq!(text(b"SAT JAN 1\n\0junk"), Some("SAT JAN 1".to_owned()));
        assert_eq!(text(b"\0\0"), None);
        assert_eq!(text(b""), None);
    }
}
