#![cfg(feature = "experimental")]
//! Integration tests for RAW format decoding from on-disk fixture files.
//!
//! These tests load real RAW image files from `test_data/<Make>/<Model>/` and verify
//! format detection, metadata extraction, and raw decoding. A test skips when its
//! file is not present, unless `RAWSHIFT_REQUIRE_FIXTURES` is set.
//!
//! See TEST_FIXTURES.md for how to source test data files.

mod common;

use common::{GroundTruth, load_ground_truth, open_fixture, test_fixture_path};
use rawshift_image::core::image::Dimensions;
use rawshift_image::formats::RawFile;
use rawshift_image::processing::{BayerAlgorithm, DemosaicMethod, ProcessingOptions};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::BufReader;

/// The hash that `expected.json` states for decoded samples.
fn sha256_u16le(samples: &[u16]) -> String {
    let bytes: Vec<u8> = samples.iter().flat_map(|v| v.to_le_bytes()).collect();
    format!("{:x}", Sha256::digest(&bytes))
}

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

    assert_eq!(
        sha256_u16le(&image.data),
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

/// `expected.json` holds no hash of these samples, which are demosaiced. LibRaw 0.22.3
/// decoded the ones of the iPhone, and libjxl's `djxl` 0.11.2 those of the Samsung,
/// which LibRaw cannot unpack.
#[test]
fn dng_linear_raw_matches_independent_decoders() {
    for (path, size, sha256) in [
        (
            "Apple/iPhone_12_Pro/iPhone_12_Pro.DNG",
            (4032, 3024),
            "a0b3e0b5c2b1014e1b6c370ed6989918eb5a75a7777f9f3277dfc1a8707dcdfb",
        ),
        (
            "samsung/SM-S901E/SM-S901E_JXL.DNG",
            (4000, 3000),
            "58cd5a2fb508844b69cada01180bfdea03c4a14036a0281df7d3556fb2916c4d",
        ),
    ] {
        let Some(reader) = open_fixture(path) else {
            continue;
        };
        let RawFile::Dng(mut dng) = RawFile::open(reader).unwrap() else {
            panic!("{path} should detect as DNG");
        };
        let image = dng.decode_linear_raw().unwrap();
        assert_eq!((image.width(), image.height()), size, "{path}");
        assert_eq!(sha256_u16le(image.data()), sha256, "{path}");
    }
}

// ============================================================================
// Canon, Nikon, and Fujifilm Tests
// ============================================================================

/// Opens `path` and checks the RAW family and the camera.
fn open_camera_file(path: &str, format: &str) -> Option<(RawFile<BufReader<File>>, GroundTruth)> {
    let reader = open_fixture(path)?;
    let (stem, _) = path.rsplit_once('.').unwrap();
    let gt = load_ground_truth(&test_fixture_path(&format!("{stem}/expected.json"))).unwrap();
    let raw = RawFile::open(reader).unwrap_or_else(|error| panic!("{path}: {error}"));
    let family = match raw {
        RawFile::Cr2(_) => "CR2",
        RawFile::Cr3(_) => "CR3",
        RawFile::Crw(_) => "CRW",
        RawFile::Nef(_) => "NEF",
        RawFile::Raf(_) => "RAF",
        _ => "another format",
    };
    assert_eq!(family, format, "{path}");
    let metadata = raw.metadata();
    let camera = gt.camera_info.as_ref().unwrap();
    assert_eq!(metadata.camera.make, camera.make, "{path}");
    assert_eq!(metadata.camera.model, camera.model, "{path}");
    Some((raw, gt))
}

fn assert_sensor(path: &str, size: Dimensions, bit_depth: u8, gt: &GroundTruth) {
    let expected = &gt.primary_raw_frame;
    assert_eq!(size.width(), expected.width, "{path}");
    assert_eq!(size.height(), expected.height, "{path}");
    assert_eq!(bit_depth, expected.bit_depth, "{path}");
}

/// Decodes `path` and compares every sensor sample with LibRaw's, borders included.
fn assert_matches_libraw(path: &str, format: &str) {
    let Some((mut raw, gt)) = open_camera_file(path, format) else {
        return;
    };
    let expected = gt
        .decoded
        .as_ref()
        .expect("expected.json has a `decoded` block");
    let image = raw
        .decode_raw()
        .unwrap_or_else(|error| panic!("{path}: {error}"));
    assert_sensor(path, image.size(), image.bit_depth(), &gt);
    let cfa_pattern = match image.xtrans_pattern() {
        Some(_) => None,
        None => Some(image.cfa_pattern().to_array().to_vec()),
    };
    assert_eq!(cfa_pattern, gt.primary_raw_frame.cfa_pattern, "{path}");
    assert_eq!(
        sha256_u16le(&image.data),
        expected.sha256_u16le,
        "{path} differs from {}",
        expected.decoder
    );
}

#[test]
fn cr2_matches_libraw() {
    for path in [
        "Canon/Canon_EOS_5D_Mark_II/EOS_5D_Mark_II_RAW.CR2",
        "Canon/Canon_EOS_80D/EOS_80D_RAW.CR2",
    ] {
        assert_matches_libraw(path, "CR2");
    }
}

/// sRaw holds YCbCr, not sensor samples.
#[test]
fn cr2_sraw_is_unsupported() {
    let path = "Canon/Canon_EOS_5D_Mark_II/EOS_5D_Mark_II_sRAW1.CR2";
    let Some((mut raw, _)) = open_camera_file(path, "CR2") else {
        return;
    };
    let error = raw.decode_raw().unwrap_err();
    assert!(error.is_unsupported(), "{error}");
}

/// No pixel decode yet: rawshift#157.
#[test]
fn cr3_metadata() {
    for path in [
        "Canon/Canon_EOS_M50/EOS_M50_RAW.CR3",
        "Canon/Canon_EOS_M50/EOS_M50_CRAW.CR3",
        "Canon/Canon_EOS_R6/EOS_R6_RAW.CR3",
        "Canon/Canon_EOS_R6/EOS_R6_CRAW_crop.CR3",
    ] {
        let Some((raw, gt)) = open_camera_file(path, "CR3") else {
            return;
        };
        let RawFile::Cr3(file) = &raw else {
            unreachable!()
        };
        let metadata = file.metadata().unwrap();
        // The track states the picture, which leaves out borders of the sensor.
        let size = metadata.sensor_size.unwrap();
        assert!(size.width() <= gt.primary_raw_frame.width, "{path}");
        assert!(size.height() <= gt.primary_raw_frame.height, "{path}");
        assert_eq!(metadata.bit_depth, gt.primary_raw_frame.bit_depth, "{path}");
        let end = metadata.raw_data_offset + metadata.raw_data_size;
        assert!(metadata.raw_data_size > 0 && end <= gt.file_size, "{path}");
    }
}

/// No pixel decode yet: rawshift#158.
#[test]
fn crw_metadata() {
    for path in [
        "Canon/Canon_EOS_D30/EOS_D30.CRW",
        "Canon/Canon_EOS_10D/EOS_10D_table2.CRW",
        "Canon/Canon_PowerShot_G5/PowerShot_G5.CRW",
        "Canon/Canon_PowerShot_G6/PowerShot_G6.CRW",
    ] {
        let Some((raw, gt)) = open_camera_file(path, "CRW") else {
            return;
        };
        let RawFile::Crw(file) = &raw else {
            unreachable!()
        };
        let metadata = file.metadata().unwrap();
        assert_sensor(path, metadata.sensor_size, metadata.bit_depth, &gt);
    }
}

#[test]
fn nef_uncompressed_matches_libraw() {
    for name in [
        "NIKON_D300/D300_12bit_uncompressed",
        "NIKON_D300/D300_14bit_uncompressed",
        "NIKON_Z_6/Z_6_14bit_uncompressed",
    ] {
        assert_matches_libraw(&format!("NIKON_CORPORATION/{name}.NEF"), "NEF");
    }
}

#[test]
fn nef_lossless_matches_libraw() {
    for name in [
        "NIKON_D300/D300_12bit_lossless",
        "NIKON_D300/D300_14bit_lossless",
        "NIKON_Z_6/Z_6_14bit_lossless",
    ] {
        assert_matches_libraw(&format!("NIKON_CORPORATION/{name}.NEF"), "NEF");
    }
}

#[test]
fn nef_lossy_matches_libraw() {
    for name in ["NIKON_D300/D300_12bit_lossy", "NIKON_D300/D300_14bit_lossy"] {
        assert_matches_libraw(&format!("NIKON_CORPORATION/{name}.NEF"), "NEF");
    }
}

/// The Z 6 states its black level, and the D300 has subtracted it.
#[test]
fn nef_black_levels() {
    for (name, black_level) in [
        ("NIKON_D300/D300_14bit_lossless", 0),
        ("NIKON_Z_6/Z_6_14bit_lossless", 1008),
    ] {
        let path = format!("NIKON_CORPORATION/{name}.NEF");
        let Some((raw, _)) = open_camera_file(&path, "NEF") else {
            return;
        };
        assert_eq!(
            raw.metadata().image.black_levels,
            [black_level; 4],
            "{path}"
        );
    }
}

#[test]
fn raf_uncompressed_matches_libraw() {
    assert_matches_libraw("FUJIFILM/X-A1/X-A1_12bit_uncompressed.RAF", "RAF");
    assert_matches_libraw("FUJIFILM/X-T2/X-T2_uncompressed.RAF", "RAF");
}

#[test]
fn raf_lossless_matches_libraw() {
    assert_matches_libraw("FUJIFILM/X-T2/X-T2_lossless.RAF", "RAF");
    assert_matches_libraw("FUJIFILM/X-T4/X-T4_lossless.RAF", "RAF");
}

#[test]
fn raf_lossy_matches_libraw() {
    assert_matches_libraw("FUJIFILM/X-T4/X-T4_lossy.RAF", "RAF");
}

/// The expected values are the ones ExifTool reads from the same files.
#[test]
fn raf_black_levels() {
    for (name, black_level) in [
        ("X-A1/X-A1_12bit_uncompressed", 255),
        ("X-T2/X-T2_uncompressed", 1020),
        ("X-T4/X-T4_lossy", 1022),
    ] {
        let path = format!("FUJIFILM/{name}.RAF");
        let Some((raw, _)) = open_camera_file(&path, "RAF") else {
            return;
        };
        assert_eq!(
            raw.metadata().image.black_levels,
            [black_level; 4],
            "{path}"
        );
    }
}
