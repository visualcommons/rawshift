//! VAAPI decoding of coded video sequences.
//!
//! Where [`super::still`]-shaped decoding handles one independent picture,
//! this owns a *session*: parameter sets that persist across access units, a
//! picture buffer, and the output-ordering that reordered streams require.
//!
//! # Current scope
//!
//! **HEVC and H.264 random access points only.** In HEVC those are the IRAP
//! access units. In H.264 they are IDR pictures, and pictures at a recovery
//! point that promises exact output from there on. An access unit that
//! references other pictures is reported as [`HwDecodeError::Unavailable`]
//! rather than decoded incorrectly.
//!
//! That is a real capability, not a stub: it covers keyframe extraction,
//! poster frames, timeline thumbnails and scrubbing, and it decodes a
//! recording completely if every access unit in it is a random access point.
//!
//! The H.264 path has not been run on a device.
//!
//! Inter-frame decoding is a purely internal change behind this unchanged
//! API: it adds a decoded picture buffer, picture order counts, reference
//! marking and reference lists, and removes the rejection below. No part of
//! the public seam moves, so it needs no second breaking release.

use crate::{
    CodecConfig, DecodeLimits, DecodedFrame, HwCodec, HwDecodeError, HwVideoDecoder,
    StillDecodeRequest, VideoConfig, VideoFrame, VideoPacket,
};

use super::{h264, hevc};

/// Open a sequence decoder for `config`.
pub fn open(config: VideoConfig<'_>) -> Result<Box<dyn HwVideoDecoder>, HwDecodeError> {
    let codec = config.codec();
    let caps = super::probe();

    let supported = match codec {
        HwCodec::Hevc => caps.hevc_any(),
        HwCodec::H264 => caps.h264_any(),
        HwCodec::Av1 => false,
    };
    if !supported {
        let reason = match codec {
            HwCodec::Av1 => "AV1 video sequences are not implemented; AV1 stills use `decoder()`",
            _ => "the VAAPI driver exposes no decode entry point for this codec",
        };
        return Err(super::unavailable(codec, reason));
    }

    // Validate the configuration record now, so a stream that cannot work
    // fails at open rather than on the first packet.
    let no_session = "the VAAPI driver exposes no decode session for this codec";
    let (nal_length_size, stream) = match config {
        VideoConfig::Hvcc(record) => {
            let parsed = hevc::parse_hvcc(record).map_err(|e| super::header_err(codec, e))?;
            let still =
                super::decoder(codec).ok_or_else(|| super::unavailable(codec, no_session))?;
            let record = record.to_vec();
            (parsed.nal_length_size, Stream::Hevc { record, still })
        }
        VideoConfig::Avcc(record) => {
            let parsed = h264::parse_avcc(record).map_err(|e| super::header_err(codec, e))?;
            require_one(parsed.sets.sequences().map(|sps| {
                let sps = sps.map_err(|e| super::header_err(codec, e))?;
                caps.h264_profile(&sps)
            }))?;
            let decoder = super::VaapiStillDecoder::open(codec)
                .map_err(|reason| super::unavailable(codec, reason))?;
            let stream = Stream::H264 {
                sets: parsed.sets.clone(),
                configured: parsed.sets,
                decoder: Box::new(decoder),
            };
            (parsed.nal_length_size, stream)
        }
    };
    Ok(Box::new(VaapiVideoDecoder::new(nal_length_size, stream)))
}

/// Fails with the first error if there is one and nothing succeeds. A record that carries no
/// parameter sets, because they are in the packets, passes.
fn require_one<T, E>(results: impl Iterator<Item = Result<T, E>>) -> Result<(), E> {
    let mut first = None;
    for result in results {
        match result {
            Ok(_) => return Ok(()),
            Err(error) => first = first.or(Some(error)),
        }
    }
    first.map_or(Ok(()), Err)
}

/// Decodes one H.264 picture that refers to no other.
pub(super) trait H264PictureDecoder: Send {
    fn decode_picture(
        &mut self,
        picture: &h264::Picture<'_>,
        limits: &DecodeLimits,
    ) -> Result<DecodedFrame, HwDecodeError>;
}

/// What a session keeps between packets, for each codec.
enum Stream {
    Hevc {
        /// The configuration record, kept because every decode submits it and it
        /// must survive [`HwVideoDecoder::reset`].
        record: Vec<u8>,
        still: Box<dyn crate::HwStillDecoder>,
    },
    H264 {
        /// The parameter sets of the configuration record.
        configured: h264::ParameterSets,
        /// Those, and the ones that packets brought since.
        sets: h264::ParameterSets,
        decoder: Box<dyn H264PictureDecoder>,
    },
}

struct VaapiVideoDecoder {
    nal_length_size: usize,
    stream: Stream,
    /// Frames decoded and awaiting collection, in output order.
    ready: Vec<VideoFrame>,
    /// Picture order count assigned to the next frame.
    ///
    /// With random access points only there is no reordering, so output order
    /// is submission order and a monotonic counter is the correct picture
    /// order. Real picture order counts arrive with inter-frame support.
    next_poc: i32,
    /// Whether a random access point has arrived since the session was opened,
    /// flushed, or reset. Until then, other access units are dropped.
    started: bool,
}

impl VaapiVideoDecoder {
    fn new(nal_length_size: usize, stream: Stream) -> Self {
        Self {
            nal_length_size,
            stream,
            ready: Vec::new(),
            next_poc: 0,
            started: false,
        }
    }

    /// Whether `nals`, one access unit, are a random access point.
    fn is_random_access_point(&self, nals: &[&[u8]]) -> bool {
        match self.stream {
            // Types 16..=23 are the IRAP range (BLA, IDR, CRA).
            Stream::Hevc { .. } => nals
                .iter()
                .any(|nal| hevc::nal_type(nal).is_ok_and(hevc::is_irap)),
            Stream::H264 { .. } => h264::is_random_access_point(nals),
        }
    }
}

impl HwVideoDecoder for VaapiVideoDecoder {
    fn codec(&self) -> HwCodec {
        match self.stream {
            Stream::Hevc { .. } => HwCodec::Hevc,
            Stream::H264 { .. } => HwCodec::H264,
        }
    }

    fn send_packet(&mut self, packet: &VideoPacket<'_>) -> Result<(), HwDecodeError> {
        let codec = self.codec();
        let nals = hevc::split_length_prefixed(packet.data, self.nal_length_size)
            .map_err(|e| super::header_err(codec, e))?;
        if let Stream::H264 { sets, .. } = &mut self.stream {
            // Also from packets that are dropped below: later ones can use them.
            for nal in &nals {
                sets.store(nal).map_err(|e| super::header_err(codec, e))?;
            }
            if !h264::has_slice(&nals) {
                return Ok(());
            }
        }
        if !self.is_random_access_point(&nals) {
            if !self.started {
                return Ok(());
            }
            return Err(HwDecodeError::Unavailable {
                codec,
                reason: "VAAPI decodes random access points only, because the decoded picture \
                         buffer for the frames between them is not implemented yet; FFmpeg \
                         decodes every frame, where it is installed and rawshift is built \
                         with the `libav` feature"
                    .to_string(),
            });
        }
        self.started = true;

        let frame = self.decode_random_access_point(packet.data, &nals)?;
        let poc = self.next_poc;
        self.next_poc = self.next_poc.saturating_add(1);
        self.ready.push(VideoFrame::new(frame, packet.pts, poc));
        Ok(())
    }

    fn receive_frame(&mut self) -> Result<Option<VideoFrame>, HwDecodeError> {
        if self.ready.is_empty() {
            return Ok(None);
        }
        Ok(Some(self.ready.remove(0)))
    }

    fn flush(&mut self) -> Result<(), HwDecodeError> {
        // Nothing is held back: with no reordering every decoded picture is
        // already in `ready`. Inter-frame support drains the picture buffer
        // here instead.
        self.started = false;
        Ok(())
    }

    fn reset(&mut self) {
        self.ready.clear();
        self.next_poc = 0;
        self.started = false;
        if let Stream::H264 {
            configured, sets, ..
        } = &mut self.stream
        {
            sets.clone_from(configured);
        }
    }
}

impl VaapiVideoDecoder {
    fn decode_random_access_point(
        &mut self,
        data: &[u8],
        nals: &[&[u8]],
    ) -> Result<DecodedFrame, HwDecodeError> {
        // The default bounds: the sequence seam takes none from its caller.
        let limits = DecodeLimits::new();
        match &mut self.stream {
            Stream::Hevc { record, still } => still.decode_still(&StillDecodeRequest {
                config: CodecConfig::Hvcc(record),
                payload: data,
                // Advisory only; the still path takes the real geometry from the
                // stream's own parameter sets.
                width: 0,
                height: 0,
                bit_depth: 0,
                chroma: gamut_color::ChromaSubsampling::Cs420,
                limits,
            }),
            Stream::H264 { sets, decoder, .. } => {
                let picture = sets
                    .intra_picture(nals)
                    .map_err(|e| super::header_err(HwCodec::H264, e))?;
                decoder.decode_picture(&picture, &limits)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColorRange, HwStillDecoder, PixelFormat, Plane};

    /// Stands in for the still decoder: every request gives the same small frame,
    /// with what its parameter sets state.
    struct StubStill;

    impl HwStillDecoder for StubStill {
        fn decode_still(
            &mut self,
            request: &StillDecodeRequest<'_>,
        ) -> Result<DecodedFrame, HwDecodeError> {
            let plane = |rows: usize| Plane {
                data: vec![0; 2 * rows],
                stride: 2,
            };
            let frame = DecodedFrame::new(
                PixelFormat::Nv12,
                2,
                2,
                8,
                ColorRange::Limited,
                vec![plane(2), plane(1)],
            )?;
            let signal = crate::hevc_video_signal(request.config.bytes(), request.payload);
            Ok(frame.with_signal(signal))
        }
    }

    fn decoder() -> VaapiVideoDecoder {
        // An hvcC with 4-byte prefixes and no parameter sets.
        let mut record = vec![0u8; 23];
        record[0] = 1;
        record[21] = 3;
        VaapiVideoDecoder::new(
            4,
            Stream::Hevc {
                record,
                still: Box::new(StubStill),
            },
        )
    }

    fn send(decoder: &mut VaapiVideoDecoder, nals: &[&[u8]]) -> Result<(), HwDecodeError> {
        let mut data = Vec::new();
        for nal in nals {
            data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            data.extend_from_slice(nal);
        }
        decoder.send_packet(&VideoPacket {
            data: &data,
            pts: None,
            dts: None,
            is_sync: false,
        })
    }

    /// IDR_W_RADL and TRAIL_R slices.
    const KEY: &[u8] = &[19 << 1, 1, 0];
    const INTER: &[u8] = &[1 << 1, 1, 0];

    #[test]
    fn packets_before_a_random_access_point_are_dropped() {
        let mut decoder = decoder();
        let frames = |decoder: &mut VaapiVideoDecoder| {
            std::iter::from_fn(|| decoder.receive_frame().expect("receives")).count()
        };

        // Joining a stream in the middle of a group of pictures.
        send(&mut decoder, &[INTER]).expect("dropped");
        assert_eq!(frames(&mut decoder), 0);
        send(&mut decoder, &[KEY]).expect("decodes");
        assert_eq!(frames(&mut decoder), 1);

        // Now the picture it refers to exists, and dropping it would lose a
        // frame without a word. The file is fine, so it is not `Decode`.
        let error = send(&mut decoder, &[INTER]).expect_err("not implemented");
        assert!(
            matches!(error, HwDecodeError::Unavailable { .. }),
            "{error}"
        );
        send(&mut decoder, &[KEY]).expect("the session stays usable");

        decoder.reset();
        send(&mut decoder, &[INTER]).expect("dropped after a reset");
        assert_eq!(frames(&mut decoder), 0);
        send(&mut decoder, &[KEY]).expect("decodes");
        decoder.flush().expect("flushes");
        send(&mut decoder, &[INTER]).expect("dropped after a flush");
        assert_eq!(frames(&mut decoder), 1);
    }

    #[test]
    fn a_malformed_access_unit_is_a_decode_error() {
        let error = decoder()
            .send_packet(&VideoPacket {
                data: &[0, 0, 0, 9, 1],
                pts: None,
                dts: None,
                is_sync: true,
            })
            .expect_err("the NAL unit is cut short");
        assert!(matches!(error, HwDecodeError::Decode { .. }), "{error}");
    }

    #[test]
    fn a_frame_carries_what_its_parameter_sets_state() {
        let mut decoder = decoder();
        send(&mut decoder, &[KEY]).expect("decodes");
        send(&mut decoder, &[hevc::SPS_64X64_X265, KEY]).expect("decodes");
        let mut signal = || {
            let frame = decoder.receive_frame().expect("receives");
            frame.expect("a frame").signal()
        };
        assert_eq!(signal(), None, "nothing states it");
        assert_eq!(signal().map(|s| s.full_range), Some(true));
    }

    // ── H.264 ───────────────────────────────────────────────────────────────

    use h264::tests::{PPS_GOP, PPS_PLAIN, SLICE_CQM, SLICE_P, SPS_CQM, SPS_GOP, SPS_TEN, SPS_VUI};

    /// Stands in for the driver: a small frame with what the picture's SPS states.
    struct StubH264;

    impl H264PictureDecoder for StubH264 {
        fn decode_picture(
            &mut self,
            picture: &h264::Picture<'_>,
            _: &DecodeLimits,
        ) -> Result<DecodedFrame, HwDecodeError> {
            let frame = StubStill.decode_still(&StillDecodeRequest {
                config: CodecConfig::Hvcc(&[]),
                payload: &[],
                width: 0,
                height: 0,
                bit_depth: 0,
                chroma: gamut_color::ChromaSubsampling::Cs420,
                limits: DecodeLimits::new(),
            })?;
            Ok(frame.with_signal(picture.sps.video_signal))
        }
    }

    fn h264_decoder(sets: &[&[u8]]) -> VaapiVideoDecoder {
        let mut configured = h264::ParameterSets::default();
        for set in sets {
            configured.store(set).expect("a parameter set");
        }
        VaapiVideoDecoder::new(
            4,
            Stream::H264 {
                sets: configured.clone(),
                configured,
                decoder: Box::new(StubH264),
            },
        )
    }

    fn frames(decoder: &mut VaapiVideoDecoder) -> Vec<Option<crate::VideoSignal>> {
        std::iter::from_fn(|| decoder.receive_frame().expect("receives"))
            .map(|frame| frame.signal())
            .collect()
    }

    #[test]
    fn h264_starts_at_a_random_access_point_and_refuses_inter_frames() {
        let mut decoder = h264_decoder(&[SPS_CQM, PPS_PLAIN]);
        assert_eq!(decoder.codec(), HwCodec::H264);
        send(&mut decoder, &[SLICE_P]).expect("dropped");
        assert_eq!(frames(&mut decoder), []);
        send(&mut decoder, &[SLICE_CQM]).expect("decodes");
        let error = send(&mut decoder, &[SLICE_P]).expect_err("refers to another picture");
        assert!(
            matches!(&error, HwDecodeError::Unavailable { reason, .. } if reason.contains("FFmpeg")),
            "{error}"
        );
        send(&mut decoder, &[SLICE_CQM]).expect("the session stays usable");
        assert_eq!(frames(&mut decoder), [None, None]);

        // An IDR slice of a stream that is not decoded, and one that is cut short.
        let mut ten_bits = h264_decoder(&[SPS_TEN, PPS_PLAIN]);
        let error = send(&mut ten_bits, &[SLICE_CQM]).expect_err("10 bits");
        assert!(matches!(error, HwDecodeError::Unavailable { .. }));
        let error = send(&mut decoder, &[&SLICE_CQM[..2]]).expect_err("cut short");
        assert!(matches!(error, HwDecodeError::Decode { .. }), "{error}");
    }

    #[test]
    fn h264_parameter_sets_in_packets_last_until_a_reset() {
        let mut decoder = h264_decoder(&[SPS_CQM, PPS_PLAIN]);
        // In a packet of their own, and then in one that is dropped.
        send(&mut decoder, &[SPS_VUI]).expect("no picture");
        send(&mut decoder, &[SLICE_CQM]).expect("decodes");
        let stated = frames(&mut decoder);
        assert_eq!(stated.len(), 1);
        assert_eq!(stated[0].map(|signal| signal.full_range), Some(true));

        decoder.reset();
        send(&mut decoder, &[SLICE_CQM]).expect("decodes");
        assert_eq!(frames(&mut decoder), [None], "the record's own SPS again");
        decoder.reset();
        send(&mut decoder, &[SPS_VUI, SLICE_P]).expect("dropped");
        send(&mut decoder, &[SLICE_CQM]).expect("decodes");
        assert_eq!(frames(&mut decoder), stated);

        // A record without any, as `avc3` allows.
        let mut decoder = h264_decoder(&[]);
        let error = send(&mut decoder, &[SLICE_CQM]).expect_err("no parameter sets");
        assert!(matches!(error, HwDecodeError::Decode { .. }), "{error}");
        send(&mut decoder, &[SPS_GOP, PPS_GOP]).expect("no picture");
        send(&mut decoder, &[SPS_CQM, PPS_PLAIN, SLICE_CQM]).expect("decodes");
        assert_eq!(frames(&mut decoder), [None]);
    }

    #[test]
    fn opening_needs_one_sequence_that_can_be_decoded() {
        let of = |results: &[Result<(), u8>]| require_one(results.iter().copied());
        assert_eq!(of(&[]), Ok(()), "the parameter sets are in the packets");
        assert_eq!(of(&[Err(1), Ok(())]), Ok(()));
        assert_eq!(of(&[Err(1), Err(2)]), Err(1));
    }
}
