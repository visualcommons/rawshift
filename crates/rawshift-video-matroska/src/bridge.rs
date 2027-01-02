//! Translation of symphonia's tracks, packets, timestamps, and seek vocabulary
//! into rawshift's video model.
//!
//! One-directional and total: every function takes symphonia types and returns
//! rawshift ones, and this module is private, so no symphonia type leaves the
//! crate.

use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use symphonia_core::codecs::CodecParameters;
use symphonia_core::codecs::video::well_known as vwk;
use symphonia_core::codecs::video::well_known::extra_data as vxd;
use symphonia_core::codecs::video::{VideoCodecParameters, VideoExtraData};
use symphonia_core::errors::Error as SymError;
use symphonia_core::formats::Track as SymTrack;
use symphonia_core::io::MediaSource;
use symphonia_core::packet::Packet as SymPacket;
use symphonia_core::units::TimeBase;

use rawshift_core::metadata::URational;
use rawshift_core::{Dimensions, Rect};
use rawshift_video_core::{
    AudioCodecId, AudioTrack, CicpColor, CodecConfig, OtherTrack, Packet, Rotation, SeekTo, Track,
    TrackId, TrackKind, VideoCodecId, VideoError, VideoResult, VideoTrack, nal,
};

use crate::cues;
use crate::keyframe::is_keyframe;

/// The time base rawshift assumes when a track states none: milliseconds.
const DEFAULT_TIME_BASE: URational = URational {
    numerator: 1,
    denominator: 1000,
};

/// Any source rawshift can read a Matroska file from.
trait Source: Read + Seek + Send + Sync {}
impl<T: Read + Seek + Send + Sync> Source for T {}

struct Shared {
    source: Box<dyn Source>,
    /// Where `source` stands, or `None` when an error left that unknown.
    position: Option<u64>,
}

/// A view of a file, for symphonia to read.
///
/// Clones share the file, and each has a position of its own. That lets a seek
/// look for its landing point with a second reader while the first one stays
/// where it is.
///
/// rawshift's public API requires `Seek`, so `is_seekable` is unconditionally
/// true. `byte_len` returns `None` rather than seeking to the end on every
/// call: symphonia treats an unknown length as "find out by reading", which is
/// correct, and probing it here would be a hidden syscall on a hot path.
#[derive(Clone)]
pub struct SharedSource {
    shared: Arc<Mutex<Shared>>,
    position: u64,
    /// Where element ids read as [`cues::VOID`] instead, in order.
    hidden: Arc<[u64]>,
}

impl SharedSource {
    /// A view of `source` that starts at its first byte, and hides from its
    /// index what the backend misreads, with the rest of what [`cues`] finds. The
    /// positions in that are gone.
    ///
    /// # Errors
    ///
    /// Any failure of `source`, except that it ends too soon or refuses an offset.
    pub fn new<R: Read + Seek + Send + Sync + 'static>(
        source: R,
    ) -> std::io::Result<(Self, cues::Found)> {
        let mut view = Self::unchanged(source);
        let mut found = cues::find(view.clone())?;
        view.hidden = std::mem::take(&mut found.relative_positions).into();
        Ok((view, found))
    }

    fn unchanged<R: Read + Seek + Send + Sync + 'static>(source: R) -> Self {
        Self {
            shared: Arc::new(Mutex::new(Shared {
                source: Box::new(source),
                position: None,
            })),
            position: 0,
            hidden: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        // A panic in the caller's reader leaves nothing half-done here.
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Read for SharedSource {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut shared = self.lock();
        if shared.position.take() != Some(self.position) {
            shared.source.seek(SeekFrom::Start(self.position))?;
        }
        let count = shared.source.read(buf)?;
        let position = self.position + count as u64;
        shared.position = Some(position);
        drop(shared);
        let next = self.hidden.partition_point(|&at| at < self.position);
        for at in self.hidden[next..].iter().take_while(|&&at| at < position) {
            buf[(at - self.position) as usize] = cues::VOID;
        }
        self.position = position;
        Ok(count)
    }
}

impl Seek for SharedSource {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let position = match to {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(distance) => self.position.checked_add_signed(distance),
            SeekFrom::End(_) => {
                let mut shared = self.lock();
                shared.position = None;
                Some(shared.source.seek(to)?)
            }
        };
        self.position = position.ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}

impl MediaSource for SharedSource {
    fn is_seekable(&self) -> bool {
        true
    }

    fn byte_len(&self) -> Option<u64> {
        None
    }
}

/// Translate a symphonia track, with what the walk `found` of it.
#[must_use]
pub fn map_track(track: &SymTrack, found: &cues::Found) -> Track {
    let id = TrackId::new(track.id);
    let number = u64::from(track.id);
    let codec_id = found.codec_ids.get(&number).cloned();
    let time_base = map_time_base(track.time_base);
    let duration = track
        .duration
        .and_then(|d| ticks_to_duration(d.get(), time_base));

    match &track.codec_params {
        Some(CodecParameters::Video(v)) => {
            let mut out = map_video_track(id, v, time_base);
            out.codec_id = codec_id;
            out.duration = duration;
            out.frame_count = track.num_frames;
            out.frame_rate = found
                .default_durations
                .get(&number)
                .and_then(|&duration| frame_rate(duration));
            if let Some(video) = found.videos.get(&number) {
                out.clean_aperture = out
                    .dimensions
                    .and_then(|picture| clean_aperture(video.crop, picture));
                out.color = color(video.colour);
                out.rotation = rotation(video.projection);
            }
            Track::Video(out)
        }
        Some(CodecParameters::Audio(a)) => {
            let mut out = AudioTrack::new(id, AudioCodecId::Other, time_base);
            out.codec_id = codec_id;
            out.sample_rate = a.sample_rate;
            out.channels = a.channels.as_ref().map(|c| c.count() as u16);
            out.duration = duration;
            out.language = track.language.clone();
            Track::Audio(out)
        }
        _ => {
            let mut out = OtherTrack::new(id, TrackKind::Data, time_base);
            out.codec_id = codec_id;
            out.duration = duration;
            out.language = track.language.clone();
            Track::Other(out)
        }
    }
}

fn map_video_track(id: TrackId, params: &VideoCodecParameters, time_base: URational) -> VideoTrack {
    let codec = map_video_codec(params.codec);
    let dimensions = Dimensions::new(
        u32::from(params.width.unwrap_or(0)),
        u32::from(params.height.unwrap_or(0)),
    )
    .ok();

    VideoTrack::new(id, codec, dimensions, time_base)
        .with_codec_config(CodecConfig::new(config_record(codec, &params.extra_data)))
}

/// What `crop` leaves of a picture of the size `picture`, or `None` when it cuts off nothing
/// or leaves nothing.
fn clean_aperture(crop: cues::PixelCrop, picture: Dimensions) -> Option<Rect> {
    if crop == cues::PixelCrop::default() {
        return None;
    }
    // Where the rest starts on one axis, and its length.
    let extent = |length: u32, before: u64, after: u64| {
        let start = u32::try_from(before).ok()?;
        let end = length.checked_sub(u32::try_from(after).ok()?)?;
        Some((start, end.checked_sub(start)?))
    };
    let (x, width) = extent(picture.width(), crop.left, crop.right)?;
    let (y, height) = extent(picture.height(), crop.top, crop.bottom)?;
    // This refuses an empty one.
    Rect::from_coords(x, y, width, height)
}

/// The colour that the file states. A code point too large for [`CicpColor`] is unspecified.
fn color(colour: cues::Colour) -> CicpColor {
    let code_point = |value| u16::try_from(value).unwrap_or(CicpColor::UNSPECIFIED.matrix);
    CicpColor {
        primaries: code_point(colour.primaries),
        transfer: code_point(colour.transfer),
        matrix: code_point(colour.matrix),
        full_range: colour.range == 2,
    }
}

/// The turn of a flat picture that `projection` asks for, which is none unless it is a quarter
/// turn in the plane of the picture. A yaw of half a turn mirrors the picture, which
/// [`Rotation`] cannot tell.
fn rotation(projection: cues::Projection) -> Rotation {
    /// How far off a quarter turn an angle can be, in degrees, for writers that round it.
    const TOLERANCE: f64 = 0.1;

    let cues::Projection {
        kind,
        yaw,
        pitch,
        roll,
    } = projection;
    let off = (roll - (roll / 90.0).round() * 90.0).abs();
    // Written so that a roll that is not a number has none.
    let is_quarter_turn = off <= TOLERANCE;
    if kind != 0 || yaw != 0.0 || pitch != 0.0 || !is_quarter_turn {
        return Rotation::None;
    }
    // The file counts counter-clockwise.
    Rotation::from_degrees(-roll)
}

/// The rate of frames that last `duration` nanoseconds each, or `None` for zero and for a
/// rate no [`URational`] holds.
///
/// Matroska rounds the duration to a nanosecond, some writers down and others to the
/// nearest. So a duration less than one off that of a whole rate, or of 1000/1001 of one,
/// as in 30000/1001, stands for that rate.
fn frame_rate(duration: u64) -> Option<URational> {
    const SECOND: u64 = 1_000_000_000;

    if duration == 0 {
        return None;
    }
    for (second, numerator, denominator) in [(SECOND, 1, 1), (SECOND / 1000 * 1001, 1000, 1001)] {
        let rate = (second + duration / 2) / duration;
        if second.abs_diff(rate * duration) < rate {
            return reduced(rate * numerator, denominator);
        }
    }
    reduced(SECOND, duration)
}

/// A fraction in lowest terms, if those fit. Neither part is zero.
fn reduced(numerator: u64, denominator: u64) -> Option<URational> {
    let (mut a, mut b) = (numerator, denominator);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    Some(URational::new(
        u32::try_from(numerator / a).ok()?,
        u32::try_from(denominator / a).ok()?,
    ))
}

/// Pick the decoder configuration record matching `codec`.
///
/// Selected by id rather than by position: a track may carry several extra
/// data blobs — a Dolby Vision configuration accompanies an HEVC base layer,
/// for instance — and taking the first would hand a decoder the wrong record.
#[must_use]
pub fn config_record(codec: VideoCodecId, extra: &[VideoExtraData]) -> Vec<u8> {
    let wanted = match codec {
        VideoCodecId::H264 => vxd::VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
        VideoCodecId::Hevc => vxd::VIDEO_EXTRA_DATA_ID_HEVC_DECODER_CONFIG,
        VideoCodecId::Av1 => vxd::VIDEO_EXTRA_DATA_ID_AV1_DECODER_CONFIG,
        VideoCodecId::Vp9 => vxd::VIDEO_EXTRA_DATA_ID_VP9_DECODER_CONFIG,
        _ => return Vec::new(),
    };
    extra
        .iter()
        .find(|e| e.id == wanted)
        .map(|e| e.data.to_vec())
        .unwrap_or_default()
}

/// Translate a symphonia video codec id.
///
/// A codec rawshift does not model becomes [`VideoCodecId::Other`] rather than
/// being dropped, so the track still appears in the track list.
#[must_use]
pub fn map_video_codec(codec: symphonia_core::codecs::video::VideoCodecId) -> VideoCodecId {
    match codec {
        vwk::CODEC_ID_H264 => VideoCodecId::H264,
        vwk::CODEC_ID_HEVC => VideoCodecId::Hevc,
        vwk::CODEC_ID_AV1 => VideoCodecId::Av1,
        vwk::CODEC_ID_VP9 => VideoCodecId::Vp9,
        _ => VideoCodecId::Other,
    }
}

/// Translate a symphonia time base, falling back to milliseconds.
#[must_use]
pub fn map_time_base(time_base: Option<TimeBase>) -> URational {
    time_base.map_or(DEFAULT_TIME_BASE, |tb| {
        URational::new(tb.numer.get(), tb.denom.get())
    })
}

/// Convert a tick count in `time_base` units to a [`Duration`].
///
/// `None` for a zero denominator or a span no `Duration` can hold.
#[must_use]
pub fn ticks_to_duration(ticks: u64, time_base: URational) -> Option<Duration> {
    if time_base.denominator == 0 {
        return None;
    }
    let seconds = ticks as f64 * f64::from(time_base.numerator) / f64::from(time_base.denominator);
    Duration::try_from_secs_f64(seconds).ok()
}

/// Translate a symphonia packet, deriving the keyframe flag from the
/// bitstream.
///
/// `codec` and `config` describe the packet's track; pass `None` for a
/// non-video track, whose keyframe flag is left false. symphonia exposes no
/// sync-sample flag, and the bitstream is the authoritative source anyway.
#[must_use]
pub fn map_packet(packet: SymPacket, video: Option<(VideoCodecId, &CodecConfig)>) -> Packet {
    let data = packet.data.into_vec();
    let is_keyframe = video.is_some_and(|(codec, config)| {
        nal::is_random_access_point(codec, config, &data)
            .unwrap_or_else(|| is_keyframe(codec, &data))
    });

    let mut out = Packet::new(TrackId::new(packet.track_id), data);
    out.pts = Some(packet.pts.get());
    out.dts = Some(packet.dts.get());
    out.duration = Some(packet.dur.get());
    out.is_keyframe = is_keyframe;
    out
}

/// Translate a `next_packet` result into rawshift's end-of-stream convention.
///
/// The backend ends a stream with `Ok(None)` or with an `UnexpectedEof` I/O
/// error. Both mean the same thing, and a caller looping until `Ok(None)` must
/// not see the second as a failure.
///
/// # Errors
///
/// Any genuine container or I/O failure, as [`VideoError`].
pub fn map_packet_result(
    container: &'static str,
    result: Result<Option<SymPacket>, SymError>,
    video: Option<(VideoCodecId, &CodecConfig)>,
) -> VideoResult<Option<Packet>> {
    match result {
        Ok(Some(packet)) => Ok(Some(map_packet(packet, video))),
        Ok(None) => Ok(None),
        // End of stream, spelled as an error by some readers.
        Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(VideoError::container(container, e)),
    }
}

/// A seek target as a timestamp in `time_base` units, rounded down.
///
/// # Errors
///
/// [`VideoError::Container`] for a `#[non_exhaustive]` target this bridge does
/// not know how to express, which is reported rather than silently
/// approximated to a different position.
pub fn seek_timestamp(
    container: &'static str,
    time_base: URational,
    to: SeekTo,
) -> VideoResult<i64> {
    match to {
        SeekTo::Timestamp(timestamp) => Ok(timestamp),
        SeekTo::Time(time) => Ok(duration_to_ticks(time, time_base)),
        other => Err(VideoError::container(
            container,
            format!("unsupported seek target: {other:?}"),
        )),
    }
}

/// Convert a [`Duration`] to ticks in `time_base` units, rounded down.
#[must_use]
pub fn duration_to_ticks(time: Duration, time_base: URational) -> i64 {
    let ticks = time.as_nanos() * u128::from(time_base.denominator)
        / (u128::from(time_base.numerator.max(1)) * 1_000_000_000);
    i64::try_from(ticks).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_time_base_falls_back_to_milliseconds() {
        assert_eq!(map_time_base(None), URational::new(1, 1000));
    }

    #[test]
    fn durations_convert_against_the_time_base() {
        // 90000 ticks of a 90 kHz base is one second.
        assert_eq!(
            ticks_to_duration(90_000, URational::new(1, 90_000)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            ticks_to_duration(1_500, URational::new(1, 1_000)),
            Some(Duration::from_millis(1_500))
        );
    }

    #[test]
    fn a_zero_denominator_does_not_divide_by_zero() {
        assert_eq!(ticks_to_duration(1_000, URational::new(1, 0)), None);
    }

    #[test]
    fn a_default_duration_rounded_to_nanoseconds_is_the_rate_it_stands_for() {
        for (numerator, denominator) in [
            (24_000, 1001),
            (24, 1),
            (25, 1),
            (30_000, 1001),
            (30, 1),
            (50, 1),
            (60_000, 1001),
            (60, 1),
            (120_000, 1001),
            (120, 1),
            (240, 1),
        ] {
            let rate = Some(URational::new(numerator, denominator));
            let nanos = u64::from(denominator) * 1_000_000_000;
            let numerator = u64::from(numerator);
            assert_eq!(frame_rate(nanos / numerator), rate);
            assert_eq!(frame_rate(nanos.div_ceil(numerator)), rate);
        }
        assert_eq!(frame_rate(33_366_667), Some(URational::new(30_000, 1001)));
    }

    #[test]
    fn a_default_duration_of_another_rate_is_taken_as_it_is() {
        assert_eq!(frame_rate(80_000_000), Some(URational::new(25, 2)));
        assert_eq!(frame_rate(33_000_000), Some(URational::new(1_000, 33)));
        // More than a nanosecond off 30000/1001.
        assert_eq!(
            frame_rate(33_366_668),
            Some(URational::new(250_000_000, 8_341_667))
        );
        assert_eq!(frame_rate(5_000_000_000), Some(URational::new(1, 5)));
        assert_eq!(frame_rate(0), None);
        assert_eq!(frame_rate(u64::MAX), None);
        assert_eq!(frame_rate(1), Some(URational::new(1_000_000_000, 1)));
        for duration in (1..200_000).chain((0..64).map(|bit| 1 << bit)) {
            let rate = frame_rate(duration);
            assert!(rate.is_none_or(|r| r.numerator != 0 && r.denominator != 0));
        }
    }

    #[test]
    fn the_config_record_is_selected_by_codec_not_position() {
        // An HEVC track carrying a Dolby Vision blob first must still yield
        // the hvcC, not whatever sits at index zero.
        let extra = vec![
            VideoExtraData {
                id: vxd::VIDEO_EXTRA_DATA_ID_DOLBY_VISION_CONFIG,
                data: vec![0xDD; 4].into_boxed_slice(),
            },
            VideoExtraData {
                id: vxd::VIDEO_EXTRA_DATA_ID_HEVC_DECODER_CONFIG,
                data: vec![0xAA; 4].into_boxed_slice(),
            },
        ];
        assert_eq!(config_record(VideoCodecId::Hevc, &extra), vec![0xAA; 4]);
    }

    #[test]
    fn a_track_with_no_matching_record_yields_an_empty_one() {
        let extra = vec![VideoExtraData {
            id: vxd::VIDEO_EXTRA_DATA_ID_AVC_DECODER_CONFIG,
            data: vec![0x01; 4].into_boxed_slice(),
        }];
        // Asking for HEVC when only an avcC is present must not return it.
        assert!(config_record(VideoCodecId::Hevc, &extra).is_empty());
        assert!(config_record(VideoCodecId::ProRes, &extra).is_empty());
    }

    #[test]
    fn a_missing_or_zero_size_is_none_and_the_track_survives() {
        let size = |width, height| {
            let params = VideoCodecParameters {
                codec: vwk::CODEC_ID_HEVC,
                width,
                height,
                ..Default::default()
            };
            let track = map_video_track(TrackId::new(1), &params, DEFAULT_TIME_BASE);
            assert_eq!(track.codec, VideoCodecId::Hevc);
            track.dimensions.map(|d| (d.width(), d.height()))
        };
        assert_eq!(size(Some(1920), Some(1080)), Some((1920, 1080)));
        assert_eq!(size(Some(1920), None), None);
        assert_eq!(size(Some(0), Some(1080)), None);
    }

    #[test]
    fn known_codecs_map_and_unknown_ones_degrade_to_other() {
        assert_eq!(map_video_codec(vwk::CODEC_ID_H264), VideoCodecId::H264);
        assert_eq!(map_video_codec(vwk::CODEC_ID_HEVC), VideoCodecId::Hevc);
        assert_eq!(map_video_codec(vwk::CODEC_ID_AV1), VideoCodecId::Av1);
        assert_eq!(map_video_codec(vwk::CODEC_ID_VP9), VideoCodecId::Vp9);
        assert_eq!(map_video_codec(vwk::CODEC_ID_MJPEG), VideoCodecId::Other);
    }

    #[test]
    fn end_of_stream_is_ok_none_however_the_reader_spells_it() {
        let explicit: Result<Option<SymPacket>, SymError> = Ok(None);
        assert!(matches!(map_packet_result("MP4", explicit, None), Ok(None)));

        let as_error: Result<Option<SymPacket>, SymError> = Err(SymError::IoError(
            std::io::Error::from(std::io::ErrorKind::UnexpectedEof),
        ));
        assert!(matches!(
            map_packet_result("Matroska", as_error, None),
            Ok(None)
        ));
    }

    #[test]
    fn a_genuine_io_failure_is_still_an_error() {
        // Only UnexpectedEof means end of stream; a permission error must not
        // be silently swallowed into a clean end.
        let denied: Result<Option<SymPacket>, SymError> = Err(SymError::IoError(
            std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        ));
        assert!(map_packet_result("MP4", denied, None).is_err());

        let malformed: Result<Option<SymPacket>, SymError> = Err(SymError::DecodeError("bad atom"));
        assert!(map_packet_result("MP4", malformed, None).is_err());
    }

    #[test]
    fn a_seek_time_becomes_ticks_of_the_track() {
        let ticks = |to, time_base| seek_timestamp("Matroska", time_base, to).expect("a target");
        let time = SeekTo::Time(Duration::from_millis(1_500));
        assert_eq!(ticks(time, DEFAULT_TIME_BASE), 1_500);
        assert_eq!(ticks(time, URational::new(1, 90_000)), 135_000);
        // 1.5 s is 37.5 frames of 1/25 s.
        assert_eq!(ticks(time, URational::new(1, 25)), 37);
        assert_eq!(ticks(SeekTo::Timestamp(-4), DEFAULT_TIME_BASE), -4);
        // Nothing overflows.
        let far = SeekTo::Time(Duration::MAX);
        assert_eq!(ticks(far, URational::new(1, u32::MAX)), i64::MAX);
        assert_eq!(ticks(time, URational::new(0, 1_000)), 1_500);
    }

    #[test]
    fn views_of_one_source_keep_positions_of_their_own() {
        let mut first =
            SharedSource::unchanged(std::io::Cursor::new((0..=9u8).collect::<Vec<_>>()));
        let mut second = first.clone();
        let read = |source: &mut SharedSource| {
            let mut byte = [0];
            source.read_exact(&mut byte).map(|()| byte[0]).ok()
        };

        assert_eq!((read(&mut first), read(&mut first)), (Some(0), Some(1)));
        assert_eq!(read(&mut second), Some(0));
        assert_eq!(second.seek(SeekFrom::End(-1)).ok(), Some(9));
        assert_eq!(read(&mut first), Some(2));
        assert_eq!((read(&mut second), read(&mut second)), (Some(9), None));
        assert_eq!(first.seek(SeekFrom::Current(-2)).ok(), Some(1));
        assert_eq!(read(&mut first), Some(1));
        assert!(first.seek(SeekFrom::Current(-9)).is_err());
        assert_eq!(read(&mut first), Some(2), "a refused seek moves nothing");
    }
}
