//! The Matroska / WebM demuxer.

use std::io::{Read, Seek};
use std::time::Duration;

use symphonia_core::errors::Error as SymError;
use symphonia_core::formats::{
    FormatOptions, FormatReader, SeekMode as SymSeekMode, SeekTo as SymSeekTo,
};
use symphonia_core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia_core::units::Timestamp;
use symphonia_format_mkv::MkvReader;

use rawshift_core::MetadataNamespace;
use rawshift_core::MetadataValue;
use rawshift_video_core::{
    ContainerId, Demuxer, Packet, SeekMode, SeekTo, Track, TrackId, VideoCodecId, VideoError,
    VideoMetadata, VideoResult,
};

use crate::bridge::{self, SharedSource};

/// The name that appears in [`VideoError::Container`] messages.
const CONTAINER_NAME: &str = "Matroska";

/// How far before the request a seek starts its second attempt. Every later one
/// goes four times as far.
const FIRST_STEP_BACK: Duration = Duration::from_secs(2);
/// How many of these attempts a seek makes before it starts at the first packet. The last
/// goes 36 hours back. A file can state times that are so far apart that there would be 30,
/// and each can read the whole file.
const STEPS_BACK: u32 = 9;

/// A demuxer for Matroska and WebM files.
pub struct MatroskaDemuxer {
    source: SharedSource,
    reader: MkvReader<'static>,
    /// The packet a seek landed on, which `reader` is already past.
    landed: Option<Packet>,
    container: ContainerId,
    tracks: Vec<Track>,
    metadata: VideoMetadata,
}

impl MatroskaDemuxer {
    /// Open a Matroska or WebM file.
    ///
    /// `container` distinguishes the two flavours; use [`crate::detect`] on a
    /// prefix of the file to obtain it.
    ///
    /// # Errors
    ///
    /// [`VideoError::Container`] for a malformed or unsupported file, and
    /// [`VideoError::Io`] for a reader failure.
    pub fn open<R>(source: R, container: ContainerId) -> VideoResult<Self>
    where
        R: Read + Seek + Send + Sync + 'static,
    {
        let (source, default_durations) = SharedSource::new(source)?;
        let reader = open_reader(&source)?;

        let tracks = reader
            .tracks()
            .iter()
            .map(|track| bridge::map_track(track, &default_durations))
            .collect();

        let mut metadata = VideoMetadata::default();
        metadata.container.container = Some(container);
        let info = reader.media_info();
        if let (Some(tb), Some(dur)) = (info.time_base, info.duration) {
            let time_base = bridge::map_time_base(Some(tb));
            metadata.container.duration = bridge::ticks_to_duration(dur.get(), time_base);
            metadata.container.timescale = Some(time_base.denominator);
        }
        metadata.push_container_entry(
            MetadataNamespace::Matroska,
            "DocType",
            MetadataValue::Text(
                if container == ContainerId::WebM {
                    "webm"
                } else {
                    "matroska"
                }
                .to_string(),
            ),
        );

        Ok(Self {
            source,
            reader,
            landed: None,
            container,
            tracks,
            metadata,
        })
    }

    /// A new reader near `from`, in ticks of `track`, or at the first packet of
    /// the file when `from` is not positive.
    ///
    /// The backend goes to the last cue at or before `from`, or stays at the
    /// start when the file has no cues, and reads on to the first packet of
    /// `track` that ends at `from` or later. `None` means that it finds none.
    ///
    /// Every seek takes a new reader, because the backend cannot seek once it
    /// has reached the end of the file, and otherwise lands on packets it still
    /// holds from before.
    fn reader_near(&self, track: TrackId, from: i64) -> VideoResult<Option<MkvReader<'static>>> {
        let mut reader = open_reader(&self.source)?;
        if from <= 0 {
            return Ok(Some(reader));
        }
        let to = SymSeekTo::Timestamp {
            ts: Timestamp::new(from),
            track_id: track.get(),
        };
        match reader.seek(SymSeekMode::Accurate, to) {
            Ok(_) => Ok(Some(reader)),
            Err(SymError::IoError(e)) if e.kind() != std::io::ErrorKind::UnexpectedEof => {
                Err(e.into())
            }
            Err(_) => Ok(None),
        }
    }

    /// How many packets of `reader`, which starts near `from`, come before the
    /// one a seek of `track` to `target` lands on.
    ///
    /// That is the last packet at or before `target` that decoding can start
    /// on. With none in the whole file, it is the first one of the track.
    fn packets_to_skip(
        &self,
        reader: &mut MkvReader<'static>,
        track: &Track,
        from: i64,
        target: i64,
    ) -> VideoResult<Option<usize>> {
        let (mut first, mut start) = (None, None);
        let mut count = 0;
        while let Some(packet) = read_packet(reader, &self.tracks)? {
            if packet.track == track.id() {
                first.get_or_insert(count);
                // Every frame stored before a keyframe is also shown before it,
                // so no later keyframe is in time.
                if packet.pts.is_some_and(|pts| pts > target) {
                    break;
                }
                if can_start_on(track, &packet) {
                    start = Some(count);
                }
            }
            count += 1;
        }
        Ok(start.or(first.filter(|_| from <= 0)))
    }
}

/// The next packet of `reader`, with its keyframe flag taken from the codec of
/// its track in `tracks`.
fn read_packet(reader: &mut MkvReader<'static>, tracks: &[Track]) -> VideoResult<Option<Packet>> {
    let result = reader.next_packet();
    let video = match &result {
        Ok(Some(p)) => tracks
            .iter()
            .find(|t| t.id() == TrackId::new(p.track_id))
            .and_then(Track::as_video)
            .map(|v| (v.codec, &v.codec_config)),
        _ => None,
    };
    bridge::map_packet_result(CONTAINER_NAME, result, video)
}

/// A reader at the first packet of the file.
fn open_reader(source: &SharedSource) -> VideoResult<MkvReader<'static>> {
    let mut source = source.clone();
    source.rewind()?;
    let stream = MediaSourceStream::new(Box::new(source), MediaSourceStreamOptions::default());
    MkvReader::try_new(stream, FormatOptions::default())
        .map_err(|e| VideoError::container(CONTAINER_NAME, e))
}

/// Whether decoding `track` can start on `packet`.
///
/// Audio can start anywhere. So can a video codec whose keyframes rawshift
/// does not recognise, for want of a better answer.
fn can_start_on(track: &Track, packet: &Packet) -> bool {
    match track.as_video().map(|video| video.codec) {
        Some(VideoCodecId::H264 | VideoCodecId::Hevc | VideoCodecId::Av1 | VideoCodecId::Vp9) => {
            packet.is_keyframe
        }
        _ => true,
    }
}

impl Demuxer for MatroskaDemuxer {
    fn container(&self) -> ContainerId {
        self.container
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn metadata(&self) -> &VideoMetadata {
        &self.metadata
    }

    fn next_packet(&mut self) -> VideoResult<Option<Packet>> {
        if let Some(packet) = self.landed.take() {
            return Ok(Some(packet));
        }
        read_packet(&mut self.reader, &self.tracks)
    }

    /// Both modes land on the same packet: a decoder cannot resume anywhere
    /// else.
    ///
    /// The file states its keyframes only in the packets themselves, so this
    /// reads from an earlier point up to the request, and starts further back
    /// until it finds one. A seek that fails moves nothing. One seek reads at most
    /// about 12 times the length of the file.
    fn seek(&mut self, track: TrackId, to: SeekTo, _mode: SeekMode) -> VideoResult<i64> {
        let Some(track) = self.track(track) else {
            return Err(VideoError::NoSuchTrack { id: track });
        };
        let time_base = track.time_base();
        let target = bridge::seek_timestamp(CONTAINER_NAME, time_base, to)?;
        let end = self
            .metadata
            .container
            .duration
            .map_or(i64::MAX, |d| bridge::duration_to_ticks(d, time_base));

        let mut from = target;
        let mut steps = 0;
        let mut step = bridge::duration_to_ticks(FIRST_STEP_BACK, time_base).max(1);
        loop {
            if let Some(mut reader) = self.reader_near(track.id(), from)?
                && let Some(skip) = self.packets_to_skip(&mut reader, track, from, target)?
                // The same way again, up to the packet to land on.
                && let Some(mut reader) = self.reader_near(track.id(), from)?
            {
                for _ in 0..skip {
                    read_packet(&mut reader, &self.tracks)?;
                }
                let landed = read_packet(&mut reader, &self.tracks)?;
                let timestamp = landed.as_ref().and_then(|packet| packet.pts);
                self.reader = reader;
                self.landed = landed;
                return Ok(timestamp.unwrap_or(target));
            }
            if from <= 0 {
                return Err(VideoError::container(
                    CONTAINER_NAME,
                    "track has no packets to seek within",
                ));
            }
            from = if steps < STEPS_BACK {
                target.min(end).saturating_sub(step)
            } else {
                0
            };
            steps += 1;
            step = step.saturating_mul(4);
        }
    }
}
