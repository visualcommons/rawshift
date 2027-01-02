//! Decoding to an [`RgbImage`], and the options that select a decoder.

use super::StandardFormat;
use crate::core::{CodecId, RgbImage};
use crate::error::{RawError, RawResult};

// ── GIF ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "gif-decode")]
fn decode_gif(data: &[u8]) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_gif::Gif::decode(data, &Default::default())
}

// ── JPEG ─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[cfg(feature = "jpeg-decode")]
fn decode_jpeg(data: &[u8], cfg: &JpegDecodeConfig) -> RawResult<RgbImage> {
    rawshift_image_jpeg::decode(data, cfg)
}

#[cfg(feature = "png-decode")]
fn decode_png(data: &[u8], cfg: &PngDecodeConfig) -> RawResult<RgbImage> {
    rawshift_image_png::decode(data, cfg)
}

// ── WebP ─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────

#[cfg(feature = "webp-decode")]
fn decode_webp(data: &[u8]) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_webp::WebP::decode(data, &Default::default())
}

// ── JXL ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "jxl-decode")]
fn decode_jxl(data: &[u8]) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_jxl::Jxl::decode(data, &Default::default())
}

// ── TIFF ─────────────────────────────────────────────────────────────────────

#[cfg(feature = "tiff-decode")]
fn decode_tiff(data: &[u8], cfg: &TiffDecodeConfig) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_tiff::Tiff::decode(data, cfg)
}

// ── AVIF ─────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────

/// Decode an AVIF file: gamut-avif parses the container and drives the
/// decode pipeline; the AV1 codestream is decoded by a rawshift-hwdec
/// hardware decoder when one takes it, and in software otherwise.
#[cfg(feature = "avif-decode")]
fn decode_avif(data: &[u8], cfg: &AvifDecodeConfig) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_avif::Avif::decode(data, cfg)
}

#[cfg(not(feature = "avif-decode"))]
fn decode_avif(_data: &[u8], _cfg: &AvifDecodeConfig) -> RawResult<RgbImage> {
    Err(RawError::Unsupported(
        "AVIF decoding requires the `avif-decode` feature flag.".to_string(),
    ))
}

// ── HEIC ─────────────────────────────────────────────────────────────────────

/// Decode a HEIC/HEIF file: gamut-heic parses the container and drives the
/// decode pipeline; the HEVC codestream is decoded by a rawshift-hwdec
/// hardware decoder (`hw`) or the system's FFmpeg (`libav`). Where neither is
/// compiled in and usable, this returns [`RawError::HwDecoderUnavailable`].
#[cfg(feature = "heic-decode")]
fn decode_heic(data: &[u8], cfg: &HeicDecodeConfig) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_heic::Heic::decode(data, cfg)
}

#[cfg(not(feature = "heic-decode"))]
fn decode_heic(_data: &[u8], _cfg: &HeicDecodeConfig) -> RawResult<RgbImage> {
    Err(RawError::Unsupported(
        "HEIC decoding requires the `heic-decode` feature flag.".to_string(),
    ))
}

// ── SVG ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "svg-decode")]
fn decode_svg(data: &[u8], cfg: &ResvgDecodeConfig) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_svg::Svg::decode(data, cfg)
}

#[cfg(not(feature = "svg-decode"))]
fn decode_svg(_data: &[u8], _cfg: &ResvgDecodeConfig) -> RawResult<RgbImage> {
    Err(RawError::Unsupported(
        "SVG decoding requires the `svg-decode` feature flag.".to_string(),
    ))
}

// ── APV ───────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────

fn decode_apv(_data: &[u8]) -> RawResult<RgbImage> {
    // APV (All-intra Predictive Video codec) is an open format developed by Samsung.
    // No Rust decoder exists yet.
    Err(RawError::Unsupported(
        "APV codec decoding is not yet implemented. \
         The APV codec is an open format but no Rust decoder exists yet."
            .to_string(),
    ))
}

// ── PPM ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "ppm-decode")]
fn decode_ppm(data: &[u8], cfg: &ZunePpmDecodeConfig) -> RawResult<RgbImage> {
    use rawshift_image_core::ImageDecoder;
    rawshift_image_ppm::Ppm::decode(data, cfg)
}

// ── Decoder implementation selection ──────────────────────────────────────────────────────────────────────────────────

pub use rawshift_image_png::PngDecodeConfig;

pub use rawshift_image_svg::ResvgDecodeConfig;

pub use rawshift_image_avif::AvifDecodeConfig;
pub use rawshift_image_gif::GifDecodeConfig;
pub use rawshift_image_heic::HeicDecodeConfig;
pub use rawshift_image_jpeg::JpegDecodeConfig;
pub use rawshift_image_jxl::JxlDecodeConfig;
pub use rawshift_image_ppm::ZunePpmDecodeConfig;
pub use rawshift_image_tiff::TiffDecodeConfig;
pub use rawshift_image_webp::WebpDecodeConfig;

/// Selects the format a standard image is decoded as, and carries that
/// format's decoder configuration.
///
/// The enum is *format-keyed*: each variant names one format, and there is no
/// backend-selection axis — gamut is the decoder for every migrated format.
/// Where a non-gamut backend remains (`gif`/`resvg`/`zune-ppm` as permanent
/// exceptions), the configuration struct names it honestly, but the variant
/// stays format-named.
///
/// Use [`DecodeOptions::default_for`] to obtain the default configuration for
/// a format. RAW formats are intentionally absent — they are decoded through
/// [`RawFile`](crate::formats::RawFile).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum DecodeOptions {
    /// JPEG via `gamut-jpeg` (baseline + progressive; grayscale/YCbCr/RGB/
    /// CMYK/YCCK).
    #[cfg(feature = "jpeg-decode")]
    Jpeg(JpegDecodeConfig),
    /// PNG via `gamut-png` (every colour type and bit depth, incl. Adam7
    /// interlace; alpha/transparency is dropped, palettes expand to RGB).
    #[cfg(feature = "png-decode")]
    Png(PngDecodeConfig),
    /// WebP via the pure-Rust `gamut-webp` decoder.
    #[cfg(feature = "webp-decode")]
    WebP(WebpDecodeConfig),
    /// JPEG XL via `gamut-jxl` (the pure-Rust jxl-rs decoder).
    #[cfg(feature = "jxl-decode")]
    Jxl(JxlDecodeConfig),
    /// GIF via the `gif` crate.
    #[cfg(feature = "gif-decode")]
    Gif(GifDecodeConfig),
    /// TIFF via `gamut-tiff` (1-, 8-, and 16-bit pages, and 4-bit grey; alpha is dropped).
    #[cfg(feature = "tiff-decode")]
    Tiff(TiffDecodeConfig),
    /// AVIF via `gamut-avif` (container/pipeline and software AV1 decode),
    /// with `rawshift-hwdec` hardware AV1 decode tried first under `hw`.
    #[cfg(feature = "avif-decode")]
    Avif(AvifDecodeConfig),
    /// HEIC/HEIF via `gamut-heic` (container/pipeline), with the HEVC
    /// codestream decoded by `rawshift-hwdec` hardware under `hw` and by the
    /// system's FFmpeg under `libav`.
    #[cfg(feature = "heic-decode")]
    Heic(HeicDecodeConfig),
    /// SVG via `resvg`.
    #[cfg(feature = "svg-decode")]
    Svg(ResvgDecodeConfig),
    /// PPM / Netpbm via `zune-ppm`.
    #[cfg(feature = "ppm-decode")]
    Ppm(ZunePpmDecodeConfig),
}

impl DecodeOptions {
    /// The standard format this backend decodes.
    pub fn format(&self) -> StandardFormat {
        match self {
            #[cfg(feature = "jpeg-decode")]
            DecodeOptions::Jpeg(_) => StandardFormat::Jpeg,
            #[cfg(feature = "png-decode")]
            DecodeOptions::Png(_) => StandardFormat::Png,
            #[cfg(feature = "webp-decode")]
            DecodeOptions::WebP(_) => StandardFormat::WebP,
            #[cfg(feature = "jxl-decode")]
            DecodeOptions::Jxl(_) => StandardFormat::Jxl,
            #[cfg(feature = "gif-decode")]
            DecodeOptions::Gif(_) => StandardFormat::Gif,
            #[cfg(feature = "tiff-decode")]
            DecodeOptions::Tiff(_) => StandardFormat::Tiff,
            #[cfg(feature = "avif-decode")]
            DecodeOptions::Avif(_) => StandardFormat::Avif,
            #[cfg(feature = "heic-decode")]
            DecodeOptions::Heic(_) => StandardFormat::Heic,
            #[cfg(feature = "svg-decode")]
            DecodeOptions::Svg(_) => StandardFormat::Svg,
            #[cfg(feature = "ppm-decode")]
            DecodeOptions::Ppm(_) => StandardFormat::Ppm,
            // Unreachable: with no decode feature enabled `DecodeOptions` has
            // no variants and no value of it can be constructed.
            #[allow(unreachable_patterns)]
            _ => unreachable!(),
        }
    }

    /// The stable identifier of the selected decoder implementation.
    pub fn codec_id(&self) -> CodecId {
        match self {
            #[cfg(feature = "jpeg-decode")]
            DecodeOptions::Jpeg(_) => CodecId::new("jpeg/gamut"),
            #[cfg(feature = "png-decode")]
            DecodeOptions::Png(_) => CodecId::new("png/gamut"),
            #[cfg(feature = "webp-decode")]
            DecodeOptions::WebP(_) => CodecId::new("webp/gamut"),
            #[cfg(feature = "jxl-decode")]
            DecodeOptions::Jxl(_) => CodecId::new("jxl/gamut"),
            #[cfg(feature = "gif-decode")]
            DecodeOptions::Gif(_) => CodecId::new("gif/gif"),
            #[cfg(feature = "tiff-decode")]
            DecodeOptions::Tiff(_) => CodecId::new("tiff/gamut"),
            #[cfg(feature = "avif-decode")]
            DecodeOptions::Avif(_) => CodecId::new("avif/gamut"),
            #[cfg(feature = "heic-decode")]
            DecodeOptions::Heic(_) => CodecId::new("heic/gamut"),
            #[cfg(feature = "svg-decode")]
            DecodeOptions::Svg(_) => CodecId::new("svg/resvg"),
            #[cfg(feature = "ppm-decode")]
            DecodeOptions::Ppm(_) => CodecId::new("ppm/zune"),
            #[allow(unreachable_patterns)]
            _ => unreachable!(),
        }
    }

    /// The default decoder backend for `format`, with default configuration.
    ///
    /// Returns `None` when no decoder for `format` is compiled in (the relevant
    /// feature flag is disabled, or the format has no decoder — e.g. APV).
    pub fn default_for(format: StandardFormat) -> Option<DecodeOptions> {
        match format {
            #[cfg(feature = "jpeg-decode")]
            StandardFormat::Jpeg => Some(DecodeOptions::Jpeg(JpegDecodeConfig::default())),
            #[cfg(feature = "png-decode")]
            StandardFormat::Png => Some(DecodeOptions::Png(PngDecodeConfig::default())),
            #[cfg(feature = "webp-decode")]
            StandardFormat::WebP => Some(DecodeOptions::WebP(WebpDecodeConfig::default())),
            #[cfg(feature = "jxl-decode")]
            StandardFormat::Jxl => Some(DecodeOptions::Jxl(JxlDecodeConfig::default())),
            #[cfg(feature = "gif-decode")]
            StandardFormat::Gif => Some(DecodeOptions::Gif(GifDecodeConfig::default())),
            #[cfg(feature = "tiff-decode")]
            StandardFormat::Tiff => Some(DecodeOptions::Tiff(TiffDecodeConfig::default())),
            #[cfg(feature = "avif-decode")]
            StandardFormat::Avif => Some(DecodeOptions::Avif(AvifDecodeConfig::default())),
            #[cfg(feature = "heic-decode")]
            StandardFormat::Heic => Some(DecodeOptions::Heic(HeicDecodeConfig::default())),
            #[cfg(feature = "svg-decode")]
            StandardFormat::Svg => Some(DecodeOptions::Svg(ResvgDecodeConfig::default())),
            #[cfg(feature = "ppm-decode")]
            StandardFormat::Ppm => Some(DecodeOptions::Ppm(ZunePpmDecodeConfig::default())),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

// ── Public entry point ────────────────────────────────────────────────────────

/// Decode a standard (non-RAW) image to an [`RgbImage`] using each format's
/// default decoder implementation.
///
/// The caller must supply the [`StandardFormat`] explicitly. Use
/// [`detect_standard_format`](super::detect_standard_format) to infer it from
/// magic bytes when the format is not otherwise known. To pin a specific decoder implementation or pass
/// implementation-specific configuration, use [`decode_standard_image_with`].
///
/// The returned [`RgbImage`] contains 16-bit interleaved RGB data in row-major
/// order. 8-bit source images are scaled to 16-bit by multiplying by 257.
///
/// # Errors
/// Returns the failing decoder's error (e.g. [`RawError::Format`]) on decode
/// failure, or [`RawError::Unsupported`] for formats without a decoder.
pub fn decode_standard_image(data: &[u8], format: StandardFormat) -> RawResult<RgbImage> {
    let decoded: RawResult<RgbImage> = match format {
        #[cfg(feature = "gif-decode")]
        StandardFormat::Gif => decode_gif(data),
        #[cfg(feature = "jpeg-decode")]
        StandardFormat::Jpeg => decode_jpeg(data, &JpegDecodeConfig::default()),
        #[cfg(feature = "png-decode")]
        StandardFormat::Png => decode_png(data, &PngDecodeConfig::default()),
        #[cfg(feature = "webp-decode")]
        StandardFormat::WebP => decode_webp(data),
        #[cfg(feature = "jxl-decode")]
        StandardFormat::Jxl => decode_jxl(data),
        #[cfg(feature = "tiff-decode")]
        StandardFormat::Tiff => decode_tiff(data, &TiffDecodeConfig::default()),
        StandardFormat::Avif => decode_avif(data, &AvifDecodeConfig::default()),
        StandardFormat::Heic => decode_heic(data, &HeicDecodeConfig::default()),
        StandardFormat::Svg => decode_svg(data, &ResvgDecodeConfig::default()),
        #[cfg(feature = "ppm-decode")]
        StandardFormat::Ppm => decode_ppm(data, &ZunePpmDecodeConfig::default()),
        StandardFormat::Apv => decode_apv(data),
        #[allow(unreachable_patterns)]
        _ => Err(RawError::Unsupported(format!(
            "Decoding {:?} requires a feature flag that is not enabled.",
            format.name()
        ))),
    };
    decoded.map(|image| default_to_srgb(format, image))
}

/// Decode a standard (non-RAW) image with an explicitly selected decoder
/// implementation.
///
/// Unlike [`decode_standard_image`], which always uses each format's default
/// implementation, this lets the caller pin a specific backend library and
/// pass that library's configuration via [`DecodeOptions`].
///
/// # Errors
/// Returns a [`RawError`] if the selected backend fails to decode `data`.
#[cfg_attr(not(any_standard_decode), allow(unused_variables, unreachable_code))]
pub fn decode_standard_image_with(data: &[u8], options: &DecodeOptions) -> RawResult<RgbImage> {
    let decoded: RawResult<RgbImage> = match options {
        #[cfg(feature = "jpeg-decode")]
        DecodeOptions::Jpeg(cfg) => decode_jpeg(data, cfg),
        #[cfg(feature = "png-decode")]
        DecodeOptions::Png(cfg) => decode_png(data, cfg),
        #[cfg(feature = "webp-decode")]
        DecodeOptions::WebP(_cfg) => decode_webp(data),
        #[cfg(feature = "jxl-decode")]
        DecodeOptions::Jxl(_cfg) => decode_jxl(data),
        #[cfg(feature = "gif-decode")]
        DecodeOptions::Gif(_cfg) => decode_gif(data),
        #[cfg(feature = "tiff-decode")]
        DecodeOptions::Tiff(cfg) => decode_tiff(data, cfg),
        #[cfg(feature = "avif-decode")]
        DecodeOptions::Avif(cfg) => decode_avif(data, cfg),
        #[cfg(feature = "heic-decode")]
        DecodeOptions::Heic(cfg) => decode_heic(data, cfg),
        #[cfg(feature = "svg-decode")]
        DecodeOptions::Svg(cfg) => decode_svg(data, cfg),
        #[cfg(feature = "ppm-decode")]
        DecodeOptions::Ppm(cfg) => decode_ppm(data, cfg),
        // Unreachable: with no decode feature enabled `DecodeOptions` has no
        // variants and no value of it can be constructed.
        #[allow(unreachable_patterns)]
        _ => unreachable!(),
    };
    decoded.map(|image| default_to_srgb(options.format(), image))
}

/// Whether `format`'s decoder tags the image with the container's colour space.
///
/// The others (GIF, SVG, PPM, APV) do not read one, and their images
/// take the sRGB default.
pub(super) const fn decoder_resolves_color(format: StandardFormat) -> bool {
    matches!(
        format,
        StandardFormat::Png
            | StandardFormat::Jpeg
            | StandardFormat::WebP
            | StandardFormat::Jxl
            | StandardFormat::Tiff
            | StandardFormat::Avif
            | StandardFormat::Heic
    )
}

/// Apply the sRGB default to a decoder that does not resolve colour itself.
///
/// The tag of a decoder in [`decoder_resolves_color`] is kept, including
/// [`UNSPECIFIED`](crate::core::ColorDescription::UNSPECIFIED): the source then
/// has a colour space with no CICP expression, or one that the decoder cannot
/// report. The authority on it is the profile, if any, that
/// [`read_standard_image_metadata`](super::read_standard_image_metadata) returns in
/// [`ImageMetadata::icc_profile`](crate::core::ImageMetadata).
fn default_to_srgb(format: StandardFormat, mut image: RgbImage) -> RgbImage {
    if !decoder_resolves_color(format) {
        image.set_color(crate::core::ColorDescription::SRGB);
    }
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(unused_imports)] // unused when the formats that detect are compiled out
    use crate::formats::standard::detect_standard_format;

    #[inline]
    fn u8_to_u16(value: u8) -> u16 {
        u16::from(value) * 257
    }

    // ── u8_to_u16 ────────────────────────────────────────────────────────

    #[test]
    fn u8_to_u16_min_max() {
        assert_eq!(u8_to_u16(0), 0);
        assert_eq!(u8_to_u16(255), 65535);
        assert_eq!(u8_to_u16(1), 257);
        assert_eq!(u8_to_u16(128), 32896);
    }

    // ── JPEG roundtrip ────────────────────────────────────────────────────

    #[cfg(feature = "jpeg-decode")]
    #[test]
    fn jpeg_roundtrip_dimensions() {
        use gamut_core::{Dimensions as GDimensions, EncodeImage, ImageRef, Rgb8};

        // Encode a 4x4 RGB image to JPEG, then decode it and check dimensions.
        const W: u32 = 4;
        const H: u32 = 4;
        let pixels: Vec<u8> = (0..(W as usize * H as usize * 3))
            .map(|i| (i * 17 % 256) as u8)
            .collect();

        let img = ImageRef::<Rgb8>::new(&pixels, GDimensions::new(W, H).unwrap()).unwrap();
        let mut encoded = Vec::new();
        gamut_jpeg::JpegEncoder::new()
            .with_quality(95)
            .encode_image(img, &mut encoded)
            .expect("JPEG encode failed");

        let decoded =
            decode_standard_image(&encoded, StandardFormat::Jpeg).expect("JPEG decode failed");

        assert_eq!(decoded.width(), W);
        assert_eq!(decoded.height(), H);
        assert_eq!(decoded.data().len(), W as usize * H as usize * 3);
    }

    // ── PNG roundtrip ─────────────────────────────────────────────────────

    /// Encode `pixels` as PNG through gamut-png with the given typed layout.
    #[cfg(feature = "png-decode")]
    fn encode_png_as<P>(pixels: &[P::Sample], w: u32, h: u32) -> Vec<u8>
    where
        P: gamut_core::Pixel,
        gamut_png::PngEncoder: gamut_core::EncodeImage<P>,
    {
        use gamut_core::{Dimensions as GDimensions, EncodeImage, ImageRef};
        let img = ImageRef::<P>::new(pixels, GDimensions::new(w, h).unwrap()).expect("image shape");
        let mut encoded = Vec::new();
        gamut_png::PngEncoder::new()
            .encode_image(img, &mut encoded)
            .expect("PNG encode failed");
        encoded
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn png_roundtrip_dimensions() {
        // Encode a 4x4 8-bit RGB image to PNG, then decode it and check
        // dimensions and that data contains 16-bit samples.
        const W: u32 = 4;
        const H: u32 = 4;
        let pixels_u8: Vec<u8> = (0..(W * H * 3) as usize)
            .map(|i| (i * 13 % 256) as u8)
            .collect();
        let encoded = encode_png_as::<gamut_core::Rgb8>(&pixels_u8, W, H);

        let decoded =
            decode_standard_image(&encoded, StandardFormat::Png).expect("PNG decode failed");

        assert_eq!(decoded.width(), W);
        assert_eq!(decoded.height(), H);
        assert_eq!(decoded.data().len(), (W * H * 3) as usize);
        // Each u8 value should have been scaled to u16
        assert_eq!(decoded.data()[0], u8_to_u16(pixels_u8[0]));
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn png_16bit_samples_pass_through_natively() {
        // 16-bit RGB sources must decode sample-exact (no 8-bit round trip).
        let pixels: Vec<u16> = vec![0, 1, 257, 300, 32768, 65535, 4096, 512, 9];
        let encoded = encode_png_as::<gamut_core::Rgb16>(&pixels, 3, 1);
        let decoded = decode_standard_image(&encoded, StandardFormat::Png).unwrap();
        assert_eq!(decoded.data(), pixels.as_slice());
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn png_rgba_drops_alpha() {
        let pixels: Vec<u8> = vec![10, 20, 30, 0, 40, 50, 60, 128];
        let encoded = encode_png_as::<gamut_core::Rgba8>(&pixels, 2, 1);
        let decoded = decode_standard_image(&encoded, StandardFormat::Png).unwrap();
        let expected: Vec<u16> = [10u8, 20, 30, 40, 50, 60]
            .iter()
            .map(|&v| u8_to_u16(v))
            .collect();
        assert_eq!(decoded.data(), expected.as_slice());
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn png_grayscale_expands_to_rgb() {
        let pixels: Vec<u8> = vec![0, 7, 255, 128];
        let encoded = encode_png_as::<gamut_core::Gray8>(&pixels, 2, 2);
        let decoded = decode_standard_image(&encoded, StandardFormat::Png).unwrap();
        let expected: Vec<u16> = pixels.iter().flat_map(|&v| [u8_to_u16(v); 3]).collect();
        assert_eq!(decoded.data(), expected.as_slice());
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn png_decode_config_dimension_guard_rejects() {
        // A 1x1 RGB PNG against a 0-width cap must refuse before decoding.
        let png = encode_png_as::<gamut_core::Rgb8>(&[1, 2, 3], 1, 1);
        let tight = PngDecodeConfig {
            max_width: Some(0),
            ..PngDecodeConfig::default()
        };
        assert!(decode_standard_image_with(&png, &DecodeOptions::Png(tight)).is_err());
        let roomy = PngDecodeConfig {
            max_width: Some(1),
            max_height: Some(1),
            ..PngDecodeConfig::default()
        };
        assert!(decode_standard_image_with(&png, &DecodeOptions::Png(roomy)).is_ok());
    }

    // ── DecodeOptions / decode_standard_image_with ────────────────────────

    #[test]
    fn decode_options_default_for_apv_is_none() {
        // APV has no decoder, so there is no default backend.
        assert!(DecodeOptions::default_for(StandardFormat::Apv).is_none());
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn decode_options_default_for_roundtrips_format() {
        let opts = DecodeOptions::default_for(StandardFormat::Png).expect("png decoder");
        assert_eq!(opts.format(), StandardFormat::Png);
        assert!(matches!(opts, DecodeOptions::Png(_)));
    }

    #[cfg(feature = "png-decode")]
    #[test]
    fn decode_standard_image_with_selects_png_backend() {
        const W: u32 = 4;
        const H: u32 = 4;
        let pixels_u8: Vec<u8> = (0..(W * H * 3) as usize)
            .map(|i| (i * 13 % 256) as u8)
            .collect();
        let encoded = encode_png_as::<gamut_core::Rgb8>(&pixels_u8, W, H);

        // Decode through the explicit-backend API with a non-default config.
        let cfg = PngDecodeConfig {
            max_image_bytes: Some(1 << 20),
            ..PngDecodeConfig::default()
        };
        let via_with = decode_standard_image_with(&encoded, &DecodeOptions::Png(cfg))
            .expect("decode_standard_image_with failed");
        // The default-path API must produce an identical result.
        let via_default =
            decode_standard_image(&encoded, StandardFormat::Png).expect("PNG decode failed");

        assert_eq!(via_with.width(), W);
        assert_eq!(via_with.height(), H);
        assert_eq!(via_with.data(), via_default.data());
    }

    // ── detect + decode consistency ───────────────────────────────────────

    #[cfg(feature = "jpeg-decode")]
    #[test]
    fn detect_then_decode_jpeg() {
        use gamut_core::{Dimensions as GDimensions, EncodeImage, ImageRef, Rgb8};

        const W: u32 = 2;
        const H: u32 = 2;
        let pixels = vec![
            100u8, 150u8, 200u8, 50u8, 75u8, 100u8, 200u8, 220u8, 240u8, 10u8, 20u8, 30u8,
        ];
        let img = ImageRef::<Rgb8>::new(&pixels, GDimensions::new(W, H).unwrap()).unwrap();
        let mut encoded = Vec::new();
        gamut_jpeg::JpegEncoder::new()
            .with_quality(90)
            .encode_image(img, &mut encoded)
            .unwrap();

        let fmt = detect_standard_format(&encoded);
        assert_eq!(fmt, Some(StandardFormat::Jpeg));
        let img = decode_standard_image(&encoded, fmt.unwrap()).unwrap();
        assert_eq!(img.width(), W);
        assert_eq!(img.height(), H);
    }

    #[cfg(feature = "ppm-decode")]
    #[test]
    fn ppm_p6_decode_dimensions_and_samples() {
        // Hand-crafted 2×2 binary P6 (RGB, maxval 255) — no encoder needed.
        // Sample values deliberately avoid ASCII-whitespace bytes (9-13, 32) so
        // the first pixel byte is not mistaken for header padding.
        let pixels: [u8; 12] = [
            100, 120, 130, // (0,0)
            140, 150, 160, // (1,0)
            170, 180, 190, // (0,1)
            200, 210, 220, // (1,1)
        ];
        let mut file = b"P6\n2 2\n255\n".to_vec();
        file.extend_from_slice(&pixels);

        let fmt = detect_standard_format(&file);
        assert_eq!(fmt, Some(StandardFormat::Ppm));

        let decoded = decode_standard_image(&file, StandardFormat::Ppm).expect("PPM decode failed");
        assert_eq!(decoded.width(), 2);
        assert_eq!(decoded.height(), 2);
        assert_eq!(decoded.data().len(), 2 * 2 * 3);
        // 8-bit samples must have been scaled to 16-bit.
        assert_eq!(decoded.data()[0], u8_to_u16(pixels[0]));
        assert_eq!(decoded.data()[11], u8_to_u16(pixels[11]));
    }

    // ── GIF decode ────────────────────────────────────────────────────────

    /// Build a minimal but valid GIF89a file in memory.
    ///
    /// Creates a 2×2 image with 4 palette entries and distinct pixel colours:
    ///   index 0 → red  (255, 0, 0)
    ///   index 1 → green (0, 255, 0)
    ///   index 2 → blue  (0, 0, 255)
    ///   index 3 → white (255, 255, 255)
    #[cfg(feature = "gif-decode")]
    fn make_minimal_gif() -> Vec<u8> {
        // We hand-craft the GIF binary so we don't need a separate encoder crate.
        // The LZW-compressed pixel data for indices [0, 1, 2, 3] with min_code_size=2
        // was pre-computed. This is a known-good 2×2 GIF.
        use gif::{Encoder, Frame, Repeat};
        use std::borrow::Cow;

        let palette: &[u8] = &[
            255, 0, 0, // 0: red
            0, 255, 0, // 1: green
            0, 0, 255, // 2: blue
            255, 255, 255, // 3: white
            0, 0, 0, // 4: black (padding to a power of 2)
            0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];

        let mut out: Vec<u8> = Vec::new();
        let mut encoder = Encoder::new(&mut out, 2, 2, palette).expect("gif encoder init");
        encoder.set_repeat(Repeat::Finite(0)).expect("set repeat");

        let frame = Frame {
            width: 2,
            height: 2,
            // Pixel indices row-major: top-left=0, top-right=1, bottom-left=2, bottom-right=3
            buffer: Cow::Owned(vec![0u8, 1, 2, 3]),
            ..Frame::default()
        };
        encoder.write_frame(&frame).expect("write gif frame");
        drop(encoder);
        out
    }

    #[cfg(feature = "gif-decode")]
    #[test]
    fn gif_decode_dimensions() {
        let gif_data = make_minimal_gif();
        let img =
            decode_standard_image(&gif_data, StandardFormat::Gif).expect("GIF decode must succeed");
        assert_eq!(img.width(), 2, "decoded width must be 2");
        assert_eq!(img.height(), 2, "decoded height must be 2");
        assert_eq!(
            img.data().len(),
            2 * 2 * 3,
            "must have 12 u16 samples (2×2×3)"
        );
    }

    #[cfg(feature = "gif-decode")]
    #[test]
    fn gif_decode_detect_then_decode() {
        let gif_data = make_minimal_gif();
        let fmt = detect_standard_format(&gif_data);
        assert_eq!(
            fmt,
            Some(StandardFormat::Gif),
            "format detection must return GIF"
        );
        let img = decode_standard_image(&gif_data, fmt.unwrap()).unwrap();
        assert_eq!(img.width(), 2);
        assert_eq!(img.height(), 2);
    }

    #[cfg(feature = "gif-decode")]
    #[test]
    fn gif_decode_first_pixel_is_red() {
        let gif_data = make_minimal_gif();
        let img = decode_standard_image(&gif_data, StandardFormat::Gif).unwrap();
        // Index 0 → red (255, 0, 0) → scaled to u16: (255*257, 0, 0)
        assert_eq!(img.data()[0], u8_to_u16(255), "R of top-left pixel");
        assert_eq!(img.data()[1], u8_to_u16(0), "G of top-left pixel");
        assert_eq!(img.data()[2], u8_to_u16(0), "B of top-left pixel");
    }

    #[test]
    fn gif_decode_invalid_data_returns_error() {
        let junk = vec![0u8; 32];
        let result = decode_standard_image(&junk, StandardFormat::Gif);
        assert!(result.is_err(), "junk data must return an error");
    }

    // ── stub error paths ──────────────────────────────────────────────────

    #[test]
    fn tiff_invalid_data_returns_error() {
        // Truncated TIFF magic bytes should return a decode error, not a panic.
        let magic = [0x49u8, 0x49, 0x2A, 0x00, 0, 0, 0, 8];
        let result = decode_standard_image(&magic, StandardFormat::Tiff);
        assert!(result.is_err());
    }

    /// Encode one uncompressed TIFF page.
    #[cfg(feature = "tiff-decode")]
    fn encode_tiff_page<P: gamut_core::Pixel>(
        samples: &[P::Sample],
        width: u32,
        height: u32,
    ) -> Vec<u8>
    where
        gamut_tiff::TiffEncoder: gamut_core::EncodeImage<P>,
    {
        use gamut_core::EncodeImage;
        let dims = gamut_core::Dimensions::new(width, height).unwrap();
        let image = gamut_core::ImageRef::<P>::new(samples, dims).unwrap();
        gamut_tiff::TiffEncoder::new().encode_to_vec(image).unwrap()
    }

    /// Build a minimal valid TIFF file (2×2 RGB, 8-bit) in memory.
    #[cfg(feature = "tiff-decode")]
    fn make_minimal_tiff_rgb8() -> Vec<u8> {
        let pixels: Vec<u8> = vec![
            255, 0, 0, // red
            0, 255, 0, // green
            0, 0, 255, // blue
            255, 255, 255, // white
        ];
        encode_tiff_page::<gamut_core::Rgb8>(&pixels, 2, 2)
    }

    #[cfg(feature = "tiff-decode")]
    #[test]
    fn tiff_decode_dimensions() {
        let tiff_data = make_minimal_tiff_rgb8();
        let img = decode_standard_image(&tiff_data, StandardFormat::Tiff)
            .expect("TIFF decode must succeed");
        assert_eq!(img.width(), 2);
        assert_eq!(img.height(), 2);
        assert_eq!(img.data().len(), 2 * 2 * 3);
    }

    #[cfg(feature = "tiff-decode")]
    #[test]
    fn tiff_decode_first_pixel_is_red() {
        let tiff_data = make_minimal_tiff_rgb8();
        let img = decode_standard_image(&tiff_data, StandardFormat::Tiff).unwrap();
        assert_eq!(img.data()[0], u8_to_u16(255), "R of top-left pixel");
        assert_eq!(img.data()[1], u8_to_u16(0), "G of top-left pixel");
        assert_eq!(img.data()[2], u8_to_u16(0), "B of top-left pixel");
    }

    #[cfg(feature = "tiff-decode")]
    #[test]
    fn tiff_detect_then_decode() {
        let tiff_data = make_minimal_tiff_rgb8();
        let fmt = detect_standard_format(&tiff_data);
        assert_eq!(fmt, Some(StandardFormat::Tiff));
        let img = decode_standard_image(&tiff_data, fmt.unwrap()).unwrap();
        assert_eq!(img.width(), 2);
        assert_eq!(img.height(), 2);
    }

    /// Build a grayscale TIFF (4×4, 8-bit) in memory.
    #[cfg(feature = "tiff-decode")]
    fn make_tiff_gray8() -> Vec<u8> {
        let pixels: Vec<u8> = (0..16).map(|i| (i * 17) as u8).collect();
        encode_tiff_page::<gamut_core::Gray8>(&pixels, 4, 4)
    }

    #[cfg(feature = "tiff-decode")]
    #[test]
    fn tiff_decode_grayscale_expands_to_rgb() {
        let tiff_data = make_tiff_gray8();
        let img = decode_standard_image(&tiff_data, StandardFormat::Tiff).unwrap();
        assert_eq!(img.width(), 4);
        assert_eq!(img.height(), 4);
        assert_eq!(img.data().len(), 4 * 4 * 3);
        // Grayscale: R == G == B for each pixel
        for px in img.data().as_chunks::<3>().0 {
            assert_eq!(px[0], px[1]);
            assert_eq!(px[1], px[2]);
        }
    }

    /// Build an RGBA TIFF (2×2, 8-bit) in memory.
    #[cfg(feature = "tiff-decode")]
    fn make_tiff_rgba8() -> Vec<u8> {
        let pixels: Vec<u8> = vec![
            255, 0, 0, 128, // red, half alpha
            0, 255, 0, 255, // green, full alpha
            0, 0, 255, 0, // blue, zero alpha
            255, 255, 255, 255, // white, full alpha
        ];
        encode_tiff_page::<gamut_core::Rgba8>(&pixels, 2, 2)
    }

    #[cfg(feature = "tiff-decode")]
    #[test]
    fn tiff_decode_rgba_drops_alpha() {
        let tiff_data = make_tiff_rgba8();
        let img = decode_standard_image(&tiff_data, StandardFormat::Tiff).unwrap();
        assert_eq!(img.width(), 2);
        assert_eq!(img.height(), 2);
        // Should be RGB only (alpha dropped)
        assert_eq!(img.data().len(), 2 * 2 * 3);
        // First pixel should be red
        assert_eq!(img.data()[0], u8_to_u16(255));
        assert_eq!(img.data()[1], u8_to_u16(0));
        assert_eq!(img.data()[2], u8_to_u16(0));
    }

    /// Build a 16-bit RGB TIFF (2×2) in memory.
    #[cfg(feature = "tiff-decode")]
    fn make_tiff_rgb16() -> Vec<u8> {
        let pixels: Vec<u16> = vec![
            65535, 0, 0, // red
            0, 65535, 0, // green
            0, 0, 65535, // blue
            32768, 32768, 32768, // gray
        ];
        encode_tiff_page::<gamut_core::Rgb16>(&pixels, 2, 2)
    }

    #[cfg(feature = "tiff-decode")]
    #[test]
    fn tiff_decode_16bit_preserves_values() {
        let tiff_data = make_tiff_rgb16();
        let img = decode_standard_image(&tiff_data, StandardFormat::Tiff).unwrap();
        assert_eq!(img.width(), 2);
        assert_eq!(img.height(), 2);
        // 16-bit values should be preserved exactly
        assert_eq!(img.data()[0], 65535); // R of red pixel
        assert_eq!(img.data()[1], 0); // G of red pixel
        assert_eq!(img.data()[2], 0); // B of red pixel
    }

    #[cfg(not(feature = "avif-decode"))]
    #[test]
    fn avif_returns_unsupported_without_feature() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"avif");
        let result = decode_standard_image(&magic, StandardFormat::Avif);
        assert!(result.is_err());
        assert!(matches!(result, Err(RawError::Unsupported(_))));
    }

    #[cfg(not(feature = "heic-decode"))]
    #[test]
    fn heic_returns_unsupported_without_feature() {
        use gamut_isobmff::{IsoBmffImage, Item, Property, PropertyKind};

        use crate::core::Dimensions;
        use crate::formats::standard::probe_standard_image;

        let size = PropertyKind::ImageSpatialExtents {
            width: 640,
            height: 480,
        };
        let item = Item::new(1, *b"hvc1")
            .with_properties(vec![Property::new(false, size)])
            .with_payload(vec![0; 8]);
        let data = IsoBmffImage::new(*b"heic", vec![*b"heic", *b"mif1"], 1, vec![item])
            .to_bytes()
            .unwrap();
        let format = detect_standard_format(&data).unwrap();
        assert_eq!(format, StandardFormat::Heic);
        // The probe reads the container only, so it works without the feature.
        let probe = probe_standard_image(&data).unwrap();
        assert_eq!(probe.format, StandardFormat::Heic);
        assert_eq!(probe.size, Dimensions::new(640, 480).unwrap());
        assert!(matches!(
            decode_standard_image(&data, format),
            Err(RawError::Unsupported(_))
        ));
    }

    #[cfg(feature = "heic-decode")]
    #[test]
    fn heic_decode_returns_error() {
        use crate::error::FormatError;

        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"heic");
        let result = decode_standard_image(&magic, StandardFormat::Heic);
        assert!(result.is_err());
        assert!(matches!(
            result,
            Err(RawError::Format(FormatError::ImageDecode {
                format: "HEIC",
                ..
            }))
        ));
    }

    #[test]
    fn apv_decode_returns_error() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"apv1");
        let result = decode_standard_image(&magic, StandardFormat::Apv);
        assert!(result.is_err());
        assert!(matches!(result, Err(RawError::Unsupported(_))));
    }

    #[test]
    fn svg_decode_returns_error_without_feature() {
        // Without the 'svg' feature, decode should return an error.
        #[cfg(not(feature = "svg-decode"))]
        {
            let data = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\" height=\"1\"></svg>";
            let result = decode_standard_image(data, StandardFormat::Svg);
            assert!(result.is_err());
            assert!(matches!(result, Err(RawError::Unsupported(_))));
        }
        // With the svg feature enabled, the test is skipped here (covered by feature-gated tests).
        #[cfg(feature = "svg-decode")]
        {
            // Just verify the variant exists and the name is correct.
            assert_eq!(StandardFormat::Svg.name(), "SVG");
        }
    }

    #[cfg(feature = "svg-decode")]
    #[test]
    fn svg_decode_simple_rect() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4">
            <rect width="4" height="4" fill="red"/>
        </svg>"#;
        let result = decode_standard_image(svg, StandardFormat::Svg);
        assert!(result.is_ok());
        let img = result.unwrap();
        assert_eq!(img.width(), 4);
        assert_eq!(img.height(), 4);
        assert_eq!(img.data().len(), 4 * 4 * 3);
    }
}
