//! Standard image format encode functions.
//!
//! [`encode_rgb_image_to_vec`] is the single in-memory entry point and supports
//! every output format. [`encode_rgb_image_to_writer`] and [`encode_rgb_image`]
//! are thin wrappers that stream or persist its result.
//! [`encode_rgb_image_with_report`] also says where a C2PA reservation landed.
//!
//! Metadata (EXIF / ICC / XMP) is embedded entirely in-memory, so no format
//! needs a file path — including AVIF and JXL, which previously did.

use std::path::Path;

#[cfg(any(
    feature = "png-encode",
    feature = "jpeg-encode",
    feature = "webp-encode",
    feature = "avif-encode",
    feature = "jxl-encode"
))]
use crate::core::BitDepth;
use crate::core::RgbImage;
use crate::core::metadata::{C2paSlot, ImageMetadata};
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
/// [`ImageMetadata::c2pa`] is never written: a manifest store is only valid in the
/// file it was signed for.
///
/// `image` must contain 16-bit RGB data normalized to `[0, 65535]`.
pub fn encode_rgb_image_to_vec(
    image: &RgbImage,
    metadata: &ImageMetadata,
    encode_options: &EncodeOptions,
) -> RawResult<Vec<u8>> {
    Ok(encode_rgb_image_with_report(image, metadata, encode_options)?.data)
}

/// An encoded file, with what its encoder reports about it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EncodedImage {
    /// The whole file.
    pub data: Vec<u8>,
    /// The space reserved for a C2PA manifest store, if any was asked for with
    /// [`CommonEncodeOptions::c2pa_reserve`](super::export::CommonEncodeOptions::c2pa_reserve).
    pub c2pa: Option<C2paSlot>,
}

/// For the formats that have no C2PA support.
#[cfg(any(feature = "jpeg-encode", feature = "jxl-encode"))]
impl EncodedImage {
    fn without_slot(data: Vec<u8>) -> Self {
        Self { data, c2pa: None }
    }
}

/// Encode a linear RGB image to memory as [`encode_rgb_image_to_vec`] does, and
/// report where the space reserved for a C2PA manifest store is.
///
/// # Errors
///
/// [`RawError::Unsupported`] when space is reserved in a JPEG or a JPEG XL, and
/// [`RawError::Encode`] when fewer than 8 bytes, the size of the smallest store's
/// header, are reserved. Otherwise as the encoder of the format.
#[cfg_attr(not(any_standard_encode), allow(unused_variables, unreachable_code))]
pub fn encode_rgb_image_with_report(
    image: &RgbImage,
    metadata: &ImageMetadata,
    encode_options: &EncodeOptions,
) -> RawResult<EncodedImage> {
    #[cfg(any_standard_encode)]
    check_c2pa_reserve(encode_options)?;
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
            let (data, c2pa) = super::dng_export::encode_dng_with_c2pa_slot(image, metadata, cfg)?;
            Ok(EncodedImage { data, c2pa })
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

/// Refuse a C2PA reservation that the format cannot hold or no store could fit.
#[cfg(any_standard_encode)]
fn check_c2pa_reserve(encode_options: &EncodeOptions) -> RawResult<()> {
    use super::export::OutputFormat;
    use gamut_core::c2pa::MIN_STORE_LEN;

    let Some(len) = encode_options.common().c2pa_reserve else {
        return Ok(());
    };
    let format = encode_options.format();
    if matches!(format, OutputFormat::Jpeg | OutputFormat::Jxl) {
        return Err(RawError::Unsupported(format!(
            "reserving space for a C2PA manifest store in {}",
            format.name()
        )));
    }
    if len < MIN_STORE_LEN {
        return Err(RawError::Encode(EncodeError::Encoding {
            format: format.name(),
            message: format!(
                "a C2PA manifest store takes at least {MIN_STORE_LEN} bytes, not {len}"
            ),
        }));
    }
    Ok(())
}

// ── Sample packing helpers ────────────────────────────────────────────────────

/// Pack 16-bit RGB samples down to 8 bits each (the high byte of each sample).
#[cfg(any(
    feature = "png-encode",
    feature = "jpeg-encode",
    feature = "webp-encode",
    feature = "avif-encode",
    feature = "jxl-encode"
))]
fn pack_rgb8(image: &RgbImage) -> Vec<u8> {
    image.data().iter().map(|&p| (p >> 8) as u8).collect()
}

/// Validate a bit-depth request for JPEG and WebP, which only code 8 bits.
///
/// `Eight` and `Sixteen` are both accepted (`Sixteen`, the default, is
/// down-converted); `Ten` and `Twelve` yield
/// [`EncodeError::UnsupportedBitDepth`].
#[cfg(any(feature = "jpeg-encode", feature = "webp-encode"))]
fn check_8bit_backend(bit_depth: BitDepth, format: &'static str) -> Result<(), EncodeError> {
    match bit_depth {
        BitDepth::Eight | BitDepth::Sixteen => Ok(()),
        _ => Err(EncodeError::UnsupportedBitDepth {
            format,
            requested: bit_depth,
        }),
    }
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
    let icc = metadata.icc_profile.as_deref();
    let profile =
        rawshift_image_core::declare_color(image.color(), icc).to_icc_profile(srgb.as_bytes());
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
) -> RawResult<EncodedImage> {
    use super::export::{PngCompressionLevel, PngFilterStrategy, PngFilterType};
    use crate::metadata::exif::ExifBuilder;
    use gamut_core::{Dimensions, ImageRef, Rgb8, Rgb16};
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

    if let Some(len) = cfg.common.c2pa_reserve {
        encoder = encoder.with_c2pa_reserved(len).map_err(encoding_error)?;
    }

    // PNG genuinely supports 8- and 16-bit output; gamut-png encodes Rgb16
    // directly (serialising big-endian itself), so no byte packing is needed.
    let mut output = Vec::new();
    let report = match cfg.common.bit_depth {
        BitDepth::Eight => {
            let samples = pack_rgb8(image);
            let img = ImageRef::<Rgb8>::new(&samples, dims).map_err(encoding_error)?;
            encoder.encode_with_report(img, &mut output)
        }
        BitDepth::Sixteen => {
            let img = ImageRef::<Rgb16>::new(image.data(), dims).map_err(encoding_error)?;
            encoder.encode_with_report(img, &mut output)
        }
        other => {
            return Err(RawError::Encode(EncodeError::UnsupportedBitDepth {
                format: "PNG",
                requested: other,
            }));
        }
    }
    .map_err(encoding_error)?;

    Ok(EncodedImage {
        data: output,
        c2pa: report.c2pa.map(|span| C2paSlot {
            store: span.payload,
            hash_exclusions: vec![span.chunk],
        }),
    })
}

// ── JPEG ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "jpeg-encode")]
fn encode_jpeg(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::JpegEncodeConfig,
) -> RawResult<EncodedImage> {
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
    Ok(EncodedImage::without_slot(jpeg_buf))
}

// ── WebP ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "webp-encode")]
fn encode_webp(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::WebpEncodeConfig,
) -> RawResult<EncodedImage> {
    use crate::metadata::exif::ExifBuilder;
    use gamut_core::{Dimensions, ImageRef, Rgb8};
    use gamut_webp::{Effort, WebpEncoder};

    check_8bit_backend(cfg.common.bit_depth, "WebP")?;
    let effort = Effort::from_level(cfg.effort).ok_or_else(|| {
        RawError::Encode(EncodeError::Encoding {
            format: "WebP",
            message: format!("invalid WebP effort level {} (expected 0..=6)", cfg.effort),
        })
    })?;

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
    }
    .with_effort(effort);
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
    if let Some(len) = cfg.common.c2pa_reserve {
        encoder = encoder.with_c2pa_reserved(len).map_err(encoding_error)?;
    }
    let dims = Dimensions::new(image.width(), image.height()).map_err(encoding_error)?;
    let img = ImageRef::<Rgb8>::new(&data_8bit, dims).map_err(encoding_error)?;
    let mut data = Vec::new();
    let report = encoder
        .encode_with_report(img, &mut data)
        .map_err(encoding_error)?;
    Ok(EncodedImage {
        data,
        c2pa: report.c2pa.map(|chunk| C2paSlot {
            // The chunk starts with its identifier and size, four bytes each.
            store: chunk.start + 8..chunk.end,
            hash_exclusions: vec![chunk],
        }),
    })
}

// ── AVIF ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "avif-encode")]
fn encode_avif(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::AvifEncodeConfig,
) -> RawResult<EncodedImage> {
    use crate::metadata::exif::ExifBuilder;
    use crate::metadata::xmp;
    use gamut_avif::AvifEncoder;
    use gamut_core::{Dimensions, ImageRef, Rgb8, Rgb16};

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
    // Metadata is written by the encoder itself: the colour space as an `nclx` box
    // with a profile beside it, and EXIF and XMP as items describing the primary
    // image.
    encoder = rawshift_image_avif::with_color(
        encoder,
        image.color(),
        metadata.icc_profile.as_deref(),
        m.embed_icc,
    );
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

    if let Some(len) = cfg.common.c2pa_reserve {
        encoder = encoder.with_c2pa_reserved(len).map_err(encoding_error)?;
    }

    // Encode failures are domain errors, never panics — this runs on a worker
    // pool and a failed target must be reported, not crash the process.
    let mut avif_bytes = Vec::new();
    let report = match cfg.common.bit_depth {
        // AV1 codes no 16-bit samples, so `Sixteen` is down-converted to 8 bits,
        // as on every 8-bit-only path.
        BitDepth::Eight | BitDepth::Sixteen => {
            let samples = pack_rgb8(image);
            let img = ImageRef::<Rgb8>::new(&samples, dims).map_err(encoding_error)?;
            encoder.encode_with_report(img, &mut avif_bytes)
        }
        // gamut-avif takes full-scale 16-bit samples and codes their top bits.
        depth @ (BitDepth::Ten | BitDepth::Twelve) => {
            let img = ImageRef::<Rgb16>::new(image.data(), dims).map_err(encoding_error)?;
            encoder
                .with_bit_depth(depth)
                .encode_with_report(img, &mut avif_bytes)
        }
        other => {
            return Err(RawError::Encode(EncodeError::UnsupportedBitDepth {
                format: "AVIF",
                requested: other,
            }));
        }
    }
    .map_err(encoding_error)?;

    Ok(EncodedImage {
        data: avif_bytes,
        c2pa: report.c2pa.map(|store| C2paSlot {
            store,
            hash_exclusions: Vec::new(),
        }),
    })
}

// ── JPEG XL ───────────────────────────────────────────────────────────────────

#[cfg(feature = "jxl-encode")]
fn encode_jxl(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::JxlEncodeConfig,
) -> RawResult<EncodedImage> {
    use crate::metadata::exif::ExifBuilder;
    use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8, Rgb16};
    use gamut_jxl::{BitDepth as CodedBitDepth, Container, Distance, Effort, JxlEncoder};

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
    // bare codestream), and the colour space, whether profile or code points, is
    // carried in the codestream's colour metadata rather than a sidecar box.
    let m = &cfg.common.metadata;
    let icc = metadata.icc_profile.as_deref();
    match rawshift_image_jxl::with_color(&encoder, image.color(), icc, m.embed_icc) {
        Some(declared) => encoder = declared,
        None => tracing::warn!(
            "No ICC profile expresses CICP {:?}; the JXL declares sRGB",
            image.color().code_points()
        ),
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

    Ok(EncodedImage::without_slot(output))
}

// ── TIFF ──────────────────────────────────────────────────────────────────────

#[cfg(feature = "tiff-encode")]
fn encode_tiff(
    image: &RgbImage,
    metadata: &ImageMetadata,
    cfg: &super::export::TiffEncodeConfig,
) -> RawResult<EncodedImage> {
    use rawshift_image_tiff::TiffEncodeOptions;
    let options = TiffEncodeOptions {
        compression: cfg.compression,
        bit_depth: cfg.common.bit_depth,
        metadata: cfg.common.metadata,
        c2pa_reserve: cfg.common.c2pa_reserve,
    };
    let (data, c2pa) = rawshift_image_tiff::encode_with_c2pa_slot(image, metadata, &options)?;
    Ok(EncodedImage { data, c2pa })
}
