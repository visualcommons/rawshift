//! Standard image format encode functions.
//!
//! [`encode_rgb_image_to_vec`] is the single in-memory entry point and supports
//! every output format. [`encode_rgb_image_to_writer`] and [`encode_rgb_image`]
//! are thin wrappers that stream or persist its result.
//!
//! Metadata (EXIF / ICC / XMP) is embedded entirely in-memory, so no format
//! needs a file path — including AVIF and JXL, which previously did.

use std::path::Path;

#[cfg(any_standard_encode)]
use crate::core::BitDepth;
use crate::core::RgbImage;
use crate::core::metadata::ImageMetadata;
#[cfg(any_standard_encode)]
use crate::error::EncodeError;
use crate::error::{RawError, RawResult};

use super::export::EncodeOptions;
#[cfg(feature = "webp-encode")]
use super::export::WebPMode;

/// Encode a linear RGB image to an in-memory byte buffer.
///
/// This is the core encode entry point — every output format (PNG, JPEG, WebP,
/// AVIF, JXL, TIFF, DNG) is supported, with EXIF/ICC/XMP metadata embedded according
/// to the encoder's [`CommonEncodeOptions`](super::export::CommonEncodeOptions).
///
/// `image` must contain 16-bit RGB data normalized to `[0, 65535]`.
#[cfg_attr(not(any_standard_encode), allow(unused_variables, unreachable_code))]
pub fn encode_rgb_image_to_vec(
    image: &RgbImage,
    metadata: &ImageMetadata,
    encode_options: &EncodeOptions,
) -> RawResult<Vec<u8>> {
    match encode_options {
        #[cfg(feature = "png-encode")]
        EncodeOptions::Png(cfg) => encode_png(image, metadata, cfg),
        #[cfg(feature = "jpeg-encode")]
        EncodeOptions::Jpeg(cfg) => encode_jpeg(image, metadata, cfg),
        #[cfg(feature = "webp-encode")]
        EncodeOptions::WebP(cfg) => encode_webp(image, metadata, cfg),
        #[cfg(feature = "avif-encode")]
        EncodeOptions::Avif(cfg) => encode_avif(image, metadata, cfg),
        #[cfg(feature = "jxl-encode")]
        EncodeOptions::Jxl(cfg) => encode_jxl(image, metadata, cfg),
        #[cfg(feature = "tiff-encode")]
        EncodeOptions::Tiff(cfg) => encode_tiff(image, metadata, cfg),
        #[cfg(feature = "dng-encode")]
        EncodeOptions::Dng(cfg) => {
            let mut buf = std::io::Cursor::new(Vec::new());
            super::dng_export::export_dng_to_writer(&mut buf, image, metadata, cfg)?;
            Ok(buf.into_inner())
        }
        #[allow(unreachable_patterns)]
        _ => Err(RawError::Unsupported(
            "This encode format is not available with the current feature flags.".to_string(),
        )),
    }
}

/// Encode a linear RGB image to any writer.
///
/// Convenience wrapper over [`encode_rgb_image_to_vec`]; supports every format.
pub fn encode_rgb_image_to_writer<W: std::io::Write>(
    image: &RgbImage,
    metadata: &ImageMetadata,
    writer: &mut W,
    encode_options: &EncodeOptions,
) -> RawResult<()> {
    let bytes = encode_rgb_image_to_vec(image, metadata, encode_options)?;
    writer.write_all(&bytes)?;
    Ok(())
}

/// Encode a linear RGB image to a file.
///
/// Convenience wrapper over [`encode_rgb_image_to_vec`].
pub fn encode_rgb_image(
    image: &RgbImage,
    metadata: &ImageMetadata,
    path: &Path,
    encode_options: &EncodeOptions,
) -> RawResult<()> {
    let bytes = encode_rgb_image_to_vec(image, metadata, encode_options)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

// ── Sample packing helpers ────────────────────────────────────────────────────

/// Pack 16-bit RGB samples down to 8 bits each (the high byte of each sample).
#[cfg(any_standard_encode)]
#[allow(dead_code)] // unused when only `dng-encode` is enabled
fn pack_rgb8(image: &RgbImage) -> Vec<u8> {
    image.data().iter().map(|&p| (p >> 8) as u8).collect()
}

/// Validate a bit-depth request for a backend that only emits 8-bit output.
///
/// `Eight` and `Sixteen` are both accepted (`Sixteen` is down-converted, as
/// before); deeper requests yield [`EncodeError::UnsupportedBitDepth`].
#[cfg(any_standard_encode)]
#[allow(dead_code)] // unused when only `dng-encode` is enabled
fn check_8bit_backend(bit_depth: BitDepth, format: &'static str) -> Result<(), EncodeError> {
    match bit_depth {
        BitDepth::Eight | BitDepth::Sixteen => Ok(()),
        _ => Err(EncodeError::UnsupportedBitDepth {
            format,
            requested: bit_depth,
        }),
    }
}

/// How to declare the colour space of `image`'s samples: with the source's ICC
/// profile where it describes them, else with sRGB's profile or code points.
#[cfg(any_standard_encode)]
#[allow(dead_code)] // used by JPEG, WebP and AVIF only
fn declared_color<'a>(
    image: &RgbImage,
    metadata: &'a ImageMetadata,
) -> rawshift_image_core::DeclaredColor<'a> {
    rawshift_image_core::declare_color(image.color(), metadata.icc_profile.as_deref())
}

/// The ICC profile to embed in a container that has no field for code points.
///
/// `None`, with a warning, for code points that no profile expresses: the file
/// then declares no colour space, and readers assume sRGB.
#[cfg(any(feature = "jpeg-encode", feature = "webp-encode"))]
fn profile_to_embed(
    image: &RgbImage,
    metadata: &ImageMetadata,
    format: &'static str,
) -> Option<Vec<u8>> {
    let srgb = crate::metadata::icc::IccProfile::srgb();
    let profile = declared_color(image, metadata).to_icc_profile(srgb.as_bytes());
    if profile.is_none() {
        tracing::warn!(
            "No ICC profile expresses CICP {:?}; the {format} declares no colour space",
            image.color().code_points()
        );
    }
    profile.map(std::borrow::Cow::into_owned)
}

// ── PNG ───────────────────────────────────────────────────────────────────────

#[cfg(feature = "png-encode")]
fn encode_png(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::PngEncodeConfig,
) -> RawResult<Vec<u8>> {
    use super::export::{PngCompressionLevel, PngFilterStrategy, PngFilterType};
    use crate::metadata::exif::ExifBuilder;
    use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8, Rgb16};
    use gamut_png::{FilterStrategy, FilterType, Level, PngEncoder};

    let encoding_error = |e: gamut_core::Error| {
        RawError::Encode(EncodeError::Encoding {
            format: "PNG",
            message: format!("PNG encoding error: {e}"),
        })
    };

    let dims = Dimensions::new(image.width(), image.height()).map_err(encoding_error)?;

    let level = match cfg.compression {
        PngCompressionLevel::Store => Level::Store,
        PngCompressionLevel::Fast => Level::Fast,
        PngCompressionLevel::Default => Level::Default,
        PngCompressionLevel::Best => Level::Best,
    };
    let filter = match cfg.filter {
        PngFilterStrategy::None => FilterStrategy::None,
        PngFilterStrategy::Fixed(t) => FilterStrategy::Fixed(match t {
            PngFilterType::None => FilterType::None,
            PngFilterType::Sub => FilterType::Sub,
            PngFilterType::Up => FilterType::Up,
            PngFilterType::Average => FilterType::Average,
            PngFilterType::Paeth => FilterType::Paeth,
        }),
        PngFilterStrategy::MinSumAbs => FilterStrategy::MinSumAbs,
        PngFilterStrategy::BruteForce => FilterStrategy::BruteForce,
    };

    let mut encoder = PngEncoder::new()
        .with_level(level)
        .with_filter(filter)
        .with_auto_reduce(cfg.auto_reduce);

    // Metadata is embedded by the encoder itself (eXIf / iCCP / XMP iTXt
    // chunks), so it is configured up front — no post-hoc chunk muxing.
    let m = &cfg.common.metadata;
    encoder = rawshift_image_png::with_color(
        encoder,
        image.color(),
        metadata.icc_profile.as_deref(),
        m.embed_icc,
    );
    if m.embed_exif {
        match ExifBuilder::new(metadata).build_bytes() {
            Ok(bytes) => encoder = encoder.with_exif(&bytes),
            Err(e) => tracing::warn!("Failed to embed EXIF in PNG: {e}"),
        }
    }
    if m.embed_xmp
        && let Some(xmp_data) = &metadata.xmp
    {
        match std::str::from_utf8(xmp_data) {
            Ok(_) => encoder = encoder.with_xmp(xmp_data).map_err(encoding_error)?,
            Err(e) => tracing::warn!("Failed to embed XMP in PNG (not valid UTF-8): {e}"),
        }
    }

    // PNG genuinely supports 8- and 16-bit output; gamut-png encodes Rgb16
    // directly (serialising big-endian itself), so no byte packing is needed.
    let mut output = Vec::new();
    match cfg.common.bit_depth {
        BitDepth::Eight => {
            let samples = pack_rgb8(image);
            let img = ImageRef::<Rgb8>::new(&samples, dims).map_err(encoding_error)?;
            encoder
                .encode_image(img, &mut output)
                .map_err(encoding_error)?;
        }
        BitDepth::Sixteen => {
            let img = ImageRef::<Rgb16>::new(image.data(), dims).map_err(encoding_error)?;
            encoder
                .encode_image(img, &mut output)
                .map_err(encoding_error)?;
        }
        other => {
            return Err(RawError::Encode(EncodeError::UnsupportedBitDepth {
                format: "PNG",
                requested: other,
            }));
        }
    }

    Ok(output)
}

// ── JPEG ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "jpeg-encode")]
fn encode_jpeg(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::JpegEncodeConfig,
) -> RawResult<Vec<u8>> {
    use super::export::{JpegDensityUnit, JpegSubsampling};
    use crate::metadata::exif::ExifBuilder;
    use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8};
    use gamut_jpeg::{ChromaSubsampling, DensityUnit, JpegEncoder, Process, ProgressiveScript};

    let encoding_error = |e: gamut_core::Error| {
        RawError::Encode(EncodeError::Encoding {
            format: "JPEG",
            message: format!("JPEG encoding error: {e}"),
        })
    };

    check_8bit_backend(cfg.common.bit_depth, "JPEG")?;
    let data_8bit = pack_rgb8(image);

    let dims = Dimensions::new(image.width(), image.height()).map_err(encoding_error)?;
    let img = ImageRef::<Rgb8>::new(&data_8bit, dims).map_err(encoding_error)?;

    let mut encoder = JpegEncoder::new()
        .with_quality(cfg.quality)
        .with_subsampling(match cfg.subsampling {
            JpegSubsampling::Yuv420 => ChromaSubsampling::Cs420,
            JpegSubsampling::Yuv422 => ChromaSubsampling::Cs422,
            JpegSubsampling::Yuv444 => ChromaSubsampling::Cs444,
        })
        .with_process(if cfg.progressive {
            Process::Progressive(ProgressiveScript::Libjpeg)
        } else {
            Process::Baseline
        })
        .with_restart_interval(cfg.restart_interval)
        .with_density(
            match cfg.density.unit {
                JpegDensityUnit::AspectRatio => DensityUnit::AspectRatio,
                JpegDensityUnit::Dpi => DensityUnit::Dpi,
                JpegDensityUnit::Dpcm => DensityUnit::Dpcm,
            },
            cfg.density.x,
            cfg.density.y,
        );

    // Metadata is embedded by the encoder itself (APP1 EXIF, APP1 XMP, APP2
    // ICC_PROFILE segments), so it is configured up front — no post-hoc
    // segment muxing.
    let m = &cfg.common.metadata;
    if m.embed_exif {
        match ExifBuilder::new(metadata).build_bytes() {
            Ok(bytes) => encoder = encoder.with_exif(&bytes),
            Err(e) => tracing::warn!("Failed to embed EXIF in JPEG: {e}"),
        }
    }
    if m.embed_icc
        && let Some(icc) = profile_to_embed(image, metadata, "JPEG")
    {
        encoder = encoder.with_icc_profile(&icc);
    }
    if m.embed_xmp
        && let Some(xmp_data) = &metadata.xmp
    {
        // Validate the packet with gamut-xmp before embedding, so a malformed
        // payload is skipped (with a warning) instead of spliced into the
        // output — the same contract the previous muxer enforced.
        match gamut_xmp::XmpMeta::parse(xmp_data) {
            Ok(_) => encoder = encoder.with_xmp(xmp_data),
            Err(e) => tracing::warn!("Failed to embed XMP in JPEG (invalid packet): {e}"),
        }
    }

    let mut jpeg_buf = Vec::new();
    encoder
        .encode_image(img, &mut jpeg_buf)
        .map_err(encoding_error)?;
    Ok(jpeg_buf)
}

// ── WebP ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "webp-encode")]
fn encode_webp(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::WebpEncodeConfig,
) -> RawResult<Vec<u8>> {
    use crate::metadata::exif::ExifBuilder;
    use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8};
    use gamut_webp::WebpEncoder;

    check_8bit_backend(cfg.common.bit_depth, "WebP")?;

    let data_8bit = pack_rgb8(image);
    let m = &cfg.common.metadata;
    let mut model = crate::metadata::bridge::to_gamut(metadata);
    model.exif = m.embed_exif.then(|| ExifBuilder::new(metadata).build());
    if !m.embed_xmp {
        model.xmp = None;
    } else if metadata.xmp.is_some() && model.xmp.is_none() {
        tracing::warn!("Skipping malformed XMP metadata while encoding WebP");
    }
    // Embedded below as it is, not through the model, which would rewrite it.
    model.icc = None;

    let blocks = model.to_blocks().map_err(|e| {
        RawError::Encode(EncodeError::Encoding {
            format: "WebP",
            message: format!("WebP metadata encoding error: {e}"),
        })
    })?;

    let mut encoder = match cfg.mode {
        WebPMode::Lossless => WebpEncoder::lossless(),
        WebPMode::Lossy => WebpEncoder::lossy(cfg.quality),
    };
    if let Some(exif) = blocks.exif.as_deref() {
        encoder = encoder.with_exif(exif);
    }
    if let Some(xmp) = blocks.xmp.as_deref() {
        encoder = encoder.with_xmp(xmp);
    }
    if m.embed_icc
        && let Some(icc) = profile_to_embed(image, metadata, "WebP")
    {
        encoder = encoder.with_icc_profile(&icc);
    }

    let encoding_error = |e: gamut_core::Error| {
        RawError::Encode(EncodeError::Encoding {
            format: "WebP",
            message: format!("WebP encoding error: {e}"),
        })
    };
    let dims = Dimensions::new(image.width(), image.height()).map_err(encoding_error)?;
    let img = ImageRef::<Rgb8>::new(&data_8bit, dims).map_err(encoding_error)?;
    encoder.encode_to_vec(img).map_err(encoding_error)
}

// ── AVIF ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "avif-encode")]
fn encode_avif(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::AvifEncodeConfig,
) -> RawResult<Vec<u8>> {
    use crate::core::ColorDescription;
    use crate::metadata::exif::ExifBuilder;
    use crate::metadata::icc::IccProfile;
    use crate::metadata::xmp;
    use gamut_avif::AvifEncoder;
    use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8, Rgb16};
    use rawshift_image_core::DeclaredColor;

    let encoding_error = |e: gamut_core::Error| {
        RawError::Encode(EncodeError::Encoding {
            format: "AVIF",
            message: format!("AVIF encoding error: {e}"),
        })
    };

    let dims = Dimensions::new(image.width(), image.height()).map_err(encoding_error)?;

    let m = &cfg.common.metadata;
    let mut encoder = if cfg.lossless {
        AvifEncoder::lossless()
    } else {
        AvifEncoder::lossy(cfg.quality)
    };
    // Metadata is written by the encoder itself: the profile beside the `nclx`
    // colour box, which decoders need to pick the YCbCr matrix, and EXIF and XMP
    // as items describing the primary image. The `nclx` box is always there, so
    // it must not contradict the profile: beside one with no CICP expression it
    // says "unspecified".
    let srgb = IccProfile::srgb();
    let (code_points, profile) = match declared_color(image, metadata) {
        DeclaredColor::Srgb => (ColorDescription::SRGB, Some(srgb.as_bytes())),
        DeclaredColor::Profile(profile) => (image.color(), Some(profile)),
        DeclaredColor::CodePoints(color) => (color, None),
    };
    encoder = encoder
        .with_primaries(code_points.primaries)
        .with_transfer(code_points.transfer);
    if m.embed_icc
        && let Some(profile) = profile
    {
        encoder = encoder.with_icc_profile(profile);
    }
    if m.embed_exif {
        match ExifBuilder::new(metadata).build_bytes() {
            Ok(bytes) => encoder = encoder.with_exif(&bytes),
            Err(e) => tracing::warn!("Failed to embed EXIF in AVIF: {e}"),
        }
    }
    if m.embed_xmp
        && let Some(packet) = &metadata.xmp
    {
        match xmp::validate(packet) {
            Ok(()) => encoder = encoder.with_xmp(packet),
            Err(e) => tracing::warn!("Failed to embed XMP in AVIF: {e}"),
        }
    }

    // Encode failures are domain errors, never panics — this runs on a worker
    // pool and a failed target must be reported, not crash the process.
    let mut avif_bytes = Vec::new();
    match cfg.common.bit_depth {
        // AV1 codes no 16-bit samples, so `Sixteen` is down-converted to 8 bits,
        // as on every 8-bit-only path.
        BitDepth::Eight | BitDepth::Sixteen => {
            let samples = pack_rgb8(image);
            let img = ImageRef::<Rgb8>::new(&samples, dims).map_err(encoding_error)?;
            encoder.encode_image(img, &mut avif_bytes)
        }
        // gamut-avif takes full-scale 16-bit samples and codes their top bits.
        depth @ (BitDepth::Ten | BitDepth::Twelve) => {
            let img = ImageRef::<Rgb16>::new(image.data(), dims).map_err(encoding_error)?;
            encoder
                .with_bit_depth(depth)
                .encode_image(img, &mut avif_bytes)
        }
        other => {
            return Err(RawError::Encode(EncodeError::UnsupportedBitDepth {
                format: "AVIF",
                requested: other,
            }));
        }
    }
    .map_err(encoding_error)?;

    Ok(avif_bytes)
}

// ── JPEG XL ───────────────────────────────────────────────────────────────────

#[cfg(feature = "jxl-encode")]
fn encode_jxl(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::JxlEncodeConfig,
) -> RawResult<Vec<u8>> {
    use crate::metadata::exif::ExifBuilder;
    use crate::metadata::icc::IccProfile;
    use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8, Rgb16};
    use gamut_jxl::{
        BitDepth as CodedBitDepth, ColorSpec, Container, Distance, Effort, JxlEncoder,
    };
    use rawshift_image_core::DeclaredColor;

    let encoding_error = |e: gamut_core::Error| {
        RawError::Encode(EncodeError::Encoding {
            format: "JXL",
            message: format!("JXL encoding error: {e}"),
        })
    };

    let dims = Dimensions::new(image.width(), image.height()).map_err(encoding_error)?;

    let mut encoder = if cfg.lossless {
        JxlEncoder::lossless()
    } else {
        JxlEncoder::lossy(Distance::new(cfg.distance).map_err(encoding_error)?)
    };
    let effort = Effort::from_level(cfg.effort).ok_or_else(|| {
        RawError::Encode(EncodeError::Encoding {
            format: "JXL",
            message: format!("invalid JXL effort level {} (expected 1..=10)", cfg.effort),
        })
    })?;
    encoder = encoder.with_effort(effort);
    if let Some(bits) = cfg.coded_bit_depth {
        let depth = CodedBitDepth::from_bits(bits.into()).ok_or_else(|| {
            RawError::Encode(EncodeError::Encoding {
                format: "JXL",
                message: format!("invalid JXL coded bit depth {bits} (expected 8, 10, 12 or 16)"),
            })
        })?;
        encoder = encoder.with_bit_depth(depth);
    }

    // Metadata is written by the encoder itself: EXIF and XMP become container
    // boxes (which forces ISO BMFF framing — gamut-jxl refuses metadata on a
    // bare codestream), and the ICC profile is carried in the codestream's
    // colour metadata rather than a sidecar box.
    //
    // That profile *is* the stream's colour encoding, and a stream without one
    // says sRGB. Code points are therefore written whatever `embed_icc` says:
    // as gamut-jxl's own constant where it has one, else as a profile. With it
    // off, they also stand in for a source profile that describes them.
    let m = &cfg.common.metadata;
    let srgb = IccProfile::srgb();
    let source = metadata.icc_profile.as_deref().filter(|_| m.embed_icc);
    let color = rawshift_image_core::declare_color(image.color(), source);
    let constant = match color {
        DeclaredColor::CodePoints(color) => match color.code_points() {
            (1, 8) => Some(ColorSpec::LinearSrgb),
            (9, 16) => Some(ColorSpec::Pq),
            (9, 18) => Some(ColorSpec::Hlg),
            _ => None,
        },
        _ => None,
    };
    if let Some(constant) = constant {
        encoder = encoder.with_color(constant);
    } else if m.embed_icc || matches!(color, DeclaredColor::CodePoints(_)) {
        match color.to_icc_profile(srgb.as_bytes()) {
            Some(icc) => encoder = encoder.with_icc_profile(&icc),
            None => tracing::warn!(
                "No ICC profile expresses CICP {:?}; the JXL declares sRGB",
                image.color().code_points()
            ),
        }
    }
    let mut needs_container = cfg.use_container;
    if m.embed_exif {
        match ExifBuilder::new(metadata).build_bytes() {
            Ok(bytes) => {
                encoder = encoder.with_exif(&bytes);
                needs_container = true;
            }
            Err(e) => tracing::warn!("Failed to embed EXIF in JXL: {e}"),
        }
    }
    if m.embed_xmp
        && let Some(xmp_data) = &metadata.xmp
    {
        match std::str::from_utf8(xmp_data) {
            Ok(_) => {
                encoder = encoder.with_xmp(xmp_data);
                needs_container = true;
            }
            Err(e) => tracing::warn!("Failed to embed XMP in JXL (not valid UTF-8): {e}"),
        }
    }
    if needs_container {
        encoder = encoder.with_container(Container::IsoBmff);
    }

    // JXL genuinely supports 8- and 16-bit input; gamut-jxl encodes Rgb16
    // directly (true 16-bit, lossless-capable), so no byte packing is needed.
    let mut output = Vec::new();
    match cfg.common.bit_depth {
        BitDepth::Eight => {
            let samples = pack_rgb8(image);
            let img = ImageRef::<Rgb8>::new(&samples, dims).map_err(encoding_error)?;
            encoder
                .encode_image(img, &mut output)
                .map_err(encoding_error)?;
        }
        BitDepth::Sixteen => {
            let img = ImageRef::<Rgb16>::new(image.data(), dims).map_err(encoding_error)?;
            encoder
                .encode_image(img, &mut output)
                .map_err(encoding_error)?;
        }
        other => {
            return Err(RawError::Encode(EncodeError::UnsupportedBitDepth {
                format: "JXL",
                requested: other,
            }));
        }
    }

    Ok(output)
}

// ── TIFF ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "tiff-encode")]
fn encode_tiff(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::TiffEncodeConfig,
) -> RawResult<Vec<u8>> {
    use rawshift_image_core::ImageEncoder;
    use rawshift_image_tiff::{Tiff, TiffEncodeOptions};
    let options = TiffEncodeOptions {
        compression: cfg.compression,
        bit_depth: cfg.common.bit_depth,
        metadata: cfg.common.metadata,
    };
    Tiff::encode_to_vec(image, metadata, &options)
}
