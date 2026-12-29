//! Video from cameras, decoded on the GPU and compared with `ffmpeg`'s software decoder.
//!
//! `RAWSHIFT_CAMERA_FILES` names a directory. Every frame of each `.mp4`, `.mov`, and `.m4v`
//! file in it has to come out with the samples of `ffmpeg`. Without the variable the test
//! skips. With it, a missing decoder is a failure.
//!
//! It also skips in a build with the `libav` feature, where FFmpeg decodes before the GPU.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use rawshift_video::{FramePixelFormat, VideoFile, VideoFrame};

#[test]
fn camera_files_match_ffmpegs_software_decoder() {
    let Some(directory) = std::env::var_os("RAWSHIFT_CAMERA_FILES") else {
        eprintln!("Skipping video camera files: RAWSHIFT_CAMERA_FILES is not set");
        return;
    };
    if cfg!(feature = "libav") {
        eprintln!("Skipping video camera files: FFmpeg would decode them, and not the GPU");
        return;
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&directory)
        .expect("RAWSHIFT_CAMERA_FILES is a directory")
        .map(|entry| entry.expect("reads the directory").path())
        .filter(|path| {
            let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
            ["mp4", "mov", "m4v"]
                .iter()
                .any(|&known| extension == known)
        })
        .collect();
    paths.sort();
    if paths.is_empty() {
        eprintln!("Skipping video camera files: there is none in {directory:?}");
    }
    for path in &paths {
        compare_with_ffmpeg(path);
    }
}

fn compare_with_ffmpeg(path: &Path) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut file = VideoFile::open(std::fs::File::open(path).expect("opens")).expect("a video");
    let track = file.primary_video_track().expect("a video track");
    let (track, codec) = (track.id, track.codec);
    let mut decoder = file
        .decoder(track)
        .unwrap_or_else(|error| panic!("{name}: {error}"));

    // Every coded frame as it is stored: also those an edit list hides, not rotated, and
    // without the crop of the container, which rawshift only reports.
    let mut ffmpeg = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .args(["-ignore_editlist", "1", "-noautorotate"])
        .args(["-apply_cropping", "codec", "-i"])
        .arg(path)
        .args(["-map", "0:v:0", "-fps_mode", "passthrough", "-noautoscale"])
        .args(["-f", "rawvideo", "pipe:1"])
        .stdout(Stdio::piped())
        .spawn()
        .expect("runs ffmpeg");
    // One frame at a time, because a recording does not fit in memory.
    let mut reference = ffmpeg.stdout.take().expect("piped");

    let (mut frames, mut size, mut expected) = (0, (0, 0), Vec::new());
    loop {
        let packet = file.next_packet().expect("a packet");
        match &packet {
            Some(packet) if packet.track != track => continue,
            Some(packet) => decoder
                .send_packet(packet)
                .unwrap_or_else(|error| panic!("{name}, after {frames} frames: {error}")),
            None => decoder.flush().expect("flushes"),
        }
        while let Some(frame) = decoder.receive_frame().expect("receives") {
            let actual = planar(&frame);
            expected.resize(actual.len(), 0);
            reference
                .read_exact(&mut expected)
                .unwrap_or_else(|error| panic!("{name}: ffmpeg has no frame {frames}: {error}"));
            let differing = actual.iter().zip(&expected).filter(|(a, b)| a != b).count();
            assert_eq!(
                differing,
                0,
                "{name}: bytes of {} that differ in frame {frames}",
                actual.len()
            );
            size = (frame.width(), frame.height());
            frames += 1;
        }
        if packet.is_none() {
            break;
        }
    }
    let rest = std::io::copy(&mut reference, &mut std::io::sink()).expect("reads");
    assert_eq!(rest, 0, "{name}: bytes of frames that only ffmpeg has");
    assert!(ffmpeg.wait().expect("waits").success(), "ffmpeg failed");
    assert!(frames > 0, "{name}: no frames");
    eprintln!("{name}: {codec:?}, {frames} frames of {size:?} are exact");
}

/// The planes of a frame without padding, as ffmpeg writes them.
fn planar(frame: &VideoFrame) -> Vec<u8> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let sample_bytes = match frame.format() {
        FramePixelFormat::Nv12 => 1,
        FramePixelFormat::P010 => 2,
        other => panic!("{other:?} is not a layout this test reads"),
    };
    let rows = |plane: usize, width: usize, rows: usize| {
        let plane = &frame.planes()[plane];
        let rows = plane.data.chunks(plane.stride).take(rows);
        rows.map(move |row| &row[..width * sample_bytes])
    };
    let mut out = Vec::with_capacity(width * height * sample_bytes * 3 / 2);
    let mut push = |sample: &[u8]| match *sample {
        // The low six bits of a word are padding.
        [low, high] => {
            out.extend_from_slice(&(u16::from_le_bytes([low, high]) >> 6).to_le_bytes());
        }
        _ => out.extend_from_slice(sample),
    };
    for row in rows(0, width, height) {
        row.chunks(sample_bytes).for_each(&mut push);
    }
    for component in 0..2 {
        for row in rows(1, width.next_multiple_of(2), height.div_ceil(2)) {
            let samples = row.chunks(sample_bytes).skip(component).step_by(2);
            samples.for_each(&mut push);
        }
    }
    out
}
