//! VAAPI decoding of coded video sequences.
//!
//! Where still decoding handles one independent picture, this owns a *session*: parameter sets
//! that persist across access units, and a picture buffer with the references and the output
//! order. The buffer itself is [`dpb`](crate::bitstream::dpb), which is safe Rust without
//! platform types. This module connects it to the packets and to the driver.
//!
//! # Scope
//!
//! HEVC and H.264 frames of every type, in the profiles that the [parent module](super) lists.
//! H.264 field pictures, and slices in arbitrary order, are [`HwDecodeError::Unavailable`].
//!
//! No part of this has been run on a device, apart from HEVC random access points.
//!
//! # Lost pictures
//!
//! A picture that refers to one that is known to be missing is an error. H.264 and HEVC do not
//! always show that one is, and frames can then be wrong, or come out in the wrong order,
//! without an error: [`dpb`](crate::bitstream::dpb) says when. After an error in a picture that
//! others can refer to, packets are dropped up to the next random access point. The error is
//! what tells the caller about them.

use std::collections::VecDeque;

use crate::bitstream::bits::PResult;
use crate::bitstream::dpb::{H264Buffer, H264Plan, HevcBuffer, HevcPlan};
use crate::{
    DecodeLimits, DecodedFrame, HwCodec, HwDecodeError, HwVideoDecoder, VideoConfig, VideoFrame,
    VideoPacket,
};

use super::{h264, header_err, hevc};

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
    let err = |e| header_err(codec, e);
    let (nal_length_size, stream) = match config {
        VideoConfig::Hvcc(record) => {
            let parsed = hevc::parse_hvcc(record).map_err(err)?;
            let mut sets = hevc::ParameterSets::default();
            for nal in &parsed.nal_units {
                sets.store(nal).map_err(err)?;
            }
            require_one(sets.sequences().map(|sps| {
                // The range extensions of a picture parameter set are checked with a picture.
                let (profile, ..) =
                    super::hevc_surface(&sps.map_err(err)?, &hevc::Pps::default()).map_err(err)?;
                caps.require_hevc(profile)
            }))?;
            (parsed.nal_length_size, Stream::hevc(sets))
        }
        VideoConfig::Avcc(record) => {
            let parsed = h264::parse_avcc(record).map_err(err)?;
            require_one(
                parsed
                    .sets
                    .sequences()
                    .map(|sps| caps.h264_profile(&sps.map_err(err)?)),
            )?;
            (parsed.nal_length_size, Stream::h264(parsed.sets))
        }
    };
    let decoder = super::VaapiStillDecoder::open(codec)
        .map_err(|reason| super::unavailable(codec, reason))?;
    let decoder = VaapiVideoDecoder::new(nal_length_size, stream, Box::new(decoder));
    Ok(Box::new(decoder))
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

/// Decodes one picture, whose references it decoded into the surfaces that the plan names.
pub(super) trait PictureDecoder: Send {
    fn decode_hevc(
        &mut self,
        picture: &hevc::Picture<'_>,
        plan: &HevcPlan,
        limits: &DecodeLimits,
    ) -> Result<DecodedFrame, HwDecodeError>;

    fn decode_h264(
        &mut self,
        picture: &h264::Picture<'_>,
        plan: &H264Plan,
        limits: &DecodeLimits,
    ) -> Result<DecodedFrame, HwDecodeError>;
}

/// A decoded frame, with the timestamp of its packet.
type Timed = (DecodedFrame, Option<i64>);

/// What a session keeps between packets, for each codec. `configured` are the parameter sets
/// of the configuration record, and `sets` those and the ones that packets brought since.
enum Stream {
    Hevc {
        configured: hevc::ParameterSets,
        sets: hevc::ParameterSets,
        buffer: Box<HevcBuffer<Timed>>,
    },
    H264 {
        configured: h264::ParameterSets,
        sets: h264::ParameterSets,
        buffer: Box<H264Buffer<Timed>>,
    },
}

impl Stream {
    fn hevc(configured: hevc::ParameterSets) -> Self {
        Self::Hevc {
            sets: configured.clone(),
            configured,
            buffer: Box::new(HevcBuffer::new()),
        }
    }

    fn h264(configured: h264::ParameterSets) -> Self {
        Self::H264 {
            sets: configured.clone(),
            configured,
            buffer: Box::new(H264Buffer::new()),
        }
    }

    fn codec(&self) -> HwCodec {
        match self {
            Self::Hevc { .. } => HwCodec::Hevc,
            Self::H264 { .. } => HwCodec::H264,
        }
    }

    /// Reports a packet without a picture that can be decoded.
    fn lose(&mut self, is_reference: bool) {
        match self {
            Self::Hevc { buffer, .. } => buffer.lose(is_reference),
            Self::H264 { buffer, .. } => buffer.lose(is_reference),
        }
    }

    fn store(&mut self, nals: &[&[u8]]) -> PResult<()> {
        nals.iter().try_for_each(|nal| match self {
            Self::Hevc { sets, .. } => sets.store(nal),
            Self::H264 { sets, .. } => sets.store(nal),
        })
    }

    /// Decodes the picture in `nals`, one access unit, if there is one.
    fn decode(
        &mut self,
        nals: &[&[u8]],
        pts: Option<i64>,
        decoder: &mut dyn PictureDecoder,
    ) -> Result<(), HwDecodeError> {
        let codec = self.codec();
        let err = |e| header_err(codec, e);
        // The default bounds: the sequence seam takes none from its caller.
        let limits = DecodeLimits::new();
        match self {
            Self::Hevc { sets, buffer, .. } => {
                let (ends_before, ends_after) = hevc::sequence_ends(nals);
                if ends_before {
                    buffer.end_sequence();
                }
                let mut decode = || {
                    // A packet that is dropped is not read, as what it needs can be missing.
                    let is_dropped = buffer.is_waiting() && !hevc::is_random_access_point(nals);
                    if is_dropped || !hevc::has_slice(nals) {
                        return Ok(());
                    }
                    let picture = sets.picture(nals).map_err(|e| {
                        buffer.lose(hevc::can_be_needed(nals));
                        err(e)
                    })?;
                    let Some(plan) = buffer.begin(&picture).map_err(err)? else {
                        return Ok(());
                    };
                    let frame = decoder.decode_hevc(&picture, &plan, &limits);
                    let frame = frame.inspect_err(|_| buffer.lose(picture.is_needed()))?;
                    buffer.finish((frame, pts));
                    Ok(())
                };
                let result = decode();
                if ends_after {
                    buffer.end_sequence();
                }
                result
            }
            Self::H264 { sets, buffer, .. } => {
                let is_dropped = buffer.is_waiting() && !h264::is_random_access_point(nals);
                if is_dropped || !h264::has_slice(nals) {
                    return Ok(());
                }
                let picture = sets.picture(nals).map_err(|e| {
                    buffer.lose(h264::can_be_reference(nals));
                    err(e)
                })?;
                let Some(plan) = buffer.begin(&picture).map_err(err)? else {
                    return Ok(());
                };
                let frame = decoder.decode_h264(&picture, &plan, &limits);
                let frame = frame.inspect_err(|_| buffer.lose(picture.is_reference))?;
                buffer.finish((frame, pts)).map_err(err)
            }
        }
    }
}

struct VaapiVideoDecoder {
    nal_length_size: usize,
    stream: Stream,
    decoder: Box<dyn PictureDecoder>,
    /// Frames awaiting collection, in output order.
    ready: VecDeque<VideoFrame>,
}

impl VaapiVideoDecoder {
    fn new(nal_length_size: usize, stream: Stream, decoder: Box<dyn PictureDecoder>) -> Self {
        Self {
            nal_length_size,
            stream,
            decoder,
            ready: VecDeque::new(),
        }
    }

    fn try_send(&mut self, packet: &VideoPacket<'_>) -> Result<(), HwDecodeError> {
        let codec = self.codec();
        let nals = hevc::split_length_prefixed(packet.data, self.nal_length_size);
        // Also from packets that are dropped later: others can use the parameter sets.
        let nals = nals.and_then(|nals| self.stream.store(&nals).map(|()| nals));
        let nals = nals.map_err(|e| {
            // What the packet held is not known, or the next pictures would decode with
            // parameters that no longer hold.
            self.stream.lose(true);
            header_err(codec, e)
        })?;
        self.stream.decode(&nals, packet.pts, &mut *self.decoder)
    }

    /// Takes what the picture buffer has for output.
    fn collect(&mut self) {
        let outputs = std::iter::from_fn(|| match &mut self.stream {
            Stream::Hevc { buffer, .. } => buffer.next_output(),
            Stream::H264 { buffer, .. } => buffer.next_output(),
        });
        self.ready.extend(outputs.map(|output| {
            let (frame, pts) = output.frame;
            VideoFrame::new(frame, pts, output.order_count)
        }));
    }
}

impl HwVideoDecoder for VaapiVideoDecoder {
    fn codec(&self) -> HwCodec {
        self.stream.codec()
    }

    fn send_packet(&mut self, packet: &VideoPacket<'_>) -> Result<(), HwDecodeError> {
        let result = self.try_send(packet);
        // After an error too: what waited before it is due then.
        self.collect();
        result
    }

    fn receive_frame(&mut self) -> Result<Option<VideoFrame>, HwDecodeError> {
        Ok(self.ready.pop_front())
    }

    fn flush(&mut self) -> Result<(), HwDecodeError> {
        match &mut self.stream {
            Stream::Hevc { buffer, .. } => buffer.flush(),
            Stream::H264 { buffer, .. } => buffer.flush(),
        }
        self.collect();
        Ok(())
    }

    fn reset(&mut self) {
        self.ready.clear();
        match &mut self.stream {
            Stream::Hevc {
                configured,
                sets,
                buffer,
            } => {
                sets.clone_from(configured);
                **buffer = HevcBuffer::new();
            }
            Stream::H264 {
                configured,
                sets,
                buffer,
            } => {
                sets.clone_from(configured);
                **buffer = H264Buffer::new();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{ColorRange, PixelFormat, Plane, VideoSignal};

    // Two groups of pictures of 64x64 by x264 and x265, with the B pictures of the second one
    // before its first picture in output order. These are the parameter sets and the start of
    // each slice, in decoding order. The order counts are 0, 4, 2, 1, 3, then 6, 5, 10, 8, 7,
    // 9 in HEVC, and twice that in H.264. 2, 3, 5, and 8 are reference pictures too.

    const AVC_SPS: &[u8] = &[
        0x67, 0x64, 0x00, 0x0a, 0xac, 0xd9, 0x44, 0x26, 0xc0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04,
        0x00, 0x00, 0x03, 0x00, 0xf0, 0x3c, 0x48, 0x96, 0x58,
    ];
    const AVC_PPS: &[u8] = &[0x68, 0xeb, 0xe3, 0xcb, 0x22, 0xc0];
    const AVC_RECOVERY: &[u8] = &[0x06, 0x06, 0x01, 0xc4, 0x80];
    const AVC: [&[u8]; 11] = [
        &[
            0x65, 0x88, 0x84, 0x00, 0x67, 0xcc, 0xff, 0x9e, 0x95, 0xb1, 0xa4, 0xf8, 0x66, 0x22,
        ],
        &[
            0x41, 0x9a, 0x24, 0x6c, 0x42, 0xdf, 0xd2, 0x07, 0xe1, 0xdb, 0xca, 0xb2, 0xc6, 0x42,
        ],
        &[
            0x41, 0x9e, 0x42, 0x78, 0x84, 0xbf, 0xf8, 0x6d, 0xe0, 0xe6, 0x65, 0x1b, 0xfa, 0x97,
        ],
        &[
            0x01, 0x9e, 0x61, 0x74, 0x42, 0xdf, 0x90, 0x83, 0xa5, 0x5c, 0x2c, 0x57, 0xda, 0xa1,
        ],
        &[
            0x01, 0x9e, 0x63, 0x6a, 0x42, 0xdf, 0xfe, 0xed, 0x82, 0xdf, 0x17, 0x69, 0x6d, 0xff,
        ],
        &[
            0x41, 0x88, 0x99, 0x81, 0x5f, 0xe9, 0xd7, 0xad, 0x09, 0x0c, 0xca, 0x57, 0xed, 0xce,
        ],
        &[
            0x01, 0x9e, 0x85, 0x44, 0x2d, 0xff, 0xf1, 0x03, 0xbc, 0x66, 0x55, 0xf4, 0x00, 0xe0,
        ],
        &[
            0x41, 0x9a, 0x8a, 0x7c, 0x99, 0x44, 0x4d, 0x2c, 0x2d, 0xff, 0xd5, 0xe0, 0x72, 0x4c,
        ],
        &[
            0x41, 0x9e, 0xa8, 0x78, 0x85, 0xbf, 0x94, 0x4d, 0x42, 0x4f, 0x56, 0x5d, 0xd0, 0xc4,
        ],
        &[
            0x01, 0x9e, 0xc7, 0x74, 0x42, 0xdf, 0xac, 0x6c, 0xe0, 0x6b, 0x26, 0x53, 0xfe, 0xc2,
        ],
        &[
            0x01, 0x9e, 0xc9, 0x6a, 0x42, 0xdf, 0x90, 0xc9, 0x68, 0x66, 0xa8, 0xfd, 0x4a, 0xc4,
        ],
    ];

    const HEVC_SPS: &[u8] = &[
        0x42, 0x01, 0x01, 0x01, 0x60, 0x00, 0x00, 0x03, 0x00, 0x90, 0x00, 0x00, 0x03, 0x00, 0x00,
        0x03, 0x00, 0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0x56, 0x59, 0x24, 0xca, 0xf0, 0x16, 0x80,
        0x80, 0x00, 0x00, 0x03, 0x00, 0x80, 0x00, 0x00, 0x0f, 0x04,
    ];
    const HEVC_PPS: &[u8] = &[0x44, 0x01, 0xc1, 0x72, 0xb4, 0x22, 0x40];
    const HEVC: [&[u8]; 11] = [
        &[
            0x28, 0x01, 0xaf, 0x08, 0x60, 0xc2, 0xd8, 0x20, 0x84, 0x17, 0x9e, 0x43, 0x35, 0xc7,
            0x5d, 0x01,
        ],
        &[
            0x02, 0x01, 0xd0, 0x21, 0x49, 0xe1, 0x11, 0x84, 0x30, 0xb1, 0x27, 0x9a, 0xff, 0x8f,
            0x20, 0xce,
        ],
        &[
            0x02, 0x01, 0xe0, 0x44, 0x95, 0x78, 0x61, 0x24, 0xfe, 0xc5, 0x00, 0xa9, 0x32, 0xb1,
            0x28, 0xab,
        ],
        &[
            0x00, 0x01, 0xe0, 0x24, 0xfd, 0x7e, 0x8b, 0x0a, 0x60, 0xfb, 0x9e, 0xdd, 0xf5, 0xe3,
            0x65, 0xcd,
        ],
        &[
            0x00, 0x01, 0xe0, 0x66, 0xb5, 0xfd, 0x46, 0x14, 0x40, 0xfc, 0x53, 0xff, 0xc2, 0xa6,
            0x9f, 0x7e,
        ],
        &[
            0x2a, 0x01, 0xac, 0x18, 0x4a, 0x22, 0x71, 0xd8, 0xb0, 0xad, 0x4b, 0x1f, 0x5f, 0x3b,
            0x8c, 0x8b,
        ],
        &[
            0x10, 0x01, 0xe0, 0xa2, 0x2d, 0x57, 0xf7, 0x18, 0x51, 0xfb, 0xe7, 0xf9, 0x95, 0x34,
            0xfb, 0xf4,
        ],
        &[
            0x02, 0x01, 0xd0, 0x51, 0x49, 0xe1, 0x11, 0x84, 0x10, 0xb7, 0x4d, 0x14, 0x3f, 0xab,
            0xcd, 0xec,
        ],
        &[
            0x02, 0x01, 0xe1, 0x04, 0x95, 0x78, 0x61, 0x24, 0xfa, 0xc0, 0x0b, 0xc0, 0x25, 0xe9,
            0x16, 0xd8,
        ],
        &[
            0x00, 0x01, 0xe0, 0xe4, 0xfd, 0x7e, 0x8b, 0x0a, 0x20, 0xfe, 0xce, 0x01, 0xc8, 0x6b,
            0x35, 0x5e,
        ],
        &[
            0x00, 0x01, 0xe1, 0x26, 0xb5, 0xfd, 0x46, 0x14, 0xc0, 0xfb, 0x0f, 0xff, 0xc5, 0x42,
            0x1f, 0x6f,
        ],
    ];

    /// The packets in output order.
    const IN_ORDER: [i64; 11] = [0, 3, 2, 4, 1, 6, 5, 9, 8, 10, 7];
    /// Those from the second group on, without the picture that needs the first one.
    const FROM_SECOND: [i64; 5] = [5, 9, 8, 10, 7];

    /// What the decoder was asked for.
    #[derive(Debug, Default)]
    struct Requests {
        /// How many surfaces, and how many references.
        plans: Vec<(usize, usize)>,
        fails_next: bool,
    }

    /// Stands in for the driver: a small frame with what the picture's SPS states.
    struct Stub(Arc<Mutex<Requests>>);

    impl Stub {
        fn frame(
            &self,
            codec: HwCodec,
            plan: (usize, usize),
            signal: Option<VideoSignal>,
        ) -> Result<DecodedFrame, HwDecodeError> {
            let mut requests = self.0.lock().expect("not poisoned");
            requests.plans.push(plan);
            if std::mem::take(&mut requests.fails_next) {
                return Err(crate::bitstream::decode_err(codec, "the driver failed"));
            }
            let plane = |rows: usize| Plane {
                data: vec![0; 2 * rows],
                stride: 2,
            };
            let planes = vec![plane(2), plane(1)];
            let range = ColorRange::Limited;
            let frame = DecodedFrame::new(PixelFormat::Nv12, 2, 2, 8, range, planes)?;
            Ok(frame.with_signal(signal))
        }
    }

    impl PictureDecoder for Stub {
        fn decode_hevc(
            &mut self,
            picture: &hevc::Picture<'_>,
            plan: &HevcPlan,
            _: &DecodeLimits,
        ) -> Result<DecodedFrame, HwDecodeError> {
            let plan = (plan.surfaces, plan.references.len());
            self.frame(HwCodec::Hevc, plan, picture.sps.video_signal)
        }

        fn decode_h264(
            &mut self,
            picture: &h264::Picture<'_>,
            plan: &H264Plan,
            _: &DecodeLimits,
        ) -> Result<DecodedFrame, HwDecodeError> {
            let plan = (plan.surfaces, plan.references.len());
            self.frame(HwCodec::H264, plan, picture.sps.video_signal)
        }
    }

    struct Session {
        decoder: VaapiVideoDecoder,
        requests: Arc<Mutex<Requests>>,
    }

    impl Session {
        fn new(codec: HwCodec, record: &[&[u8]]) -> Self {
            let mut avc = h264::ParameterSets::default();
            let mut hevc = hevc::ParameterSets::default();
            for set in record {
                match codec {
                    HwCodec::H264 => avc.store(set).expect("a parameter set"),
                    _ => hevc.store(set).expect("a parameter set"),
                }
            }
            let stream = match codec {
                HwCodec::H264 => Stream::h264(avc),
                _ => Stream::hevc(hevc),
            };
            let requests = Arc::<Mutex<Requests>>::default();
            let stub = Stub(Arc::clone(&requests));
            Self {
                decoder: VaapiVideoDecoder::new(4, stream, Box::new(stub)),
                requests,
            }
        }

        /// For the streams above.
        fn of(codec: HwCodec) -> Self {
            match codec {
                HwCodec::H264 => Self::new(codec, &[AVC_SPS, AVC_PPS]),
                _ => Self::new(codec, &[HEVC_SPS, HEVC_PPS]),
            }
        }

        fn send(&mut self, nals: &[&[u8]], pts: i64) -> Result<(), HwDecodeError> {
            let mut data = Vec::new();
            for nal in nals {
                data.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                data.extend_from_slice(nal);
            }
            self.decoder.send_packet(&VideoPacket {
                data: &data,
                pts: Some(pts),
                dts: None,
                is_sync: false,
            })
        }

        /// Sends some of the packets above, and returns those that failed.
        fn send_all(&mut self, packets: impl IntoIterator<Item = usize>) -> Vec<usize> {
            let mut failed = Vec::new();
            for i in packets {
                let nals: &[&[u8]] = match (self.decoder.codec(), i) {
                    (HwCodec::H264, 5) => &[AVC_RECOVERY, AVC[5]],
                    (HwCodec::H264, _) => &[AVC[i]],
                    _ => &[HEVC[i]],
                };
                if self.send(nals, i as i64).is_err() {
                    failed.push(i);
                }
            }
            failed
        }

        fn frames(&mut self) -> Vec<VideoFrame> {
            std::iter::from_fn(|| self.decoder.receive_frame().expect("receives")).collect()
        }

        /// The timestamps of the frames that are ready.
        fn ready(&mut self) -> Vec<i64> {
            let frames = self.frames();
            assert!(frames.is_sorted_by(|a, b| a.poc() < b.poc()));
            frames.iter().filter_map(VideoFrame::pts).collect()
        }

        /// Those of all that are left.
        fn rest(&mut self) -> Vec<i64> {
            self.decoder.flush().expect("flushes");
            self.ready()
        }

        fn signals(&mut self) -> Vec<Option<bool>> {
            self.decoder.flush().expect("flushes");
            let frames = self.frames();
            let signals = frames.iter().map(VideoFrame::signal);
            signals.map(|s| s.map(|s| s.full_range)).collect()
        }
    }

    const CODECS: [HwCodec; 2] = [HwCodec::H264, HwCodec::Hevc];

    #[test]
    fn every_frame_comes_out_in_output_order_with_its_timestamp() {
        for codec in CODECS {
            let mut session = Session::of(codec);
            assert_eq!(session.decoder.codec(), codec);
            assert_eq!(session.send_all(0..3), []);
            let early = session.ready();
            assert_eq!(early, [0], "two frames can wait");
            assert_eq!(session.send_all(3..11), []);
            let frames = [early, session.ready(), session.rest()].concat();
            assert_eq!(frames, IN_ORDER, "{codec}");

            let requests = session.requests.lock().expect("not poisoned");
            let counts: Vec<_> = requests.plans.iter().map(|plan| plan.1).collect();
            let (surfaces, expected) = match codec {
                // The P picture after the recovery point forgets those of the first group.
                HwCodec::H264 => (5, [0, 1, 2, 3, 3, 3, 4, 4, 2, 3, 3]),
                _ => (5, [0, 1, 2, 3, 3, 3, 4, 1, 2, 3, 3]),
            };
            assert_eq!(counts, expected, "{codec}");
            assert!(requests.plans.iter().all(|plan| plan.0 == surfaces));
        }
    }

    #[test]
    fn a_session_starts_at_any_random_access_point() {
        for codec in CODECS {
            for start in 1..=5 {
                let mut session = Session::of(codec);
                assert_eq!(session.send_all(start..11), [], "{codec} from {start}");
                assert_eq!(session.rest(), FROM_SECOND, "{codec} from {start}");
            }
            // A seek there drops what waits. The end of a stream does not.
            let mut session = Session::of(codec);
            session.send_all(0..5);
            session.decoder.reset();
            assert_eq!(session.send_all(3..11), []);
            assert_eq!(session.rest(), FROM_SECOND, "{codec} after a reset");
            assert_eq!(session.send_all(0..5), []);
            assert_eq!(session.rest(), IN_ORDER[..5]);
            assert_eq!(session.send_all(2..11), []);
            assert_eq!(session.rest(), FROM_SECOND, "{codec} after a flush");
        }
    }

    /// The first packets that fail for each one that is missing. Then come the frames.
    #[test]
    fn a_lost_packet_is_an_error_and_never_a_wrong_frame() {
        use HwCodec::{H264, Hevc};
        let after_loss = |before: &[i64]| [before, &FROM_SECOND].concat();
        for (codec, lost, failed, frames) in [
            (H264, 1, vec![2], after_loss(&[0])),
            (Hevc, 1, vec![2], after_loss(&[0])),
            // Every picture after it lists it in HEVC, up to the one that needs both groups.
            (H264, 2, vec![3], after_loss(&[0, 1])),
            (Hevc, 2, vec![3, 4, 6], after_loss(&[0, 1])),
            // Nothing refers to it, and nothing says that it was there.
            (H264, 3, vec![], [&[0], &IN_ORDER[2..]].concat()),
            (Hevc, 3, vec![], [&[0], &IN_ORDER[2..]].concat()),
            // The random access point.
            (Hevc, 5, vec![6, 7], IN_ORDER[..5].to_vec()),
        ] {
            let mut session = Session::of(codec);
            let sent = (0..11).filter(|&i| i != lost);
            assert_eq!(session.send_all(sent), failed, "{codec} without {lost}");
            assert_eq!(session.rest(), frames, "{codec} without {lost}");
        }
    }

    #[test]
    fn a_picture_that_the_driver_fails_on_is_not_a_reference() {
        for codec in CODECS {
            // One that others refer to.
            let mut session = Session::of(codec);
            session.send_all(0..2);
            session.requests.lock().expect("not poisoned").fails_next = true;
            assert_eq!(session.send_all(2..11), [2], "{codec}");
            assert_eq!(session.rest(), [&[0, 1], &FROM_SECOND[..]].concat());
            // One that nothing refers to.
            let mut session = Session::of(codec);
            session.send_all(0..3);
            session.requests.lock().expect("not poisoned").fails_next = true;
            assert_eq!(session.send_all(3..11), [3], "{codec}");
            assert_eq!(session.rest(), [&[0], &IN_ORDER[2..]].concat());
        }
    }

    #[test]
    fn a_malformed_access_unit_is_a_decode_error() {
        for codec in CODECS {
            let mut session = Session::of(codec);
            session.send_all(0..2);
            let error = session.decoder.send_packet(&VideoPacket {
                data: &[0, 0, 0, 9, 1],
                pts: None,
                dts: None,
                is_sync: true,
            });
            let error = error.expect_err("the NAL unit is cut short");
            assert!(matches!(error, HwDecodeError::Decode { .. }), "{error}");
            // It could have been any picture, so the ones after it are dropped. Those before
            // it do not wait for the end.
            assert_eq!(session.ready(), [0, 1]);
            assert_eq!(session.send_all(2..11), []);
            assert_eq!(session.rest(), FROM_SECOND);

            // A slice header that is cut short.
            let slice = match codec {
                HwCodec::H264 => &AVC[2][..2],
                _ => &HEVC[2][..3],
            };
            let mut session = Session::of(codec);
            session.send_all(0..2);
            let error = session.send(&[slice], 2).expect_err("cut short");
            assert!(matches!(error, HwDecodeError::Decode { .. }), "{error}");
            assert_eq!(session.send_all(3..5), [], "dropped");
            // A new parameter set that is.
            let set = match codec {
                HwCodec::H264 => &AVC_SPS[..3],
                _ => &HEVC_SPS[..5],
            };
            let mut session = Session::of(codec);
            session.send_all(0..1);
            assert!(session.send(&[set], 1).is_err());
            assert_eq!(session.send_all(1..5), [], "dropped");
        }
    }

    #[test]
    fn parameter_sets_in_packets_last_until_a_reset() {
        use h264::tests::{PPS_PLAIN, SLICE_CQM, SLICE_P, SPS_CQM, SPS_VUI};
        let mut session = Session::new(HwCodec::H264, &[SPS_CQM, PPS_PLAIN]);
        // In a packet of their own, and then in one that is dropped.
        session.send(&[SPS_VUI], 0).expect("no picture");
        session.send(&[SLICE_CQM], 1).expect("decodes");
        assert_eq!(session.signals(), [Some(true)]);
        session.decoder.reset();
        session.send(&[SLICE_CQM], 2).expect("decodes");
        assert_eq!(session.signals(), [None], "the record's own SPS again");
        session.decoder.reset();
        session.send(&[SPS_VUI, SLICE_P], 3).expect("dropped");
        session.send(&[SLICE_CQM], 4).expect("decodes");
        assert_eq!(session.signals(), [Some(true)]);

        // The same in HEVC, with an SPS that states full range.
        let mut session = Session::of(HwCodec::Hevc);
        for (nals, is_full) in [
            (&[HEVC[0]][..], false),
            (&[hevc::SPS_64X64_X265, HEVC[0]], true),
            (&[HEVC[0]], true),
        ] {
            session.send(nals, 0).expect("decodes");
            assert_eq!(session.signals() == [Some(true)], is_full);
        }
        session.decoder.reset();
        session.send(&[HEVC[0]], 0).expect("decodes");
        assert_ne!(
            session.signals(),
            [Some(true)],
            "the record's own SPS again"
        );

        // A record without any, as `avc3` and `hev1` allow. Packets that are dropped do not
        // need them.
        for codec in CODECS {
            let mut session = Session::new(codec, &[]);
            assert_eq!(session.send_all(1..3), []);
            assert_eq!(session.send_all([0]), [0], "no parameter sets");
            let (sps, pps, slice) = match codec {
                HwCodec::H264 => (AVC_SPS, AVC_PPS, AVC[0]),
                _ => (HEVC_SPS, HEVC_PPS, HEVC[0]),
            };
            session.send(&[sps, pps], 0).expect("no picture");
            session.send(&[slice], 0).expect("decodes");
            assert_eq!(session.rest(), [0]);
        }
    }

    #[test]
    fn streams_out_of_scope_are_unavailable_and_reported_once() {
        use h264::tests::{PPS_PLAIN, SLICE_CQM, SLICE_P, SPS_CQM, SPS_TEN};
        let mut session = Session::new(HwCodec::H264, &[SPS_TEN, PPS_PLAIN]);
        let error = session.send(&[SLICE_CQM], 0).expect_err("10 bits");
        assert!(
            matches!(error, HwDecodeError::Unavailable { .. }),
            "{error}"
        );
        session.send(&[SLICE_P], 1).expect("dropped");
        // The session stays usable.
        session.send(&[SPS_CQM, SLICE_CQM], 2).expect("decodes");
        assert_eq!(session.rest(), [2]);
    }

    /// An end of sequence NAL unit, after the last picture of it or before the next one.
    #[test]
    fn a_cra_picture_after_the_end_of_a_sequence_starts_anew() {
        const END: &[u8] = &[36 << 1, 1];
        for is_before in [false, true] {
            let mut session = Session::of(HwCodec::Hevc);
            session.send_all(0..4);
            assert_eq!(session.ready(), [0, 3]);
            let (last, next) = match is_before {
                false => (&[HEVC[4], END][..], &[HEVC[5]][..]),
                true => (&[HEVC[4]][..], &[END, HEVC[5]][..]),
            };
            session.send(last, 4).expect("decodes");
            assert_eq!(session.ready(), [2]);
            session.send(next, 5).expect("decodes");
            assert_eq!(session.send_all(6..11), []);
            // 4 and 1 were still waiting, and such a picture throws them away (C.5.2.2).
            assert_eq!(session.rest(), FROM_SECOND);
        }
    }

    #[test]
    fn opening_needs_one_sequence_that_can_be_decoded() {
        let of = |results: &[Result<(), u8>]| require_one(results.iter().copied());
        assert_eq!(of(&[]), Ok(()), "the parameter sets are in the packets");
        assert_eq!(of(&[Err(1), Ok(())]), Ok(()));
        assert_eq!(of(&[Err(1), Err(2)]), Err(1));
    }
}
