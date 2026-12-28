//! Compares every decoded sample, and the time of every frame, with the output of the
//! `ffmpeg` command line, on files that `ffmpeg` generates.
//!
//! The tests skip on a machine without a supported FFmpeg, or without an `ffmpeg` program
//! that has libx264, libx265, libaom, SVT-AV1, and libvpx. `RAWSHIFT_REQUIRE_LIBAV` makes them fail
//! instead, which is how CI runs them.

#![cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]

use std::path::{Path, PathBuf};
use std::process::Command;

use rawshift_video::{
    ColorRange, DecodeLimits, FramePixelFormat, MatrixCoefficients, Packet, SeekMode, SeekTo,
    TrackId, VideoCodecId, VideoDecoder, VideoError, VideoFile, VideoFrame, decode_available,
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
    ]
    .into_iter()
    .filter(|name| !encoders.contains(name))
    .collect();
    let codecs = [
        VideoCodecId::H264,
        VideoCodecId::Hevc,
        VideoCodecId::Av1,
        VideoCodecId::Vp9,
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
    let (samples, expected_times) = reference(path);
    assert_eq!(times(frames), expected_times, "{path:?}");
    let decoded: Vec<u8> = frames.iter().flat_map(raw).collect();
    assert!(decoded == samples, "{path:?}: samples differ");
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

/// Seeking needs the headers of slices, and so what the parameter sets say about them. Here
/// that changes in the middle of the file, which starts with an unused profile that FFmpeg
/// still decodes.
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
    let settings = "preset=slower:open-gop=1:keyint=24:bff=1:slices=3";
    let (preset, params) = settings.split_once(':').unwrap();
    let preset = preset.split_once('=').unwrap().1;
    let args = ["-c:v", "libx264", "-preset", preset, "-x264-params", params];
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
    for path in seekable("stop") {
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
