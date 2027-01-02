//! Compares every decoded sample, and the time of every frame, with the output of the
//! `ffmpeg` command line, on files that `ffmpeg` generates.
//!
//! The tests skip on a machine without a supported FFmpeg, or without an `ffmpeg` program
//! that has libx264, libx265, libaom, SVT-AV1, libvpx, and FFmpeg's own two ProRes encoders.
//! `RAWSHIFT_REQUIRE_LIBAV` makes them fail instead, which is how CI runs them.

#![cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]

use std::path::{Path, PathBuf};
use std::process::Command;

use rawshift_video::{
    CicpColor, ColorRange, DecodeLimits, FourCc, FramePixelFormat, MatrixCoefficients, Packet,
    Rotation, SeekMode, SeekTo, TrackId, VideoCodecId, VideoDecoder, VideoError, VideoFile,
    VideoFrame, decode_available,
};

/// Whether to run: `false` skips.
fn available() -> bool {
    let encoders = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
        .unwrap_or_default();
    let missing: Vec<_> = [
        "libx264",
        "libx265",
        "libaom-av1",
        "libsvtav1",
        "libvpx-vp9",
        "prores_aw",
        "prores_ks",
    ]
    .into_iter()
    .filter(|name| !encoders.contains(name))
    .collect();
    let codecs = [
        VideoCodecId::H264,
        VideoCodecId::Hevc,
        VideoCodecId::Av1,
        VideoCodecId::Vp9,
        VideoCodecId::ProRes,
    ];
    let undecodable: Vec<_> = codecs
        .into_iter()
        .filter(|&codec| !decode_available(codec))
        .collect();
    if missing.is_empty() && undecodable.is_empty() {
        return true;
    }
    let message = format!("encoders missing: {missing:?}, decoders missing: {undecodable:?}");
    assert!(
        std::env::var_os("RAWSHIFT_REQUIRE_LIBAV").is_none(),
        "RAWSHIFT_REQUIRE_LIBAV is set, but {message}"
    );
    eprintln!("Skipping FFmpeg video decode test: {message}");
    false
}

/// Runs `ffmpeg` and returns its standard output.
///
/// On a busy machine, SVT-AV1 sometimes waits for itself for ever, and then does not even end
/// when it is asked to. So this kills it after a minute, and tries again.
fn ffmpeg(args: &[&str]) -> Vec<u8> {
    let run = || {
        Command::new("timeout")
            .args(["--signal=KILL", "60", "ffmpeg"])
            .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
            .args(args)
            .output()
            .expect("run ffmpeg")
    };
    // `timeout` ends by the same signal, and so without a code.
    let out = (0..3)
        .map(|_| run())
        .find(|out| !matches!(out.status.code(), None | Some(137)))
        .unwrap_or_else(|| panic!("ffmpeg {args:?} did not end in three attempts"));
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "ffmpeg {args:?} failed: {log}");
    out.stdout
}

/// A file of a test in the build directory.
fn file(name: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ffmpeg_exact");
    std::fs::create_dir_all(&directory).expect("create the test directory");
    directory.join(name)
}

fn text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

/// Encodes a noisy moving pattern to `name`, whose extension picks the container.
fn encode(name: &str, size: &str, frames: u32, args: &[&str]) -> PathBuf {
    let path = file(name);
    let source = format!("testsrc2=size={size}:rate=25,noise=alls=20:all_seed=7:allf=t");
    let count = frames.to_string();
    let input = ["-f", "lavfi", "-i", &source, "-frames:v", &count];
    ffmpeg(&[&input[..], args, &[text(&path)]].concat());
    path
}

/// What `ffmpeg` decodes `path` to: the samples back to back, and the time of each frame
/// in the units of the track.
fn reference(path: &Path) -> (Vec<u8>, Vec<i64>) {
    // Not libaom, which `ffmpeg` could choose.
    let av1 = VideoFile::open(std::fs::File::open(path).unwrap())
        .unwrap()
        .primary_video_track()
        .is_some_and(|track| track.codec == VideoCodecId::Av1);
    let decoder: &[&str] = if av1 { &["-c:v", "libdav1d"] } else { &[] };
    #[rustfmt::skip]
    let input = [
        "-i", text(path), "-map", "0:v:0", "-fps_mode", "passthrough", "-noautoscale",
    ];
    let samples = ffmpeg(&[decoder, &input, &["-f", "rawvideo", "pipe:1"]].concat());
    let timed = [
        "-copyts",
        "-enc_time_base",
        "demux",
        "-f",
        "framecrc",
        "pipe:1",
    ];
    let lines = ffmpeg(&[decoder, &input, &timed].concat());
    let times = String::from_utf8(lines)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| line.split(',').nth(2).unwrap().trim().parse().unwrap())
        .collect();
    (samples, times)
}

fn open(path: &Path) -> (VideoFile, TrackId) {
    let file = VideoFile::open(std::fs::File::open(path).unwrap()).unwrap();
    let track = file.primary_video_track().expect("a video track").id;
    (file, track)
}

fn drain(decoder: &mut dyn VideoDecoder, frames: &mut Vec<VideoFrame>) -> Result<(), VideoError> {
    while let Some(frame) = decoder.receive_frame()? {
        frames.push(frame);
    }
    Ok(())
}

/// The packets of a track from the current position to the end.
fn packets(file: &mut VideoFile, track: TrackId) -> Vec<Packet> {
    std::iter::from_fn(|| file.next_packet().unwrap())
        .filter(|packet| packet.track == track)
        .collect()
}

/// Decodes packets to the end.
fn decode_packets(
    decoder: &mut dyn VideoDecoder,
    packets: &[Packet],
) -> Result<Vec<VideoFrame>, VideoError> {
    let mut frames = Vec::new();
    for packet in packets {
        decoder.send_packet(packet)?;
        drain(decoder, &mut frames)?;
    }
    decoder.flush()?;
    drain(decoder, &mut frames)?;
    Ok(frames)
}

/// Every frame of a file.
fn decode(path: &Path) -> Vec<VideoFrame> {
    let (mut file, track) = open(path);
    let mut decoder = file.decoder(track).unwrap();
    let packets = packets(&mut file, track);
    decode_packets(decoder.as_mut(), &packets).unwrap_or_else(|error| panic!("{path:?}: {error}"))
}

/// A frame as `ffmpeg -f rawvideo` writes it. The planes have no row padding.
fn raw(frame: &VideoFrame) -> Vec<u8> {
    let planes: Vec<_> = frame.planes().iter().map(|p| p.data.as_slice()).collect();
    planes.concat()
}

fn times(frames: &[VideoFrame]) -> Vec<i64> {
    frames.iter().map(|frame| frame.pts().unwrap()).collect()
}

/// Compares the frames that are shown with the command line. `ffmpeg` drops the ones an
/// edit list places before the start.
fn assert_exact(path: &Path, frames: &[VideoFrame]) {
    let shown = frames.iter().position(|frame| frame.pts() >= Some(0));
    let frames = &frames[shown.expect("a frame that is shown")..];
    let (samples, mut expected_times) = reference(path);
    let decoded: Vec<u8> = frames.iter().flat_map(raw).collect();
    assert!(decoded == samples, "{path:?}: samples differ");
    // An AVI file, and an MXF file by `ffmpeg`, do not say when a frame is shown. For H.264 and
    // HEVC, the command line then guesses from the times of the packets. That is late by the
    // number of frames that the decoder holds back, or gives some frames the same time. These
    // files have a frame in every tick, so there is only one right answer.
    let codec = open(path).0.primary_video_track().unwrap().codec;
    let extension = path.extension().unwrap();
    if codec != VideoCodecId::ProRes && (extension == "avi" || extension == "mxf") {
        let right: Vec<_> = (0..expected_times.len() as i64).collect();
        if expected_times.is_sorted_by(|a, b| a < b) {
            let late = expected_times[0];
            assert!((0..=4).contains(&late), "{path:?}: {expected_times:?}");
            expected_times.iter_mut().for_each(|time| *time -= late);
            assert_eq!(expected_times, right, "{path:?}");
        }
        expected_times = right;
    }
    assert_eq!(times(frames), expected_times, "{path:?}");
    assert!(times(frames).is_sorted_by(|a, b| a < b), "{path:?}");
    let order: Vec<i32> = frames.iter().map(VideoFrame::poc).collect();
    assert!(order.is_sorted_by(|a, b| a < b), "{path:?}");
}

/// The four formats, with their name for `ffmpeg`.
const FORMATS: [(&str, FramePixelFormat, u8); 4] = [
    ("yuv420p", FramePixelFormat::I420, 8),
    ("yuv420p10le", FramePixelFormat::I010, 10),
    ("yuv422p", FramePixelFormat::I422, 8),
    ("yuv422p10le", FramePixelFormat::I210, 10),
];

/// Encodes 30 frames in every format with each of `kinds`, a name and the encoder's
/// arguments, and compares each file.
fn compare_all(codec: &str, extension: &str, kinds: &[(&str, &[&str])]) {
    for (pix_fmt, format, bit_depth) in FORMATS {
        for (kind, args) in kinds {
            let name = format!("{codec}_{pix_fmt}_{kind}.{extension}");
            // Not a whole number of blocks, so the stream crops the picture.
            let path = encode(
                &name,
                "130x100",
                30,
                &[&["-pix_fmt", pix_fmt][..], args].concat(),
            );
            let frames = decode(&path);
            assert_eq!(frames.len(), 30, "{name}");
            for frame in &frames {
                assert_eq!((frame.width(), frame.height()), (130, 100), "{name}");
                assert_eq!((frame.format(), frame.bit_depth()), (format, bit_depth));
            }
            assert_exact(&path, &frames);
        }
    }
}

const X264: [&str; 4] = ["-c:v", "libx264", "-preset", "veryfast"];
const X265: [&str; 4] = ["-c:v", "libx265", "-preset", "ultrafast"];

/// Arguments for x264 or x265 with their own parameters.
fn x26x<'a>(encoder: &[&'a str; 4], params: &'a str) -> Vec<&'a str> {
    let option = if encoder[1] == "libx264" {
        "-x264-params"
    } else {
        "-x265-params"
    };
    [&encoder[..], &[option, params]].concat()
}

const HEVC_INTRA: &str = "log-level=error:keyint=1";
const HEVC_CLOSED: &str = "log-level=error:repeat-headers=1:keyint=8:min-keyint=8:scenecut=0:open-gop=0:bframes=3:b-adapt=0:ref=3";
const HEVC_OPEN: &str =
    "log-level=error:keyint=8:min-keyint=8:scenecut=0:open-gop=1:bframes=3:b-adapt=0:ref=3";
const H264_INTRA: &str = "keyint=1";
const H264_CLOSED: &str = "keyint=8:min-keyint=8:scenecut=0:bframes=3:b-adapt=0:b-pyramid=normal";
const H264_OPEN: &str =
    "keyint=8:min-keyint=8:scenecut=0:open-gop=1:bframes=3:b-adapt=0:b-pyramid=normal";

#[test]
fn hevc_matches_the_command_line() {
    if !available() {
        return;
    }
    let kinds = [
        ("intra", x26x(&X265, HEVC_INTRA)),
        ("closed", x26x(&X265, HEVC_CLOSED)),
        ("open", x26x(&X265, HEVC_OPEN)),
    ];
    let kinds = kinds.each_ref().map(|(name, args)| (*name, &args[..]));
    compare_all("hevc", "mp4", &kinds);
    compare_all("hevc", "mkv", &kinds[1..]);
}

#[test]
fn h264_matches_the_command_line() {
    if !available() {
        return;
    }
    let interlaced = "keyint=8:bframes=3:interlaced=1";
    let kinds = [
        ("intra", x26x(&X264, H264_INTRA)),
        ("interlaced", x26x(&X264, interlaced)),
        ("closed", x26x(&X264, H264_CLOSED)),
        ("open", x26x(&X264, H264_OPEN)),
    ];
    let kinds = kinds.each_ref().map(|(name, args)| (*name, &args[..]));
    compare_all("h264", "mp4", &kinds);
    compare_all("h264", "mov", &kinds[2..3]);
    compare_all("h264", "mkv", &kinds[2..]);
}

const X264_FORWARD: &str = "keyint=8:min-keyint=8:scenecut=0:bframes=0";
/// Two leading pictures after each IDR picture, which only refer to it.
const HEVC_LEADING: &str =
    "log-level=error:keyint=8:min-keyint=8:scenecut=0:open-gop=0:radl=2:bframes=3:b-adapt=0";
/// `ffmpeg` writes HEVC into AVI without a code, unless it is told one.
const HEVC_IN_AVI: [&str; 2] = ["-tag:v", "HEVC"];

/// AVI and MXF store start codes, no configuration record, and not when a frame is shown.
#[test]
fn h264_in_avi_and_mxf_matches_the_command_line() {
    if !available() {
        return;
    }
    let kinds = [
        ("intra", x26x(&X264, H264_INTRA)),
        ("forward", x26x(&X264, X264_FORWARD)),
        (
            "interlaced",
            x26x(&X264, "keyint=8:bframes=3:open-gop=1:interlaced=1"),
        ),
        ("closed", x26x(&X264, H264_CLOSED)),
        ("open", x26x(&X264, H264_OPEN)),
        // One slice for each thread, and units that only separate the frames.
        (
            "sliced",
            x26x(&X264, "keyint=8:slices=3:aud=1:repeat-headers=1"),
        ),
    ];
    let kinds = kinds.each_ref().map(|(name, args)| (*name, &args[..]));
    for extension in ["avi", "mxf"] {
        compare_all("h264", extension, &kinds);
    }
}

#[test]
fn hevc_in_avi_matches_the_command_line() {
    if !available() {
        return;
    }
    let kinds = [
        ("intra", HEVC_INTRA),
        ("closed", HEVC_CLOSED),
        ("open", HEVC_OPEN),
        ("leading", HEVC_LEADING),
    ]
    .map(|(name, params)| (name, [&x26x(&X265, params)[..], &HEVC_IN_AVI].concat()));
    let kinds = kinds.each_ref().map(|(name, args)| (*name, &args[..]));
    compare_all("hevc", "avi", &kinds);
}

/// The intra profile of broadcast cameras, at the size it has, with two fields and with one
/// frame.
#[test]
fn avc_intra_in_mxf_matches_the_command_line() {
    if !available() {
        return;
    }
    for (kind, params) in [
        ("progressive", "avcintra-class=100"),
        ("interlaced", "avcintra-class=100:interlaced=1:tff=1"),
    ] {
        let args = [&["-pix_fmt", "yuv422p10le"], &x26x(&X264, params)[..]].concat();
        let path = encode(&format!("avc_intra_{kind}.mxf"), "1920x1080", 4, &args);
        let frames = decode(&path);
        assert_eq!(frames.len(), 4, "{kind}");
        assert_eq!(frames[0].format(), FramePixelFormat::I210, "{kind}");
        assert_exact(&path, &frames);
    }
}

/// `ffmpeg` cannot write HEVC into MXF. So this takes the header of an H.264 file, gives it the
/// labels of HEVC, and puts the frames of a Matroska file behind it, with start codes.
fn hevc_in_mxf(name: &str, params: &str) -> (PathBuf, PathBuf) {
    let coded = format!("{params}:repeat-headers=1");
    let format = ["-pix_fmt", "yuv420p"];
    let args = [&format, &x26x(&X265, &coded)[..]].concat();
    let source = encode(&format!("{name}.mkv"), "128x64", 30, &args);
    let args = [&format, &x26x(&X264, X264_FORWARD)[..]].concat();
    let frame = encode(&format!("{name}_h264.mxf"), "128x64", 30, &args);
    let path = patched(&frame, &format!("{name}.mxf"), |bytes| {
        let all = |bytes: &[u8], what: &[u8]| -> Vec<usize> {
            let places = 0..bytes.len() - what.len();
            places.filter(|&at| bytes[at..].starts_with(what)).collect()
        };
        // Everything before the first frame, which starts with a system item.
        let system = [6, 0xe, 0x2b, 0x34, 2, 5, 1, 1, 0xd, 1, 3, 1, 4, 1, 1, 0];
        let first = all(bytes, &system)[0];
        bytes.truncate(first);
        // The label of the container ends in its kind, and that of the coding in the profile.
        let kinds = all(bytes, &[0xd, 1, 3, 1, 2, 0x10, 0x60, 1]);
        let codings = all(bytes, &[4, 1, 2, 2, 1, 0x31]);
        assert!(!kinds.is_empty() && !codings.is_empty());
        kinds.iter().for_each(|at| bytes[at + 5] = 0x20);
        codings.iter().for_each(|at| bytes[at + 5] = 0x41);
        // No partition says where the end of the file is, which has moved.
        for at in all(bytes, &[6, 0xe, 0x2b, 0x34, 2, 5, 1, 1, 0xd, 1, 2, 1, 1]) {
            if matches!(bytes[at + 13], 2 | 3) {
                assert_eq!(bytes[at + 16], 0x83);
                bytes[at + 20 + 24..][..8].fill(0);
            }
        }
        let (mut opened, track) = open(&source);
        for packet in packets(&mut opened, track) {
            let mut data = with_start_codes(&packet.data);
            bytes.extend([6, 0xe, 0x2b, 0x34, 1, 2, 1, 1, 0xd, 1, 3, 1, 0x15, 1, 5, 0]);
            bytes.push(0x84);
            bytes.extend((data.len() as u32).to_be_bytes());
            bytes.append(&mut data);
        }
    });
    (path, source)
}

/// The units of a packet, which have a length of four bytes, as a broadcast has them: the first
/// start code is a byte longer than the rest.
fn with_start_codes(mut data: &[u8]) -> Vec<u8> {
    let mut out = vec![0];
    while let Some((length, rest)) = data.split_first_chunk() {
        let (unit, rest) = rest.split_at(u32::from_be_bytes(*length) as usize);
        out.extend([0, 0, 1]);
        out.extend(unit);
        data = rest;
    }
    out
}

#[test]
fn hevc_in_mxf_matches_the_same_stream_in_matroska() {
    if !available() {
        return;
    }
    for (kind, params) in [("closed", HEVC_CLOSED), ("open", HEVC_OPEN)] {
        let (path, source) = hevc_in_mxf(&format!("hevc_in_mxf_{kind}"), params);
        let expected = decode(&source);
        assert_exact(&source, &expected);
        let frames = decode(&path);
        assert!(times(&frames).into_iter().eq(0..30), "{kind}");
        assert!(frames.iter().map(raw).eq(expected.iter().map(raw)));
        // Without an index, a seek goes to the first frame.
        let (mut file, track) = open(&path);
        let at = SeekTo::Timestamp(20);
        assert_eq!(file.seek(track, at, SeekMode::Precise).unwrap(), 0);
        assert!(raw(&file.thumbnail().unwrap().unwrap()) == raw(&expected[0]));
    }
}

/// A seek has to pass over the intra pictures that the index marks and that are no start, and
/// over an open group's leading pictures.
#[test]
fn seeking_works_in_avi_and_mxf() {
    if !available() {
        return;
    }
    for (kind, args) in [
        ("h264_forward", x26x(&X264, X264_FORWARD)),
        ("h264_closed", x26x(&X264, H264_CLOSED)),
        ("h264_open", x26x(&X264, H264_OPEN)),
        (
            "h264_interlaced",
            x26x(&X264, &format!("{H264_OPEN}:interlaced=1")),
        ),
        ("hevc_closed", x26x(&X265, HEVC_CLOSED)),
        ("hevc_open", x26x(&X265, HEVC_OPEN)),
        ("hevc_leading", x26x(&X265, HEVC_LEADING)),
    ] {
        let is_hevc = kind.starts_with("hevc");
        for extension in if is_hevc {
            &["avi"][..]
        } else {
            &["avi", "mxf"]
        } {
            let tag = if is_hevc { &HEVC_IN_AVI[..] } else { &[] };
            let args = [&["-pix_fmt", "yuv420p"], &args[..], tag].concat();
            let path = encode(&format!("seek_{kind}.{extension}"), "128x64", 30, &args);
            assert_eq!(seek_to_every_frame(&path), [0, 8, 16, 24], "{path:?}");
        }
    }
    for extension in ["avi", "mxf"] {
        for (kind, args, starts) in [
            ("scenes", X264.to_vec(), &[0][..]),
            (
                "refresh",
                x26x(&X264, "intra-refresh=1:keyint=20"),
                &[0, 12],
            ),
        ] {
            let path = encode_scenes(&format!("decoy_{kind}.{extension}"), &args);
            assert_eq!(seek_to_every_frame(&path), starts, "{path:?}");
        }
    }
}

/// The time and the size of every video packet in a file, by `ffprobe`.
fn probe_packets(path: &Path) -> Vec<(i64, usize)> {
    let out = Command::new("ffprobe")
        .args(["-loglevel", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "packet=pts,size", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(out.status.success(), "ffprobe {path:?} failed");
    let lines = String::from_utf8(out.stdout).unwrap();
    let packets = lines.lines().map(|line| {
        let mut values = line.split(',');
        let mut next = || values.next().unwrap();
        (next().parse().unwrap(), next().parse().unwrap())
    });
    packets.collect()
}

/// `ffmpeg` writes the index of an OP-Atom file in one piece, and the 16-bit length of its
/// entries wraps from 4,369 frames on.
#[test]
fn long_op_atom_files_are_read_whole() {
    if !available() {
        return;
    }
    const PRORES: [&str; 6] = [
        "-c:v",
        "prores_ks",
        "-profile:v",
        "0",
        "-pix_fmt",
        "yuv422p10le",
    ];
    const GROUPS: &str = "keyint=100:min-keyint=100:scenecut=0:bframes=2:b-adapt=0";
    let h264 = |params| [&["-pix_fmt", "yuv420p"], &x26x(&X264, params)[..]].concat();
    for (kind, args, counts, group) in [
        (
            "prores",
            PRORES.to_vec(),
            &[4_368, 4_369, 4_400, 6_500][..],
            1,
        ),
        ("h264_intra", h264(H264_INTRA), &[4_369, 4_400], 1),
        ("h264_groups", h264(GROUPS), &[4_369, 4_400], 100),
    ] {
        let args = [&args[..], &["-f", "mxf_opatom"]].concat();
        let most = *counts.last().unwrap();
        let longest = encode(&format!("long_{kind}_{most}.mxf"), "64x64", most, &args);
        for &frames in counts {
            let name = format!("long_{kind}_{frames}.mxf");
            let path = file(&name);
            // Much faster than encoding each.
            if frames != most {
                let count = frames.to_string();
                #[rustfmt::skip]
                ffmpeg(&[
                    "-i", text(&longest), "-c", "copy", "-frames:v", &count,
                    "-f", "mxf_opatom", text(&path),
                ]);
            }
            let (mut file, track) = open(&path);
            let all = packets(&mut file, track);
            assert_eq!(all.len(), frames as usize, "{name}");
            let probed = probe_packets(&path);
            assert_eq!(probed.len(), all.len(), "{name}");
            for (packet, (time, size)) in all.iter().zip(probed) {
                // `ffprobe` counts frames as they are stored, also where they are moved.
                assert!(group > 1 || packet.pts == Some(time), "{name}, at {time}");
                // H.264 changes its start codes to lengths.
                let same = kind != "prores" || packet.data.len() == size;
                assert!(same, "{name}, at {time}");
            }
            // One frame in every tick, each at its own.
            let mut shown: Vec<_> = all.iter().map(|packet| packet.pts.unwrap()).collect();
            assert_eq!(shown.is_sorted(), group == 1, "{name}");
            shown.sort_unstable();
            assert!(shown.into_iter().eq(0..frames.into()), "{name}");
            for (at, packet) in all.iter().enumerate() {
                assert_eq!(packet.is_keyframe, at % group == 0, "{name}, packet {at}");
            }

            // The last frame, and the ones around the ends that a wrapped length gives.
            for target in [i64::from(frames) - 1, 4_367, 2_130, 30, 0] {
                let to = SeekTo::Timestamp(target);
                let landed = file.seek(track, to, SeekMode::Precise).unwrap();
                let group = group as i64;
                assert_eq!(landed, target / group * group, "{name}, seek to {target}");
                let next = file.next_packet().unwrap().unwrap();
                assert!(next == all[landed as usize], "{name}, seek to {target}");
            }

            if frames != most {
                continue;
            }
            // The pictures at the end are the right ones.
            let start = file
                .seek(track, SeekTo::Timestamp(i64::MAX), SeekMode::Precise)
                .unwrap();
            let left = packets(&mut file, track);
            let mut decoder = file.decoder(track).unwrap();
            let decoded = decode_packets(decoder.as_mut(), &left).unwrap();
            assert!(
                times(&decoded).into_iter().eq(start..frames.into()),
                "{name}"
            );
            let filter = format!("select=gte(n\\,{start})");
            #[rustfmt::skip]
            let expected = ffmpeg(&[
                "-i", text(&path), "-vf", &filter, "-fps_mode", "passthrough",
                "-f", "rawvideo", "pipe:1",
            ]);
            let decoded: Vec<_> = decoded.iter().map(raw).collect();
            assert!(decoded.concat() == expected, "{name}");
        }
    }
}

/// Parameter sets that change in the middle stay in the packets, where the decoder finds them.
#[test]
fn parameter_sets_can_change_in_avi() {
    if !available() {
        return;
    }
    let mut stream = Vec::new();
    for (index, params) in [
        "open-gop=1:keyint=8:bframes=3",
        "open-gop=1:keyint=8:bframes=0:ref=5:weightp=0:cabac=0",
        "open-gop=1:keyint=8:bff=1:ref=2:bframes=5",
    ]
    .iter()
    .enumerate()
    {
        let args = [&["-pix_fmt", "yuv420p"], &x26x(&X264, params)[..]].concat();
        let part = encode(&format!("changing_{index}.h264"), "128x64", 20, &args);
        stream.extend(std::fs::read(part).unwrap());
    }
    let joined = file("changing.h264");
    std::fs::write(&joined, stream).unwrap();
    let path = file("changing.avi");
    ffmpeg(&["-r", "25", "-i", text(&joined), "-c", "copy", text(&path)]);
    let frames = decode(&path);
    assert_eq!(frames.len(), 60);
    assert!(seek_to_every_frame(&path).len() >= 6);
}

#[rustfmt::skip]
const VP9: [&str; 12] = [
    "-c:v", "libvpx-vp9", "-g", "10", "-b:v", "300k",
    "-cpu-used", "8", "-auto-alt-ref", "1", "-lag-in-frames", "16",
];
#[rustfmt::skip]
const AV1: [&str; 12] = [
    "-c:v", "libaom-av1", "-g", "10", "-b:v", "300k",
    "-cpu-used", "8", "-usage", "good", "-lag-in-frames", "16",
];

#[test]
fn vp9_matches_the_command_line() {
    if !available() {
        return;
    }
    for extension in ["webm", "mp4"] {
        compare_all("vp9", extension, &[("inter", &VP9)]);
    }
}

#[test]
fn av1_matches_the_command_line() {
    if !available() {
        return;
    }
    for extension in ["webm", "mp4"] {
        compare_all("av1", extension, &[("inter", &AV1)]);
    }
}

/// Encodes two scenes, of 12 and of 38 frames, like [`encode`].
fn encode_scenes(name: &str, args: &[&str]) -> PathBuf {
    let path = file(name);
    let source = "testsrc2=size=128x64:rate=25:duration=0.48[a];\
        rgbtestsrc=size=128x64:rate=25:duration=1.52,format=yuv420p,rotate=n/40[b];\
        [a][b]concat,noise=alls=20:all_seed=7:allf=t[out0]";
    let input = ["-f", "lavfi", "-i", source, "-pix_fmt", "yuv420p"];
    ffmpeg(&[&input[..], args, &[text(&path)]].concat());
    path
}

/// The type of every picture, in the order they are shown.
fn picture_types(path: &Path) -> String {
    let out = Command::new("ffprobe")
        .args(["-loglevel", "error", "-select_streams", "v:0"])
        .args(["-show_entries", "frame=pict_type", "-of", "csv=p=0"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(out.status.success(), "ffprobe {path:?} failed");
    let types = String::from_utf8(out.stdout).unwrap();
    types.chars().filter(char::is_ascii_alphabetic).collect()
}

/// Files of every codec with keyframes that are eight or ten frames apart.
fn seekable(prefix: &str) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for extension in ["mp4", "mkv"] {
        for (kind, args) in [
            ("hevc_closed", x26x(&X265, HEVC_CLOSED)),
            ("hevc_open", x26x(&X265, HEVC_OPEN)),
            ("h264_closed", x26x(&X264, H264_CLOSED)),
            ("h264_open", x26x(&X264, H264_OPEN)),
            ("vp9", VP9.to_vec()),
            ("av1", AV1.to_vec()),
        ] {
            let name = format!("{prefix}_{kind}.{extension}");
            let args = [&["-pix_fmt", "yuv420p"], &args[..]].concat();
            files.push(encode(&name, "128x64", 30, &args));
        }
    }
    files
}

/// Seeks to every frame, the last one first, and decodes on from there. Each time that has
/// to give what decoding from the start does.
/// Returns the frames that seeks landed on, in the order they are shown.
fn seek_to_every_frame(path: &Path) -> Vec<usize> {
    let expected = decode(path);
    assert_exact(path, &expected);
    let shown = times(&expected);
    let expected: Vec<_> = expected.iter().map(raw).collect();
    let (mut file, track) = open(path);
    let mut decoder = file.decoder(track).unwrap();
    // Leaves the decoder in the middle of the stream.
    for packet in &packets(&mut file, track)[..13] {
        decoder.send_packet(packet).unwrap();
    }
    let mut landings = Vec::new();
    for (index, &target) in shown.iter().enumerate().rev() {
        let at = SeekTo::Timestamp(target);
        let landed = file.seek(track, at, SeekMode::Precise).unwrap();
        let start = shown.iter().position(|&time| time == landed);
        let start = start.unwrap_or_else(|| panic!("{path:?}: no frame at {landed}"));
        assert!(start <= index, "{path:?}: {target} landed on {landed}");
        landings.push(start);
        decoder.reset();
        let packets = packets(&mut file, track);
        assert!(packets[0].is_keyframe, "{path:?} at {target}");
        let frames = decode_packets(decoder.as_mut(), &packets)
            .unwrap_or_else(|error| panic!("{path:?} at {target}: {error}"));
        // From the keyframe on, and nothing before it.
        assert_eq!(times(&frames), shown[start..], "{path:?} at {target}");
        let same = frames.iter().map(raw).eq(expected[start..].iter().cloned());
        assert!(same, "{path:?}: frames after {target} differ");

        file.seek(track, at, SeekMode::Precise).unwrap();
        let thumbnail = file.thumbnail().unwrap().expect("a keyframe");
        assert!(raw(&thumbnail) == expected[start], "{path:?}");
    }
    landings.reverse();
    landings.dedup();
    landings
}

/// Seeking to any frame and decoding on from there gives what decoding from the start does,
/// whether it is a keyframe or not.
#[test]
fn seeking_reaches_every_frame() {
    if !available() {
        return;
    }
    for path in seekable("seek") {
        let landings = seek_to_every_frame(&path);
        // Every eight or ten frames, at open groups of pictures too.
        let far = landings.windows(2).any(|pair| pair[1] - pair[0] > 10);
        assert!(landings.len() >= 3 && !far, "{path:?}: {landings:?}");
    }
}

/// The same for pictures that look like a start and are none: decoding that starts there
/// gives wrong frames, or no frame for a while.
#[test]
fn seeking_passes_over_pictures_that_only_look_like_a_start() {
    if !available() {
        return;
    }
    let interlaced = format!("{H264_OPEN}:interlaced=1");
    let svt = |params| {
        #[rustfmt::skip]
        let args = vec!["-c:v", "libsvtav1", "-preset", "10", "-svtav1-params", params];
        args
    };
    for extension in ["mp4", "mkv"] {
        // Which frames a seek has to land on, and an intra picture or the like among the
        // others: its place, and its letter.
        for (kind, args, starts, decoy) in [
            // x264 inserts an intra picture at a cut that is close to the last keyframe, and
            // later pictures refer past it.
            ("h264_scenes", X264.to_vec(), vec![0], Some((12, 'I'))),
            (
                "h264_scenes_open",
                x26x(&X264, "open-gop=1"),
                vec![0],
                Some((12, 'I')),
            ),
            // A recovery point there is complete at once, at the cut in frame 12, but the
            // next, in frame 32, says that the picture is complete some frames later.
            (
                "h264_refresh",
                x26x(&X264, "intra-refresh=1:keyint=20"),
                vec![0, 12],
                None,
            ),
            (
                "h264_refresh_in_order",
                x26x(&X264, "intra-refresh=1:keyint=20:bframes=0:scenecut=0"),
                vec![0],
                None,
            ),
            (
                "h264_interlaced_open",
                x26x(&X264, &interlaced),
                vec![0, 8, 16, 24, 32, 40, 48],
                None,
            ),
            ("hevc_scenes", X265.to_vec(), vec![0], None),
            (
                "hevc_refresh",
                x26x(&X265, "log-level=error:intra-refresh=1:keyint=20"),
                vec![0],
                None,
            ),
            // Leading pictures that can be decoded, after an IDR picture.
            (
                "hevc_radl",
                x26x(
                    &X265,
                    "log-level=error:keyint=10:min-keyint=10:scenecut=0:open-gop=0:radl=2:bframes=3:b-adapt=0",
                ),
                vec![0, 10, 20, 30, 40],
                None,
            ),
            // Intra-only frames, which are SVT-AV1's open groups, and switch frames.
            (
                "av1_intra_only",
                svt("irefresh-type=1:keyint=8:lp=1"),
                vec![0],
                Some((8, 'I')),
            ),
            (
                "av1_switch",
                svt("sframe-dist=8:sframe-mode=1:pred-struct=1:lp=1"),
                vec![0],
                Some((8, 'p')),
            ),
        ] {
            let path = encode_scenes(&format!("decoy_{kind}.{extension}"), &args);
            let types = picture_types(&path);
            assert_eq!(types.len(), 50, "{path:?}");
            if let Some((at, letter)) = decoy {
                assert_eq!(types.chars().nth(at), Some(letter), "{path:?}: {types}");
            }
            assert_eq!(seek_to_every_frame(&path), starts, "{path:?}: {types}");
        }
    }
}

/// Encodes 100 frames of a zoom, which has long groups of B pictures, or of it between two
/// cuts to other scenes.
fn encode_motion(name: &str, cuts: bool, args: &[&str]) -> PathBuf {
    let path = file(name);
    let source = if cuts {
        "testsrc2=size=128x64:rate=25:duration=1.24[a];\
            mandelbrot=size=128x64:rate=25,trim=duration=1.76[b];\
            rgbtestsrc=size=128x64:rate=25:duration=1,rotate=n/40[c];\
            [a]format=yuv420p,setsar=1[d];[b]format=yuv420p,setsar=1[e];\
            [c]format=yuv420p,setsar=1[f];[d][e][f]concat=n=3[out0]"
    } else {
        "mandelbrot=size=128x64:rate=25"
    };
    let input = ["-f", "lavfi", "-i", source, "-frames:v", "100"];
    let format = ["-pix_fmt", "yuv420p"];
    ffmpeg(&[&input[..], &format, args, &[text(&path)]].concat());
    path
}

/// The default presets of x264 and x265, with the keyframe interval of a Blu-ray or a
/// broadcast.
const X264_DEFAULT: [&str; 2] = ["-c:v", "libx264"];
const X265_DEFAULT: [&str; 2] = ["-c:v", "libx265"];
const DEFAULT_OPEN: &str = "open-gop=1:keyint=25";

/// The settings that a file from another program is likely to have: B pictures that are
/// referred to, weighted prediction, and several reference pictures, which are defaults, and
/// others on top.
#[test]
fn seeking_works_with_default_encoder_settings() {
    if !available() {
        return;
    }
    let x264 = [
        ("open", "open-gop=1:keyint=25"),
        ("closed", "keyint=25"),
        ("no_pyramid", "open-gop=1:keyint=25:b-pyramid=none"),
        ("strict", "open-gop=1:keyint=25:b-pyramid=strict"),
        (
            "bluray",
            "open-gop=1:keyint=25:bluray-compat=1:slices=4:level=41:vbv-maxrate=2000:vbv-bufsize=2000",
        ),
        ("references", "open-gop=1:keyint=25:ref=16:bframes=8"),
        ("short", "open-gop=1:keyint=6:min-keyint=1:ref=8"),
        ("cavlc", "open-gop=1:keyint=25:cabac=0:slices=3"),
        ("interlaced", "open-gop=1:keyint=25:tff=1"),
        ("forward", "open-gop=1:keyint=25:bframes=0"),
        // The default interval, longer than the file.
        ("long", "open-gop=1"),
    ];
    let x265 = [
        ("open", "log-level=error:keyint=25"),
        ("closed", "log-level=error:keyint=25:open-gop=0"),
        (
            "references",
            "log-level=error:keyint=25:ref=6:bframes=8:weightb=1",
        ),
    ];
    let encoders = [
        (&X264_DEFAULT, "-x264-params", &x264[..]),
        (&X265_DEFAULT, "-x265-params", &x265[..]),
    ];
    let check = |name: &str, args: &[&str], cuts, params: &str| {
        let path = encode_motion(name, cuts, args);
        let landings = seek_to_every_frame(&path);
        let gaps = landings.windows(2).map(|pair| pair[1] - pair[0]);
        let expected = if params.contains("keyint") { 4 } else { 1 };
        assert!(landings.len() >= expected, "{path:?}: {landings:?}");
        // Not every intra picture at a cut is a point to start on.
        assert!(gaps.max().unwrap_or(0) <= 50, "{path:?}: {landings:?}");
    };
    // A hundred seeks in each of 56 files take a while.
    std::thread::scope(|scope| {
        for (encoder, option, settings) in encoders {
            for (source, cuts) in [("zoom", false), ("cuts", true)] {
                scope.spawn(move || {
                    for (kind, params) in settings {
                        for extension in ["mp4", "mkv"] {
                            let name =
                                format!("default_{}_{kind}_{source}.{extension}", encoder[1]);
                            let args = [&encoder[..], &[option, params]].concat();
                            check(&name, &args, cuts, params);
                        }
                    }
                });
            }
        }
    });
}

/// Like [`assert_exact`], for a file whose times go back where two parts meet.
fn assert_same_as_command_line(path: &Path) -> Vec<VideoFrame> {
    let frames = decode(path);
    let (samples, expected_times) = reference(path);
    let shown: Vec<_> = frames.iter().filter(|f| f.pts() >= Some(0)).collect();
    let decoded: Vec<u8> = shown.iter().flat_map(|frame| raw(frame)).collect();
    assert_eq!(shown.len(), expected_times.len(), "{path:?}");
    assert!(decoded == samples, "{path:?}: samples differ");
    frames
}

/// Whether an H.264 packet, whose units have a length of four bytes, is an IDR picture.
fn has_idr_slice(mut data: &[u8]) -> bool {
    while let Some((length, rest)) = data.split_first_chunk() {
        let (unit, rest) = rest.split_at(u32::from_be_bytes(*length) as usize);
        if unit[0] & 0x1f == 5 {
            return true;
        }
        data = rest;
    }
    false
}

/// A file cut by copying the packets from a recovery point on, and such files joined again.
/// Where a part starts, the stream names pictures that are not in the file, or belong to
/// the part before.
#[test]
fn files_cut_and_joined_at_a_recovery_point_decode() {
    if !available() {
        return;
    }
    for (kind, params) in [
        ("open", DEFAULT_OPEN),
        ("bluray", "open-gop=1:keyint=25:bluray-compat=1"),
        ("interlaced", "open-gop=1:keyint=25:tff=1"),
    ] {
        let args = [&X264_DEFAULT[..], &["-x264-params", params]].concat();
        let name = |part: &str, extension: &str| format!("cut_{kind}_{part}.{extension}");
        let mut parts = Vec::new();
        // The packets of each part, for how many there are and which are shown first.
        let mut stored = Vec::new();
        let mut expected = Vec::new();
        for extension in ["mkv", "mp4"] {
            let whole = encode_motion(&name("whole", extension), false, &args);
            expected = decode(&whole).iter().map(raw).collect();
            parts = vec![whole.clone()];
            let (mut opened, track) = open(&whole);
            stored = vec![packets(&mut opened, track)];
            // From frame 50 and 75 on.
            for (index, from) in [(50, "2"), (75, "3")] {
                let cut = file(&name(from, extension));
                ffmpeg(&["-ss", from, "-i", text(&whole), "-c", "copy", text(&cut)]);
                let (mut opened, track) = open(&cut);
                let of_cut = packets(&mut opened, track);
                let first = &of_cut[0];
                assert!(first.is_keyframe && !has_idr_slice(&first.data));

                let frames = assert_same_as_command_line(&cut);
                let decoded: Vec<_> = frames.iter().map(raw).collect();
                assert!(decoded.ends_with(&expected[index..]), "{cut:?}");
                parts.push(cut);
                stored.push(of_cut);
            }
        }
        // Of the MP4 parts, because `ffmpeg` cannot join all of those in MKV.
        for order in [[0, 1], [0, 2], [1, 2], [2, 1], [2, 0]] {
            let listed = file(&name("list", "txt"));
            let lines = order.map(|part| format!("file '{}'\n", text(&parts[part])));
            std::fs::write(&listed, lines.concat()).unwrap();
            for extension in ["mp4", "mkv"] {
                let joined = file(&name("joined", extension));
                let input = ["-f", "concat", "-safe", "0", "-i", text(&listed)];
                ffmpeg(&[&input[..], &["-c", "copy", text(&joined)]].concat());
                let frames = assert_same_as_command_line(&joined);
                // The pictures shown before the recovery point, and stored after it, refer to
                // the part that was cut off. Where the other part has pictures with the same
                // numbers, they come out wrong, on the command line too.
                let (mut opened, track) = open(&joined);
                let all = packets(&mut opened, track);
                let [first, second] = order.map(|part| &stored[part]);
                assert_eq!(all.len(), first.len() + second.len(), "{joined:?}");
                let leading = |frame: &VideoFrame| {
                    let mut pairs = all[first.len()..].iter().zip(second);
                    pairs.any(|(now, then)| now.pts == frame.pts() && then.pts < second[0].pts)
                };
                let known = |frame: &VideoFrame| expected.contains(&raw(frame));
                let right = frames.iter().all(|frame| known(frame) || leading(frame));
                assert!(right, "{joined:?} of {order:?}");
            }
        }
    }
}

/// What a recovery point excuses is only the names of pictures from before it. Damage after
/// it is still an error, in a new decoder and in one that is reset.
#[test]
fn damage_after_a_recovery_point_is_an_error() {
    if !available() {
        return;
    }
    let args = [&X264_DEFAULT[..], &["-x264-params", DEFAULT_OPEN]].concat();
    let path = encode_motion("damaged_open.mkv", false, &args);
    let (mut file, track) = open(&path);
    let whole = packets(&mut file, track);
    let start = |packet: &Packet| packet.is_keyframe;
    let from = 1 + whole[1..].iter().position(start).unwrap();
    let to = from + 1 + whole[from + 1..].iter().position(start).unwrap();
    let mut decoder = file.decoder(track).unwrap();
    let lost = |part: &[Packet], decoder: &mut dyn VideoDecoder| {
        let mut noticed = 0;
        for at in 1..part.len() {
            let mut packets = part.to_vec();
            // Cut short, each one fails.
            let length = packets[at].data.len();
            packets[at].data.truncate(length / 2);
            decoder.reset();
            let result = decode_packets(decoder, &packets);
            // Unless it is shown before the first, and so not at all.
            let shown = packets[at].pts > packets[0].pts;
            assert_eq!(result.is_err(), shown, "packet {at} of {}", part.len());
            // Left out, some do.
            packets.remove(at);
            decoder.reset();
            noticed += usize::from(decode_packets(decoder, &packets).is_err());
        }
        noticed
    };
    let after = lost(&whole[from..to], decoder.as_mut());
    let first = lost(&whole[..from], decoder.as_mut());
    assert!(after >= 4 && first >= 1, "{after} and {first} noticed");
    // And the whole stream is still exact in the same decoder.
    decoder.reset();
    let frames = decode_packets(decoder.as_mut(), &whole).unwrap();
    assert_exact(&path, &frames);
}

/// Decoding on from a recovery point needs the headers of slices, and so what the parameter
/// sets say about them. That can change in the middle of a file.
#[test]
fn seeking_works_where_the_parameter_sets_change() {
    if !available() {
        return;
    }
    let (mut list, mut parts) = (String::new(), Vec::new());
    for (index, params) in [
        "repeat-headers=1:open-gop=1:keyint=25:slices=2",
        "repeat-headers=1:open-gop=1:keyint=24:bframes=0:ref=5:weightp=0:cabac=0",
        "repeat-headers=1:open-gop=1:keyint=24:bff=1:ref=2:bframes=5",
    ]
    .iter()
    .enumerate()
    {
        let args = [&X264_DEFAULT[..], &["-x264-params", params]].concat();
        let part = encode_motion(&format!("parameters_{index}.mp4"), index == 1, &args);
        list += &format!("file '{}'\n", text(&part));
        parts.push(part);
    }
    let listed = file("parameters.txt");
    std::fs::write(&listed, list).unwrap();
    for extension in ["mp4", "mkv"] {
        let joined = file(&format!("parameters.{extension}"));
        let input = ["-f", "concat", "-safe", "0", "-i", text(&listed)];
        ffmpeg(&[&input[..], &["-c", "copy", text(&joined)]].concat());
        let landings = seek_to_every_frame(&joined);
        assert!(landings.len() >= 12, "{joined:?}: {landings:?}");
    }

    // The first High 4:4:4 profile, which was withdrawn, has the same parameter set as High.
    let mut data = std::fs::read(&parts[0]).unwrap();
    let mut changed = 0;
    for at in 0..data.len() - 3 {
        if data[at..].starts_with(&[0x67, 100, 0]) {
            data[at + 1] = 144;
            changed += 1;
        }
    }
    assert!(changed > 0);
    let old = file("parameters_old_profile.mp4");
    std::fs::write(&old, data).unwrap();
    assert!(seek_to_every_frame(&old).len() >= 4);
}

/// An H.264 packet, whose units have a length of four bytes, with only the first `keep` bytes
/// of its first slice. `None` where that is all of it.
fn cut_first_slice(data: &[u8], keep: usize) -> Option<Vec<u8>> {
    let mut at = 0;
    loop {
        let (length, unit) = data[at..].split_first_chunk()?;
        let length = u32::from_be_bytes(*length) as usize;
        if matches!(unit[0] & 0x1f, 1 | 5) {
            let (unit, rest) = unit.split_at(length);
            let unit = unit.get(..keep).filter(|_| keep < length)?;
            let length = (keep as u32).to_be_bytes();
            return Some([&data[..at], &length, unit, rest].concat());
        }
        at += 4 + length;
    }
}

/// The other slices of the picture do not hide a first one that breaks off in its header, also
/// in a packet that would be allowed to name pictures from before the recovery point.
#[test]
fn a_slice_header_that_is_cut_off_is_an_error() {
    if !available() {
        return;
    }
    let params = "open-gop=1:keyint=24:bff=1:slices=3";
    let args = [
        "-c:v",
        "libx264",
        "-preset",
        "slower",
        "-x264-params",
        params,
    ];
    for (source, cuts) in [("zoom", false), ("cuts", true)] {
        for extension in ["mp4", "mkv"] {
            let path = encode_motion(&format!("cut_header_{source}.{extension}"), cuts, &args);
            // Whole, it matches the command line, from every frame on.
            assert!(seek_to_every_frame(&path).len() >= 4, "{path:?}");
            let copy = file(&format!("cut_header_{source}_copy.{extension}"));
            ffmpeg(&["-ss", "2", "-i", text(&path), "-c", "copy", text(&copy)]);
            assert_same_as_command_line(&copy);

            let (mut file, track) = open(&path);
            let whole = packets(&mut file, track);
            let mut decoder = file.decoder(track).unwrap();
            let mut silent = Vec::new();
            for at in 0..whole.len() {
                let mut packets = whole.clone();
                packets[at].data = cut_first_slice(&whole[at].data, 3).expect("a longer slice");
                decoder.reset();
                if decode_packets(decoder.as_mut(), &packets).is_ok() {
                    silent.push(at);
                }
            }
            let count = whole.len();
            assert!(silent.is_empty(), "{path:?}: {silent:?} of {count} packets");
        }
    }
}

/// Packets that decoding cannot start on do not look like the end of the stream.
#[test]
fn a_stream_without_a_start_is_an_error() {
    if !available() {
        return;
    }
    let refresh = x26x(&X264, "intra-refresh=1:keyint=20:scenecut=0");
    for (kind, args) in [
        ("scenes", X264.to_vec()),
        ("refresh", refresh),
        ("hevc", X265.to_vec()),
    ] {
        let path = encode_scenes(&format!("no_start_{kind}.mkv"), &args);
        let (mut file, track) = open(&path);
        let mut decoder = file.decoder(track).unwrap();
        // Without the one picture to start on.
        let rest = &packets(&mut file, track)[1..];
        assert!(rest.iter().all(|packet| !packet.is_keyframe), "{kind}");
        let error = decode_packets(decoder.as_mut(), rest).unwrap_err();
        assert!(
            matches!(error, VideoError::Decode { .. }),
            "{kind}: {error}"
        );
        assert!(error.to_string().contains("49 packets"), "{kind}: {error}");

        // The file is at its end now, which is no error.
        assert!(file.thumbnail().unwrap().is_none(), "{kind}");
        // One packet after the keyframe, it is.
        file.seek(track, SeekTo::Timestamp(0), SeekMode::Precise)
            .unwrap();
        assert!(file.next_packet().unwrap().unwrap().is_keyframe, "{kind}");
        let error = file.thumbnail().unwrap_err();
        assert!(
            matches!(error, VideoError::Decode { .. }),
            "{kind}: {error}"
        );
    }
}

/// A frame that waits behind the first pictures of a new colour keeps its own.
#[test]
fn a_stream_can_change_its_colour() {
    if !available() {
        return;
    }
    use {ColorRange::*, MatrixCoefficients::*};
    let x264 = |colour| format!("{H264_CLOSED}:{colour}");
    let x265 = |colour| format!("{HEVC_CLOSED}:{colour}");
    // `-color_range` tells the encoder what the samples are.
    for (kind, encoder, params) in [
        (
            "h264",
            &X264,
            [
                x264("colorprim=bt709:transfer=bt709:colormatrix=bt709"),
                x264("colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc"),
            ],
        ),
        (
            "hevc",
            &X265,
            [
                x265("range=limited:colorprim=bt709:transfer=bt709:colormatrix=bt709"),
                x265("range=full:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc"),
            ],
        ),
    ] {
        let (mut list, mut parts) = (String::new(), Vec::new());
        for (index, params) in params.iter().enumerate() {
            let range = ["tv", "pc"][index];
            let args = x26x(encoder, params);
            let args = [&["-pix_fmt", "yuv420p", "-color_range", range], &args[..]].concat();
            let part = encode(&format!("colour_{kind}_{index}.mkv"), "128x64", 20, &args);
            list += &format!("file '{}'\n", text(&part));
            parts.push(part);
        }
        let listed = file(&format!("colour_{kind}.txt"));
        std::fs::write(&listed, list).unwrap();
        let joined = file(&format!("colour_{kind}.mkv"));
        let input = ["-f", "concat", "-safe", "0", "-i", text(&listed)];
        ffmpeg(&[&input[..], &["-c", "copy", text(&joined)]].concat());

        let frames = decode(&joined);
        // Not compared with the command line, which converts the samples to the first colour.
        let mut parts = parts.iter().flat_map(|part| decode(part));
        assert!(
            frames
                .iter()
                .all(|frame| raw(frame) == raw(&parts.next().unwrap()))
        );
        let colours: Vec<_> = frames.iter().map(|f| (f.range(), f.matrix())).collect();
        let expected = [vec![(Limited, Bt709); 20], vec![(Full, Bt2020Ncl); 20]].concat();
        assert_eq!(colours, expected, "{kind}");
    }
}

/// What the file alone states: the streams here state neither, except that the header of VP9
/// has a range and a matrix. Some versions of `ffprobe` report those and not the file's.
#[test]
fn matroska_rotation_and_colour_are_those_that_ffprobe_reports() {
    if !available() {
        return;
    }
    const KEYS: &str = "stream=color_range,color_space,color_transfer,color_primaries\
                        :stream_side_data=rotation";
    let hdr = CicpColor {
        primaries: 9,
        transfer: 16,
        matrix: 9,
        full_range: true,
    };
    let sdr = CicpColor {
        primaries: 1,
        transfer: 1,
        matrix: 1,
        full_range: false,
    };
    let none = CicpColor::UNSPECIFIED;
    let yuv = ["-pix_fmt", "yuv420p"];
    for (extension, args) in [("mkv", x26x(&X264, H264_CLOSED)), ("webm", VP9.to_vec())] {
        let source = encode(
            &format!("stated_source_{extension}.mkv"),
            "128x64",
            2,
            &[&yuv[..], &args].concat(),
        );
        // `-display_rotation` and `ffprobe` count counter-clockwise, like the file.
        for (degrees, reported, rotation, [range, matrix, transfer, primaries], color) in [
            (
                "-90",
                Some("-90"),
                Rotation::Clockwise90,
                ["pc", "bt2020nc", "smpte2084", "bt2020"],
                hdr,
            ),
            (
                "90",
                Some("90"),
                Rotation::Clockwise270,
                ["tv", "bt709", "bt709", "bt709"],
                sdr,
            ),
            (
                "180",
                Some("-180"),
                Rotation::Clockwise180,
                ["unknown"; 4],
                none,
            ),
            ("-45", Some("-45"), Rotation::None, ["unknown"; 4], none),
            ("0", None, Rotation::None, ["unknown"; 4], none),
        ] {
            let name = format!("stated_{degrees}.{extension}");
            let path = file(&name);
            #[rustfmt::skip]
            ffmpeg(&[
                "-display_rotation", degrees, "-i", text(&source), "-c", "copy",
                "-color_range", range, "-colorspace", matrix, "-color_trc", transfer,
                "-color_primaries", primaries, text(&path),
            ]);

            let out = Command::new("ffprobe")
                .args(["-v", "error", "-of", "default=nw=1", "-show_entries", KEYS])
                .arg(&path)
                .output()
                .expect("run ffprobe");
            let out = String::from_utf8(out.stdout).unwrap();
            let value = |key| {
                let mut lines = out.lines().filter_map(|line| line.split_once('='));
                lines.find(|line| line.0 == key).map(|line| line.1)
            };
            assert_eq!(value("rotation"), reported, "{name}");
            let in_stream = extension == "webm";
            for (key, expected, in_stream) in [
                ("color_range", range, in_stream),
                ("color_space", matrix, in_stream),
                ("color_transfer", transfer, false),
                ("color_primaries", primaries, false),
            ] {
                if !in_stream {
                    assert_eq!(value(key), Some(expected), "{name}: {key}");
                }
            }

            let (video, id) = open(&path);
            let track = video.tracks().iter().find(|track| track.id() == id);
            let track = track.and_then(|track| track.as_video()).unwrap();
            assert_eq!(track.rotation, rotation, "{name}");
            assert_eq!(track.color, color, "{name}");

            // And frames are read with it.
            let frames = decode(&path);
            assert_eq!(frames.len(), 2, "{name}");
            for frame in frames {
                assert_eq!(frame.matrix(), color.resolved_matrix(64), "{name}");
                if !in_stream {
                    assert_eq!(frame.range(), color.range(), "{name}");
                }
            }
        }
    }
}

/// A file cut between keyframes keeps the frames from the keyframe on, and an edit list
/// that hides them.
#[test]
fn frames_before_an_edit_come_out_before_time_zero() {
    if !available() {
        return;
    }
    for (kind, args) in [
        ("hevc", x26x(&X265, HEVC_CLOSED)),
        ("h264", x26x(&X264, H264_CLOSED)),
        ("h264_open", x26x(&X264, H264_OPEN)),
    ] {
        let args = [&["-pix_fmt", "yuv420p"], &args[..]].concat();
        let whole = encode(&format!("edit_{kind}_whole.mp4"), "128x64", 30, &args);
        // Ends without an edit of its own, because rawshift does not trim the end.
        let cut = file(&format!("edit_{kind}.mp4"));
        ffmpeg(&["-ss", "0.44", "-i", text(&whole), "-c", "copy", text(&cut)]);
        let frames = decode(&cut);
        assert!(frames[0].pts() < Some(0), "{kind}: {:?}", times(&frames));
        assert_exact(&cut, &frames);

        let fragmented = file(&format!("edit_{kind}_fragmented.mp4"));
        let flags = "frag_keyframe+empty_moov+default_base_moof";
        ffmpeg(&[
            "-i",
            text(&whole),
            "-c",
            "copy",
            "-movflags",
            flags,
            text(&fragmented),
        ]);
        assert_exact(&fragmented, &decode(&fragmented));
    }
}

/// Joins a small, a large, and another small stream in one track.
fn changing_size(prefix: &str) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    for (kind, tag, args) in [
        ("hevc", Some("hev1"), x26x(&X265, HEVC_CLOSED)),
        ("h264", None, x26x(&X264, H264_CLOSED)),
        ("vp9", None, VP9.to_vec()),
        ("av1", None, AV1.to_vec()),
    ] {
        let args = [&["-pix_fmt", "yuv420p"], &args[..]].concat();
        let mut list = String::new();
        for (index, size) in ["128x64", "192x128", "64x64"].iter().enumerate() {
            let part = encode(&format!("{prefix}_{kind}_{index}.mp4"), size, 10, &args);
            list += &format!("file '{}'\n", text(&part));
        }
        let listed = file(&format!("{prefix}_{kind}.txt"));
        std::fs::write(&listed, list).unwrap();
        for extension in ["mp4", "mkv"] {
            let joined = file(&format!("{prefix}_{kind}.{extension}"));
            let input = [
                "-f",
                "concat",
                "-safe",
                "0",
                "-i",
                text(&listed),
                "-c",
                "copy",
            ];
            let tag = match tag {
                Some(tag) if extension == "mp4" => vec!["-tag:v", tag],
                _ => vec![],
            };
            ffmpeg(&[&input[..], &tag, &[text(&joined)]].concat());
            files.push((format!("{kind} in {extension}"), joined));
        }
    }
    files
}

#[test]
fn a_stream_can_change_its_size() {
    if !available() {
        return;
    }
    for (name, path) in changing_size("resize") {
        let frames = decode(&path);
        let mut sizes: Vec<_> = frames.iter().map(|f| (f.width(), f.height())).collect();
        assert_eq!(sizes.len(), 30, "{name}");
        sizes.dedup();
        assert_eq!(sizes, [(128, 64), (192, 128), (64, 64)], "{name}");
        assert_exact(&path, &frames);
    }
}

/// The limits also hold for a size that only a later packet states.
#[test]
fn limits_hold_at_the_start_and_after_a_change() {
    if !available() {
        return;
    }
    let limited = |path: &Path, limits| {
        let (file, track) = open(path);
        (file.with_decode_limits(limits), track)
    };
    // Two bytes for each sample.
    let exact = DecodeLimits::new()
        .with_max_width(128)
        .with_max_height(64)
        .with_max_pixels(128 * 64)
        .with_max_image_bytes(128 * 64 * 3);
    for (name, path) in changing_size("limits") {
        let expected = decode(&path);

        // The first size is within the limits, and the second is not.
        let (mut file, track) = limited(&path, exact);
        let mut decoder = file.decoder(track).unwrap();
        let (mut frames, mut refusals) = (Vec::new(), 0);
        for packet in packets(&mut file, track) {
            let mut results = vec![decoder.send_packet(&packet)];
            // FFmpeg may first output what it held back, and refuse the packet after that.
            results.push(drain(decoder.as_mut(), &mut frames));
            if results[1].is_err() {
                results.push(drain(decoder.as_mut(), &mut frames));
            }
            for result in results {
                match result {
                    Ok(()) => {}
                    Err(VideoError::LimitExceeded { .. }) => refusals += 1,
                    Err(error) => panic!("{name}: {error}"),
                }
            }
        }
        decoder.flush().unwrap();
        drain(decoder.as_mut(), &mut frames).unwrap();
        // One for each keyframe of the large part, as nothing before the next is tried.
        assert!((1..=2).contains(&refusals), "{name}: {refusals} refusals");
        assert_eq!(
            times(&frames).len(),
            20,
            "{name}: {:?} of {:?}",
            times(&frames),
            times(&expected)
        );
        assert!(frames[..10] == expected[..10], "{name}");
        let same = frames[10..]
            .iter()
            .map(raw)
            .eq(expected[20..].iter().map(raw));
        assert!(same, "{name}: it goes on after the large part");

        for refused in [
            exact.with_max_width(127),
            exact.with_max_height(63),
            exact.with_max_pixels(128 * 64 - 1),
            exact.with_max_image_bytes(128 * 64 * 3 - 1),
        ] {
            let (mut file, track) = limited(&path, refused);
            let result = file.thumbnail();
            let hidden = result.expect_err("too large");
            assert!(
                matches!(hidden, VideoError::LimitExceeded { .. }),
                "{name}: {hidden}"
            );
            let _ = track;
        }
    }
}

/// Which frames have to be right although packet `at` is damaged: those of the packets
/// before it, and those shown from the next keyframe on.
fn intact(packets: &[Packet], at: usize) -> impl Fn(i64) -> bool + '_ {
    let next = packets[at + 1..].iter().find(|packet| packet.is_keyframe);
    let next = next.and_then(|packet| packet.pts);
    move |pts| {
        let before = packets[..at].iter().any(|packet| packet.pts == Some(pts));
        before || next.is_some_and(|next| pts >= next)
    }
}

/// Damage costs frames, not the process, and never a frame that does not depend on it.
#[test]
fn damaged_packets_cost_only_the_frames_that_depend_on_them() {
    if !available() {
        return;
    }
    // xorshift, so that a failure repeats.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for (kind, args) in [
        ("hevc", x26x(&X265, HEVC_CLOSED)),
        ("h264", x26x(&X264, H264_CLOSED)),
        ("vp9", VP9.to_vec()),
        ("av1", AV1.to_vec()),
    ] {
        let args = [&["-pix_fmt", "yuv420p"], &args[..]].concat();
        let path = encode(&format!("damaged_{kind}.mp4"), "128x64", 30, &args);
        let expected = decode(&path);
        let (mut file, track) = open(&path);
        let whole = packets(&mut file, track);
        let mut reported = 0;
        for round in 0..150 {
            let mut packets = whole.clone();
            let at = random(packets.len() - 1);
            let data = &mut packets[at].data;
            let cut_short = round % 3 == 0;
            if cut_short {
                data.truncate(random(data.len()));
            } else {
                for _ in 0..=random(8) {
                    let byte = random(data.len());
                    data[byte] ^= 1 << random(8);
                }
            }
            let mut decoder = file.decoder(track).unwrap();
            let (mut frames, mut errors) = (Vec::new(), Vec::new());
            let mut late = false;
            let mut take = |decoder: &mut dyn VideoDecoder, errors: &mut Vec<VideoError>| {
                loop {
                    match decoder.receive_frame() {
                        Ok(Some(frame)) => frames.push(frame),
                        Ok(None) => break,
                        Err(error) => {
                            errors.push(error);
                            late = true;
                        }
                    }
                }
            };
            for packet in &packets {
                errors.extend(decoder.send_packet(packet).err());
                take(decoder.as_mut(), &mut errors);
            }
            decoder.flush().unwrap();
            take(decoder.as_mut(), &mut errors);
            reported += usize::from(!errors.is_empty());

            let what = format!("{kind}, round {round}, packet {at}");
            assert!(errors.len() < 3, "{what}: {errors:?}");
            let intact = intact(&whole, at);
            let right = |frames: &[VideoFrame]| -> Vec<(i64, Vec<u8>)> {
                let frames = frames.iter().map(|f| (f.pts().unwrap(), raw(f)));
                frames.filter(|frame| intact(frame.0)).collect()
            };
            let (right_frames, mut all) = (right(&frames), right(&expected));
            // Damage that FFmpeg reports with the picture itself also costs the frames that
            // wait behind it. For H.264, a packet that fails takes the frame along that was
            // due at that moment.
            let from = whole[at + 1..].iter().find(|packet| packet.is_keyframe);
            let from = from.map_or(i64::MAX, |packet| packet.pts.unwrap());
            let count = all.len();
            if late || (kind == "h264" && !errors.is_empty()) {
                all.retain(|frame| frame.0 >= from || right_frames.contains(frame));
            }
            assert!(late || count - all.len() <= 1, "{what}: {errors:?}");
            let shown =
                |frames: &[(i64, Vec<u8>)]| -> Vec<i64> { frames.iter().map(|f| f.0).collect() };
            assert_eq!(shown(&right_frames), shown(&all), "{what}: {errors:?}");
            assert!(right_frames == all, "{what}: samples differ, {errors:?}");
        }
        // FFmpeg notices little of it in VP9 and AV1.
        assert!(reported > 0, "{kind}: nothing was noticed");
        eprintln!("{kind}: {reported} of 150 damaged streams were reported");
    }
}

#[test]
fn a_caller_can_stop_early_and_go_on_after_the_end() {
    if !available() {
        return;
    }
    let prores = prores("stop.mov", "64x32", 14, &PRORES_PROFILES[4], FIELDS[1]);
    for path in seekable("stop").into_iter().chain([prores]) {
        let expected = decode(&path);
        let (mut file, track) = open(&path);
        let packets = packets(&mut file, track);
        // Dropped with frames in every state: never sent, held back, and not taken.
        for sent in 0..packets.len() {
            let mut decoder = file.decoder(track).unwrap();
            for packet in &packets[..sent] {
                decoder.send_packet(packet).unwrap();
            }
            if sent % 2 == 0 {
                decoder.flush().unwrap();
            }
            if sent % 3 == 0 {
                let _ = decoder.receive_frame().unwrap();
            }
        }
        // Without taking a frame between, nothing is lost.
        let mut decoder = file.decoder(track).unwrap();
        for packet in &packets {
            decoder.send_packet(packet).unwrap();
        }
        decoder.flush().unwrap();
        // The same stream once more, with the frames of the first pass still not taken.
        for packet in &packets {
            decoder.send_packet(packet).unwrap();
        }
        decoder.flush().unwrap();
        let mut frames = Vec::new();
        drain(decoder.as_mut(), &mut frames).unwrap();
        let twice = expected.iter().chain(&expected).map(raw);
        assert!(frames.iter().map(raw).eq(twice), "{path:?}");
        // A reset drops them.
        decoder.send_packet(&packets[0]).unwrap();
        decoder.reset();
        assert!(decoder.receive_frame().unwrap().is_none());
    }
}

/// A packet in the middle of a group of pictures is no place to start.
#[test]
fn decoding_starts_on_a_keyframe() {
    if !available() {
        return;
    }
    for path in seekable("start") {
        let expected = decode(&path);
        let (mut file, track) = open(&path);
        let packets = packets(&mut file, track);
        let next = |from: usize| {
            let rest = packets[from..].iter().position(|packet| packet.is_keyframe);
            rest.map(|index| from + index)
        };
        let Some(keyframe) = next(1) else { continue };
        let mut decoder = file.decoder(track).unwrap();
        decoder.reset();
        for packet in &packets[2..keyframe] {
            decoder.send_packet(packet).unwrap();
            assert!(decoder.receive_frame().unwrap().is_none(), "{path:?}");
        }
        let frames = decode_packets(decoder.as_mut(), &packets[keyframe..]).unwrap();
        let from = expected
            .iter()
            .position(|frame| frame.pts() == packets[keyframe].pts);
        let rest = &expected[from.unwrap()..];
        assert!(frames.iter().map(raw).eq(rest.iter().map(raw)), "{path:?}");
    }
}

#[test]
fn a_thumbnail_is_the_next_keyframe() {
    if !available() {
        return;
    }
    for path in seekable("thumbnail") {
        let expected = decode(&path);
        let (mut file, _) = open(&path);
        let first = file.thumbnail().unwrap().expect("a keyframe");
        assert!(raw(&first) == raw(&expected[0]), "{path:?}");
    }
}

/// A profile of ProRes: its name for the encoder, the format the encoder takes, and what
/// comes out of the decoder.
struct Profile {
    encoder: &'static str,
    name: &'static str,
    input: &'static str,
    format: FramePixelFormat,
    bit_depth: u8,
}

const fn profile(
    encoder: &'static str,
    name: &'static str,
    input: &'static str,
    format: FramePixelFormat,
    bit_depth: u8,
) -> Profile {
    Profile {
        encoder,
        name,
        input,
        format,
        bit_depth,
    }
}

/// The six profiles, from FFmpeg's two encoders, and what else the frame header allows: the
/// chroma format and alpha do not depend on the profile, and only the bit depth does.
#[rustfmt::skip]
const PRORES_PROFILES: [Profile; 14] = [
    profile("prores_ks", "proxy", "yuv422p10le", FramePixelFormat::I210, 10),
    profile("prores_ks", "lt", "yuv422p10le", FramePixelFormat::I210, 10),
    profile("prores_ks", "standard", "yuv422p10le", FramePixelFormat::I210, 10),
    profile("prores_ks", "hq", "yuv422p10le", FramePixelFormat::I210, 10),
    profile("prores_ks", "4444", "yuva444p10le", FramePixelFormat::I412Alpha, 12),
    profile("prores_ks", "4444", "yuv444p10le", FramePixelFormat::I412, 12),
    profile("prores_ks", "4444xq", "yuva444p10le", FramePixelFormat::I412Alpha, 12),
    profile("prores_ks", "4444xq", "yuv444p10le", FramePixelFormat::I412, 12),
    profile("prores_ks", "4444", "yuv422p10le", FramePixelFormat::I212, 12),
    profile("prores_ks", "hq", "yuv444p10le", FramePixelFormat::I410, 10),
    profile("prores_aw", "0", "yuv422p10le", FramePixelFormat::I210, 10),
    profile("prores_aw", "3", "yuv422p10le", FramePixelFormat::I210, 10),
    profile("prores_aw", "4", "yuva444p10le", FramePixelFormat::I412Alpha, 12),
    profile("prores_aw", "5", "yuv444p10le", FramePixelFormat::I412, 12),
];

/// Progressive, and the two orders of fields.
const FIELDS: [&str; 3] = ["prog", "tff", "bff"];

/// Encodes a noisy moving pattern, with an alpha plane that also moves.
fn prores_with(
    name: &str,
    size: &str,
    frames: u32,
    profile: &Profile,
    fields: &str,
    args: &[&str],
) -> PathBuf {
    let alpha = if profile.input.starts_with("yuva") {
        ",geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='mod(X*7+Y*13+N*50,1024)'"
    } else {
        ""
    };
    // The source only comes in even sizes.
    let scale = format!("scale={}:flags=neighbor", size.replace('x', ":"));
    let filter = format!("format={},{scale}{alpha},setfield={fields}", profile.input);
    let coding = [
        "-vf",
        &filter,
        "-pix_fmt",
        profile.input,
        "-c:v",
        profile.encoder,
        "-profile:v",
        profile.name,
    ];
    let interlaced: &[&str] = if fields == "prog" {
        &[]
    } else {
        &["-flags", "+ildct"]
    };
    encode(
        name,
        "320x240",
        frames,
        &[&coding[..], interlaced, args].concat(),
    )
}

fn prores(name: &str, size: &str, frames: u32, profile: &Profile, fields: &str) -> PathBuf {
    prores_with(name, size, frames, profile, fields, &[])
}

/// What `ffprobe` says about every frame, one line for each.
fn probe(path: &Path, entries: &str) -> Vec<String> {
    let out = Command::new("ffprobe")
        .args(["-loglevel", "error", "-select_streams", "v:0"])
        .args(["-show_entries", &format!("frame={entries}")])
        .args(["-of", "default=nokey=1:noprint_wrappers=1"])
        .arg(path)
        .output()
        .expect("run ffprobe");
    assert!(out.status.success(), "ffprobe {path:?} failed");
    let values = String::from_utf8(out.stdout).unwrap();
    let values: Vec<_> = values.lines().collect();
    let count = entries.split(',').count();
    values.chunks(count).map(|frame| frame.join(" ")).collect()
}

/// Decodes a ProRes file, checks what comes out against `profile`, and compares it.
fn check_prores(path: &Path, size: (u32, u32), frames: usize, profile: &Profile) {
    let decoded = decode(path);
    assert_eq!(decoded.len(), frames, "{path:?}");
    for frame in &decoded {
        assert_eq!((frame.width(), frame.height()), size, "{path:?}");
        assert_eq!(frame.format(), profile.format, "{path:?}");
        assert_eq!(frame.bit_depth(), profile.bit_depth, "{path:?}");
        // Not one that is the same everywhere.
        if frame.format().has_alpha() && frame.width() > 2 {
            let alpha = &frame.planes()[3].data;
            assert!(alpha.iter().any(|&byte| byte != alpha[0]), "{path:?}");
        }
    }
    assert_exact(path, &decoded);
}

#[test]
fn prores_matches_the_command_line() {
    if !available() {
        return;
    }
    let check = |extension, (mut width, height): (u32, u32), fields, coded: &str| {
        for (index, profile) in PRORES_PROFILES.iter().enumerate() {
            // This encoder takes no odd width.
            if profile.encoder == "prores_aw" {
                width &= !1;
            }
            let size = format!("{width}x{height}");
            let name = format!("prores_{index}_{fields}_{size}.{extension}");
            let path = prores(&name, &size, 5, profile, fields);
            let fields = probe(&path, "interlaced_frame,top_field_first");
            assert_eq!(fields, [coded; 5], "{name}");
            check_prores(&path, (width, height), 5, profile);
        }
    };
    let check = &check;
    std::thread::scope(|scope| {
        for (fields, coded) in FIELDS.into_iter().zip(["0 0", "1 1", "1 0"]) {
            scope.spawn(move || {
                // Whole macroblocks, and an odd size.
                check("mov", (128, 64), fields, coded);
                for extension in ["mov", "avi", "mxf"] {
                    check(extension, (131, 101), fields, coded);
                }
            });
        }
    });
}

/// Sizes and settings that change how a frame is cut into slices, and alpha at 8 bits.
#[test]
fn prores_of_other_shapes_matches_the_command_line() {
    if !available() {
        return;
    }
    let [hq, alpha] = [&PRORES_PROFILES[3], &PRORES_PROFILES[4]];
    for (size, dimensions) in [
        ("2x2", (2, 2)),
        ("1x1", (1, 1)),
        ("17x33", (17, 33)),
        ("719x575", (719, 575)),
        ("1920x1080", (1920, 1080)),
    ] {
        for (kind, profile) in [("hq", hq), ("alpha", alpha)] {
            for fields in FIELDS {
                let name = format!("prores_{kind}_{fields}_{size}.mov");
                let path = prores(&name, size, 2, profile, fields);
                check_prores(&path, dimensions, 2, profile);
            }
        }
    }
    for macroblocks in ["1", "2", "4", "8"] {
        for bits in ["8", "16"] {
            let args = ["-mbs_per_slice", macroblocks, "-alpha_bits", bits];
            let name = format!("prores_slices_{macroblocks}_{bits}.mov");
            let path = prores_with(&name, "210x101", 3, alpha, "tff", &args);
            check_prores(&path, (210, 101), 3, alpha);
        }
    }
    let whole = prores("prores_whole.mov", "128x64", 14, hq, "prog");
    let copy = |name: &str, before: &[&str], after: &[&str]| {
        let path = file(name);
        let input = ["-i", text(&whole), "-c", "copy"];
        ffmpeg(&[before, &input, after, &[text(&path)]].concat());
        path
    };
    let flags = ["-movflags", "frag_keyframe+empty_moov+default_base_moof"];
    let fragmented = copy("prores_fragmented.mov", &[], &flags);
    check_prores(&fragmented, (128, 64), 14, hq);
    let cut = copy("prores_cut.mov", &["-ss", "0.2"], &[]);
    check_prores(&cut, (128, 64), 9, hq);
}

/// Changes the bytes of a file, and writes it to `name`.
fn patched(path: &Path, name: &str, change: impl Fn(&mut Vec<u8>)) -> PathBuf {
    let mut bytes = std::fs::read(path).unwrap();
    change(&mut bytes);
    let patched = file(name);
    std::fs::write(&patched, bytes).unwrap();
    patched
}

/// Calls `change` with the header of every ProRes frame in a file (SMPTE RDD 36, 5.1.1).
fn each_header(bytes: &mut [u8], change: impl Fn(&mut [u8])) {
    for at in 0..bytes.len() - 24 {
        if &bytes[at..at + 4] == b"icpf" {
            change(&mut bytes[at + 4..at + 24]);
        }
    }
}

/// Replaces every four-character code `from` in a file.
fn replace_code(bytes: &mut [u8], from: &[u8; 4], to: &[u8; 4]) {
    let mut found = 0;
    for at in 0..bytes.len() - 4 {
        if &bytes[at..at + 4] == from {
            bytes[at..at + 4].copy_from_slice(to);
            found += 1;
        }
    }
    assert!(found > 0, "no {}", from.escape_ascii());
}

/// Files that no encoder of FFmpeg writes.
#[test]
fn prores_with_unusual_headers_matches_the_command_line() {
    if !available() {
        return;
    }
    let source = &PRORES_PROFILES[4];
    // The profile gives the bit depth, and the frame the rest. So 4444 that is labelled as
    // 422 comes out at 10 bits, as it does with a code in capitals, which AVI files can have.
    let ten = Profile {
        format: FramePixelFormat::I410Alpha,
        bit_depth: 10,
        ..*source
    };
    let mov = prores("prores_unusual.mov", "131x101", 3, source, "bff");
    let relabelled = patched(&mov, "prores_relabelled.mov", |bytes| {
        replace_code(bytes, b"ap4h", b"apch");
    });
    check_prores(&relabelled, (131, 101), 3, &ten);
    let avi = prores("prores_unusual.avi", "131x101", 3, source, "bff");
    let capitals = patched(&avi, "prores_capitals.avi", |bytes| {
        replace_code(bytes, b"ap4h", b"AP4H");
    });
    check_prores(&capitals, (131, 101), 3, &ten);

    // 4:2:2 with alpha. The first slice is opaque, and each after it has less.
    for (code, depth, format) in [
        (b"ap4h", 12, FramePixelFormat::I212Alpha),
        (b"apch", 10, FramePixelFormat::I210Alpha),
    ] {
        let mov = prores("prores_422.mov", "131x101", 1, &PRORES_PROFILES[8], "prog");
        let (mut source, track) = open(&mov);
        let frame = packets(&mut source, track).remove(0).data;
        let mut with_alpha = with_slices(&frame, |at, slice| add_alpha(slice, !(at as u16 * 999)));
        with_alpha[8 + 17] = 2;
        let name = format!("prores_422_alpha_{depth}.mov");
        let path = patched(&mov, &name, |bytes| {
            replace_code(bytes, b"ap4h", code);
            replace_only_frame(bytes, &frame, &with_alpha);
        });
        let frames = decode(&path);
        assert_eq!((frames[0].format(), frames[0].bit_depth()), (format, depth));
        let alpha = &frames[0].planes()[3].data;
        let largest = (1_u16 << depth) - 1;
        assert_eq!(alpha[..2], largest.to_le_bytes());
        assert_ne!(alpha[alpha.len() - 2..], largest.to_le_bytes());
        assert_exact(&path, &frames);
    }
}

/// Rebuilds a ProRes frame from its slices, after `change` had each with its number in the
/// frame (SMPTE RDD 36, 5.1 to 5.3).
fn with_slices(frame: &[u8], mut change: impl FnMut(usize, &mut Vec<u8>)) -> Vec<u8> {
    let number = |bytes: &[u8]| bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b));
    let first = 8 + number(&frame[8..10]);
    let mut out = frame[..first].to_vec();
    let mut rest = &frame[first..];
    let mut at = 0;
    while !rest.is_empty() {
        let (picture, after) = rest.split_at(number(&rest[1..5]));
        rest = after;
        let (header, table) = picture.split_at(usize::from(picture[0] >> 3));
        let (table, mut data) = table.split_at(2 * number(&header[5..7]));
        let (mut sizes, mut slices) = (Vec::new(), Vec::new());
        for size in table.as_chunks::<2>().0 {
            let (slice, after) = data.split_at(number(size));
            data = after;
            let mut slice = slice.to_vec();
            change(at, &mut slice);
            at += 1;
            sizes.extend((slice.len() as u16).to_be_bytes());
            slices.extend(slice);
        }
        let length = (header.len() + sizes.len() + slices.len()) as u32;
        let start = out.len();
        out.extend([header, &sizes, &slices].concat());
        out[start + 1..start + 5].copy_from_slice(&length.to_be_bytes());
    }
    let length = out.len() as u32;
    out[..4].copy_from_slice(&length.to_be_bytes());
    out
}

/// Where the alpha of a slice starts, after the header and the other planes.
fn alpha_start(slice: &[u8]) -> usize {
    let size = |at| usize::from(u16::from_be_bytes([slice[at], slice[at + 1]]));
    usize::from(slice[0] >> 3) + size(2) + size(4) + size(6)
}

/// Gives a slice without alpha one that is `value` everywhere, at 16 bits.
fn add_alpha(slice: &mut Vec<u8>, value: u16) {
    assert_eq!(slice[0] >> 3, 6);
    // The third plane had what was left. Now its size is in the header.
    let size = |at| usize::from(u16::from_be_bytes([slice[at], slice[at + 1]]));
    let third = (slice.len() - 6 - size(2) - size(4)) as u16;
    slice.splice(6..6, third.to_be_bytes());
    slice[0] = 8 << 3;
    // One bit, the difference to -1, and a bit that ends the values without a run. Then the
    // longest run there is, which FFmpeg cuts at the end of the slice: 4 zero bits, and 11
    // for its length (RDD 36, 7.1.2).
    let bits = 1_u64 << 32 | u64::from(value.wrapping_add(1)) << 16 | 0x7ff;
    slice.extend(&(bits << 7).to_be_bytes()[3..]);
}

/// Replaces the frame of a MOV file that has only one, and that ends with its `moov` box.
fn replace_only_frame(bytes: &mut Vec<u8>, from: &[u8], to: &[u8]) {
    let find = |bytes: &[u8], what: &[u8]| {
        let found = bytes.windows(what.len()).position(|bytes| bytes == what);
        found.unwrap_or_else(|| panic!("no {}", what[..4].escape_ascii()))
    };
    let at = find(bytes, from);
    bytes.splice(at..at + from.len(), to.iter().copied());
    // The size of the box around it, and the only one in the table of sizes.
    let mdat = find(bytes, b"mdat");
    let size = (at - (mdat - 4) + to.len()) as u32;
    bytes[mdat - 4..mdat].copy_from_slice(&size.to_be_bytes());
    let stsz = find(bytes, b"stsz") + 8;
    assert_eq!(bytes[stsz..stsz + 4], (from.len() as u32).to_be_bytes());
    bytes[stsz..stsz + 4].copy_from_slice(&(to.len() as u32).to_be_bytes());
}

/// Alpha that takes the fewest bytes is still there, so a frame that has it is not taken
/// for one that lacks it.
#[test]
fn prores_with_opaque_and_empty_alpha_matches_the_command_line() {
    if !available() {
        return;
    }
    let check = |index: usize, fields: &str| {
        let profile = &PRORES_PROFILES[index];
        // `prores_ks` takes odd widths, and has alpha at 8 bits too. But at a height of 1 or
        // 33, two fields make it code memory that it never wrote for the last line.
        // `prores_aw` pads 10 bits with zeros, and `ffmpeg` refuses its smallest interlaced
        // frames of an odd height.
        let is_ks = profile.encoder == "prores_ks";
        let depths: &[&[&str]] = if is_ks {
            &[&["-alpha_bits", "8"], &["-alpha_bits", "16"]]
        } else {
            &[&[]]
        };
        let sizes = if is_ks {
            [(1, 2), (17, 35), (131, 101)]
        } else {
            [(2, 2), (18, 32), (130, 101)]
        };
        let opaque = if is_ks { 4095 } else { 4092 };
        for (depth, bits) in depths.iter().enumerate() {
            for (width, height) in sizes {
                // Both in turn is the case where old samples would show.
                for (kind, alpha, values) in [
                    ("opaque", "1023", [opaque; 3]),
                    ("empty", "0", [0; 3]),
                    ("both", "1023*mod(N,2)", [0, opaque, 0]),
                ] {
                    let filter = format!(
                        "format=yuva444p10le,scale={width}:{height}:flags=neighbor,\
                         geq=lum='lum(X,Y)':cb='cb(X,Y)':cr='cr(X,Y)':a='{alpha}',\
                         setfield={fields}"
                    );
                    let name = format!("prores_{kind}_{index}_{fields}_{depth}_{width}.mov");
                    let args = [&["-vf", &filter], *bits].concat();
                    let size = format!("{width}x{height}");
                    let path = prores_with(&name, &size, 3, profile, fields, &args);
                    let frames = decode(&path);
                    assert_eq!(frames.len(), 3, "{name}");
                    for (frame, value) in frames.iter().zip(values) {
                        let alpha = &frame.planes()[3].data;
                        let samples = alpha.as_chunks().0;
                        let is_value = |&sample| u16::from_le_bytes(sample) == value;
                        assert!(samples.iter().all(is_value), "{name}");
                    }
                    assert_exact(&path, &frames);
                }
            }
        }
    };
    let check = &check;
    std::thread::scope(|scope| {
        for fields in FIELDS {
            scope.spawn(move || [4, 6, 12].map(|index| check(index, fields)));
        }
    });
}

/// FFmpeg leaves what an earlier frame had in such a slice, and reports nothing.
#[test]
fn a_prores_slice_without_its_alpha_is_an_error() {
    if !available() {
        return;
    }
    for index in [4, 6, 12] {
        for fields in FIELDS {
            let name = format!("prores_slice_{index}_{fields}.mov");
            let path = prores(&name, "130x101", 3, &PRORES_PROFILES[index], fields);
            let expected: Vec<_> = decode(&path).iter().map(raw).collect();
            let (mut file, track) = open(&path);
            let whole = packets(&mut file, track);
            let mut decoder = file.decoder(track).unwrap();
            let mut count = 0;
            let same = with_slices(&whole[1].data, |_, _| count += 1);
            assert!(same == whole[1].data, "{name}");
            assert!(count > 1, "{name}");
            for dropped in 0..count {
                decoder.reset();
                let mut packets = whole.clone();
                packets[1].data = with_slices(&whole[1].data, |at, slice| {
                    if at == dropped {
                        slice.truncate(alpha_start(slice));
                    }
                });
                for (at, packet) in packets.iter().enumerate() {
                    let mut frames = Vec::new();
                    let sent = decoder.send_packet(packet);
                    let result = sent.and_then(|()| drain(decoder.as_mut(), &mut frames));
                    let what = format!("{name}, slice {dropped}, frame {at}");
                    if at == 1 {
                        let error = result.expect_err(&what).to_string();
                        assert!(error.contains("lacks its alpha"), "{what}: {error}");
                        assert!(frames.is_empty(), "{what}");
                    } else {
                        result.unwrap_or_else(|error| panic!("{what}: {error}"));
                        assert!(raw(&frames[0]) == expected[at], "{what}");
                    }
                }
            }
        }
    }
}

/// The colour in the frame header wins over that of the container, as on the command line.
#[test]
fn prores_takes_its_colour_from_the_frame_header() {
    if !available() {
        return;
    }
    use {ColorRange::*, MatrixCoefficients::*};
    let hq = &PRORES_PROFILES[3];
    let filter = "format=yuv422p10le,\
        setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc";
    let args = ["-vf", filter, "-c:v", "prores_ks", "-profile:v", "hq"];
    let both = encode("prores_colour.mov", "128x64", 2, &args);
    let stated = |name: &str, code_point: u8| {
        patched(&both, name, |bytes| {
            each_header(bytes, |header| header[14..17].fill(code_point));
        })
    };
    let (range, colr) = ("color_range,color_space", (9, 16, 9));
    let plain = prores("prores_plain.mov", "128x64", 2, hq, "prog");
    for (path, container, probed, matrix) in [
        (both.clone(), colr, &["tv bt2020nc"][..], Bt2020Ncl),
        (stated("prores_colour_1.mov", 1), colr, &["tv bt709"], Bt709),
        // Not stated. FFmpeg 7 and 8 then report what the container states, and 9 nothing.
        (
            stated("prores_colour_2.mov", 2),
            colr,
            &["tv bt2020nc", "tv unknown"],
            Bt2020Ncl,
        ),
        // Not stated either, in the way of ProRes. FFmpeg reports the RGB that 0 stands for
        // elsewhere, although ProRes is always YCbCr.
        (
            stated("prores_colour_0.mov", 0),
            colr,
            &["tv gbr"],
            Bt2020Ncl,
        ),
        // Nowhere, so the size decides.
        (plain, (2, 2, 2), &["tv unknown"], Bt601),
    ] {
        let (opened, _) = open(&path);
        let color = opened.primary_video_track().unwrap().color;
        let color = (color.primaries, color.transfer, color.matrix);
        assert_eq!(color, container, "{path:?}");
        let reported = probe(&path, range);
        assert!(
            probed.contains(&reported[0].as_str()),
            "{path:?}: {reported:?}"
        );
        let frames = decode(&path);
        for frame in &frames {
            assert_eq!(
                (frame.range(), frame.matrix()),
                (Limited, matrix),
                "{path:?}"
            );
        }
        assert_exact(&path, &frames);
    }
}

/// A seek lands on the frame itself, and a thumbnail is that frame.
#[test]
fn every_prores_frame_can_be_sought() {
    if !available() {
        return;
    }
    for extension in ["mov", "avi", "mxf"] {
        for (index, fields) in [(0, "prog"), (4, "tff")] {
            let name = format!("prores_seek_{index}.{extension}");
            let path = prores(&name, "64x32", 14, &PRORES_PROFILES[index], fields);
            let landings = seek_to_every_frame(&path);
            assert_eq!(landings, (0..14).collect::<Vec<_>>(), "{path:?}");
        }
    }
}

/// Every frame states its size, so each is held to the limits on its own.
#[test]
fn prores_frames_are_held_to_the_limits() {
    if !available() {
        return;
    }
    // Two bytes for each sample: four samples for two pixels, or four for one.
    for (index, bytes) in [(3, 4), (4, 8)] {
        let mut list = String::new();
        let sizes = ["128x64", "192x128", "64x64"];
        for size in sizes {
            let name = format!("prores_limits_{index}_{size}.mov");
            let part = prores(&name, size, 3, &PRORES_PROFILES[index], "prog");
            list += &format!("file '{}'\n", text(&part));
        }
        let listed = file(&format!("prores_limits_{index}.txt"));
        std::fs::write(&listed, list).unwrap();
        let joined = file(&format!("prores_limits_{index}.mov"));
        let input = ["-f", "concat", "-safe", "0", "-i", text(&listed)];
        ffmpeg(&[&input[..], &["-c", "copy", text(&joined)]].concat());
        let expected = decode(&joined);
        let mut sizes: Vec<_> = expected.iter().map(|f| (f.width(), f.height())).collect();
        sizes.dedup();
        assert_eq!(sizes, [(128, 64), (192, 128), (64, 64)]);
        assert_exact(&joined, &expected);

        let exact = DecodeLimits::new()
            .with_max_width(128)
            .with_max_height(64)
            .with_max_pixels(128 * 64)
            .with_max_image_bytes(128 * 64 * bytes);
        let limited = |limits| {
            let (file, track) = open(&joined);
            (file.with_decode_limits(limits), track)
        };
        let (mut file, track) = limited(exact);
        let mut decoder = file.decoder(track).unwrap();
        let mut frames = Vec::new();
        for (at, packet) in packets(&mut file, track).iter().enumerate() {
            let sent = decoder.send_packet(packet);
            if (3..6).contains(&at) {
                let refused = sent.unwrap_err();
                assert!(
                    matches!(refused, VideoError::LimitExceeded { .. }),
                    "{refused}"
                );
            } else {
                sent.unwrap();
            }
            drain(decoder.as_mut(), &mut frames).unwrap();
        }
        let whole = [&expected[..3], &expected[6..]].concat();
        assert!(frames.iter().map(raw).eq(whole.iter().map(raw)));

        for refused in [
            exact.with_max_width(127),
            exact.with_max_height(63),
            exact.with_max_pixels(128 * 64 - 1),
            exact.with_max_image_bytes(128 * 64 * bytes - 1),
        ] {
            let error = limited(refused).0.thumbnail().expect_err("too large");
            assert!(matches!(error, VideoError::LimitExceeded { .. }), "{error}");
        }
    }
}

/// A damaged frame costs that frame alone, and one that is cut short is always noticed.
#[test]
fn a_damaged_prores_frame_costs_only_itself() {
    if !available() {
        return;
    }
    // xorshift, so that a failure repeats.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    for index in [0, 3, 4, 7] {
        for fields in FIELDS {
            let name = format!("prores_damaged_{index}_{fields}.mov");
            let path = prores(&name, "131x101", 4, &PRORES_PROFILES[index], fields);
            let expected: Vec<_> = decode(&path).iter().map(raw).collect();
            let (mut file, track) = open(&path);
            let whole = packets(&mut file, track);
            // The first field ends where its picture does (SMPTE RDD 36, 5.1 and 5.2.1).
            let number = |bytes: &[u8]| bytes.iter().fold(0, |n, &b| n << 8 | usize::from(b));
            let frame = &whole[1].data;
            let first = 8 + number(&frame[8..10]);
            let field = first + number(&frame[first + 1..first + 5]);
            assert_eq!(field == frame.len(), fields == "prog", "{name}");
            let cuts = [1, 7, 8, 27, 28, 29, first, first + 1, field - 1, field + 1];
            let cuts = cuts.into_iter().chain([field, frame.len() - 1]);
            let cuts: Vec<_> = cuts.filter(|&cut| cut < frame.len()).collect();

            let mut decoder = file.decoder(track).unwrap();
            let mut reported = 0;
            for round in 0..200 {
                let mut packets = whole.clone();
                let data = &mut packets[1].data;
                let cut_short = round < 100;
                if cut_short {
                    let cut = cuts.get(round).copied();
                    data.truncate(cut.unwrap_or_else(|| 1 + random(data.len() - 1)));
                } else {
                    for _ in 0..=random(8) {
                        // Half of them in the headers and the table of slices.
                        let within = [data.len(), 120][random(2)];
                        let byte = random(within);
                        data[byte] ^= 1 << random(8);
                    }
                }
                let what = format!("{name}, round {round}, {} bytes", data.len());
                let mut failed = false;
                decoder.reset();
                for (at, packet) in packets.iter().enumerate() {
                    let mut frames = Vec::new();
                    let sent = decoder.send_packet(packet);
                    let result = sent.and_then(|()| drain(decoder.as_mut(), &mut frames));
                    if at == 1 {
                        failed = result.is_err();
                        assert_eq!(frames.len(), usize::from(!failed), "{what}");
                    } else {
                        result.unwrap_or_else(|error| panic!("{what}, frame {at}: {error}"));
                        assert_eq!(frames.len(), 1, "{what}, frame {at}");
                        assert!(raw(&frames[0]) == expected[at], "{what}, frame {at}");
                    }
                }
                assert!(failed || !cut_short, "{what}: not noticed");
                reported += usize::from(failed && !cut_short);
            }
            eprintln!("{name}: {reported} of 100 frames with flipped bits were reported");
            assert!(reported > 0, "{name}");
        }
    }
}

/// ProRes RAW is another codec, and Matroska's demuxer does not tell what ProRes is there.
/// Both are listed, and refused with an error that can be matched.
#[test]
fn what_is_not_decoded_as_prores_is_refused() {
    if !available() {
        return;
    }
    let hq = &PRORES_PROFILES[3];
    for extension in ["mov", "avi"] {
        let path = prores(&format!("prores_raw.{extension}"), "64x32", 2, hq, "prog");
        for code in [b"aprn", b"aprh"] {
            let name = format!("prores_raw_{}.{extension}", code.escape_ascii());
            let raw = patched(&path, &name, |bytes| replace_code(bytes, b"apch", code));
            let (opened, track) = open(&raw);
            let listed = opened.primary_video_track().unwrap();
            assert_eq!(listed.codec, VideoCodecId::Other);
            assert_eq!(listed.fourcc, Some(FourCc::new(*code)));
            let error = opened.decoder(track).err().expect("refused");
            assert!(
                matches!(
                    error,
                    VideoError::UnsupportedCodec { fourcc, .. }
                        if fourcc == Some(FourCc::new(*code))
                ),
                "{error}"
            );
        }
    }
    let path = prores("prores_in.mkv", "64x32", 2, hq, "prog");
    let opened = VideoFile::open(std::fs::File::open(&path).unwrap()).unwrap();
    assert!(opened.primary_video_track().is_none());
    let error = opened.decoder(opened.tracks()[0].id()).err().unwrap();
    assert!(matches!(error, VideoError::NoSuchTrack { .. }), "{error}");
}
