//! The decoding contracts and the backend registry.

use gamut_core::DecodeLimits;
use rawshift_core::CodecId;

use crate::error::{VideoError, VideoResult};
use crate::frame::VideoFrame;
use crate::id::VideoCodecId;
use crate::packet::Packet;
use crate::track::VideoTrack;

/// A decoder for one video track.
///
/// **Send-packet / receive-frame**, not `decode(packet) -> frame`. Coded order
/// and display order differ whenever a stream reorders (B pictures,
/// hierarchical GOPs), so one packet may make zero, one, or several frames
/// available. The split is also the shape every hardware decode API natively
/// has.
///
/// Drive it as:
///
/// ```text
/// while let Some(packet) = demuxer.next_packet()? {
///     decoder.send_packet(&packet)?;
///     while let Some(frame) = decoder.receive_frame()? { sink(frame); }
/// }
/// decoder.flush()?;
/// while let Some(frame) = decoder.receive_frame()? { sink(frame); }
/// ```
///
/// Frames arrive in **display order**; a caller must not reorder them.
pub trait VideoDecoder: Send {
    /// The codec this decoder decodes.
    fn codec(&self) -> VideoCodecId;

    /// Submit one access unit, making zero or more frames available to
    /// [`receive_frame`](Self::receive_frame).
    ///
    /// After [`reset`](Self::reset), packets before the next random access
    /// point reference pictures that are gone; they are dropped and `Ok(())`
    /// is returned, so seeking into the middle of a GOP is not an error.
    ///
    /// # Errors
    ///
    /// [`VideoError::Decode`] when the access unit is malformed, refers to a
    /// picture that is known to be missing, or the backend fails, and
    /// [`VideoError::HwDecoderUnavailable`] when it is intact but needs
    /// something the backend does not do.
    /// [`VideoError::LimitExceeded`] when the picture is larger than the
    /// decoder was opened for. The decoder stays usable after any of them: a
    /// caller can skip the packet and go on. Where later pictures can refer to
    /// the one that failed, the packets up to the next random access point are
    /// dropped.
    fn send_packet(&mut self, packet: &Packet) -> VideoResult<()>;

    /// Take the next frame in display order, or `None` when none is ready.
    ///
    /// `None` is the normal state while a reordering stream fills its buffer;
    /// it means "not yet", not "end of stream". Only
    /// [`flush`](Self::flush) establishes the latter.
    ///
    /// # Errors
    ///
    /// [`VideoError::Decode`] when the picture turns out to be damaged, or
    /// reading it back fails. A backend that decodes ahead can also report here
    /// what [`send_packet`](Self::send_packet) would have. As there, the decoder
    /// stays usable, and frames can follow the error.
    fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>>;

    /// Signal end of stream: every buffered picture becomes available to
    /// [`receive_frame`](Self::receive_frame).
    ///
    /// Without this the last few frames of every reordered stream are never
    /// emitted. The decoder stays usable afterwards, from the next random
    /// access point on.
    ///
    /// # Errors
    ///
    /// As [`send_packet`](Self::send_packet). A decoder that a
    /// [`DecoderRegistry`] opened also fails with [`VideoError::Decode`] when
    /// it took packets since it was opened, [`reset`](Self::reset), or last
    /// flushed, and has neither returned a frame for them nor failed. Without
    /// that, packets that decoding could not start on would look like the end
    /// of the stream.
    fn flush(&mut self) -> VideoResult<()>;

    /// Discard all state **without** emitting buffered frames — the seek path.
    fn reset(&mut self);
}

/// Opens decoders for tracks it supports.
///
/// One factory per backend per codec. Registered in a [`DecoderRegistry`],
/// which picks between them.
pub trait VideoDecoderFactory: Send + Sync {
    /// Stable `"{format}/{impl}"` identifier, e.g. `"h264/vaapi"`.
    fn id(&self) -> CodecId;

    /// The codec this factory decodes.
    fn codec(&self) -> VideoCodecId;

    /// Whether this backend can decode this specific track **right now**.
    ///
    /// Answers about the runtime too, not just the codec: a VAAPI factory
    /// returns `false` with no libva, no device, or no driver support for the
    /// track's profile. This is the **only** signal that lets the registry try
    /// the next backend — a factory that accepts a track and then fails in
    /// [`open`](Self::open) is reported to the caller rather than retried.
    fn supports(&self, track: &VideoTrack) -> bool;

    /// What is missing where [`supports`](Self::supports) is `false`, for the
    /// message of the error a caller gets when no backend takes the track.
    ///
    /// Provided: says nothing.
    fn unsupported_reason(&self, _track: &VideoTrack) -> Option<String> {
        None
    }

    /// Open a decoder for `track` that refuses a picture past `limits`.
    ///
    /// # Errors
    ///
    /// Any failure to start a session, and [`VideoError::LimitExceeded`] when
    /// the track's configuration already states a larger picture. Reaching here after `supports` returned
    /// `true` is terminal for the whole open, by the contract above.
    fn open(&self, track: &VideoTrack, limits: DecodeLimits) -> VideoResult<Box<dyn VideoDecoder>>;
}

/// Backends to try, in order.
///
/// **Push order is priority order**, and `supports() == false` is the only
/// thing that falls through to the next entry. A backend that accepts a track
/// and then fails produces an error rather than a silent retry, so a genuine
/// backend fault is never disguised as "unsupported".
///
/// This mirrors the fallback contract `gamut-codec-abi` documents for image
/// codestream backends, adopted deliberately so both media behave the same.
#[derive(Default)]
pub struct DecoderRegistry {
    factories: Vec<Box<dyn VideoDecoderFactory>>,
}

impl DecoderRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a factory, at lowest priority.
    pub fn push(&mut self, factory: Box<dyn VideoDecoderFactory>) {
        self.factories.push(factory);
    }

    /// Append a factory and return the registry, for chaining at startup.
    #[must_use]
    pub fn with(mut self, factory: Box<dyn VideoDecoderFactory>) -> Self {
        self.push(factory);
        self
    }

    /// Every registered factory, in priority order.
    #[must_use]
    pub fn factories(&self) -> &[Box<dyn VideoDecoderFactory>] {
        &self.factories
    }

    /// Whether any registered backend can decode `track` right now.
    #[must_use]
    pub fn supports(&self, track: &VideoTrack) -> bool {
        self.factories.iter().any(|f| f.supports(track))
    }

    /// Open a decoder for `track` using the first backend that supports it.
    ///
    /// # Errors
    ///
    /// Whatever that backend's [`open`](VideoDecoderFactory::open) fails with.
    /// [`VideoError::UnsupportedCodec`] when no factory for the codec is
    /// registered at all, and
    /// [`VideoError::HwDecoderUnavailable`] when factories for the codec exist
    /// but none supports this track on this machine — the distinction between
    /// "not built" and "no device", which callers act on differently.
    pub fn open(
        &self,
        track: &VideoTrack,
        limits: DecodeLimits,
    ) -> VideoResult<Box<dyn VideoDecoder>> {
        let mut saw_codec = false;
        let mut reasons = Vec::new();
        for factory in &self.factories {
            if factory.codec() != track.codec {
                continue;
            }
            saw_codec = true;
            if factory.supports(track) {
                let inner = factory.open(track, limits)?;
                return Ok(Box::new(Accountable {
                    inner,
                    sent: 0,
                    answered: false,
                    first: None,
                }));
            }
            reasons.extend(factory.unsupported_reason(track));
        }

        if saw_codec {
            let mut reason =
                "a decoder is compiled in, but no backend on this machine supports this track"
                    .to_owned();
            if !reasons.is_empty() {
                reason = format!("{reason} ({})", reasons.join("; "));
            }
            Err(VideoError::hw_unavailable(track.codec, reason))
        } else {
            Err(VideoError::UnsupportedCodec {
                codec: track.codec,
                fourcc: track.fourcc,
            })
        }
    }
}

/// Holds a backend to what [`VideoDecoder::flush`] says about packets that nothing
/// comes out of. Backends drop packets they cannot start on, and may hold back
/// pictures they do not trust, without a word.
struct Accountable {
    inner: Box<dyn VideoDecoder>,
    /// How many packets went in since the decoder was opened, reset, or flushed.
    sent: u64,
    /// Whether a frame or an error came out since the first of them.
    answered: bool,
    /// The frame that a flush took to see whether there is one.
    first: Option<VideoFrame>,
}

impl Accountable {
    fn take(&mut self) -> VideoResult<Option<VideoFrame>> {
        let result = self.inner.receive_frame();
        self.answered |= !matches!(result, Ok(None));
        result
    }
}

impl VideoDecoder for Accountable {
    fn codec(&self) -> VideoCodecId {
        self.inner.codec()
    }

    fn send_packet(&mut self, packet: &Packet) -> VideoResult<()> {
        // An empty packet repeats the frame before it, and has none of its own.
        if !packet.data.is_empty() {
            // What came out until now belongs to the packets before.
            self.answered &= self.sent > 0;
            self.sent += 1;
        }
        let result = self.inner.send_packet(packet);
        self.answered |= result.is_err();
        result
    }

    fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
        match self.first.take() {
            Some(frame) => Ok(Some(frame)),
            None => self.take(),
        }
    }

    fn flush(&mut self) -> VideoResult<()> {
        let sent = std::mem::take(&mut self.sent);
        self.inner.flush()?;
        if sent == 0 || self.answered || self.first.is_some() {
            return Ok(());
        }
        self.first = self.take()?;
        if self.first.is_none() {
            let reason = format!(
                "none of the {sent} packets gave a frame, because decoding could not start on them"
            );
            return Err(VideoError::decode(self.codec(), reason));
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.inner.reset();
        self.sent = 0;
        self.first = None;
    }
}

impl std::fmt::Debug for DecoderRegistry {
    /// Lists the registered ids: the factories themselves are trait objects
    /// with nothing else printable, and the order is the interesting part.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecoderRegistry")
            .field(
                "factories",
                &self.factories.iter().map(|f| f.id().id).collect::<Vec<_>>(),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::{CicpColor, CodecConfig, Rotation};
    use rawshift_core::Dimensions;
    use rawshift_core::metadata::URational;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn track(codec: VideoCodecId) -> VideoTrack {
        VideoTrack {
            id: crate::id::TrackId::new(1),
            codec,
            fourcc: None,
            codec_id: None,
            dimensions: Dimensions::new(1920, 1080).ok(),
            clean_aperture: None,
            color: CicpColor::UNSPECIFIED,
            bit_depth: None,
            chroma: None,
            frame_rate: None,
            time_base: URational::new(1, 1000),
            duration: None,
            frame_count: None,
            rotation: Rotation::None,
            codec_config: CodecConfig::default(),
        }
    }

    struct StubDecoder(VideoCodecId);
    impl VideoDecoder for StubDecoder {
        fn codec(&self) -> VideoCodecId {
            self.0
        }
        fn send_packet(&mut self, _p: &Packet) -> VideoResult<()> {
            Ok(())
        }
        fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
            Ok(None)
        }
        fn flush(&mut self) -> VideoResult<()> {
            Ok(())
        }
        fn reset(&mut self) {}
    }

    struct StubFactory {
        id: &'static str,
        codec: VideoCodecId,
        supports: bool,
        opens: Arc<AtomicUsize>,
        open_fails: bool,
    }

    impl VideoDecoderFactory for StubFactory {
        fn id(&self) -> CodecId {
            CodecId::new(self.id)
        }
        fn codec(&self) -> VideoCodecId {
            self.codec
        }
        fn supports(&self, _t: &VideoTrack) -> bool {
            self.supports
        }
        fn unsupported_reason(&self, _t: &VideoTrack) -> Option<String> {
            Some(format!("{} found no device", self.id))
        }
        fn open(
            &self,
            _t: &VideoTrack,
            _limits: DecodeLimits,
        ) -> VideoResult<Box<dyn VideoDecoder>> {
            self.opens.fetch_add(1, Ordering::SeqCst);
            if self.open_fails {
                Err(VideoError::decode(self.codec, "backend fault"))
            } else {
                Ok(Box::new(StubDecoder(self.codec)))
            }
        }
    }

    /// `Box<dyn VideoDecoder>` is not `Debug`, so `expect_err` does not apply.
    fn expect_err(result: VideoResult<Box<dyn VideoDecoder>>, context: &str) -> VideoError {
        match result {
            Ok(_) => panic!("expected an error: {context}"),
            Err(e) => e,
        }
    }

    fn expect_ok(result: VideoResult<Box<dyn VideoDecoder>>, context: &str) {
        if let Err(e) = result {
            panic!("expected success ({context}), got {e}");
        }
    }

    /// `opens` counts the calls to `open`. Tests run in parallel, so each one
    /// passes counters of its own.
    fn factory(
        id: &'static str,
        codec: VideoCodecId,
        supports: bool,
        opens: &Arc<AtomicUsize>,
        open_fails: bool,
    ) -> Box<dyn VideoDecoderFactory> {
        Box::new(StubFactory {
            id,
            codec,
            supports,
            opens: Arc::clone(opens),
            open_fails,
        })
    }

    #[test]
    fn push_order_is_priority_order() {
        let first = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(AtomicUsize::new(0));
        let reg = DecoderRegistry::new()
            .with(factory(
                "h264/first",
                VideoCodecId::H264,
                true,
                &first,
                false,
            ))
            .with(factory(
                "h264/second",
                VideoCodecId::H264,
                true,
                &second,
                false,
            ));

        expect_ok(
            reg.open(&track(VideoCodecId::H264), DecodeLimits::new()),
            "a supporting backend",
        );
        assert_eq!(first.load(Ordering::SeqCst), 1, "first should have won");
        assert_eq!(
            second.load(Ordering::SeqCst),
            0,
            "second should not be tried"
        );
    }

    #[test]
    fn an_unsupporting_backend_falls_through_to_the_next() {
        let first = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(AtomicUsize::new(0));
        let reg = DecoderRegistry::new()
            .with(factory(
                "h264/first",
                VideoCodecId::H264,
                false,
                &first,
                false,
            ))
            .with(factory(
                "h264/second",
                VideoCodecId::H264,
                true,
                &second,
                false,
            ));

        expect_ok(
            reg.open(&track(VideoCodecId::H264), DecodeLimits::new()),
            "a supporting backend",
        );
        assert_eq!(
            first.load(Ordering::SeqCst),
            0,
            "unsupporting must not open"
        );
        assert_eq!(second.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_backend_that_accepts_then_fails_is_not_retried_elsewhere() {
        // The core of the fallback contract: only supports()==false falls
        // through, so a genuine backend fault surfaces instead of being
        // disguised as "unsupported" by a later backend succeeding.
        let first = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(AtomicUsize::new(0));
        let reg = DecoderRegistry::new()
            .with(factory(
                "h264/first",
                VideoCodecId::H264,
                true,
                &first,
                true,
            ))
            .with(factory(
                "h264/second",
                VideoCodecId::H264,
                true,
                &second,
                false,
            ));

        let err = expect_err(
            reg.open(&track(VideoCodecId::H264), DecodeLimits::new()),
            "the fault must propagate",
        );
        assert!(err.to_string().contains("backend fault"), "{err}");
        assert_eq!(second.load(Ordering::SeqCst), 0, "must not fall through");
    }

    #[test]
    fn no_factory_for_the_codec_is_unsupported_not_unavailable() {
        let reg = DecoderRegistry::new().with(factory(
            "h264/vaapi",
            VideoCodecId::H264,
            true,
            &Arc::default(),
            false,
        ));
        let err = expect_err(
            reg.open(&track(VideoCodecId::ProRes), DecodeLimits::new()),
            "no ProRes factory",
        );
        assert!(
            matches!(err, VideoError::UnsupportedCodec { .. }),
            "expected UnsupportedCodec, got {err}"
        );
    }

    #[test]
    fn a_compiled_codec_with_no_usable_backend_is_unavailable_not_unsupported() {
        // The distinction a caller acts on: "rebuild with the feature" versus
        // "this machine has no GPU".
        let reg = DecoderRegistry::new().with(factory(
            "hevc/vaapi",
            VideoCodecId::Hevc,
            false,
            &Arc::default(),
            false,
        ));
        let err = expect_err(
            reg.open(&track(VideoCodecId::Hevc), DecodeLimits::new()),
            "no backend supports it",
        );
        assert!(
            matches!(err, VideoError::HwDecoderUnavailable { .. }),
            "expected HwDecoderUnavailable, got {err}"
        );
        assert!(err.is_capability_gap());
        assert!(err.to_string().contains("hevc/vaapi found no device"));
    }

    #[test]
    fn an_empty_registry_reports_unsupported() {
        let reg = DecoderRegistry::new();
        assert!(!reg.supports(&track(VideoCodecId::H264)));
        assert!(matches!(
            reg.open(&track(VideoCodecId::H264), DecodeLimits::new()),
            Err(VideoError::UnsupportedCodec { .. })
        ));
    }

    /// Starts on a packet that begins with 1, as a backend starts on a keyframe,
    /// fails on a 9, and holds one frame back.
    #[derive(Default)]
    struct Starter {
        started: bool,
        held: Option<VideoFrame>,
        ready: Option<VideoFrame>,
    }

    impl VideoDecoder for Starter {
        fn codec(&self) -> VideoCodecId {
            VideoCodecId::H264
        }
        fn send_packet(&mut self, packet: &Packet) -> VideoResult<()> {
            use crate::frame::{FrameDesc, FramePixelFormat, Plane};
            match packet.data.first() {
                Some(9) => return Err(VideoError::decode(self.codec(), "damaged")),
                Some(1) => self.started = true,
                _ => {}
            }
            if self.started {
                let plane = |len| Plane {
                    data: vec![0; len],
                    stride: 2,
                };
                let desc = FrameDesc::new(
                    FramePixelFormat::Nv12,
                    Dimensions::new(2, 2).unwrap(),
                    8,
                    gamut_color::ColorRange::Limited,
                    gamut_color::MatrixCoefficients::Bt709,
                )
                .with_timing(packet.pts, 0);
                let frame = VideoFrame::new(self.codec(), desc, vec![plane(4), plane(2)])?;
                self.ready = self.held.replace(frame);
            }
            Ok(())
        }
        fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
            Ok(self.ready.take())
        }
        fn flush(&mut self) -> VideoResult<()> {
            self.started = false;
            self.ready = self.held.take();
            Ok(())
        }
        fn reset(&mut self) {
            *self = Self::default();
        }
    }

    struct StarterFactory;

    impl VideoDecoderFactory for StarterFactory {
        fn id(&self) -> CodecId {
            CodecId::new("h264/starter")
        }
        fn codec(&self) -> VideoCodecId {
            VideoCodecId::H264
        }
        fn supports(&self, _t: &VideoTrack) -> bool {
            true
        }
        fn open(&self, _t: &VideoTrack, _l: DecodeLimits) -> VideoResult<Box<dyn VideoDecoder>> {
            Ok(Box::new(Starter::default()))
        }
    }

    #[test]
    fn packets_without_a_frame_are_not_a_quiet_end_of_the_stream() {
        let registry = DecoderRegistry::new().with(Box::new(StarterFactory));
        let mut decoder = registry
            .open(&track(VideoCodecId::H264), DecodeLimits::new())
            .unwrap_or_else(|error| panic!("{error}"));
        let packet = |data: &[u8], pts| {
            let mut packet = Packet::new(crate::id::TrackId::new(1), data.to_vec());
            packet.pts = Some(pts);
            packet
        };
        let next = |decoder: &mut Box<dyn VideoDecoder>| {
            let frame = decoder.receive_frame().unwrap();
            frame.map(|frame| frame.pts().unwrap())
        };
        let silent = |result: VideoResult<()>, packets: &str| {
            let error = result.expect_err("nothing came out");
            assert!(matches!(error, VideoError::Decode { .. }), "{error}");
            assert!(error.to_string().contains(packets), "{error}");
        };

        // Nothing went in, so nothing is missing.
        decoder.flush().unwrap();
        decoder.send_packet(&packet(&[], 0)).unwrap();
        decoder.flush().unwrap();

        for pts in 0..3 {
            decoder.send_packet(&packet(&[0], pts)).unwrap();
            assert_eq!(next(&mut decoder), None);
        }
        silent(decoder.flush(), "3 packets");
        // Reported once.
        decoder.flush().unwrap();

        // A frame that only the flush releases still comes out, first and once.
        decoder.send_packet(&packet(&[1], 5)).unwrap();
        decoder.flush().unwrap();
        assert_eq!(next(&mut decoder), Some(5));
        assert_eq!(next(&mut decoder), None);

        // The frames of one stretch do not answer for the next.
        decoder.send_packet(&packet(&[0], 6)).unwrap();
        silent(decoder.flush(), "1 packets");

        decoder.send_packet(&packet(&[1], 7)).unwrap();
        decoder.send_packet(&packet(&[2], 8)).unwrap();
        assert_eq!(next(&mut decoder), Some(7));
        decoder.flush().unwrap();
        assert_eq!(next(&mut decoder), Some(8));

        // A reset forgets the packets, and a frame that waits.
        decoder.send_packet(&packet(&[0], 9)).unwrap();
        decoder.reset();
        decoder.flush().unwrap();
        decoder.send_packet(&packet(&[1], 10)).unwrap();
        decoder.flush().unwrap();
        decoder.reset();
        assert_eq!(next(&mut decoder), None);

        // The caller already knows.
        assert!(decoder.send_packet(&packet(&[9], 11)).is_err());
        decoder.send_packet(&packet(&[0], 12)).unwrap();
        decoder.flush().unwrap();
    }

    #[test]
    fn debug_lists_ids_in_priority_order() {
        let reg = DecoderRegistry::new()
            .with(factory(
                "hevc/vaapi",
                VideoCodecId::Hevc,
                true,
                &Arc::default(),
                false,
            ))
            .with(factory(
                "h264/vaapi",
                VideoCodecId::H264,
                true,
                &Arc::default(),
                false,
            ));
        let printed = format!("{reg:?}");
        assert!(printed.contains("hevc/vaapi"), "{printed}");
        assert!(
            printed.find("hevc/vaapi") < printed.find("h264/vaapi"),
            "order must be visible: {printed}"
        );
    }
}
