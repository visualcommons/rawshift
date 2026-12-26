//! Pure-Rust WebP decoding, encoding, and metadata support via `gamut-webp`.
#![forbid(unsafe_code)]

use rawshift_image_core::{FormatId, FormatSniffer};
#[cfg(any(feature = "decode", feature = "encode"))]
use rawshift_image_core::{RawError, RawResult, RgbImage};

/// Configuration for the pure-Rust `gamut-webp` decoder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct WebpDecodeConfig {}

/// WebP format marker.
pub struct WebP;

impl FormatSniffer for WebP {
    const FORMAT: FormatId = FormatId::WebP;

    fn matches(data: &[u8]) -> bool {
        data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP"
    }
}

#[cfg(feature = "decode")]
impl rawshift_image_core::ImageDecoder for WebP {
    type Options = WebpDecodeConfig;
    type Output = RgbImage;

    fn decode(data: &[u8], options: &Self::Options) -> RawResult<Self::Output> {
        decode(data, options)
    }
}

/// Decode a WebP still image into 16-bit RGB samples.
#[cfg(feature = "decode")]
pub fn decode(data: &[u8], _config: &WebpDecodeConfig) -> RawResult<RgbImage> {
    use gamut_core::convert::{AlphaPolicy, ConvertPolicy};
    use gamut_core::{DecodeImage, ImageBuf, Rgb8};
    use gamut_webp::WebpDecoder;
    use rawshift_image_core::FormatError;

    // RGB output: an alpha channel is dropped, never refused.
    let decoder = WebpDecoder::new()
        .with_convert_policy(ConvertPolicy::lossless().with_alpha(AlphaPolicy::Drop));
    let decoded: ImageBuf<Rgb8> = decoder.decode_image(data).map_err(|error| {
        RawError::Format(FormatError::ImageDecode {
            format: "WebP",
            message: error.to_string(),
        })
    })?;
    let dimensions = decoded.dimensions();
    let samples = decoded
        .as_samples()
        .iter()
        .map(|&value| u16::from(value) * 257)
        .collect();
    RgbImage::with_color(
        dimensions.width(),
        dimensions.height(),
        samples,
        probe_color(data),
    )
}

/// The colour space a WebP's embedded ICC profile describes, sRGB without one.
///
/// Walks the RIFF chunks; no image data is decoded. Returns
/// [`UNSPECIFIED`](rawshift_image_core::ColorDescription::UNSPECIFIED) for a
/// file whose chunks cannot be read.
#[cfg(feature = "decode")]
#[must_use]
pub fn probe_color(data: &[u8]) -> rawshift_image_core::ColorDescription {
    use rawshift_image_core::{ColorDescription, ContainerColor, resolve_color};

    match gamut_webp::WebpDecoder::new().metadata(data) {
        Ok(meta) => resolve_color(ContainerColor {
            cicp: None,
            icc: meta.icc.as_deref(),
        }),
        Err(_) => ColorDescription::UNSPECIFIED,
    }
}

#[cfg(feature = "encode")]
impl rawshift_image_core::ImageEncoder for WebP {
    type Options = ();
    type Input = RgbImage;

    fn encode_to_writer<W: std::io::Write>(
        input: &Self::Input,
        metadata: &rawshift_image_core::ImageMetadata,
        _: &Self::Options,
        mut writer: W,
    ) -> RawResult<()> {
        use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8};
        use gamut_webp::WebpEncoder;
        use rawshift_image_core::EncodeError;
        use rawshift_image_metadata::{exif::ExifBuilder, icc::IccProfile};

        let encoding_error = |error: gamut_core::Error| {
            RawError::Encode(EncodeError::Encoding {
                format: "WebP",
                message: error.to_string(),
            })
        };
        let dimensions = Dimensions::new(input.width(), input.height()).map_err(encoding_error)?;
        let samples: Vec<u8> = input
            .data()
            .iter()
            .map(|value| (value >> 8) as u8)
            .collect();
        let image = ImageRef::<Rgb8>::new(&samples, dimensions).map_err(encoding_error)?;

        let srgb = IccProfile::srgb();
        let color =
            rawshift_image_core::declare_color(input.color(), metadata.icc_profile.as_deref());
        let mut encoder = WebpEncoder::lossy(75);
        if let Some(icc) = color.to_icc_profile(srgb.as_bytes()) {
            encoder = encoder.with_icc_profile(&icc);
        }
        if let Ok(exif) = ExifBuilder::new(metadata).build_bytes() {
            encoder = encoder.with_exif(&exif);
        }
        if let Some(xmp) = metadata.xmp.as_deref()
            && gamut_xmp::XmpMeta::parse(xmp).is_ok()
        {
            encoder = encoder.with_xmp(xmp);
        }

        let output = encoder.encode_to_vec(image).map_err(encoding_error)?;
        writer.write_all(&output)?;
        Ok(())
    }
}

/// Extract EXIF, ICC, and XMP metadata, and the C2PA manifest store, from a WebP
/// container.
#[cfg(any(feature = "decode", feature = "encode"))]
pub fn read_metadata(data: &[u8]) -> rawshift_image_core::ImageMetadata {
    let mut metadata = read_blocks(data);
    metadata.c2pa = read_c2pa(data);
    metadata
}

/// The payload of the first `C2PA` chunk.
#[cfg(any(feature = "decode", feature = "encode"))]
fn read_c2pa(data: &[u8]) -> Option<Vec<u8>> {
    let chunk = gamut_webp::c2pa_span(data).ok()??;
    // The span includes the chunk's eight-byte header.
    let start = usize::try_from(chunk.start).ok()?.checked_add(8)?;
    let end = usize::try_from(chunk.end).ok()?;
    data.get(start..end).map(<[u8]>::to_vec)
}

/// The EXIF, ICC, and XMP chunks.
#[cfg(any(feature = "decode", feature = "encode"))]
fn read_blocks(data: &[u8]) -> rawshift_image_core::ImageMetadata {
    use gamut_metadata::{Metadata, MetadataBlock};

    let Ok(metadata) = gamut_webp::WebpDecoder::new().metadata(data) else {
        return rawshift_image_core::ImageMetadata::default();
    };
    let mut blocks = Vec::with_capacity(3);
    if let Some(exif) = metadata.exif.as_deref() {
        blocks.push(MetadataBlock::Exif(exif));
    }
    if let Some(xmp) = metadata.xmp.as_deref() {
        blocks.push(MetadataBlock::Xmp(xmp));
    }
    if let Some(icc) = metadata.icc.as_deref() {
        blocks.push(MetadataBlock::Icc(icc));
    }
    let Ok(model) = Metadata::parse_blocks(&blocks) else {
        return rawshift_image_core::ImageMetadata::default();
    };
    rawshift_image_metadata::bridge::from_gamut(&model)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_webp_container() {
        assert!(WebP::matches(b"RIFF\x04\x00\x00\x00WEBP"));
        assert!(!WebP::matches(b"not a WebP file"));
    }

    #[cfg(all(feature = "decode", feature = "encode"))]
    #[test]
    fn encode_decode_round_trip_preserves_dimensions_and_metadata() {
        use rawshift_image_core::{ImageDecoder, ImageEncoder, ImageMetadata};

        let image = RgbImage::new(
            2,
            2,
            vec![
                0xffff, 0, 0, 0, 0xffff, 0, 0, 0, 0xffff, 0xffff, 0xffff, 0xffff,
            ],
        )
        .expect("valid image");
        let mut encoded = Vec::new();
        WebP::encode_to_writer(&image, &ImageMetadata::default(), &(), &mut encoded)
            .expect("encode WebP");

        let decoded = WebP::decode(&encoded, &WebpDecodeConfig::default()).expect("decode WebP");
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
        assert_eq!(decoded.data().len(), image.data().len());
        assert!(read_metadata(&encoded).icc_profile.is_some());
    }

    #[cfg(all(feature = "decode", feature = "encode"))]
    #[test]
    fn a_file_cut_off_in_its_chunks_is_not_reported_as_srgb() {
        use rawshift_image_core::{ColorDescription, ImageEncoder, ImageMetadata};

        let image = RgbImage::new(1, 1, vec![0; 3]).expect("valid image");
        let mut webp = Vec::new();
        WebP::encode_to_writer(&image, &ImageMetadata::default(), &(), &mut webp)
            .expect("encode WebP");
        assert_eq!(probe_color(&webp), ColorDescription::SRGB);
        // 40 bytes end inside the ICC profile, the first chunk after `VP8X`.
        assert_eq!(probe_color(&webp[..40]), ColorDescription::UNSPECIFIED);
    }

    #[cfg(feature = "decode")]
    #[test]
    fn decode_drops_an_alpha_channel() {
        use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgba8};
        use gamut_webp::WebpEncoder;

        let samples = [255, 0, 16, 128, 0, 255, 1, 64];
        let dimensions = Dimensions::new(2, 1).expect("valid dimensions");
        let image = ImageRef::<Rgba8>::new(&samples, dimensions).expect("valid image");

        let mut lossless = Vec::new();
        WebpEncoder::lossless()
            .encode_image(image, &mut lossless)
            .expect("encode lossless WebP");
        let decoded = decode(&lossless, &WebpDecodeConfig::default()).expect("decode lossless");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        assert_eq!(decoded.data(), [65535, 0, 16 * 257, 0, 65535, 257]);

        // Lossy files carry alpha in a separate `ALPH` chunk.
        let mut lossy = Vec::new();
        WebpEncoder::lossy(75)
            .encode_image(image, &mut lossy)
            .expect("encode lossy WebP");
        assert!(lossy.windows(4).any(|chunk| chunk == b"ALPH"));
        let decoded = decode(&lossy, &WebpDecodeConfig::default()).expect("decode lossy");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
    }
}
