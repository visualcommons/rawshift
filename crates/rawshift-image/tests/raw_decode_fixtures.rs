#![cfg(feature = "experimental")]
//! Integration tests for RAW format decoding from on-disk fixture files.
//!
//! These tests load real RAW image files from `test_data/<Make>/<Model>/` and verify
//! format detection, metadata extraction, and raw decoding. A test skips when its
//! file is not present, unless `RAWSHIFT_REQUIRE_FIXTURES` is set.
//!
//! See TEST_FIXTURES.md for how to source test data files.

mod common;

use common::{load_ground_truth, open_fixture, test_fixture_path};
use rawshift_image::formats::RawFile;
use rawshift_image::processing::{BayerAlgorithm, DemosaicMethod, ProcessingOptions};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::BufReader;

// ============================================================================
// Sony ARW Tests
// ============================================================================

#[test]
fn arw_format_detection() {
    let Some(reader) = open_fixture("SONY/ILCE-6700/_JIC7790.ARW") else {
        return;
    };
    let raw = RawFile::open(reader).unwrap();
    assert!(matches!(raw, RawFile::Arw(_)), "Should detect as ARW");
}

#[test]
fn arw_metadata_extraction() {
    let Some(reader) = open_fixture("SONY/ILCE-6700/_JIC7790.ARW") else {
        return;
    };
    let gt =
        load_ground_truth(&test_fixture_path("SONY/ILCE-6700/_JIC7790/expected.json")).unwrap();
    let raw = RawFile::open(reader).unwrap();
    let meta = raw.metadata();

    if let Some(ref camera_info) = gt.camera_info {
        assert!(
            meta.camera.make.contains(&camera_info.make),
            "Make should contain '{}', got '{}'",
            camera_info.make,
            meta.camera.make
        );
        assert!(
            meta.camera.model.contains(&camera_info.model)
                || camera_info.model.contains(&meta.camera.model),
            "Model should match '{}', got '{}'",
            camera_info.model,
            meta.camera.model
        );
    }
}

#[test]
fn arw_decode_raw_dimensions() {
    let Some(reader) = open_fixture("SONY/ILCE-6700/_JIC7790.ARW") else {
        return;
    };
    let gt =
        load_ground_truth(&test_fixture_path("SONY/ILCE-6700/_JIC7790/expected.json")).unwrap();
    let mut raw = RawFile::open(reader).unwrap();

    if let RawFile::Arw(ref mut arw) = raw {
        let raw_image = arw.decode_raw().unwrap();
        assert_eq!(
            raw_image.size().width(),
            gt.primary_raw_frame.width,
            "ARW raw width mismatch"
        );
        assert_eq!(
            raw_image.size().height(),
            gt.primary_raw_frame.height,
            "ARW raw height mismatch"
        );
    } else {
        panic!("Expected ARW format");
    }
}

/// Decodes `SONY/<name>.ARW` and compares every sample with LibRaw's.
fn assert_arw_matches_libraw(name: &str, compression: u16) {
    let Some(reader) = open_fixture(&format!("SONY/{name}.ARW")) else {
        return;
    };
    let gt = load_ground_truth(&test_fixture_path(&format!("SONY/{name}/expected.json"))).unwrap();
    assert_eq!(gt.primary_raw_frame.compression, compression);
    let expected = gt.decoded.expect("expected.json has a `decoded` block");
    let levels = gt.levels.expect("expected.json has a `levels` block");

    let image = RawFile::open(reader).unwrap().decode_raw().unwrap();
    assert_eq!(image.size().width(), expected.width);
    assert_eq!(image.size().height(), expected.height);
    assert_eq!(image.bit_depth(), gt.primary_raw_frame.bit_depth);
    assert_eq!(image.black_levels()[..], levels.black_level[..]);
    assert_eq!(image.white_level(), levels.white_level);

    let bytes: Vec<u8> = image.data.iter().flat_map(|v| v.to_le_bytes()).collect();
    assert_eq!(
        format!("{:x}", Sha256::digest(&bytes)),
        expected.sha256_u16le,
        "{name} differs from {}",
        expected.decoder
    );
}

#[test]
fn arw_lossless_matches_libraw() {
    assert_arw_matches_libraw("ILCE-6700/_JIC7790", 7);
    assert_arw_matches_libraw("ILCE-6700/_JIC7792", 7);
}

#[test]
fn arw_uncompressed_matches_libraw() {
    assert_arw_matches_libraw("ILCE-7M4/ILCE-7M4_DSC06678", 1);
}

#[test]
fn arw_lossy_matches_libraw() {
    assert_arw_matches_libraw("ILCE-7M4/ILCE-7M4_DSC06681", 32767);
}

/// Bilinear averages samples and never clamps to the white level, so the default
/// algorithm has to keep highlights about as bright as it does.
#[test]
fn arw_default_development_keeps_highlights() {
    // The 99.9th percentile of green, which the default colour matrix saturates
    // least of the three channels.
    let green_highlight = |name: &str, options: &ProcessingOptions| {
        let reader = open_fixture(&format!("SONY/{name}.ARW"))?;
        let image = RawFile::open(reader).unwrap().process(options).unwrap();
        let mut green: Vec<u16> = image.data().iter().skip(1).step_by(3).copied().collect();
        let rank = (green.len() - 1) * 999 / 1000;
        Some(*green.select_nth_unstable(rank).1)
    };
    let default = ProcessingOptions::default();
    let bilinear =
        ProcessingOptions::new().demosaic(DemosaicMethod::Bayer(BayerAlgorithm::Bilinear));

    for name in [
        "ILCE-6700/_JIC7790",
        "ILCE-6700/_JIC7792",
        "ILCE-7M4/ILCE-7M4_DSC06678",
        "ILCE-7M4/ILCE-7M4_DSC06681",
    ] {
        let Some(expected) = green_highlight(name, &bilinear) else {
            continue;
        };
        let actual = green_highlight(name, &default).unwrap();
        // Clipping at a quarter of the range left at most 74% of it.
        assert!(
            f64::from(actual) >= 0.95 * f64::from(expected),
            "{name}: highlights at {actual}, but Bilinear has {expected}"
        );
    }
}

/// At the default effort and this quality, the 4x4 prediction modes of both photographs
/// outgrow the 19-bit size field of VP8's control partition, so the encoder has to
/// replace some of them.
#[cfg(feature = "webp-encode")]
#[test]
fn arw_exports_to_lossy_webp_at_high_quality() {
    use rawshift_image::formats::encode_rgb_image_to_vec;
    use rawshift_image::formats::export::EncodeOptions;

    for name in ["_JIC7790", "_JIC7792"] {
        let Some(reader) = open_fixture(&format!("SONY/ILCE-6700/{name}.ARW")) else {
            continue;
        };
        let mut raw = RawFile::open(reader).unwrap();
        let metadata = raw.metadata();
        let image = raw.process(&ProcessingOptions::default()).unwrap();

        let mut options = EncodeOptions::webp_lossy();
        if let EncodeOptions::WebP(config) = &mut options {
            config.quality = 95;
        }
        let encoded = encode_rgb_image_to_vec(&image, &metadata, &options)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(&encoded[8..12], b"WEBP", "{name}");
    }
}

/// The expected values are the ones ExifTool reads from the same files.
#[test]
fn arw_lens_correction_metadata() {
    let correction = |filename: &str| {
        let metadata = RawFile::open(open_fixture(filename)?).unwrap().metadata();
        Some(metadata.sony_lens_correction)
    };

    let Some(apsc) = correction("SONY/ILCE-6700/_JIC7790.ARW") else {
        return;
    };
    assert_eq!(apsc.vignetting_mode, Some(272));
    assert_eq!(apsc.chromatic_aberration_mode, Some(1));
    assert_eq!(apsc.distortion_mode, Some(1));
    let vignetting = apsc.vignetting.as_ref().unwrap();
    assert_eq!(vignetting.count(), 11);
    assert_eq!(
        vignetting.coefficients(),
        [0, 256, 544, 960, 1536, 2304, 3360, 4928, 6688, 8448, 10048]
    );
    // The count covers both channels.
    assert_eq!(apsc.chromatic_aberration.as_ref().unwrap().count(), 22);
    let (red, blue) = apsc.red_blue().unwrap();
    assert_eq!(red, [384, 384, 384, 384, 384, 384, 256, 256, 256, 128, 128]);
    assert_eq!(
        blue,
        [-128, -128, -128, -128, -128, -128, -128, -128, -128, 0, 0]
    );
    let distortion = apsc.distortion.as_ref().unwrap();
    assert_eq!(distortion.count(), 11);
    assert_eq!(
        distortion.coefficients(),
        [7, 11, 25, 54, 97, 151, 223, 309, 417, 546, 704]
    );

    let Some(fixed_by_lens) = correction("SONY/ILCE-7M4/ILCE-7M4_DSC06678.ARW") else {
        return;
    };
    assert_eq!(fixed_by_lens.distortion_mode, Some(17));
    assert_eq!(
        fixed_by_lens.distortion.unwrap().coefficients(),
        [-2, 0, 3, 5, 9, 13, 17, 22, 26, 30, 33]
    );
}

// ============================================================================
// Apple DNG (ProRAW) Tests
// ============================================================================

#[test]
fn dng_format_detection() {
    let Some(reader) = open_fixture("Apple/iPhone_12_Pro/iPhone_12_Pro.DNG") else {
        return;
    };
    let raw = RawFile::open(reader).unwrap();
    assert!(matches!(raw, RawFile::Dng(_)), "Should detect as DNG");
}

#[test]
fn dng_metadata_extraction() {
    let Some(reader) = open_fixture("Apple/iPhone_12_Pro/iPhone_12_Pro.DNG") else {
        return;
    };
    let gt = load_ground_truth(&test_fixture_path(
        "Apple/iPhone_12_Pro/iPhone_12_Pro/expected.json",
    ))
    .unwrap();
    let raw = RawFile::open(reader).unwrap();
    let meta = raw.metadata();

    if let Some(ref camera_info) = gt.camera_info {
        assert!(
            meta.camera.make.contains(&camera_info.make),
            "Make should contain '{}', got '{}'",
            camera_info.make,
            meta.camera.make
        );
        assert!(
            meta.camera.model.contains(&camera_info.model)
                || camera_info.model.contains(&meta.camera.model),
            "Model should match '{}', got '{}'",
            camera_info.model,
            meta.camera.model
        );
    }
}

// ============================================================================
// Canon CR2 Tests (requires sourced fixture)
// ============================================================================

#[test]
fn cr2_format_detection() {
    // CR2 fixture: place a Canon CR2 file at test_data/Canon/<Model>/<file>.CR2
    // and run scripts/organize_test_data.py to set up fixtures.
    //
    // Look for any CR2 file in test_data/
    let cr2_path = find_test_file_by_extension("CR2");
    let path = match cr2_path {
        Some(p) => p,
        None => {
            eprintln!("Skipping CR2 test: no .CR2 file found in test_data/");
            return;
        }
    };
    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);
    let raw = RawFile::open(reader).unwrap();
    assert!(matches!(raw, RawFile::Cr2(_)), "Should detect as CR2");
}

// ============================================================================
// Canon CR3 Tests (requires sourced fixture)
// ============================================================================

#[test]
fn cr3_format_detection() {
    let cr3_path = find_test_file_by_extension("CR3");
    let path = match cr3_path {
        Some(p) => p,
        None => {
            eprintln!("Skipping CR3 test: no .CR3 file found in test_data/");
            return;
        }
    };
    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);
    let raw = RawFile::open(reader).unwrap();
    assert!(matches!(raw, RawFile::Cr3(_)), "Should detect as CR3");
}

// ============================================================================
// Canon CRW Tests (requires sourced fixture)
// ============================================================================

#[test]
fn crw_format_detection() {
    let crw_path = find_test_file_by_extension("CRW");
    let path = match crw_path {
        Some(p) => p,
        None => {
            eprintln!("Skipping CRW test: no .CRW file found in test_data/");
            return;
        }
    };
    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);
    let raw = RawFile::open(reader).unwrap();
    assert!(matches!(raw, RawFile::Crw(_)), "Should detect as CRW");
}

// ============================================================================
// Nikon NEF Tests (requires sourced fixture)
// ============================================================================

#[test]
fn nef_format_detection() {
    let nef_path = find_test_file_by_extension("NEF");
    let path = match nef_path {
        Some(p) => p,
        None => {
            eprintln!("Skipping NEF test: no .NEF file found in test_data/");
            return;
        }
    };
    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);
    let raw = RawFile::open(reader).unwrap();
    assert!(matches!(raw, RawFile::Nef(_)), "Should detect as NEF");
}

// ============================================================================
// Fujifilm RAF Tests (requires sourced fixture)
// ============================================================================

#[test]
fn raf_format_detection() {
    let raf_path = find_test_file_by_extension("RAF");
    let path = match raf_path {
        Some(p) => p,
        None => {
            eprintln!("Skipping RAF test: no .RAF file found in test_data/");
            return;
        }
    };
    let file = File::open(&path).unwrap();
    let reader = BufReader::new(file);
    let raw = RawFile::open(reader).unwrap();
    assert!(matches!(raw, RawFile::Raf(_)), "Should detect as RAF");
}

// ============================================================================
// Helpers
// ============================================================================

/// Search recursively under test_data/ for any file with the given extension.
fn find_test_file_by_extension(ext: &str) -> Option<std::path::PathBuf> {
    let test_data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test_data");
    if !test_data.exists() {
        return None;
    }
    find_recursive(&test_data, ext)
}

fn find_recursive(dir: &std::path::Path, ext: &str) -> Option<std::path::PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_recursive(&path, ext) {
                return Some(found);
            }
        } else if let Some(file_ext) = path.extension()
            && file_ext.eq_ignore_ascii_case(ext)
        {
            return Some(path);
        }
    }
    None
}
