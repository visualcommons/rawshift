//! Reading metadata without decoding pixels.

use super::StandardFormat;

/// Extract EXIF, ICC, and XMP metadata, and the C2PA manifest store, from a
/// standard image without decoding pixel data.
///
/// Reads embedded EXIF from image file bytes and maps the tags to the unified
/// [`ImageMetadata`](crate::core::metadata::ImageMetadata) type.  Returns a
/// default (empty) `ImageMetadata` when
/// the format carries no EXIF or when the format is not supported for metadata
/// extraction (e.g. GIF, SVG, APV).
///
/// # Supported formats
/// | Format | Metadata source |
/// |--------|----------------|
/// | JPEG   | APP1 EXIF + APP1 XMP + APP2 ICC segments (requires `jpeg`) |
/// | TIFF   | IFD0 EXIF tags, plus ICC, XMP, and IPTC (requires `tiff`) |
/// | WebP   | gamut-webp EXIF + ICC + XMP chunks (requires `webp-decode` or `webp-encode`) |
/// | AVIF   | gamut-avif Exif + ICC + XMP items (requires `avif-decode`) |
/// | PNG    | eXIf + iCCP + XMP iTXt chunks (requires `png`) |
/// | HEIC   | HEIF Exif + ICC + XMP items (requires the `heic` feature) |
/// | JXL    | ICC profile only, where it describes the decoded samples (requires `jxl-decode`); EXIF and XMP are not read yet |
/// | GIF / SVG / APV | returns empty metadata |
///
/// [`ImageMetadata::c2pa`](crate::core::metadata::ImageMetadata::c2pa) is read
/// from TIFF, WebP, AVIF, PNG, and HEIC. A store in a JPEG or JXL is not located.
///
/// When the `exif` feature is disabled the crate has no EXIF parser, so this
/// degrades to returning empty metadata for every format.
#[cfg(feature = "exif")]
pub fn read_standard_image_metadata(
    data: &[u8],
    format: StandardFormat,
) -> crate::core::metadata::ImageMetadata {
    use crate::metadata::exif::{ExifContainer, ExifParser};

    // HEIC goes through gamut-heic so that ICC and XMP are extracted alongside
    // EXIF (pure container work — no hardware decoder involved).
    #[cfg(feature = "heic-decode")]
    if format == StandardFormat::Heic {
        return crate::formats::heic::read_heic_metadata(data);
    }

    // AVIF likewise goes through gamut-avif's item surface (pure container
    // work — no hardware decoder involved).
    #[cfg(feature = "avif-decode")]
    if format == StandardFormat::Avif {
        return crate::formats::avif::read_avif_metadata(data);
    }

    // JPEG goes through gamut-jpeg's APP-segment reader (no pixel decoding) so
    // that ICC and XMP are extracted alongside EXIF.
    #[cfg(any(feature = "jpeg-decode", feature = "jpeg-encode"))]
    if format == StandardFormat::Jpeg {
        return read_jpeg_metadata(data);
    }

    // PNG goes through gamut-png's chunk reader (no pixel decoding) so that
    // ICC and XMP are extracted alongside EXIF.
    #[cfg(any(feature = "png-decode", feature = "png-encode"))]
    if format == StandardFormat::Png {
        return read_png_metadata(data);
    }

    // WebP metadata chunks are located by gamut-webp and parsed through the
    // unified gamut-metadata model before being projected into ImageMetadata.
    #[cfg(any(feature = "webp-decode", feature = "webp-encode"))]
    if format == StandardFormat::WebP {
        return read_webp_metadata(data);
    }

    // gamut-tiff adds the ICC, XMP, and IPTC blocks to the EXIF directories.
    #[cfg(any(feature = "tiff-decode", feature = "tiff-encode"))]
    if format == StandardFormat::Tiff {
        return rawshift_image_tiff::read_metadata(data);
    }

    // JXL: only the profile is read, because the colour tag of a decoded image
    // defers to it.
    #[cfg(feature = "jxl-decode")]
    if format == StandardFormat::Jxl {
        return crate::core::metadata::ImageMetadata {
            icc_profile: rawshift_image_jxl::read_icc_profile(data),
            ..Default::default()
        };
    }

    let container = match format {
        StandardFormat::Tiff => ExifContainer::Tiff,
        // Formats without an EXIF extraction path (GIF, SVG, JXL, …), plus
        // JPEG/PNG/AVIF when no feature compiled the gamut metadata reader in.
        _ => return crate::core::metadata::ImageMetadata::default(),
    };

    ExifParser::parse_from_bytes(data, container)
}

/// Extract EXIF / ICC / XMP / C2PA from WebP RIFF chunks via `gamut-webp` and
/// `gamut-metadata`.
#[cfg(all(
    feature = "exif",
    any(feature = "webp-decode", feature = "webp-encode")
))]
fn read_webp_metadata(data: &[u8]) -> crate::core::metadata::ImageMetadata {
    rawshift_image_webp::read_metadata(data)
}

/// Extract EXIF / ICC / XMP from a JPEG's APP segments via `gamut-jpeg`.
///
/// Returns default (empty) metadata when the stream is malformed or carries
/// none of the three payloads.
#[cfg(all(
    feature = "exif",
    any(feature = "jpeg-decode", feature = "jpeg-encode")
))]
fn read_jpeg_metadata(data: &[u8]) -> crate::core::metadata::ImageMetadata {
    use crate::metadata::exif::ExifParser;

    let Ok(meta) = gamut_jpeg::JpegDecoder::new().metadata(data) else {
        return crate::core::metadata::ImageMetadata::default();
    };
    let mut md = match &meta.exif {
        Some(blob) => ExifParser::parse_exif_blob(blob),
        None => crate::core::metadata::ImageMetadata::default(),
    };
    md.icc_profile = meta.icc;
    md.xmp = meta.xmp;
    md
}

/// Extract EXIF / ICC / XMP / C2PA from a PNG's ancillary chunks via `gamut-png`.
///
/// No pixels are decoded; the decoder's default 16 MiB budget for inflated
/// metadata bounds the cost on hostile input.
///
/// Returns default (empty) metadata when the stream is malformed or carries
/// none of these payloads.
#[cfg(all(feature = "exif", any(feature = "png-decode", feature = "png-encode")))]
fn read_png_metadata(data: &[u8]) -> crate::core::metadata::ImageMetadata {
    use crate::metadata::exif::ExifParser;

    let Ok(png) = gamut_png::metadata(data) else {
        return crate::core::metadata::ImageMetadata::default();
    };
    let mut md = match &png.exif {
        Some(blob) => ExifParser::parse_exif_blob(blob),
        None => crate::core::metadata::ImageMetadata::default(),
    };
    md.xmp = png.xmp().map(<[u8]>::to_vec);
    md.icc_profile = png.icc_profile.map(|icc| icc.profile);
    md.c2pa = png.c2pa;
    md
}

/// Extract EXIF metadata from a standard image without decoding pixel data.
///
/// This is the `exif`-feature-disabled build: the crate carries no EXIF parser,
/// so empty metadata is always returned. See the `exif`-enabled variant for the
/// documented behaviour.
#[cfg(not(feature = "exif"))]
pub fn read_standard_image_metadata(
    _data: &[u8],
    _format: StandardFormat,
) -> crate::core::metadata::ImageMetadata {
    crate::core::metadata::ImageMetadata::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_metadata_unsupported_format_returns_default() {
        // GIF has no EXIF support → returns empty metadata (no panic)
        let gif_header = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\x00\x3b";
        let md = read_standard_image_metadata(gif_header, StandardFormat::Gif);
        assert!(md.camera.make.is_empty());
        assert!(md.exif.iso.is_none());
    }

    #[test]
    fn read_metadata_invalid_data_returns_default() {
        // Garbage data → no EXIF segment found → we return default
        let junk = b"\x00\x01\x02\x03\x04\x05\x06\x07";
        let md = read_standard_image_metadata(junk, StandardFormat::Jpeg);
        assert!(md.camera.make.is_empty());
    }

    #[cfg(feature = "avif")]
    #[test]
    fn avif_exif_round_trip() {
        use crate::core::RgbImage;
        use crate::core::metadata::*;
        use crate::formats::encode_rgb_image;
        use crate::formats::export::{
            AvifEncodeConfig, CommonEncodeOptions, EncodeOptions, MetadataEmbedOptions,
        };

        // Build a 2×2 synthetic image (solid red).
        let data: Vec<u16> = vec![65535, 0, 0, 65535, 0, 0, 65535, 0, 0, 65535, 0, 0];
        let rgb = RgbImage::new(2, 2, data).expect("valid RGB buffer");

        // Build metadata with known EXIF values.
        let md = ImageMetadata {
            camera: CameraInfo {
                make: "TestMake".to_string(),
                model: "TestModel".to_string(),
                ..Default::default()
            },
            exif: ExifInfo {
                iso: Some(400),
                focal_length: Some(URational::new(50, 1)),
                ..Default::default()
            },
            datetime: DateTimeInfo {
                datetime_original: Some("2025:06:15 12:00:00".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };

        let tmp = std::env::temp_dir().join("rawshift_avif_exif_test.avif");
        let opts = EncodeOptions::Avif(AvifEncodeConfig {
            common: CommonEncodeOptions {
                metadata: MetadataEmbedOptions {
                    embed_icc: false,
                    ..MetadataEmbedOptions::default()
                },
                ..Default::default()
            },
            ..AvifEncodeConfig::default()
        });
        encode_rgb_image(&rgb, &md, &tmp, &opts).expect("encode AVIF");

        // Read back the AVIF file and extract metadata.
        let avif_bytes = std::fs::read(&tmp).expect("read back AVIF");
        let read_md = read_standard_image_metadata(&avif_bytes, StandardFormat::Avif);

        // Verify core EXIF tags survived the round-trip.
        assert_eq!(read_md.camera.make, "TestMake", "make round-trip");
        assert_eq!(read_md.camera.model, "TestModel", "model round-trip");
        assert_eq!(read_md.exif.iso, Some(400), "ISO round-trip");
        assert_eq!(
            read_md.exif.focal_length.map(|r| r.numerator),
            Some(50),
            "focal_length round-trip"
        );
        assert_eq!(
            read_md.datetime.datetime_original,
            Some("2025:06:15 12:00:00".to_string()),
            "datetime_original round-trip"
        );

        let _ = std::fs::remove_file(&tmp);
    }
}
