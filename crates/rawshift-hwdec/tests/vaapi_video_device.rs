//! Device-gated VAAPI sequence-decode tests.
//!
//! Skips gracefully (eprintln + return) when the machine has no render node,
//! libva cannot be dlopen'd, the driver lacks the codec, or ffmpeg is
//! unavailable — CI without a GPU stays green. On a machine with a working
//! driver these exercise the real path: an ffmpeg-generated bitstream through
//! `video_decoder()` to `VideoFrame` pixels.
//!
//! No device has run the H.264 tests yet. On a machine with a GPU and an ffmpeg
//! with libx264, this proves the path or shows where it fails:
//!
//! ```text
//! RAWSHIFT_REQUIRE_VAAPI_H264=1 cargo test -p rawshift-hwdec --features hw \
//!     --test vaapi_video_device -- --nocapture h264
//! ```
//!
//! The variable makes them fail where they would skip.

#![cfg(hwdec_backend = "vaapi")]

mod common;

use common::{build_hvcc_and_payload, ffmpeg, has_render_node, luma_variance, split_annex_b};
use rawshift_hwdec::{HwCodec, VideoConfig, VideoPacket, available_video_codecs, video_decoder};

// ── gating helpers ──────────────────────────────────────────────────────────

/// Open a sequence decoder, or skip when the driver cannot provide one.
macro_rules! decoder_or_skip {
    ($config:expr) => {
        match video_decoder($config) {
            Ok(decoder) => decoder,
            Err(e) => {
                eprintln!(
                    "Skipping VAAPI sequence test: {e} (render node present: {})",
                    has_render_node()
                );
                return;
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
            eprintln!("Skipping: ffmpeg could not produce an HEVC fixture (libx265 missing?)");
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
fn an_inter_access_unit_is_refused_rather_than_decoded_wrongly() {
    // Until the picture buffer lands, a packet that references other pictures
    // must produce a clear error, never a plausible-looking wrong picture.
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

    // NAL type 1 (TRAIL_R) is a non-IRAP coded slice.
    let mut inter = Vec::new();
    let nal = [0x02u8, 0x01, 0xd0, 0x09];
    inter.extend_from_slice(&(nal.len() as u32).to_be_bytes());
    inter.extend_from_slice(&nal);

    let err = decoder
        .send_packet(&VideoPacket {
            data: &inter,
            pts: Some(1),
            dts: Some(1),
            is_sync: false,
        })
        .expect_err("an inter picture must be refused");
    assert!(
        matches!(err, rawshift_hwdec::HwDecodeError::Unavailable { .. })
            && err.to_string().contains("random access"),
        "the error must be a capability gap and say why: {err}"
    );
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

// ── H.264 ───────────────────────────────────────────────────────────────────

/// An avcC with 4-byte prefixes and no parameter sets.
const EMPTY_AVCC: &[u8] = &[1, 100, 0, 11, 0xff, 0xe0, 0];

/// Reports why an H.264 test cannot run. That fails it where
/// `RAWSHIFT_REQUIRE_VAAPI_H264` is set.
fn skip_h264(reason: &str) {
    assert!(
        std::env::var_os("RAWSHIFT_REQUIRE_VAAPI_H264").is_none(),
        "RAWSHIFT_REQUIRE_VAAPI_H264 is set, but {reason}"
    );
    eprintln!("Skipping the VAAPI H.264 test: {reason}");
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

/// Frames of a moving test pattern, encoded by libx264 with `params`, or `None` where ffmpeg
/// cannot.
fn x264(name: &str, size: &str, pixel_format: &str, params: &str) -> Option<Vec<u8>> {
    let file = TempFile::new(&format!("{name}.h264"));
    let source = format!("testsrc2=size={size}:rate=25");
    let encoded = ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        &source,
        "-frames:v",
        "9",
        "-c:v",
        "libx264",
        "-pix_fmt",
        pixel_format,
        "-x264-params",
        &format!("log-level=error:scenecut=0:{params}"),
        "-f",
        "h264",
        file.path(),
    ]);
    if !encoded {
        return None;
    }
    std::fs::read(&file.0).ok()
}

/// The intra frames of `stream` as ffmpeg decodes them in software: planar 4:2:0, one after
/// another.
fn software_intra_frames(name: &str, stream: &[u8]) -> Vec<u8> {
    let (coded, raw) = (
        TempFile::new(&format!("{name}-sw.h264")),
        TempFile::new(&format!("{name}-sw.yuv")),
    );
    std::fs::write(&coded.0, stream).expect("writes");
    let decoded = ffmpeg(&[
        "-f",
        "h264",
        "-i",
        coded.path(),
        "-vf",
        "select=eq(pict_type\\,I)",
        "-fps_mode",
        "passthrough",
        "-f",
        "rawvideo",
        raw.path(),
    ]);
    assert!(decoded, "ffmpeg decodes {name}");
    std::fs::read(&raw.0).expect("reads")
}

/// The configuration record of `nals`, and their access units with 4-byte length prefixes.
/// The parameter sets are in the record only.
fn avcc_and_access_units(nals: &[Vec<u8>]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let of_type = |nal_type: u8| nals.iter().find(|nal| nal[0] & 0x1f == nal_type);
    let (sps, pps) = (of_type(7).expect("an SPS"), of_type(8).expect("a PPS"));
    let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
    avcc.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(sps);
    avcc.push(1);
    avcc.extend_from_slice(&(pps.len() as u16).to_be_bytes());
    avcc.extend_from_slice(pps);

    let mut units: Vec<Vec<u8>> = Vec::new();
    // The last NAL unit was a slice, so another picture can begin.
    let mut has_slice = true;
    for nal in nals {
        let is_slice = matches!(nal[0] & 0x1f, 1 | 5);
        // first_mb_in_slice is 0 if its first bit is set.
        if has_slice && (!is_slice || nal[1] & 0x80 != 0) {
            units.push(Vec::new());
            has_slice = false;
        }
        has_slice |= is_slice;
        if !matches!(nal[0] & 0x1f, 7..=9) {
            let unit = units.last_mut().expect("begun above");
            unit.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            unit.extend_from_slice(nal);
        }
    }
    (avcc, units)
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

/// The planes of an NV12 frame without padding, as planar 4:2:0.
fn planar(frame: &rawshift_hwdec::DecodedFrame) -> Vec<u8> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    assert_eq!(frame.format(), rawshift_hwdec::PixelFormat::Nv12);
    let rows = |plane: usize, width: usize, rows: usize| {
        let plane = &frame.planes()[plane];
        let rows = plane.data.chunks(plane.stride).take(rows);
        rows.flat_map(move |row| &row[..width])
    };
    let chroma = |component: usize| {
        rows(1, width.next_multiple_of(2), height.div_ceil(2))
            .skip(component)
            .step_by(2)
    };
    rows(0, width, height)
        .chain(chroma(0))
        .chain(chroma(1))
        .copied()
        .collect()
}

/// Streams that cover what the parameter buffers hold. A wrong field changes the
/// samples, and every sample is compared.
#[test]
fn h264_random_access_points_match_ffmpegs_software_decoder() {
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
        ("cavlc", "128x96", "keyint=1:cabac=0:8x8dct=0"),
        ("cabac-slices", "128x96", "keyint=1:slices=4:8x8dct=0"),
        ("8x8", "128x96", "keyint=1:chroma-qp-offset=-3"),
        ("jvt-matrices", "128x96", "keyint=1:cqm=jvt"),
        ("own-matrices", "128x96", &matrices),
        (
            "crop-and-vui",
            "130x98",
            "keyint=1:fullrange=on:deblock=2,-3",
        ),
        ("no-deblocking", "128x96", "keyint=1:no-deblock=1:qp=40"),
        (
            "field-macroblocks",
            "128x96",
            "keyint=1:interlaced=1:slices=2",
        ),
        (
            "constrained-intra",
            "128x96",
            "keyint=1:constrained-intra=1",
        ),
        ("order-counts", "128x96", "keyint=4:bframes=2:b-adapt=0"),
        (
            "recovery-points",
            "128x96",
            "keyint=4:open-gop=1:bframes=2:b-adapt=0",
        ),
        (
            "long-header",
            "128x96",
            "keyint=4:bframes=2:b-adapt=0:cabac=0",
        ),
    ];

    // Everything that needs no device first, so that a machine without one checks it too.
    let mut streams = Vec::new();
    for (name, size, params) in cases {
        let Some(stream) = x264(name, size, "yuv420p", params) else {
            return skip_h264("ffmpeg with libx264 is missing");
        };
        let mut nals = split_annex_b(&stream);
        let mut expected = software_intra_frames(name, &stream);
        if name == "long-header" {
            lengthen_first_slice_header(&mut nals);
            let changed = software_intra_frames(name, &annex_b(&nals));
            assert!(changed == expected, "the same picture, by ffmpeg");
            expected = changed;
        }
        let (width, height) = size.split_once('x').expect("a size");
        let size: (u32, u32) = (width.parse().unwrap(), height.parse().unwrap());
        let frame_bytes = (size.0 * size.1 * 3 / 2) as usize;
        assert_eq!(expected.len() % frame_bytes, 0, "{name}");
        let every_frame = !params.starts_with("keyint=4");
        let frames = if every_frame { 9 } else { 3 };
        assert_eq!(expected.len() / frame_bytes, frames, "{name}");
        streams.push((
            name,
            size,
            every_frame,
            avcc_and_access_units(&nals),
            expected,
        ));
    }

    if !available_video_codecs().contains(&HwCodec::H264) {
        let node = has_render_node();
        return skip_h264(&format!(
            "no VAAPI driver decodes it (render node present: {node})"
        ));
    }
    for (name, (width, height), every_frame, (avcc, units), expected) in streams {
        let mut decoder = video_decoder(VideoConfig::Avcc(&avcc))
            .unwrap_or_else(|error| panic!("{name} does not open: {error}"));
        let mut decoded = 0;
        for (index, data) in units.iter().enumerate() {
            let sent = decoder.send_packet(&VideoPacket {
                data,
                pts: Some(index as i64),
                dts: None,
                is_sync: false,
            });
            match sent {
                Ok(()) => {}
                // A frame between two random access points.
                Err(rawshift_hwdec::HwDecodeError::Unavailable { .. }) if !every_frame => {
                    continue;
                }
                Err(error) => panic!("{name}, packet {index}: {error}"),
            }
            let frame = decoder.receive_frame().expect("receives");
            let frame = frame.unwrap_or_else(|| panic!("{name}: no frame for packet {index}"));
            assert_eq!(frame.pts(), Some(index as i64), "{name}");
            let picture = frame.frame();
            assert_eq!((picture.width(), picture.height()), (width, height));
            let actual = planar(picture);
            let expected = &expected[decoded * actual.len()..][..actual.len()];
            let differing = actual.iter().zip(expected).filter(|(a, b)| a != b).count();
            assert_eq!(
                differing,
                0,
                "{name}: samples of {} that differ in frame {decoded}",
                actual.len()
            );
            decoded += 1;
        }
        assert_eq!(decoded * (width * height * 3 / 2) as usize, expected.len());
        eprintln!("{name}: {decoded} frames are exact");
    }
}

#[test]
fn h264_streams_out_of_scope_do_not_open() {
    if !available_video_codecs().contains(&HwCodec::H264) {
        return skip_h264("no VAAPI driver decodes it");
    }
    for (pixel_format, params) in [
        ("yuv420p10le", "keyint=1"),
        ("yuv422p", "keyint=1"),
        ("yuv444p", "keyint=1"),
        ("yuv420p", "keyint=1:qp=0"),
    ] {
        let Some(stream) = x264("scope", "128x96", pixel_format, params) else {
            return skip_h264("ffmpeg with libx264 is missing");
        };
        let (avcc, _) = avcc_and_access_units(&split_annex_b(&stream));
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
