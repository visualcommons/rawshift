//! TIFF format support.
//!
//! [gamut-tiff](https://docs.rs/gamut-tiff) reads the files; this
//! crate maps them onto rawshift's RGB image and metadata types.
#![forbid(unsafe_code)]

use gamut_core::DecodeLimits;
#[cfg(feature = "decode")]
use rawshift_image_core::{ImageMetadata, RawError, RawResult, RgbImage};

/// Decode configuration for the TIFF decoder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct TiffDecodeConfig {
    /// The budget the page, and each of its tiles, must fit: 32768 pixels per
    /// side and 2^28 pixels by default, with no byte budget.
    ///
    /// The byte budget counts samples as the file stores them.
    pub limits: DecodeLimits,
}

/// TIFF format marker.
pub struct Tiff;

impl rawshift_image_core::FormatSniffer for Tiff {
    const FORMAT: rawshift_image_core::FormatId = rawshift_image_core::FormatId::Tiff;
    fn matches(data: &[u8]) -> bool {
        data.starts_with(b"II\x2a\0") || data.starts_with(b"MM\0\x2a")
    }
}

/// Decodes the first page and tags it with the colour space its ICC profile
/// describes (see [`probe_color`]). Colour is not managed: grey and palette pages
/// expand to RGB, alpha is dropped, and CMYK is converted without an ink profile.
///
/// The colour of an RGB page is divided by its fourth sample before that sample
/// is dropped, unless `ExtraSamples` declares it unassociated alpha. As libtiff
/// does, gamut-tiff takes an unspecified or undeclared fourth sample, such as a
/// scanner's infrared channel, for associated alpha.
#[cfg(feature = "decode")]
impl rawshift_image_core::ImageDecoder for Tiff {
    type Options = TiffDecodeConfig;
    type Output = RgbImage;
    fn decode(data: &[u8], config: &Self::Options) -> RawResult<Self::Output> {
        use gamut_core::convert::{AlphaPolicy, ConvertPolicy, DepthPolicy};
        use gamut_core::{Cmyk8, DecodeImage, ImageBuf, Rgb16};
        use gamut_tiff::{PhotometricInterpretation, TiffDecoder};

        // Every page but CMYK reaches `Rgb16` without losing depth. gamut holds
        // CMYK at 8 bits only, so `Rescale` applies to 16-bit CMYK alone.
        let policy = ConvertPolicy::lossless()
            .with_alpha(AlphaPolicy::Drop)
            .with_depth(DepthPolicy::Rescale);
        let decoder = TiffDecoder::new()
            .with_limits(config.limits)
            .with_convert_policy(policy);

        let info = decoder.info(data).map_err(decode_error)?;
        let samples = if info.photometric == PhotometricInterpretation::Cmyk {
            let image: ImageBuf<Cmyk8> = decoder.decode_image(data).map_err(decode_error)?;
            image
                .as_samples()
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|&ink| cmyk_to_rgb(ink))
                .collect()
        } else {
            let image: ImageBuf<Rgb16> = decoder.decode_image(data).map_err(decode_error)?;
            image.into_samples()
        };
        RgbImage::with_color(info.width, info.height, samples, probe_color(data))
    }
}

/// The colour space the first page's ICC profile describes, sRGB without one.
///
/// A CMYK page is sRGB whatever its profile says: the profile describes the inks,
/// not the RGB that decoding makes from them.
///
/// Reads the directories; no pixels are decoded. Returns
/// [`UNSPECIFIED`](rawshift_image_core::ColorDescription::UNSPECIFIED) for a file
/// whose metadata cannot be read, which may still decode: gamut-tiff then reports
/// no profile, not even one that is intact.
#[cfg(feature = "decode")]
#[must_use]
pub fn probe_color(data: &[u8]) -> rawshift_image_core::ColorDescription {
    use gamut_tiff::PhotometricInterpretation::Cmyk;
    use rawshift_image_core::{ColorDescription, ContainerColor, resolve_color};

    let decoder = gamut_tiff::TiffDecoder::new();
    if decoder
        .info(data)
        .is_ok_and(|info| info.photometric == Cmyk)
    {
        return ColorDescription::SRGB;
    }
    match decoder.metadata(data) {
        Ok(blocks) => resolve_color(ContainerColor {
            cicp: None,
            icc: blocks.icc.as_deref(),
        }),
        Err(_) => ColorDescription::UNSPECIFIED,
    }
}

/// The RGB an ink mix would show if each ink absorbed exactly its complement.
#[cfg(feature = "decode")]
fn cmyk_to_rgb([c, m, y, k]: [u8; 4]) -> [u16; 3] {
    let paper = |ink: u8| 1.0 - f64::from(ink) / 255.0;
    [c, m, y].map(|ink| (paper(ink) * paper(k) * 65535.0).round() as u16)
}

/// Maps a gamut-tiff decode error by cause: an unsupported feature, a refused
/// budget, or a malformed file.
#[cfg(feature = "decode")]
fn decode_error(source: gamut_core::Error) -> RawError {
    match RawError::gamut_decode("failed to decode TIFF image", source) {
        RawError::Gamut { context, source } => {
            RawError::Format(rawshift_image_core::FormatError::ImageDecode {
                format: "TIFF",
                message: format!("{context}: {source}"),
            })
        }
        classified => classified,
    }
}

/// Read a TIFF's EXIF directories, its ICC, XMP, and IPTC blocks, and its C2PA
/// manifest store, without decoding pixels.
///
/// Returns what can be read: a file whose directories are malformed yields
/// default (empty) metadata, and one with an unreadable EXIF or GPS pointer
/// yields no ICC, XMP, IPTC, or C2PA.
#[cfg(feature = "decode")]
pub fn read_metadata(data: &[u8]) -> ImageMetadata {
    use rawshift_image_metadata::exif::ExifParser;

    // The whole file is a TIFF stream, so the parser sees every tag of IFD 0,
    // where gamut-tiff reports only the descriptive ones.
    let mut metadata = ExifParser::parse_exif_blob(data);
    match gamut_tiff::TiffDecoder::new().metadata(data) {
        Ok(blocks) => {
            metadata.xmp = blocks.xmp;
            metadata.icc_profile = blocks.icc;
            metadata.iptc_raw = blocks.iptc;
            metadata.c2pa = blocks.c2pa;
        }
        Err(e) => tracing::warn!("Skipping TIFF metadata blocks: {e}"),
    }
    metadata
}

#[cfg(all(test, feature = "decode"))]
mod tests {
    use super::*;
    use gamut_core::{
        Bilevel, Cmyk8, Dimensions, EncodeImage, Gray16, ImageRef, Indexed8, Palette, Pixel, Rgb8,
        Rgba8,
    };
    use gamut_tiff::{Compression, TiffEncoder};
    use rawshift_image_core::{ColorDescription, ImageDecoder};

    fn page<P: Pixel>(encoder: TiffEncoder, samples: &[P::Sample], width: u32) -> Vec<u8>
    where
        TiffEncoder: EncodeImage<P>,
    {
        let height = samples.len() as u32 / P::CHANNELS as u32 / width;
        let dimensions = Dimensions::new(width, height).unwrap();
        encoder
            .encode_to_vec(ImageRef::<P>::new(samples, dimensions).unwrap())
            .unwrap()
    }

    fn decode(data: &[u8]) -> Vec<u16> {
        let image = Tiff::decode(data, &TiffDecodeConfig::default()).unwrap();
        image.data().to_vec()
    }

    #[test]
    fn decodes_both_byte_orders_and_every_byte_compression() {
        let samples: Vec<u8> = (0..8 * 4 * 3).map(|v| (v * 5 % 251) as u8).collect();
        let expected: Vec<u16> = samples.iter().map(|&v| u16::from(v) * 257).collect();
        for order in [
            gamut_tiff::ByteOrder::LittleEndian,
            gamut_tiff::ByteOrder::BigEndian,
        ] {
            for compression in [
                Compression::None,
                Compression::PackBits,
                Compression::Lzw,
                Compression::Deflate,
            ] {
                let encoder = TiffEncoder::new()
                    .with_byte_order(order)
                    .with_compression(compression);
                let data = page::<Rgb8>(encoder, &samples, 8);
                assert_eq!(decode(&data), expected, "{order:?} {compression:?}");
            }
        }
    }

    #[test]
    fn grey_and_bilevel_expand_to_rgb() {
        let grey = page::<Gray16>(TiffEncoder::new(), &[0x1234, 0xABCD], 2);
        assert_eq!(decode(&grey), [[0x1234; 3], [0xABCD; 3]].concat());

        let bilevel = page::<Bilevel>(TiffEncoder::new(), &[255, 0], 2);
        assert_eq!(decode(&bilevel), [[65535; 3], [0; 3]].concat());
    }

    #[test]
    fn palette_pages_expand_to_rgb() {
        let palette = Palette::new(&[[255, 0, 0], [0, 128, 255]]).unwrap();
        let dimensions = Dimensions::new(2, 1).unwrap();
        let indices = ImageRef::<Indexed8>::new(&[1, 0], dimensions).unwrap();
        let mut data = Vec::new();
        TiffEncoder::new()
            .encode_indexed8(indices, &palette, &mut data)
            .unwrap();
        assert_eq!(decode(&data), [0, 128 * 257, 65535, 65535, 0, 0]);
    }

    #[test]
    fn alpha_is_dropped_after_undoing_premultiplication() {
        let unassociated = page::<Rgba8>(TiffEncoder::new(), &[100, 50, 0, 128], 1);
        assert_eq!(decode(&unassociated), [100 * 257, 50 * 257, 0]);

        // Rewrites the ExtraSamples entry: tag 338, type SHORT, count 1, value 2.
        let entry = |tag: u8, value: u8| [[tag, 1, 3, 0], [1, 0, 0, 0], [value, 0, 0, 0]].concat();
        let at = unassociated
            .windows(12)
            .position(|w| w == entry(82, 2))
            .unwrap();
        for (case, replacement) in [
            ("associated", entry(82, 1)),
            ("unspecified", entry(82, 0)),
            // Tag 337 (TargetPrinter) in its place, which no decoder reads.
            ("absent", entry(81, 0)),
        ] {
            let mut data = unassociated.clone();
            data[at..at + 12].copy_from_slice(&replacement);
            for (got, premultiplied) in decode(&data).into_iter().zip([100, 50, 0]) {
                let expected = premultiplied * 65535 / 128;
                assert!(
                    u32::from(got).abs_diff(expected) <= 257,
                    "{case}: {got} {expected}"
                );
            }
        }
    }

    #[test]
    fn an_unreadable_exif_or_gps_pointer_drops_the_other_blocks() {
        use gamut_exif::{ByteOrder, Exif, ExifTag, Value};
        use gamut_tiff::TiffMetadata;
        use rawshift_image_core::metadata::URational;

        let mut exif = Exif::new(ByteOrder::LittleEndian);
        exif.set_tag(ExifTag::Make, Value::Ascii("SONY".into()));
        exif.set_tag(ExifTag::PhotographicSensitivity, Value::Short(vec![800]));
        let latitude = vec![(40, 1), (44, 1), (0, 1)];
        exif.set_tag(ExifTag::GpsLatitude, Value::Rational(latitude));
        exif.set_tag(ExifTag::GpsLatitudeRef, Value::Ascii("N".into()));
        let (icc, xmp, iptc) = (vec![7; 132], b"<x/>".to_vec(), vec![0x1C, 2, 5, 0, 1, b'A']);
        let blocks = TiffMetadata::new()
            .with_exif(exif)
            .with_icc(icc.clone())
            .with_xmp(xmp.clone())
            .with_iptc(iptc.clone());
        let data = page::<Rgb8>(TiffEncoder::new().with_tiff_metadata(blocks), &[0; 3], 1);

        let read = read_metadata(&data);
        assert_eq!(read.camera.make, "SONY");
        assert_eq!(read.exif.iso, Some(800));
        assert_eq!(
            read.gps.latitude,
            Some([40, 44, 0].map(|v| URational::new(v, 1)))
        );
        assert_eq!(read.icc_profile, Some(icc));
        assert_eq!(read.xmp, Some(xmp));
        assert_eq!(read.iptc_raw, Some(iptc));

        // The Exif (34665) and GPS (34853) entries: tag, type LONG, count 1, offset.
        for tag in [34665_u16, 34853] {
            let [low, high] = tag.to_le_bytes();
            let entry = [low, high, 4, 0, 1, 0, 0, 0];
            let at = data.windows(8).position(|w| w == entry).unwrap();
            let mut dangling = data.clone();
            dangling[at + 8..at + 12].copy_from_slice(&[0xF0, 0xFF, 0xFF, 0xFF]);

            let read = read_metadata(&dangling);
            assert_eq!(read.camera.make, "SONY", "{tag}");
            assert_eq!(
                (read.icc_profile, read.xmp, read.iptc_raw),
                (None, None, None),
                "{tag}"
            );
            // The page still decodes. Its profile is unknown, so sRGB is not claimed.
            let image = Tiff::decode(&dangling, &TiffDecodeConfig::default()).unwrap();
            assert_eq!(image.color(), ColorDescription::UNSPECIFIED, "{tag}");
        }
    }

    #[test]
    fn cmyk_converts_to_rgb() {
        let inks = [
            [0, 0, 0, 0],         // paper
            [255, 0, 0, 0],       // cyan
            [0, 0, 0, 255],       // black
            [255, 255, 255, 255], // every ink
        ];
        let data = page::<Cmyk8>(TiffEncoder::new(), &inks.concat(), 4);
        assert_eq!(
            decode(&data),
            [[65535; 3], [0, 65535, 65535], [0; 3], [0; 3]].concat()
        );
        // A profile on a CMYK page describes the inks, not the decoded RGB.
        let encoder = TiffEncoder::new().with_icc_profile(&[7; 132]);
        let data = page::<Cmyk8>(encoder, &inks.concat(), 4);
        let image = Tiff::decode(&data, &TiffDecodeConfig::default()).unwrap();
        assert_eq!(image.color(), ColorDescription::SRGB);

        // Both inks scale the light that paper reflects.
        assert_eq!(cmyk_to_rgb([51, 0, 0, 51]), [41942, 52428, 52428]);
    }

    #[test]
    fn a_page_past_the_budget_is_refused() {
        let data = page::<Rgb8>(TiffEncoder::new(), &[0; 8 * 4 * 3], 8);
        let decode = |limits| Tiff::decode(&data, &TiffDecodeConfig { limits });
        let limits = DecodeLimits::new();
        assert!(decode(limits.with_max_pixels(32).with_max_image_bytes(96)).is_ok());
        for limits in [
            limits.with_max_pixels(31),
            limits.with_max_width(7),
            limits.with_max_height(3),
            limits.with_max_image_bytes(95),
        ] {
            let err = decode(limits).unwrap_err();
            assert!(matches!(err, RawError::LimitExceeded { .. }), "{err}");
        }
    }

    #[test]
    fn unsupported_and_malformed_pages_are_told_apart() {
        let data = page::<Rgb8>(TiffEncoder::new(), &[0; 3], 1);
        let malformed = Tiff::decode(&data[..data.len() - 1], &TiffDecodeConfig::default());
        assert!(matches!(malformed, Err(RawError::Format(_))));

        // Old-style JPEG (compression 6) has no decoder. The entry is
        // tag, type SHORT, count 1, value.
        let entry = |value: u8| [[3, 1, 3, 0], [1, 0, 0, 0], [value, 0, 0, 0]].concat();
        let at = data.windows(12).position(|w| w == entry(1)).unwrap();
        let mut jpeg = data.clone();
        jpeg[at..at + 12].copy_from_slice(&entry(6));
        let err = Tiff::decode(&jpeg, &TiffDecodeConfig::default()).unwrap_err();
        assert!(err.is_unsupported(), "{err}");
    }
}
