//! H.264 and HEVC video decoders backed by platform hardware.
//!
//! Binds `rawshift-video-core`'s [`VideoDecoder`] contract to
//! `rawshift-hwdec`'s sequence seam, translating between rawshift's video
//! vocabulary and the hardware layer's. No `rawshift_hwdec` type appears in
//! this crate's public API.
//!
//! Software decode, through an FFmpeg installed on the system, is
//! `rawshift-video-libav`.
//!
//! Where no backend exists — `wasm32`, `musl`, Windows, or a Linux host with
//! no libva — [`VideoError::HwDecoderUnavailable`] is reported, and container
//! parsing, track enumeration and metadata keep working regardless.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use std::borrow::Cow;

use rawshift_core::CodecId;
use rawshift_hwdec as hw;
use rawshift_video_core::h264::BaseView;
use rawshift_video_core::{
    ChromaSubsampling, CicpColor, CodecConfig, ColorRange, DecodeLimits, FrameDesc,
    FramePixelFormat, MatrixCoefficients, Packet, Plane, VideoCodecId, VideoDecoder,
    VideoDecoderFactory, VideoError, VideoFrame, VideoResult, VideoTrack,
};

/// Register every hardware-backed decoder compiled into this build.
///
/// Push order is priority order; within a codec there is only one backend, so
/// the order between codecs is irrelevant.
pub fn register(registry: &mut rawshift_video_core::DecoderRegistry) {
    #[cfg(feature = "hevc")]
    registry.push(Box::new(HwDecoderFactory::new(VideoCodecId::Hevc)));
    #[cfg(feature = "h264")]
    registry.push(Box::new(HwDecoderFactory::new(VideoCodecId::H264)));
    let _ = registry;
}

/// Opens hardware-backed decoders for one codec.
#[derive(Debug, Clone, Copy)]
pub struct HwDecoderFactory {
    codec: VideoCodecId,
}

impl HwDecoderFactory {
    /// A factory for `codec`.
    #[must_use]
    pub const fn new(codec: VideoCodecId) -> Self {
        Self { codec }
    }

    /// The hardware layer's name for this codec, or `None` if it has no
    /// sequence path.
    fn hw_codec(self) -> Option<hw::HwCodec> {
        match self.codec {
            VideoCodecId::H264 => Some(hw::HwCodec::H264),
            VideoCodecId::Hevc => Some(hw::HwCodec::Hevc),
            _ => None,
        }
    }
}

/// Build the hardware configuration for a track.
///
/// The variant is the codec on both sides, so this cannot pair a record with
/// the wrong codec.
fn hw_config<'a>(codec: VideoCodecId, record: &'a [u8]) -> Option<hw::VideoConfig<'a>> {
    match codec {
        VideoCodecId::H264 => Some(hw::VideoConfig::Avcc(record)),
        VideoCodecId::Hevc => Some(hw::VideoConfig::Hvcc(record)),
        _ => None,
    }
}

/// Finds the base view of an H.264 stream, which is all that the hardware layer gets of one
/// with more views. Also returns the configuration record it gets. HEVC stays as it is.
fn base_view(codec: VideoCodecId, config: &CodecConfig) -> (Option<BaseView>, CodecConfig) {
    if codec != VideoCodecId::H264 {
        return (None, config.clone());
    }
    let (view, config) = BaseView::new(config);
    (Some(view), config)
}

impl VideoDecoderFactory for HwDecoderFactory {
    fn id(&self) -> CodecId {
        match self.codec {
            VideoCodecId::H264 => CodecId::new("h264/hwdec"),
            VideoCodecId::Hevc => CodecId::new("hevc/hwdec"),
            _ => CodecId::new("unknown/hwdec"),
        }
    }

    fn codec(&self) -> VideoCodecId {
        self.codec
    }

    fn supports(&self, track: &VideoTrack) -> bool {
        if track.codec != self.codec {
            return false;
        }
        // A track with no configuration record has no parameter sets and no
        // NAL length-prefix width, so no session could be opened for it.
        if track.codec_config.is_empty() {
            return false;
        }
        // Answer about this machine, not just the codec: the registry treats
        // `false` as "try the next backend", so claiming support without a
        // usable driver would strand the track here.
        self.hw_codec()
            .is_some_and(|codec| hw::available_video_codecs().contains(&codec))
    }

    fn open(&self, track: &VideoTrack, limits: DecodeLimits) -> VideoResult<Box<dyn VideoDecoder>> {
        if let Some(size) = track.dimensions {
            // Without the chroma, the luma samples alone. The rest is checked on the picture.
            let chroma = track.chroma.unwrap_or(ChromaSubsampling::Cs400);
            check_size(self.codec, limits, size, chroma)?;
        }
        let (base_view, record) = base_view(self.codec, &track.codec_config);
        let config =
            hw_config(self.codec, record.as_bytes()).ok_or(VideoError::UnsupportedCodec {
                codec: self.codec,
                fourcc: track.fourcc,
            })?;

        let inner = hw::video_decoder(config).map_err(|e| video_error(self.codec, e))?;

        Ok(Box::new(HwVideoDecoder {
            codec: self.codec,
            inner,
            base_view,
            color: track.color,
            limits,
        }))
    }
}

/// Translate a hardware error. The backend reports a stream it does not decode
/// as `Unavailable`, at open or on any packet, and that stays a capability gap:
/// it says nothing against the file.
fn video_error(codec: VideoCodecId, error: hw::HwDecodeError) -> VideoError {
    match error {
        hw::HwDecodeError::Unavailable { reason, .. } => VideoError::hw_unavailable(codec, reason),
        other => VideoError::decode(codec, other),
    }
}

/// Holds a picture to `limits`. The hardware layer takes no limits for a
/// sequence, so the size a container states is checked before it opens one, and
/// the size a picture has once it is decoded.
///
/// The bytes count as two for each sample, at every depth, as they do for FFmpeg. So
/// the same limits admit the same pictures, whichever backend decodes them.
fn check_size(
    codec: VideoCodecId,
    limits: DecodeLimits,
    size: rawshift_core::Dimensions,
    chroma: ChromaSubsampling,
) -> VideoResult<()> {
    let (width, height) = (size.width(), size.height());
    let refused = |reason| Err(VideoError::LimitExceeded { codec, reason });
    if !limits.admits_dimensions(width, height) {
        return refused(format!("the {width}x{height} picture is too large"));
    }
    let chroma_samples = match chroma {
        ChromaSubsampling::Cs400 => 0,
        chroma => {
            let (width, height) = chroma.chroma_dimensions(width, height);
            u64::from(width) * u64::from(height)
        }
    };
    let samples = u64::from(width) * u64::from(height) + 2 * chroma_samples;
    let bytes = samples.saturating_mul(2);
    if !limits.admits_bytes(bytes) {
        return refused(format!(
            "the {width}x{height} picture needs {bytes} bytes, which is too many"
        ));
    }
    Ok(())
}

/// A decoder driving one hardware sequence session.
struct HwVideoDecoder {
    codec: VideoCodecId,
    inner: Box<dyn hw::HwVideoDecoder>,
    /// Finds what the session gets of an H.264 stream with more views. `None` for HEVC.
    base_view: Option<BaseView>,
    /// What the container states.
    color: CicpColor,
    limits: DecodeLimits,
}

/// The range and matrix to read a decoded frame with.
///
/// What the bitstream states wins: it is what the samples were coded against,
/// and a container that disagrees is mistagged. The container answers where the
/// bitstream states nothing, and the picture height where neither names a
/// matrix.
fn resolve_color(
    signal: Option<hw::VideoSignal>,
    container: CicpColor,
    height: u32,
) -> (ColorRange, MatrixCoefficients) {
    let mut color = container;
    if let Some(signal) = signal {
        color.full_range = signal.full_range;
        let matrix = signal.matrix_coefficients.map(u16::from);
        if let Some(matrix) = matrix.filter(|&m| m != CicpColor::UNSPECIFIED.matrix) {
            color.matrix = matrix;
        }
    }
    (color.range(), color.resolved_matrix(height))
}

impl VideoDecoder for HwVideoDecoder {
    fn codec(&self) -> VideoCodecId {
        self.codec
    }

    fn send_packet(&mut self, packet: &Packet) -> VideoResult<()> {
        let data = match &mut self.base_view {
            Some(view) => match view.packet(&packet.data) {
                Some(data) => data,
                // It has no picture of the base view.
                None => return Ok(()),
            },
            None => Cow::Borrowed(&packet.data[..]),
        };
        self.inner
            .send_packet(&hw::VideoPacket {
                data: &data,
                pts: packet.pts,
                dts: packet.dts,
                is_sync: packet.is_keyframe,
            })
            .map_err(|e| video_error(self.codec, e))
    }

    fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
        let Some(frame) = self
            .inner
            .receive_frame()
            .map_err(|e| video_error(self.codec, e))?
        else {
            return Ok(None);
        };
        self.lift(frame).map(Some)
    }

    fn flush(&mut self) -> VideoResult<()> {
        self.inner.flush().map_err(|e| video_error(self.codec, e))
    }

    fn reset(&mut self) {
        self.inner.reset();
    }
}

impl HwVideoDecoder {
    /// Translate a hardware frame into rawshift's own, so no backend type
    /// crosses the boundary.
    fn lift(&self, frame: hw::VideoFrame) -> VideoResult<VideoFrame> {
        let (pts, poc, signal) = (frame.pts(), frame.poc(), frame.signal());
        let decoded = frame.into_frame();

        let format = match decoded.format() {
            hw::PixelFormat::Nv12 => FramePixelFormat::Nv12,
            hw::PixelFormat::P010 => FramePixelFormat::P010,
            hw::PixelFormat::I420 => FramePixelFormat::I420,
            hw::PixelFormat::I010 => FramePixelFormat::I010,
            hw::PixelFormat::P210 => FramePixelFormat::P210,
        };

        let dimensions = rawshift_core::Dimensions::new(decoded.width(), decoded.height())
            .map_err(|e| VideoError::decode(self.codec, e))?;
        let chroma = format.chroma_subsampling();
        check_size(self.codec, self.limits, dimensions, chroma)?;
        let (range, matrix) = resolve_color(signal, self.color, decoded.height());

        let planes = decoded
            .planes()
            .iter()
            .map(|p| Plane {
                data: p.data.clone(),
                stride: p.stride,
            })
            .collect();

        let desc = FrameDesc::new(format, dimensions, decoded.bit_depth(), range, matrix)
            .with_timing(pts, poc);

        VideoFrame::new(self.codec, desc, planes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawshift_video_core::{DecoderRegistry, TrackId};

    fn track(codec: VideoCodecId, config: Vec<u8>) -> VideoTrack {
        let mut t = VideoTrack::new(
            TrackId::new(1),
            codec,
            rawshift_core::Dimensions::new(1920, 1080).ok(),
            rawshift_core::metadata::URational::new(1, 1000),
        );
        t.codec_config = CodecConfig::new(config);
        t.color = CicpColor::UNSPECIFIED;
        t
    }

    #[test]
    fn the_bitstream_wins_over_the_container_where_it_states_something() {
        use {ColorRange::*, MatrixCoefficients::*};
        let color = |full_range, matrix: MatrixCoefficients| CicpColor {
            full_range,
            matrix: matrix.code_point(),
            ..CicpColor::UNSPECIFIED
        };
        let signal = |full_range, matrix_coefficients| {
            Some(hw::VideoSignal {
                full_range,
                matrix_coefficients,
            })
        };
        let nothing = CicpColor::UNSPECIFIED;

        for (stream, container, expected) in [
            // Studio range in a container tagged full range.
            (signal(false, None), color(true, Bt709), (Limited, Bt709)),
            (signal(true, None), nothing, (Full, Bt709)),
            // BT.2020 in Matroska, where the container's colour is not read.
            (signal(false, Some(9)), nothing, (Limited, Bt2020Ncl)),
            (
                signal(false, Some(9)),
                color(false, Bt709),
                (Limited, Bt2020Ncl),
            ),
            // A stream that says "unspecified" states no matrix.
            (
                signal(false, Some(2)),
                color(false, Bt2020Ncl),
                (Limited, Bt2020Ncl),
            ),
            (None, color(true, Bt2020Ncl), (Full, Bt2020Ncl)),
            (None, nothing, (Limited, Bt709)),
        ] {
            assert_eq!(
                resolve_color(stream, container, 1080),
                expected,
                "{stream:?} in {container:?}"
            );
        }
        assert_eq!(resolve_color(None, nothing, 480), (Limited, Bt601));
    }

    /// Hands out one frame, as a hardware session does.
    struct StubSession(Option<hw::VideoFrame>);

    impl hw::HwVideoDecoder for StubSession {
        fn codec(&self) -> hw::HwCodec {
            hw::HwCodec::Hevc
        }
        fn send_packet(&mut self, _: &hw::VideoPacket<'_>) -> Result<(), hw::HwDecodeError> {
            Ok(())
        }
        fn receive_frame(&mut self) -> Result<Option<hw::VideoFrame>, hw::HwDecodeError> {
            Ok(self.0.take())
        }
        fn flush(&mut self) -> Result<(), hw::HwDecodeError> {
            Ok(())
        }
        fn reset(&mut self) {
            self.0 = None;
        }
    }

    #[test]
    fn a_decoded_frame_keeps_its_timing_and_stated_colour() {
        let plane = |rows: usize| hw::Plane {
            data: vec![0; 2 * rows],
            stride: 2,
        };
        let decoded = hw::DecodedFrame::new(
            hw::PixelFormat::Nv12,
            2,
            2,
            8,
            hw::ColorRange::Limited,
            vec![plane(2), plane(1)],
        )
        .expect("a consistent frame");
        let frame = hw::VideoFrame::new(decoded, Some(42), 7).with_signal(Some(hw::VideoSignal {
            full_range: false,
            matrix_coefficients: Some(9),
        }));
        let mut decoder = HwVideoDecoder {
            codec: VideoCodecId::Hevc,
            inner: Box::new(StubSession(Some(frame))),
            base_view: None,
            color: CicpColor {
                full_range: true,
                ..CicpColor::UNSPECIFIED
            },
            limits: DecodeLimits::new(),
        };

        let frame = decoder.receive_frame().expect("receives").expect("a frame");
        assert_eq!(
            (frame.pts(), frame.width(), frame.height()),
            (Some(42), 2, 2)
        );
        assert_eq!(frame.range(), ColorRange::Limited);
        assert_eq!(frame.matrix(), MatrixCoefficients::Bt2020Ncl);
        assert!(decoder.receive_frame().expect("receives").is_none());
    }

    /// Keeps the packets that it gets.
    struct Recorder(std::sync::Arc<std::sync::Mutex<Vec<Vec<u8>>>>);

    impl hw::HwVideoDecoder for Recorder {
        fn codec(&self) -> hw::HwCodec {
            hw::HwCodec::H264
        }
        fn send_packet(&mut self, packet: &hw::VideoPacket<'_>) -> Result<(), hw::HwDecodeError> {
            self.0.lock().unwrap().push(packet.data.to_vec());
            Ok(())
        }
        fn receive_frame(&mut self) -> Result<Option<hw::VideoFrame>, hw::HwDecodeError> {
            Ok(None)
        }
        fn flush(&mut self) -> Result<(), hw::HwDecodeError> {
            Ok(())
        }
        fn reset(&mut self) {}
    }

    #[test]
    fn a_session_gets_the_base_view_of_an_h264_stream() {
        // Sequence parameter sets 0 and 1, of the base view and of another one, and a picture
        // parameter set for each.
        const SEQUENCE: &[u8] = &[0x67, 77, 0, 30, 0x95];
        const SUBSET: &[u8] = &[0x6f, 118, 0, 30, 0x4a];
        const PICTURE: &[u8] = &[0x68, 0xce, 0x38, 0x80];
        const OTHER_PICTURE: &[u8] = &[0x68, 0x4b, 0x8e, 0x20];
        const SLICE: &[u8] = &[0x65, 0x88, 0x80];
        const OTHER_SLICE: &[u8] = &[0x74, 0x40, 0, 0x88, 0x80];
        let record = |pictures: &[&[u8]]| {
            let mut out = vec![1, 77, 0, 30, 0xff, 0xe1, 0, SEQUENCE.len() as u8];
            out.extend(SEQUENCE);
            out.push(pictures.len() as u8);
            for set in pictures {
                out.extend([0, set.len() as u8]);
                out.extend(*set);
            }
            CodecConfig::new(out)
        };
        let packet = |units: &[&[u8]]| {
            let prefixed = |unit: &&[u8]| [&[0, 0, 0, unit.len() as u8], *unit].concat();
            units.iter().flat_map(prefixed).collect::<Vec<_>>()
        };

        let whole = record(&[PICTURE, OTHER_PICTURE]);
        let (view, config) = base_view(VideoCodecId::H264, &whole);
        assert_eq!(config, record(&[PICTURE]));
        let (none, same) = base_view(VideoCodecId::Hevc, &whole);
        assert!(none.is_none() && same == whole);

        let sent = std::sync::Arc::default();
        let mut decoder = HwVideoDecoder {
            codec: VideoCodecId::H264,
            inner: Box::new(Recorder(std::sync::Arc::clone(&sent))),
            base_view: view,
            color: CicpColor::UNSPECIFIED,
            limits: DecodeLimits::new(),
        };
        for units in [
            &[SEQUENCE, SUBSET, PICTURE, OTHER_PICTURE, SLICE, OTHER_SLICE][..],
            &[OTHER_PICTURE, OTHER_SLICE],
            &[SLICE],
        ] {
            let packet = Packet::new(TrackId::new(1), packet(units));
            decoder.send_packet(&packet).expect("is taken");
        }
        let expected = [
            packet(&[SEQUENCE, SUBSET, PICTURE, SLICE, OTHER_SLICE]),
            packet(&[SLICE]),
        ];
        assert_eq!(*sent.lock().unwrap(), expected);
    }

    #[test]
    fn a_422_frame_stays_one() {
        // 2x2 in 16-bit words, with a row of chroma for each row of luma.
        let plane = |first: u8| hw::Plane {
            data: (first..first + 8).collect(),
            stride: 4,
        };
        let planes = vec![plane(0), plane(8)];
        let range = hw::ColorRange::Limited;
        let decoded = hw::DecodedFrame::new(hw::PixelFormat::P210, 2, 2, 10, range, planes)
            .expect("a consistent frame");
        let decoder = HwVideoDecoder {
            codec: VideoCodecId::Hevc,
            inner: Box::new(StubSession(None)),
            base_view: None,
            color: CicpColor::UNSPECIFIED,
            limits: DecodeLimits::new().with_max_width(2),
        };
        let coded = hw::VideoFrame::new(decoded, None, 0);
        let small = HwVideoDecoder {
            inner: Box::new(StubSession(None)),
            limits: decoder.limits.with_max_width(1),
            ..decoder
        };
        let refused = small.lift(coded.clone());
        assert!(matches!(refused, Err(VideoError::LimitExceeded { .. })));
        let frame = HwVideoDecoder {
            limits: DecodeLimits::new().with_max_width(2),
            ..small
        }
        .lift(coded)
        .expect("lifts");
        assert_eq!(frame.format(), FramePixelFormat::P210);
        assert_eq!(frame.planes()[1].data, plane(8).data);
    }

    #[test]
    fn the_byte_limit_counts_two_bytes_for_each_sample() {
        use ChromaSubsampling::{Cs400, Cs420, Cs422, Cs444};
        let codec = VideoCodecId::Hevc;
        // 15 luma samples, and chroma that is rounded up.
        let size = rawshift_core::Dimensions::new(5, 3).unwrap();
        for (chroma, bytes) in [(Cs400, 30), (Cs420, 54), (Cs422, 66), (Cs444, 90)] {
            let limits = DecodeLimits::new().with_max_image_bytes(bytes);
            check_size(codec, limits, size, chroma).unwrap();
            let error = check_size(codec, limits.with_max_image_bytes(bytes - 1), size, chroma);
            assert!(
                matches!(&error, Err(VideoError::LimitExceeded { reason, .. })
                    if reason.contains(&bytes.to_string())),
                "{error:?}"
            );
        }

        // On a decoded picture: 2x2 in 8 bits has 6 samples.
        let plane = |rows: usize| hw::Plane {
            data: vec![0; 2 * rows],
            stride: 2,
        };
        let planes = vec![plane(2), plane(1)];
        let range = hw::ColorRange::Limited;
        let decoded = hw::DecodedFrame::new(hw::PixelFormat::Nv12, 2, 2, 8, range, planes)
            .expect("a consistent frame");
        let receive = |bytes| {
            let frame = hw::VideoFrame::new(decoded.clone(), None, 0);
            let mut decoder = HwVideoDecoder {
                codec,
                inner: Box::new(StubSession(Some(frame))),
                base_view: None,
                color: CicpColor::UNSPECIFIED,
                limits: DecodeLimits::new().with_max_image_bytes(bytes),
            };
            decoder.receive_frame()
        };
        assert!(receive(12).unwrap().is_some());
        assert!(matches!(receive(11), Err(VideoError::LimitExceeded { .. })));

        // On the size that the container states, before a session opens.
        let hevc = HwDecoderFactory::new(codec);
        let mut track = track(codec, vec![0u8; 32]);
        let luma = 1920 * 1080 * 2;
        let refuses = |track: &VideoTrack, bytes| {
            let limits = DecodeLimits::new().with_max_image_bytes(bytes);
            matches!(
                hevc.open(track, limits),
                Err(VideoError::LimitExceeded { .. })
            )
        };
        assert!(refuses(&track, luma - 1));
        assert!(!refuses(&track, luma), "the chroma is not known");
        track.chroma = Some(Cs420);
        assert!(refuses(&track, luma));
        assert!(!refuses(&track, luma / 2 * 3));
    }

    #[test]
    fn a_factory_only_claims_its_own_codec() {
        let hevc = HwDecoderFactory::new(VideoCodecId::Hevc);
        assert!(!hevc.supports(&track(VideoCodecId::H264, vec![0u8; 32])));
    }

    #[test]
    fn a_track_without_a_configuration_record_is_never_claimed() {
        // No parameter sets and no NAL length-prefix width means no session
        // could be opened, so claiming it would strand the track.
        let hevc = HwDecoderFactory::new(VideoCodecId::Hevc);
        assert!(!hevc.supports(&track(VideoCodecId::Hevc, Vec::new())));
    }

    #[test]
    fn support_tracks_what_the_machine_can_actually_do() {
        // supports() must answer about this machine, since the registry reads
        // `false` as "try the next backend".
        for (codec, hw_codec) in [
            (VideoCodecId::Hevc, hw::HwCodec::Hevc),
            (VideoCodecId::H264, hw::HwCodec::H264),
        ] {
            let factory = HwDecoderFactory::new(codec);
            let claimed = factory.supports(&track(codec, vec![0u8; 32]));
            let available = hw::available_video_codecs().contains(&hw_codec);
            assert_eq!(claimed, available, "{codec}");
        }
    }

    #[test]
    fn codec_ids_are_stable_and_namespaced() {
        assert_eq!(
            HwDecoderFactory::new(VideoCodecId::H264).id().id,
            "h264/hwdec"
        );
        assert_eq!(
            HwDecoderFactory::new(VideoCodecId::Hevc).id().id,
            "hevc/hwdec"
        );
    }

    #[test]
    fn registration_matches_the_compiled_features() {
        let mut registry = DecoderRegistry::new();
        register(&mut registry);

        let expected = usize::from(cfg!(feature = "hevc")) + usize::from(cfg!(feature = "h264"));
        assert_eq!(registry.factories().len(), expected);
    }

    #[test]
    fn only_an_unavailable_decoder_is_a_capability_gap() {
        let codec = hw::HwCodec::Hevc;
        let unavailable = hw::HwDecodeError::Unavailable {
            codec,
            reason: "4:2:2".to_owned(),
        };
        let malformed = hw::HwDecodeError::Decode {
            codec,
            message: "truncated".to_owned(),
        };
        assert!(video_error(VideoCodecId::Hevc, unavailable).is_capability_gap());
        assert!(!video_error(VideoCodecId::Hevc, malformed).is_capability_gap());
    }

    #[test]
    fn opening_without_a_backend_reports_unavailable_not_unsupported() {
        // On a machine or build with no hardware decoder this must be a
        // capability gap a caller can act on, never a claim the codec is
        // unknown.
        let hevc = HwDecoderFactory::new(VideoCodecId::Hevc);
        if hw::available_video_codecs().contains(&hw::HwCodec::Hevc) {
            eprintln!("skipping: this machine has an HEVC decoder");
            return;
        }
        let track = track(VideoCodecId::Hevc, vec![0u8; 32]);
        let small = DecodeLimits::new().with_max_width(1919);
        assert!(matches!(
            hevc.open(&track, small),
            Err(VideoError::LimitExceeded { .. })
        ));
        match hevc.open(&track, DecodeLimits::new()) {
            Ok(_) => panic!("no backend, yet a decoder opened"),
            Err(e) => assert!(e.is_capability_gap(), "{e}"),
        }
    }
}
