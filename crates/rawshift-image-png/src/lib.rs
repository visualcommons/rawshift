//! PNG format support.
#![forbid(unsafe_code)]

#[cfg(feature = "decode")]
use rawshift_image_core::FormatError;
use rawshift_image_core::{FormatId, FormatSniffer};
#[cfg(any(feature = "decode", feature = "encode"))]
use rawshift_image_core::{RawError, RawResult, RgbImage};

/// Hostile-input resource limits for PNG decoding.
///
/// A limit left at `None` takes gamut's default: 32768 pixels per side and
/// 16384 × 16384 pixels in all, no byte budget, and 16 MiB of metadata. Setting
/// either side replaces the pixel cap with the product of the two sides.
///
/// The default pixel cap admits up to 2 GiB of samples (16-bit RGBA). Set
/// `max_image_bytes` when decoding untrusted files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PngDecodeConfig {
    pub max_width: Option<u32>,
    pub max_height: Option<u32>,
    pub max_image_bytes: Option<usize>,
    pub max_metadata_bytes: Option<usize>,
}

/// PNG format marker.
pub struct Png;

impl FormatSniffer for Png {
    const FORMAT: FormatId = FormatId::Png;
    fn matches(data: &[u8]) -> bool {
        data.starts_with(b"\x89PNG\r\n\x1a\n")
    }
}

#[cfg(feature = "decode")]
impl rawshift_image_core::ImageDecoder for Png {
    type Options = PngDecodeConfig;
    type Output = RgbImage;
    fn decode(data: &[u8], options: &Self::Options) -> RawResult<Self::Output> {
        decode(data, options)
    }
}

#[cfg(feature = "decode")]
pub fn decode(data: &[u8], config: &PngDecodeConfig) -> RawResult<RgbImage> {
    use gamut_png::PngImage;
    let decoded = decoder(config).decode(data).map_err(|error| {
        RawError::Format(FormatError::ImageDecode {
            format: "PNG",
            message: error.to_string(),
        })
    })?;
    let (width, height) = (decoded.header.width, decoded.header.height);
    let color = declared_color(&decoded.metadata);
    let samples = match decoded.image {
        PngImage::Gray8(image) => image
            .as_samples()
            .iter()
            .flat_map(|&v| [scale(v); 3])
            .collect(),
        PngImage::Gray16(image) => image.as_samples().iter().flat_map(|&v| [v; 3]).collect(),
        PngImage::GrayAlpha8(image) => image
            .as_samples()
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|px| [scale(px[0]); 3])
            .collect(),
        PngImage::GrayAlpha16(image) => image
            .as_samples()
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|px| [px[0]; 3])
            .collect(),
        PngImage::Rgb8(image) => image.as_samples().iter().map(|&v| scale(v)).collect(),
        PngImage::Rgb16(image) => image.into_samples(),
        PngImage::Rgba8(image) => image
            .as_samples()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|px| [scale(px[0]), scale(px[1]), scale(px[2])])
            .collect(),
        PngImage::Rgba16(image) => image
            .as_samples()
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect(),
        PngImage::Indexed8(image) => {
            let palette = decoded.palette.ok_or_else(|| {
                RawError::Format(FormatError::ImageDecode {
                    format: "PNG",
                    message: "indexed PNG without a palette".to_owned(),
                })
            })?;
            image
                .as_samples()
                .iter()
                .flat_map(|&index| {
                    let [r, g, b] = palette.rgb(index).unwrap_or_default();
                    [scale(r), scale(g), scale(b)]
                })
                .collect()
        }
        _ => {
            return Err(RawError::Format(FormatError::ImageDecode {
                format: "PNG",
                message: "unrecognized native pixel layout".to_owned(),
            }));
        }
    };
    RgbImage::with_color(width, height, samples, color)
}

/// The colour space a PNG's `cICP` chunk or, without one, its `iCCP` profile
/// describes; sRGB with neither.
///
/// Reads the chunks and inflates the profile; no image data is decoded.
/// Returns [`UNSPECIFIED`](rawshift_image_core::ColorDescription::UNSPECIFIED)
/// for a file whose chunks cannot be read.
#[cfg(feature = "decode")]
#[must_use]
pub fn probe_color(data: &[u8]) -> rawshift_image_core::ColorDescription {
    match gamut_png::metadata(data) {
        Ok(png) => declared_color(&png),
        Err(_) => rawshift_image_core::ColorDescription::UNSPECIFIED,
    }
}

#[cfg(feature = "decode")]
fn declared_color(png: &gamut_png::PngMetadata) -> rawshift_image_core::ColorDescription {
    rawshift_image_core::resolve_color(rawshift_image_core::ContainerColor {
        cicp: png
            .cicp
            .map(|cicp| (cicp.color_primaries.into(), cicp.transfer_function.into())),
        icc: png.icc_profile.as_ref().map(|icc| icc.profile.as_slice()),
    })
}

#[cfg(feature = "decode")]
fn decoder(config: &PngDecodeConfig) -> gamut_png::PngDecoder {
    let mut limits = gamut_png::DecodeLimits::new();
    if config.max_width.is_some() || config.max_height.is_some() {
        let width = config.max_width.unwrap_or(limits.max_width());
        let height = config.max_height.unwrap_or(limits.max_height());
        // The caller's sides are the bound: gamut's default pixel cap must not
        // refuse an image they admit.
        limits = limits
            .with_max_width(width)
            .with_max_height(height)
            .with_max_pixels(u64::from(width) * u64::from(height));
    }
    if let Some(bytes) = config.max_image_bytes {
        limits = limits.with_max_image_bytes(bytes);
    }
    let mut decoder = gamut_png::PngDecoder::new().with_limits(limits);
    if let Some(bytes) = config.max_metadata_bytes {
        decoder = decoder.with_max_metadata_bytes(bytes);
    }
    decoder
}

#[cfg(feature = "decode")]
fn scale(value: u8) -> u16 {
    u16::from(value) * 257
}

/// Declares that the samples `encoder` will write are in `color`, given the ICC
/// profile in the image's metadata.
///
/// A profile becomes an `iCCP` chunk and code points a `cICP` one, as
/// [`declare_color`](rawshift_image_core::declare_color) chooses. With
/// `embed_icc` off no profile is written: a colour space the source's profile
/// describes is declared by its code points, and sRGB not at all.
#[cfg(feature = "encode")]
#[must_use]
pub fn with_color(
    encoder: gamut_png::PngEncoder,
    color: rawshift_image_core::ColorDescription,
    icc: Option<&[u8]>,
    embed_icc: bool,
) -> gamut_png::PngEncoder {
    use rawshift_image_core::DeclaredColor;

    let srgb = rawshift_image_metadata::icc::IccProfile::srgb();
    let icc = icc.filter(|_| embed_icc);
    let profile = match rawshift_image_core::declare_color(color, icc) {
        DeclaredColor::CodePoints(color) => {
            // Every code point gamut-color models fits PNG's byte.
            let (primaries, transfer) = color.code_points();
            return encoder.with_cicp(gamut_png::Cicp::new(primaries as u8, transfer as u8, true));
        }
        DeclaredColor::Profile(profile) => profile,
        DeclaredColor::Srgb => srgb.as_bytes(),
    };
    if embed_icc {
        // "ICC Profile" is the conventional iCCP profile name.
        encoder
            .with_icc_profile_name("ICC Profile")
            .with_icc_profile(profile)
    } else {
        encoder
    }
}

#[cfg(feature = "encode")]
impl rawshift_image_core::ImageEncoder for Png {
    type Options = ();
    type Input = RgbImage;
    fn encode_to_writer<W: std::io::Write>(
        input: &Self::Input,
        metadata: &rawshift_image_core::ImageMetadata,
        _: &Self::Options,
        mut writer: W,
    ) -> RawResult<()> {
        use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb16};
        use rawshift_image_metadata::exif::ExifBuilder;
        let error = |error: gamut_core::Error| {
            RawError::Encode(rawshift_image_core::EncodeError::Encoding {
                format: "PNG",
                message: error.to_string(),
            })
        };
        let dimensions = Dimensions::new(input.width(), input.height()).map_err(error)?;
        let image = ImageRef::<Rgb16>::new(input.data(), dimensions).map_err(error)?;
        let mut encoder = with_color(
            gamut_png::PngEncoder::new(),
            input.color(),
            metadata.icc_profile.as_deref(),
            true,
        );
        if let Ok(exif) = ExifBuilder::new(metadata).build_bytes() {
            encoder = encoder.with_exif(&exif);
        }
        if let Some(xmp) = metadata
            .xmp
            .as_deref()
            .filter(|value| std::str::from_utf8(value).is_ok())
        {
            encoder = encoder.with_xmp(xmp).map_err(error)?;
        }
        let mut output = Vec::new();
        encoder.encode_image(image, &mut output).map_err(error)?;
        writer.write_all(&output)?;
        Ok(())
    }
}

#[cfg(all(test, feature = "decode"))]
mod tests {
    use super::*;

    /// An 8-bit greyscale PNG declaring 16385 x 16384 pixels, one column over
    /// gamut's default pixel cap, with no image data behind it.
    const OVER_DEFAULT_PIXEL_CAP: &[u8] = b"\x89PNG\r\n\x1a\n\
        \x00\x00\x00\x0dIHDR\x00\x00\x40\x01\x00\x00\x40\x00\x08\x00\x00\x00\x00\x63\x61\x24\x66\
        \x00\x00\x00\x08IDAT\x78\x9c\x03\x00\x00\x00\x00\x01\x48\x06\x89\xd2\
        \x00\x00\x00\x00IEND\xae\x42\x60\x82";

    /// The refusal for `config`. The one-byte budget stops an image that passes
    /// the dimension limits before its samples are allocated.
    fn refusal(config: PngDecodeConfig) -> String {
        let config = PngDecodeConfig {
            max_image_bytes: Some(1),
            ..config
        };
        decode(OVER_DEFAULT_PIXEL_CAP, &config)
            .expect_err("over a limit")
            .to_string()
    }

    #[test]
    fn caller_set_sides_replace_the_default_pixel_cap() {
        let by_default = refusal(PngDecodeConfig::default());
        assert!(by_default.contains("dimension limit"), "{by_default}");

        for (max_width, max_height) in [
            (Some(16385), Some(16384)),
            (Some(16385), None),
            (None, Some(16384)),
        ] {
            let admitted = refusal(PngDecodeConfig {
                max_width,
                max_height,
                ..PngDecodeConfig::default()
            });
            assert!(admitted.contains("size limit"), "{admitted}");
        }

        let too_narrow = refusal(PngDecodeConfig {
            max_width: Some(16384),
            ..PngDecodeConfig::default()
        });
        assert!(too_narrow.contains("dimension limit"), "{too_narrow}");
    }
}
