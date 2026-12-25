//! JPEG XL format support.
#![forbid(unsafe_code)]

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct JxlDecodeConfig {}

pub struct Jxl;

impl rawshift_image_core::FormatSniffer for Jxl {
    const FORMAT: rawshift_image_core::FormatId = rawshift_image_core::FormatId::Jxl;
    fn matches(data: &[u8]) -> bool {
        data.starts_with(&[0xff, 0x0a]) || (data.len() >= 8 && &data[4..8] == b"JXL ")
    }
}

#[cfg(feature = "decode")]
impl rawshift_image_core::ImageDecoder for Jxl {
    type Options = JxlDecodeConfig;
    type Output = rawshift_image_core::RgbImage;
    fn decode(data: &[u8], _: &Self::Options) -> rawshift_image_core::RawResult<Self::Output> {
        use gamut_core::convert::{AlphaPolicy, ConvertPolicy};
        use gamut_core::{DecodeImage, ImageBuf, Rgb16};
        let decoded: ImageBuf<Rgb16> = gamut_jxl::JxlDecoder::new()
            // RGB output: an alpha channel is dropped, never refused.
            .with_convert_policy(ConvertPolicy::lossless().with_alpha(AlphaPolicy::Drop))
            .decode_image(data)
            .map_err(|error| {
                rawshift_image_core::RawError::Format(
                    rawshift_image_core::FormatError::ImageDecode {
                        format: "JXL",
                        message: error.to_string(),
                    },
                )
            })?;
        let dims = decoded.dimensions();
        rawshift_image_core::RgbImage::new(dims.width(), dims.height(), decoded.into_samples())
    }
}

#[cfg(feature = "encode")]
impl rawshift_image_core::ImageEncoder for Jxl {
    type Options = ();
    type Input = rawshift_image_core::RgbImage;
    fn encode_to_writer<W: std::io::Write>(
        input: &Self::Input,
        metadata: &rawshift_image_core::ImageMetadata,
        _: &Self::Options,
        mut writer: W,
    ) -> rawshift_image_core::RawResult<()> {
        use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb16};
        use gamut_jxl::{Container, JxlEncoder};
        use rawshift_image_metadata::{exif::ExifBuilder, icc::IccProfile};
        let error = |error: gamut_core::Error| {
            rawshift_image_core::RawError::Encode(rawshift_image_core::EncodeError::Encoding {
                format: "JXL",
                message: error.to_string(),
            })
        };
        let dimensions = Dimensions::new(input.width(), input.height()).map_err(error)?;
        let image = ImageRef::<Rgb16>::new(input.data(), dimensions).map_err(error)?;
        let icc = IccProfile::srgb();
        let mut encoder = JxlEncoder::lossless()
            .with_icc_profile(icc.as_bytes())
            .with_container(Container::IsoBmff);
        if let Ok(exif) = ExifBuilder::new(metadata).build_bytes() {
            encoder = encoder.with_exif(&exif);
        }
        if let Some(xmp) = metadata
            .xmp
            .as_deref()
            .filter(|value| std::str::from_utf8(value).is_ok())
        {
            encoder = encoder.with_xmp(xmp);
        }
        let mut output = Vec::new();
        encoder.encode_image(image, &mut output).map_err(error)?;
        writer.write_all(&output)?;
        Ok(())
    }
}

/// Configuration for [`recompress_jpeg`].
#[cfg(feature = "encode")]
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct JpegRecompressConfig {
    /// Effort / speed-density trade-off, `1` (fastest) ..= `10` (slowest,
    /// densest). It changes the file size only, never the image. Default: `7`.
    pub effort: u8,
}

#[cfg(feature = "encode")]
impl Default for JpegRecompressConfig {
    fn default() -> Self {
        Self { effort: 7 }
    }
}

/// Repack a JPEG file as JPEG XL without decoding its pixels.
///
/// The JPEG's own DCT coefficients are carried over, so nothing is lost, and the
/// result holds the reconstruction data (the `jbrd` box) from which libjxl's
/// `djxl` rebuilds the original file bit for bit. It also decodes as an ordinary
/// JPEG XL image. The JPEG's EXIF, XMP, and ICC profile are carried over.
///
/// The EXIF and XMP are stored Brotli-compressed, in `brob` boxes, where a normal
/// JPEG XL encode writes plain `Exif` and `xml ` boxes. A reader has to support
/// `brob` to see them: the metadata reader of `gamut-jxl` 1.0.0 does not, and
/// refuses the file as unsupported. Decoding the image is not affected.
///
/// A JPEG XL decoder applies the EXIF orientation itself, so a JPEG marked as
/// rotated decodes upright here, where JPEG decode leaves the turning to the
/// caller. Do not apply the orientation in the EXIF a second time.
///
/// # Errors
///
/// [`RawError::Unsupported`](rawshift_image_core::RawError::Unsupported) for a
/// JPEG that libjxl cannot rebuild exactly, and
/// [`EncodeError::Encoding`](rawshift_image_core::EncodeError::Encoding) for
/// input that is not a well-formed JPEG or an effort outside `1..=10`.
#[cfg(feature = "encode")]
pub fn recompress_jpeg(
    jpeg: &[u8],
    config: &JpegRecompressConfig,
) -> rawshift_image_core::RawResult<Vec<u8>> {
    use rawshift_image_core::{EncodeError, RawError};
    let encoding_error = |message| {
        RawError::Encode(EncodeError::Encoding {
            format: "JXL",
            message,
        })
    };
    let effort = gamut_jxl::Effort::from_level(config.effort).ok_or_else(|| {
        encoding_error(format!(
            "invalid JXL effort level {} (expected 1..=10)",
            config.effort
        ))
    })?;
    let mut output = Vec::new();
    gamut_jxl::JxlEncoder::new()
        .with_effort(effort)
        .recompress_jpeg(jpeg, &mut output)
        .map_err(|error| match error.kind() {
            gamut_core::ErrorKind::Unsupported => {
                RawError::Unsupported(format!("JPEG recompression: {error}"))
            }
            _ => encoding_error(format!("JPEG recompression error: {error}")),
        })?;
    Ok(output)
}

#[cfg(all(test, feature = "encode"))]
mod recompress_tests {
    use super::*;

    #[test]
    fn refuses_input_that_is_not_a_jpeg_and_a_bad_effort() {
        let error = |jpeg: &[u8], effort| {
            recompress_jpeg(jpeg, &JpegRecompressConfig { effort })
                .expect_err("must be refused")
                .to_string()
        };
        for jpeg in [&b""[..], b"not a jpeg", &[0xff, 0xd8]] {
            assert!(error(jpeg, 7).contains("JPEG recompression"));
        }
        for effort in [0, 11] {
            assert!(error(b"", effort).contains(&format!("invalid JXL effort level {effort}")));
        }
    }
}

#[cfg(all(test, feature = "decode"))]
mod tests {
    use super::*;

    /// A 2x1 lossless 16-bit RGBA file written by libjxl, with alpha 32768 and 1.
    #[rustfmt::skip]
    const RGBA_JXL: [u8; 95] = [
        0x00, 0x00, 0x00, 0x0c, 0x4a, 0x58, 0x4c, 0x20, 0x0d, 0x0a, 0x87, 0x0a,
        0x00, 0x00, 0x00, 0x14, 0x66, 0x74, 0x79, 0x70, 0x6a, 0x78, 0x6c, 0x20,
        0x00, 0x00, 0x00, 0x00, 0x6a, 0x78, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x09,
        0x6a, 0x78, 0x6c, 0x6c, 0x0a, 0x00, 0x00, 0x00, 0x36, 0x6a, 0x78, 0x6c,
        0x63, 0xff, 0x0a, 0x00, 0x70, 0xfc, 0x08, 0x7e, 0x80, 0x04, 0x08, 0x00,
        0x10, 0x00, 0x7c, 0x00, 0x4b, 0x18, 0x8b, 0x15, 0x42, 0x0a, 0xd8, 0xb8,
        0x1f, 0x80, 0x77, 0x17, 0x10, 0x01, 0x40, 0xf8, 0xff, 0x03, 0x40, 0x42,
        0xff, 0xff, 0x93, 0xd1, 0x03, 0x00, 0xed, 0xff, 0xfb, 0xff, 0xc3,
    ];

    #[test]
    fn decode_drops_an_alpha_channel() {
        use rawshift_image_core::ImageDecoder;

        let decoded = Jxl::decode(&RGBA_JXL, &JxlDecodeConfig::default()).expect("decode JXL");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        assert_eq!(decoded.data(), [65535, 0, 4096, 0, 65535, 257]);
    }
}
