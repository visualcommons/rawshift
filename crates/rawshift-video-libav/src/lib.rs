//! Video decoders backed by the FFmpeg installed on the system.
//!
//! Binds `rawshift-video-core`'s [`VideoDecoder`] contract to `rawshift-libav`,
//! which opens FFmpeg at run time and holds all of its FFI. No `rawshift_libav`
//! type appears in this crate's public API.
//!
//! HEVC, H.264, AV1, VP9, and ProRes decode completely: every frame, in display
//! order, with one exception in H.264, below. ProRes comes out at 10 or 12 bits,
//! in 4:2:2 or 4:4:4, with its alpha where it has any, and the others at 8 or 10
//! bits, in 4:2:0 or 4:2:2. Without a supported FFmpeg, or on a target other than
//! 64-bit linux-gnu, a factory supports no track, and says why.
//!
//! An H.264 stream that reorders pictures, and does not state by how many, comes out later
//! than others: after as many frames as its level has room for, up to 15. That holds after
//! each seek too. FFmpeg would otherwise drop the frames that come late. It still does, without
//! an error, where the level is too low for the stream's size or reordering, which the standard
//! forbids. The [README][delay] says more.
//!
//! Of an H.264 stream with more views or layers than one (MVC, SVC), the base view comes out.
//! A packet with nothing of it is taken without an error, and gives no frame.
//!
//! # Damaged streams
//!
//! A packet FFmpeg finds an error in fails. The frames decoded before it still
//! come out, with two exceptions in H.264, which the README describes. Then
//! decoding goes on from the next random access point. The packets up to there
//! are dropped without an error, because their pictures can refer to the damaged
//! one.
//!
//! An H.264 packet that tells the decoder to forget a picture from before the last recovery
//! point decodes with FFmpeg's concealment instead, because a healthy stream can do that too.
//! The damage that FFmpeg finds in a slice is still an error there, but a missing reference
//! picture can go unnoticed. In any H.264 packet, so can a slice that is cut short or whose
//! data was changed. The [README][damaged] has the details.
//!
//! [delay]: https://github.com/visualcommons/rawshift/blob/master/crates/rawshift-video-libav/README.md#delay
//! [damaged]: https://github.com/visualcommons/rawshift/blob/master/crates/rawshift-video-libav/README.md#damaged-streams

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod h264;

use std::borrow::Cow;
use std::collections::VecDeque;

use rawshift_core::{CodecId, Dimensions};
use rawshift_libav::{Codec, Decoder, Frame, LibavError, probe};
use rawshift_video_core::h264::BaseView;
use rawshift_video_core::{
    ChromaSubsampling, CicpColor, ColorRange, DecodeLimits, FrameDesc, FramePixelFormat,
    MatrixCoefficients, NalLengthSize, Packet, Plane, VideoCodecId, VideoDecoder,
    VideoDecoderFactory, VideoError, VideoFrame, VideoResult, VideoTrack, is_random_access_point,
    split_length_prefixed,
};

use h264::References;

/// Register a decoder for every codec compiled into this build.
///
/// The hardware backends have never decoded an inter frame on a device, so an
/// application that has both registers this one first.
pub fn register(registry: &mut rawshift_video_core::DecoderRegistry) {
    #[cfg(feature = "hevc")]
    registry.push(Box::new(LibavDecoderFactory::new(VideoCodecId::Hevc)));
    #[cfg(feature = "h264")]
    registry.push(Box::new(LibavDecoderFactory::new(VideoCodecId::H264)));
    #[cfg(feature = "av1")]
    registry.push(Box::new(LibavDecoderFactory::new(VideoCodecId::Av1)));
    #[cfg(feature = "vp9")]
    registry.push(Box::new(LibavDecoderFactory::new(VideoCodecId::Vp9)));
    #[cfg(feature = "prores")]
    registry.push(Box::new(LibavDecoderFactory::new(VideoCodecId::ProRes)));
    let _ = registry;
}

/// Opens FFmpeg decoders for one codec.
#[derive(Debug, Clone, Copy)]
pub struct LibavDecoderFactory {
    codec: VideoCodecId,
}

impl LibavDecoderFactory {
    /// A factory for `codec`.
    #[must_use]
    pub const fn new(codec: VideoCodecId) -> Self {
        Self { codec }
    }
}

/// FFmpeg's name for a codec, or `None` for one this crate does not decode.
fn libav_codec(codec: VideoCodecId) -> Option<Codec> {
    match codec {
        VideoCodecId::Hevc => Some(Codec::Hevc),
        VideoCodecId::H264 => Some(Codec::H264),
        VideoCodecId::Av1 => Some(Codec::Av1),
        VideoCodecId::Vp9 => Some(Codec::Vp9),
        VideoCodecId::ProRes => Some(Codec::ProRes),
        _ => None,
    }
}

/// The layout of a decoded frame, or `None` for one that [`FramePixelFormat`] does not
/// have, or that is not tested for the codec.
fn pixel_format(
    codec: VideoCodecId,
    chroma: ChromaSubsampling,
    bit_depth: u8,
    has_alpha: bool,
) -> Option<FramePixelFormat> {
    if codec == VideoCodecId::ProRes {
        return match (chroma, bit_depth, has_alpha) {
            (ChromaSubsampling::Cs422, 10, false) => Some(FramePixelFormat::I210),
            (ChromaSubsampling::Cs422, 12, false) => Some(FramePixelFormat::I212),
            (ChromaSubsampling::Cs444, 10, false) => Some(FramePixelFormat::I410),
            (ChromaSubsampling::Cs444, 12, false) => Some(FramePixelFormat::I412),
            (ChromaSubsampling::Cs422, 10, true) => Some(FramePixelFormat::I210Alpha),
            (ChromaSubsampling::Cs422, 12, true) => Some(FramePixelFormat::I212Alpha),
            (ChromaSubsampling::Cs444, 10, true) => Some(FramePixelFormat::I410Alpha),
            (ChromaSubsampling::Cs444, 12, true) => Some(FramePixelFormat::I412Alpha),
            _ => None,
        };
    }
    if has_alpha {
        return None;
    }
    match (chroma, bit_depth) {
        (ChromaSubsampling::Cs420, 8) => Some(FramePixelFormat::I420),
        (ChromaSubsampling::Cs420, 10) => Some(FramePixelFormat::I010),
        (ChromaSubsampling::Cs422, 8) => Some(FramePixelFormat::I422),
        (ChromaSubsampling::Cs422, 10) => Some(FramePixelFormat::I210),
        _ => None,
    }
}

fn unsupported_format(chroma: ChromaSubsampling, bit_depth: u8, has_alpha: bool) -> String {
    let alpha = if has_alpha { " with alpha" } else { "" };
    format!("{bit_depth}-bit {chroma:?} video{alpha} is not supported")
}

impl VideoDecoderFactory for LibavDecoderFactory {
    fn id(&self) -> CodecId {
        match self.codec {
            VideoCodecId::Hevc => CodecId::new("hevc/libav"),
            VideoCodecId::H264 => CodecId::new("h264/libav"),
            VideoCodecId::Av1 => CodecId::new("av1/libav"),
            VideoCodecId::Vp9 => CodecId::new("vp9/libav"),
            VideoCodecId::ProRes => CodecId::new("prores/libav"),
            _ => CodecId::new("unknown/libav"),
        }
    }

    fn codec(&self) -> VideoCodecId {
        self.codec
    }

    fn supports(&self, track: &VideoTrack) -> bool {
        self.unsupported_reason(track).is_none()
    }

    fn unsupported_reason(&self, track: &VideoTrack) -> Option<String> {
        let Some(codec) = libav_codec(self.codec).filter(|_| track.codec == self.codec) else {
            return Some(format!("no FFmpeg decoder is used for {}", track.codec));
        };
        // AVI and MXF files have none, but the demuxers build one if they find parameter sets.
        if track.codec_config.is_empty() && matches!(codec, Codec::Hevc | Codec::H264) {
            return Some(
                "the track has no configuration record, and no parameter sets were found in it"
                    .to_owned(),
            );
        }
        // The depth that ProRes comes out at does not depend on what a container states.
        if codec != Codec::ProRes
            && let (Some(chroma), Some(depth)) = (track.chroma, track.bit_depth)
            && pixel_format(self.codec, chroma, depth.bits(), false).is_none()
        {
            return Some(unsupported_format(chroma, depth.bits(), false));
        }
        match probe(codec) {
            Ok(_) => None,
            Err(LibavError::Unavailable { reason, .. }) => Some(reason),
            Err(error) => Some(error.to_string()),
        }
    }

    fn open(&self, track: &VideoTrack, limits: DecodeLimits) -> VideoResult<Box<dyn VideoDecoder>> {
        let codec = libav_codec(self.codec)
            .filter(|_| track.codec == self.codec)
            .ok_or(VideoError::UnsupportedCodec {
                codec: track.codec,
                fourcc: track.fourcc,
            })?;
        let mut track = track.clone();
        let mut base_view = None;
        if codec == Codec::H264 {
            let (view, config) = BaseView::new(&track.codec_config);
            track.codec_config = config;
            base_view = Some(view);
        }
        let code = track.fourcc.map_or(Vec::new(), |code| code.get().to_vec());
        let config: &[u8] = match codec {
            // MP4 has a `vpcC` record, which the decoder has no use for.
            Codec::Vp9 => &[],
            // The code says at how many bits the samples come out.
            Codec::ProRes => &code,
            _ => track.codec_config.as_bytes(),
        };
        let inner =
            Decoder::open(codec, config, limits).map_err(|error| video_error(self.codec, error))?;
        Ok(Box::new(LibavDecoder {
            inner,
            references: (codec == Codec::H264).then(|| References::new(&track.codec_config)),
            base_view,
            track,
            ready: VecDeque::new(),
            phase: Phase::Opened,
            start: None,
            last: None,
            starts: VecDeque::new(),
            output: 0,
        }))
    }
}

fn video_error(codec: VideoCodecId, error: LibavError) -> VideoError {
    match error {
        LibavError::Unavailable { reason, .. } => VideoError::hw_unavailable(codec, reason),
        LibavError::LimitExceeded { reason, .. } => VideoError::LimitExceeded { codec, reason },
        LibavError::Decode { message, .. } => VideoError::decode(codec, message),
        LibavError::Damaged { .. } => VideoError::decode(codec, "the picture is damaged"),
        other => VideoError::decode(codec, other),
    }
}

/// Where a decoder is in its stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// It has had no packet it can start on. Such packets are dropped.
    Opened,
    /// The same, after a seek, an error, or the end of the stream. The frames shown
    /// before the packet it starts on are dropped too.
    Interrupted,
    /// Packets go to FFmpeg.
    Decoding,
    /// The end was signalled. FFmpeg takes a packet only after a reset.
    Ended,
}

/// Why no frame came out.
struct Failure {
    error: VideoError,
    /// The display time of a picture that FFmpeg decoded, and reports as damaged only now.
    damaged: Option<i64>,
}

struct LibavDecoder {
    track: VideoTrack,
    inner: Decoder,
    /// Which pictures an H.264 stream names. `None` for the other codecs.
    references: Option<References>,
    /// Finds what FFmpeg gets of an H.264 stream with more views. `None` for the other codecs.
    base_view: Option<BaseView>,
    /// Frames taken from FFmpeg before the caller asked for them.
    ready: VecDeque<VideoFrame>,
    phase: Phase,
    /// After an interruption, the display time of the random access point that decoding
    /// goes on from. Frames shown before it are dropped.
    start: Option<i64>,
    /// The display time of the frame that the last packet belongs to.
    last: Option<i64>,
    /// The display times of the last random access points.
    starts: VecDeque<i64>,
    /// How many frames came out so far.
    output: i32,
}

impl VideoDecoder for LibavDecoder {
    fn codec(&self) -> VideoCodecId {
        self.track.codec
    }

    fn send_packet(&mut self, packet: &Packet) -> VideoResult<()> {
        // A container stores a frame that repeats the one before it as an empty sample.
        // For FFmpeg an empty packet is the end of the stream.
        if packet.data.is_empty() {
            return Ok(());
        }
        let data = match &mut self.base_view {
            Some(view) => match view.packet(&packet.data) {
                Some(data) => data,
                // It has no picture of the base view.
                None => return Ok(()),
            },
            None => Cow::Borrowed(&packet.data[..]),
        };
        // FFmpeg takes no packet while frames wait. The packet is submitted even if that
        // fails, because it may be the one to start again on.
        let taken = self.take_ready();
        let sent = self.submit(packet, &data);
        taken.and(sent)
    }

    fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
        if let Some(frame) = self.ready.pop_front() {
            return Ok(Some(frame));
        }
        self.receive().map_err(|failure| self.recover(failure))
    }

    fn flush(&mut self) -> VideoResult<()> {
        if self.phase == Phase::Decoding {
            self.inner
                .flush()
                .map_err(|error| video_error(self.track.codec, error))?;
            self.phase = Phase::Ended;
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.ready.clear();
        self.interrupt();
    }
}

impl LibavDecoder {
    /// Forgets the stream up to here, except for the frames in `ready`.
    fn interrupt(&mut self) {
        self.inner.reset();
        if let Some(references) = &mut self.references {
            references.reset();
        }
        self.phase = Phase::Interrupted;
        self.start = None;
        self.starts.clear();
    }

    /// Goes on after a failure, from a point that does not depend on what failed.
    fn recover(&mut self, failure: Failure) -> VideoError {
        match failure.damaged {
            // The packet it came from may be some way back, and one to go on from already
            // sent.
            Some(pts) => match self.starts.iter().find(|&&start| start > pts) {
                Some(&start) => self.start = Some(start),
                None => self.interrupt(),
            },
            // It is the last packet's.
            None => {
                self.keep_frames_before(self.last);
                self.interrupt();
            }
        }
        failure.error
    }

    /// Moves the frames that wait in FFmpeg to `ready`.
    fn take_ready(&mut self) -> VideoResult<()> {
        let mut result = Ok(());
        while matches!(self.phase, Phase::Decoding | Phase::Ended) {
            match self.receive() {
                Ok(Some(frame)) => self.ready.push_back(frame),
                Ok(None) => break,
                Err(failure) => {
                    let error = self.recover(failure);
                    result = result.and(Err(error));
                }
            }
        }
        if self.phase == Phase::Ended {
            self.interrupt();
        }
        result
    }

    /// Sends `data`, which is what FFmpeg gets of `packet`.
    fn submit(&mut self, packet: &Packet, data: &[u8]) -> VideoResult<()> {
        // Where the coded picture cannot say, the demuxer has already read it, or trusts
        // the container.
        let (codec, config) = (self.track.codec, &self.track.codec_config);
        let starts = is_random_access_point(codec, config, data);
        let starts = starts.unwrap_or(packet.is_keyframe);
        if matches!(self.phase, Phase::Opened | Phase::Interrupted) {
            // After another H.264 picture than an IDR one, pictures can come that are shown
            // before it and refer to what is missing. Only the display time tells them apart.
            if !starts || (packet.pts.is_none() && self.may_have_leading(data)) {
                return Ok(());
            }
            if self.phase == Phase::Interrupted {
                self.start = packet.pts;
            }
            self.phase = Phase::Decoding;
        }
        if starts {
            // FFmpeg holds at most 16 pictures back.
            if self.starts.len() == 32 {
                self.starts.pop_front();
            }
            self.starts.extend(packet.pts);
        }
        self.last = packet.pts;
        if let Some(references) = &mut self.references {
            let earlier = references.names_earlier(data, starts);
            // Where the stream does not say how far it reorders pictures, FFmpeg has to hold back
            // as many as it could, or it drops those that come late.
            let in_order = references.keeps_storage_order();
            // FFmpeg gives a frame the time of its first field.
            self.last = references.frame_begins(data, packet.pts);
            self.inner
                .allow_unknown_pictures(earlier)
                .and_then(|()| self.inner.output_in_decoding_order(in_order))
                .map_err(|error| video_error(codec, error))?;
        }
        match self.inner.send_packet(data, packet.pts) {
            Ok(()) => Ok(()),
            // It may refer to a picture before the start, and is not shown either way.
            Err(LibavError::Decode { .. }) if self.is_before_start(packet.pts) => Ok(()),
            Err(error) => {
                let error = video_error(codec, error);
                Err(self.recover(Failure {
                    error,
                    damaged: None,
                }))
            }
        }
    }

    /// Whether the pictures after a random access point can be some that FFmpeg cannot decode
    /// and does not leave out. It leaves out those of HEVC.
    fn may_have_leading(&self, data: &[u8]) -> bool {
        let codec = self.track.codec;
        codec == VideoCodecId::H264
            && NalLengthSize::from_config(codec, &self.track.codec_config).is_some_and(|size| {
                !split_length_prefixed(data, size)
                    .any(|unit| unit.first().is_some_and(|header| header & 0x1f == 5))
            })
    }

    /// Takes the frames FFmpeg still holds, except for a damaged one.
    fn keep_frames_before(&mut self, damaged: Option<i64>) {
        // Without its display time there is no telling which one it is.
        if damaged.is_none() || self.inner.flush().is_err() {
            return;
        }
        loop {
            match self.receive() {
                Ok(Some(frame)) if frame.pts() == damaged => {}
                Ok(Some(frame)) => self.ready.push_back(frame),
                // It can itself come out as an error, with others behind it.
                Err(failure) if failure.damaged == damaged => {}
                Ok(None) | Err(_) => break,
            }
        }
    }

    /// Whether a picture is shown before the one decoding started on after a seek.
    fn is_before_start(&self, pts: Option<i64>) -> bool {
        matches!((pts, self.start), (Some(pts), Some(start)) if pts < start)
    }

    /// The next frame out of FFmpeg.
    fn receive(&mut self) -> Result<Option<VideoFrame>, Failure> {
        loop {
            match self.inner.receive_bytes() {
                Ok(None) => return Ok(None),
                Ok(Some(frame)) if self.is_before_start(frame.pts()) => {}
                Ok(Some(frame)) => {
                    return self.lift(frame).map(Some).map_err(|error| Failure {
                        error,
                        damaged: None,
                    });
                }
                Err(LibavError::Damaged { pts, .. }) if self.is_before_start(pts) => {}
                Err(error) => {
                    let damaged = match error {
                        LibavError::Damaged { pts, .. } => pts,
                        _ => None,
                    };
                    let error = video_error(self.track.codec, error);
                    return Err(Failure { error, damaged });
                }
            }
        }
    }

    /// Translates a frame into rawshift's own.
    fn lift(&mut self, mut frame: Frame<u8>) -> VideoResult<VideoFrame> {
        let codec = self.track.codec;
        let (width, height, bit_depth) = (frame.width(), frame.height(), frame.bit_depth());
        let (chroma, pts) = (frame.chroma(), frame.pts());
        let alpha = frame.take_alpha();
        let has_alpha = alpha.is_some();
        let format = pixel_format(codec, chroma, bit_depth, has_alpha).ok_or_else(|| {
            let reason = unsupported_format(chroma, bit_depth, has_alpha);
            VideoError::hw_unavailable(codec, reason)
        })?;
        let dimensions =
            Dimensions::new(width, height).map_err(|error| VideoError::decode(codec, error))?;
        let (range, matrix) = resolve_color(codec, frame.colour(), self.track.color, height);

        // The rows have no padding.
        let sample = format.bytes_per_sample();
        let (chroma_width, _) = chroma.chroma_dimensions(width, height);
        let [y, cb, cr] = frame.into_planes();
        let plane = |data, columns: u32| Plane {
            data,
            stride: columns as usize * sample,
        };
        let mut planes = vec![
            plane(y, width),
            plane(cb, chroma_width),
            plane(cr, chroma_width),
        ];
        planes.extend(alpha.map(|alpha| plane(alpha, width)));
        let desc = FrameDesc::new(format, dimensions, bit_depth, range, matrix)
            .with_timing(pts, self.output);
        self.output = self.output.wrapping_add(1);
        VideoFrame::new(codec, desc, planes)
    }
}

/// The range and matrix to read a decoded frame with.
///
/// What the bitstream states wins: it is what the samples were coded against. FFmpeg
/// reports a stream without a colour description like one that states the limited range
/// and nothing else, so for such a stream the container answers, and the picture height
/// where neither names a matrix.
///
/// ProRes differs in two ways. Its frame header has no range, and FFmpeg reports every
/// frame as limited, whatever the container states. And the header also writes a colour that
/// is not stated as 0 (SMPTE RDD 36, 6.1.1), which as a matrix would be RGB elsewhere.
fn resolve_color(
    codec: VideoCodecId,
    stream: rawshift_libav::Cicp,
    container: CicpColor,
    height: u32,
) -> (ColorRange, MatrixCoefficients) {
    let mut stream = CicpColor {
        primaries: stream.color_primaries,
        transfer: stream.transfer_characteristics,
        matrix: stream.matrix_coefficients,
        full_range: stream.full_range,
    };
    let mut color = container;
    if codec == VideoCodecId::ProRes {
        color.full_range = false;
        for code_point in [
            &mut stream.primaries,
            &mut stream.transfer,
            &mut stream.matrix,
        ] {
            if *code_point == 0 {
                *code_point = CicpColor::UNSPECIFIED.matrix;
            }
        }
    }
    if stream != CicpColor::UNSPECIFIED {
        color.full_range = stream.full_range;
        if stream.matrix != CicpColor::UNSPECIFIED.matrix {
            color.matrix = stream.matrix;
        }
    }
    (color.range(), color.resolved_matrix(height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawshift_core::metadata::URational;
    use rawshift_video_core::{CodecConfig, DecoderRegistry, TrackId};

    const CODECS: [VideoCodecId; 5] = [
        VideoCodecId::Hevc,
        VideoCodecId::H264,
        VideoCodecId::Av1,
        VideoCodecId::Vp9,
        VideoCodecId::ProRes,
    ];

    fn track(codec: VideoCodecId, config: Vec<u8>) -> VideoTrack {
        let mut track = VideoTrack::new(
            TrackId::new(1),
            codec,
            Dimensions::new(1920, 1080).ok(),
            URational::new(1, 1000),
        );
        track.codec_config = CodecConfig::new(config);
        track
    }

    #[test]
    fn support_is_what_the_installed_ffmpeg_has() {
        for codec in CODECS {
            let factory = LibavDecoderFactory::new(codec);
            let track = track(codec, vec![0; 32]);
            let installed = probe(libav_codec(codec).unwrap()).is_ok();
            assert_eq!(factory.supports(&track), installed);
            let reason = factory.unsupported_reason(&track);
            assert_eq!(reason.is_none(), installed);
            if !installed {
                assert!(reason.unwrap().contains("FFmpeg"));
                let error = factory.open(&track, DecodeLimits::new()).err().unwrap();
                assert!(error.is_capability_gap(), "{error}");
            }
        }
    }

    #[test]
    fn a_track_that_cannot_be_decoded_is_not_claimed() {
        let hevc = LibavDecoderFactory::new(VideoCodecId::Hevc);
        let reason = |track| hevc.unsupported_reason(track).unwrap_or_default();
        let h264 = track(VideoCodecId::H264, vec![0; 32]);
        assert!(reason(&h264).contains("H.264"));
        assert!(matches!(
            hevc.open(&h264, DecodeLimits::new()),
            Err(VideoError::UnsupportedCodec { .. })
        ));

        let bare = track(VideoCodecId::Hevc, Vec::new());
        assert!(reason(&bare).contains("configuration record"));

        let mut deep = track(VideoCodecId::Hevc, vec![0; 32]);
        deep.bit_depth = rawshift_core::BitDepth::from_bits(12);
        deep.chroma = Some(ChromaSubsampling::Cs420);
        assert!(reason(&deep).contains("12-bit"));

        let other = LibavDecoderFactory::new(VideoCodecId::Other);
        assert!(!other.supports(&track(VideoCodecId::Other, Vec::new())));

        // What an MXF states about ProRes is not what decides.
        let prores = LibavDecoderFactory::new(VideoCodecId::ProRes);
        let mut stated = track(VideoCodecId::ProRes, Vec::new());
        let bare = prores.supports(&stated);
        stated.bit_depth = rawshift_core::BitDepth::from_bits(8);
        stated.chroma = Some(ChromaSubsampling::Cs420);
        assert_eq!(prores.supports(&stated), bare);
    }

    #[test]
    fn registration_matches_the_compiled_features() {
        let mut registry = DecoderRegistry::new();
        register(&mut registry);
        let ids: Vec<_> = registry.factories().iter().map(|f| f.id().id).collect();
        let expected = [
            ("hevc/libav", cfg!(feature = "hevc")),
            ("h264/libav", cfg!(feature = "h264")),
            ("av1/libav", cfg!(feature = "av1")),
            ("vp9/libav", cfg!(feature = "vp9")),
            ("prores/libav", cfg!(feature = "prores")),
        ];
        let expected: Vec<_> = expected.iter().filter(|e| e.1).map(|e| e.0).collect();
        assert_eq!(ids, expected);
        assert_eq!(
            LibavDecoderFactory::new(VideoCodecId::Other).id().id,
            "unknown/libav"
        );
    }

    #[test]
    fn errors_keep_their_meaning() {
        let codec = Codec::H264;
        let lift = |error| video_error(VideoCodecId::H264, error);
        let gap = lift(LibavError::Unavailable {
            codec,
            reason: "none installed".to_owned(),
        });
        assert!(gap.is_capability_gap());
        assert!(gap.to_string().contains("none installed"), "{gap}");
        let limit = lift(LibavError::LimitExceeded {
            codec,
            reason: "9x9".to_owned(),
        });
        assert!(matches!(limit, VideoError::LimitExceeded { reason, .. } if reason == "9x9"));
        let damaged = lift(LibavError::Decode {
            codec,
            message: "cut short".to_owned(),
        });
        assert!(matches!(damaged, VideoError::Decode { message, .. } if message == "cut short"));
        let late = lift(LibavError::Damaged {
            codec,
            pts: Some(1),
        });
        assert!(matches!(late, VideoError::Decode { .. }));
    }

    #[test]
    fn the_stream_wins_over_the_container_where_it_states_something() {
        use {ColorRange::*, MatrixCoefficients::*};
        let stream = |matrix_coefficients, full_range| rawshift_libav::Cicp {
            color_primaries: 2,
            transfer_characteristics: 2,
            matrix_coefficients,
            full_range,
        };
        let container = |matrix: MatrixCoefficients, full_range| CicpColor {
            matrix: matrix.code_point(),
            full_range,
            ..CicpColor::UNSPECIFIED
        };
        let nothing = CicpColor::UNSPECIFIED;
        for (stream, container, expected) in [
            (
                stream(9, false),
                container(Bt709, true),
                (Limited, Bt2020Ncl),
            ),
            (
                stream(2, true),
                container(Bt2020Ncl, false),
                (Full, Bt2020Ncl),
            ),
            // A stream that states nothing.
            (
                stream(2, false),
                container(Bt2020Ncl, true),
                (Full, Bt2020Ncl),
            ),
            (stream(2, false), nothing, (Limited, Bt709)),
        ] {
            let hevc = VideoCodecId::Hevc;
            assert_eq!(resolve_color(hevc, stream, container, 1080), expected);
        }
        assert_eq!(
            resolve_color(VideoCodecId::Hevc, stream(2, false), nothing, 480),
            (Limited, Bt601)
        );
        // ProRes states no range, and writes 0 for a matrix that it does not state.
        for (matrix, expected) in [(1, Bt709), (9, Bt2020Ncl), (0, Bt601), (2, Bt601)] {
            let mut header = stream(matrix, false);
            for stated in [0, 2, 1] {
                (header.color_primaries, header.transfer_characteristics) = (stated, stated);
                assert_eq!(
                    resolve_color(VideoCodecId::ProRes, header, container(Bt601, true), 1080),
                    (Limited, expected),
                    "matrix {matrix}, primaries {stated}"
                );
            }
        }
    }
}
