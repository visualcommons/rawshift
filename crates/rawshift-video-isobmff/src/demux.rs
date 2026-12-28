//! The MP4 / QuickTime demuxer.

use std::io::{Read, Seek, SeekFrom};

use rawshift_video_core::{
    ContainerId, Demuxer, Packet, SeekMode, SeekTo, Track, TrackId, VideoCodecId, VideoError,
    VideoMetadata, VideoResult, nal,
};

use crate::index::SampleIndex;
use crate::movie::{CONTAINER_NAME, Movie};

/// The most bytes one seek reads, unless the file is shorter. Then it is the file's length.
const SEEK_BYTES: u64 = 256 << 20;
/// The most samples one seek reads.
const SEEK_SAMPLES: u32 = 4096;

/// What a seek may still read, for all tracks together.
///
/// Samples may overlap, so a small file can state a large amount of them. A stream whose
/// samples are all marked, and none is a random access point, is read back to its start.
struct SeekBudget {
    bytes: u64,
    samples: u32,
}

impl SeekBudget {
    /// Takes one sample of `size` bytes, or `None` when that is too much.
    fn take(&mut self, size: u32) -> Option<()> {
        self.samples = self.samples.checked_sub(1)?;
        self.bytes = self.bytes.checked_sub(size.into())?;
        Some(())
    }
}

/// A demuxer for MP4, M4V and QuickTime files.
///
/// Samples are read on demand from the source rather than held in memory, so
/// opening a file costs only its headers however large the media is.
///
/// A fragmented file, which spreads its headers over the media, is read to its
/// end for them on opening. The media itself is still skipped.
///
/// A seek of H.264 or HEVC reads the samples that the file marks as sync samples, from the
/// requested time back, until one of them is a random access point. It reads at most
/// 4096 of them, and 256 MiB or the length of the file, whichever is less. When that is used
/// up, it lands on the first sample of the track, from which decoding is exact too, and
/// only takes longer.
///
/// Uncompressed audio comes in packets of up to 4096 audio frames, and not in
/// one packet per frame, which is how the file counts them.
pub struct IsoBmffDemuxer<R> {
    source: R,
    /// The length of the source.
    len: u64,
    tracks: Vec<Track>,
    indices: Vec<SampleIndex>,
    /// Read cursor into each track's sample index, parallel to `tracks`.
    cursors: Vec<usize>,
    container: ContainerId,
    metadata: VideoMetadata,
}

impl<R: Read + Seek + Send> IsoBmffDemuxer<R> {
    /// Open an ISOBMFF file.
    ///
    /// # Errors
    ///
    /// [`VideoError::Container`] for a file with no `moov` or a malformed one,
    /// and [`VideoError::Io`] for a reader failure.
    pub fn open(mut source: R) -> VideoResult<Self> {
        let movie = Movie::read(&mut source)?;
        let len = source.seek(SeekFrom::End(0))?;
        let cursors = vec![0; movie.tracks.len()];

        Ok(Self {
            source,
            len,
            tracks: movie.tracks,
            indices: movie.indices,
            cursors,
            container: movie.container,
            metadata: movie.metadata,
        })
    }

    /// The position of a track in the parallel `tracks`/`indices`/`cursors`
    /// vectors.
    ///
    /// Container-assigned track ids are 1-based and need not be contiguous, so
    /// this is a search rather than an index.
    fn slot_of(&self, id: TrackId) -> Option<usize> {
        self.tracks.iter().position(|t| t.id() == id)
    }

    /// The track whose next unread sample comes first in the file.
    ///
    /// Following file offsets gives back the interleaving the file was written
    /// with, so a caller reading every track streams the file in one forward
    /// pass. Timestamps cannot be compared directly here: each track counts in
    /// its own timescale.
    fn next_slot(&self) -> Option<usize> {
        self.cursors
            .iter()
            .zip(&self.indices)
            .enumerate()
            .filter_map(|(slot, (&cursor, index))| {
                Some((slot, index.samples().get(cursor)?.offset))
            })
            .min_by_key(|&(_, offset)| offset)
            .map(|(slot, _)| slot)
    }

    /// The sample that a seek of the track in `slot` to `timestamp` lands on: the last
    /// one at or before it that decoding can start on, or the first of the track when
    /// there is none. `None` for a track without samples.
    ///
    /// Encoders and muxers also mark pictures as sync samples that decoding cannot
    /// start on, such as the first of a gradual refresh. So for H.264 and HEVC the
    /// coded picture has to confirm the mark, which reads the samples passed over. The
    /// first sample of the track is also the answer once `budget` is used up.
    fn landing(
        &mut self,
        slot: usize,
        timestamp: i64,
        budget: &mut SeekBudget,
    ) -> VideoResult<Option<usize>> {
        let Self {
            source,
            tracks,
            indices,
            ..
        } = self;
        let index = &indices[slot];
        for at in index.sync_samples_back_from(timestamp) {
            let Some(video) = tracks[slot]
                .as_video()
                .filter(|video| matches!(video.codec, VideoCodecId::H264 | VideoCodecId::Hevc))
            else {
                return Ok(Some(at));
            };
            let sample = index.samples()[at];
            if budget.take(sample.size).is_none() {
                break;
            }
            let data = read_sample(source, sample.offset, sample.size)?;
            if nal::is_random_access_point(video.codec, &video.codec_config, &data) != Some(false) {
                return Ok(Some(at));
            }
        }
        Ok((!index.samples().is_empty()).then_some(0))
    }
}

/// Read one sample's bytes.
fn read_sample<R: Read + Seek>(source: &mut R, offset: u64, size: u32) -> VideoResult<Vec<u8>> {
    source.seek(SeekFrom::Start(offset))?;
    let mut data = vec![0u8; size as usize];
    source.read_exact(&mut data)?;
    Ok(data)
}

impl<R: Read + Seek + Send> Demuxer for IsoBmffDemuxer<R> {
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
        let Some(slot) = self.next_slot() else {
            return Ok(None);
        };
        let sample = self.indices[slot].samples()[self.cursors[slot]];
        self.cursors[slot] += 1;

        let data = read_sample(&mut self.source, sample.offset, sample.size)?;
        let track = self.tracks[slot].id();

        // The container's sync table is advisory; for H.264 and HEVC the
        // bitstream is authoritative and disagrees often enough to matter.
        // Every other codec takes the table's answer.
        let is_keyframe = self.tracks[slot]
            .as_video()
            .and_then(|video| nal::is_random_access_point(video.codec, &video.codec_config, &data))
            .unwrap_or(sample.is_sync);

        let mut packet = Packet::new(track, data);
        packet.pts = Some(sample.pts);
        packet.dts = Some(sample.dts);
        packet.duration = Some(sample.duration);
        packet.is_keyframe = is_keyframe;
        Ok(Some(packet))
    }

    fn seek(&mut self, track: TrackId, to: SeekTo, mode: SeekMode) -> VideoResult<i64> {
        let Some(slot) = self.slot_of(track) else {
            return Err(VideoError::NoSuchTrack { id: track });
        };

        let time_base = self.tracks[slot].time_base();
        let timestamp = match to {
            SeekTo::Timestamp(ts) => ts,
            SeekTo::Time(time) => {
                if time_base.numerator == 0 {
                    return Err(VideoError::container(
                        CONTAINER_NAME,
                        "track has a degenerate time base; seek by timestamp instead",
                    ));
                }
                // ticks = seconds * (denominator / numerator)
                (time.as_secs_f64() * f64::from(time_base.denominator)
                    / f64::from(time_base.numerator)) as i64
            }
            other => {
                return Err(VideoError::container(
                    CONTAINER_NAME,
                    format!("unsupported seek target: {other:?}"),
                ));
            }
        };

        // Both seek modes land on a random access point: a decoder cannot
        // resume anywhere else. Coarse differs only in that the caller has said
        // it will not decode forward to reach the exact frame, which changes
        // nothing about where the demuxer can put the cursor.
        let _ = mode;
        let mut budget = SeekBudget {
            bytes: self.len.min(SEEK_BYTES),
            samples: SEEK_SAMPLES,
        };
        let Some(landing) = self.landing(slot, timestamp, &mut budget)? else {
            return Err(VideoError::container(
                CONTAINER_NAME,
                "track has no samples to seek within",
            ));
        };

        let landed = self.indices[slot].samples()[landing].pts;

        // The other tracks go to the same moment, or the packets that follow
        // would be everything they hold from the start of the file. Each one
        // starts where it can be decoded from, so at or before that moment. Nothing
        // moves until all of them are found.
        let mut cursors = vec![0; self.tracks.len()];
        let ticks = |slot: usize| i128::from(self.tracks[slot].time_base().denominator);
        let there: Vec<_> = (0..self.tracks.len())
            .map(|other| (i128::from(landed) * ticks(other)).div_euclid(ticks(slot)))
            .map(|there| i64::try_from(there).unwrap_or(landed))
            .collect();
        for (other, there) in there.into_iter().enumerate() {
            cursors[other] = if other == slot {
                landing
            } else {
                self.landing(other, there, &mut budget)?.unwrap_or(0)
            };
        }
        self.cursors = cursors;
        Ok(landed)
    }
}
