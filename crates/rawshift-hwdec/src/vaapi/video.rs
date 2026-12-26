//! VAAPI decoding of coded video sequences.
//!
//! Where [`super::still`]-shaped decoding handles one independent picture,
//! this owns a *session*: parameter sets that persist across access units, a
//! picture buffer, and the output-ordering that reordered streams require.
//!
//! # Current scope
//!
//! **HEVC random access points only.** Every IRAP access unit decodes; one that
//! references other pictures is reported as [`HwDecodeError::Unavailable`]
//! rather than decoded incorrectly. H.264 is refused at [`open`].
//!
//! That is a real capability, not a stub: it covers keyframe extraction,
//! poster frames, timeline thumbnails and scrubbing, and it decodes an
//! All-Intra HEVC recording completely, since every access unit in one is a
//! random access point.
//!
//! Inter-frame decoding is a purely internal change behind this unchanged
//! API: it adds a decoded picture buffer, picture order counts, reference
//! marking and reference lists, and removes the rejection below. No part of
//! the public seam moves, so it needs no second breaking release.

use crate::{
    CodecConfig, DecodeLimits, DecodedFrame, HwCodec, HwDecodeError, HwVideoDecoder,
    StillDecodeRequest, VideoConfig, VideoFrame, VideoPacket, VideoSignal,
};

use super::hevc;

/// Open a sequence decoder for `config`.
pub fn open(config: VideoConfig<'_>) -> Result<Box<dyn HwVideoDecoder>, HwDecodeError> {
    let codec = config.codec();
    let caps = super::probe();

    let supported = match codec {
        HwCodec::Hevc => caps.hevc_main || caps.hevc_main10,
        // The driver may well decode H.264, but this crate has no H.264
        // picture-parameter path yet. Refusing here keeps `open` consistent
        // with `available_video_codecs`, which does not advertise it.
        HwCodec::H264 | HwCodec::Av1 => false,
    };
    if !supported {
        let reason = match codec {
            HwCodec::H264 if caps.h264_any() => {
                "the driver decodes H.264, but this build has no H.264 sequence path yet"
            }
            HwCodec::Av1 => "AV1 video sequences are not implemented; AV1 stills use `decoder()`",
            _ => "the VAAPI driver exposes no decode entry point for this codec",
        };
        return Err(HwDecodeError::Unavailable {
            codec,
            reason: reason.to_string(),
        });
    }

    // Validate the configuration record now, so a stream that cannot work
    // fails at open rather than on the first packet.
    let record = config.bytes().to_vec();
    let nal_length_size = match config {
        VideoConfig::Hvcc(bytes) => {
            hevc::parse_hvcc(bytes)
                .map_err(|e| super::header_err(codec, e))?
                .nal_length_size
        }
        VideoConfig::Avcc(bytes) => {
            avcc_nal_length_size(bytes).ok_or_else(|| HwDecodeError::Decode {
                codec,
                message: "avcC: truncated or illegal length-prefix width".to_string(),
            })?
        }
    };

    let still =
        super::decoder(codec_for_still(codec)).ok_or_else(|| HwDecodeError::Unavailable {
            codec,
            reason: "the VAAPI driver exposes no decode session for this codec".to_string(),
        })?;

    Ok(Box::new(VaapiVideoDecoder {
        codec,
        record,
        nal_length_size,
        still,
        ready: Vec::new(),
        next_poc: 0,
        started: false,
    }))
}

/// The still-seam codec used to decode one random access point.
///
/// Only HEVC has a still path today; H.264 sessions are rejected at
/// [`open`] before reaching here.
fn codec_for_still(codec: HwCodec) -> HwCodec {
    codec
}

/// Read `lengthSizeMinusOne` from an `avcC` record (ISO/IEC 14496-15
/// §5.3.3.1, byte 4, low two bits).
///
/// `None` for a truncated record or the illegal 3-byte width.
fn avcc_nal_length_size(record: &[u8]) -> Option<usize> {
    let field = record.get(4)?;
    match (field & 0b11) + 1 {
        n @ (1 | 2 | 4) => Some(n as usize),
        _ => None,
    }
}

/// What the parameter sets of an HEVC access unit state about its samples.
///
/// In-band sets win over the configuration record, as they do for decoding.
fn video_signal(record: &[u8], access_unit: &[&[u8]]) -> Option<VideoSignal> {
    let record = hevc::parse_hvcc(record).ok()?;
    let sps = record
        .nal_units
        .iter()
        .map(Vec::as_slice)
        .chain(access_unit.iter().copied())
        .rfind(|nal| hevc::nal_type(nal) == Ok(hevc::NAL_SPS))?;
    hevc::parse_sps(sps).ok()?.video_signal
}

struct VaapiVideoDecoder {
    codec: HwCodec,
    /// The configuration record, kept because every decode submits it and it
    /// must survive [`HwVideoDecoder::reset`].
    record: Vec<u8>,
    nal_length_size: usize,
    still: Box<dyn crate::HwStillDecoder>,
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
    /// Whether `nals`, one access unit, are a random access point.
    fn is_random_access_point(&self, nals: &[&[u8]]) -> bool {
        nals.iter().any(|nal| match self.codec {
            // HEVC: types 16..=23 are the IRAP range (BLA, IDR, CRA).
            HwCodec::Hevc => hevc::nal_type(nal).is_ok_and(hevc::is_irap),
            // H.264: type 5 is an IDR slice.
            HwCodec::H264 => nal.first().is_some_and(|h| h & 0x1f == 5),
            HwCodec::Av1 => false,
        })
    }
}

impl HwVideoDecoder for VaapiVideoDecoder {
    fn codec(&self) -> HwCodec {
        self.codec
    }

    fn send_packet(&mut self, packet: &VideoPacket<'_>) -> Result<(), HwDecodeError> {
        let nals = hevc::split_length_prefixed(packet.data, self.nal_length_size)
            .map_err(|e| super::header_err(self.codec, e))?;
        if !self.is_random_access_point(&nals) {
            if !self.started {
                return Ok(());
            }
            return Err(HwDecodeError::Unavailable {
                codec: self.codec,
                reason: "this build decodes random access points only; inter-frame decoding \
                         needs the decoded picture buffer that is not implemented yet"
                    .to_string(),
            });
        }
        self.started = true;

        let signal = video_signal(&self.record, &nals);
        let frame = self.decode_random_access_point(packet.data)?;
        let poc = self.next_poc;
        self.next_poc = self.next_poc.saturating_add(1);
        self.ready
            .push(VideoFrame::new(frame, packet.pts, poc).with_signal(signal));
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
    }
}

impl VaapiVideoDecoder {
    fn decode_random_access_point(&mut self, data: &[u8]) -> Result<DecodedFrame, HwDecodeError> {
        let config = match self.codec {
            HwCodec::Hevc => CodecConfig::Hvcc(&self.record),
            codec => {
                return Err(HwDecodeError::Decode {
                    codec,
                    message: "no still-decode path exists for this codec".to_string(),
                });
            }
        };

        let request = StillDecodeRequest {
            config,
            payload: data,
            // Advisory only; the still path takes the real geometry from the
            // stream's own parameter sets.
            width: 0,
            height: 0,
            bit_depth: 0,
            chroma: gamut_color::ChromaSubsampling::Cs420,
            // The default bounds: the sequence seam takes none from its caller.
            limits: DecodeLimits::new(),
        };
        self.still.decode_still(&request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ColorRange, HwStillDecoder, PixelFormat, Plane};

    /// Stands in for the driver: every request gives the same small frame.
    struct StubStill;

    impl HwStillDecoder for StubStill {
        fn decode_still(
            &mut self,
            _request: &StillDecodeRequest<'_>,
        ) -> Result<DecodedFrame, HwDecodeError> {
            let plane = |rows: usize| Plane {
                data: vec![0; 2 * rows],
                stride: 2,
            };
            DecodedFrame::new(
                PixelFormat::Nv12,
                2,
                2,
                8,
                ColorRange::Limited,
                vec![plane(2), plane(1)],
            )
        }
    }

    fn decoder() -> VaapiVideoDecoder {
        // An hvcC with 4-byte prefixes and no parameter sets.
        let mut record = vec![0u8; 23];
        record[0] = 1;
        record[21] = 3;
        VaapiVideoDecoder {
            codec: HwCodec::Hevc,
            record,
            nal_length_size: 4,
            still: Box::new(StubStill),
            ready: Vec::new(),
            next_poc: 0,
            started: false,
        }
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
}
