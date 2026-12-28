//! Compares every decoded sample with the output of the `ffmpeg` command line, on streams
//! that `ffmpeg` generates with libx265.
//!
//! The tests skip on a machine without a supported FFmpeg, an `ffmpeg` program, or
//! libx265. `RAWSHIFT_REQUIRE_LIBAV` makes them fail instead, which is how CI runs them.
//! Its value is the major version of libavcodec that has to be the one in use, or `any`.

#![cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]

use std::io::Write;
use std::process::{Command, Stdio};

use rawshift_libav::{Codec, DecodeLimits, Decoder, Frame, LibavError, probe};

/// Whether to run: `false` skips.
fn available() -> bool {
    let required = std::env::var("RAWSHIFT_REQUIRE_LIBAV").ok();
    match (probe(Codec::Hevc), &required) {
        (Ok(version), Some(major)) if major != "any" => {
            assert_eq!(&version.major.to_string(), major, "wrong FFmpeg in use");
        }
        (Err(error), Some(_)) => panic!("RAWSHIFT_REQUIRE_LIBAV is set, but {error}"),
        (Ok(_), _) => {}
        (Err(error), None) => {
            eprintln!("Skipping FFmpeg decode test: {error}");
            return false;
        }
    }
    let encoder = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("libx265"));
    assert!(encoder || required.is_none(), "no ffmpeg with libx265");
    if !encoder {
        eprintln!("Skipping FFmpeg decode test: no ffmpeg program with libx265");
    }
    encoder
}

/// Runs `ffmpeg` with `input` on its standard input and returns its standard output.
fn ffmpeg(args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run ffmpeg");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let input = input.to_vec();
    // From another thread, because ffmpeg writes before it has read everything. A write
    // fails when ffmpeg needs no input, which is fine.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().expect("wait for ffmpeg");
    writer.join().expect("feed ffmpeg");
    assert!(out.status.success(), "ffmpeg {args:?} failed");
    out.stdout
}

/// Encodes `frames` pictures of a noisy test pattern as HEVC with start codes.
fn encode(pix_fmt: &str, size: &str, frames: &str, x265: &str) -> Vec<u8> {
    let source = format!("testsrc2=size={size}:rate=25,noise=alls=20:all_seed=7");
    let params = format!("log-level=error:aud=1:{x265}");
    #[rustfmt::skip]
    let args = [
        "-f", "lavfi", "-i", &source, "-frames:v", frames, "-pix_fmt", pix_fmt,
        "-c:v", "libx265", "-preset", "ultrafast", "-x265-params", &params, "-f", "hevc",
    ];
    ffmpeg(&args, &[])
}

/// The planes `ffmpeg` decodes `stream` to, back to back, as raw bytes.
fn reference(stream: &[u8], pix_fmt: &str) -> Vec<u8> {
    #[rustfmt::skip]
    let args = [
        "-f", "hevc", "-i", "pipe:0", "-fps_mode", "passthrough",
        "-pix_fmt", pix_fmt, "-f", "rawvideo",
    ];
    ffmpeg(&args, stream)
}

/// Splits a stream with start codes into its NAL units, start codes left out.
fn nal_units(stream: &[u8]) -> Vec<&[u8]> {
    let starts: Vec<usize> = (0..stream.len().saturating_sub(2))
        .filter(|&i| stream[i..i + 3] == [0, 0, 1])
        .collect();
    let ends = starts.iter().skip(1).copied().chain([stream.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| {
            let mut nal = &stream[start + 3..end];
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            nal
        })
        .collect()
}

fn nal_type(nal: &[u8]) -> u8 {
    nal[0] >> 1 & 0x3f
}

fn with_start_codes(nals: &[&[u8]]) -> Vec<u8> {
    nals.iter()
        .flat_map(|nal| [&[0, 0, 0, 1], *nal].concat())
        .collect()
}

/// The parameter sets of a stream, and its pictures without them. An access unit
/// delimiter, which `encode` asks for, starts each picture.
fn split(stream: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let nals = nal_units(stream);
    let (sets, rest): (Vec<&[u8]>, Vec<&[u8]>) = nals
        .iter()
        .partition(|nal| (32..=34).contains(&nal_type(nal)));
    let pictures = rest
        .chunk_by(|_, next| nal_type(next) != 35)
        .map(with_start_codes)
        .collect();
    (with_start_codes(&sets), pictures)
}

/// Decodes to the end, numbering the packets as their timestamps.
fn decode(
    extradata: &[u8],
    pictures: &[Vec<u8>],
    limits: DecodeLimits,
) -> Result<Vec<Frame>, LibavError> {
    let mut decoder = Decoder::open(Codec::Hevc, extradata, limits)?;
    let mut frames = Vec::new();
    for (index, picture) in pictures.iter().enumerate() {
        decoder.send_packet(picture, Some(index as i64))?;
        while let Some(frame) = decoder.receive_frame()? {
            frames.push(frame);
        }
    }
    decoder.flush()?;
    while let Some(frame) = decoder.receive_frame()? {
        frames.push(frame);
    }
    Ok(frames)
}

/// A frame as `ffmpeg -f rawvideo` writes it.
fn raw(frame: &Frame) -> Vec<u8> {
    let samples = frame.planes().iter().flatten();
    if frame.bit_depth() == 8 {
        samples.map(|&s| u8::try_from(s).unwrap()).collect()
    } else {
        samples.flat_map(|&s| s.to_le_bytes()).collect()
    }
}

const PIXEL_FORMATS: [&str; 10] = [
    "gray",
    "gray10le",
    "yuv420p",
    "yuv420p10le",
    "yuv420p12le",
    "yuv422p",
    "yuv422p10le",
    "yuv444p",
    "yuv444p10le",
    "gbrp",
];

#[test]
fn stills_match_the_command_line() {
    if !available() {
        return;
    }
    for pix_fmt in PIXEL_FORMATS {
        // 130x98 is not a whole number of blocks, so the stream crops the picture.
        for x265 in ["keyint=1", "keyint=1:scaling-list=default"] {
            let stream = encode(pix_fmt, "130x98", "1", x265);
            let expected = reference(&stream, pix_fmt);
            let (extradata, pictures) = split(&stream);
            let frames = decode(&extradata, &pictures, DecodeLimits::new()).unwrap();
            let [frame] = &frames[..] else {
                panic!("{pix_fmt} {x265}: {} frames", frames.len());
            };
            assert_eq!((frame.width(), frame.height()), (130, 98));
            assert!(raw(frame) == expected, "{pix_fmt} {x265}: samples differ");

            // The same with the parameter sets in the packet too.
            let whole = decode(&extradata, &[stream], DecodeLimits::new()).unwrap();
            assert!(whole[0].planes() == frame.planes(), "{pix_fmt} {x265}");

            // And as bytes, which is how `ffmpeg` writes them.
            let mut decoder = Decoder::open(Codec::Hevc, &extradata, DecodeLimits::new()).unwrap();
            decoder.send_packet(&pictures[0], None).unwrap();
            decoder.flush().unwrap();
            let bytes = decoder.receive_bytes().unwrap().expect("a picture");
            assert!(bytes.planes().concat() == expected, "{pix_fmt} {x265}");
        }
    }
}

/// FFmpeg crops the left edge to an aligned address unless told otherwise.
#[test]
fn a_crop_at_the_left_edge_is_exact() {
    if !available() {
        return;
    }
    let stream = encode("yuv420p", "128x64", "1", "keyint=1");
    let filter = "hevc_metadata=crop_left=6:crop_top=2";
    let stream = ffmpeg(
        &[
            "-f", "hevc", "-i", "pipe:0", "-c", "copy", "-bsf:v", filter, "-f", "hevc",
        ],
        &stream,
    );
    let (extradata, pictures) = split(&stream);
    let frames = decode(&extradata, &pictures, DecodeLimits::new()).unwrap();
    assert_eq!((frames[0].width(), frames[0].height()), (122, 62));
    assert!(raw(&frames[0]) == reference(&stream, "yuv420p"));
}

/// The interface is for sequences too: reordered pictures come out in display order,
/// each with the timestamp of its own packet.
#[test]
fn a_sequence_matches_the_command_line_and_can_restart() {
    if !available() {
        return;
    }
    let stream = encode("yuv420p10le", "128x64", "12", "keyint=12:bframes=3");
    let expected = reference(&stream, "yuv420p10le");
    let (extradata, pictures) = split(&stream);
    assert_eq!(pictures.len(), 12);
    let frames = decode(&extradata, &pictures, DecodeLimits::new()).unwrap();
    assert!(frames.iter().flat_map(raw).collect::<Vec<_>>() == expected);
    let mut timestamps: Vec<_> = frames.iter().map(|f| f.pts().unwrap()).collect();
    assert!(!timestamps.is_sorted(), "the stream has to reorder");
    timestamps.sort_unstable();
    assert!(timestamps.into_iter().eq(0..12));

    let mut decoder = Decoder::open(Codec::Hevc, &extradata, DecodeLimits::new()).unwrap();
    decoder.send_packet(&pictures[0], None).unwrap();
    decoder.reset();
    decoder.send_packet(&pictures[0], None).unwrap();
    decoder.flush().unwrap();
    decoder.flush().unwrap();
    let frame = decoder.receive_frame().unwrap().expect("the first picture");
    assert_eq!(frame.pts(), None);
    assert!(frame.planes() == frames[0].planes());
    assert_eq!(decoder.receive_frame().unwrap(), None);
}

#[test]
fn colour_comes_from_the_stream() {
    if !available() {
        return;
    }
    let colour = |x265: &str| {
        let (extradata, pictures) = split(&encode("yuv420p", "64x64", "1", x265));
        decode(&extradata, &pictures, DecodeLimits::new()).unwrap()[0].colour()
    };
    let stated = colour("range=full:colorprim=smpte432:transfer=iec61966-2-1:colormatrix=bt709");
    assert!(stated.full_range);
    assert_eq!(stated.color_primaries, 12);
    assert_eq!(stated.transfer_characteristics, 13);
    assert_eq!(stated.matrix_coefficients, 1);
    let silent = colour("keyint=1");
    assert!(!silent.full_range);
    assert_eq!(silent.matrix_coefficients, 2);
}

#[test]
fn limits_hold_before_a_picture_is_decoded() {
    if !available() {
        return;
    }
    let (extradata, pictures) = split(&encode("yuv420p", "130x98", "1", "keyint=1"));
    let open = |limits| Decoder::open(Codec::Hevc, &extradata, limits);
    let limits = DecodeLimits::new();
    // The size after cropping counts, so exactly that much is enough.
    let exact = limits
        .with_max_width(130)
        .with_max_height(98)
        .with_max_pixels(130 * 98)
        .with_max_image_bytes(130 * 98 * 3);
    assert_eq!(decode(&extradata, &pictures, exact).unwrap().len(), 1);
    for refused in [
        exact.with_max_width(129),
        exact.with_max_height(97),
        exact.with_max_pixels(130 * 98 - 1),
        exact.with_max_image_bytes(130 * 98 * 3 - 1),
    ] {
        let error = open(refused).unwrap_err();
        assert!(
            matches!(&error, LibavError::LimitExceeded { reason, .. } if reason.contains("130x98")),
            "{error}"
        );
    }

    // A small crop does not hide a large picture.
    let stream = encode("yuv420p", "1024x1024", "1", "keyint=1");
    let filter = "hevc_metadata=crop_right=1008:crop_bottom=1008";
    let stream = ffmpeg(
        &[
            "-f", "hevc", "-i", "pipe:0", "-c", "copy", "-bsf:v", filter, "-f", "hevc",
        ],
        &stream,
    );
    let (cropped, _) = split(&stream);
    let small = limits.with_max_pixels(16 * 16);
    let error = Decoder::open(Codec::Hevc, &cropped, small).unwrap_err();
    assert!(
        matches!(&error, LibavError::LimitExceeded { reason, .. } if reason.contains("1024x1024")),
        "{error}"
    );

    // Nor does a packet that brings its own, larger size get past them, whether the
    // configuration states a size or not.
    let large = encode("yuv420p", "512x512", "1", "keyint=1");
    for configured in [&extradata[..], &[]] {
        let error = decode(configured, std::slice::from_ref(&large), exact).unwrap_err();
        assert!(
            matches!(&error, LibavError::LimitExceeded { reason, .. } if reason.contains("512x512")),
            "{error}"
        );
        assert_eq!(
            decode(configured, std::slice::from_ref(&large), limits)
                .unwrap()
                .len(),
            1
        );
    }
}

/// After a refusal nothing else gets in, until a reset makes room for a size that fits.
#[test]
fn a_refused_size_stays_refused() {
    if !available() {
        return;
    }
    let small = encode("yuv420p", "128x64", "1", "keyint=1");
    let large = encode("yuv420p", "512x512", "1", "keyint=1");
    let mut decoder =
        Decoder::open(Codec::Hevc, &[], DecodeLimits::new().with_max_width(128)).unwrap();
    for _ in 0..3 {
        for _ in 0..2 {
            let error = decoder.send_packet(&large, None).unwrap_err();
            assert!(matches!(error, LibavError::LimitExceeded { .. }), "{error}");
        }
        let error = decoder.send_packet(&small, None).unwrap_err();
        assert!(matches!(error, LibavError::LimitExceeded { .. }), "{error}");
        decoder.reset();
        decoder.send_packet(&small, None).unwrap();
        decoder.flush().unwrap();
        let frame = decoder.receive_frame().unwrap().expect("a picture");
        assert_eq!((frame.width(), frame.height()), (128, 64));
        decoder.reset();
    }
}

/// No input may crash the process or return a picture past the limits.
#[test]
fn malformed_streams_are_refused_or_decoded_within_the_limits() {
    if !available() {
        return;
    }
    let stream = encode("yuv422p10le", "130x98", "2", "scaling-list=default");
    let (extradata, pictures) = split(&stream);
    let limits = DecodeLimits::new().with_max_pixels(1 << 16);

    assert!(Decoder::open(Codec::Hevc, &[0xff; 100], limits).is_err());
    assert!(decode(&extradata, &[vec![]], limits).is_err());
    assert!(decode(&extradata, &[vec![0; 100]], limits).map_or(true, |f| f.is_empty()));

    // xorshift, so that a failure repeats.
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % below as u64) as usize
    };
    let mut decoded = 0;
    for round in 0..600 {
        let (mut extradata, mut pictures) = (extradata.clone(), pictures.clone());
        let target = match round % 3 {
            0 => &mut extradata,
            1 => &mut pictures[0],
            _ => &mut pictures[1],
        };
        for _ in 0..=random(4) {
            let at = random(target.len());
            target[at] ^= 1 << random(8);
        }
        if random(4) == 0 {
            target.truncate(random(target.len()) + 1);
        }
        for frame in decode(&extradata, &pictures, limits).unwrap_or_default() {
            assert!(u64::from(frame.width()) * u64::from(frame.height()) <= 1 << 16);
            decoded += 1;
        }
    }
    eprintln!("{decoded} frames came out of 600 damaged streams");
}

/// Decoders on several threads do not disturb each other.
#[test]
fn decoders_run_in_parallel() {
    if !available() {
        return;
    }
    let (extradata, pictures) = split(&encode("yuv420p", "128x64", "1", "keyint=1"));
    let expected = decode(&extradata, &pictures, DecodeLimits::new()).unwrap();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for _ in 0..10 {
                    let frames = decode(&extradata, &pictures, DecodeLimits::new());
                    assert!(frames.unwrap() == expected);
                }
            });
        }
    });
}
