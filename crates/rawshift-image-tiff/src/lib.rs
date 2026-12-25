//! TIFF format support.
//!
//! [gamut-tiff](https://docs.rs/gamut-tiff) reads and writes the files; this
//! crate maps them onto rawshift's RGB image and metadata types.
#![forbid(unsafe_code)]

use gamut_core::DecodeLimits;
use rawshift_image_core::{BitDepth, MetadataEmbedOptions};
#[cfg(any(feature = "decode", feature = "encode"))]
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

/// How the TIFF encoder compresses image data. Every choice is lossless.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TiffCompression {
    /// No compression: fastest, largest, and read by every TIFF reader.
    None,
    /// Byte-oriented run lengths. Rarely shrinks photographs.
    PackBits,
    /// LZW over horizontally differenced samples.
    Lzw,
    /// Adobe Deflate over horizontally differenced samples.
    #[default]
    Deflate,
}

/// Encode options for the TIFF encoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TiffEncodeOptions {
    /// How the image data is compressed.
    pub compression: TiffCompression,
    /// Bits per sample: `BitDepth::Eight` or `BitDepth::Sixteen`.
    pub bit_depth: BitDepth,
    /// Which metadata blocks are written.
    pub metadata: MetadataEmbedOptions,
}

impl Default for TiffEncodeOptions {
    fn default() -> Self {
        Self {
            compression: TiffCompression::default(),
            bit_depth: BitDepth::Sixteen,
            metadata: MetadataEmbedOptions::default(),
        }
    }
}

/// TIFF format marker.
pub struct Tiff;

impl rawshift_image_core::FormatSniffer for Tiff {
    const FORMAT: rawshift_image_core::FormatId = rawshift_image_core::FormatId::Tiff;
    fn matches(data: &[u8]) -> bool {
        data.starts_with(b"II\x2a\0") || data.starts_with(b"MM\0\x2a")
    }
}

/// Decodes the first page. Colour is not managed: grey and palette pages expand
/// to RGB, alpha is dropped, and CMYK is converted without an ink profile.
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
        RgbImage::new(info.width, info.height, samples)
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

/// Read a TIFF's EXIF directories and its ICC, XMP, and IPTC blocks, without
/// decoding pixels.
///
/// Returns what can be read: a file whose directories are malformed yields
/// default (empty) metadata, and one with an unreadable EXIF or GPS pointer
/// yields no ICC, XMP, or IPTC.
#[cfg(any(feature = "decode", feature = "encode"))]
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
        }
        Err(e) => tracing::warn!("Skipping TIFF metadata blocks: {e}"),
    }
    metadata
}

#[cfg(feature = "encode")]
impl rawshift_image_core::ImageEncoder for Tiff {
    type Options = TiffEncodeOptions;
    type Input = RgbImage;
    fn encode_to_writer<W: std::io::Write>(
        input: &Self::Input,
        metadata: &ImageMetadata,
        options: &Self::Options,
        mut writer: W,
    ) -> RawResult<()> {
        writer.write_all(&encode(input, metadata, options)?)?;
        Ok(())
    }
}

#[cfg(feature = "encode")]
fn encode(
    image: &RgbImage,
    metadata: &ImageMetadata,
    options: &TiffEncodeOptions,
) -> RawResult<Vec<u8>> {
    use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8, Rgb16};
    use gamut_tiff::{Compression, Predictor, TiffEncoder, TiffMetadata};
    use rawshift_image_core::EncodeError;
    use rawshift_image_metadata::{exif::ExifBuilder, icc::IccProfile, xmp};

    let error = |error: gamut_core::Error| {
        RawError::Encode(EncodeError::Encoding {
            format: "TIFF",
            message: error.to_string(),
        })
    };

    // Differencing neighbouring samples is what makes the two dictionary coders
    // shrink photographs.
    let (compression, predictor) = match options.compression {
        TiffCompression::None => (Compression::None, Predictor::None),
        TiffCompression::PackBits => (Compression::PackBits, Predictor::None),
        TiffCompression::Lzw => (Compression::Lzw, Predictor::HorizontalDifferencing),
        TiffCompression::Deflate => (Compression::Deflate, Predictor::HorizontalDifferencing),
    };

    let mut blocks = TiffMetadata::new();
    if options.metadata.embed_exif {
        blocks = blocks.with_exif(ExifBuilder::new(metadata).build());
    }
    if options.metadata.embed_icc {
        blocks = blocks.with_icc(IccProfile::srgb().as_bytes().to_vec());
    }
    if options.metadata.embed_xmp
        && let Some(packet) = &metadata.xmp
    {
        match xmp::validate(packet) {
            Ok(()) => blocks = blocks.with_xmp(packet.clone()),
            Err(e) => tracing::warn!("Failed to embed XMP in TIFF: {e}"),
        }
    }

    let encoder = TiffEncoder::new()
        .with_compression(compression)
        .with_predictor(predictor)
        .with_tiff_metadata(blocks);
    let dimensions = Dimensions::new(image.width(), image.height()).map_err(error)?;
    match options.bit_depth {
        BitDepth::Eight => {
            let samples: Vec<u8> = image.data().iter().map(|&v| (v >> 8) as u8).collect();
            let page = ImageRef::<Rgb8>::new(&samples, dimensions).map_err(error)?;
            encoder.encode_to_vec(page).map_err(error)
        }
        BitDepth::Sixteen => {
            let page = ImageRef::<Rgb16>::new(image.data(), dimensions).map_err(error)?;
            encoder.encode_to_vec(page).map_err(error)
        }
        requested => Err(RawError::Encode(EncodeError::UnsupportedBitDepth {
            format: "TIFF",
            requested,
        })),
    }
}

#[cfg(all(test, feature = "decode"))]
mod tests {
    use super::*;
    use gamut_core::{
        Bilevel, Cmyk8, Dimensions, EncodeImage, Gray16, ImageRef, Indexed8, Palette, Pixel, Rgb8,
        Rgba8,
    };
    use gamut_tiff::{Compression, TiffEncoder};
    use rawshift_image_core::ImageDecoder;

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
        let mut data = page::<Rgba8>(TiffEncoder::new(), &[100, 50, 0, 128], 1);
        assert_eq!(decode(&data), [100 * 257, 50 * 257, 0]);

        // ExtraSamples 2 (unassociated) to 1 (associated).
        let entry = |value: u8| [[82, 1, 3, 0], [1, 0, 0, 0], [value, 0, 0, 0]].concat();
        let at = data.windows(12).position(|w| w == entry(2)).unwrap();
        data[at..at + 12].copy_from_slice(&entry(1));
        let straight = decode(&data);
        for (got, premultiplied) in straight.into_iter().zip([100, 50, 0]) {
            let expected = premultiplied * 65535 / 128;
            assert!(u32::from(got).abs_diff(expected) <= 257, "{got} {expected}");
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

        // JPEG-in-TIFF (compression 7) has no decoder. The entry is
        // tag, type SHORT, count 1, value.
        let entry = |value: u8| [[3, 1, 3, 0], [1, 0, 0, 0], [value, 0, 0, 0]].concat();
        let at = data.windows(12).position(|w| w == entry(1)).unwrap();
        let mut jpeg = data.clone();
        jpeg[at..at + 12].copy_from_slice(&entry(7));
        let err = Tiff::decode(&jpeg, &TiffDecodeConfig::default()).unwrap_err();
        assert!(err.is_unsupported(), "{err}");
    }
}

#[cfg(all(test, feature = "decode", feature = "encode"))]
mod encode_tests {
    use super::*;
    use rawshift_image_core::{EncodeError, ImageDecoder, ImageEncoder};

    fn gradient() -> RgbImage {
        let samples = (0..64 * 32 * 3).map(|v: u32| (v * 11) as u16).collect();
        RgbImage::new(64, 32, samples).unwrap()
    }

    #[test]
    fn every_compression_round_trips_at_both_depths() {
        let image = gradient();
        for compression in [
            TiffCompression::None,
            TiffCompression::PackBits,
            TiffCompression::Lzw,
            TiffCompression::Deflate,
        ] {
            for bit_depth in [BitDepth::Eight, BitDepth::Sixteen] {
                let options = TiffEncodeOptions {
                    compression,
                    bit_depth,
                    ..TiffEncodeOptions::default()
                };
                let data =
                    Tiff::encode_to_vec(&image, &ImageMetadata::default(), &options).unwrap();
                let info = gamut_tiff::TiffDecoder::new().info(&data).unwrap();
                assert_eq!(info.bits_per_sample, u32::from(bit_depth.bits()));

                let decoded = Tiff::decode(&data, &TiffDecodeConfig::default()).unwrap();
                let expected: Vec<u16> = match bit_depth {
                    BitDepth::Eight => image.data().iter().map(|&v| (v >> 8) * 257).collect(),
                    _ => image.data().to_vec(),
                };
                assert_eq!(decoded.data(), expected, "{compression:?} {bit_depth:?}");
            }
        }
    }

    #[test]
    fn the_default_is_deflate_with_a_predictor() {
        let data = Tiff::encode_to_vec(
            &gradient(),
            &ImageMetadata::default(),
            &TiffEncodeOptions::default(),
        )
        .unwrap();
        let info = gamut_tiff::TiffDecoder::new().info(&data).unwrap();
        assert_eq!(info.compression, gamut_tiff::Compression::Deflate);
        assert_eq!(
            info.predictor,
            gamut_tiff::Predictor::HorizontalDifferencing
        );
    }

    #[test]
    fn depths_tiff_does_not_store_are_refused() {
        let options = TiffEncodeOptions {
            bit_depth: BitDepth::Ten,
            ..TiffEncodeOptions::default()
        };
        assert!(matches!(
            Tiff::encode_to_vec(&gradient(), &ImageMetadata::default(), &options),
            Err(RawError::Encode(EncodeError::UnsupportedBitDepth { .. }))
        ));
    }
}
