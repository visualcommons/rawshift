//! Opens decoders, and keeps why a better one was passed over.

use rawshift_video_core::{
    DecodeLimits, DecoderRegistry, Packet, VideoCodecId, VideoDecoder, VideoError, VideoFrame,
    VideoResult, VideoTrack,
};

/// Opens a decoder for `track` with the first backend in `registry` that supports it.
///
/// Where backends before that one do not, their reasons are added to each error that says
/// that it cannot decode something. The hardware decodes less than FFmpeg does, so a caller
/// has to learn that FFmpeg was not found.
pub(crate) fn open(
    registry: &DecoderRegistry,
    track: &VideoTrack,
    limits: DecodeLimits,
) -> VideoResult<Box<dyn VideoDecoder>> {
    let mut reasons = Vec::new();
    let mut is_supported = false;
    for factory in registry.factories() {
        if factory.codec() != track.codec {
            continue;
        }
        if factory.supports(track) {
            is_supported = true;
            break;
        }
        reasons.extend(factory.unsupported_reason(track));
    }
    let opened = registry.open(track, limits);
    // Where nothing supports the track, the registry gives the reasons itself.
    if !is_supported || reasons.is_empty() {
        return opened;
    }
    let passed_over = reasons.join("; ");
    match opened {
        Ok(inner) => Ok(Box::new(SecondChoice { inner, passed_over })),
        Err(error) => Err(explain(error, &passed_over)),
    }
}

/// Adds why the backends before were `passed_over` to an error that says that this one
/// cannot decode something. Every other error is about the file.
fn explain(error: VideoError, passed_over: &str) -> VideoError {
    match error {
        VideoError::HwDecoderUnavailable { codec, reason } => VideoError::hw_unavailable(
            codec,
            format!("{reason} (a decoder that goes first was not available: {passed_over})"),
        ),
        other => other,
    }
}

/// A decoder that was opened because the ones before it do not support the track.
struct SecondChoice {
    inner: Box<dyn VideoDecoder>,
    passed_over: String,
}

impl VideoDecoder for SecondChoice {
    fn codec(&self) -> VideoCodecId {
        self.inner.codec()
    }

    fn send_packet(&mut self, packet: &Packet) -> VideoResult<()> {
        let result = self.inner.send_packet(packet);
        result.map_err(|error| explain(error, &self.passed_over))
    }

    fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
        let result = self.inner.receive_frame();
        result.map_err(|error| explain(error, &self.passed_over))
    }

    fn flush(&mut self) -> VideoResult<()> {
        let result = self.inner.flush();
        result.map_err(|error| explain(error, &self.passed_over))
    }

    fn reset(&mut self) {
        self.inner.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawshift_core::CodecId;
    use rawshift_video_core::{TrackId, VideoDecoderFactory};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const CODEC: VideoCodecId = VideoCodecId::H264;

    /// Fails as the hardware does on a frame that refers to others, and on an empty packet
    /// as on a damaged one.
    struct Keyframes;

    impl VideoDecoder for Keyframes {
        fn codec(&self) -> VideoCodecId {
            CODEC
        }
        fn send_packet(&mut self, packet: &Packet) -> VideoResult<()> {
            Err(if packet.data.is_empty() {
                VideoError::decode(CODEC, "damaged")
            } else {
                VideoError::hw_unavailable(CODEC, "keyframes only")
            })
        }
        fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
            Err(VideoError::hw_unavailable(CODEC, "keyframes only"))
        }
        fn flush(&mut self) -> VideoResult<()> {
            Err(VideoError::hw_unavailable(CODEC, "keyframes only"))
        }
        fn reset(&mut self) {}
    }

    struct Backend {
        /// Why it does not support any track, if it does not.
        missing: Option<&'static str>,
        opens: bool,
    }

    impl VideoDecoderFactory for Backend {
        fn id(&self) -> CodecId {
            CodecId::new("h264/stub")
        }
        fn codec(&self) -> VideoCodecId {
            CODEC
        }
        fn supports(&self, _: &VideoTrack) -> bool {
            self.missing.is_none()
        }
        fn unsupported_reason(&self, _: &VideoTrack) -> Option<String> {
            self.missing.map(str::to_owned)
        }
        fn open(&self, _: &VideoTrack, _: DecodeLimits) -> VideoResult<Box<dyn VideoDecoder>> {
            if self.opens {
                Ok(Box::new(Keyframes))
            } else {
                Err(VideoError::hw_unavailable(CODEC, "10 bits"))
            }
        }
    }

    fn open_with(backends: Vec<Backend>) -> VideoResult<Box<dyn VideoDecoder>> {
        let mut registry = DecoderRegistry::new();
        for backend in backends {
            registry.push(Box::new(backend));
        }
        open_from(&registry)
    }

    fn open_from(registry: &DecoderRegistry) -> VideoResult<Box<dyn VideoDecoder>> {
        let time_base = rawshift_core::metadata::URational::new(1, 1000);
        let track = VideoTrack::new(TrackId::new(1), CODEC, None, time_base);
        open(registry, &track, DecodeLimits::new())
    }

    const FFMPEG: Backend = Backend {
        missing: Some("no FFmpeg here"),
        opens: false,
    };
    const HARDWARE: Backend = Backend {
        missing: None,
        opens: true,
    };

    fn packet(data: &[u8]) -> Packet {
        Packet::new(TrackId::new(1), data.to_vec())
    }

    #[test]
    fn a_refusal_says_why_the_better_decoder_was_passed_over() {
        let mut decoder = open_with(vec![FFMPEG, HARDWARE]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(decoder.codec(), CODEC);
        for error in [
            decoder.send_packet(&packet(&[1])).unwrap_err(),
            decoder.receive_frame().unwrap_err(),
            decoder.flush().unwrap_err(),
        ] {
            assert!(error.is_capability_gap());
            let message = error.to_string();
            assert!(message.contains("keyframes only"), "{message}");
            assert!(message.contains("no FFmpeg here"), "{message}");
        }
        // A damaged file is not the fault of a missing decoder.
        let error = decoder.send_packet(&packet(&[])).unwrap_err();
        assert!(!error.is_capability_gap());
        assert!(!error.to_string().contains("FFmpeg"), "{error}");

        // The same where the hardware refuses the track.
        let refuses = Backend {
            opens: false,
            ..HARDWARE
        };
        let error = open_with(vec![FFMPEG, refuses]).err().expect("10 bits");
        let message = error.to_string();
        assert!(message.contains("10 bits") && message.contains("no FFmpeg here"));
    }

    #[test]
    fn nothing_is_added_without_a_decoder_that_was_passed_over() {
        let mut decoder = open_with(vec![HARDWARE, FFMPEG]).unwrap_or_else(|e| panic!("{e}"));
        let error = decoder.send_packet(&packet(&[1])).unwrap_err();
        assert!(!error.to_string().contains("FFmpeg"), "{error}");
        // The registry lists the reasons itself, once.
        let error = open_with(vec![FFMPEG]).err().expect("no decoder");
        assert_eq!(error.to_string().matches("no FFmpeg here").count(), 1);
    }

    /// Counts how often it is reset.
    struct CountsResets(Arc<AtomicUsize>);

    impl VideoDecoder for CountsResets {
        fn codec(&self) -> VideoCodecId {
            CODEC
        }
        fn send_packet(&mut self, _: &Packet) -> VideoResult<()> {
            Ok(())
        }
        fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
            Ok(None)
        }
        fn flush(&mut self) -> VideoResult<()> {
            Ok(())
        }
        fn reset(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn a_reset_reaches_the_decoder_that_was_opened() {
        let resets = Arc::new(AtomicUsize::new(0));
        let mut decoder = SecondChoice {
            inner: Box::new(CountsResets(Arc::clone(&resets))),
            passed_over: "no FFmpeg here".to_owned(),
        };
        decoder.reset();
        assert_eq!(resets.load(Ordering::Relaxed), 1);
    }

    /// A backend for a codec that the track does not have.
    struct OtherCodec(Backend);

    impl VideoDecoderFactory for OtherCodec {
        fn id(&self) -> CodecId {
            CodecId::new("hevc/stub")
        }
        fn codec(&self) -> VideoCodecId {
            VideoCodecId::Hevc
        }
        fn supports(&self, track: &VideoTrack) -> bool {
            self.0.supports(track)
        }
        fn unsupported_reason(&self, track: &VideoTrack) -> Option<String> {
            self.0.unsupported_reason(track)
        }
        fn open(
            &self,
            track: &VideoTrack,
            limits: DecodeLimits,
        ) -> VideoResult<Box<dyn VideoDecoder>> {
            self.0.open(track, limits)
        }
    }

    #[test]
    fn a_refusal_leaves_out_the_decoders_of_other_codecs() {
        let mut registry = DecoderRegistry::new();
        registry.push(Box::new(OtherCodec(Backend {
            missing: Some("no HEVC here"),
            opens: false,
        })));
        registry.push(Box::new(FFMPEG));
        registry.push(Box::new(HARDWARE));
        let mut decoder = open_from(&registry).unwrap_or_else(|e| panic!("{e}"));
        let message = decoder.send_packet(&packet(&[1])).unwrap_err().to_string();
        assert!(message.contains("no FFmpeg here"), "{message}");
        assert!(!message.contains("no HEVC here"), "{message}");
    }
}
