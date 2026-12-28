//! The stream headers: what `strh` and `strf` say about each track.

use rawshift_core::Dimensions;
use rawshift_core::metadata::URational;
use rawshift_video_core::{
    AudioCodecId, AudioTrack, CodecConfig, FourCc, OtherTrack, Track, TrackId, TrackKind,
    VideoCodecId, VideoTrack,
};

use crate::riff::{u16_at, u32_at};

/// The frame duration of a video stream that states none anywhere.
const DEFAULT_FRAME: URational = URational {
    numerator: 1,
    denominator: 25,
};

/// How far one chunk moves the clock of its stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// One tick, whatever its size.
    Chunk,
    /// One tick per this many bytes.
    Bytes(u32),
    /// One tick per this many bytes, and one more for what is left. This is how
    /// audio of a variable bit rate is stored.
    Blocks(u32),
}

impl Pace {
    /// The ticks that a chunk of `size` bytes takes.
    pub fn ticks(self, size: u32) -> u32 {
        match self {
            Self::Chunk => 1,
            Self::Bytes(unit) => size / unit.max(1),
            Self::Blocks(unit) => size.div_ceil(unit.max(1)),
        }
    }
}

/// One stream, as its headers describe it.
#[derive(Debug, Clone)]
pub struct Stream {
    pub track: Track,
    pub pace: Pace,
    /// The time of the first chunk.
    pub start: u32,
    /// How many ticks the header says there are.
    pub length: u32,
    /// Whether decoding can start on every chunk.
    pub all_sync: bool,
    /// Whether chunks are stored in the order they are shown in. AVI has no
    /// field for another order, so the time of a frame is unknown without this.
    pub display_order: bool,
    /// What the format holds behind the fields that every codec has. For H.264 and HEVC that
    /// can be a configuration record, or parameter sets with start codes.
    pub extra: Vec<u8>,
    /// The body of the OpenDML index chunk.
    pub index: Option<Vec<u8>>,
}

/// Read a stream header and its format.
///
/// `slot` is the position of the stream in the file, and `frame_micros` the
/// frame duration in the main header. `None` when `strh` is too short.
pub fn stream(slot: u32, frame_micros: u32, strh: &[u8], strf: &[u8]) -> Option<Stream> {
    let kind: [u8; 4] = *strh.first_chunk()?;
    let scale = u32_at(strh, 20)?;
    let rate = u32_at(strh, 24)?;
    let start = u32_at(strh, 28)?;
    let length = u32_at(strh, 32)?;
    let sample_size = u32_at(strh, 44).unwrap_or(0);

    let id = TrackId::new(slot);
    let stated = (scale != 0 && rate != 0).then(|| reduced(scale, rate));
    let mut out = Stream {
        track: Track::Other(OtherTrack::new(id, TrackKind::Data, DEFAULT_FRAME)),
        pace: Pace::Chunk,
        start,
        length,
        all_sync: true,
        display_order: true,
        extra: Vec::new(),
        index: None,
    };
    let other = |kind| Track::Other(OtherTrack::new(id, kind, stated.unwrap_or(DEFAULT_FRAME)));
    out.track = match &kind {
        b"vids" => {
            let time_base = stated.unwrap_or(match frame_micros {
                0 => DEFAULT_FRAME,
                micros => reduced(micros, 1_000_000),
            });
            let track = video(id, strf, time_base);
            let code = track.fourcc.map_or([0; 4], |code| code.get().map(upper));
            out.all_sync = is_intra(track.codec, code);
            out.display_order = out.all_sync
                || matches!(track.codec, VideoCodecId::Vp9 | VideoCodecId::Av1)
                || code == *b"VP80";
            out.extra = strf.get(40..).unwrap_or_default().to_vec();
            Track::Video(track)
        }
        b"auds" => {
            let block = u16_at(strf, 12).unwrap_or(0);
            let track = audio(id, strf, stated);
            out.pace = match (sample_size, block) {
                (0, 0) => Pace::Chunk,
                // Encoders put the size of a decoded sample here, although a
                // chunk is one frame.
                (0, 1..=4) if matches!(track.codec, AudioCodecId::Aac | AudioCodecId::Flac) => {
                    Pace::Chunk
                }
                (0, block) => Pace::Blocks(block.into()),
                (size, _) => Pace::Bytes(size),
            };
            Track::Audio(track)
        }
        b"txts" => other(TrackKind::Subtitle),
        // MIDI, and the `iavs` streams that hold DV with its audio inside.
        _ => other(TrackKind::Data),
    };
    Some(out)
}

/// `strf` of a video stream is a `BITMAPINFOHEADER`, and what the codec added.
fn video(id: TrackId, strf: &[u8], time_base: URational) -> VideoTrack {
    let code = u32_at(strf, 16).map(|code| FourCc::new(code.to_le_bytes()));
    let codec = code.map_or(VideoCodecId::Other, video_codec);
    let dimensions = u32_at(strf, 4)
        .zip(u32_at(strf, 8))
        // A negative height means that rows are stored from the top.
        .and_then(|(width, height)| Dimensions::new(width, (height as i32).unsigned_abs()).ok());

    let extra = strf.get(40..).unwrap_or_default();
    let config = match codec {
        // An `avcC` or `hvcC` record starts with its version, 1. Anything else
        // is a copy of the parameter sets, which `Stream::extra` keeps.
        VideoCodecId::H264 | VideoCodecId::Hevc if extra.first() != Some(&1) => &[],
        _ => extra,
    };

    let mut track = VideoTrack::new(id, codec, dimensions, time_base)
        .with_codec_config(CodecConfig::new(config.to_vec()));
    track.fourcc = code;
    track.frame_rate = Some(URational::new(time_base.denominator, time_base.numerator));
    track
}

/// `strf` of an audio stream is a `WAVEFORMATEX`.
fn audio(id: TrackId, strf: &[u8], time_base: Option<URational>) -> AudioTrack {
    let mut format = u16_at(strf, 0).unwrap_or(0);
    // WAVE_FORMAT_EXTENSIBLE names the format at the start of a GUID.
    if format == 0xfffe {
        format = u16_at(strf, 24).unwrap_or(0);
    }
    let codec = match format {
        // Integer and floating-point samples.
        0x0001 | 0x0003 => AudioCodecId::Pcm,
        0x00ff | 0x1600 | 0x1601 | 0xa106 => AudioCodecId::Aac,
        0x2000 => AudioCodecId::Ac3,
        0x566f | 0x674f => AudioCodecId::Vorbis,
        0x704f => AudioCodecId::Opus,
        0xf1ac => AudioCodecId::Flac,
        _ => AudioCodecId::Other,
    };
    let sample_rate = u32_at(strf, 4).filter(|&rate| rate != 0);
    let time_base = time_base.unwrap_or(URational::new(1, sample_rate.unwrap_or(48_000)));

    let mut track = AudioTrack::new(id, codec, time_base);
    track.sample_rate = sample_rate;
    track.channels = u16_at(strf, 2).filter(|&channels| channels != 0);
    let extra = strf.get(18..).unwrap_or_default();
    let size = usize::from(u16_at(strf, 16).unwrap_or(0)).min(extra.len());
    track.codec_config = CodecConfig::new(extra[..size].to_vec());
    track
}

/// The codec of a code. Writers disagree on the case of these.
fn video_codec(code: FourCc) -> VideoCodecId {
    match &code.get().map(upper) {
        b"H264" | b"X264" | b"AVC1" | b"DAVC" => VideoCodecId::H264,
        b"HEVC" | b"H265" | b"X265" | b"HVC1" | b"HEV1" => VideoCodecId::Hevc,
        b"AV01" => VideoCodecId::Av1,
        b"VP90" => VideoCodecId::Vp9,
        b"APCH" | b"APCN" | b"APCS" | b"APCO" | b"AP4H" | b"AP4X" => VideoCodecId::ProRes,
        _ => VideoCodecId::Other,
    }
}

/// Whether every frame of a codec stands on its own.
fn is_intra(codec: VideoCodecId, code: [u8; 4]) -> bool {
    codec == VideoCodecId::ProRes
        || matches!(
            &code,
            // Uncompressed RGB, and the common YCbCr layouts.
            [0, 0, 0, 0] | [3, 0, 0, 0] | b"DIB " | b"UYVY" | b"YUY2" | b"YV12" | b"I420"
                | b"IYUV" | b"Y800" | b"V210"
            // Motion JPEG and DV.
            | b"MJPG" | b"JPEG" | b"DVSD" | b"DVHD" | b"DVSL" | b"DV25" | b"DV50" | b"CDVC"
        )
}

fn upper(byte: u8) -> u8 {
    byte.to_ascii_uppercase()
}

/// `numerator / denominator`, neither zero, in its lowest terms.
fn reduced(numerator: u32, denominator: u32) -> URational {
    let (mut a, mut b) = (numerator, denominator);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    URational::new(numerator / a, denominator / a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strh(kind: &[u8; 4], scale: u32, rate: u32, sample_size: u32) -> Vec<u8> {
        let mut out = vec![0; 56];
        out[..4].copy_from_slice(kind);
        out[20..24].copy_from_slice(&scale.to_le_bytes());
        out[24..28].copy_from_slice(&rate.to_le_bytes());
        out[44..48].copy_from_slice(&sample_size.to_le_bytes());
        out
    }

    fn bitmap(width: i32, height: i32, code: &[u8; 4], extra: &[u8]) -> Vec<u8> {
        let mut out = vec![0; 40];
        out[4..8].copy_from_slice(&width.to_le_bytes());
        out[8..12].copy_from_slice(&height.to_le_bytes());
        out[16..20].copy_from_slice(code);
        out.extend_from_slice(extra);
        out
    }

    fn wave(format: u16, channels: u16, rate: u32, block: u16) -> Vec<u8> {
        let mut out = vec![0; 18];
        out[..2].copy_from_slice(&format.to_le_bytes());
        out[2..4].copy_from_slice(&channels.to_le_bytes());
        out[4..8].copy_from_slice(&rate.to_le_bytes());
        out[12..14].copy_from_slice(&block.to_le_bytes());
        out
    }

    fn video_of(code: &[u8; 4], extra: &[u8]) -> (Stream, VideoTrack) {
        let header = strh(b"vids", 1001, 30_000, 0);
        let stream = stream(0, 0, &header, &bitmap(1920, -1080, code, extra)).unwrap();
        let track = stream.track.as_video().unwrap().clone();
        (stream, track)
    }

    #[test]
    fn a_video_header_gives_size_rate_and_code() {
        let (_, track) = video_of(b"xvid", &[]);
        let size = track.dimensions.unwrap();
        assert_eq!((size.width(), size.height()), (1920, 1080));
        assert_eq!(track.time_base, URational::new(1001, 30_000));
        assert_eq!(track.frame_rate, Some(URational::new(30_000, 1001)));
        assert_eq!(track.codec, VideoCodecId::Other);
        assert_eq!(track.fourcc, Some(FourCc::new(*b"xvid")));
    }

    #[test]
    fn codecs_are_named_whatever_the_case_of_their_code() {
        let codec = |code| video_of(code, &[]).1.codec;
        assert_eq!(codec(b"h264"), VideoCodecId::H264);
        assert_eq!(codec(b"HEVC"), VideoCodecId::Hevc);
        assert_eq!(codec(b"av01"), VideoCodecId::Av1);
        assert_eq!(codec(b"VP90"), VideoCodecId::Vp9);
        assert_eq!(codec(b"apch"), VideoCodecId::ProRes);
    }

    #[test]
    fn only_codecs_that_never_reorder_get_display_times() {
        let order = |code| {
            let stream = video_of(code, &[]).0;
            (stream.all_sync, stream.display_order)
        };
        assert_eq!(order(b"mjpg"), (true, true));
        assert_eq!(order(b"\0\0\0\0"), (true, true));
        assert_eq!(order(b"VP80"), (false, true));
        assert_eq!(order(b"XVID"), (false, false));
        assert_eq!(order(b"H264"), (false, false));
    }

    #[test]
    fn only_a_configuration_record_becomes_the_config() {
        let config = |code, extra| video_of(code, extra).1.codec_config;
        let record = [1, 66, 0, 30, 0xff];
        assert_eq!(config(b"H264", &record).as_bytes(), record);
        assert!(config(b"H264", &[0, 0, 0, 1, 0x67]).is_empty());
        // Another codec's data is passed on as it is.
        assert_eq!(config(b"XVID", &[0, 0, 1]).as_bytes(), [0, 0, 1]);
    }

    #[test]
    fn a_missing_rate_falls_back_to_the_main_header() {
        let base = |micros| {
            let header = strh(b"vids", 0, 0, 0);
            let stream = stream(0, micros, &header, &bitmap(8, 8, b"MJPG", &[])).unwrap();
            stream.track.time_base()
        };
        assert_eq!(base(40_000), URational::new(1, 25));
        assert_eq!(base(33_367), URational::new(33_367, 1_000_000));
        assert_eq!(base(0), DEFAULT_FRAME);
    }

    #[test]
    fn audio_counts_bytes_blocks_or_chunks() {
        let read = |sample_size, format: &[u8]| {
            let stream = stream(1, 0, &strh(b"auds", 4, 192_000, sample_size), format).unwrap();
            (stream.pace, stream.track)
        };
        let (pace, track) = read(4, &wave(1, 2, 48_000, 4));
        assert_eq!(pace, Pace::Bytes(4));
        assert_eq!(pace.ticks(4_096), 1_024);
        let Track::Audio(track) = track else {
            panic!("an audio track")
        };
        assert_eq!(track.codec, AudioCodecId::Pcm);
        assert_eq!(track.time_base, URational::new(1, 48_000));
        assert_eq!((track.sample_rate, track.channels), (Some(48_000), Some(2)));

        let mp3 = read(0, &wave(0x55, 2, 44_100, 1152)).0;
        assert_eq!(mp3, Pace::Blocks(1152));
        assert_eq!((mp3.ticks(417), mp3.ticks(1153)), (1, 2));
        assert_eq!(read(0, &wave(0xff, 2, 44_100, 4)).0, Pace::Chunk);
        assert_eq!(read(0, &[]).0, Pace::Chunk);
    }

    #[test]
    fn an_extensible_format_is_read_through() {
        let mut format = wave(0xfffe, 6, 48_000, 18);
        format[16..18].copy_from_slice(&22u16.to_le_bytes());
        format.extend_from_slice(&[24, 0, 0x3f, 0, 0, 0, 1, 0, 0, 0]);
        let stream = stream(1, 0, &strh(b"auds", 1, 48_000, 18), &format).unwrap();
        let Track::Audio(track) = stream.track else {
            panic!("an audio track")
        };
        assert_eq!(track.codec, AudioCodecId::Pcm);
        // The size of the extra data is larger than the data.
        assert_eq!(track.codec_config.as_bytes().len(), 10);
    }

    #[test]
    fn other_streams_are_listed_by_kind() {
        let kind = |code| {
            let stream = stream(3, 0, &strh(code, 1, 1000, 0), &[]).unwrap();
            (stream.track.id(), stream.track.kind())
        };
        assert_eq!(kind(b"txts"), (TrackId::new(3), TrackKind::Subtitle));
        assert_eq!(kind(b"iavs"), (TrackId::new(3), TrackKind::Data));
        assert!(stream(0, 0, &[0; 20], &[]).is_none());
    }
}
