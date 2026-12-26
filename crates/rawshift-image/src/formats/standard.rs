//! Standard image format decoders (JPEG, PNG, WebP, TIFF, JXL, AVIF, HEIC, SVG, APV, PPM).
//!
//! This module provides decoders for common non-RAW image formats that decode
//! directly to RGB pixel data stored in an [`RgbImage`].

use crate::core::CodecId;
use crate::core::{Dimensions, RgbImage};
use crate::error::{FormatError, RawError, RawResult};

/// Supported standard (non-RAW) image formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StandardFormat {
    /// GIF (Graphics Interchange Format)
    Gif,
    /// JPEG / JFIF
    Jpeg,
    /// PNG (Portable Network Graphics)
    Png,
    /// WebP
    WebP,
    /// JPEG XL
    Jxl,
    /// TIFF
    Tiff,
    /// AVIF
    Avif,
    /// HEIC / HEIF (High Efficiency Image Container using H.265)
    Heic,
    /// SVG (Scalable Vector Graphics)
    Svg,
    /// APV (All-intra Predictive Video codec)
    Apv,
    /// PPM / Netpbm (Portable Pixmap family: P5, P6, P7, PFM)
    Ppm,
}

impl StandardFormat {
    /// Human-readable name of the format.
    pub fn name(self) -> &'static str {
        match self {
            StandardFormat::Gif => "GIF",
            StandardFormat::Jpeg => "JPEG",
            StandardFormat::Png => "PNG",
            StandardFormat::WebP => "WebP",
            StandardFormat::Jxl => "JXL",
            StandardFormat::Tiff => "TIFF",
            StandardFormat::Avif => "AVIF",
            StandardFormat::Heic => "HEIC",
            StandardFormat::Svg => "SVG",
            StandardFormat::Apv => "APV",
            StandardFormat::Ppm => "PPM",
        }
    }

    /// Primary file extension (without dot).
    pub fn extension(self) -> &'static str {
        match self {
            StandardFormat::Gif => "gif",
            StandardFormat::Jpeg => "jpg",
            StandardFormat::Png => "png",
            StandardFormat::WebP => "webp",
            StandardFormat::Jxl => "jxl",
            StandardFormat::Tiff => "tiff",
            StandardFormat::Avif => "avif",
            StandardFormat::Heic => "heic",
            StandardFormat::Svg => "svg",
            StandardFormat::Apv => "apv",
            StandardFormat::Ppm => "ppm",
        }
    }

    /// Look up a format by file extension (case-insensitive).
    ///
    /// Common aliases are supported (e.g. `jpeg`/`jpe`/`jfif` for JPEG,
    /// `tif` for TIFF, `heif` for HEIC, `svgz` for SVG, `pgm`/`pnm`/`pam`/`pfm`
    /// for PPM).
    pub fn from_extension(ext: &str) -> Option<StandardFormat> {
        match ext.to_ascii_lowercase().as_str() {
            "gif" => Some(StandardFormat::Gif),
            "jpg" | "jpeg" | "jpe" | "jfif" => Some(StandardFormat::Jpeg),
            "png" => Some(StandardFormat::Png),
            "webp" => Some(StandardFormat::WebP),
            "jxl" => Some(StandardFormat::Jxl),
            "tiff" | "tif" => Some(StandardFormat::Tiff),
            "avif" => Some(StandardFormat::Avif),
            "heic" | "heif" => Some(StandardFormat::Heic),
            "svg" | "svgz" => Some(StandardFormat::Svg),
            "apv" => Some(StandardFormat::Apv),
            "ppm" | "pgm" | "pnm" | "pam" | "pfm" => Some(StandardFormat::Ppm),
            _ => None,
        }
    }

    /// Standard MIME type for this format.
    pub fn mime_type(self) -> &'static str {
        match self {
            StandardFormat::Gif => "image/gif",
            StandardFormat::Jpeg => "image/jpeg",
            StandardFormat::Png => "image/png",
            StandardFormat::WebP => "image/webp",
            StandardFormat::Jxl => "image/jxl",
            StandardFormat::Tiff => "image/tiff",
            StandardFormat::Avif => "image/avif",
            StandardFormat::Heic => "image/heic",
            StandardFormat::Svg => "image/svg+xml",
            StandardFormat::Apv => "video/apv",
            StandardFormat::Ppm => "image/x-portable-pixmap",
        }
    }

    /// Whether this format can be decoded to an [`RgbImage`].
    pub fn supports_decode(self) -> bool {
        match self {
            #[cfg(feature = "gif-decode")]
            StandardFormat::Gif => true,
            #[cfg(feature = "jpeg-decode")]
            StandardFormat::Jpeg => true,
            #[cfg(feature = "png-decode")]
            StandardFormat::Png => true,
            #[cfg(feature = "webp-decode")]
            StandardFormat::WebP => true,
            #[cfg(feature = "jxl-decode")]
            StandardFormat::Jxl => true,
            #[cfg(feature = "tiff-decode")]
            StandardFormat::Tiff => true,
            #[cfg(feature = "avif-decode")]
            StandardFormat::Avif => true,
            #[cfg(feature = "svg-decode")]
            StandardFormat::Svg => true,
            #[cfg(feature = "heic-decode")]
            StandardFormat::Heic => true,
            #[cfg(feature = "ppm-decode")]
            StandardFormat::Ppm => true,
            _ => false,
        }
    }

    /// Whether this format can be encoded from an [`RgbImage`].
    pub fn supports_encode(self) -> bool {
        match self {
            #[cfg(feature = "png-encode")]
            StandardFormat::Png => true,
            #[cfg(feature = "jpeg-encode")]
            StandardFormat::Jpeg => true,
            #[cfg(feature = "webp-encode")]
            StandardFormat::WebP => true,
            #[cfg(feature = "avif-encode")]
            StandardFormat::Avif => true,
            #[cfg(feature = "jxl-encode")]
            StandardFormat::Jxl => true,
            #[cfg(feature = "tiff-encode")]
            StandardFormat::Tiff => true,
            _ => false,
        }
    }
}

impl std::fmt::Display for StandardFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Detect a standard image format from the first bytes of image data.
///
/// Note: TIFF-based RAW formats (DNG, ARW, NEF, CR2) share the TIFF magic
/// bytes and will be detected as `StandardFormat::Tiff`. Use `RawFile::open()`
/// (available with any RAW format feature) to distinguish RAW formats first.
///
/// AVIF and HEIC share a container. A file whose major brand is the generic `mif1`
/// is told apart by its compatible brands, so `data` should hold the whole `ftyp`
/// box. Such a file is AVIF if they name neither codec.
///
/// Returns `None` if the format is not recognised or if `data` is too short.
pub fn detect_standard_format(data: &[u8]) -> Option<StandardFormat> {
    use rawshift_image_core::FormatSniffer;

    if data.len() < 8 {
        return None;
    }
    match data {
        // GIF87a / GIF89a
        d if d.len() >= 6 && (&d[0..6] == b"GIF87a" || &d[0..6] == b"GIF89a") => {
            Some(StandardFormat::Gif)
        }
        // JPEG: FF D8 FF
        d if d[0] == 0xFF && d[1] == 0xD8 && d[2] == 0xFF => Some(StandardFormat::Jpeg),
        // PNG: 89 50 4E 47 0D 0A 1A 0A
        d if &d[0..8] == b"\x89PNG\r\n\x1a\n" => Some(StandardFormat::Png),
        // WebP: RIFF????WEBP
        d if d.len() >= 12 && &d[0..4] == b"RIFF" && &d[8..12] == b"WEBP" => {
            Some(StandardFormat::WebP)
        }
        // JXL bare codestream: FF 0A
        d if d[0] == 0xFF && d[1] == 0x0A => Some(StandardFormat::Jxl),
        // JXL ISO BMFF container: box size (4 bytes) + "JXL " (4 bytes)
        d if d.len() >= 12 && &d[4..8] == b"JXL " => Some(StandardFormat::Jxl),
        // TIFF little-endian (II) or big-endian (MM)
        d if (d[0] == 0x49 && d[1] == 0x49 && d[2] == 0x2A && d[3] == 0x00)
            || (d[0] == 0x4D && d[1] == 0x4D && d[2] == 0x00 && d[3] == 0x2A) =>
        {
            Some(StandardFormat::Tiff)
        }
        // AVIF and HEIC: ftyp box, told apart by its brands
        d if rawshift_image_avif::Avif::matches(d) => Some(StandardFormat::Avif),
        d if rawshift_image_heic::Heic::matches(d) => Some(StandardFormat::Heic),
        // APV: ftyp box with apv1/apvx brand
        d if d.len() >= 12
            && &d[4..8] == b"ftyp"
            && (&d[8..12] == b"apv1" || &d[8..12] == b"apvx") =>
        {
            Some(StandardFormat::Apv)
        }
        // PPM / Netpbm: 'P' + version (5/6/7 binary, or F/f for PFM) + whitespace.
        // P1-P4 (ASCII bitmaps / binary PBM) are intentionally excluded — the
        // zune-ppm backend does not decode them.
        d if d[0] == b'P'
            && matches!(d[1], b'5' | b'6' | b'7' | b'F' | b'f')
            && d[2].is_ascii_whitespace() =>
        {
            Some(StandardFormat::Ppm)
        }
        // SVG: XML starting with <?xml, <svg, or <!-- with <svg present in file
        d if d.len() >= 4
            && (&d[0..4] == b"<?xm" || &d[0..4] == b"<svg" || &d[0..4] == b"<!--") =>
        {
            if d.windows(4).any(|w| w == b"<svg") {
                Some(StandardFormat::Svg)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
#[inline]
fn u8_to_u16(value: u8) -> u16 {
    u16::from(value) * 257
}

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
/// hardware decoder. Without one (no `hw` feature, or no usable backend on
/// this machine) this returns [`RawError::HwDecoderUnavailable`].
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
    /// HEIC/HEIF via `gamut-heic` (container/pipeline) + `rawshift-hwdec`
    /// (hardware HEVC codestream decode).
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
/// [`detect_standard_format`] to infer it from magic bytes when the format is
/// not otherwise known. To pin a specific decoder implementation or pass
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
const fn decoder_resolves_color(format: StandardFormat) -> bool {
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
/// [`read_standard_image_metadata`] returns in
/// [`ImageMetadata::icc_profile`](crate::core::ImageMetadata).
fn default_to_srgb(format: StandardFormat, mut image: RgbImage) -> RgbImage {
    if !decoder_resolves_color(format) {
        image.set_color(crate::core::ColorDescription::SRGB);
    }
    image
}

// ── Header-only probe ─────────────────────────────────────────────────────────

/// A cheap, header-only summary of a standard image.
///
/// Produced by [`probe_standard_image`] without decoding pixel data — useful
/// when ingest only needs dimensions and format up front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ImageProbe {
    /// The detected image format.
    pub format: StandardFormat,
    /// Pixel dimensions read from the format header.
    #[cfg_attr(
        feature = "serde",
        serde(with = "rawshift_core::image::dimensions_serde")
    )]
    pub size: Dimensions,
    /// Bits per channel, when the header exposes it cheaply (`None` otherwise).
    pub bit_depth: Option<u8>,
    /// Best-effort color description — see [`decode_standard_image`] for the caveats.
    pub color_space: crate::core::ColorDescription,
}

fn probe_err(format: &'static str, msg: impl Into<String>) -> RawError {
    RawError::Format(FormatError::ImageDecode {
        format,
        message: format!("probe: {}", msg.into()),
    })
}

/// Read an image's format and dimensions from its header, without decoding.
///
/// Parses only the container/codec header, so it is far cheaper than a full
/// [`decode_standard_image`]. Works for every raster format regardless of which
/// decoder features are compiled in — except JXL, whose header parser needs the
/// `jxl-decode` feature.
///
/// # Errors
/// Returns an error when the format is unrecognised, the header is truncated,
/// or (for SVG/APV) the format has no intrinsic raster dimensions.
pub fn probe_standard_image(data: &[u8]) -> RawResult<ImageProbe> {
    let format = detect_standard_format(data)
        .ok_or_else(|| RawError::Unsupported("unrecognized image format".to_string()))?;

    let (size, bit_depth) = match format {
        StandardFormat::Png => probe_png(data)?,
        StandardFormat::Jpeg => probe_jpeg(data)?,
        StandardFormat::Gif => probe_gif(data)?,
        StandardFormat::WebP => probe_webp(data)?,
        StandardFormat::Tiff => probe_tiff(data)?,
        StandardFormat::Avif => probe_isobmff(data, "AVIF")?,
        StandardFormat::Heic => probe_isobmff(data, "HEIC")?,
        StandardFormat::Ppm => probe_ppm(data)?,
        StandardFormat::Jxl => {
            #[cfg(feature = "jxl-decode")]
            {
                probe_jxl(data)?
            }
            #[cfg(not(feature = "jxl-decode"))]
            {
                return Err(RawError::Unsupported(
                    "probing JXL requires the `jxl-decode` feature".to_string(),
                ));
            }
        }
        StandardFormat::Svg | StandardFormat::Apv => {
            return Err(probe_err(
                format.name(),
                "format has no intrinsic raster dimensions",
            ));
        }
    };

    Ok(ImageProbe {
        format,
        size,
        bit_depth,
        color_space: probe_color(data, format),
    })
}

/// The probed size as [`Dimensions`], which are never empty.
fn probe_dims(format: &'static str, width: u32, height: u32) -> RawResult<Dimensions> {
    Dimensions::new(width, height).map_err(|e| probe_err(format, e.to_string()))
}

/// The colour space a file declares, read without decoding pixels.
///
/// Agrees with the tag [`decode_standard_image`] puts on the decoded image. A
/// format whose decoder is not compiled in reports
/// [`UNSPECIFIED`](crate::core::ColorDescription::UNSPECIFIED).
#[allow(unused_variables)] // `data` without a decoder that resolves colour
fn probe_color(data: &[u8], format: StandardFormat) -> crate::core::ColorDescription {
    use crate::core::ColorDescription;

    match format {
        #[cfg(feature = "jpeg-decode")]
        StandardFormat::Jpeg => rawshift_image_jpeg::probe_color(data),
        #[cfg(feature = "png-decode")]
        StandardFormat::Png => rawshift_image_png::probe_color(data),
        #[cfg(feature = "webp-decode")]
        StandardFormat::WebP => rawshift_image_webp::probe_color(data),
        #[cfg(feature = "jxl-decode")]
        StandardFormat::Jxl => rawshift_image_jxl::probe_color(data),
        #[cfg(feature = "tiff-decode")]
        StandardFormat::Tiff => rawshift_image_tiff::probe_color(data),
        #[cfg(feature = "avif-decode")]
        StandardFormat::Avif => rawshift_image_avif::probe_avif_color(data),
        #[cfg(feature = "heic-decode")]
        StandardFormat::Heic => rawshift_image_heic::probe_heic_color(data),
        format if decoder_resolves_color(format) => ColorDescription::UNSPECIFIED,
        _ => ColorDescription::SRGB,
    }
}

/// PNG: dimensions and bit depth live in the fixed-offset IHDR chunk.
fn probe_png(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 26 || &data[12..16] != b"IHDR" {
        return Err(probe_err("PNG", "missing IHDR chunk"));
    }
    let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    Ok((probe_dims("PNG", width, height)?, Some(data[24])))
}

/// JPEG: read the frame header (gamut-jpeg's header-only `info` — no entropy
/// decoding).
#[cfg(any(feature = "jpeg-decode", feature = "jpeg-encode"))]
fn probe_jpeg(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    let info = gamut_jpeg::JpegDecoder::new()
        .info(data)
        .map_err(|e| probe_err("JPEG", e.to_string()))?;
    // T.81 lets a frame header leave the height to a later DNL marker, which
    // only a decode of the first scan reaches.
    let height = info
        .height
        .ok_or_else(|| probe_err("JPEG", "the frame header defers the height to a DNL marker"))?;
    Ok((
        probe_dims("JPEG", info.width, height)?,
        Some(info.precision),
    ))
}

/// JPEG: scan marker segments for a Start-Of-Frame (SOFn) marker.
///
/// Fallback for builds without gamut-jpeg (no `jpeg-decode`/`jpeg-encode`
/// feature): probing works for every raster format regardless of which
/// decoders are compiled in, so a hand-rolled SOF scan is kept for this
/// configuration only.
#[cfg(not(any(feature = "jpeg-decode", feature = "jpeg-encode")))]
fn probe_jpeg(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    let mut i = 2; // skip the SOI marker
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        // 0xFF padding and 0xFF00 stuffed bytes carry no segment.
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            i += 2;
            continue;
        }
        // SOF0..SOF15, excluding DHT(C4), JPG(C8) and DAC(CC).
        if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
            if i + 9 > data.len() {
                return Err(probe_err("JPEG", "truncated SOF segment"));
            }
            let precision = data[i + 4];
            let height = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let width = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return Ok((probe_dims("JPEG", width, height)?, Some(precision)));
        }
        // Any other marker carries a big-endian u16 length (incl. the 2 length
        // bytes) — skip past it.
        if i + 4 > data.len() {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        i += 2 + len.max(2);
    }
    Err(probe_err("JPEG", "no SOF marker found"))
}

/// GIF: the Logical Screen Descriptor follows the 6-byte signature.
fn probe_gif(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 10 {
        return Err(probe_err("GIF", "truncated header"));
    }
    let width = u16::from_le_bytes([data[6], data[7]]) as u32;
    let height = u16::from_le_bytes([data[8], data[9]]) as u32;
    Ok((probe_dims("GIF", width, height)?, Some(8)))
}

/// WebP: dimensions live in the first RIFF chunk (`VP8X`, `VP8 ` or `VP8L`).
fn probe_webp(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 30 || &data[8..12] != b"WEBP" {
        return Err(probe_err("WebP", "not a RIFF/WEBP container"));
    }
    // The first chunk's payload starts at offset 20 (12 RIFF + 8 chunk header).
    match &data[12..16] {
        b"VP8X" => {
            let width = 1 + u32::from_le_bytes([data[24], data[25], data[26], 0]);
            let height = 1 + u32::from_le_bytes([data[27], data[28], data[29], 0]);
            Ok((probe_dims("WebP", width, height)?, Some(8)))
        }
        b"VP8 " => {
            // Lossy: 3-byte frame tag, 3-byte start code, then 14-bit w/h.
            let width = u16::from_le_bytes([data[26], data[27]]) as u32 & 0x3FFF;
            let height = u16::from_le_bytes([data[28], data[29]]) as u32 & 0x3FFF;
            Ok((probe_dims("WebP", width, height)?, Some(8)))
        }
        b"VP8L" => {
            // Lossless: 1 signature byte, then 14-bit (w-1) and 14-bit (h-1).
            let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            Ok((probe_dims("WebP", width, height)?, Some(8)))
        }
        _ => Err(probe_err("WebP", "unrecognized WebP chunk")),
    }
}

/// TIFF: read `ImageWidth`/`ImageLength` from the first IFD.
fn probe_tiff(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 8 {
        return Err(probe_err("TIFF", "truncated header"));
    }
    let le = match &data[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err(probe_err("TIFF", "bad byte-order mark")),
    };
    let rd16 = |b: &[u8]| {
        if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        }
    };
    let rd32 = |b: &[u8]| {
        if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };

    let ifd_off = rd32(&data[4..8]) as usize;
    if ifd_off + 2 > data.len() {
        return Err(probe_err("TIFF", "IFD offset out of bounds"));
    }
    let count = rd16(&data[ifd_off..]) as usize;
    let (mut width, mut height) = (None, None);
    for entry in 0..count {
        let base = ifd_off + 2 + entry * 12;
        if base + 12 > data.len() {
            break;
        }
        let tag = rd16(&data[base..]);
        let ty = rd16(&data[base + 2..]);
        let value = &data[base + 8..base + 12];
        let scalar = match ty {
            3 => rd16(value) as u32, // SHORT
            4 => rd32(value),        // LONG
            _ => continue,
        };
        match tag {
            0x0100 => width = Some(scalar),
            0x0101 => height = Some(scalar),
            _ => {}
        }
    }
    match (width, height) {
        (Some(w), Some(h)) => Ok((probe_dims("TIFF", w, h)?, None)),
        _ => Err(probe_err("TIFF", "ImageWidth/ImageLength not found")),
    }
}

/// AVIF / HEIC: locate the ISOBMFF `ispe` (image spatial extents) box. Several
/// may exist (thumbnails, alpha planes) — the largest is taken as the primary.
fn probe_isobmff(data: &[u8], format: &'static str) -> RawResult<(Dimensions, Option<u8>)> {
    let mut best: Option<(u32, u32)> = None;
    let mut i = 0;
    while i + 16 <= data.len() {
        if &data[i..i + 4] == b"ispe" {
            // ispe payload: 4-byte version+flags, then BE width and height.
            let w = u32::from_be_bytes([data[i + 8], data[i + 9], data[i + 10], data[i + 11]]);
            let h = u32::from_be_bytes([data[i + 12], data[i + 13], data[i + 14], data[i + 15]]);
            let larger =
                best.is_none_or(|(bw, bh)| (bw as u64 * bh as u64) < (w as u64 * h as u64));
            if larger {
                best = Some((w, h));
            }
        }
        i += 1;
    }
    match best {
        Some((w, h)) => Ok((probe_dims(format, w, h)?, None)),
        None => Err(probe_err(format, "no `ispe` box found")),
    }
}

/// PPM / PGM / PBM (Netpbm): a whitespace-separated ASCII header.
fn probe_ppm(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    // After the 2-byte magic ("P1".."P6"), read ASCII tokens separated by
    // whitespace: width, height, and (except for bitmaps) maxval. A '#' starts
    // a comment that runs to end-of-line.
    let mut tokens: Vec<&[u8]> = Vec::new();
    let mut i = 2;
    while i < data.len() && tokens.len() < 3 {
        match data[i] {
            b'#' => {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
            }
            b if b.is_ascii_whitespace() => i += 1,
            _ => {
                let start = i;
                while i < data.len() && !data[i].is_ascii_whitespace() && data[i] != b'#' {
                    i += 1;
                }
                tokens.push(&data[start..i]);
            }
        }
    }
    let parse =
        |t: &[u8]| -> Option<u32> { std::str::from_utf8(t).ok().and_then(|s| s.parse().ok()) };
    let width = tokens.first().and_then(|&t| parse(t));
    let height = tokens.get(1).and_then(|&t| parse(t));
    match (width, height) {
        (Some(w), Some(h)) => {
            // A maxval above 255 means 16-bit samples.
            let bits = tokens
                .get(2)
                .and_then(|&t| parse(t))
                .map(|maxval| if maxval > 255 { 16u8 } else { 8 });
            Ok((probe_dims("PPM", w, h)?, bits))
        }
        _ => Err(probe_err("PPM", "could not read width/height")),
    }
}

/// JXL: parse just enough of the stream to read the image header
/// (gamut-jxl's header-only `JxlDecoder::info` — no pixels are decoded).
#[cfg(feature = "jxl-decode")]
fn probe_jxl(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    let info = gamut_jxl::JxlDecoder::new()
        .info(data)
        .map_err(|e| probe_err("JXL", e.to_string()))?;
    // `bits_per_sample` is the stream's declared integer precision (or a float
    // format's total width); anything over 255 bits cannot occur in practice.
    Ok((info.dimensions, u8::try_from(info.bits_per_sample).ok()))
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    #[test]
    fn probe_png_reads_ihdr() {
        // 8-byte signature + IHDR chunk header + 13-byte IHDR data.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]); // bit depth 8, color type 2 (RGB)
        let probe = probe_standard_image(&png).expect("probe PNG");
        assert_eq!(probe.format, StandardFormat::Png);
        assert_eq!(probe.size, Dimensions::new(640, 480).unwrap());
        assert_eq!(probe.bit_depth, Some(8));
    }

    #[test]
    fn probe_rejects_an_empty_image() {
        let mut gif = Vec::from(*b"GIF89a");
        gif.extend_from_slice(&[0, 0, 200, 0, 0, 0, 0]); // 0x200
        let err = probe_standard_image(&gif).unwrap_err();
        assert!(matches!(err, RawError::Format(_)), "got: {err}");
    }

    #[test]
    fn probe_gif_reads_screen_descriptor() {
        let mut gif = Vec::from(*b"GIF89a");
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        gif.extend_from_slice(&[0, 0, 0]);
        let probe = probe_standard_image(&gif).expect("probe GIF");
        assert_eq!(probe.size, Dimensions::new(320, 200).unwrap());
    }

    #[test]
    fn probe_rejects_garbage() {
        assert!(probe_standard_image(b"not an image at all").is_err());
    }
}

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

// ── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── detect_standard_format ────────────────────────────────────────────

    #[test]
    fn detect_gif89a() {
        let magic = *b"GIF89a\x01\x00";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Gif));
    }

    #[test]
    fn detect_gif87a() {
        let magic = *b"GIF87a\x01\x00";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Gif));
    }

    #[test]
    fn detect_gif_non_gif_returns_none() {
        let magic = *b"GIF99z\x01\x00";
        assert_ne!(detect_standard_format(&magic), Some(StandardFormat::Gif));
    }

    #[test]
    fn detect_jpeg() {
        let magic = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Jpeg));
    }

    #[test]
    fn detect_png() {
        let magic = *b"\x89PNG\r\n\x1a\n";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Png));
    }

    #[test]
    fn detect_webp() {
        let mut magic = [0u8; 12];
        magic[0..4].copy_from_slice(b"RIFF");
        magic[8..12].copy_from_slice(b"WEBP");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::WebP));
    }

    #[test]
    fn detect_jxl_bare() {
        let magic = [0xFF, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Jxl));
    }

    #[test]
    fn detect_jxl_container() {
        let mut magic = [0u8; 12];
        // bytes 4..8 must be "JXL "
        magic[4..8].copy_from_slice(b"JXL ");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Jxl));
    }

    #[test]
    fn detect_tiff_le() {
        let magic = [0x49, 0x49, 0x2A, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Tiff));
    }

    #[test]
    fn detect_tiff_be() {
        let magic = [0x4D, 0x4D, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Tiff));
    }

    #[test]
    fn detect_avif() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"avif");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Avif));
    }

    #[test]
    fn detect_avif_avis() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"avis");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Avif));
    }

    #[test]
    fn detect_unknown_returns_none() {
        let magic = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07];
        assert_eq!(detect_standard_format(&magic), None);
    }

    #[test]
    fn detect_too_short_returns_none() {
        assert_eq!(detect_standard_format(&[0xFF, 0xD8]), None);
    }

    // ── StandardFormat ────────────────────────────────────────────────────

    #[test]
    fn standard_format_name() {
        assert_eq!(StandardFormat::Gif.name(), "GIF");
        assert_eq!(StandardFormat::Jpeg.name(), "JPEG");
        assert_eq!(StandardFormat::Png.name(), "PNG");
        assert_eq!(StandardFormat::WebP.name(), "WebP");
        assert_eq!(StandardFormat::Jxl.name(), "JXL");
        assert_eq!(StandardFormat::Tiff.name(), "TIFF");
        assert_eq!(StandardFormat::Avif.name(), "AVIF");
    }

    #[test]
    fn standard_format_variants_exist() {
        let _variants = [
            StandardFormat::Gif,
            StandardFormat::Jpeg,
            StandardFormat::Png,
            StandardFormat::WebP,
            StandardFormat::Jxl,
            StandardFormat::Tiff,
            StandardFormat::Avif,
            StandardFormat::Heic,
            StandardFormat::Svg,
            StandardFormat::Apv,
            StandardFormat::Ppm,
        ];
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

    #[cfg(all(feature = "jpeg-decode", feature = "jpeg-encode"))]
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
    #[cfg(all(feature = "png-decode", feature = "png-encode"))]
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

    #[cfg(all(feature = "png-decode", feature = "png-encode"))]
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

    #[cfg(all(feature = "png-decode", feature = "png-encode"))]
    #[test]
    fn png_16bit_samples_pass_through_natively() {
        // 16-bit RGB sources must decode sample-exact (no 8-bit round trip).
        let pixels: Vec<u16> = vec![0, 1, 257, 300, 32768, 65535, 4096, 512, 9];
        let encoded = encode_png_as::<gamut_core::Rgb16>(&pixels, 3, 1);
        let decoded = decode_standard_image(&encoded, StandardFormat::Png).unwrap();
        assert_eq!(decoded.data(), pixels.as_slice());
    }

    #[cfg(all(feature = "png-decode", feature = "png-encode"))]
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

    #[cfg(all(feature = "png-decode", feature = "png-encode"))]
    #[test]
    fn png_grayscale_expands_to_rgb() {
        let pixels: Vec<u8> = vec![0, 7, 255, 128];
        let encoded = encode_png_as::<gamut_core::Gray8>(&pixels, 2, 2);
        let decoded = decode_standard_image(&encoded, StandardFormat::Png).unwrap();
        let expected: Vec<u16> = pixels.iter().flat_map(|&v| [u8_to_u16(v); 3]).collect();
        assert_eq!(decoded.data(), expected.as_slice());
    }

    #[cfg(all(feature = "png-decode", feature = "png-encode"))]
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

    #[cfg(all(feature = "png-decode", feature = "png-encode"))]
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

    #[cfg(all(feature = "jpeg-decode", feature = "jpeg-encode"))]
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

    // ── PPM detect + decode ───────────────────────────────────────────────

    #[test]
    fn detect_ppm_p6() {
        let magic = *b"P6\n2 2\n255\n";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Ppm));
    }

    #[test]
    fn detect_ppm_rejects_ascii_pbm() {
        // P1-P4 are not handled by the zune-ppm backend, so must not be detected.
        let magic = *b"P1\n2 2\n0 0\n";
        assert_eq!(detect_standard_format(&magic), None);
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

    // ── StandardFormat name (new variants) ───────────────────────────────

    #[test]
    fn standard_format_name_new_variants() {
        assert_eq!(StandardFormat::Heic.name(), "HEIC");
        assert_eq!(StandardFormat::Svg.name(), "SVG");
        assert_eq!(StandardFormat::Apv.name(), "APV");
    }

    // ── Display ──────────────────────────────────────────────────────────

    #[test]
    fn standard_format_display() {
        let all = [
            (StandardFormat::Gif, "GIF"),
            (StandardFormat::Jpeg, "JPEG"),
            (StandardFormat::Png, "PNG"),
            (StandardFormat::WebP, "WebP"),
            (StandardFormat::Jxl, "JXL"),
            (StandardFormat::Tiff, "TIFF"),
            (StandardFormat::Avif, "AVIF"),
            (StandardFormat::Heic, "HEIC"),
            (StandardFormat::Svg, "SVG"),
            (StandardFormat::Apv, "APV"),
        ];
        for (fmt, expected) in all {
            assert_eq!(format!("{}", fmt), expected);
            assert_eq!(fmt.to_string(), expected);
        }
    }

    // ── extension / from_extension / mime_type ──────────────────────────

    #[test]
    fn extension_roundtrip() {
        let all = [
            StandardFormat::Gif,
            StandardFormat::Jpeg,
            StandardFormat::Png,
            StandardFormat::WebP,
            StandardFormat::Jxl,
            StandardFormat::Tiff,
            StandardFormat::Avif,
            StandardFormat::Heic,
            StandardFormat::Svg,
            StandardFormat::Apv,
        ];
        for fmt in all {
            let ext = fmt.extension();
            assert_eq!(
                StandardFormat::from_extension(ext),
                Some(fmt),
                "roundtrip failed for {:?} (ext={ext})",
                fmt
            );
        }
    }

    #[test]
    fn from_extension_case_insensitive() {
        assert_eq!(
            StandardFormat::from_extension("JPG"),
            Some(StandardFormat::Jpeg)
        );
        assert_eq!(
            StandardFormat::from_extension("Png"),
            Some(StandardFormat::Png)
        );
        assert_eq!(
            StandardFormat::from_extension("WEBP"),
            Some(StandardFormat::WebP)
        );
    }

    #[test]
    fn from_extension_aliases() {
        // JPEG aliases
        for ext in ["jpg", "jpeg", "jpe", "jfif"] {
            assert_eq!(
                StandardFormat::from_extension(ext),
                Some(StandardFormat::Jpeg),
                "alias {ext}"
            );
        }
        // TIFF alias
        assert_eq!(
            StandardFormat::from_extension("tif"),
            Some(StandardFormat::Tiff)
        );
        // HEIC alias
        assert_eq!(
            StandardFormat::from_extension("heif"),
            Some(StandardFormat::Heic)
        );
        // SVG alias
        assert_eq!(
            StandardFormat::from_extension("svgz"),
            Some(StandardFormat::Svg)
        );
    }

    #[test]
    fn from_extension_unknown_returns_none() {
        assert_eq!(StandardFormat::from_extension("bmp"), None);
        assert_eq!(StandardFormat::from_extension(""), None);
        assert_eq!(StandardFormat::from_extension("raw"), None);
    }

    #[test]
    fn mime_types() {
        assert_eq!(StandardFormat::Gif.mime_type(), "image/gif");
        assert_eq!(StandardFormat::Jpeg.mime_type(), "image/jpeg");
        assert_eq!(StandardFormat::Png.mime_type(), "image/png");
        assert_eq!(StandardFormat::WebP.mime_type(), "image/webp");
        assert_eq!(StandardFormat::Jxl.mime_type(), "image/jxl");
        assert_eq!(StandardFormat::Tiff.mime_type(), "image/tiff");
        assert_eq!(StandardFormat::Avif.mime_type(), "image/avif");
        assert_eq!(StandardFormat::Heic.mime_type(), "image/heic");
        assert_eq!(StandardFormat::Svg.mime_type(), "image/svg+xml");
        assert_eq!(StandardFormat::Apv.mime_type(), "video/apv");
    }

    // ── supports_decode / supports_encode ───────────────────────────────

    #[test]
    fn supports_decode_standard_formats() {
        let all = [
            (StandardFormat::Gif, cfg!(feature = "gif-decode")),
            (StandardFormat::Jpeg, cfg!(feature = "jpeg-decode")),
            (StandardFormat::Png, cfg!(feature = "png-decode")),
            (StandardFormat::WebP, cfg!(feature = "webp-decode")),
            (StandardFormat::Jxl, cfg!(feature = "jxl-decode")),
            (StandardFormat::Tiff, cfg!(feature = "tiff-decode")),
            (StandardFormat::Avif, cfg!(feature = "avif-decode")),
            (StandardFormat::Heic, cfg!(feature = "heic-decode")),
            (StandardFormat::Svg, cfg!(feature = "svg-decode")),
            (StandardFormat::Ppm, cfg!(feature = "ppm-decode")),
            // Stubbed formats
            (StandardFormat::Apv, false),
        ];
        for (format, expected) in all {
            assert_eq!(format.supports_decode(), expected, "{format}");
        }
    }

    #[test]
    fn supports_encode_standard_formats() {
        let all = [
            (StandardFormat::Png, cfg!(feature = "png-encode")),
            (StandardFormat::Jpeg, cfg!(feature = "jpeg-encode")),
            (StandardFormat::WebP, cfg!(feature = "webp-encode")),
            (StandardFormat::Avif, cfg!(feature = "avif-encode")),
            (StandardFormat::Jxl, cfg!(feature = "jxl-encode")),
            (StandardFormat::Tiff, cfg!(feature = "tiff-encode")),
            // Formats without encoding support
            (StandardFormat::Gif, false),
            (StandardFormat::Heic, false),
            (StandardFormat::Svg, false),
            (StandardFormat::Ppm, false),
            (StandardFormat::Apv, false),
        ];
        for (format, expected) in all {
            assert_eq!(format.supports_encode(), expected, "{format}");
        }
    }

    // ── HEIC detection and decode ─────────────────────────────────────────

    /// The facade and both sniffers agree, wherever the codec brand stands.
    #[test]
    fn detect_heif_by_brands() {
        use rawshift_image_avif::Avif;
        use rawshift_image_core::FormatSniffer;
        use rawshift_image_heic::Heic;

        const HEVC: [&[u8; 4]; 6] = [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"];
        const AV1: [&[u8; 4]; 2] = [b"avif", b"avis"];
        let check = |brands: &[&[u8; 4]], expected| {
            let mut data = (12 + 4 * brands.len() as u32).to_be_bytes().to_vec();
            data.extend_from_slice(b"ftyp");
            data.extend_from_slice(brands[0]);
            data.extend_from_slice(&[0; 4]);
            data.extend(brands[1..].iter().copied().flatten());
            assert_eq!(detect_standard_format(&data), Some(expected), "{brands:?}");
            assert_eq!(Avif::matches(&data), expected == StandardFormat::Avif);
            assert_eq!(Heic::matches(&data), expected == StandardFormat::Heic);
        };
        for (codec, format) in [
            (&HEVC[..], StandardFormat::Heic),
            (&AV1[..], StandardFormat::Avif),
        ] {
            for brand in codec {
                check(&[brand], format);
                check(&[brand, b"mif1", b"miaf"], format);
                check(&[b"mif1", brand, b"miaf"], format);
                check(&[b"mif1", b"miaf", brand], format);
            }
        }
        check(&[b"mif1"], StandardFormat::Avif);
        check(&[b"mif1", b"miaf"], StandardFormat::Avif);
        check(&[b"mif1", b"heic", b"avif"], StandardFormat::Avif);
        check(&[b"mif1", b"avif", b"heic"], StandardFormat::Avif);
    }

    #[cfg(not(feature = "heic-decode"))]
    #[test]
    fn heic_returns_unsupported_without_feature() {
        // An `ftyp` box, then an `ispe` box holding 640 x 480.
        let data = b"\0\0\0\x10ftypheic\0\0\0\0\
            \0\0\0\x14ispe\0\0\0\0\0\0\x02\x80\0\0\x01\xe0";
        let format = detect_standard_format(data).unwrap();
        assert_eq!(format, StandardFormat::Heic);
        // The probe reads the header only, so it works without the feature.
        let probe = probe_standard_image(data).unwrap();
        assert_eq!(probe.format, StandardFormat::Heic);
        assert_eq!(probe.size, Dimensions::new(640, 480).unwrap());
        assert!(matches!(
            decode_standard_image(data, format),
            Err(RawError::Unsupported(_))
        ));
    }

    #[test]
    fn detect_non_heic_ftyp_cr3_returns_none_for_heic() {
        // CR3 uses ftyp with 'crx ' brand — must NOT be detected as HEIC
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"crx ");
        assert_ne!(detect_standard_format(&magic), Some(StandardFormat::Heic));
    }

    #[cfg(feature = "heic-decode")]
    #[test]
    fn heic_decode_returns_error() {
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

    // ── APV detection and decode ──────────────────────────────────────────

    #[test]
    fn detect_apv_apv1_brand() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"apv1");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Apv));
    }

    #[test]
    fn detect_apv_apvx_brand() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"apvx");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Apv));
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

    // ── SVG detection ─────────────────────────────────────────────────────

    #[test]
    fn detect_svg_xml_prefix() {
        let data = b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(detect_standard_format(data), Some(StandardFormat::Svg));
    }

    #[test]
    fn detect_svg_bare_svg_tag() {
        let data = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(detect_standard_format(data), Some(StandardFormat::Svg));
    }

    #[test]
    fn detect_svg_xml_without_svg_tag_returns_none() {
        // XML that contains no <svg element
        let data = b"<?xml version=\"1.0\"?><root></root>";
        assert_eq!(detect_standard_format(data), None);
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

    // ── read_standard_image_metadata ─────────────────────────────────────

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

    #[cfg(feature = "avif-decode")]
    #[test]
    fn avif_supports_decode_with_feature() {
        assert!(StandardFormat::Avif.supports_decode());
    }

    #[cfg(feature = "avif-encode")]
    #[test]
    fn avif_supports_encode_with_feature() {
        assert!(StandardFormat::Avif.supports_encode());
    }
}
