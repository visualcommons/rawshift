//! H.264 streams that do not state how far they reorder pictures: every frame has to come out.
//!
//! libx264 always states it, so the first tests take that out of its streams. Like those in
//! `ffmpeg_exact.rs`, they skip on a machine without a supported FFmpeg or an `ffmpeg` program
//! with libx264, and fail there where `RAWSHIFT_REQUIRE_LIBAV` is set.
//!
//! The last test reads the conformance streams of ITU-T H.264.1 from a directory. They are not
//! part of this repository, so it only runs by hand.

#![cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]

use std::path::{Path, PathBuf};
use std::process::Command;

use rawshift_video::{
    Packet, SeekMode, SeekTo, TrackId, VideoCodecId, VideoDecoder, VideoFile, VideoFrame,
    decode_available,
};

/// Whether to run: `false` skips.
fn available() -> bool {
    let encoders = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output();
    let encodes = encoders.is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("x264"));
    let decodes = decode_available(VideoCodecId::H264);
    if encodes && decodes {
        return true;
    }
    let message = format!("libx264: {encodes}, a decoder: {decodes}");
    assert!(
        std::env::var_os("RAWSHIFT_REQUIRE_LIBAV").is_none(),
        "RAWSHIFT_REQUIRE_LIBAV is set, but {message}"
    );
    eprintln!("Skipping H.264 reordering test: {message}");
    false
}

fn ffmpeg(args: &[&str]) -> Vec<u8> {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y"])
        .args(args)
        .output()
        .expect("run ffmpeg");
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "ffmpeg {args:?} failed: {log}");
    out.stdout
}

/// A file of a test in the build directory.
fn file(name: &str) -> PathBuf {
    let directory = Path::new(env!("CARGO_TARGET_TMPDIR")).join("h264_conformance");
    std::fs::create_dir_all(&directory).expect("create the test directory");
    directory.join(name)
}

fn text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

/// The bits of a sequence parameter set of the Main or Baseline profile up to its VUI, which
/// is where a stream states its reordering. Without a VUI, it states nothing.
fn without_vui(unit: &[u8]) -> Vec<u8> {
    let bit = |at: usize| unit[at / 8] >> (7 - at % 8) & 1 == 1;
    let mut at = 8 + 24;
    let code = |at: &mut usize| {
        let zeros = (*at..).take_while(|&at| !bit(at)).count();
        let value = (0..=zeros).fold(0, |value, step| {
            value << 1 | usize::from(bit(*at + zeros + step))
        });
        *at += 2 * zeros + 1;
        value - 1
    };
    assert!(matches!(unit[1], 66 | 77), "profile {}", unit[1]);
    // The numbers of the set and of the bits of `frame_num`, and the type of the order count.
    code(&mut at);
    code(&mut at);
    match code(&mut at) {
        0 => _ = code(&mut at),
        kind => assert_eq!(kind, 2),
    }
    code(&mut at);
    at += 1;
    code(&mut at);
    code(&mut at);
    // Whether it has frames only, and `direct_8x8_inference_flag`.
    assert!(bit(at), "no interlaced streams here");
    at += 2;
    at += 1;
    if bit(at - 1) {
        (0..4).for_each(|_| _ = code(&mut at));
    }
    assert!(bit(at), "a VUI");
    // No VUI, then the stop bit, and zeros up to the old length.
    let mut out = vec![0; unit.len()];
    for at in (0..at).filter(|&at| bit(at)).chain([at + 1]) {
        out[at / 8] |= 0x80 >> (at % 8);
    }
    out
}

/// Encodes 48 frames of a moving pattern, in every container, and takes the reordering out.
/// Also returns the samples of the frames, by the command line and before that.
fn unstated(name: &str, params: &str) -> (Vec<PathBuf>, Vec<Vec<u8>>) {
    let whole = file(&format!("{name}_stated.mp4"));
    let source = "testsrc2=size=128x64:rate=25,noise=alls=20:all_seed=7:allf=t";
    let input = ["-f", "lavfi", "-i", source, "-frames:v", "48"];
    let encoder = [
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-profile:v",
        "main",
    ];
    let params = ["-pix_fmt", "yuv420p", "-x264-params", params];
    ffmpeg(&[&input[..], &encoder, &params, &[text(&whole)]].concat());
    let samples = ffmpeg(&["-i", text(&whole), "-f", "rawvideo", "pipe:1"]);
    let frames: Vec<_> = samples
        .chunks(128 * 64 * 3 / 2)
        .map(<[u8]>::to_vec)
        .collect();
    assert_eq!(frames.len(), 48);

    // The only set is in the `avcC` record, behind its length.
    let mut bytes = std::fs::read(&whole).unwrap();
    let record = bytes.windows(4).position(|code| code == b"avcC").unwrap() + 4;
    let length = usize::from(u16::from_be_bytes([bytes[record + 6], bytes[record + 7]]));
    let set = record + 8..record + 8 + length;
    let changed = without_vui(&bytes[set.clone()]);
    bytes[set].copy_from_slice(&changed);
    let bare = file(&format!("{name}.mp4"));
    std::fs::write(&bare, bytes).unwrap();
    let mut files = vec![bare.clone()];
    for extension in ["mkv", "avi", "mxf"] {
        let path = file(&format!("{name}.{extension}"));
        ffmpeg(&["-i", text(&bare), "-c", "copy", text(&path)]);
        files.push(path);
    }
    (files, frames)
}

/// Three B pictures between others, and the middle one is a reference picture. So one is shown
/// before two that are stored before it.
const REORDERED: &str = "keyint=12:min-keyint=12:scenecut=0:bframes=3:b-adapt=0:b-pyramid=normal";

fn open(path: &Path) -> (VideoFile, TrackId) {
    let file = VideoFile::open(std::fs::File::open(path).unwrap()).unwrap();
    let track = file.primary_video_track().expect("a video track").id;
    (file, track)
}

fn packets(file: &mut VideoFile, track: TrackId) -> Vec<Packet> {
    std::iter::from_fn(|| file.next_packet().unwrap())
        .filter(|packet| packet.track == track)
        .collect()
}

/// What came out of some packets.
#[derive(Default)]
struct Output {
    frames: Vec<VideoFrame>,
    errors: usize,
    /// The most frames that were held back after any packet.
    held: usize,
}

/// Decodes to the end, and past every error.
fn decode(decoder: &mut dyn VideoDecoder, packets: &[Packet]) -> Output {
    let mut out = Output::default();
    let take = |decoder: &mut dyn VideoDecoder, out: &mut Output| loop {
        match decoder.receive_frame() {
            Ok(Some(frame)) => out.frames.push(frame),
            Ok(None) => break,
            Err(_) => out.errors += 1,
        }
    };
    for (sent, packet) in packets.iter().enumerate() {
        out.errors += usize::from(decoder.send_packet(packet).is_err());
        take(decoder, &mut out);
        out.held = out.held.max((sent + 1).saturating_sub(out.frames.len()));
    }
    out.errors += usize::from(decoder.flush().is_err());
    take(decoder, &mut out);
    out
}

fn raw(frame: &VideoFrame) -> Vec<u8> {
    let planes: Vec<_> = frame.planes().iter().map(|p| p.data.as_slice()).collect();
    planes.concat()
}

fn times(frames: &[VideoFrame]) -> Vec<i64> {
    frames.iter().map(|frame| frame.pts().unwrap()).collect()
}

/// Decodes a whole file without an error.
fn decode_file(path: &Path) -> Output {
    let (mut file, track) = open(path);
    let packets = packets(&mut file, track);
    let out = decode(file.decoder(track).unwrap().as_mut(), &packets);
    assert_eq!(out.errors, 0, "{path:?}");
    out
}

#[test]
fn no_frame_is_lost_where_the_reordering_is_not_stated() {
    if !available() {
        return;
    }
    let (files, expected) = unstated("reordered", REORDERED);
    for path in files {
        let out = decode_file(&path);
        assert_eq!(out.frames.len(), expected.len(), "{path:?}");
        assert!(out.frames.iter().map(raw).eq(expected.iter().cloned()));
        assert!(times(&out.frames).is_sorted_by(|a, b| a < b), "{path:?}");
        // Level 1 has room for 12 pictures of this size.
        assert_eq!(out.held, 12, "{path:?}");
    }
}

/// These have no B pictures, and state it by the type of their order count.
#[test]
fn frames_come_out_at_once_where_the_stream_rules_reordering_out() {
    if !available() {
        return;
    }
    let (files, expected) = unstated("forward", "keyint=12:bframes=0");
    for path in files {
        let out = decode_file(&path);
        assert!(out.frames.iter().map(raw).eq(expected.iter().cloned()));
        assert_eq!(out.held, 0, "{path:?}");
    }
}

/// The delay is off up to the join, and has to come back with the parameter sets after it.
#[test]
fn no_frame_is_lost_where_the_reordering_begins_at_a_join() {
    if !available() {
        return;
    }
    let (first, mut expected) = unstated("join_forward", "keyint=12:bframes=0");
    let (second, reordered) = unstated("join_reordered", REORDERED);
    let join = expected.len();
    expected.extend(reordered);
    let list = file("join.txt");
    let lines = [&first[0], &second[0]].map(|path| format!("file '{}'\n", text(path)));
    std::fs::write(&list, lines.concat()).unwrap();
    for extension in ["mp4", "mkv", "avi", "mxf"] {
        let path = file(&format!("join.{extension}"));
        let input = ["-f", "concat", "-safe", "0", "-i", text(&list)];
        ffmpeg(&[&input[..], &["-c", "copy", text(&path)]].concat());

        let (mut opened, track) = open(&path);
        let packets = packets(&mut opened, track);
        let before = decode(opened.decoder(track).unwrap().as_mut(), &packets[..join]);
        assert_eq!((before.frames.len(), before.held), (join, 0), "{path:?}");

        let out = decode_file(&path);
        assert_eq!(out.frames.len(), expected.len(), "{path:?}");
        assert!(out.frames.iter().map(raw).eq(expected.iter().cloned()));
        assert!(times(&out.frames).is_sorted_by(|a, b| a < b), "{path:?}");
        assert_eq!(out.held, 12, "{path:?}");
    }
}

#[test]
fn seeks_and_thumbnails_work_with_the_longest_delay() {
    if !available() {
        return;
    }
    let (files, expected) = unstated("sought", REORDERED);
    for path in files {
        let shown = times(&decode_file(&path).frames);
        let (mut file, track) = open(&path);
        let mut decoder = file.decoder(track).unwrap();
        for (index, &target) in shown.iter().enumerate().rev() {
            let start = index / 12 * 12;
            let seek = |file: &mut VideoFile| {
                let landed = file.seek(track, SeekTo::Timestamp(target), SeekMode::Precise);
                assert_eq!(landed.unwrap(), shown[start], "{path:?}");
            };
            seek(&mut file);
            decoder.reset();
            assert!(decoder.receive_frame().unwrap().is_none());
            let packets = packets(&mut file, track);
            // Also from the last keyframe, where fewer pictures follow than are held back.
            let out = decode(decoder.as_mut(), &packets);
            assert_eq!(out.errors, 0, "{path:?} at {target}");
            assert_eq!(times(&out.frames), shown[start..], "{path:?} at {target}");
            assert!(
                out.frames
                    .iter()
                    .map(raw)
                    .eq(expected[start..].iter().cloned())
            );

            seek(&mut file);
            let thumbnail = file.thumbnail().unwrap().expect("a keyframe");
            assert!(raw(&thumbnail) == expected[start], "{path:?} at {target}");
        }
    }
}

/// A damaged packet costs no frame that does not depend on it, except for the one that is due
/// at that moment, also with many held back.
#[test]
fn damage_costs_only_the_frames_that_depend_on_it() {
    if !available() {
        return;
    }
    let (files, expected) = unstated("damaged", REORDERED);
    let (mut file, track) = open(&files[0]);
    let whole = packets(&mut file, track);
    let shown = times(&decode_file(&files[0]).frames);
    let mut reported = 0;
    // Decoding does not start on a damaged first packet, which is no error of its own.
    for at in 1..whole.len() {
        let mut packets = whole.clone();
        let length = packets[at].data.len();
        // The length of the slice then goes past the end.
        packets[at].data.truncate(length - 1);
        let out = decode(file.decoder(track).unwrap().as_mut(), &packets);
        assert!(out.errors > 0, "packet {at}");
        reported += out.errors;
        // Those stored before it, and those from the next keyframe on.
        let next = (at / 12 + 1) * 12;
        let times = times(&out.frames);
        let lost = shown.iter().enumerate().filter(|&(index, pts)| {
            let before = whole[..at].iter().any(|packet| packet.pts == Some(*pts));
            (before || index >= next) && !times.contains(pts)
        });
        assert!(lost.count() <= 1, "packet {at}: {times:?}");
        for frame in &out.frames {
            let index = shown.iter().position(|&pts| Some(pts) == frame.pts());
            assert!(raw(frame) == expected[index.unwrap()], "packet {at}");
        }
    }
    assert!(reported <= 2 * whole.len(), "{reported} errors");
}

/// `RAWSHIFT_H264_CONFORMANCE` names a directory that has one for each stream, with the stream
/// and its decoded samples (`.yuv`) as the ITU publishes them. Every container that `ffmpeg`
/// can copy the stream to has to give the same samples.
#[test]
fn conformance_streams_give_their_published_samples() {
    let Some(directory) = std::env::var_os("RAWSHIFT_H264_CONFORMANCE") else {
        eprintln!("Skipping the conformance streams: RAWSHIFT_H264_CONFORMANCE is not set");
        return;
    };
    let mut compared = 0;
    for stream in std::fs::read_dir(directory).unwrap() {
        let stream = stream.unwrap().path();
        let files: Vec<_> = std::fs::read_dir(&stream).unwrap().collect();
        let find = |extensions: &[&str]| {
            let mut files = files.iter().map(|file| file.as_ref().unwrap().path());
            files.find(|path| {
                extensions
                    .iter()
                    .any(|&end| path.extension() == Some(end.as_ref()))
            })
        };
        let coded = find(&["264", "jsv", "avc", "26l", "jvt"]).expect("a stream");
        let samples = std::fs::read(find(&["yuv"]).expect("its samples")).unwrap();
        let name = stream.file_name().unwrap().to_str().unwrap();
        let mp4 = file(&format!("{name}.mp4"));
        ffmpeg(&[
            "-fflags",
            "+genpts",
            "-r",
            "25",
            "-i",
            text(&coded),
            "-c",
            "copy",
            text(&mp4),
        ]);
        for extension in ["mp4", "mkv", "avi", "mxf"] {
            let path = file(&format!("{name}.{extension}"));
            if extension != "mp4" {
                let input = ["-ignore_editlist", "1", "-i", text(&mp4)];
                ffmpeg(&[&input[..], &["-c", "copy", text(&path)]].concat());
            }
            let decoded: Vec<u8> = decode_file(&path).frames.iter().flat_map(raw).collect();
            assert!(decoded == samples, "{path:?}");
            compared += 1;
        }
    }
    assert!(compared > 0, "no stream");
    eprintln!("{compared} files compared");
}
