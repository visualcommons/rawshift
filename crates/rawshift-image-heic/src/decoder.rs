//! HEIC/HEIF format support — public API on gamut-heic.
//!
//! [`HeicFile`] is the entry point for HEIC files. The container is parsed by
//! [`gamut_heic`], which owns everything around the coded picture: item roles,
//! grid/`iden`/`iovl` derivation, colour conversion, alpha merge, and the
//! `clap`/`irot`/`imir` transforms. The HEVC codestream itself is decoded
//! through gamut-heic's pluggable
//! [`HevcCodestreamDecoder`](gamut_heic::HevcCodestreamDecoder) seam, which
//! rawshift plugs with a [`rawshift-hwdec`] hardware decoder when the `hw`
//! feature is enabled.
//!
//! **Container parsing, metadata, and auxiliary-image enumeration always work
//! with no hardware backend at all.** Only pixel decode
//! ([`decode_primary`](HeicFile::decode_primary) /
//! [`decode_aux`](HeicFile::decode_aux) / [`thumbnail`](HeicFile::thumbnail))
//! needs a hardware HEVC decoder; without one it fails with the matchable
//! [`RawError::HwDecoderUnavailable`]. Probe up front with
//! [`heic_hw_decode_available`].
//!
//! An image with no `nclx` colour box, such as one whose only colour box is an ICC
//! profile, is converted to RGB with the range the decoder reports and the BT.601
//! matrix.
//!
//! HEIC is also reachable through the generic standard-format API
//! ([`decode_standard_image`](crate::formats::decode_standard_image)); use
//! [`HeicFile`] when you need the auxiliary images or richer metadata.
//!
//! [`rawshift-hwdec`]: https://docs.rs/rawshift-hwdec

use gamut_core::DecodeLimits;
use gamut_heic::{HeifContainer, HeifImage, HeifItem, HevcConfig};
use gamut_isobmff::ColourInformation;

use rawshift_image_core::RgbImage;
use rawshift_image_core::metadata::{ImageMetadata, MetadataKey, MetadataNamespace, MetadataValue};
use rawshift_image_core::{
    ColorDescription, ContainerColor, FormatError, RawError, RawResult, resolve_color,
};
use rawshift_image_metadata::exif::ExifParser;

/// The codec name reported in [`RawError::HwDecoderUnavailable`].
const HEVC: &str = "HEVC";

/// Map a gamut error into a [`RawError`]: a refused budget and an unsupported
/// feature keep their own variants, and the rest is a malformed file.
fn heic_err(context: &'static str, source: gamut_core::Error) -> RawError {
    match RawError::gamut_decode(context, source) {
        RawError::Gamut { context, source } => RawError::Format(FormatError::ImageDecode {
            format: "HEIC",
            message: format!("{context}: {source}"),
        }),
        classified => classified,
    }
}
/// The [`RawError::HwDecoderUnavailable`] for HEVC with `reason`.
fn hw_unavailable(reason: &str) -> RawError {
    RawError::HwDecoderUnavailable {
        codec: HEVC,
        reason: reason.to_string(),
    }
}

/// Classification of an auxiliary/derived image inside a HEIC file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum HeicAuxKind {
    /// A scaled-down preview thumbnail (a `thmb` reference to the primary).
    Thumbnail,
    /// A depth or disparity map.
    DepthMap,
    /// An HDR gain map (e.g. Apple `urn:com:apple:photo:2020:aux:hdrgainmap`).
    GainMap,
    /// Any other auxiliary image (alpha mask, unrecognised URN, …).
    Auxiliary,
}

/// Descriptor of one auxiliary image inside a [`HeicFile`].
///
/// Decode it with [`HeicFile::decode_aux`].
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct HeicAuxImage {
    /// What kind of auxiliary image this is.
    pub kind: HeicAuxKind,
    /// Width in pixels (0 when the item carries no `ispe` property).
    pub width: u32,
    /// Height in pixels (0 when the item carries no `ispe` property).
    pub height: u32,
    /// Auxiliary type URN string, when the container provides one.
    pub aux_type: Option<String>,
    /// Container item id used to decode this image.
    pub(crate) item_id: u32,
}

/// A parsed HEIC/HEIF file.
///
/// Construct with [`HeicFile::open`]. Opening only parses the container
/// (cheap) — the auxiliary-image table and all metadata are available with no
/// hardware backend. The CPU/hardware-heavy HEVC decode happens in
/// [`decode_primary`](Self::decode_primary) and
/// [`decode_aux`](Self::decode_aux), and requires a hardware HEVC decoder
/// (the `hw` feature + a platform backend; see [`heic_hw_decode_available`]).
#[derive(Debug, Clone)]
pub struct HeicFile {
    image: HeifImage,
    aux: Vec<HeicAuxImage>,
    /// The C2PA manifest store, which is a top-level box and not part of `image`.
    c2pa: Option<Vec<u8>>,
    /// Read only where there is a decoder to hold to it.
    #[cfg_attr(not(feature = "hw"), allow(dead_code))]
    limits: DecodeLimits,
}

impl HeicFile {
    /// Parse a HEIC file from its raw bytes.
    ///
    /// Only the container is parsed here, so this is cheap. The
    /// auxiliary-image table is populated up front; pixel decoding is
    /// deferred.
    ///
    /// # Errors
    /// Returns [`RawError::Format`] if `data` is not a readable HEIC file.
    pub fn open(data: Vec<u8>) -> RawResult<Self> {
        let container = HeifContainer::parse(&data)
            .map_err(|e| heic_err("failed to parse HEIC container", e))?;
        let image = container.image().clone();
        let aux = enumerate_aux(&image);
        Ok(Self {
            c2pa: manifest_store(&container),
            image,
            aux,
            limits: DecodeLimits::new(),
        })
    }

    /// Holds every later decode from this file to `limits`.
    ///
    /// Each coded picture is checked against the size its container item
    /// declares and again against the size its codestream declares, and a
    /// derived image against its canvas, before memory is reserved for it. The
    /// default is 32768 pixels per side and 2^28 pixels, with no byte budget.
    #[must_use]
    pub fn with_limits(mut self, limits: DecodeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Decode the primary image to a 16-bit RGB image.
    ///
    /// Grid (tiled) stitching, overlay compositing, and the container's
    /// `clap`/`irot`/`imir` geometric transforms are applied by gamut-heic's
    /// decode pipeline; samples of every coded depth are scaled to the full
    /// 16-bit range.
    ///
    /// # Errors
    /// Returns [`RawError::HwDecoderUnavailable`] when no hardware HEVC
    /// decoder is available (probe with [`heic_hw_decode_available`]),
    /// [`RawError::Format`] for a malformed image, [`RawError::Unsupported`]
    /// for a feature the pipeline does not handle, and
    /// [`RawError::LimitExceeded`] for an image past the
    /// [limits](Self::with_limits).
    pub fn decode_primary(&self) -> RawResult<RgbImage> {
        self.decode_item(self.image.primary_item().id())
    }

    /// Extract embedded EXIF/XMP/ICC and full typed metadata, and the C2PA
    /// manifest store.
    ///
    /// Works with no hardware backend.
    pub fn metadata(&self) -> ImageMetadata {
        ImageMetadata {
            c2pa: self.c2pa.clone(),
            ..metadata_from_image(&self.image)
        }
    }

    /// All auxiliary images (thumbnails, depth maps, HDR gain maps,
    /// alpha/auxiliary). Enumerated at [`open`](Self::open) time with no
    /// hardware backend.
    pub fn aux_images(&self) -> &[HeicAuxImage] {
        &self.aux
    }

    /// Decode a specific auxiliary image to a 16-bit RGB image.
    ///
    /// Single-channel sources (depth maps, gain maps) are returned as
    /// grayscale-expanded RGB.
    ///
    /// # Errors
    /// As [`decode_primary`](Self::decode_primary).
    pub fn decode_aux(&self, aux: &HeicAuxImage) -> RawResult<RgbImage> {
        self.decode_item(aux.item_id)
    }

    /// Decode the embedded thumbnail, if the file carries one.
    ///
    /// Returns `Ok(None)` when there is no thumbnail.
    ///
    /// # Errors
    /// As [`decode_primary`](Self::decode_primary).
    pub fn thumbnail(&self) -> RawResult<Option<RgbImage>> {
        match self.aux.iter().find(|a| a.kind == HeicAuxKind::Thumbnail) {
            Some(thumb) => Ok(Some(self.decode_aux(thumb)?)),
            None => Ok(None),
        }
    }

    /// Decode one item and tag it with its colour space.
    fn decode_item(&self, id: u32) -> RawResult<RgbImage> {
        let mut image = self.decode_pixels(id)?;
        image.set_color(item_color(&self.image, id));
        Ok(image)
    }

    /// Decode one item through the hardware HEVC decoder.
    #[cfg(feature = "hw")]
    fn decode_pixels(&self, id: u32) -> RawResult<RgbImage> {
        let Some(decoder) = rawshift_hwdec::decoder(rawshift_hwdec::HwCodec::Hevc) else {
            return Err(hw_unavailable(
                "no hardware HEVC decode backend is compiled in or usable at runtime \
                 on this target (see docs/SUPPORT.md)",
            ));
        };
        hw::decode_item(&self.image, id, decoder, self.limits)
    }

    /// Without the `hw` feature there is no decoder to route to: pixel decode
    /// is honestly unavailable (container/metadata paths above still work).
    #[cfg(not(feature = "hw"))]
    fn decode_pixels(&self, _id: u32) -> RawResult<RgbImage> {
        Err(hw_unavailable(
            "rawshift was built without the `hw` feature; HEIC pixel decode requires \
             a hardware HEVC decoder (rawshift-hwdec)",
        ))
    }
}

/// Whether HEIC pixel decode can work in this build on this machine: a
/// hardware HEVC decoder is compiled in (`hw`/`hw-*` feature) **and** usable
/// at runtime.
///
/// Container parsing, metadata, and auxiliary-image enumeration do not depend
/// on this — they always work.
#[must_use]
pub fn heic_hw_decode_available() -> bool {
    #[cfg(feature = "hw")]
    {
        rawshift_hwdec::decoder(rawshift_hwdec::HwCodec::Hevc).is_some()
    }
    #[cfg(not(feature = "hw"))]
    {
        false
    }
}

/// The colour space a HEIC file declares for its primary image, without decoding
/// pixels.
///
/// Returns [`ColorDescription::SRGB`] when the file declares nothing, and
/// [`ColorDescription::UNSPECIFIED`] when it cannot be parsed or its colour space
/// has no CICP expression.
#[must_use]
pub fn probe_heic_color(data: &[u8]) -> ColorDescription {
    match HeifContainer::parse(data) {
        Ok(container) => {
            let image = container.image();
            item_color(image, image.primary_item().id())
        }
        Err(_) => ColorDescription::UNSPECIFIED,
    }
}

/// The colour space of one item, from its own `colr` boxes.
///
/// An item without one — typically a thumbnail — takes the primary image's.
/// The samples of an auxiliary image (alpha, depth, gain map) are not colours,
/// so it stays unspecified unless it carries a `colr` itself.
fn item_color(image: &HeifImage, id: u32) -> ColorDescription {
    let item = image.item(id);
    if let Some(declared) = item.as_ref().and_then(declared_color) {
        return resolve_color(declared);
    }
    if item.is_some_and(|item| item.auxiliary_type().is_some()) {
        return ColorDescription::UNSPECIFIED;
    }
    resolve_color(declared_color(&image.primary_item()).unwrap_or_default())
}

/// What an item's `colr` boxes declare, if it has any.
///
/// An item may carry an ICC profile and an `nclx` pair at once. The profile is
/// then the colour space, and the pair only names the YCbCr matrix and what a
/// reader without colour management should assume (ISO/IEC 23008-12 §6.5.5).
fn declared_color<'a>(item: &HeifItem<'a>) -> Option<ContainerColor<'a>> {
    if let Some(icc) = item.icc_profile() {
        return Some(ContainerColor {
            cicp: None,
            icc: Some(icc),
        });
    }
    match item.presentation_colour()? {
        ColourInformation::Nclx(cicp) => Some(ContainerColor {
            cicp: Some((cicp.color_primaries, cicp.transfer_characteristics)),
            icc: None,
        }),
        _ => None,
    }
}

/// Extract unified metadata from HEIC file bytes.
///
/// Reads the embedded EXIF, XMP, ICC profile, and C2PA manifest store and maps them onto
/// [`ImageMetadata`]. Returns a default (empty) value when the file carries no
/// metadata or cannot be parsed. Used by both [`HeicFile::metadata`] and the
/// `rawshift-image` facade's standard metadata reader.
pub fn read_heic_metadata(data: &[u8]) -> ImageMetadata {
    match HeifContainer::parse(data) {
        Ok(container) => ImageMetadata {
            c2pa: manifest_store(&container),
            ..metadata_from_image(container.image())
        },
        Err(_) => ImageMetadata::default(),
    }
}

// ── enumeration ──────────────────────────────────────────────────────────────

/// The standard `aux_type` URNs marking a depth-map auxiliary (ISO/IEC
/// 23008-12 §6.5.8; MIAF §7.3.5 / CICP). Vendor URNs are caught by the
/// substring heuristics below.
const DEPTH_AUX_URNS: [&str; 2] = [
    "urn:mpeg:hevc:2015:auxid:2",
    "urn:mpeg:mpegB:cicp:systems:auxiliary:depth",
];

/// Classify an auxiliary image from its `auxC` type URN.
fn classify_aux(aux_type: Option<&str>) -> HeicAuxKind {
    match aux_type {
        Some(t) => {
            if DEPTH_AUX_URNS.contains(&t) {
                return HeicAuxKind::DepthMap;
            }
            let l = t.to_ascii_lowercase();
            if l.contains("gainmap") || l.contains("hdrgain") {
                HeicAuxKind::GainMap
            } else if l.contains("depth") || l.contains("disparity") {
                HeicAuxKind::DepthMap
            } else {
                HeicAuxKind::Auxiliary
            }
        }
        None => HeicAuxKind::Auxiliary,
    }
}

/// The stored dimensions of an item, `(0, 0)` when it has no `ispe`.
fn item_dims(item: &HeifItem<'_>) -> (u32, u32) {
    item.dimensions()
        .map(|d| (d.width(), d.height()))
        .unwrap_or((0, 0))
}

/// Enumerate the thumbnails and auxiliary images referenced by the primary
/// image — pure container work, no codestream decode.
fn enumerate_aux(image: &HeifImage) -> Vec<HeicAuxImage> {
    let primary = image.primary_item().id();
    let mut out = Vec::new();

    for thumb in image.thumbnails_of(primary) {
        let (width, height) = item_dims(&thumb);
        out.push(HeicAuxImage {
            kind: HeicAuxKind::Thumbnail,
            width,
            height,
            aux_type: None,
            item_id: thumb.id(),
        });
    }

    for aux in image.auxiliaries_of(primary) {
        let aux_type = aux.auxiliary_type().filter(|s| !s.is_empty());
        let (width, height) = item_dims(&aux);
        out.push(HeicAuxImage {
            kind: classify_aux(aux_type),
            width,
            height,
            aux_type: aux_type.map(str::to_owned),
            item_id: aux.id(),
        });
    }

    out
}

// ── metadata ─────────────────────────────────────────────────────────────────

/// The HEIF `Exif` item payload starts with a 4-byte big-endian
/// `exif_tiff_header_offset` pointing at the TIFF header (ISO/IEC 23008-12
/// §A.2.1). Strip it so the result is a clean TIFF byte stream.
fn strip_exif_prefix(raw: &[u8]) -> Option<&[u8]> {
    if raw.len() < 4 {
        return None;
    }
    let offset = u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]) as usize;
    let start = 4usize.checked_add(offset)?;
    if start >= raw.len() {
        return None;
    }
    Some(&raw[start..])
}

/// The luma bit depth of the primary item: the `pixi` property when present,
/// else the `hvcC` luma depth, else 8.
fn primary_bit_depth(image: &HeifImage) -> u8 {
    let primary = image.primary_item();
    if let Some(bits) = primary.bits_per_channel()
        && let Some(&first) = bits.first()
    {
        return first;
    }
    if let Some((b"hvcC", record)) = primary.codec_configuration()
        && let Ok(config) = HevcConfig::parse(record)
    {
        return config.bit_depth_luma();
    }
    8
}

/// The first C2PA manifest store in the file, without the padding a signer may
/// leave after it. `None` for a reserved slot that holds no store yet.
fn manifest_store(container: &HeifContainer<'_>) -> Option<Vec<u8>> {
    container.c2pa().map(|store| store.bytes.to_vec())
}

/// Map a parsed HEIF image onto [`ImageMetadata`] — EXIF, XMP, ICC, and the
/// generic-table container facts.
fn metadata_from_image(image: &HeifImage) -> ImageMetadata {
    let primary = image.primary_item();

    // Parse the EXIF block (a raw TIFF stream) into typed + generic fields.
    let exif_tiff: Option<Vec<u8>> = image
        .exif()
        .and_then(|item| strip_exif_prefix(&item.as_isobmff_item().payload).map(<[u8]>::to_vec));
    let mut md = match exif_tiff {
        Some(ref exif) => ExifParser::parse_exif_blob(exif),
        None => ImageMetadata::default(),
    };

    md.exif_raw = exif_tiff;
    md.xmp = image
        .xmp()
        .map(|item| item.as_isobmff_item().payload.clone());
    // An ICC `colr` may sit on either side of an `nclx` one.
    md.icc_profile = primary.icc_profile().map(<[u8]>::to_vec);

    let bit_depth = primary_bit_depth(image);
    if md.image.bit_depth == 0 {
        md.image.bit_depth = bit_depth;
    }

    // Record HEIC container facts in the generic table.
    let (width, height) = item_dims(&primary);
    let has_alpha = image.alpha_auxiliary_of(primary.id()).is_some();
    md.insert(
        MetadataKey::new(MetadataNamespace::Heic, "bit_depth"),
        MetadataValue::U64(bit_depth as u64),
    );
    md.insert(
        MetadataKey::new(MetadataNamespace::Heic, "has_alpha"),
        MetadataValue::U64(has_alpha as u64),
    );
    md.insert(
        MetadataKey::new(MetadataNamespace::Heic, "width"),
        MetadataValue::U64(width as u64),
    );
    md.insert(
        MetadataKey::new(MetadataNamespace::Heic, "height"),
        MetadataValue::U64(height as u64),
    );

    md
}

// ── rawshift-hwdec adapter ───────────────────────────────────────────────────

/// The adapter that plugs a [`rawshift_hwdec::HwStillDecoder`] into
/// gamut-heic's [`HevcCodestreamDecoder`](gamut_heic::HevcCodestreamDecoder)
/// seam.
///
/// gamut-heic drives the whole decode pipeline (derivation, tiles, colour,
/// alpha, transforms) and calls
/// [`decode_still`](gamut_heic::HevcCodestreamDecoder::decode_still) once per
/// coded picture; the adapter lowers each call to a
/// [`StillDecodeRequest`](rawshift_hwdec::StillDecodeRequest) and lifts the
/// returned surface back into gamut-heic's planar frame. This module contains
/// **no** platform code — that lives exclusively in rawshift-hwdec.
#[cfg(feature = "hw")]
mod hw {
    use std::sync::{Arc, Mutex};

    use gamut_codec_abi::Registry;
    use gamut_core::convert::{AlphaPolicy, ConvertPolicy, convert};
    use gamut_core::{Cicp, Error as GamutError, ImageBuf, Result as GamutResult, Rgb16};
    use gamut_heic::{
        ChromaSubsampling, ChromaUpsampling, DecodeLimits, DecodeOptions,
        DecodedFrame as PlanarFrame, Dimensions, HeifImage, Hevc, HevcCodestreamDecoder,
        HevcConfig,
    };
    use rawshift_hwdec::{
        CodecConfig, ColorRange, DecodedFrame as HwFrame, HwDecodeError, HwStillDecoder,
        PixelFormat, StillDecodeRequest,
    };

    use rawshift_image_core::hw_planes::{
        deinterleave_8, deinterleave_16, read_plane_8, read_plane_16,
    };
    use rawshift_image_core::{RawResult, RgbImage};

    /// The message of the error [`HwHevcAdapter`] returns when the hardware
    /// turns out not to take the stream, which [`decode_item`] recognises.
    const HW_UNAVAILABLE: &str = "HEIC: hardware HEVC decoder unavailable";

    /// The message of the error [`HwHevcAdapter`] returns when the coded picture
    /// is past the caller's limits. [`RawError::gamut_decode`] reads the wording
    /// as a refused budget.
    ///
    /// [`RawError::gamut_decode`]: rawshift_image_core::RawError::gamut_decode
    const HW_LIMIT: &str = "HEIC: the coded picture exceeds the configured limit";

    /// Decode one item through `decoder`, the only HEVC decoder there is.
    pub(super) fn decode_item(
        image: &HeifImage,
        id: u32,
        decoder: Box<dyn HwStillDecoder>,
        limits: DecodeLimits,
    ) -> RawResult<RgbImage> {
        let image = decode_rgb16(image, id, decoder, limits).map_err(|error| {
            if error.static_message() == Some(HW_UNAVAILABLE) {
                super::hw_unavailable(error.detail().unwrap_or(HW_UNAVAILABLE))
            } else {
                super::heic_err("failed to decode HEIC image", error)
            }
        })?;
        RgbImage::new(image.width(), image.height(), image.into_samples())
    }

    fn decode_rgb16(
        image: &HeifImage,
        id: u32,
        decoder: Box<dyn HwStillDecoder>,
        limits: DecodeLimits,
    ) -> GamutResult<ImageBuf<Rgb16>> {
        let mut backends: Registry<dyn HevcCodestreamDecoder + Send> = Registry::new();
        backends.push(Arc::new(Mutex::new(HwHevcAdapter { inner: decoder })));
        // Presented as libheif does (gamut-heic's own default): nearest
        // chroma, and premultiplied colour left as coded.
        let options = DecodeOptions::default()
            .with_limits(limits)
            .with_chroma_upsampling(ChromaUpsampling::Nearest)
            .with_unpremultiply(false);
        let rgba = image.decode_item_rgba16::<Hevc>(id, &backends, options)?;
        convert(
            rgba.as_ref(),
            ConvertPolicy::lossless().with_alpha(AlphaPolicy::Drop),
        )
    }

    /// An [`HevcCodestreamDecoder`] over a hardware [`HwStillDecoder`].
    struct HwHevcAdapter {
        inner: Box<dyn HwStillDecoder>,
    }

    impl HevcCodestreamDecoder for HwHevcAdapter {
        /// Accepts every stream: nothing else decodes HEVC, so the hardware's
        /// own refusal is the most precise error a caller can get.
        fn supports(&mut self, _config: &HevcConfig) -> bool {
            true
        }

        fn decode_still(
            &mut self,
            config: &HevcConfig,
            payload: &[u8],
            limits: DecodeLimits,
        ) -> GamutResult<PlanarFrame> {
            let hvcc = hvcc_bytes(config)?;
            let request = StillDecodeRequest {
                config: CodecConfig::Hvcc(&hvcc),
                payload,
                // hvcC carries no picture size; the coded bitstream (SPS) is
                // authoritative and the backend reports the real geometry.
                width: 0,
                height: 0,
                bit_depth: config.bit_depth_luma(),
                chroma: config.chroma_subsampling(),
                limits,
            };
            match self.inner.decode_still(&request) {
                Ok(frame) => Ok(hw_frame_to_planar(&frame, config.chroma_subsampling())?
                    .with_colour(reported_colour(&frame))),
                Err(HwDecodeError::Unavailable { reason, .. }) => Err(GamutError::unsupported(
                    env!("CARGO_PKG_NAME"),
                    HW_UNAVAILABLE,
                )
                .with_detail(reason)),
                Err(error @ HwDecodeError::LimitExceeded { .. }) => {
                    Err(GamutError::unsupported(env!("CARGO_PKG_NAME"), HW_LIMIT)
                        .with_detail(error.to_string()))
                }
                Err(error) => Err(GamutError::invalid_input(
                    env!("CARGO_PKG_NAME"),
                    "HEIC: hardware HEVC decode failed",
                )
                .with_detail(error.to_string())),
            }
        }
    }

    /// The colour `frame` reports, which gamut-heic converts with when the item has
    /// no `nclx` box. Without it, gamut-heic assumes limited range.
    ///
    /// A hardware frame states its range only. The rest is unspecified (2), and
    /// gamut-heic reads an unspecified matrix as BT.601.
    fn reported_colour(frame: &HwFrame) -> Cicp {
        Cicp {
            color_primaries: 2,
            transfer_characteristics: 2,
            matrix_coefficients: 2,
            full_range: frame.range() == ColorRange::Full,
        }
    }

    /// Re-serialize a typed [`HevcConfig`] to `hvcC` record bytes (ISO/IEC
    /// 14496-15 §8.3.3.1) for the hardware seam, which transports the raw
    /// record. Reserved bits are written as all-ones per the spec's layout;
    /// gamut's parser masks them away, so `parse(hvcc_bytes(c)) == c`.
    ///
    /// gamut-heic is deliberately decode-only for HEIF, so it exposes no
    /// serializer; this writer is rawshift-owned FFI glue, not duplicated
    /// upstream logic.
    ///
    /// # Errors
    ///
    /// Returns an error when a count no longer fits its record field (only
    /// possible for a hand-mutated config; parse-produced configs always fit).
    pub(super) fn hvcc_bytes(config: &HevcConfig) -> GamutResult<Vec<u8>> {
        if config.arrays.len() > usize::from(u8::MAX) {
            return Err(GamutError::invalid_input(
                env!("CARGO_PKG_NAME"),
                "HEIC: hvcC cannot carry more than 255 parameter-set arrays",
            ));
        }
        let mut out = Vec::with_capacity(64);
        out.push(1); // configurationVersion
        out.push(
            (config.general_profile_space << 6)
                | (u8::from(config.general_tier_flag) << 5)
                | (config.general_profile_idc & 0x1f),
        );
        out.extend_from_slice(&config.general_profile_compatibility_flags.to_be_bytes());
        out.extend_from_slice(&config.general_constraint_indicator_flags.to_be_bytes()[2..8]);
        out.push(config.general_level_idc);
        out.extend_from_slice(
            &(0xf000 | (config.min_spatial_segmentation_idc & 0x0fff)).to_be_bytes(),
        );
        out.push(0xfc | (config.parallelism_type & 0x03));
        out.push(0xfc | (config.chroma_format_idc & 0x03));
        out.push(0xf8 | (config.bit_depth_luma_minus8 & 0x07));
        out.push(0xf8 | (config.bit_depth_chroma_minus8 & 0x07));
        out.extend_from_slice(&config.avg_frame_rate.to_be_bytes());
        out.push(
            (config.constant_frame_rate << 6)
                | ((config.num_temporal_layers & 0x07) << 3)
                | (u8::from(config.temporal_id_nested) << 2)
                | (config.length_size_minus_one & 0x03),
        );
        out.push(config.arrays.len() as u8);
        for array in &config.arrays {
            if array.nal_units.len() > usize::from(u16::MAX) {
                return Err(GamutError::invalid_input(
                    env!("CARGO_PKG_NAME"),
                    "HEIC: hvcC array cannot carry more than 65535 NAL units",
                ));
            }
            out.push((u8::from(array.completeness) << 7) | (array.nal_unit_type.raw() & 0x3f));
            out.extend_from_slice(&(array.nal_units.len() as u16).to_be_bytes());
            for nal in &array.nal_units {
                let Ok(len) = u16::try_from(nal.len()) else {
                    return Err(GamutError::invalid_input(
                        env!("CARGO_PKG_NAME"),
                        "HEIC: hvcC NAL unit longer than 65535 bytes",
                    ));
                };
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(nal);
            }
        }
        Ok(out)
    }

    /// Lift a hardware surface ([`HwFrame`]: NV12/P010/I420/I010, byte planes
    /// with strides) into gamut-heic's uniform-`u16` planar frame.
    ///
    /// All four surface formats are 4:2:0 containers, but a **monochrome**
    /// coded stream (`hvcC` chroma_format_idc 0 — e.g. an alpha or depth
    /// auxiliary) still comes back from hardware in one of them, with neutral
    /// chroma planes. `coded_chroma` (from the `hvcC`) decides: monochrome
    /// streams drop the surface's chroma planes and present as
    /// [`ChromaSubsampling::Cs400`]; everything else presents as
    /// [`ChromaSubsampling::Cs420`]. `PlanarFrame::new` revalidates the geometry.
    pub(super) fn hw_frame_to_planar(
        frame: &HwFrame,
        coded_chroma: ChromaSubsampling,
    ) -> GamutResult<PlanarFrame> {
        let (w, h) = (frame.width(), frame.height());
        let dimensions = Dimensions::new(w, h)?;
        let bit_depth = frame.bit_depth();
        let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
        let planes = frame.planes();

        if coded_chroma == ChromaSubsampling::Cs400 {
            let y = match frame.format() {
                PixelFormat::I420 | PixelFormat::Nv12 => {
                    read_plane_8(&planes[0], w as usize, h as usize)
                }
                PixelFormat::I010 => {
                    read_plane_16(&planes[0], w as usize, h as usize, 0, bit_depth)
                }
                PixelFormat::P010 => read_plane_16(
                    &planes[0],
                    w as usize,
                    h as usize,
                    16 - u32::from(bit_depth),
                    bit_depth,
                ),
            };
            return PlanarFrame::new(
                dimensions,
                bit_depth,
                ChromaSubsampling::Cs400,
                y,
                vec![],
                vec![],
            );
        }

        let (y, cb, cr) = match frame.format() {
            PixelFormat::I420 => (
                read_plane_8(&planes[0], w as usize, h as usize),
                read_plane_8(&planes[1], cw, ch),
                read_plane_8(&planes[2], cw, ch),
            ),
            PixelFormat::Nv12 => {
                let (cb, cr) = deinterleave_8(&planes[1], cw, ch);
                (read_plane_8(&planes[0], w as usize, h as usize), cb, cr)
            }
            PixelFormat::I010 => {
                let shift = 0;
                (
                    read_plane_16(&planes[0], w as usize, h as usize, shift, bit_depth),
                    read_plane_16(&planes[1], cw, ch, shift, bit_depth),
                    read_plane_16(&planes[2], cw, ch, shift, bit_depth),
                )
            }
            PixelFormat::P010 => {
                // P010 stores the value in the most significant bits.
                let shift = 16 - u32::from(bit_depth);
                let (cb, cr) = deinterleave_16(&planes[1], cw, ch, shift, bit_depth);
                (
                    read_plane_16(&planes[0], w as usize, h as usize, shift, bit_depth),
                    cb,
                    cr,
                )
            }
        };

        PlanarFrame::new(dimensions, bit_depth, ChromaSubsampling::Cs420, y, cb, cr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamut_isobmff::{IsoBmffImage, Item, ItemReference, Property, PropertyKind};

    /// Minimal valid `hvcC`: 23-byte header, 8-bit 4:2:0, lengthSizeMinusOne
    /// = 3 (4-byte NAL length prefixes), no parameter-set arrays.
    fn minimal_hvcc() -> Vec<u8> {
        let mut v = vec![0u8; 23];
        v[0] = 1; // configurationVersion
        v[16] = 0b0000_0001; // chroma_format_idc = 1 (4:2:0)
        v[21] = 0b0000_0011; // lengthSizeMinusOne = 3
        v[22] = 0; // numOfArrays
        v
    }

    /// As [`minimal_hvcc`] but monochrome (chroma_format_idc = 0) — the shape
    /// of an alpha/depth auxiliary's configuration.
    fn mono_hvcc() -> Vec<u8> {
        let mut v = minimal_hvcc();
        v[16] = 0;
        v
    }

    /// A coded hvc1 item: hvcC config + a single IDR_W_RADL NAL payload
    /// (header byte 0x26 = type 19) behind a 4-byte length prefix.
    fn coded_item(id: u32, width: u32, height: u32) -> Item {
        Item::new(id, *b"hvc1")
            .with_properties(vec![
                Property::new(
                    true,
                    PropertyKind::CodecConfiguration {
                        kind: *b"hvcC",
                        data: minimal_hvcc(),
                    },
                ),
                Property::new(false, PropertyKind::ImageSpatialExtents { width, height }),
            ])
            .with_payload(vec![0x00, 0x00, 0x00, 0x03, 0x26, 0x01, 0xDD])
    }

    /// A synthetic iPhone-shaped HEIC: primary image + thumbnail + depth +
    /// gain-map + alpha auxiliaries + EXIF + XMP — everything the
    /// backend-less enumeration/metadata paths must see.
    fn synthetic_heic() -> Vec<u8> {
        let mut primary = coded_item(1, 2, 2);

        let mut thumb = coded_item(2, 1, 1);
        thumb.references.push(ItemReference::new(*b"thmb", vec![1]));

        let aux = |id: u32, urn: &str| {
            let mut item = coded_item(id, 2, 2);
            item.references.push(ItemReference::new(*b"auxl", vec![1]));
            item.properties.push(Property::new(
                false,
                PropertyKind::AuxiliaryType {
                    aux_type: urn.to_string(),
                    aux_subtype: vec![],
                },
            ));
            item
        };
        let depth = aux(3, "urn:mpeg:hevc:2015:auxid:2");
        let gain = aux(4, "urn:com:apple:photo:2020:aux:hdrgainmap");
        let mut alpha = aux(5, "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha");
        // An alpha plane is coded monochrome.
        alpha.properties[0] = Property::new(
            true,
            PropertyKind::CodecConfiguration {
                kind: *b"hvcC",
                data: mono_hvcc(),
            },
        );

        // EXIF item: 4-byte exif_tiff_header_offset (0) + a TIFF header stub.
        let exif = Item::new(6, *b"Exif")
            .with_references(vec![ItemReference::new(*b"cdsc", vec![1])])
            .with_payload([&[0u8, 0, 0, 0][..], &tiff_stub()[..]].concat());
        let xmp = Item::new(7, *b"mime")
            .with_content_type("application/rdf+xml")
            .with_references(vec![ItemReference::new(*b"cdsc", vec![1])])
            .with_payload(b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"/>".to_vec());

        // `pixi`: 3 channels of 8 bits.
        primary.properties.push(Property::new(
            false,
            PropertyKind::PixelInformation {
                bits_per_channel: vec![8, 8, 8],
            },
        ));

        // A CICP `colr` with an ICC one after it.
        for colour in [
            ColourInformation::Nclx(gamut_core::Cicp {
                color_primaries: 1,
                transfer_characteristics: 13,
                matrix_coefficients: 6,
                full_range: false,
            }),
            ColourInformation::UnrestrictedIcc(b"icc".to_vec()),
        ] {
            primary
                .properties
                .push(Property::new(false, PropertyKind::Colour(colour)));
        }

        let image = IsoBmffImage::new(
            *b"heic",
            vec![*b"heic", *b"mif1"],
            1,
            vec![primary, thumb, depth, gain, alpha, exif, xmp],
        );
        image.to_bytes().expect("write synthetic HEIC")
    }

    /// A minimal little-endian TIFF stream: header + one empty IFD.
    fn tiff_stub() -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"II");
        v.extend_from_slice(&42u16.to_le_bytes());
        v.extend_from_slice(&8u32.to_le_bytes()); // first IFD at offset 8
        v.extend_from_slice(&0u16.to_le_bytes()); // 0 entries
        v.extend_from_slice(&0u32.to_le_bytes()); // no next IFD
        v
    }

    #[test]
    fn open_rejects_junk() {
        let junk = vec![0u8; 64];
        assert!(HeicFile::open(junk).is_err());
    }

    #[test]
    fn read_metadata_junk_returns_default() {
        let junk = vec![0u8; 64];
        assert_eq!(read_heic_metadata(&junk), ImageMetadata::default());
    }

    #[test]
    fn classify_aux_recognises_urns() {
        assert_eq!(
            classify_aux(Some("urn:com:apple:photo:2020:aux:hdrgainmap")),
            HeicAuxKind::GainMap
        );
        assert_eq!(
            classify_aux(Some("urn:mpeg:hevc:2015:auxid:2:depth")),
            HeicAuxKind::DepthMap
        );
        assert_eq!(
            classify_aux(Some("urn:mpeg:hevc:2015:auxid:1")),
            HeicAuxKind::Auxiliary
        );
        assert_eq!(classify_aux(None), HeicAuxKind::Auxiliary);
    }

    #[test]
    fn strip_exif_prefix_handles_offsets() {
        // Offset 0: TIFF stream starts immediately after the prefix.
        let raw = [0, 0, 0, 0, b'I', b'I', 0x2A, 0x00];
        assert_eq!(strip_exif_prefix(&raw), Some(&raw[4..]));
        // Offset 2: skip prefix + 2 pad bytes.
        let raw = [0, 0, 0, 2, 0xAA, 0xBB, b'M', b'M'];
        assert_eq!(strip_exif_prefix(&raw), Some(&raw[6..]));
        // Short / out-of-bounds inputs are rejected.
        assert_eq!(strip_exif_prefix(&[0, 0]), None);
        assert_eq!(strip_exif_prefix(&[0, 0, 0, 99, 1, 2]), None);
    }

    #[test]
    fn synthetic_container_enumerates_backend_less() {
        let file = HeicFile::open(synthetic_heic()).expect("open synthetic HEIC");
        let aux = file.aux_images();
        assert_eq!(aux.len(), 4, "thumbnail + depth + gain map + alpha");

        let kind = |k: HeicAuxKind| aux.iter().filter(|a| a.kind == k).count();
        assert_eq!(kind(HeicAuxKind::Thumbnail), 1);
        assert_eq!(kind(HeicAuxKind::DepthMap), 1);
        assert_eq!(kind(HeicAuxKind::GainMap), 1);
        assert_eq!(
            kind(HeicAuxKind::Auxiliary),
            1,
            "alpha classifies as Auxiliary"
        );

        let thumb = aux
            .iter()
            .find(|a| a.kind == HeicAuxKind::Thumbnail)
            .unwrap();
        assert_eq!((thumb.width, thumb.height), (1, 1));
        let gain = aux.iter().find(|a| a.kind == HeicAuxKind::GainMap).unwrap();
        assert_eq!(
            gain.aux_type.as_deref(),
            Some("urn:com:apple:photo:2020:aux:hdrgainmap")
        );
    }

    /// The synthetic container with the `colr` boxes of `item` replaced.
    fn with_colr(data: &[u8], item: u32, boxes: Vec<ColourInformation>) -> Vec<u8> {
        let mut image = IsoBmffImage::parse(data).unwrap();
        let item = image.items.iter_mut().find(|i| i.id == item).unwrap();
        item.properties
            .retain(|p| !matches!(*p.kind, PropertyKind::Colour(_)));
        item.properties.extend(
            boxes
                .into_iter()
                .map(|colr| Property::new(false, PropertyKind::Colour(colr))),
        );
        image.to_bytes().unwrap()
    }

    fn nclx(color: ColorDescription) -> ColourInformation {
        let (color_primaries, transfer_characteristics) = color.code_points();
        ColourInformation::Nclx(gamut_core::Cicp {
            color_primaries,
            transfer_characteristics,
            matrix_coefficients: 6,
            full_range: true,
        })
    }

    #[test]
    fn items_report_the_colour_space_of_their_colr_boxes() {
        let p3 = ColorDescription::DISPLAY_P3;
        let probe = |boxes| probe_heic_color(&with_colr(&synthetic_heic(), 1, boxes));
        assert_eq!(probe(vec![nclx(p3)]), p3);
        assert_eq!(probe(vec![]), ColorDescription::SRGB);
        // The profile is the colour space, whichever box comes first.
        let icc = || ColourInformation::UnrestrictedIcc(b"unclassifiable".to_vec());
        assert_eq!(probe(vec![nclx(p3), icc()]), ColorDescription::UNSPECIFIED);
        assert_eq!(probe(vec![icc(), nclx(p3)]), ColorDescription::UNSPECIFIED);
        assert_eq!(probe(vec![icc()]), ColorDescription::UNSPECIFIED);
        assert_eq!(
            probe_heic_color(b"not a container"),
            ColorDescription::UNSPECIFIED
        );

        // Neither auxiliary has a `colr` of its own.
        let mut data = with_colr(&synthetic_heic(), 1, vec![nclx(p3)]);
        for item in [2, 3, 4] {
            data = with_colr(&data, item, vec![]);
        }
        let file = HeicFile::open(data).unwrap();
        let color = |kind| {
            let aux = file.aux_images().iter().find(|a| a.kind == kind).unwrap();
            item_color(&file.image, aux.item_id)
        };
        assert_eq!(color(HeicAuxKind::Thumbnail), p3);
        assert_eq!(color(HeicAuxKind::DepthMap), ColorDescription::UNSPECIFIED);
        assert_eq!(color(HeicAuxKind::GainMap), ColorDescription::UNSPECIFIED);
    }

    #[test]
    fn synthetic_container_metadata_backend_less() {
        let file = HeicFile::open(synthetic_heic()).expect("open synthetic HEIC");
        let md = file.metadata();
        assert_eq!(md.exif_raw.as_deref(), Some(&tiff_stub()[..]));
        assert!(
            md.xmp
                .as_deref()
                .is_some_and(|x| x.starts_with(b"<x:xmpmeta"))
        );
        assert_eq!(md.image.bit_depth, 8);
        assert_eq!(
            md.get(MetadataNamespace::Heic, "width"),
            Some(&MetadataValue::U64(2))
        );
        assert_eq!(
            md.get(MetadataNamespace::Heic, "height"),
            Some(&MetadataValue::U64(2))
        );
        assert_eq!(
            md.get(MetadataNamespace::Heic, "has_alpha"),
            Some(&MetadataValue::U64(1))
        );
        assert_eq!(md.icc_profile.as_deref(), Some(&b"icc"[..]));
        assert_eq!(md.c2pa, None);
    }

    #[test]
    fn manifest_store_is_read_without_its_padding() {
        use gamut_isobmff::{C2PA_UUID, C2paBoxPurpose, TopLevelBox, content_provenance_payload};

        let store = b"\x00\x00\x00\x0cjumbC2PA";
        let with_slot = |slot: &[u8]| {
            let payload = content_provenance_payload(C2paBoxPurpose::Manifest, slot);
            IsoBmffImage::parse(&synthetic_heic())
                .expect("parse synthetic HEIC")
                .with_top_level_boxes(vec![TopLevelBox::uuid(C2PA_UUID, payload)])
                .to_bytes()
                .expect("write HEIC with a C2PA box")
        };

        let signed = with_slot(&[&store[..], &[0; 20]].concat());
        let read = read_heic_metadata(&signed);
        assert_eq!(read.c2pa.as_deref(), Some(&store[..]));
        assert_eq!(HeicFile::open(signed).unwrap().metadata(), read);

        // A slot that nobody filled holds no store.
        assert_eq!(read_heic_metadata(&with_slot(&[0; 32])).c2pa, None);
    }

    /// Pixel decode of the synthetic container is honest about the build and
    /// machine: without a usable hardware backend it reports the matchable
    /// `HwDecoderUnavailable`; with one (VAAPI, #29) the synthetic stream —
    /// whose `hvcC` carries no parameter sets — is rejected by the real
    /// decoder as malformed, **not** as "unavailable". Enumeration/metadata
    /// keep working either way.
    #[test]
    fn pixel_decode_reports_hw_decoder_unavailable() {
        let file = HeicFile::open(synthetic_heic()).expect("open synthetic HEIC");
        let err = file.decode_primary().unwrap_err();
        if heic_hw_decode_available() {
            assert!(
                matches!(err, RawError::Format(_)),
                "a real decoder must reject the synthetic stream as malformed, got: {err}"
            );
            return;
        }
        assert!(
            matches!(err, RawError::HwDecoderUnavailable { codec: "HEVC", .. }),
            "expected HwDecoderUnavailable, got: {err}"
        );
        let thumb = file
            .aux_images()
            .iter()
            .find(|a| a.kind == HeicAuxKind::Thumbnail)
            .unwrap()
            .clone();
        let err = file.decode_aux(&thumb).unwrap_err();
        assert!(matches!(err, RawError::HwDecoderUnavailable { .. }));
    }

    // ── hardware adapter (compiled with the `hw` feature; exercised with a
    //    synthetic in-process decoder so #29's real backend plugs into an
    //    already-tested path) ─────────────────────────────────────────────────

    #[cfg(feature = "hw")]
    mod hw_adapter {
        use super::super::hw::{self, hvcc_bytes, hw_frame_to_planar};
        use super::*;
        use gamut_color::{ColorRange, bt601_ycbcr_to_rgb};
        use gamut_heic::{ChromaSubsampling, HevcConfig};
        use rawshift_hwdec::{
            CodecConfig, DecodedFrame as HwFrame, HwDecodeError, HwStillDecoder, PixelFormat,
            Plane, StillDecodeRequest,
        };

        #[test]
        fn hvcc_round_trips_through_the_serializer() {
            // Header-only record.
            let original = HevcConfig::parse(&minimal_hvcc()).unwrap();
            let bytes = hvcc_bytes(&original).unwrap();
            assert_eq!(HevcConfig::parse(&bytes).unwrap(), original);

            // Record with parameter-set arrays (VPS + SPS with two NALs).
            let mut raw = minimal_hvcc();
            raw[22] = 2; // numOfArrays
            // array 1: complete, VPS (32), 1 NAL of 3 bytes
            raw.extend_from_slice(&[0x80 | 32, 0, 1, 0, 3, 0x40, 0x01, 0xAA]);
            // array 2: incomplete, SPS (33), 2 NALs
            raw.extend_from_slice(&[33, 0, 2, 0, 2, 0x42, 0x01, 0, 1, 0x99]);
            let original = HevcConfig::parse(&raw).unwrap();
            let bytes = hvcc_bytes(&original).unwrap();
            assert_eq!(HevcConfig::parse(&bytes).unwrap(), original);
        }

        fn hw_frame_i420(width: u32, height: u32, y: u8, cb: u8, cr: u8) -> HwFrame {
            let (cw, ch) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
            HwFrame::new(
                PixelFormat::I420,
                width,
                height,
                8,
                ColorRange::Limited,
                vec![
                    Plane {
                        data: vec![y; (width * height) as usize],
                        stride: width as usize,
                    },
                    Plane {
                        data: vec![cb; cw * ch],
                        stride: cw,
                    },
                    Plane {
                        data: vec![cr; cw * ch],
                        stride: cw,
                    },
                ],
            )
            .expect("valid I420 frame")
        }

        #[test]
        fn i420_and_nv12_lift_to_the_same_planar_frame() {
            let i420 = hw_frame_i420(2, 2, 81, 90, 240);
            let planar = hw_frame_to_planar(&i420, ChromaSubsampling::Cs420).unwrap();
            assert_eq!(planar.y(), &[81u16; 4]);
            assert_eq!(planar.cb(), &[90]);
            assert_eq!(planar.cr(), &[240]);

            let nv12 = HwFrame::new(
                PixelFormat::Nv12,
                2,
                2,
                8,
                ColorRange::Limited,
                vec![
                    Plane {
                        data: vec![81; 4],
                        stride: 2,
                    },
                    Plane {
                        data: vec![90, 240], // interleaved Cb, Cr
                        stride: 2,
                    },
                ],
            )
            .unwrap();
            assert_eq!(
                hw_frame_to_planar(&nv12, ChromaSubsampling::Cs420).unwrap(),
                planar
            );

            // A monochrome coded stream (alpha/depth) drops the surface's
            // neutral chroma planes.
            let mono = hw_frame_to_planar(&i420, ChromaSubsampling::Cs400).unwrap();
            assert_eq!(mono.chroma(), ChromaSubsampling::Cs400);
            assert_eq!(mono.y(), &[81u16; 4]);
            assert!(mono.cb().is_empty() && mono.cr().is_empty());
        }

        #[test]
        fn p010_and_i010_lift_with_correct_bit_positions() {
            // 10-bit value 612: P010 stores it << 6; I010 stores it as-is.
            let value: u16 = 612;
            let p010_word = (value << 6).to_le_bytes();
            let i010_word = value.to_le_bytes();

            let p010 = HwFrame::new(
                PixelFormat::P010,
                2,
                1,
                10,
                ColorRange::Limited,
                vec![
                    Plane {
                        data: [p010_word, p010_word].concat(),
                        stride: 4,
                    },
                    Plane {
                        data: [p010_word, p010_word].concat(), // one CbCr pair
                        stride: 4,
                    },
                ],
            )
            .unwrap();
            let planar = hw_frame_to_planar(&p010, ChromaSubsampling::Cs420).unwrap();
            assert_eq!(planar.y(), &[value, value]);
            assert_eq!((planar.cb(), planar.cr()), (&[value][..], &[value][..]));
            assert_eq!(planar.bit_depth(), 10);

            let i010 = HwFrame::new(
                PixelFormat::I010,
                2,
                1,
                10,
                ColorRange::Limited,
                vec![
                    Plane {
                        data: [i010_word, i010_word].concat(),
                        stride: 4,
                    },
                    Plane {
                        data: i010_word.to_vec(),
                        stride: 2,
                    },
                    Plane {
                        data: i010_word.to_vec(),
                        stride: 2,
                    },
                ],
            )
            .unwrap();
            let planar = hw_frame_to_planar(&i010, ChromaSubsampling::Cs420).unwrap();
            assert_eq!(planar.y(), &[value, value]);
            assert_eq!(planar.cb(), &[value]);
        }

        /// A synthetic in-process "hardware" decoder: asserts the request the
        /// adapter lowers (hvcC config variant, payload passthrough) and
        /// returns a fixed I420 frame — exactly the seam #29's VAAPI backend
        /// will occupy.
        struct FakeHevcDecoder {
            y: u8,
            cb: u8,
            cr: u8,
        }

        impl HwStillDecoder for FakeHevcDecoder {
            fn decode_still(
                &mut self,
                request: &StillDecodeRequest<'_>,
            ) -> Result<HwFrame, HwDecodeError> {
                assert_eq!(request.codec(), rawshift_hwdec::HwCodec::Hevc);
                assert!(matches!(request.config, CodecConfig::Hvcc(_)));
                // The adapter hands the item payload through untouched
                // (length-prefixed NAL stream).
                assert_eq!(request.payload, &[0x00, 0x00, 0x00, 0x03, 0x26, 0x01, 0xDD]);
                assert_eq!(request.bit_depth, 8);
                // The hvcC the adapter re-serialized must parse back.
                let config = HevcConfig::parse(request.config.bytes()).expect("valid hvcC");
                assert_eq!(config.nal_length_size(), 4);
                Ok(hw_frame_i420(2, 2, self.y, self.cb, self.cr))
            }
        }

        #[test]
        fn synthetic_frames_decode_through_the_adapter_to_rgb16() {
            let (y, cb, cr) = (81u8, 90u8, 240u8);
            let file = HeicFile::open(synthetic_heic()).unwrap();
            let decoder = Box::new(FakeHevcDecoder { y, cb, cr });
            let rgb = hw::decode_item(&file.image, 1, decoder, DecodeLimits::new())
                .expect("decode through the adapter");

            // No `colr` in the synthetic container → gamut-heic's documented
            // BT.601 limited-range default.
            let (r, g, b) = bt601_ycbcr_to_rgb(y, cb, cr, ColorRange::Limited);
            let expected = [r, g, b].map(|sample| u16::from(sample) * 257);
            assert_eq!((rgb.width(), rgb.height()), (2, 2));
            for &px in rgb.data().as_chunks::<3>().0 {
                assert_eq!(px, expected);
            }
        }

        /// An ICC profile states neither matrix nor range, so an image without an
        /// `nclx` box is converted with the range of the decoded surface.
        #[test]
        fn image_without_nclx_decodes_with_the_range_of_the_surface() {
            struct Ranged(ColorRange);
            impl HwStillDecoder for Ranged {
                fn decode_still(
                    &mut self,
                    _: &StillDecodeRequest<'_>,
                ) -> Result<HwFrame, HwDecodeError> {
                    let limited = hw_frame_i420(2, 2, 81, 90, 240);
                    HwFrame::new(limited.format(), 2, 2, 8, self.0, limited.planes().to_vec())
                }
            }
            let decode = |boxes, surface| {
                let file = HeicFile::open(with_colr(&synthetic_heic(), 1, boxes)).unwrap();
                let decoder = Box::new(Ranged(surface));
                hw::decode_item(&file.image, 1, decoder, DecodeLimits::new())
                    .expect("decode")
                    .data()[..3]
                    .to_vec()
            };
            let expected = |range| {
                let (r, g, b) = bt601_ycbcr_to_rgb(81, 90, 240, range);
                [r, g, b].map(|sample| u16::from(sample) * 257)
            };
            let (full, limited) = (ColorRange::Full, ColorRange::Limited);
            assert_ne!(expected(full), expected(limited));

            let prof = || ColourInformation::UnrestrictedIcc(b"icc".to_vec());
            let ricc = || ColourInformation::RestrictedIcc(b"icc".to_vec());
            for range in [full, limited] {
                assert_eq!(decode(vec![prof()], range), expected(range));
                assert_eq!(decode(vec![ricc()], range), expected(range));
                assert_eq!(decode(vec![], range), expected(range));
            }

            // An `nclx` box, here a full-range one, outranks the surface.
            let nclx = nclx(ColorDescription::SRGB);
            assert_eq!(decode(vec![prof(), nclx], limited), expected(full));
        }

        /// A decoder that fails every request with a fixed error.
        struct Failing(fn(rawshift_hwdec::HwCodec) -> HwDecodeError);

        impl HwStillDecoder for Failing {
            fn decode_still(
                &mut self,
                request: &StillDecodeRequest<'_>,
            ) -> Result<HwFrame, HwDecodeError> {
                Err((self.0)(request.codec()))
            }
        }

        /// The backend allocates its surface from the coded size, so it has to
        /// be told the caller's budget.
        #[test]
        fn caller_budget_reaches_the_hardware() {
            struct Expecting(DecodeLimits);
            impl HwStillDecoder for Expecting {
                fn decode_still(
                    &mut self,
                    request: &StillDecodeRequest<'_>,
                ) -> Result<HwFrame, HwDecodeError> {
                    assert_eq!(request.limits, self.0);
                    Ok(hw_frame_i420(2, 2, 81, 90, 240))
                }
            }
            let file = HeicFile::open(synthetic_heic()).unwrap();
            let limits = DecodeLimits::new().with_max_pixels(4);
            hw::decode_item(&file.image, 1, Box::new(Expecting(limits)), limits).unwrap();

            // A container size past the budget never reaches the hardware.
            let unreachable = Failing(|_| panic!("the image must be refused first"));
            let err = hw::decode_item(
                &file.image,
                1,
                Box::new(unreachable),
                limits.with_max_pixels(3),
            )
            .unwrap_err();
            assert!(matches!(err, RawError::LimitExceeded { .. }), "got: {err}");
        }

        /// A decoder can hand back a larger frame than the container declared.
        #[test]
        fn returned_frame_past_the_budget_is_refused() {
            struct Oversized;
            impl HwStillDecoder for Oversized {
                fn decode_still(
                    &mut self,
                    _: &StillDecodeRequest<'_>,
                ) -> Result<HwFrame, HwDecodeError> {
                    Ok(hw_frame_i420(4, 4, 81, 90, 240))
                }
            }
            let file = HeicFile::open(synthetic_heic()).unwrap();
            let limits = DecodeLimits::new().with_max_pixels(4);
            let err = hw::decode_item(&file.image, 1, Box::new(Oversized), limits).unwrap_err();
            assert!(matches!(err, RawError::LimitExceeded { .. }), "got: {err}");
        }

        /// The backend's own message must reach the caller, and an
        /// unavailable decoder must stay matchable.
        #[test]
        fn adapter_failures_map_to_rich_errors() {
            let file = HeicFile::open(synthetic_heic()).unwrap();
            let decode = |decoder| {
                hw::decode_item(&file.image, 1, Box::new(decoder), DecodeLimits::new()).unwrap_err()
            };

            let err = decode(Failing(|codec| HwDecodeError::Decode {
                codec,
                message: "driver rejected the session".to_string(),
            }));
            assert!(matches!(err, RawError::Format(_)), "got: {err}");
            assert!(
                err.to_string().contains("driver rejected the session"),
                "got: {err}"
            );

            let err = decode(Failing(|codec| HwDecodeError::Unavailable {
                codec,
                reason: "the driver lacks Main10".to_string(),
            }));
            assert!(
                matches!(
                    &err,
                    RawError::HwDecoderUnavailable { codec: "HEVC", reason }
                        if reason == "the driver lacks Main10"
                ),
                "got: {err}"
            );
            assert!(err.is_unsupported());

            // A container can understate the coded size, which only the backend
            // then sees.
            let err = decode(Failing(|codec| HwDecodeError::LimitExceeded {
                codec,
                reason: "the 4000x3000 picture is too large".to_string(),
            }));
            assert!(
                matches!(&err, RawError::LimitExceeded { reason, .. } if reason.contains("4000x3000")),
                "got: {err}"
            );
            assert!(!err.is_unsupported());
        }
    }
}
