//! Device-gated VAAPI sequence-decode tests.
//!
//! Skips gracefully (eprintln + return) when the machine has no render node,
//! libva cannot be dlopen'd, the driver lacks the codec, or ffmpeg is
//! unavailable — CI without a GPU stays green. On a machine with a working
//! driver these exercise the real path: an ffmpeg-generated bitstream through
//! `video_decoder()` to `VideoFrame` pixels.
//!
//! An AMD GPU with Mesa has passed all of this, and no Intel or NVIDIA one was tried. On
//! a machine with a GPU and an ffmpeg with libx264 and libx265, this proves both paths
//! or shows where they fail:
//!
//! ```text
//! RAWSHIFT_REQUIRE_VAAPI_H264=1 RAWSHIFT_REQUIRE_VAAPI_HEVC=1 cargo test \
//!     -p rawshift-hwdec --features hw --test vaapi_video_device -- --nocapture
//! ```
//!
//! A driver can open and still lack a codec: Fedora's own Mesa has neither. "VAAPI on
//! Fedora" in `DEVELOPMENT.md` has the driver that does.
//!
//! Each variable makes the tests of its codec fail where they would skip. With
//! `h264` or `hevc_streams` at the end, the command runs one codec.

#![cfg(hwdec_backend = "vaapi")]

mod common;

use common::{build_hvcc_and_payload, ffmpeg, has_render_node, luma_variance, split_annex_b};
use rawshift_hwdec::{HwCodec, VideoConfig, VideoPacket, available_video_codecs, video_decoder};

// ── gating helpers ──────────────────────────────────────────────────────────

/// What to check where no driver decodes a codec.
fn driver_hint() -> &'static str {
    if has_render_node() {
        "there is a render node, so the driver may be built without this codec, as Fedora's \
         Mesa is: see \"VAAPI on Fedora\" in DEVELOPMENT.md"
    } else {
        "there is no render node in /dev/dri"
    }
}

/// Open a sequence decoder, or skip when the driver cannot provide one.
macro_rules! decoder_or_skip {
    ($config:expr) => {
        match video_decoder($config) {
            Ok(decoder) => decoder,
            Err(e) => {
                return skip(HwCodec::Hevc, &format!("{e} ({})", driver_hint()));
            }
        }
    };
}

/// A one-frame all-intra HEVC bitstream, or `None` to skip.
fn hevc_keyframe() -> Option<Vec<u8>> {
    let path = std::env::temp_dir().join("rawshift-hwdec-seq-intra.h265");
    if !path.exists() {
        let ok = ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x96:duration=1:rate=1",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error:keyint=1",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "hevc",
            path.to_str()?,
        ]);
        if !ok {
            skip(HwCodec::Hevc, "ffmpeg with libx265 is missing");
            return None;
        }
    }
    std::fs::read(&path).ok()
}

// ── tests ───────────────────────────────────────────────────────────────────

#[test]
fn a_keyframe_decodes_to_real_pixels() {
    let Some(stream) = hevc_keyframe() else {
        return;
    };
    let nals = split_annex_b(&stream);
    let (hvcc, payload) = build_hvcc_and_payload(&nals);

    let mut decoder = decoder_or_skip!(VideoConfig::Hvcc(&hvcc));
    assert_eq!(decoder.codec(), HwCodec::Hevc);

    decoder
        .send_packet(&VideoPacket {
            data: &payload,
            pts: Some(4_242),
            dts: Some(4_242),
            is_sync: true,
        })
        .expect("a random access point must decode");

    let frame = decoder
        .receive_frame()
        .expect("receive succeeds")
        .expect("a frame must be ready after a keyframe");

    assert_eq!(frame.pts(), Some(4_242), "the timestamp must be carried");
    assert_eq!(frame.frame().width(), 128);
    assert_eq!(frame.frame().height(), 96);
    assert!(
        luma_variance(frame.frame()) > 1.0,
        "decoded a blank surface, not the test pattern"
    );
}

#[test]
fn frames_arrive_only_after_a_packet_and_flush_leaves_nothing_behind() {
    let Some(stream) = hevc_keyframe() else {
        return;
    };
    let nals = split_annex_b(&stream);
    let (hvcc, payload) = build_hvcc_and_payload(&nals);

    let mut decoder = decoder_or_skip!(VideoConfig::Hvcc(&hvcc));

    // Nothing has been submitted: "not ready" is None, not an error.
    assert!(decoder.receive_frame().expect("receive succeeds").is_none());

    decoder
        .send_packet(&VideoPacket {
            data: &payload,
            pts: Some(0),
            dts: Some(0),
            is_sync: true,
        })
        .expect("decodes");
    assert!(decoder.receive_frame().expect("receive").is_some());

    // Drained: flush must not invent a frame, and the decoder stays usable.
    decoder.flush().expect("flush succeeds");
    assert!(decoder.receive_frame().expect("receive").is_none());
}

#[test]
fn reset_discards_pending_output_rather_than_emitting_it() {
    let Some(stream) = hevc_keyframe() else {
        return;
    };
    let nals = split_annex_b(&stream);
    let (hvcc, payload) = build_hvcc_and_payload(&nals);

    let mut decoder = decoder_or_skip!(VideoConfig::Hvcc(&hvcc));
    decoder
        .send_packet(&VideoPacket {
            data: &payload,
            pts: Some(0),
            dts: Some(0),
            is_sync: true,
        })
        .expect("decodes");

    // A seek must drop what was decoded, not play it out.
    decoder.reset();
    assert!(
        decoder.receive_frame().expect("receive").is_none(),
        "reset must discard pending output"
    );

    // ... and the session must still work afterwards.
    decoder
        .send_packet(&VideoPacket {
            data: &payload,
            pts: Some(99),
            dts: Some(99),
            is_sync: true,
        })
        .expect("decodes after reset");
    let frame = decoder.receive_frame().expect("receive").expect("a frame");
    assert_eq!(frame.pts(), Some(99));
}

#[test]
fn a_malformed_configuration_record_fails_at_open() {
    // Opening validates the record, so a stream that cannot work fails here
    // rather than on the first packet.
    // `Box<dyn HwVideoDecoder>` is not Debug, so expect_err does not apply.
    match video_decoder(VideoConfig::Hvcc(&[0x01, 0x02])) {
        Ok(_) => panic!("a truncated hvcC must not open"),
        Err(e) => assert!(!e.to_string().is_empty()),
    }

    // lengthSizeMinusOne = 2 means an illegal 3-byte prefix.
    let mut bad = vec![0u8; 23];
    bad[0] = 1;
    bad[21] = 0x02;
    assert!(video_decoder(VideoConfig::Hvcc(&bad)).is_err());
}

#[test]
fn discovery_agrees_with_what_can_actually_be_opened() {
    // Every advertised codec must genuinely open a session. Advertising one
    // the driver supports but this crate cannot drive would make callers
    // choose a path that then fails.
    let Some(stream) = hevc_keyframe() else {
        return;
    };
    let nals = split_annex_b(&stream);
    let (hvcc, _) = build_hvcc_and_payload(&nals);

    for &codec in available_video_codecs() {
        let config = match codec {
            HwCodec::Hevc => VideoConfig::Hvcc(&hvcc),
            // Its parameter sets can be in the packets.
            HwCodec::H264 => VideoConfig::Avcc(EMPTY_AVCC),
            other => panic!("{other} is advertised but this test cannot build a config for it"),
        };
        assert!(
            video_decoder(config).is_ok(),
            "{codec} is advertised yet fails to open"
        );
    }
}

// ── every sample against ffmpeg ─────────────────────────────────────────────

/// An avcC with 4-byte prefixes and no parameter sets.
const EMPTY_AVCC: &[u8] = &[1, 100, 0, 11, 0xff, 0xe0, 0];

/// Reports why a test cannot run. That fails it where the variable of `codec` is set.
fn skip(codec: HwCodec, reason: &str) {
    let variable = match codec {
        HwCodec::H264 => "RAWSHIFT_REQUIRE_VAAPI_H264",
        _ => "RAWSHIFT_REQUIRE_VAAPI_HEVC",
    };
    assert!(
        std::env::var_os(variable).is_none(),
        "{variable} is set, but {reason}"
    );
    eprintln!("Skipping the VAAPI {codec} test: {reason}");
}

/// A stream to encode.
struct Case {
    name: &'static str,
    /// A filter for ffmpeg, after the test pattern.
    source: String,
    pixel_format: &'static str,
    frames: usize,
    params: String,
}

/// `frames` frames of 128x96, 8-bit 4:2:0.
fn case(name: &'static str, frames: usize, params: &str) -> Case {
    Case {
        name,
        source: "testsrc2=size=128x96:rate=25".to_owned(),
        pixel_format: "yuv420p",
        frames,
        params: params.to_owned(),
    }
}

/// The same, of a picture that fades to black, for which encoders use weights.
fn fading(name: &'static str, frames: usize, params: &str) -> Case {
    Case {
        source: format!("testsrc2=size=128x96:rate=25,fade=out:0:{frames}"),
        ..case(name, frames, params)
    }
}

/// A file in the temporary directory, removed when dropped.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(name: &str) -> Self {
        let name = format!("rawshift-hwdec-{}-{name}", std::process::id());
        Self(std::env::temp_dir().join(name))
    }

    fn path(&self) -> &str {
        self.0.to_str().expect("a path in UTF-8")
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// `case` as libx264 or libx265 encodes it, or `None` where ffmpeg cannot.
fn encode(codec: HwCodec, case: &Case) -> Option<Vec<u8>> {
    let (encoder, option, format) = match codec {
        HwCodec::H264 => ("libx264", "-x264-params", "h264"),
        _ => ("libx265", "-x265-params", "hevc"),
    };
    let file = TempFile::new(&format!("{}.{format}", case.name));
    let encoded = ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &case.source,
        "-frames:v",
        &case.frames.to_string(),
        "-c:v",
        encoder,
        "-pix_fmt",
        case.pixel_format,
        option,
        &format!("log-level=error:scenecut=0:{}", case.params),
        "-f",
        format,
        file.path(),
    ]);
    if !encoded {
        return None;
    }
    std::fs::read(&file.0).ok()
}

/// The frames of `stream` as ffmpeg decodes them in software: planar, in output order, one
/// after another.
fn software_frames(codec: HwCodec, name: &str, stream: &[u8]) -> Vec<u8> {
    let format = match codec {
        HwCodec::H264 => "h264",
        _ => "hevc",
    };
    let (coded, raw) = (
        TempFile::new(&format!("{name}-sw.{format}")),
        TempFile::new(&format!("{name}-sw.yuv")),
    );
    std::fs::write(&coded.0, stream).expect("writes");
    let decoded = ffmpeg(&[
        "-f",
        format,
        "-i",
        coded.path(),
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        raw.path(),
    ]);
    assert!(decoded, "ffmpeg decodes {name}");
    std::fs::read(&raw.0).expect("reads")
}

/// The configuration record of `nals`. All of them have the same parameter sets.
fn record(codec: HwCodec, nals: &[Vec<u8>]) -> Vec<u8> {
    if codec != HwCodec::H264 {
        // Up to the first slice, so that no parameter set is there twice.
        let sets = nals.iter().take_while(|nal| nal[0] >> 1 >= 32);
        return build_hvcc_and_payload(&sets.cloned().collect::<Vec<_>>()).0;
    }
    let of_type = |nal_type: u8| nals.iter().find(|nal| nal[0] & 0x1f == nal_type);
    let (sps, pps) = (of_type(7).expect("an SPS"), of_type(8).expect("a PPS"));
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);
    avcc
}

/// The access units of `nals` with 4-byte length prefixes, without parameter sets.
fn access_units(codec: HwCodec, nals: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut units: Vec<Vec<u8>> = Vec::new();
    // The last NAL unit was a slice, so another picture can begin.
    let mut has_slice = true;
    for nal in nals {
        // first_mb_in_slice is 0 if its first bit is set. That bit is
        // first_slice_segment_in_pic_flag in HEVC.
        let (is_slice, is_first, is_left_out) = match codec {
            HwCodec::H264 => {
                let nal_type = nal[0] & 0x1f;
                let is_slice = matches!(nal_type, 1 | 5);
                (is_slice, nal[1] & 0x80 != 0, matches!(nal_type, 7..=9))
            }
            _ => {
                let nal_type = nal[0] >> 1;
                (nal_type < 32, nal[2] & 0x80 != 0, nal_type >= 32)
            }
        };
        if has_slice && (!is_slice || is_first) {
            units.push(Vec::new());
            has_slice = false;
        }
        has_slice |= is_slice;
        if !is_left_out {
            let unit = units.last_mut().expect("begun above");
            unit.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            unit.extend_from_slice(nal);
        }
    }
    units
}

fn annex_b(nals: &[Vec<u8>]) -> Vec<u8> {
    let start = |nal: &Vec<u8>| [&[0, 0, 0, 1][..], nal].concat();
    nals.iter().flat_map(start).collect()
}

/// Gives the first IDR slice an `idr_pic_id` of 65535, whose code has so many zeros that the
/// slice header needs an emulation prevention byte. A driver that is told the wrong start of
/// the slice data cannot decode it.
///
/// For streams with CAVLC, whose slice data can start at any bit, with 4 bits of `frame_num`,
/// and with B-frames, whose order counts put enough zeros after the code.
fn lengthen_first_slice_header(nals: &mut [Vec<u8>]) {
    let slice = nals
        .iter_mut()
        .find(|nal| nal[0] & 0x1f == 5)
        .expect("an IDR slice");
    let mut bits = String::new();
    let mut zeros = 0;
    for &byte in &slice[1..] {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        bits += &format!("{byte:08b}");
    }
    let (start, rest) = bits.split_at(13);
    assert_eq!(start, "1000100010000", "slice 0 of type 7, PPS 0, frame 0");
    // Of the old code, 1 or 010 or longer.
    let old = 2 * rest.find('1').expect("a code") + 1;
    let stop = rest.rfind('1').expect("a stop bit");
    let long = format!("{}1{}", "0".repeat(16), "0".repeat(16));
    let mut bits = [start, &long, &rest[old..=stop]].concat();
    bits += &"0".repeat(bits.len().next_multiple_of(8) - bits.len());

    let mut escaped = vec![slice[0]];
    let mut zeros = 0;
    for byte in bits.as_bytes().chunks(8) {
        let byte = byte.iter().fold(0, |byte, bit| byte << 1 | (bit - b'0'));
        if zeros >= 2 && byte <= 3 {
            escaped.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        escaped.push(byte);
    }
    assert!(
        escaped[1..10].windows(3).any(|bytes| bytes == [0, 0, 3]),
        "{:x?}",
        &escaped[..10]
    );
    *slice = escaped;
}

/// The planes of an NV12 or P010 frame without padding, as ffmpeg writes planar 4:2:0 of 8 or
/// 10 bits.
fn planar(frame: &rawshift_hwdec::DecodedFrame) -> Vec<u8> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let sample_bytes = match frame.format() {
        rawshift_hwdec::PixelFormat::Nv12 => 1,
        rawshift_hwdec::PixelFormat::P010 => 2,
        other => panic!("{other:?} is neither NV12 nor P010"),
    };
    let samples = |plane: usize, width: usize, rows: usize| {
        let plane = &frame.planes()[plane];
        let rows = plane.data.chunks(plane.stride).take(rows);
        rows.flat_map(move |row| row[..width * sample_bytes].chunks(sample_bytes))
    };
    let chroma = |component: usize| {
        samples(1, width.next_multiple_of(2), height.div_ceil(2))
            .skip(component)
            .step_by(2)
    };
    samples(0, width, height)
        .chain(chroma(0))
        .chain(chroma(1))
        .flat_map(|sample| match *sample {
            [low, high] => (u16::from_le_bytes([low, high]) >> 6)
                .to_le_bytes()
                .to_vec(),
            _ => sample.to_vec(),
        })
        .collect()
}

/// A stream, and its frames as ffmpeg decodes them.
struct Stream {
    name: &'static str,
    record: Vec<u8>,
    units: Vec<Vec<u8>>,
    /// The bytes of each frame, in output order.
    expected: Vec<Vec<u8>>,
}

/// Encodes `cases`, or skips.
fn streams(codec: HwCodec, cases: &[Case]) -> Option<Vec<Stream>> {
    let mut streams = Vec::new();
    for case in cases {
        let name = case.name;
        let Some(stream) = encode(codec, case) else {
            skip(codec, "ffmpeg with libx264 and libx265 is missing");
            return None;
        };
        let mut nals = split_annex_b(&stream);
        let mut expected = software_frames(codec, name, &stream);
        if name == "long-header" {
            lengthen_first_slice_header(&mut nals);
            let changed = software_frames(codec, name, &annex_b(&nals));
            assert!(changed == expected, "the same pictures, by ffmpeg");
            expected = changed;
        }
        let units = access_units(codec, &nals);
        assert_eq!(units.len(), case.frames, "{name}");
        assert_eq!(expected.len() % case.frames, 0, "{name}");
        let expected = expected.chunks(expected.len() / case.frames);
        streams.push(Stream {
            name,
            record: record(codec, &nals),
            units,
            expected: expected.map(<[u8]>::to_vec).collect(),
        });
    }
    Some(streams)
}

/// Sends the packets of `stream` from `first` on without `lost`, and compares every frame that
/// comes out. `positions` is the position in output order of each packet, if it is known.
/// Returns the packet of each frame, and the errors.
fn compare(
    decoder: &mut dyn rawshift_hwdec::HwVideoDecoder,
    stream: &Stream,
    (first, lost): (usize, Option<usize>),
    positions: Option<&[usize]>,
) -> (Vec<usize>, Vec<String>) {
    let mut packets = Vec::new();
    let mut errors = Vec::new();
    let name = stream.name;
    for index in first..=stream.units.len() {
        if Some(index) == lost {
            continue;
        }
        match stream.units.get(index) {
            Some(data) => {
                let sent = decoder.send_packet(&VideoPacket {
                    data,
                    pts: Some(index as i64),
                    dts: None,
                    is_sync: false,
                });
                errors.extend(sent.err().map(|error| format!("packet {index}: {error}")));
            }
            None => decoder.flush().expect("flushes"),
        }
        while let Some(frame) = decoder.receive_frame().expect("receives") {
            let packet = frame.pts().expect("a timestamp") as usize;
            let position = positions.map_or(packets.len(), |positions| positions[packet]);
            let expected = &stream.expected[position];
            let actual = planar(frame.frame());
            assert_eq!(actual.len(), expected.len(), "{name}: the size of a frame");
            let differing = actual.iter().zip(expected).filter(|(a, b)| a != b).count();
            assert_eq!(
                differing,
                0,
                "{name}: bytes of {} that differ in frame {position}, from packet {packet}",
                actual.len()
            );
            packets.push(packet);
        }
    }
    (packets, errors)
}

/// Decodes every stream three times, and compares every sample: whole, after a seek into the
/// middle of it, and with a packet missing.
fn compare_all(codec: HwCodec, streams: &[Stream]) {
    if !available_video_codecs().contains(&codec) {
        return skip(
            codec,
            &format!("no VAAPI driver decodes it ({})", driver_hint()),
        );
    }
    for stream in streams {
        let name = stream.name;
        let config = match codec {
            HwCodec::H264 => VideoConfig::Avcc(&stream.record),
            _ => VideoConfig::Hvcc(&stream.record),
        };
        let mut decoder =
            video_decoder(config).unwrap_or_else(|error| panic!("{name} does not open: {error}"));

        let (packets, errors) = compare(&mut *decoder, stream, (0, None), None);
        assert_eq!(errors, [] as [String; 0], "{name}");
        assert_eq!(packets.len(), stream.units.len(), "{name}: frames");
        let mut positions = vec![0; packets.len()];
        for (position, &packet) in packets.iter().enumerate() {
            positions[packet] = position;
        }

        decoder.reset();
        let half = (stream.units.len() / 2, None);
        let (after_seek, errors) = compare(&mut *decoder, stream, half, Some(&positions));
        assert_eq!(errors, [] as [String; 0], "{name}, after a seek");
        assert!(packets.ends_with(&after_seek), "{name}: a frame vanished");

        // What does not decode is an error. What comes out is right.
        decoder.reset();
        let (with_loss, _) = compare(&mut *decoder, stream, (0, Some(1)), Some(&positions));
        eprintln!(
            "{name}: {} frames are exact, {} after a seek, {} with a packet missing",
            packets.len(),
            after_seek.len(),
            with_loss.len()
        );
    }
}

/// Streams that cover what the parameter buffers hold. A wrong field changes the
/// samples, and every sample is compared.
#[test]
fn h264_streams_match_ffmpegs_software_decoder() {
    let ramp = |count: usize, first: usize, step: usize| {
        let weights = (0..count).map(|i| (first + i * step).to_string());
        weights.collect::<Vec<_>>().join(",")
    };
    // Asymmetric, so that a transposed matrix shows.
    let matrices = format!(
        "keyint=1:cqm4i={}:cqm8i={}",
        ramp(16, 10, 3),
        ramp(64, 8, 2)
    );
    let cases = [
        case("cavlc", 9, "keyint=1:cabac=0:8x8dct=0"),
        case("cabac-slices", 9, "keyint=1:slices=4:8x8dct=0"),
        case("8x8", 9, "keyint=1:chroma-qp-offset=-3"),
        case("jvt-matrices", 9, "keyint=1:cqm=jvt"),
        case("own-matrices", 9, &matrices),
        Case {
            source: "testsrc2=size=130x98:rate=25".to_owned(),
            ..case("crop-and-vui", 9, "keyint=1:fullrange=on:deblock=2,-3")
        },
        case("no-deblocking", 9, "keyint=1:no-deblock=1:qp=40"),
        case("field-macroblocks", 9, "keyint=1:interlaced=1:slices=2"),
        case("constrained-intra", 9, "keyint=1:constrained-intra=1"),
        case("order-counts", 9, "keyint=4:bframes=2:b-adapt=0"),
        case(
            "recovery-points",
            9,
            "keyint=4:open-gop=1:bframes=2:b-adapt=0",
        ),
        case("long-header", 9, "keyint=4:bframes=2:b-adapt=0:cabac=0"),
        // Every picture from here on refers to others.
        case("p-frames", 40, "keyint=16:bframes=0:ref=4"),
        case("baseline", 40, "keyint=16:bframes=0:cabac=0:8x8dct=0:ref=2"),
        case(
            "pyramid",
            40,
            "keyint=16:bframes=7:b-adapt=0:b-pyramid=normal:ref=5",
        ),
        case(
            "pyramid-open-groups",
            40,
            "keyint=16:open-gop=1:bframes=3:b-adapt=0:b-pyramid=strict:ref=4",
        ),
        case(
            "temporal-direct",
            40,
            "keyint=16:bframes=3:b-adapt=0:direct=temporal:ref=3",
        ),
        case(
            "implicit-weights",
            40,
            "keyint=16:bframes=3:b-adapt=0:weightb=1:ref=3",
        ),
        fading(
            "explicit-weights",
            40,
            "keyint=40:bframes=2:weightp=2:ref=3",
        ),
        case(
            "inter-slices",
            40,
            "keyint=16:slices=4:bframes=3:b-adapt=0:ref=3",
        ),
        case(
            "inter-field-macroblocks",
            40,
            "keyint=16:interlaced=1:bframes=3:b-adapt=0:ref=3:slices=2",
        ),
        case("intra-refresh", 40, "keyint=16:intra-refresh=1:ref=2"),
    ];
    // Everything that needs no device comes first, so that a machine without one checks it too.
    if let Some(streams) = streams(HwCodec::H264, &cases) {
        compare_all(HwCodec::H264, &streams);
    }
}

/// Scaling lists in the format of x265, all different and none symmetric, so that a list in
/// the wrong place or order shows. The default ones are symmetric.
fn hevc_matrices() -> String {
    let mut text = String::new();
    let mut list = 0;
    for (size, count) in [("4X4", 16), ("8X8", 64), ("16X16", 64), ("32X32", 64)] {
        for prediction in ["INTRA", "INTER"] {
            for plane in ["LUMA", "CHROMAU", "CHROMAV"] {
                let first = 10 + list;
                list += 1;
                let values = (0..count).map(|i| format!("{},", first + i * 96 / count));
                let name = format!("{prediction}{size}_{plane}");
                text += &format!("{name}\n{}\n", values.collect::<String>());
                if count == 64 && size != "8X8" {
                    text += &format!("{name}_DC\n{},\n", first + 5);
                }
            }
        }
    }
    text
}

#[test]
fn hevc_streams_match_ffmpegs_software_decoder() {
    let matrices = TempFile::new("matrices.txt");
    std::fs::write(&matrices.0, hevc_matrices()).expect("writes");
    let own_matrices = format!("keyint=16:bframes=3:ref=3:scaling-list={}", matrices.path());
    let cases = [
        case("p-frames", 40, "keyint=16:bframes=0:ref=4"),
        case(
            "pyramid",
            40,
            "keyint=16:open-gop=0:bframes=7:b-adapt=0:b-pyramid=1:ref=4",
        ),
        case(
            "open-groups",
            40,
            "keyint=16:open-gop=1:bframes=3:b-adapt=0:ref=3",
        ),
        case(
            "leading-pictures",
            40,
            "keyint=16:open-gop=0:radl=2:bframes=3:b-adapt=0:ref=3",
        ),
        fading(
            "weights",
            40,
            "keyint=40:bframes=3:b-adapt=0:weightp=1:weightb=1:ref=3",
        ),
        case(
            "slices",
            40,
            "keyint=16:slices=3:ctu=16:bframes=3:b-adapt=0:ref=3",
        ),
        case(
            "no-wavefronts",
            40,
            "keyint=16:wpp=0:ctu=32:min-cu-size=16:bframes=3:ref=3",
        ),
        case(
            "no-temporal-vectors",
            40,
            "keyint=16:temporal-mvp=0:sao=0:deblock=2,-3:max-merge=1:ref=3",
        ),
        case(
            "matrices",
            40,
            "keyint=16:scaling-list=default:tskip=1:cbqpoffs=3:crqpoffs=-3:ref=3",
        ),
        case("own-matrices", 40, &own_matrices),
        case(
            "partitions",
            40,
            "keyint=16:rect=1:amp=1:constrained-intra=1:sign-hide=0:ref=3",
        ),
        case("intra-refresh", 40, "keyint=16:intra-refresh=1:ref=2"),
        Case {
            source: "testsrc2=size=130x98:rate=25".to_owned(),
            ..case("crop", 40, "keyint=16:range=full:ref=3")
        },
        Case {
            pixel_format: "yuv420p10le",
            ..case("ten-bits", 40, "keyint=16:bframes=3:ref=3")
        },
    ];
    if let Some(streams) = streams(HwCodec::Hevc, &cases) {
        compare_all(HwCodec::Hevc, &streams);
    }
}

#[test]
fn h264_streams_out_of_scope_do_not_open() {
    if !available_video_codecs().contains(&HwCodec::H264) {
        return skip(
            HwCodec::H264,
            &format!("no VAAPI driver decodes it ({})", driver_hint()),
        );
    }
    for (pixel_format, params) in [
        ("yuv420p10le", "keyint=1"),
        ("yuv422p", "keyint=1"),
        ("yuv444p", "keyint=1"),
        ("yuv420p", "keyint=1:qp=0"),
    ] {
        let case = Case {
            pixel_format,
            ..case("scope", 9, params)
        };
        let Some(stream) = encode(HwCodec::H264, &case) else {
            return skip(HwCodec::H264, "ffmpeg with libx264 is missing");
        };
        let avcc = record(HwCodec::H264, &split_annex_b(&stream));
        match video_decoder(VideoConfig::Avcc(&avcc)) {
            Ok(_) => panic!("{pixel_format} with {params} must not open"),
            Err(error) => assert!(
                matches!(error, rawshift_hwdec::HwDecodeError::Unavailable { .. }),
                "{error}"
            ),
        }
    }
}

#[test]
fn h264_and_av1_are_each_on_one_seam_only() {
    assert!(!rawshift_hwdec::available_codecs().contains(&HwCodec::H264));
    assert!(rawshift_hwdec::decoder(HwCodec::H264).is_none());
    assert!(!available_video_codecs().contains(&HwCodec::Av1));

    // A malformed record does not open, whether or not the driver has the codec.
    assert!(video_decoder(VideoConfig::Avcc(&[1, 100])).is_err());
}
