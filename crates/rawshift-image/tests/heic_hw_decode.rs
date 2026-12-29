//! End-to-end HEIC hardware decode: `HeicFile::decode_primary` through
//! gamut-heic's pipeline into the rawshift-hwdec VAAPI backend (#29), on a
//! real GPU.
//!
//! Gated twice: compiled only with the `hw` feature, and each test skips
//! gracefully (eprintln + return) when no hardware HEVC decoder is usable at
//! runtime or the local fixture is missing — CI without a GPU stays green,
//! while a machine with a working VAAPI/VideoToolbox/MediaCodec driver
//! asserts real pixels.
//!
//! They also skip in a build with the `libav` feature, where FFmpeg would decode
//! what the GPU fails on and hide the failure. `mise run test:hw` builds them
//! without it.
//!
//! Fixture: `test_data/standard/heic/test_64x64.heic` (locally generated,
//! gitignored). Regenerate with libheif + ffmpeg:
//!
//! ```sh
//! ffmpeg -f lavfi -i testsrc2=size=64x64:duration=1:rate=1 -frames:v 1 /tmp/test64.png
//! heif-enc --thumb 32 -o test_data/standard/heic/test_64x64.heic /tmp/test64.png
//! ```
//!
//! `RAWSHIFT_CAMERA_FILES` names a directory of camera files. Each `.heic`, `.heif`, and
//! `.hif` file in it has to decode on the GPU to the samples that `ffmpeg` decodes in
//! software. With the variable set, a missing decoder is a failure and not a skip.

#![cfg(feature = "hw")]

use gamut_heic::{ChromaSubsampling, HeifContainer, HevcConfig};
use rawshift_hwdec::{
    CodecConfig, DecodeLimits, DecodedFrame, HwCodec, HwDecodeError, PixelFormat,
    StillDecodeRequest,
};
use rawshift_image::error::RawError;
use rawshift_image::formats::{HeicAuxKind, HeicFile, heic_hw_decode_available};
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test_data/standard/heic/test_64x64.heic")
}

macro_rules! hw_fixture_or_skip {
    () => {{
        if cfg!(feature = "libav") {
            eprintln!(
                "Skipping HEIC hardware decode test: with the `libav` feature, \
                 FFmpeg would hide a failure of the GPU"
            );
            return;
        }
        let path = fixture_path();
        let Ok(data) = std::fs::read(&path) else {
            eprintln!(
                "Skipping HEIC hardware decode test: fixture missing at {} \
                 (see module docs for the heif-enc regeneration command)",
                path.display()
            );
            return;
        };
        if !heic_hw_decode_available() {
            eprintln!(
                "Skipping HEIC hardware decode test: no hardware HEVC decoder \
                 usable at runtime on this machine"
            );
            return;
        }
        data
    }};
}

/// The full stack on real hardware: container parse (gamut-heic) → hvcC +
/// payload → rawshift-hwdec VAAPI decode → YCbCr→RGB presentation. Asserts
/// dimensions and plausible content (non-zero variance), not just success.
#[test]
fn heic_primary_hw_decodes_end_to_end_with_real_pixels() {
    let data = hw_fixture_or_skip!();
    let file = HeicFile::open(data).expect("open HEIC fixture");
    let image = file.decode_primary().expect("hardware decode primary");

    assert_eq!(
        (image.width(), image.height()),
        (64, 64),
        "fixture is a 64x64 still"
    );
    let samples = image.data();
    assert_eq!(samples.len(), 64 * 64 * 3);

    // Plausible content: the test image is a colour pattern, so the decoded
    // RGB must have real variance — a blank/garbage surface fails here.
    let mean = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / samples.len() as f64;
    let variance = samples
        .iter()
        .map(|&s| (f64::from(s) - mean).powi(2))
        .sum::<f64>()
        / samples.len() as f64;
    assert!(
        variance > 1000.0,
        "decoded pixels must carry real content (variance {variance:.1}, mean {mean:.1})"
    );
    eprintln!(
        "HEIC end-to-end hardware decode: 64x64 RGB16, mean {mean:.1}, variance {variance:.1}"
    );
}

/// The advertised availability flag and the thumbnail path agree with real
/// hardware behaviour.
#[test]
fn heic_thumbnail_hw_decodes_when_listed() {
    let data = hw_fixture_or_skip!();
    let file = HeicFile::open(data).expect("open HEIC fixture");
    let has_thumb = file
        .aux_images()
        .iter()
        .any(|aux| aux.kind == HeicAuxKind::Thumbnail);
    let thumb = file.thumbnail().expect("thumbnail decode must not error");
    assert_eq!(
        has_thumb,
        thumb.is_some(),
        "thumbnail() must agree with aux listing under a real decoder"
    );
    if let Some(thumb) = thumb {
        assert!(thumb.width() > 0 && thumb.height() > 0);
        eprintln!(
            "HEIC thumbnail hardware decode: {}x{}",
            thumb.width(),
            thumb.height()
        );
    }
}

/// Every coded picture of a camera file against ffmpeg's software decoder: tiles,
/// thumbnails, and auxiliary images, each on its own. Then the file as a caller decodes it.
#[test]
fn camera_files_match_ffmpegs_software_decoder() {
    let Some(directory) = std::env::var_os("RAWSHIFT_CAMERA_FILES") else {
        eprintln!("Skipping HEIC camera files: RAWSHIFT_CAMERA_FILES is not set");
        return;
    };
    if cfg!(feature = "libav") {
        eprintln!("Skipping HEIC camera files: FFmpeg would hide a failure of the GPU");
        return;
    }
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&directory)
        .expect("RAWSHIFT_CAMERA_FILES is a directory")
        .map(|entry| entry.expect("reads the directory").path())
        .filter(|path| {
            let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
            ["heic", "heif", "hif"]
                .iter()
                .any(|&known| extension == known)
        })
        .collect();
    paths.sort();
    if paths.is_empty() {
        eprintln!("Skipping HEIC camera files: there is none in {directory:?}");
        return;
    }
    assert!(heic_hw_decode_available(), "no hardware decodes HEVC here");
    for path in &paths {
        compare_with_ffmpeg(path);
    }
}

fn compare_with_ffmpeg(path: &Path) {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let data = std::fs::read(path).expect("reads the file");
    let container = HeifContainer::parse(&data).expect("a HEIF file");
    let mut decoder = rawshift_hwdec::decoder(HwCodec::Hevc).expect("available");

    let (mut exact, mut refused) = (0, Vec::new());
    for item in container.image().items() {
        let Some((b"hvcC", record)) = item.codec_configuration() else {
            continue;
        };
        let config = HevcConfig::parse(record).expect("a configuration record");
        let payload = &item.as_isobmff_item().payload;
        let result = decoder.decode_still(&StillDecodeRequest {
            config: CodecConfig::Hvcc(record),
            payload,
            width: 0,
            height: 0,
            bit_depth: config.bit_depth_luma(),
            chroma: config.chroma_subsampling(),
            limits: DecodeLimits::new(),
        });
        let id = item.id();
        let frame = match result {
            Ok(frame) => frame,
            // Every GPU with HEVC takes 4:2:0 of 8 bits, but not every one takes the rest.
            Err(HwDecodeError::Unavailable { reason, .. })
                if config.chroma_subsampling() != ChromaSubsampling::Cs420
                    || config.bit_depth_luma() != 8 =>
            {
                refused.push(format!("item {id}: {reason}"));
                continue;
            }
            Err(error) => panic!("{name}, item {id}: {error}"),
        };
        let mut stream = Vec::new();
        config
            .annex_b(payload, &mut stream)
            .expect("a sound payload");
        let expected = decode_in_software(&stream);
        let mut actual = planar(&frame);
        if config.chroma_subsampling() == ChromaSubsampling::Cs400 {
            // The surface has chroma all the same, which rawshift does not read.
            let sample_bytes = frame.format().bytes_per_sample();
            actual.truncate(frame.width() as usize * frame.height() as usize * sample_bytes);
        }
        assert_eq!(actual.len(), expected.len(), "{name}, item {id}: the size");
        let differing = actual.iter().zip(&expected).filter(|(a, b)| a != b).count();
        assert_eq!(
            differing,
            0,
            "{name}, item {id}: bytes of {} that differ",
            actual.len()
        );
        exact += 1;
    }

    let decoded = HeicFile::open(data.clone())
        .expect("opens")
        .decode_primary();
    match decoded {
        Ok(image) => eprintln!(
            "{name}: {exact} pictures are exact, {}x{} as a whole",
            image.width(),
            image.height()
        ),
        Err(error @ RawError::HwDecoderUnavailable { .. }) if !refused.is_empty() => {
            eprintln!("{name}: {exact} pictures are exact, not decoded as a whole: {error}");
        }
        Err(error) => panic!("{name}: {error}"),
    }
    refused.dedup_by_key(|reason| reason.split_once(": ").map(|(_, why)| why.to_owned()));
    for reason in refused {
        eprintln!("{name}: refused by the GPU: {reason}");
    }
}

/// The planes that ffmpeg decodes one picture to.
fn decode_in_software(stream: &[u8]) -> Vec<u8> {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("heic_hw_decode.h265");
    std::fs::write(&path, stream).expect("writes the stream");
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error", "-nostdin"])
        .args(["-f", "hevc", "-i"])
        .arg(&path)
        .args(["-frames:v", "1", "-f", "rawvideo", "pipe:1"])
        .output()
        .expect("runs ffmpeg");
    let _ = std::fs::remove_file(&path);
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "ffmpeg failed: {log}");
    out.stdout
}

/// The planes of a frame without padding, as ffmpeg writes them.
fn planar(frame: &DecodedFrame) -> Vec<u8> {
    let (width, height) = (frame.width() as usize, frame.height() as usize);
    let (sample_bytes, chroma_rows) = match frame.format() {
        PixelFormat::Nv12 => (1, height.div_ceil(2)),
        PixelFormat::P010 => (2, height.div_ceil(2)),
        PixelFormat::P210 => (2, height),
        other => panic!("{other:?} is not a layout this test reads"),
    };
    let samples = |plane: usize, width: usize, rows: usize| {
        let plane = &frame.planes()[plane];
        let rows = plane.data.chunks(plane.stride).take(rows);
        rows.flat_map(move |row| row[..width * sample_bytes].chunks(sample_bytes))
    };
    let chroma = |component: usize| {
        samples(1, width.next_multiple_of(2), chroma_rows)
            .skip(component)
            .step_by(2)
    };
    samples(0, width, height)
        .chain(chroma(0))
        .chain(chroma(1))
        .flat_map(|sample| match *sample {
            // The low six bits of a word are padding.
            [low, high] => (u16::from_le_bytes([low, high]) >> 6)
                .to_le_bytes()
                .to_vec(),
            _ => sample.to_vec(),
        })
        .collect()
}
