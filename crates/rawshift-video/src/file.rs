//! [`VideoFile`]: opening a file and working with what is in it.

use std::io::{Read, Seek, SeekFrom};

use rawshift_video_core::{
    ContainerId, DecodeLimits, Demuxer, Packet, SeekMode, SeekTo, Track, TrackId, VideoDecoder,
    VideoError, VideoFrame, VideoMetadata, VideoResult, VideoTrack, sniff,
};

/// A source [`VideoFile`] can read.
///
/// Blanket-implemented for every `Read + Seek + Send + Sync + 'static`, which
/// covers `File`, `&[u8]` and `Cursor<Vec<u8>>`.
///
/// It exists as a **sealed** trait rather than as a bare set of bounds because
/// the bounds are not rawshift's own: the Matroska backend needs `Sync` and
/// `'static`, while the ISOBMFF one does not. Naming the requirement once
/// keeps that backend detail out of rawshift's public contract, so relaxing it
/// later is not a breaking change.
pub trait VideoSource: sealed::Sealed + Read + Seek + Send + Sync + 'static {}

impl<T: Read + Seek + Send + Sync + 'static> VideoSource for T {}

mod sealed {
    /// Prevents outside implementations, so the supertrait bounds above stay
    /// an implementation detail rather than a promise.
    pub trait Sealed {}
    impl<T: std::io::Read + std::io::Seek + Send + Sync + 'static> Sealed for T {}
}

/// How many leading bytes container detection needs.
///
/// Enough for an ISOBMFF `ftyp` header and brand, and for the EBML header a
/// Matroska `DocType` sits in.
const SNIFF_BYTES: usize = 64;

/// Identify the container from a prefix of a file.
///
/// Returns `None` when nothing matches. The answer does not depend on the
/// features of this build: it names an MP4 with `mp4` off.
#[must_use]
pub fn detect_container(data: &[u8]) -> Option<ContainerId> {
    sniff::detect(data)
}

/// What [`VideoFile::probe`] reports without committing to a full open.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct VideoProbe {
    /// The container.
    pub container: ContainerId,
    /// Every track in the file.
    pub tracks: Vec<Track>,
    /// File-level metadata.
    pub metadata: VideoMetadata,
}

/// An open video file.
///
/// Not generic over the reader: the containers box their sources internally,
/// so carrying `R` in the type would constrain callers without buying
/// anything. Sources need `Read + Seek + Send`, which `File`, `&[u8]` and
/// `Cursor<Vec<u8>>` all satisfy.
pub struct VideoFile {
    demuxer: Box<dyn Demuxer>,
    /// The length of the file in bytes.
    len: u64,
    limits: DecodeLimits,
}

impl std::fmt::Debug for VideoFile {
    /// Summarises the file rather than dumping it: the demuxer is a trait
    /// object with nothing printable, and the track list can be long.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoFile")
            .field("container", &self.container())
            .field("tracks", &self.tracks().len())
            .field(
                "video_tracks",
                &self.video_tracks().map(|t| t.codec).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl VideoFile {
    /// Open a video file.
    ///
    /// The container is detected from the file's leading bytes, so the caller
    /// does not name it.
    ///
    /// # Errors
    ///
    /// [`VideoError::UnsupportedContainer`] when the bytes are not a container
    /// this build can open — with `detected` naming it when rawshift
    /// recognised the format but has no demuxer compiled in, which is the
    /// difference between "rebuild with the feature" and "not a video file".
    /// [`VideoError::Container`] for a malformed file, and
    /// [`VideoError::Io`] for a reader failure.
    pub fn open<R: VideoSource>(mut source: R) -> VideoResult<Self> {
        let len = source.seek(SeekFrom::End(0))?;
        source.rewind()?;
        Ok(Self {
            len,
            demuxer: open_demuxer(source)?,
            limits: DecodeLimits::new(),
        })
    }

    /// Hold the decoders this file opens from now on to `limits`.
    ///
    /// A picture past them fails with [`VideoError::LimitExceeded`], whether
    /// the size is stated at the start of the stream or changes later. FFmpeg
    /// is held to them before it allocates the picture. The hardware backends check
    /// the size the container states before they open, and the size a picture
    /// has once it is decoded. All of them count two bytes for each sample
    /// towards `max_image_bytes`, at every bit depth. A decoder keeps several
    /// pictures at a time.
    #[must_use]
    pub fn with_decode_limits(mut self, limits: DecodeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Open a file just far enough to report its tracks and metadata.
    ///
    /// # Errors
    ///
    /// As [`open`](Self::open).
    pub fn probe<R: VideoSource>(source: R) -> VideoResult<VideoProbe> {
        let file = Self::open(source)?;
        Ok(VideoProbe {
            container: file.container(),
            tracks: file.tracks().to_vec(),
            metadata: file.metadata().clone(),
        })
    }

    /// The container this file is in.
    #[must_use]
    pub fn container(&self) -> ContainerId {
        self.demuxer.container()
    }

    /// Every track, in the container's own order.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        self.demuxer.tracks()
    }

    /// The video tracks.
    pub fn video_tracks(&self) -> impl Iterator<Item = &VideoTrack> {
        self.tracks().iter().filter_map(Track::as_video)
    }

    /// The first video track, which is what "the video" means for the
    /// single-stream files cameras produce.
    #[must_use]
    pub fn primary_video_track(&self) -> Option<&VideoTrack> {
        self.video_tracks().next()
    }

    /// File-level metadata.
    #[must_use]
    pub fn metadata(&self) -> &VideoMetadata {
        self.demuxer.metadata()
    }

    /// The next packet from any track, in stored order.
    ///
    /// # Errors
    ///
    /// Container and I/O failures.
    pub fn next_packet(&mut self) -> VideoResult<Option<Packet>> {
        self.demuxer.next_packet()
    }

    /// Seek `track` to `to`, returning the timestamp landed on.
    ///
    /// The landing point is the last random access point at or before `to`,
    /// with the exceptions that [`Demuxer::seek`] names.
    ///
    /// # Errors
    ///
    /// [`VideoError::NoSuchTrack`] for an unknown track, plus container and
    /// I/O failures.
    pub fn seek(&mut self, track: TrackId, to: SeekTo, mode: SeekMode) -> VideoResult<i64> {
        self.demuxer.seek(track, to, mode)
    }

    /// Open a decoder for `track`.
    ///
    /// # Errors
    ///
    /// [`VideoError::NoSuchTrack`] when the track does not exist or is not
    /// video, [`VideoError::UnsupportedCodec`] naming the codec when no decoder
    /// for it was compiled in, [`VideoError::HwDecoderUnavailable`] when one was
    /// but nothing on this machine decodes the track, and
    /// [`VideoError::LimitExceeded`] when its pictures are past the
    /// [limits](Self::with_decode_limits).
    pub fn decoder(&self, track: TrackId) -> VideoResult<Box<dyn VideoDecoder>> {
        let video = self
            .tracks()
            .iter()
            .find(|t| t.id() == track)
            .and_then(Track::as_video)
            .ok_or(VideoError::NoSuchTrack { id: track })?;
        crate::registry().open(video, self.limits)
    }

    /// Decode the next keyframe of the primary video track.
    ///
    /// The video analogue of a still's embedded thumbnail: the cheapest
    /// representative image, decoded from a random access point rather than
    /// read from a preview the container may not carry.
    ///
    /// It reads on from the current position and uses up the packets on the
    /// way. Call it on a file just opened for the first frame, or after a
    /// [`seek`](Self::seek) for a frame near that time.
    ///
    /// `Ok(None)` when the file has no video track, or no packet of it from here
    /// on.
    ///
    /// # Errors
    ///
    /// As [`decoder`](Self::decoder), plus decode failures.
    /// [`VideoError::Decode`] too when there are packets from here on, but no
    /// keyframe among them, or none among as many bytes of packets as the file is
    /// long. Packets only add up to more than that where they overlap, as in a crafted
    /// file. A [`seek`](Self::seek) goes back to a keyframe.
    pub fn thumbnail(&mut self) -> VideoResult<Option<VideoFrame>> {
        let Some(track) = self.primary_video_track().map(|t| t.id) else {
            return Ok(None);
        };
        let mut decoder = self.decoder(track)?;
        next_keyframe(self.demuxer.as_mut(), track, decoder.as_mut(), self.len)
    }
}

/// Detect the container and open its demuxer.
fn open_demuxer<R: VideoSource>(mut source: R) -> VideoResult<Box<dyn Demuxer>> {
    let mut header = [0u8; SNIFF_BYTES];
    let read = read_prefix(&mut source, &mut header)?;
    let detected = detect_container(&header[..read]);

    match detected {
        #[cfg(feature = "mp4")]
        Some(container) if container.is_isobmff() => {
            let demuxer = rawshift_video_isobmff::IsoBmffDemuxer::open(source)?;
            Ok(Box::new(demuxer))
        }
        #[cfg(feature = "mkv")]
        Some(container) if container.is_matroska() => {
            let demuxer = rawshift_video_matroska::MatroskaDemuxer::open(source, container)?;
            Ok(Box::new(demuxer))
        }
        #[cfg(feature = "avi")]
        Some(ContainerId::Avi) => {
            let demuxer = rawshift_video_avi::AviDemuxer::open(source)?;
            Ok(Box::new(demuxer))
        }
        #[cfg(feature = "mxf")]
        Some(ContainerId::Mxf) => {
            let demuxer = rawshift_video_mxf::MxfDemuxer::open(source)?;
            Ok(Box::new(demuxer))
        }
        // Recognised, but this build has no demuxer for it.
        other => Err(VideoError::UnsupportedContainer { detected: other }),
    }
}

/// Decode the next keyframe of `track`, or `None` at the end of the track.
///
/// Packets without a keyframe are an error, so that they do not look like that end. So are
/// more than `limit` bytes of them, in all tracks together.
fn next_keyframe(
    demuxer: &mut dyn Demuxer,
    track: TrackId,
    decoder: &mut dyn VideoDecoder,
    limit: u64,
) -> VideoResult<Option<VideoFrame>> {
    let (mut passed, mut bytes) = (0u64, 0u64);
    while let Some(packet) = demuxer.next_packet()? {
        bytes = bytes.saturating_add(packet.data.len() as u64);
        if bytes > limit {
            return Err(VideoError::decode(
                decoder.codec(),
                format!("no keyframe in {limit} bytes of packets, which is all the file can hold"),
            ));
        }
        if packet.track != track {
            continue;
        }
        passed += 1;
        if !packet.is_keyframe {
            continue;
        }
        decoder.send_packet(&packet)?;
        if let Some(frame) = decoder.receive_frame()? {
            return Ok(Some(frame));
        }
        // A decoder that buffered the picture has nothing more coming without
        // an end-of-stream signal.
        decoder.flush()?;
        if let Some(frame) = decoder.receive_frame()? {
            return Ok(Some(frame));
        }
    }
    if passed == 0 {
        return Ok(None);
    }
    Err(VideoError::decode(
        decoder.codec(),
        format!("none of the last {passed} packets is a keyframe that gives a frame"),
    ))
}

/// Read up to `buf.len()` bytes, then rewind.
///
/// `read` may return fewer bytes than asked for without being at end of file,
/// so this loops; a single call would misdetect a container on a reader that
/// returns short reads.
fn read_prefix<R: Read + Seek>(source: &mut R, buf: &mut [u8]) -> VideoResult<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match source.read(&mut buf[filled..])? {
            0 => break,
            n => filled += n,
        }
    }
    source.seek(SeekFrom::Start(0))?;
    Ok(filled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawshift_video_core::VideoCodecId;
    use std::io::Cursor;

    #[test]
    fn unrelated_bytes_are_not_a_container() {
        assert_eq!(detect_container(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x00"), None);
        assert_eq!(detect_container(b"not a video at all"), None);
        assert_eq!(detect_container(&[]), None);
    }

    #[test]
    fn opening_a_non_container_reports_unsupported_with_nothing_detected() {
        let err = VideoFile::open(Cursor::new(b"\x89PNG\r\n\x1a\n----".to_vec()))
            .expect_err("a PNG is not a video");
        match err {
            VideoError::UnsupportedContainer { detected } => {
                assert_eq!(detected, None, "nothing should have been recognised");
            }
            other => panic!("expected UnsupportedContainer, got {other}"),
        }
    }

    const AVI_START: &[u8] = b"RIFF\x00\x00\x00\x00AVI LIST";
    const MXF_START: &[u8] = b"\x06\x0e\x2b\x34\x02\x05\x01\x01\x0d\x01\x02\x01\x01\x02\x04\x00";

    #[test]
    #[cfg(all(feature = "avi", feature = "mxf"))]
    fn avi_and_mxf_reach_their_demuxers() {
        for (file, name) in [(AVI_START, "AVI"), (MXF_START, "MXF")] {
            let error = VideoFile::open(Cursor::new(file.to_vec())).expect_err("nothing in it");
            assert!(
                matches!(error, VideoError::Container { container, .. } if container == name),
                "{error}"
            );
        }
    }

    #[test]
    fn a_recognised_container_without_a_demuxer_names_itself() {
        // The distinction a caller acts on: "rebuild with the feature", versus
        // "not a video file".
        let mut files: Vec<(ContainerId, &[u8])> = Vec::new();
        if cfg!(not(feature = "avi")) {
            files.push((ContainerId::Avi, AVI_START));
        }
        if cfg!(not(feature = "mxf")) {
            files.push((ContainerId::Mxf, MXF_START));
        }
        if cfg!(not(feature = "mp4")) {
            files.push((
                ContainerId::Mp4,
                b"\x00\x00\x00\x10ftypisom\x00\x00\x00\x00",
            ));
            files.push((
                ContainerId::Mov,
                b"\x00\x00\x00\x10ftypqt  \x00\x00\x00\x00",
            ));
        }
        if cfg!(not(feature = "mkv")) {
            files.push((ContainerId::Matroska, b"\x1a\x45\xdf\xa3"));
            files.push((ContainerId::WebM, b"\x1a\x45\xdf\xa3\x87\x42\x82\x84webm"));
        }
        for (container, bytes) in files {
            let err = VideoFile::open(Cursor::new(bytes.to_vec()))
                .expect_err("this build has no demuxer for it");
            assert!(err.is_capability_gap());
            match err {
                VideoError::UnsupportedContainer { detected } => {
                    assert_eq!(detected, Some(container));
                }
                other => panic!("expected UnsupportedContainer, got {other}"),
            }
        }
    }

    #[test]
    fn a_short_reader_does_not_break_detection() {
        /// Returns one byte at a time, as a pipe or a slow socket would.
        struct Dribble(Cursor<Vec<u8>>);
        impl Read for Dribble {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if buf.is_empty() {
                    return Ok(0);
                }
                self.0.read(&mut buf[..1])
            }
        }
        impl Seek for Dribble {
            fn seek(&mut self, pos: std::io::SeekFrom) -> std::io::Result<u64> {
                self.0.seek(pos)
            }
        }

        let header = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00mp41 padding padding";
        let mut source = Dribble(Cursor::new(header.to_vec()));
        let mut buf = [0u8; SNIFF_BYTES];
        let read = read_prefix(&mut source, &mut buf).expect("prefix read");

        assert_eq!(
            read,
            header.len(),
            "a one-byte-at-a-time reader must still fill the buffer"
        );
        assert_eq!(
            &buf[..read],
            &header[..],
            "and fill it with the right bytes"
        );

        assert_eq!(detect_container(&buf[..read]), Some(ContainerId::Mp4));
    }

    #[test]
    fn reading_the_prefix_leaves_the_source_rewound() {
        // The demuxer that follows starts from byte zero, so detection must
        // not consume the header.
        let mut source = Cursor::new(b"\x00\x00\x00\x18ftypisom".to_vec());
        let mut buf = [0u8; SNIFF_BYTES];
        read_prefix(&mut source, &mut buf).expect("prefix read");
        assert_eq!(source.position(), 0);
    }

    #[test]
    fn decode_availability_is_answerable_for_every_codec() {
        // Must never panic, whatever this machine has, and must be false for
        // codecs rawshift has no decoder for at all.
        for codec in [VideoCodecId::H264, VideoCodecId::Hevc] {
            assert!(!crate::hw_decode_available(codec) || crate::decode_available(codec));
        }
        assert!(!crate::decode_available(VideoCodecId::ProRes));
        assert!(!crate::hw_decode_available(VideoCodecId::Av1));
        if cfg!(not(feature = "libav")) {
            assert!(!crate::decode_available(VideoCodecId::Vp9));
        }
        assert!(!crate::hw_decode_available(VideoCodecId::Vp9));
    }

    #[test]
    fn the_decoder_registry_only_reports_decode_direction() {
        for info in crate::available_decoders() {
            assert!(info.id.id.contains('/'), "ids are \"format/impl\"");
        }
    }

    /// A 2-second HEVC file of four samples, with keyframes at 0 s and 1 s.
    #[cfg(feature = "mp4")]
    fn hevc_mp4() -> Cursor<Vec<u8>> {
        use mp4_atom::{
            Encode, FourCC, Ftyp, Hdlr, Hvc1, Hvcc, Mdhd, Mdia, Minf, Moov, Mvhd, Stbl, Stco, Stsc,
            StscEntry, Stsd, Stsz, StszSamples, Stts, SttsEntry, Tkhd, Trak, Visual,
        };

        let mut out = Vec::new();
        Ftyp {
            major_brand: FourCC::new(b"isom"),
            minor_version: 0,
            compatible_brands: vec![],
        }
        .encode(&mut out)
        .expect("ftyp");

        // One NAL unit per sample, of type 19 (IDR_W_RADL) or 1 (TRAIL_R), and
        // a last byte that tells the samples apart.
        let samples: Vec<u8> = [(19u8, 0), (1, 1), (19, 2), (1, 3)]
            .into_iter()
            .flat_map(|(kind, tag)| [0, 0, 0, 3, kind << 1, 1, tag])
            .collect();
        out.extend_from_slice(&(8 + samples.len() as u32).to_be_bytes());
        out.extend_from_slice(b"mdat");
        let media = out.len() as u32;
        out.extend_from_slice(&samples);

        let hvc1 = Hvc1 {
            visual: Visual {
                width: 1920,
                height: 1080,
                ..Default::default()
            },
            hvcc: Hvcc {
                chroma_format_idc: 1,
                length_size_minus_one: 3,
                ..Hvcc::new()
            },
            ..Default::default()
        };
        let stbl = Stbl {
            stsd: Stsd {
                codecs: vec![hvc1.into()],
            },
            stts: Stts {
                entries: vec![SttsEntry {
                    sample_count: 4,
                    sample_delta: 300,
                }],
            },
            stsc: Stsc {
                entries: vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 4,
                    sample_description_index: 1,
                }],
            },
            stss: Some(mp4_atom::Stss {
                entries: vec![1, 3],
            }),
            stsz: Stsz {
                samples: StszSamples::Identical { count: 4, size: 7 },
            },
            stco: Some(Stco {
                entries: vec![media],
            }),
            ..Default::default()
        };
        Moov {
            mvhd: Mvhd {
                timescale: 600,
                duration: 1_200,
                ..Default::default()
            },
            trak: vec![Trak {
                tkhd: Tkhd {
                    track_id: 7,
                    ..Default::default()
                },
                mdia: Mdia {
                    mdhd: Mdhd {
                        timescale: 600,
                        duration: 1_200,
                        language: "und".to_owned(),
                        ..Default::default()
                    },
                    hdlr: Hdlr {
                        handler: FourCC::new(b"vide"),
                        name: String::new(),
                    },
                    minf: Minf {
                        stbl,
                        ..Default::default()
                    },
                },
                ..Default::default()
            }],
            ..Default::default()
        }
        .encode(&mut out)
        .expect("moov");
        Cursor::new(out)
    }

    #[test]
    #[cfg(feature = "mp4")]
    fn a_file_opens_and_probes_with_no_decoder() {
        let probe = VideoFile::probe(hevc_mp4()).expect("probes");
        assert_eq!(probe.container, ContainerId::Mp4);
        assert_eq!(probe.tracks.len(), 1);
        assert_eq!(
            probe.metadata.container.duration,
            Some(std::time::Duration::from_secs(2))
        );

        let video = VideoFile::open(hevc_mp4()).expect("opens");
        assert_eq!(video.container(), probe.container);
        assert_eq!(video.tracks(), probe.tracks);
        assert_eq!(video.metadata(), &probe.metadata);
        let track = video.primary_video_track().expect("a video track");
        assert_eq!(
            (track.id, track.codec),
            (TrackId::new(7), VideoCodecId::Hevc)
        );
        assert_eq!(
            track.dimensions.map(|d| (d.width(), d.height())),
            Some((1920, 1080))
        );
        assert!(format!("{video:?}").contains("Mp4"));
    }

    #[test]
    #[cfg(feature = "mp4")]
    fn packets_read_in_order_and_again_after_a_seek() {
        let mut video = VideoFile::open(hevc_mp4()).expect("opens");
        let rest = |video: &mut VideoFile| {
            std::iter::from_fn(|| video.next_packet().expect("reads"))
                .map(|p| (p.pts, p.is_keyframe, p.data[6]))
                .collect::<Vec<_>>()
        };
        let all = [
            (Some(0), true, 0),
            (Some(300), false, 1),
            (Some(600), true, 2),
            (Some(900), false, 3),
        ];
        assert_eq!(rest(&mut video), all);

        let landed = video
            .seek(TrackId::new(7), SeekTo::Timestamp(900), SeekMode::Precise)
            .expect("seeks");
        assert_eq!(landed, 600);
        assert_eq!(rest(&mut video), all[2..]);
    }

    #[test]
    #[cfg(feature = "mp4")]
    fn a_decoder_is_opened_for_a_video_track_only() {
        let mut video = VideoFile::open(hevc_mp4()).expect("opens");
        let missing = video.decoder(TrackId::new(1)).err();
        assert!(matches!(missing, Some(VideoError::NoSuchTrack { .. })));

        if crate::decode_available(VideoCodecId::Hevc) {
            eprintln!("skipping: this machine has an HEVC decoder");
            return;
        }
        // No feature, or no FFmpeg and no hardware: both are gaps of this build or machine,
        // and neither says anything against the file.
        let error = video.decoder(TrackId::new(7)).err().expect("no decoder");
        assert!(error.is_capability_gap(), "{error}");
        let error = video.thumbnail().expect_err("no decoder");
        assert!(error.is_capability_gap(), "{error}");
        #[cfg(all(feature = "libav", feature = "hevc-decode"))]
        assert!(
            matches!(&error, VideoError::HwDecoderUnavailable { reason, .. } if !reason.is_empty()),
            "{error}"
        );
    }

    #[test]
    #[cfg(feature = "mp4")]
    fn decoding_an_unknown_codec_fails_with_its_code() {
        let mut bytes = hevc_mp4().into_inner();
        let entry = bytes
            .windows(4)
            .position(|w| w == b"hvc1")
            .expect("the sample entry is there");
        bytes[entry..entry + 4].copy_from_slice(b"mp4v");

        let mut video = VideoFile::open(Cursor::new(bytes)).expect("opens");
        for error in [
            video.decoder(TrackId::new(7)).err().expect("no decoder"),
            video.thumbnail().expect_err("no decoder"),
        ] {
            assert!(
                matches!(error, VideoError::UnsupportedCodec { .. }),
                "{error}"
            );
            assert_eq!(error.to_string(), "unsupported codec: unknown (mp4v)");
        }
    }

    /// Turns every packet into a one-colour frame holding the packet's last
    /// byte, and hands it out only after a flush.
    #[cfg(feature = "mp4")]
    #[derive(Default)]
    struct StubDecoder {
        held: Option<VideoFrame>,
        ready: Option<VideoFrame>,
    }

    #[cfg(feature = "mp4")]
    impl VideoDecoder for StubDecoder {
        fn codec(&self) -> VideoCodecId {
            VideoCodecId::Hevc
        }
        fn send_packet(&mut self, packet: &Packet) -> VideoResult<()> {
            use rawshift_video_core::{
                ColorRange, FrameDesc, FramePixelFormat, MatrixCoefficients, Plane,
            };
            assert!(packet.is_keyframe, "only keyframes are decoded");
            let size = rawshift_core::Dimensions::new(2, 2).expect("not zero");
            let desc = FrameDesc::new(
                FramePixelFormat::Nv12,
                size,
                8,
                ColorRange::Limited,
                MatrixCoefficients::Bt709,
            )
            .with_timing(packet.pts, 0);
            let plane = |len| Plane {
                data: vec![packet.data[6]; len],
                stride: 2,
            };
            self.held = Some(VideoFrame::new(
                VideoCodecId::Hevc,
                desc,
                vec![plane(4), plane(2)],
            )?);
            Ok(())
        }
        fn receive_frame(&mut self) -> VideoResult<Option<VideoFrame>> {
            Ok(self.ready.take())
        }
        fn flush(&mut self) -> VideoResult<()> {
            self.ready = self.held.take();
            Ok(())
        }
        fn reset(&mut self) {
            *self = Self::default();
        }
    }

    #[test]
    #[cfg(feature = "mp4")]
    fn a_thumbnail_is_the_next_keyframe_from_the_current_position() {
        let mut video = VideoFile::open(hevc_mp4()).expect("opens");
        let mut next = || {
            next_keyframe(
                video.demuxer.as_mut(),
                TrackId::new(7),
                &mut StubDecoder::default(),
                video.len,
            )
            .map(|frame| frame.and_then(|frame| frame.pts()))
        };
        assert_eq!(next().expect("decodes"), Some(0));
        assert_eq!(
            next().expect("decodes"),
            Some(600),
            "it reads on, past the inter frame"
        );
        let error = next().expect_err("an inter frame is left, which is not the end");
        assert!(matches!(error, VideoError::Decode { .. }), "{error}");
        assert_eq!(next().expect("the end"), None);
    }

    /// Samples can overlap, so a small file can state any amount of them.
    #[cfg(feature = "mp4")]
    #[test]
    fn a_thumbnail_reads_no_more_than_the_file_can_hold() {
        struct Endless {
            tracks: Vec<Track>,
            metadata: VideoMetadata,
            read: u64,
        }
        impl Demuxer for Endless {
            fn container(&self) -> ContainerId {
                ContainerId::Mp4
            }
            fn tracks(&self) -> &[Track] {
                &self.tracks
            }
            fn metadata(&self) -> &VideoMetadata {
                &self.metadata
            }
            fn next_packet(&mut self) -> VideoResult<Option<Packet>> {
                self.read += 10;
                // Two tracks, by turns.
                let track = TrackId::new((self.read / 10 % 2) as u32);
                Ok(Some(Packet::new(track, vec![0; 10])))
            }
            fn seek(&mut self, _: TrackId, _: SeekTo, _: SeekMode) -> VideoResult<i64> {
                Ok(0)
            }
        }
        let mut endless = Endless {
            tracks: Vec::new(),
            metadata: VideoMetadata::default(),
            read: 0,
        };
        let mut decoder = StubDecoder::default();
        let error = next_keyframe(&mut endless, TrackId::new(1), &mut decoder, 1_000)
            .expect_err("no keyframe in it");
        assert!(matches!(error, VideoError::Decode { .. }), "{error}");
        assert_eq!(endless.read, 1_010);
    }
}
