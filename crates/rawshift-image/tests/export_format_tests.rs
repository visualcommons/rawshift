//! Integration tests for image export with metadata embedding.
//!
//! Tests verify that EXIF/ICC/XMP metadata is correctly embedded in exported
//! images, that the in-memory encode entry points work for every format, and
//! that the decode-side color/probe APIs behave as documented. They use a tiny
//! synthetic RGB image to avoid the expensive full RAW decode pipeline.

// Tests are gated on the codecs they use. The imports and helpers they share are
// not, so some go unused in a build without all of these formats.
#![cfg_attr(
    not(all(feature = "jpeg", feature = "png", feature = "webp", feature = "tiff")),
    allow(dead_code, unused_imports, unused_variables)
)]

use rawshift_image::core::RgbImage;
use rawshift_image::core::metadata::ImageMetadata;
use rawshift_image::formats::export::{
    BitDepth, CommonEncodeOptions, EncodeOptions, JpegEncodeConfig, MetadataEmbedOptions,
    PngEncodeConfig, WebPMode, WebpEncodeConfig,
};
use rawshift_image::formats::{encode_rgb_image, encode_rgb_image_to_vec};
use std::fs;
use std::path::PathBuf;

/// 4×4 grey synthetic RGB image (16-bit, tone-mapped already).
fn synthetic_image() -> RgbImage {
    RgbImage::new(4, 4, vec![32768u16; 4 * 4 * 3]).expect("valid RGB buffer")
}

/// Get a temporary file path for test output.
fn temp_path(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("rawshift_test_{}", name));
    path
}

/// `CommonEncodeOptions` with the given metadata-embed flags and default depth.
fn common(embed_exif: bool, embed_icc: bool, embed_xmp: bool) -> CommonEncodeOptions {
    CommonEncodeOptions {
        metadata: MetadataEmbedOptions {
            embed_exif,
            embed_icc,
            embed_xmp,
        },
        bit_depth: BitDepth::Sixteen,
        c2pa_reserve: None,
    }
}

/// Metadata with a value in each EXIF directory (IFD 0, Exif, GPS) and an XMP
/// packet, for round trips checked by [`assert_sample_metadata`].
#[allow(dead_code)] // unused when the formats that check it are compiled out
fn sample_metadata() -> ImageMetadata {
    use rawshift_image::core::metadata::URational;
    let mut metadata = ImageMetadata::default();
    metadata.camera.make = "SONY".into();
    metadata.camera.model = "ILCE-6700".into();
    metadata.image.orientation = Some(6);
    metadata.datetime.modify_date = Some("2025:12:01 14:30:00".into());
    metadata.exif.iso = Some(800);
    metadata.exif.exposure_time = Some(URational::new(1, 250));
    metadata.gps.latitude = Some([40, 44, 0].map(|v| URational::new(v, 1)));
    metadata.gps.latitude_ref = Some('N');
    metadata.xmp = Some(
        b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
          <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/>\
          </x:xmpmeta>"
            .to_vec(),
    );
    metadata
}

/// Assert `read` carries every value of [`sample_metadata`].
fn assert_sample_metadata(read: &ImageMetadata) {
    let written = sample_metadata();
    assert_eq!(read.camera.make, written.camera.make);
    assert_eq!(read.camera.model, written.camera.model);
    assert_eq!(read.image.orientation, written.image.orientation);
    assert_eq!(read.datetime.modify_date, written.datetime.modify_date);
    assert_eq!(read.exif.iso, written.exif.iso);
    assert_eq!(read.exif.exposure_time, written.exif.exposure_time);
    assert_eq!(read.gps.latitude, written.gps.latitude);
    assert_eq!(read.gps.latitude_ref, written.gps.latitude_ref);
    assert_eq!(read.xmp, written.xmp);
}

/// The largest difference between two sample buffers of the same length.
#[allow(dead_code)] // unused when the formats that check it are compiled out
fn max_difference(a: &[u16], b: &[u16]) -> u16 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
}

/// Check if JPEG data contains an EXIF APP1 marker.
fn jpeg_has_exif(data: &[u8]) -> bool {
    for i in 0..data.len().saturating_sub(10) {
        if data[i] == 0xFF
            && data[i + 1] == 0xE1
            && i + 8 < data.len()
            && &data[i + 4..i + 8] == b"Exif"
        {
            return true;
        }
    }
    false
}

/// Check if JPEG data contains an ICC APP2 marker.
fn jpeg_has_icc(data: &[u8]) -> bool {
    for i in 0..data.len().saturating_sub(16) {
        if data[i] == 0xFF
            && data[i + 1] == 0xE2
            && i + 15 < data.len()
            && &data[i + 4..i + 15] == b"ICC_PROFILE"
        {
            return true;
        }
    }
    false
}

fn webp_has_exif(data: &[u8]) -> bool {
    data.windows(4).any(|w| w == b"EXIF")
}

fn webp_has_icc(data: &[u8]) -> bool {
    data.windows(4).any(|w| w == b"ICCP")
}

fn webp_has_xmp(data: &[u8]) -> bool {
    data.windows(4).any(|w| w == b"XMP ")
}

// ============================================================================
// JPEG Export Tests
// ============================================================================

#[cfg(feature = "jpeg-encode")]
mod jpeg_tests {
    use super::*;

    fn jpeg(quality: u8, exif: bool, icc: bool) -> EncodeOptions {
        EncodeOptions::Jpeg(JpegEncodeConfig {
            quality,
            common: common(exif, icc, true),
            ..JpegEncodeConfig::default()
        })
    }

    #[test]
    fn test_jpeg_export_with_exif_enabled() {
        let img = synthetic_image();
        let path = temp_path("export_with_exif.jpg");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &jpeg(85, true, false),
        )
        .expect("Export JPEG");

        let data = fs::read(&path).expect("Read JPEG");
        assert_eq!(&data[0..2], &[0xFF, 0xD8], "Should be valid JPEG");
        assert!(jpeg_has_exif(&data), "JPEG should contain EXIF metadata");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_jpeg_export_with_icc_enabled() {
        let img = synthetic_image();
        let path = temp_path("export_with_icc.jpg");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &jpeg(85, false, true),
        )
        .expect("Export JPEG");

        let data = fs::read(&path).expect("Read JPEG");
        assert!(jpeg_has_icc(&data), "JPEG should contain ICC profile");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_jpeg_export_with_both_exif_and_icc() {
        let img = synthetic_image();
        let path = temp_path("export_with_both.jpg");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &jpeg(90, true, true),
        )
        .expect("Export JPEG");

        let data = fs::read(&path).expect("Read JPEG");
        assert!(jpeg_has_exif(&data), "JPEG should contain EXIF");
        assert!(jpeg_has_icc(&data), "JPEG should contain ICC");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_jpeg_export_without_metadata() {
        let img = synthetic_image();
        let path = temp_path("export_no_meta.jpg");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &jpeg(85, false, false),
        )
        .expect("Export JPEG");

        let data = fs::read(&path).expect("Read JPEG");
        assert!(!jpeg_has_exif(&data), "JPEG should NOT contain EXIF");
        assert!(!jpeg_has_icc(&data), "JPEG should NOT contain ICC");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_jpeg_export_default_options() {
        let img = synthetic_image();
        let path = temp_path("export_default.jpg");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &EncodeOptions::jpeg(),
        )
        .expect("Export JPEG");

        let data = fs::read(&path).expect("Read JPEG");
        assert!(jpeg_has_exif(&data), "Default JPEG should contain EXIF");
        assert!(jpeg_has_icc(&data), "Default JPEG should contain ICC");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_jpeg_quality_affects_file_size() {
        let data: Vec<u16> = (0..64 * 64 * 3)
            .map(|i| ((i * 997) % 65536) as u16)
            .collect();
        let img = RgbImage::new(64, 64, data).expect("valid RGB buffer");

        let low = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &jpeg(30, false, false))
            .expect("Export low quality");
        let high =
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &jpeg(95, false, false))
                .expect("Export high quality");

        assert!(
            high.len() > low.len(),
            "High quality ({}) should be larger than low quality ({})",
            high.len(),
            low.len()
        );
    }

    /// EXIF, ICC, and XMP written by the gamut-jpeg encoder must all read
    /// back through `read_standard_image_metadata` (which extracts them via
    /// `gamut_jpeg::metadata`).
    #[test]
    fn test_jpeg_metadata_roundtrip() {
        use rawshift_image::core::metadata::{CameraInfo, ExifInfo};
        use rawshift_image::formats::{StandardFormat, read_standard_image_metadata};

        let img = synthetic_image();
        let xmp_packet: &[u8] = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
            <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/>\
            </x:xmpmeta>";
        let md = ImageMetadata {
            camera: CameraInfo {
                make: "TestMake".to_string(),
                model: "TestModel".to_string(),
                ..Default::default()
            },
            exif: ExifInfo {
                iso: Some(400),
                ..Default::default()
            },
            xmp: Some(xmp_packet.to_vec()),
            ..Default::default()
        };

        let bytes = encode_rgb_image_to_vec(&img, &md, &jpeg(90, true, true))
            .expect("encode JPEG with metadata");

        let read_md = read_standard_image_metadata(&bytes, StandardFormat::Jpeg);
        assert_eq!(read_md.camera.make, "TestMake", "make round-trip");
        assert_eq!(read_md.camera.model, "TestModel", "model round-trip");
        assert_eq!(read_md.exif.iso, Some(400), "ISO round-trip");
        assert_eq!(
            read_md.xmp.as_deref(),
            Some(xmp_packet),
            "XMP packet round-trip"
        );
        let icc = read_md.icc_profile.expect("ICC profile round-trip");
        assert_eq!(&icc[36..40], b"acsp", "ICC payload must be a profile");
    }
}

// ============================================================================
// WebP Export Tests
// ============================================================================

#[cfg(feature = "webp-encode")]
mod webp_tests {
    use super::*;

    fn webp(exif: bool, icc: bool, xmp: bool) -> WebpEncodeConfig {
        WebpEncodeConfig {
            common: common(exif, icc, xmp),
            ..WebpEncodeConfig::lossy()
        }
    }

    #[test]
    fn test_webp_export_lossy_with_exif() {
        let img = synthetic_image();
        let path = temp_path("export_lossy_exif.webp");

        let opts = EncodeOptions::WebP(webp(true, false, false));
        encode_rgb_image(&img, &ImageMetadata::default(), &path, &opts).expect("Export WebP");

        let data = fs::read(&path).expect("Read WebP");
        assert_eq!(&data[0..4], b"RIFF", "Should start with RIFF");
        assert_eq!(&data[8..12], b"WEBP", "Should have WEBP FourCC");
        assert!(webp_has_exif(&data), "WebP should contain EXIF metadata");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_webp_export_lossless() {
        let img = synthetic_image();
        let path = temp_path("export_lossless.webp");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &EncodeOptions::webp_lossless(),
        )
        .expect("Export lossless WebP");

        let data = fs::read(&path).expect("Read WebP");
        assert_eq!(&data[0..4], b"RIFF", "Should start with RIFF");
        assert_eq!(&data[8..12], b"WEBP", "Should have WEBP FourCC");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_webp_export_without_metadata() {
        let img = synthetic_image();
        let path = temp_path("export_no_meta.webp");

        let opts = EncodeOptions::WebP(webp(false, false, false));
        encode_rgb_image(&img, &ImageMetadata::default(), &path, &opts).expect("Export WebP");

        let data = fs::read(&path).expect("Read WebP");
        assert!(!webp_has_exif(&data), "WebP should NOT contain EXIF");
        assert!(!webp_has_icc(&data), "WebP should NOT contain ICC");
        assert!(!webp_has_xmp(&data), "WebP should NOT contain XMP");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_webp_export_with_icc() {
        let img = synthetic_image();
        let path = temp_path("export_icc.webp");

        let opts = EncodeOptions::WebP(webp(false, true, false));
        encode_rgb_image(&img, &ImageMetadata::default(), &path, &opts).expect("Export WebP");

        let data = fs::read(&path).expect("Read WebP");
        assert!(webp_has_icc(&data), "WebP should contain ICC profile");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_webp_export_with_xmp() {
        let img = synthetic_image();
        let path = temp_path("export_xmp.webp");

        let mut xmp = gamut_xmp::XmpMeta::new();
        xmp.set_text(gamut_xmp::WellKnownNs::Xmp.uri(), "CreatorTool", "rawshift");
        let meta = ImageMetadata {
            xmp: Some(xmp.to_bytes()),
            ..Default::default()
        };

        let opts = EncodeOptions::WebP(webp(false, false, true));
        encode_rgb_image(&img, &meta, &path, &opts).expect("Export WebP");

        let data = fs::read(&path).expect("Read WebP");
        assert!(webp_has_xmp(&data), "WebP should contain XMP metadata");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_webp_metadata_round_trip_through_gamut_bridge() {
        use rawshift_image::core::metadata::{CameraInfo, ExifInfo};
        use rawshift_image::formats::{StandardFormat, read_standard_image_metadata};

        let mut xmp = gamut_xmp::XmpMeta::new();
        xmp.set_text(gamut_xmp::WellKnownNs::Xmp.uri(), "CreatorTool", "rawshift");
        let metadata = ImageMetadata {
            camera: CameraInfo {
                make: "Visual Commons".into(),
                model: "WebP bridge".into(),
                ..Default::default()
            },
            exif: ExifInfo {
                iso: Some(320),
                ..Default::default()
            },
            xmp: Some(xmp.to_bytes()),
            ..Default::default()
        };
        let encoded = encode_rgb_image_to_vec(
            &synthetic_image(),
            &metadata,
            &EncodeOptions::WebP(webp(true, true, true)),
        )
        .expect("encode WebP metadata");

        let decoded = read_standard_image_metadata(&encoded, StandardFormat::WebP);
        assert_eq!(decoded.camera.make, metadata.camera.make);
        assert_eq!(decoded.camera.model, metadata.camera.model);
        assert_eq!(decoded.exif.iso, Some(320));
        assert!(decoded.exif_raw.is_some());
        assert!(decoded.icc_profile.is_some());
        assert!(decoded.xmp.is_some());
    }

    #[test]
    fn test_webp_export_default_options() {
        let img = synthetic_image();
        let path = temp_path("export_default.webp");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &EncodeOptions::webp_lossy(),
        )
        .expect("Export WebP");

        let data = fs::read(&path).expect("Read WebP");
        assert!(webp_has_exif(&data), "Default WebP should contain EXIF");
        assert!(webp_has_icc(&data), "Default WebP should contain ICC");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_webp_quality_affects_file_size() {
        let data: Vec<u16> = (0..64 * 64 * 3)
            .map(|i| ((i * 997) % 65536) as u16)
            .collect();
        let img = RgbImage::new(64, 64, data).expect("valid RGB buffer");

        let mut low = webp(false, false, false);
        low.quality = 10;
        let mut high = webp(false, false, false);
        high.quality = 95;

        let low =
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &EncodeOptions::WebP(low))
                .expect("Export low quality");
        let high =
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &EncodeOptions::WebP(high))
                .expect("Export high quality");

        assert!(
            high.len() > low.len(),
            "High quality ({}) should be larger than low quality ({})",
            high.len(),
            low.len()
        );
    }

    #[test]
    fn test_webp_effort_reaches_the_encoder() {
        let data: Vec<u16> = (0..128u32 * 128 * 3)
            .map(|i| ((i / 3 % 128 * 300) + (i * 997 % 4096)) as u16)
            .collect();
        let img = RgbImage::new(128, 128, data).expect("valid RGB buffer");
        let encode = |mode, effort| {
            let opts = EncodeOptions::WebP(WebpEncodeConfig {
                mode,
                effort,
                ..webp(false, false, false)
            });
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &opts)
        };

        for mode in [WebPMode::Lossy, WebPMode::Lossless] {
            let fastest = encode(mode, 0).expect("effort 0");
            let slowest = encode(mode, 6).expect("effort 6");
            assert!(
                slowest.len() < fastest.len(),
                "{mode:?}: effort 6 ({}) should be smaller than effort 0 ({})",
                slowest.len(),
                fastest.len()
            );

            let error = encode(mode, 7).expect_err("effort 7 is out of range");
            assert!(error.to_string().contains("effort level 7"), "{error}");
        }
    }

    /// At every effort but 0, the 4x4 prediction modes of this frame outgrow the
    /// 19-bit size field of VP8's control partition, so the encoder has to replace
    /// some of them.
    #[test]
    fn test_webp_large_detailed_frame_at_high_quality() {
        let (width, height) = (6000, 4000);
        let mut state = 1u32;
        let data: Vec<u16> = (0..width * height * 3)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                (state >> 16) as u16
            })
            .collect();
        let img = RgbImage::new(width, height, data).expect("valid RGB buffer");
        let opts = EncodeOptions::WebP(WebpEncodeConfig {
            quality: 95,
            ..webp(false, false, false)
        });
        let encoded = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &opts)
            .expect("the default effort encodes a frame of any size and detail");

        let info = rawshift_image::formats::probe_standard_image(&encoded).expect("probe WebP");
        assert_eq!((info.size.width(), info.size.height()), (width, height));
    }
}

// ============================================================================
// PNG Export Tests
// ============================================================================

#[cfg(feature = "png-encode")]
mod png_tests {
    use super::*;

    const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

    #[test]
    fn test_png_export_basic() {
        let img = synthetic_image();
        let path = temp_path("export_basic.png");

        encode_rgb_image(
            &img,
            &ImageMetadata::default(),
            &path,
            &EncodeOptions::png(),
        )
        .expect("Export PNG");

        let data = fs::read(&path).expect("Read PNG");
        assert_eq!(&data[0..8], &PNG_SIGNATURE, "Should have PNG signature");

        fs::remove_file(&path).ok();
    }

    #[test]
    fn test_png_export_8bit() {
        let img = synthetic_image();

        let opts = EncodeOptions::Png(PngEncodeConfig {
            common: CommonEncodeOptions {
                bit_depth: BitDepth::Eight,
                ..CommonEncodeOptions::default()
            },
            ..PngEncodeConfig::default()
        });
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &opts)
            .expect("Export 8-bit PNG");

        assert_eq!(&data[0..8], &PNG_SIGNATURE);
        // IHDR bit-depth byte sits at offset 24.
        assert_eq!(data[24], 8, "PNG should be 8-bit");
    }

    #[test]
    fn test_png_export_16bit() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &EncodeOptions::png())
            .expect("Export 16-bit PNG");
        assert_eq!(data[24], 16, "default PNG should be 16-bit");
    }

    /// A chunk type appears in the byte stream (chunk names are unique enough
    /// in a tiny synthetic image for a windowed search).
    fn png_has_chunk(data: &[u8], name: &[u8; 4]) -> bool {
        data.windows(4).any(|w| w == name)
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn test_png_export_metadata_roundtrip() {
        use rawshift_image::formats::{StandardFormat, decode_standard_image};

        let img = synthetic_image();
        let mut metadata = ImageMetadata::default();
        let xmp = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"></x:xmpmeta>";
        metadata.xmp = Some(xmp.as_bytes().to_vec());

        let opts = EncodeOptions::Png(PngEncodeConfig {
            common: common(true, true, true),
            ..PngEncodeConfig::default()
        });
        let data = encode_rgb_image_to_vec(&img, &metadata, &opts).expect("Export PNG");

        assert_eq!(&data[0..8], &PNG_SIGNATURE);
        assert!(
            png_has_chunk(&data, b"eXIf"),
            "PNG should carry an eXIf chunk"
        );
        assert!(
            png_has_chunk(&data, b"iCCP"),
            "PNG should carry an iCCP chunk"
        );
        assert!(
            png_has_chunk(&data, b"iTXt"),
            "PNG should carry the XMP iTXt chunk"
        );
        assert!(
            data.windows(17).any(|w| w == b"XML:com.adobe.xmp"),
            "the iTXt chunk should use the standard XMP keyword"
        );

        // The metadata-bearing file must still decode losslessly.
        let decoded = decode_standard_image(&data, StandardFormat::Png).expect("decode PNG");
        assert_eq!(decoded.width(), img.width());
        assert_eq!(decoded.height(), img.height());
        assert_eq!(decoded.data(), img.data(), "pixel round-trip must be exact");
    }
}

/// Check if AVIF data contains a `colr rICC`/`colr prof` box (embedded ICC).
#[cfg(feature = "avif-encode")]
fn avif_has_icc(data: &[u8]) -> bool {
    data.windows(8)
        .any(|w| &w[..4] == b"colr" && (&w[4..8] == b"rICC" || &w[4..8] == b"prof"))
}

/// Check if JXL data carries an embedded ICC profile.
///
/// gamut-jxl embeds the ICC profile in the codestream's colour metadata (not a
/// container box), so the check reads the stream headers back through the
/// decoder rather than scanning for a box.
#[cfg(feature = "jxl-encode")]
fn jxl_has_icc(data: &[u8]) -> bool {
    matches!(
        gamut_jxl::JxlDecoder::new().embedded_icc_profile(data),
        Ok(Some(_))
    )
}

/// Check if data is a JXL container (has "JXL " signature at offset 4).
#[cfg(feature = "jxl-encode")]
fn jxl_is_container(data: &[u8]) -> bool {
    data.get(4..8) == Some(b"JXL ")
}

// ============================================================================
// AVIF Export Tests
// ============================================================================

#[cfg(feature = "avif-encode")]
mod avif_tests {
    use super::*;
    use rawshift_image::formats::export::AvifEncodeConfig;

    fn avif(exif: bool, icc: bool) -> EncodeOptions {
        EncodeOptions::Avif(AvifEncodeConfig {
            common: common(exif, icc, true),
            ..AvifEncodeConfig::default()
        })
    }

    /// The bytes are a valid ISO-BMFF AVIF file (`ftyp` box, AVIF brand).
    fn is_avif(data: &[u8]) -> bool {
        data.len() > 12
            && &data[4..8] == b"ftyp"
            && matches!(&data[8..12], b"avif" | b"avis" | b"mif1")
    }

    #[test]
    fn encodes_lossless_and_lossy() {
        let img = synthetic_image();
        for lossless in [true, false] {
            let opts = EncodeOptions::Avif(AvifEncodeConfig {
                common: common(false, false, false),
                lossless,
                quality: 60,
            });
            let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &opts)
                .unwrap_or_else(|e| panic!("AVIF encode (lossless={lossless}) failed: {e}"));
            assert!(
                is_avif(&data),
                "lossless={lossless} output must be a valid AVIF"
            );
        }
    }

    /// 10- and 12-bit output decodes in software to the source's top bits when
    /// lossless, and close to the source when lossy.
    #[cfg(feature = "avif-decode")]
    #[test]
    fn round_trips_at_10_and_12_bits() {
        use rawshift_image::formats::{AvifFile, StandardFormat, decode_standard_image};
        // A smooth ramp, so that 4:2:0 chroma costs little, in steps finer than
        // 8 bits hold.
        let samples: Vec<u16> = (0..16u16)
            .flat_map(|y| (0..32u16).map(move |x| (x, y)))
            .flat_map(|(x, y)| [x * 100 + 20037, y * 90 + 30000, 40000 - (x + y) * 70])
            .collect();
        let img = RgbImage::new(32, 16, samples.clone()).expect("valid RGB buffer");
        for depth in [BitDepth::Ten, BitDepth::Twelve] {
            for lossless in [true, false] {
                let opts = EncodeOptions::Avif(AvifEncodeConfig {
                    common: CommonEncodeOptions {
                        bit_depth: depth,
                        ..common(true, true, true)
                    },
                    lossless,
                    quality: 90,
                });
                let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &opts)
                    .unwrap_or_else(|e| panic!("{depth:?} lossless={lossless}: {e}"));
                let file = AvifFile::open(data.clone()).expect("parse AVIF");
                assert_eq!(file.metadata().image.bit_depth, depth.bits());

                let decoded = decode_standard_image(&data, StandardFormat::Avif)
                    .unwrap_or_else(|e| panic!("{depth:?} lossless={lossless}: {e}"));
                assert_eq!((decoded.width(), decoded.height()), (32, 16));
                if lossless {
                    let shift = 16 - u32::from(depth.bits());
                    let top_bits = |v: &[u16]| v.iter().map(|s| s >> shift).collect::<Vec<_>>();
                    assert_eq!(top_bits(decoded.data()), top_bits(&samples), "{depth:?}");
                } else {
                    let worst = max_difference(decoded.data(), &samples);
                    assert!(worst <= 6 * 257, "{depth:?}: off by {worst}");
                }
            }
        }
    }

    /// The encoded file decodes back, with no hardware needed: lossless output
    /// is exact at 8 bits, with and without the embedded ICC profile.
    #[cfg(feature = "avif-decode")]
    #[test]
    fn round_trips_through_decoder() {
        use rawshift_image::core::{MetadataNamespace, MetadataValue};
        use rawshift_image::formats::{AvifFile, StandardFormat, decode_standard_image};
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &avif(false, false))
            .expect("AVIF encode");

        let file = AvifFile::open(data.clone()).expect("parse back rawshift's own AVIF");
        let md = file.metadata();
        assert_eq!(
            md.get(MetadataNamespace::Avif, "width"),
            Some(&MetadataValue::U64(4))
        );
        assert_eq!(
            md.get(MetadataNamespace::Avif, "height"),
            Some(&MetadataValue::U64(4))
        );
        assert_eq!(md.image.bit_depth, 8);

        let expected: Vec<u16> = img.data().iter().map(|&v| (v >> 8) * 257).collect();
        for icc in [false, true] {
            let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &avif(false, icc))
                .expect("AVIF encode");
            let decoded = decode_standard_image(&data, StandardFormat::Avif)
                .unwrap_or_else(|e| panic!("AVIF decode (icc={icc}) failed: {e}"));
            assert_eq!((decoded.width(), decoded.height()), (4, 4));
            assert_eq!(decoded.data(), expected, "icc={icc}");
        }
    }

    /// EXIF, XMP, and ICC come back through the reader exactly when the options
    /// ask for them, and a malformed XMP packet is left out.
    #[cfg(feature = "avif-decode")]
    #[test]
    fn metadata_round_trips_through_the_reader() {
        use rawshift_image::formats::{StandardFormat, read_standard_image_metadata};
        let written = sample_metadata();
        let read = |metadata: &ImageMetadata, exif, icc, xmp| {
            let opts = EncodeOptions::Avif(AvifEncodeConfig {
                common: common(exif, icc, xmp),
                ..AvifEncodeConfig::default()
            });
            let data = encode_rgb_image_to_vec(&synthetic_image(), metadata, &opts).unwrap();
            read_standard_image_metadata(&data, StandardFormat::Avif)
        };

        let all = read(&written, true, true, true);
        assert_sample_metadata(&all);
        assert!(all.icc_profile.is_some());

        let none = read(&written, false, false, false);
        assert_eq!(none.camera.make, "");
        assert_eq!((none.xmp, none.icc_profile), (None, None));

        let malformed = ImageMetadata {
            xmp: Some(b"not xmp".to_vec()),
            ..ImageMetadata::default()
        };
        assert_eq!(read(&malformed, true, true, true).xmp, None);
    }

    #[test]
    fn test_avif_export_with_icc_enabled() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &avif(false, true))
            .expect("Export AVIF");
        assert!(avif_has_icc(&data), "AVIF should contain ICC profile");
    }

    #[test]
    fn test_avif_export_with_icc_disabled() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &avif(false, false))
            .expect("Export AVIF");
        assert!(!avif_has_icc(&data), "AVIF should NOT contain ICC profile");
    }

    #[test]
    fn test_avif_export_with_icc_and_exif() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &avif(true, true))
            .expect("Export AVIF");
        assert!(
            avif_has_icc(&data),
            "AVIF should still contain ICC after EXIF embedding"
        );
    }

    #[test]
    fn test_avif_default_options_embed_icc() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &EncodeOptions::avif())
            .expect("Export AVIF");
        assert!(avif_has_icc(&data), "Default AVIF should embed ICC");
    }
}

// ============================================================================
// TIFF Export Tests
// ============================================================================

#[cfg(all(feature = "tiff-encode", feature = "tiff-decode"))]
mod tiff_tests {
    use super::*;
    use rawshift_image::formats::export::{TiffCompression, TiffEncodeConfig};
    use rawshift_image::formats::{
        StandardFormat, decode_standard_image, detect_standard_format, read_standard_image_metadata,
    };

    /// The configured depth reaches the file: 16-bit pixels are exact, 8-bit ones
    /// keep their high byte, and other depths are refused.
    #[test]
    fn pixels_round_trip_at_the_configured_depth() {
        let samples: Vec<u16> = (0..16 * 8 * 3).map(|v: u32| (v * 171) as u16).collect();
        let img = RgbImage::new(16, 8, samples.clone()).unwrap();
        let encode = |compression, bit_depth| {
            let options = EncodeOptions::Tiff(TiffEncodeConfig {
                common: CommonEncodeOptions {
                    bit_depth,
                    ..CommonEncodeOptions::default()
                },
                compression,
            });
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &options)
        };
        let decode = |data: &[u8]| {
            assert_eq!(detect_standard_format(data), Some(StandardFormat::Tiff));
            let image = decode_standard_image(data, StandardFormat::Tiff).unwrap();
            image.data().to_vec()
        };

        let deflate = encode(TiffCompression::Deflate, BitDepth::Sixteen).unwrap();
        let stored = encode(TiffCompression::None, BitDepth::Sixteen).unwrap();
        assert_eq!(decode(&deflate), samples);
        assert_eq!(decode(&stored), samples);
        assert!(deflate.len() < stored.len());

        let eight = encode(TiffCompression::Deflate, BitDepth::Eight).unwrap();
        let expected: Vec<u16> = samples.iter().map(|v| (v >> 8) * 257).collect();
        assert_eq!(decode(&eight), expected);

        assert!(encode(TiffCompression::Deflate, BitDepth::Twelve).is_err());
    }

    /// EXIF, XMP, and ICC come back exactly when the options ask for them, and a
    /// malformed XMP packet is left out.
    #[test]
    fn metadata_round_trips() {
        let read = |metadata: &ImageMetadata, exif, icc, xmp| {
            let options = EncodeOptions::Tiff(TiffEncodeConfig {
                common: common(exif, icc, xmp),
                ..TiffEncodeConfig::default()
            });
            let data = encode_rgb_image_to_vec(&synthetic_image(), metadata, &options).unwrap();
            read_standard_image_metadata(&data, StandardFormat::Tiff)
        };

        let all = read(&sample_metadata(), true, true, true);
        assert_sample_metadata(&all);
        assert!(all.icc_profile.is_some());

        let none = read(&sample_metadata(), false, false, false);
        assert_eq!(none.camera.make, "");
        assert_eq!((none.xmp, none.icc_profile), (None, None));

        let malformed = ImageMetadata {
            xmp: Some(b"not xmp".to_vec()),
            ..ImageMetadata::default()
        };
        assert_eq!(read(&malformed, true, true, true).xmp, None);
    }
}

// ============================================================================
// JXL Export Tests
// ============================================================================

#[cfg(feature = "jxl-encode")]
mod jxl_tests {
    use super::*;
    #[cfg(feature = "jxl-decode")]
    use rawshift_image::formats::decode_standard_image;
    use rawshift_image::formats::export::JxlEncodeConfig;
    use rawshift_image::formats::{StandardFormat, available_encoders};

    fn jxl(exif: bool, icc: bool) -> EncodeOptions {
        EncodeOptions::Jxl(JxlEncodeConfig {
            common: common(exif, icc, true),
            ..JxlEncodeConfig::default()
        })
    }

    /// 16-bit synthetic image with distinct per-sample values (so a lossless
    /// round-trip is a meaningful check). 48 samples, all within `u16`.
    #[cfg(feature = "jxl-decode")]
    fn distinct_16bit() -> RgbImage {
        let data: Vec<u16> = (0..4 * 4 * 3)
            .map(|i| ((i as u32 * 4099) % 65536) as u16)
            .collect();
        RgbImage::new(4, 4, data).expect("valid RGB buffer")
    }

    #[test]
    fn test_jxl_config_default_has_embed_icc() {
        assert!(
            JxlEncodeConfig::default().common.metadata.embed_icc,
            "JxlEncodeConfig default should embed ICC"
        );
        assert!(
            JxlEncodeConfig::default().lossless,
            "JxlEncodeConfig default should be lossless"
        );
    }

    #[test]
    fn jxl_registers_as_encoder() {
        assert!(
            available_encoders().iter().any(|c| c.id.id == "jxl/gamut"),
            "jxl/gamut should be listed when the feature is enabled"
        );
    }

    #[test]
    fn test_jxl_export_with_icc_enabled() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &jxl(false, true))
            .expect("Export JXL");
        // The profile lives in the codestream's colour metadata, so no
        // container framing is needed for ICC alone.
        assert!(jxl_has_icc(&data), "JXL should contain ICC profile");
    }

    #[test]
    fn test_jxl_export_with_icc_disabled() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &jxl(false, false))
            .expect("Export JXL");
        assert!(!jxl_has_icc(&data), "JXL should NOT contain ICC profile");
    }

    #[test]
    fn test_jxl_default_options_embed_icc() {
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &EncodeOptions::jxl())
            .expect("Export JXL");
        assert!(jxl_has_icc(&data), "Default JXL should embed ICC");
    }

    #[test]
    fn test_jxl_export_with_exif_uses_container() {
        // EXIF becomes an `Exif` container box, which forces ISO BMFF framing.
        let img = synthetic_image();
        let data = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &jxl(true, false))
            .expect("Export JXL");
        assert!(
            jxl_is_container(&data),
            "JXL with EXIF should be container format"
        );
    }

    #[cfg(feature = "jxl-decode")]
    #[test]
    fn jxl_encodes_and_decodes_roundtrip() {
        let img = synthetic_image();
        let bytes = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &jxl(false, false))
            .expect("encode JXL");
        assert!(!bytes.is_empty());
        assert_eq!(
            rawshift_image::formats::detect_standard_format(&bytes),
            Some(StandardFormat::Jxl),
            "output should be detected as JXL"
        );
        let decoded = decode_standard_image(&bytes, StandardFormat::Jxl).expect("decode JXL");
        assert_eq!(decoded.width(), 4);
        assert_eq!(decoded.height(), 4);
    }

    #[cfg(feature = "jxl-decode")]
    #[test]
    fn jxl_lossless_16bit_is_exact() {
        let img = distinct_16bit();
        let want = img.data().to_vec();
        // The default configuration is lossless 16-bit.
        let bytes = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &jxl(false, false))
            .expect("encode lossless JXL");
        let decoded = decode_standard_image(&bytes, StandardFormat::Jxl).expect("decode JXL");
        assert_eq!(
            decoded.data(),
            want,
            "lossless 16-bit JXL round-trip must be exact"
        );
    }

    #[test]
    fn jxl_lossy_toggles_encode() {
        let img = synthetic_image();
        let opts = EncodeOptions::Jxl(JxlEncodeConfig {
            common: common(false, false, false),
            lossless: false,
            distance: 3.0,
            effort: 4,
            ..JxlEncodeConfig::default()
        });
        let bytes = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &opts)
            .expect("encode lossy JXL");
        assert!(!bytes.is_empty());
    }

    #[test]
    fn jxl_rejects_invalid_effort_and_distance() {
        let img = synthetic_image();
        let bad_effort = EncodeOptions::Jxl(JxlEncodeConfig {
            common: common(false, false, false),
            effort: 11,
            ..JxlEncodeConfig::default()
        });
        assert!(
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &bad_effort).is_err(),
            "effort 11 must be rejected"
        );
        let bad_distance = EncodeOptions::Jxl(JxlEncodeConfig {
            common: common(false, false, false),
            lossless: false,
            distance: 0.0,
            ..JxlEncodeConfig::default()
        });
        assert!(
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &bad_distance).is_err(),
            "lossy distance 0.0 must be rejected (lossless is a mode, not a distance)"
        );
    }

    #[test]
    fn jxl_rejects_an_unsupported_coded_bit_depth() {
        let img = RgbImage::new(4, 4, vec![200u16; 4 * 4 * 3]).expect("valid RGB buffer");
        let encode = |bits, storage| {
            let options = EncodeOptions::Jxl(JxlEncodeConfig {
                common: CommonEncodeOptions {
                    bit_depth: storage,
                    ..common(false, false, false)
                },
                coded_bit_depth: Some(bits),
                ..JxlEncodeConfig::default()
            });
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &options)
        };
        for bits in [0, 9, 14, 17] {
            let error = encode(bits, BitDepth::Sixteen)
                .expect_err("unsupported depth")
                .to_string();
            assert!(
                error.contains(&format!("invalid JXL coded bit depth {bits}")),
                "{error}"
            );
        }
        for (bits, storage) in [
            (8, BitDepth::Eight),
            (10, BitDepth::Sixteen),
            (12, BitDepth::Sixteen),
            (16, BitDepth::Sixteen),
        ] {
            encode(bits, storage).unwrap_or_else(|error| panic!("{bits} bits: {error}"));
        }
        // A supported depth still has to match the sample width.
        for (bits, storage) in [(8, BitDepth::Sixteen), (10, BitDepth::Eight)] {
            assert!(
                encode(bits, storage).is_err(),
                "{bits} bits with {storage:?} samples must be rejected"
            );
        }
    }
}

// ============================================================================
// JPEG to JPEG XL recompression
// ============================================================================

#[cfg(all(feature = "jxl-encode", feature = "jpeg-encode"))]
mod recompress_tests {
    use super::*;
    use rawshift_image::formats::export::{JpegRecompressConfig, JpegSubsampling, recompress_jpeg};

    /// Every kind of JPEG the encoder writes, with `metadata`, named.
    fn jpegs(metadata: &ImageMetadata) -> Vec<(String, Vec<u8>)> {
        // Neither side is a multiple of the 8- or 16-pixel block.
        let (width, height) = (45u32, 27u32);
        let samples = (0..height)
            .flat_map(|y| (0..width).flat_map(move |x| [x * 1400, y * 2300, (x + y) * 700]))
            .map(|v| v as u16)
            .collect();
        let img = RgbImage::new(width, height, samples).expect("valid RGB buffer");
        let mut jpegs = Vec::new();
        for subsampling in [JpegSubsampling::Yuv420, JpegSubsampling::Yuv444] {
            for progressive in [false, true] {
                let options = EncodeOptions::Jpeg(JpegEncodeConfig {
                    common: common(true, true, true),
                    subsampling,
                    progressive,
                    ..JpegEncodeConfig::default()
                });
                jpegs.push((
                    format!("{subsampling:?} progressive={progressive}"),
                    encode_rgb_image_to_vec(&img, metadata, &options).unwrap(),
                ));
            }
        }
        jpegs
    }

    /// The types of a container's top-level boxes; for a Brotli-compressed
    /// (`brob`) box, the type of the box inside.
    fn box_types(mut data: &[u8]) -> Vec<[u8; 4]> {
        let mut types = Vec::new();
        while data.len() >= 8 {
            let at = if &data[4..8] == b"brob" { 8 } else { 4 };
            types.push(data[at..at + 4].try_into().unwrap());
            let size = match u32::from_be_bytes(data[..4].try_into().unwrap()) {
                0 => data.len(),
                1 => u64::from_be_bytes(data[8..16].try_into().unwrap()) as usize,
                size => size as usize,
            };
            data = &data[size..];
        }
        types
    }

    #[test]
    fn output_carries_reconstruction_data_and_metadata() {
        for (name, jpeg) in jpegs(&sample_metadata()) {
            let jxl = recompress_jpeg(&jpeg, &JpegRecompressConfig::default())
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(jxl_is_container(&jxl), "{name}");
            let boxes = box_types(&jxl);
            for wanted in [b"jbrd", b"Exif", b"xml "] {
                assert!(boxes.contains(wanted), "{name}: {boxes:?}");
            }
            // The documentation says that both are Brotli-compressed.
            for compressed in [b"brobExif", b"brobxml "] {
                assert!(
                    jxl.windows(compressed.len()).any(|w| w == compressed),
                    "{name}"
                );
            }
            assert!(jxl_has_icc(&jxl), "{name}");
        }
    }

    /// The pixels are the JPEG's, turned upright: a JPEG XL decoder applies the
    /// EXIF orientation, and the JPEG decoder leaves it to the caller.
    #[cfg(all(feature = "jxl-decode", feature = "jpeg-decode"))]
    #[test]
    fn output_decodes_to_the_pixels_of_the_jpeg() {
        use rawshift_image::formats::{StandardFormat, decode_standard_image};
        // Orientation 6 is a quarter turn clockwise.
        for (orientation, rotated) in [(1, false), (6, true)] {
            let mut metadata = sample_metadata();
            metadata.image.orientation = Some(orientation);
            for (name, jpeg) in jpegs(&metadata) {
                let jxl = recompress_jpeg(&jpeg, &JpegRecompressConfig::default()).unwrap();
                let source = decode_standard_image(&jpeg, StandardFormat::Jpeg).unwrap();
                let decoded = decode_standard_image(&jxl, StandardFormat::Jxl).unwrap();

                let (width, height) = (source.width() as usize, source.height() as usize);
                let pixel = |x: usize, y: usize| &source.data()[(y * width + x) * 3..][..3];
                let (size, expected): (_, Vec<u16>) = if rotated {
                    let turned = (0..width)
                        .flat_map(|y| (0..height).flat_map(move |x| pixel(y, height - 1 - x)))
                        .copied()
                        .collect();
                    ((source.height(), source.width()), turned)
                } else {
                    ((source.width(), source.height()), source.data().to_vec())
                };
                assert_eq!((decoded.width(), decoded.height()), size, "{name}");
                // The JPEG decoder rounds luma, chroma, and RGB to 8 bits in turn,
                // the JPEG XL decoder only once: single samples end up a few
                // 8-bit levels apart, and the average well under one.
                let (a, b) = (decoded.data(), &expected);
                let worst = max_difference(a, b);
                let total: u64 = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b) as u64).sum();
                let mean = total / a.len() as u64;
                println!("{name}: off by at most {worst}, on average {mean}");
                assert!(worst <= 4 * 257 && mean < 257, "{name}: {worst}, {mean}");
            }
        }
    }

    /// libjxl's own `djxl` rebuilds the exact JPEG. Skipped without `djxl`.
    #[test]
    fn djxl_rebuilds_the_jpeg_bit_for_bit() {
        use std::process::Command;
        if Command::new("djxl").arg("--version").output().is_err() {
            eprintln!("SKIPPED: djxl is not on PATH, so the bit-exact rebuild was not checked");
            return;
        }
        for (index, (name, jpeg)) in jpegs(&sample_metadata()).into_iter().enumerate() {
            let input = temp_path(&format!("recompress_{index}.jxl"));
            let output = temp_path(&format!("recompress_{index}.jpg"));
            let jxl = recompress_jpeg(&jpeg, &JpegRecompressConfig::default()).unwrap();
            fs::write(&input, jxl).unwrap();
            let run = Command::new("djxl").args([&input, &output]).output();
            let run = run.expect("run djxl");
            assert!(run.status.success(), "{name}: {run:?}");
            assert!(fs::read(&output).unwrap() == jpeg, "{name}: not identical");
            fs::remove_file(&input).ok();
            fs::remove_file(&output).ok();
        }
    }
}

// ============================================================================
// EncodeOptions API Tests
// ============================================================================

mod encode_options_tests {
    use super::*;
    use rawshift_image::formats::export::OutputFormat;

    #[test]
    fn test_encode_options_constructors() {
        #[cfg(feature = "png-encode")]
        let _ = EncodeOptions::png();
        #[cfg(feature = "jpeg-encode")]
        let _ = EncodeOptions::jpeg();
        #[cfg(feature = "webp-encode")]
        let _ = EncodeOptions::webp_lossy();
        #[cfg(feature = "webp-encode")]
        let _ = EncodeOptions::webp_lossless();
        #[cfg(feature = "avif-encode")]
        let _ = EncodeOptions::avif();
        #[cfg(feature = "jxl-encode")]
        let _ = EncodeOptions::jxl();
        #[cfg(feature = "dng-encode")]
        let _ = EncodeOptions::dng();
    }

    #[test]
    fn test_jpeg_config_defaults() {
        let cfg = JpegEncodeConfig::default();
        assert_eq!(cfg.quality, 90, "JPEG default quality should be 90");
        assert!(
            cfg.common.metadata.embed_exif,
            "JPEG embeds EXIF by default"
        );
        assert!(cfg.common.metadata.embed_icc, "JPEG embeds ICC by default");
    }

    #[test]
    fn test_webp_config_defaults() {
        let cfg = WebpEncodeConfig::default();
        assert_eq!(cfg.mode, WebPMode::Lossy, "WebP default mode is Lossy");
        assert_eq!(cfg.effort, 4);
        assert_eq!(WebpEncodeConfig::lossless().effort, 0);
        assert_eq!(cfg.quality, 75);
    }

    #[test]
    fn test_webp_named_constructors() {
        assert_eq!(WebpEncodeConfig::lossy().mode, WebPMode::Lossy);
        assert_eq!(WebpEncodeConfig::lossless().mode, WebPMode::Lossless);
    }

    #[test]
    fn test_format_and_codec_id() {
        #[cfg(feature = "png-encode")]
        assert_eq!(EncodeOptions::png().format(), OutputFormat::Png);
        #[cfg(feature = "jpeg-encode")]
        assert_eq!(EncodeOptions::jpeg().codec_id().id, "jpeg/gamut");
        #[cfg(feature = "webp-encode")]
        assert_eq!(EncodeOptions::webp_lossy().codec_id().id, "webp/gamut");
    }
}

// ============================================================================
// In-memory encode + decode-side API tests (the overhaul)
// ============================================================================

mod in_memory_tests {
    use super::*;
    use rawshift_image::core::ColorDescription;
    use rawshift_image::formats::{
        StandardFormat, available_decoders, available_encoders, decode_standard_image,
        probe_standard_image, read_standard_image_metadata,
    };

    #[cfg(feature = "png-encode")]
    #[test]
    fn encode_to_vec_matches_path_for_png() {
        let img = synthetic_image();
        let meta = ImageMetadata::default();
        let path = temp_path("vec_vs_path.png");

        let vec_bytes =
            encode_rgb_image_to_vec(&img, &meta, &EncodeOptions::png()).expect("encode to vec");
        encode_rgb_image(&img, &meta, &path, &EncodeOptions::png()).expect("encode to path");
        let path_bytes = fs::read(&path).expect("read back");

        assert_eq!(
            vec_bytes, path_bytes,
            "vec and path output must be identical"
        );
        fs::remove_file(&path).ok();
    }

    #[cfg(feature = "avif-encode")]
    #[test]
    fn avif_encodes_in_memory_without_a_path() {
        // The headline fix: AVIF no longer needs a file path for metadata.
        let img = synthetic_image();
        let bytes =
            encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &EncodeOptions::avif())
                .expect("AVIF to vec");
        assert!(!bytes.is_empty());
        assert_eq!(
            rawshift_image::formats::detect_standard_format(&bytes),
            Some(StandardFormat::Avif)
        );

        // ...and writing to a generic writer works too (previously Unsupported).
        let mut sink = Vec::new();
        rawshift_image::formats::encode_rgb_image_to_writer(
            &img,
            &ImageMetadata::default(),
            &mut sink,
            &EncodeOptions::avif(),
        )
        .expect("AVIF to writer");
        assert_eq!(sink, bytes, "writer output must match vec output");
    }

    #[cfg(feature = "jxl-encode")]
    #[test]
    fn jxl_encodes_in_memory_without_a_path() {
        let img = synthetic_image();
        let bytes = encode_rgb_image_to_vec(&img, &ImageMetadata::default(), &EncodeOptions::jxl())
            .expect("JXL to vec");
        assert!(!bytes.is_empty());

        let mut sink = Vec::new();
        rawshift_image::formats::encode_rgb_image_to_writer(
            &img,
            &ImageMetadata::default(),
            &mut sink,
            &EncodeOptions::jxl(),
        )
        .expect("JXL to writer");
        assert_eq!(sink, bytes);
    }

    #[cfg(all(feature = "webp-encode", feature = "webp-decode"))]
    #[test]
    fn registry_lists_compiled_codecs() {
        let encoders = available_encoders();
        assert!(!encoders.is_empty(), "default build has encoders");
        assert!(encoders.iter().all(|c| c.id.id.contains('/')));
        let webp_encoder = encoders
            .iter()
            .find(|codec| codec.id.id == "webp/gamut")
            .expect("gamut WebP encoder");
        assert_eq!(webp_encoder.version, "1.0");

        let decoders = available_decoders();
        assert!(!decoders.is_empty(), "default build has decoders");
        let webp_decoder = decoders
            .iter()
            .find(|codec| codec.id.id == "webp/gamut")
            .expect("gamut WebP decoder");
        assert_eq!(webp_decoder.version, "1.0");
        assert_eq!(
            rawshift_image::formats::DecodeOptions::default_for(StandardFormat::WebP)
                .expect("default WebP decoder")
                .codec_id()
                .id,
            "webp/gamut"
        );
    }

    #[cfg(all(feature = "png-encode", feature = "png-decode"))]
    #[test]
    fn decoded_png_is_tagged_srgb() {
        let bytes = encode_rgb_image_to_vec(
            &synthetic_image(),
            &ImageMetadata::default(),
            &EncodeOptions::png(),
        )
        .expect("encode PNG");
        let decoded = decode_standard_image(&bytes, StandardFormat::Png).expect("decode PNG");
        assert_eq!(decoded.color(), ColorDescription::SRGB);
    }

    /// Every compiled-in format that declares a colour space on encode and reads
    /// it back on decode, with ICC embedding on or off.
    fn colour_formats(embed_icc: bool) -> Vec<(StandardFormat, EncodeOptions)> {
        vec![
            #[cfg(all(feature = "png-encode", feature = "png-decode"))]
            (
                StandardFormat::Png,
                EncodeOptions::Png(PngEncodeConfig {
                    common: common(false, embed_icc, false),
                    ..PngEncodeConfig::default()
                }),
            ),
            #[cfg(all(feature = "jpeg-encode", feature = "jpeg-decode"))]
            (
                StandardFormat::Jpeg,
                EncodeOptions::Jpeg(JpegEncodeConfig {
                    common: common(false, embed_icc, false),
                    ..JpegEncodeConfig::default()
                }),
            ),
            #[cfg(all(feature = "webp-encode", feature = "webp-decode"))]
            (
                StandardFormat::WebP,
                EncodeOptions::WebP(WebpEncodeConfig {
                    common: common(false, embed_icc, false),
                    ..WebpEncodeConfig::default()
                }),
            ),
            #[cfg(all(feature = "avif-encode", feature = "avif-decode"))]
            (
                StandardFormat::Avif,
                EncodeOptions::Avif(rawshift_image::formats::export::AvifEncodeConfig {
                    common: common(false, embed_icc, false),
                    ..Default::default()
                }),
            ),
            #[cfg(all(feature = "tiff-encode", feature = "tiff-decode"))]
            (
                StandardFormat::Tiff,
                EncodeOptions::Tiff(rawshift_image::formats::export::TiffEncodeConfig {
                    common: common(false, embed_icc, false),
                    ..Default::default()
                }),
            ),
            #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
            (
                StandardFormat::Jxl,
                EncodeOptions::Jxl(rawshift_image::formats::export::JxlEncodeConfig {
                    common: common(false, embed_icc, false),
                    ..Default::default()
                }),
            ),
        ]
    }

    /// Encode an image tagged `color` whose metadata holds `icc`. Returns the
    /// tag it decodes to and the profile the file carries.
    fn round_trip_colour(
        color: ColorDescription,
        icc: Option<&[u8]>,
        (format, options): &(StandardFormat, EncodeOptions),
    ) -> (ColorDescription, Option<Vec<u8>>) {
        let mut image = synthetic_image();
        image.set_color(color);
        let metadata = ImageMetadata {
            icc_profile: icc.map(<[u8]>::to_vec),
            ..ImageMetadata::default()
        };
        let bytes = encode_rgb_image_to_vec(&image, &metadata, options).expect("encode");
        let decoded = decode_standard_image(&bytes, *format)
            .expect("decode")
            .color();
        let probed = probe_standard_image(&bytes).expect("probe").color_space;
        assert_eq!(probed, decoded, "{format}: probe and decode must agree");
        let embedded = read_standard_image_metadata(&bytes, *format).icc_profile;
        (decoded, embedded)
    }

    /// A matrix profile: D50-adapted colorants, and one gamma per channel as
    /// `u8Fixed8`.
    fn matrix_profile([red, green, blue]: [[f64; 3]; 3], gammas: [u16; 3]) -> Vec<u8> {
        use gamut_icc::{
            ColorSpace, Curve, DeviceClass, IccProfile, ProfileHeader, Signature, Tag, TagData,
            U8Fixed8, XyzNumber,
        };
        let xyz = |v: [f64; 3]| TagData::Xyz(vec![XyzNumber::from_f64(v)]);
        let [red_trc, green_trc, blue_trc] =
            gammas.map(|gamma| TagData::Curve(Curve::Gamma(U8Fixed8(gamma))));
        IccProfile {
            header: ProfileHeader::new(DeviceClass::Display, ColorSpace::Rgb),
            tags: vec![
                Tag::new(Signature(*b"wtpt"), xyz([0.964_2, 1.0, 0.824_9])),
                Tag::new(Signature(*b"rXYZ"), xyz(red)),
                Tag::new(Signature(*b"gXYZ"), xyz(green)),
                Tag::new(Signature(*b"bXYZ"), xyz(blue)),
                Tag::new(Signature(*b"rTRC"), red_trc),
                Tag::new(Signature(*b"gTRC"), green_trc),
                Tag::new(Signature(*b"bTRC"), blue_trc),
            ],
        }
        .to_bytes()
        .expect("matrix profile serialises")
    }

    /// Adobe RGB (1998), with a gamma of 2.2. It has no CICP expression.
    fn adobe_rgb_profile() -> Vec<u8> {
        let colorants = [
            [0.609_74, 0.311_11, 0.019_47],
            [0.205_28, 0.625_67, 0.060_87],
            [0.149_19, 0.063_22, 0.744_57],
        ];
        matrix_profile(colorants, [0x0233; 3])
    }

    fn display_p3_profile() -> Vec<u8> {
        use gamut_icc::{BuiltinProfile, IccProfile};
        IccProfile::builtin(BuiltinProfile::DisplayP3)
            .and_then(|profile| profile.to_bytes().ok())
            .expect("Display P3 profile serialises")
    }

    #[test]
    fn source_profile_survives_encode() {
        for (color, icc) in [
            (ColorDescription::UNSPECIFIED, adobe_rgb_profile()),
            (ColorDescription::DISPLAY_P3, display_p3_profile()),
        ] {
            for format in colour_formats(true) {
                let (tag, embedded) = round_trip_colour(color, Some(&icc), &format);
                assert_eq!(tag, color, "{}", format.0);
                assert!(embedded.as_ref() == Some(&icc), "{}: profile", format.0);
            }
        }
    }

    /// A developed RAW is tagged sRGB while its metadata may carry the camera's
    /// profile, which does not describe the developed samples.
    #[test]
    fn unrelated_source_profile_is_not_embedded() {
        let icc = adobe_rgb_profile();
        for format in colour_formats(true) {
            let (tag, embedded) = round_trip_colour(ColorDescription::SRGB, Some(&icc), &format);
            assert_eq!(tag, ColorDescription::SRGB, "{}", format.0);
            assert!(embedded.is_some_and(|e| e != icc), "{}: profile", format.0);
        }
    }

    #[test]
    fn wide_gamut_without_a_profile_is_declared() {
        // BT.2020 primaries with the 10-bit transfer: what a profile states for
        // a transfer that REC2020 leaves open.
        let bt2020_10 = ColorDescription::from_code_points(9, 14).unwrap();
        for (color, as_profile) in [
            (ColorDescription::DISPLAY_P3, ColorDescription::DISPLAY_P3),
            (ColorDescription::REC2020, bt2020_10),
        ] {
            for format in colour_formats(true) {
                let has_code_points =
                    matches!(format.0, StandardFormat::Png | StandardFormat::Avif);
                let (tag, embedded) = round_trip_colour(color, None, &format);
                let expected = if has_code_points { color } else { as_profile };
                assert_eq!(tag, expected, "{}", format.0);
                assert_eq!(embedded.is_none(), has_code_points, "{}", format.0);
            }
        }
    }

    /// Code points are the container's own field, not an embedded profile, and
    /// stand in for a source profile that is not embedded. JPEG XL has no field for
    /// Display P3 that gamut-jxl writes, so there they become a profile.
    #[test]
    fn code_points_are_written_without_icc_embedding() {
        let p3 = display_p3_profile();
        for icc in [None, Some(p3.as_slice())] {
            for format in colour_formats(false) {
                let (tag, embedded) = round_trip_colour(ColorDescription::DISPLAY_P3, icc, &format);
                let expected = match format.0 {
                    StandardFormat::Png | StandardFormat::Avif | StandardFormat::Jxl => {
                        ColorDescription::DISPLAY_P3
                    }
                    _ => ColorDescription::SRGB,
                };
                assert_eq!(tag, expected, "{}", format.0);
                let is_jxl = format.0 == StandardFormat::Jxl;
                assert_eq!(embedded.is_some(), is_jxl, "{}", format.0);
            }
        }
    }

    /// No ICC profile expresses HLG, so JPEG, WebP, and TIFF cannot declare it.
    /// JPEG XL does, in a structured encoding.
    #[test]
    fn hlg_is_declared_only_where_code_points_are() {
        let hlg = ColorDescription::from_code_points(9, 18).unwrap();
        for format in colour_formats(true) {
            let (tag, embedded) = round_trip_colour(hlg, None, &format);
            let expected = match format.0 {
                StandardFormat::Png | StandardFormat::Avif | StandardFormat::Jxl => hlg,
                _ => ColorDescription::SRGB,
            };
            assert_eq!(tag, expected, "{}", format.0);
            assert_eq!(embedded, None, "{}", format.0);
        }
    }

    /// The per-format `ImageEncoder`s declare colour as the facade does.
    #[test]
    fn leaf_encoders_declare_the_colour_space() {
        use rawshift_image_core::{ImageDecoder, ImageEncoder};
        fn check<F>(format: StandardFormat)
        where
            F: ImageEncoder<Options = (), Input = RgbImage> + ImageDecoder<Output = RgbImage>,
        {
            let mut image = synthetic_image();
            image.set_color(ColorDescription::DISPLAY_P3);
            let encode =
                |metadata: &ImageMetadata| F::encode_to_vec(&image, metadata, &()).unwrap();
            let bytes = encode(&ImageMetadata::default());
            let decoded = <F as ImageDecoder>::decode(&bytes, &Default::default()).unwrap();
            assert_eq!(decoded.color(), ColorDescription::DISPLAY_P3, "{format}");

            image.set_color(ColorDescription::UNSPECIFIED);
            let source = ImageMetadata {
                icc_profile: Some(adobe_rgb_profile()),
                ..ImageMetadata::default()
            };
            let bytes = F::encode_to_vec(&image, &source, &()).unwrap();
            let decoded = <F as ImageDecoder>::decode(&bytes, &Default::default()).unwrap();
            assert_eq!(decoded.color(), ColorDescription::UNSPECIFIED, "{format}");
            let embedded = read_standard_image_metadata(&bytes, format).icc_profile;
            assert!(embedded == source.icc_profile, "{format}: profile");
        }
        #[cfg(all(feature = "png-encode", feature = "png-decode"))]
        check::<rawshift_image_png::Png>(StandardFormat::Png);
        #[cfg(all(feature = "jpeg-encode", feature = "jpeg-decode"))]
        check::<rawshift_image_jpeg::Jpeg>(StandardFormat::Jpeg);
        #[cfg(all(feature = "webp-encode", feature = "webp-decode"))]
        check::<rawshift_image_webp::WebP>(StandardFormat::WebP);
        #[cfg(all(feature = "avif-encode", feature = "avif-decode"))]
        check::<rawshift_image_avif::Avif>(StandardFormat::Avif);
        #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
        check::<rawshift_image_jxl::Jxl>(StandardFormat::Jxl);
    }

    /// Encodes one colour as a lossy JPEG XL whose source has the profile `icc`.
    /// Returns the file, checked to be tagged `color`, and its centre pixel.
    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    fn lossy_jxl(pixel: [u16; 3], icc: Vec<u8>, color: ColorDescription) -> (Vec<u8>, [u16; 3]) {
        let mut image = RgbImage::new(64, 64, pixel.repeat(64 * 64)).unwrap();
        image.set_color(ColorDescription::UNSPECIFIED);
        let metadata = ImageMetadata {
            icc_profile: Some(icc),
            ..ImageMetadata::default()
        };
        let options = EncodeOptions::Jxl(rawshift_image::formats::export::JxlEncodeConfig {
            common: common(false, true, false),
            lossless: false,
            ..Default::default()
        });
        let bytes = encode_rgb_image_to_vec(&image, &metadata, &options).unwrap();
        let decoded = decode_standard_image(&bytes, StandardFormat::Jxl).unwrap();
        assert_eq!(decoded.color(), color);
        assert_eq!(probe_standard_image(&bytes).unwrap().color_space, color);
        let read = read_standard_image_metadata(&bytes, StandardFormat::Jxl);
        assert_eq!(read.icc_profile, None);
        let centre = (32 * 64 + 32) * 3;
        (
            bytes,
            decoded.data()[centre..centre + 3].try_into().unwrap(),
        )
    }

    /// A lossy JPEG XL that holds a profile decodes to sRGB samples, not to samples
    /// in the profile's space, so neither the tag nor the metadata may claim it.
    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    #[test]
    fn a_lossy_jxl_with_a_profile_decodes_to_srgb() {
        let pixel = [40_000, 25_000, 20_000];
        // Display P3 colorants. libjxl keeps the profile because no structured
        // encoding has a different curve for each channel.
        let colorants = [
            [0.515_12, 0.241_20, -0.001_05],
            [0.291_98, 0.692_25, 0.041_89],
            [0.157_10, 0.066_57, 0.784_07],
        ];
        let icc = matrix_profile(colorants, [0x0180, 0x0200, 0x0280]);
        let (bytes, got) = lossy_jxl(pixel, icc, ColorDescription::SRGB);
        assert!(jxl_has_icc(&bytes));

        let linear = [(pixel[0], 1.5), (pixel[1], 2.0), (pixel[2], 2.5)]
            .map(|(v, gamma)| ((f64::from(v) / 65535.0).powf(gamma) * 65535.0).round() as u16);
        let mut expected = RgbImage::new(1, 1, linear.to_vec()).unwrap();
        expected.set_color(ColorDescription::from_code_points(12, 8).unwrap());
        rawshift_image::transforms::color::convert_to_srgb(&mut expected).unwrap();
        let expected = expected.data();
        assert!(max_difference(expected, &pixel) > 2000, "{expected:?}");
        assert!(max_difference(expected, &got) < 700, "{expected:?} {got:?}");
    }

    /// In a lossy file, libjxl replaces a profile that a structured encoding
    /// expresses. The samples decode to that space.
    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    #[test]
    fn a_lossy_jxl_with_a_structured_encoding_keeps_its_space() {
        let pixel = [40_000, 25_000, 20_000];
        let (bytes, got) = lossy_jxl(pixel, display_p3_profile(), ColorDescription::DISPLAY_P3);
        assert!(!jxl_has_icc(&bytes));
        assert!(max_difference(&got, &pixel) < 700, "{got:?}");
    }

    /// The colour space that the decode and the probe of a JPEG XL without a profile
    /// agree on, and its samples.
    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    fn decode_jxl_colour(bytes: &[u8]) -> (ColorDescription, Vec<u16>) {
        assert!(!jxl_has_icc(bytes));
        let decoded = decode_standard_image(bytes, StandardFormat::Jxl).unwrap();
        let probed = probe_standard_image(bytes).unwrap().color_space;
        assert_eq!(probed, decoded.color(), "probe and decode must agree");
        (decoded.color(), decoded.data().to_vec())
    }

    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    #[test]
    fn a_jxl_is_tagged_with_its_structured_encoding() {
        use gamut_core::{Dimensions, EncodeImage, Gray16, ImageRef, Rgb16};
        use gamut_jxl::{ColorSpec, Distance, JxlEncoder};

        let size = Dimensions::new(64, 64).unwrap();
        let pixel = [40_000, 25_000, 20_000];
        let rgb = pixel.repeat(64 * 64);
        let gray = vec![30_000; 64 * 64];
        for (spec, code_points) in [
            (ColorSpec::Srgb, (1, 13)),
            (ColorSpec::LinearSrgb, (1, 8)),
            (ColorSpec::Pq, (9, 16)),
            (ColorSpec::Hlg, (9, 18)),
        ] {
            let color = ColorDescription::from_code_points(code_points.0, code_points.1).unwrap();
            let lossy = JxlEncoder::lossy(Distance::new(1.0).unwrap());
            for (encoder, tolerance) in [(JxlEncoder::lossless(), 0), (lossy, 700)] {
                let encoder = encoder.with_color(spec);
                let mut bytes = Vec::new();
                let image = ImageRef::<Rgb16>::new(&rgb, size).unwrap();
                encoder.encode_image(image, &mut bytes).unwrap();
                let (tag, samples) = decode_jxl_colour(&bytes);
                assert_eq!(tag, color, "{spec:?}");
                let worst = max_difference(&samples, &rgb);
                assert!(worst <= tolerance, "{spec:?}: {worst}");

                let mut bytes = Vec::new();
                let image = ImageRef::<Gray16>::new(&gray, size).unwrap();
                encoder.encode_image(image, &mut bytes).unwrap();
                let (tag, samples) = decode_jxl_colour(&bytes);
                assert_eq!(tag, color, "gray {spec:?}");
                let worst = max_difference(&samples, &gray.repeat(3));
                assert!(worst <= tolerance, "gray {spec:?}: {worst}");
            }
        }
    }

    /// libjxl keeps a profile as it is in a lossless file, and gamut-jxl has no
    /// constant for these structured encodings, which other encoders can write. So the
    /// header of a PQ file is rewritten to name each of them.
    ///
    /// `ColorDescription` models neither the DCI-P3 primaries nor the DCI transfer.
    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    #[test]
    fn a_lossless_jxl_with_a_structured_p3_encoding_is_tagged_if_modelled() {
        let pq = ColorDescription::from_code_points(9, 16).unwrap();
        let image = RgbImage::with_color(4, 4, [40_000, 25_000, 20_000].repeat(16), pq).unwrap();
        let options = EncodeOptions::Jxl(rawshift_image::formats::export::JxlEncodeConfig {
            common: common(false, false, false),
            ..Default::default()
        });
        let pq_bytes =
            encode_rgb_image_to_vec(&image, &ImageMetadata::default(), &options).unwrap();

        // The colour encoding bundle, least significant bit first: not the default, no
        // ICC profile, RGB, the white point, the primaries, no gamma, the transfer. An
        // enumerated value of 1 is the selector 1 in two bits. One from 2 to 17 is the
        // selector 2, then the value less 2 in four bits.
        const BITS: usize = 19;
        let bundle = |white: u32, primaries: u32, transfer: u32| {
            let value = |v: u32| {
                if v == 1 {
                    (1, 2)
                } else {
                    (2 | (v - 2) << 2, 6)
                }
            };
            let (mut bits, mut at) = (0, 4);
            for (field, width) in [value(white), value(primaries), (0, 1), value(transfer)] {
                bits |= field << at;
                at += width;
            }
            assert_eq!(at, BITS, "the bundle must keep its length");
            bits
        };
        let pq_bundle = bundle(1, 9, 16);
        let bit = |bytes: &[u8], at: usize| u32::from(bytes[at / 8] >> (at % 8) & 1);
        let is_pq =
            |&start: &usize| (0..BITS).all(|i| bit(&pq_bytes, start + i) == pq_bundle >> i & 1);
        // The bundle is in the image header, which starts the codestream. 16-bit
        // samples put that in the container's `jxlc` box.
        let codestream = 8 * (4 + pq_bytes.windows(4).position(|w| w == b"jxlc").unwrap());
        let mut candidates = (codestream + 16..codestream + 128).filter(is_pq);
        let start = candidates.next().expect("a PQ colour encoding");
        assert_eq!(candidates.next(), None, "ambiguous colour encoding");

        // White point 1 is D65 and 11 is DCI. Primaries 11 are P3 with either.
        for (encoding, code_points, expected) in [
            (bundle(1, 11, 13), (12, 13), ColorDescription::DISPLAY_P3),
            (bundle(1, 11, 17), (12, 17), ColorDescription::UNSPECIFIED),
            (bundle(11, 11, 1), (11, 1), ColorDescription::UNSPECIFIED),
        ] {
            let mut bytes = pq_bytes.clone();
            for i in 0..BITS {
                let at = start + i;
                bytes[at / 8] &= !(1 << (at % 8));
                bytes[at / 8] |= ((encoding >> i & 1) as u8) << (at % 8);
            }

            let info = gamut_jxl::JxlDecoder::new().info(&bytes).unwrap();
            let cicp = info.color_encoding.cicp().expect("code points");
            let reported = (cicp.color_primaries, cicp.transfer_characteristics);
            assert_eq!(reported, code_points);
            let (tag, samples) = decode_jxl_colour(&bytes);
            assert_eq!(tag, expected, "{code_points:?}");
            assert_eq!(samples, image.data(), "{code_points:?}");
        }
    }

    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    #[test]
    fn jxl_codestream_declares_the_colour_space() {
        let embedded = |color, icc: Option<Vec<u8>>, embed_icc| {
            let mut image = synthetic_image();
            image.set_color(color);
            let metadata = ImageMetadata {
                icc_profile: icc,
                ..ImageMetadata::default()
            };
            let options = EncodeOptions::Jxl(rawshift_image::formats::export::JxlEncodeConfig {
                common: common(false, embed_icc, false),
                ..Default::default()
            });
            let bytes = encode_rgb_image_to_vec(&image, &metadata, &options).expect("encode JXL");
            gamut_jxl::JxlDecoder::new()
                .embedded_icc_profile(&bytes)
                .expect("read JXL colour")
        };
        let adobe = adobe_rgb_profile();
        let unspecified = ColorDescription::UNSPECIFIED;
        assert!(embedded(unspecified, Some(adobe.clone()), true) == Some(adobe));
        for embed_icc in [true, false] {
            assert_ne!(
                embedded(ColorDescription::DISPLAY_P3, None, embed_icc),
                embedded(ColorDescription::SRGB, None, embed_icc),
            );
        }
        // Code points stand in for a source profile that is not embedded.
        let from_code_points = embedded(ColorDescription::DISPLAY_P3, None, false);
        assert!(from_code_points.is_some());
        let p3 = Some(display_p3_profile());
        assert!(embedded(ColorDescription::DISPLAY_P3, p3, false) == from_code_points);
    }

    /// The stream is the one that gamut-jxl writes for the expected constant.
    #[cfg(feature = "jxl-encode")]
    #[test]
    fn jxl_codestream_uses_the_structured_colour_encodings() {
        use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb16};
        use gamut_jxl::{ColorSpec, Effort, JxlEncoder};
        use rawshift_image::formats::export::JxlEncodeConfig;

        let mut image = synthetic_image();
        let config = JxlEncodeConfig {
            common: common(false, true, false),
            lossless: true,
            use_container: false,
            coded_bit_depth: None,
            ..Default::default()
        };
        let effort = Effort::from_level(config.effort).unwrap();
        let options = EncodeOptions::Jxl(config);
        for (code_points, spec) in [
            ((1, 8), ColorSpec::LinearSrgb),
            ((9, 16), ColorSpec::Pq),
            ((9, 18), ColorSpec::Hlg),
            // Display P3 with HLG has neither a constant nor a profile.
            ((12, 18), ColorSpec::Srgb),
        ] {
            let samples = image.data().to_vec();
            let pixels = ImageRef::<Rgb16>::new(&samples, Dimensions::new(4, 4).unwrap()).unwrap();
            let mut expected = Vec::new();
            JxlEncoder::lossless()
                .with_effort(effort)
                .with_color(spec)
                .encode_image(pixels, &mut expected)
                .unwrap();
            image.set_color(
                ColorDescription::from_code_points(code_points.0, code_points.1).unwrap(),
            );
            let bytes =
                encode_rgb_image_to_vec(&image, &ImageMetadata::default(), &options).unwrap();
            assert!(bytes == expected, "{code_points:?} is not {spec:?}");
        }
    }

    #[cfg(feature = "png-encode")]
    #[test]
    fn probe_reports_dimensions_without_decoding() {
        let bytes = encode_rgb_image_to_vec(
            &synthetic_image(),
            &ImageMetadata::default(),
            &EncodeOptions::png(),
        )
        .expect("encode PNG");
        let probe = probe_standard_image(&bytes).expect("probe");
        assert_eq!(probe.format, StandardFormat::Png);
        assert_eq!(probe.size.width(), 4);
        assert_eq!(probe.size.height(), 4);
    }

    #[test]
    fn entry_point_types_are_send_and_sync() {
        // The decode/encode entry points are stateless free functions; the
        // values that cross thread boundaries on a rayon worker pool must be
        // `Send + Sync`. This is a compile-time assertion.
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RgbImage>();
        assert_send_sync::<ImageMetadata>();
        assert_send_sync::<EncodeOptions>();
        assert_send_sync::<rawshift_image::formats::DecodeOptions>();
        assert_send_sync::<rawshift_image::formats::ImageProbe>();
        assert_send_sync::<rawshift_image::error::RawError>();
        assert_send_sync::<Vec<u8>>();
    }
}
