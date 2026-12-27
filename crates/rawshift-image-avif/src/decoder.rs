//! AVIF format support — public API on gamut-avif.
//!
//! [`AvifFile`] is the entry point for AVIF files. The container is parsed by
//! [`gamut_avif`], which owns everything around the coded picture: item roles,
//! `grid`/`iden`/`iovl` derivation, colour conversion, alpha merge, and the
//! `clap`/`irot`/`imir` transforms. The AV1 codestream itself is decoded
//! by a [`rawshift-hwdec`] hardware decoder when the `hw` feature is enabled and
//! the machine has one that takes the stream, and by gamut-avif's own pure-Rust
//! decoder (`gamut-av1`) otherwise.
//!
//! **Every path works with no hardware backend at all**: container parsing,
//! metadata, auxiliary-image enumeration, and pixel decode
//! ([`decode_primary`](AvifFile::decode_primary) /
//! [`decode_aux`](AvifFile::decode_aux) / [`thumbnail`](AvifFile::thumbnail)).
//! Neither path links a system AV1 library. The software decoder refuses streams
//! that use intra block copy or film grain.
//! [`avif_hw_decode_available`] tells whether a hardware decoder is tried
//! first.
//!
//! 8-, 10- and 12-bit images are presented over the full 16-bit range; an
//! 8-bit sample `s` becomes exactly `s * 257`.
//!
//! AVIF is also reachable through the generic standard-format API
//! ([`decode_standard_image`](crate::formats::decode_standard_image)); use
//! [`AvifFile`] when you need the auxiliary images or richer metadata.
//!
//! [`rawshift-hwdec`]: https://docs.rs/rawshift-hwdec

use gamut_avif::{
    Av1, Av1CodestreamDecoder, Av1Config, AvifContainer, DecodeOptions, HeifImage, HeifItem,
};
use gamut_codec_abi::Registry;
use gamut_core::convert::{AlphaPolicy, ConvertPolicy, convert};
use gamut_core::{DecodeLimits, ImageBuf, Rgb16};
use gamut_isobmff::ColourInformation;

use rawshift_image_core::RgbImage;
use rawshift_image_core::metadata::{ImageMetadata, MetadataKey, MetadataNamespace, MetadataValue};
use rawshift_image_core::{
    ColorDescription, ContainerColor, FormatError, RawError, RawResult, resolve_color,
};
use rawshift_image_metadata::exif::ExifParser;

/// Map a gamut error into a [`RawError`]: a refused budget and an unsupported
/// feature keep their own variants, and the rest is a malformed file.
fn avif_err(context: &'static str, source: gamut_core::Error) -> RawError {
    match RawError::gamut_decode(context, source) {
        RawError::Gamut { context, source } => RawError::Format(FormatError::ImageDecode {
            format: "AVIF",
            message: format!("{context}: {source}"),
        }),
        classified => classified,
    }
}
/// Classification of an auxiliary/derived image inside an AVIF file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AvifAuxKind {
    /// A scaled-down preview thumbnail (a `thmb` reference to the primary).
    Thumbnail,
    /// The alpha-plane auxiliary (the MIAF/CICP alpha URN). Note the alpha is
    /// already merged by [`AvifFile::decode_primary`]'s pipeline before the
    /// RGB conversion drops it; decode this item directly (via
    /// [`AvifFile::decode_aux`]) to obtain the plane itself as gray RGB.
    Alpha,
    /// A depth or disparity map.
    DepthMap,
    /// Any other auxiliary image (unrecognised URN, …).
    Auxiliary,
}

/// Descriptor of one auxiliary image inside an [`AvifFile`].
///
/// Decode it with [`AvifFile::decode_aux`].
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AvifAuxImage {
    /// What kind of auxiliary image this is.
    pub kind: AvifAuxKind,
    /// Width in pixels (0 when the item carries no `ispe` property).
    pub width: u32,
    /// Height in pixels (0 when the item carries no `ispe` property).
    pub height: u32,
    /// Auxiliary type URN string, when the container provides one.
    pub aux_type: Option<String>,
    /// Container item id used to decode this image.
    pub(crate) item_id: u32,
}

/// A parsed AVIF file.
///
/// Construct with [`AvifFile::open`]. Opening only parses the container
/// (cheap). The heavy AV1 decode happens in
/// [`decode_primary`](Self::decode_primary) and
/// [`decode_aux`](Self::decode_aux).
#[derive(Debug, Clone)]
pub struct AvifFile {
    image: HeifImage,
    aux: Vec<AvifAuxImage>,
    /// The C2PA manifest store, which is a top-level box and not part of `image`.
    c2pa: Option<Vec<u8>>,
    limits: DecodeLimits,
}

impl AvifFile {
    /// Parse an AVIF file from its raw bytes.
    ///
    /// Only the container is parsed here, so this is cheap. The
    /// auxiliary-image table is populated up front; pixel decoding is
    /// deferred.
    ///
    /// # Errors
    /// Returns [`RawError::Format`] if `data` is not a readable AVIF file.
    pub fn open(data: Vec<u8>) -> RawResult<Self> {
        let container = AvifContainer::parse(&data)
            .map_err(|e| avif_err("failed to parse AVIF container", e))?;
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
    /// Grid (tiled) stitching, overlay compositing, alpha merge, and the
    /// container's `clap`/`irot`/`imir` geometric transforms are applied by
    /// gamut-avif's decode pipeline; samples of every coded depth are scaled
    /// to the full 16-bit range.
    ///
    /// # Errors
    /// Returns [`RawError::Format`] for a malformed image,
    /// [`RawError::Unsupported`] for a feature no decoder handles, and
    /// [`RawError::LimitExceeded`] for an image past the
    /// [limits](Self::with_limits).
    pub fn decode_primary(&self) -> RawResult<RgbImage> {
        self.decode_item(self.image.primary_item().id())
    }

    /// Extract embedded EXIF/XMP/ICC and full typed metadata, and the C2PA
    /// manifest store.
    pub fn metadata(&self) -> ImageMetadata {
        ImageMetadata {
            c2pa: self.c2pa.clone(),
            ..metadata_from_image(&self.image)
        }
    }

    /// All auxiliary images (thumbnails, alpha plane, depth maps, other
    /// auxiliaries). Enumerated at [`open`](Self::open) time.
    pub fn aux_images(&self) -> &[AvifAuxImage] {
        &self.aux
    }

    /// Decode a specific auxiliary image to a 16-bit RGB image.
    ///
    /// Single-channel sources (alpha planes, depth maps) are returned as
    /// grayscale-expanded RGB.
    ///
    /// # Errors
    /// As [`decode_primary`](Self::decode_primary).
    pub fn decode_aux(&self, aux: &AvifAuxImage) -> RawResult<RgbImage> {
        self.decode_item(aux.item_id)
    }

    /// Decode the embedded thumbnail, if the file carries one.
    ///
    /// Returns `Ok(None)` when there is no thumbnail.
    ///
    /// # Errors
    /// As [`decode_primary`](Self::decode_primary).
    pub fn thumbnail(&self) -> RawResult<Option<RgbImage>> {
        match self.aux.iter().find(|a| a.kind == AvifAuxKind::Thumbnail) {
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

    /// Decode one item: through the hardware AV1 decoder when there is one, in
    /// software otherwise.
    fn decode_pixels(&self, id: u32) -> RawResult<RgbImage> {
        #[cfg(feature = "hw")]
        if let Some(decoder) = rawshift_hwdec::decoder(rawshift_hwdec::HwCodec::Av1) {
            return hw::decode_item(&self.image, id, decoder, self.limits);
        }
        present(decode_item_with(
            &self.image,
            id,
            &Registry::new(),
            self.limits,
        ))
    }
}

/// Decode one item, offering each coded picture to `backends` before gamut's
/// software decoder.
fn decode_item_with(
    image: &HeifImage,
    id: u32,
    backends: &Registry<dyn Av1CodestreamDecoder + Send>,
    limits: DecodeLimits,
) -> gamut_core::Result<ImageBuf<Rgb16>> {
    let options = DecodeOptions::default().with_limits(limits);
    let rgba = image.decode_item_rgba16::<Av1>(id, backends, options)?;
    convert(
        rgba.as_ref(),
        ConvertPolicy::lossless().with_alpha(AlphaPolicy::Drop),
    )
}

/// Lift a decode result into rawshift's image and error types.
fn present(decoded: gamut_core::Result<ImageBuf<Rgb16>>) -> RawResult<RgbImage> {
    let image = decoded.map_err(|e| avif_err("failed to decode AVIF image", e))?;
    RgbImage::new(image.width(), image.height(), image.into_samples())
}

/// Whether AVIF pixel decode tries a hardware decoder first: a hardware AV1
/// decoder is compiled in (`hw`/`hw-*` feature) **and** usable at runtime.
///
/// Nothing depends on this for correctness — without a hardware decoder, and
/// for a stream it does not take, AVIF decodes in software.
#[must_use]
pub fn avif_hw_decode_available() -> bool {
    #[cfg(feature = "hw")]
    {
        rawshift_hwdec::decoder(rawshift_hwdec::HwCodec::Av1).is_some()
    }
    #[cfg(not(feature = "hw"))]
    {
        false
    }
}

/// The colour space an AVIF file declares for its primary image, without decoding
/// pixels.
///
/// Returns [`ColorDescription::SRGB`] when the file declares nothing, and
/// [`ColorDescription::UNSPECIFIED`] when it cannot be parsed or its colour space
/// has no CICP expression.
#[must_use]
pub fn probe_avif_color(data: &[u8]) -> ColorDescription {
    match AvifContainer::parse(data) {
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

/// Extract unified metadata from AVIF file bytes.
///
/// Reads the embedded EXIF, XMP, ICC profile, and C2PA manifest store and maps them onto
/// [`ImageMetadata`]. Returns a default (empty) value when the file carries no
/// metadata or cannot be parsed. Used by both [`AvifFile::metadata`] and the
/// `rawshift-image` facade's standard metadata reader.
pub fn read_avif_metadata(data: &[u8]) -> ImageMetadata {
    match AvifContainer::parse(data) {
        Ok(container) => ImageMetadata {
            c2pa: manifest_store(&container),
            ..metadata_from_image(container.image())
        },
        Err(_) => ImageMetadata::default(),
    }
}

// ── enumeration ──────────────────────────────────────────────────────────────

/// The `aux_type` URNs AVIF v1.2.0 §4 defines for its two standard auxiliary
/// roles (the MIAF/CICP URNs; AVIF defines no format-specific aliases the way
/// HEVC does).
const ALPHA_AUX_URN: &str = "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha";
const DEPTH_AUX_URN: &str = "urn:mpeg:mpegB:cicp:systems:auxiliary:depth";

/// Classify an auxiliary image from its `auxC` type URN.
fn classify_aux(aux_type: Option<&str>) -> AvifAuxKind {
    match aux_type {
        Some(ALPHA_AUX_URN) => AvifAuxKind::Alpha,
        Some(DEPTH_AUX_URN) => AvifAuxKind::DepthMap,
        Some(t) => {
            let l = t.to_ascii_lowercase();
            if l.contains("depth") || l.contains("disparity") {
                AvifAuxKind::DepthMap
            } else {
                AvifAuxKind::Auxiliary
            }
        }
        None => AvifAuxKind::Auxiliary,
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
fn enumerate_aux(image: &HeifImage) -> Vec<AvifAuxImage> {
    let primary = image.primary_item().id();
    let mut out = Vec::new();

    for thumb in image.thumbnails_of(primary) {
        let (width, height) = item_dims(&thumb);
        out.push(AvifAuxImage {
            kind: AvifAuxKind::Thumbnail,
            width,
            height,
            aux_type: None,
            item_id: thumb.id(),
        });
    }

    for aux in image.auxiliaries_of(primary) {
        let aux_type = aux.auxiliary_type().filter(|s| !s.is_empty());
        let (width, height) = item_dims(&aux);
        out.push(AvifAuxImage {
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

/// The HEIF/AVIF `Exif` item payload starts with a 4-byte big-endian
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

/// The bit depth of the primary item: the `pixi` property when present, else
/// the `av1C` record's coded bit depth, else 8.
fn primary_bit_depth(image: &HeifImage) -> u8 {
    let primary = image.primary_item();
    if let Some(bits) = primary.bits_per_channel()
        && let Some(&first) = bits.first()
    {
        return first;
    }
    if let Some((b"av1C", record)) = primary.codec_configuration()
        && let Ok(config) = Av1Config::parse(record)
    {
        return config.bit_depth();
    }
    8
}

/// The first C2PA manifest store in the file, without the padding a signer may
/// leave after it. `None` for a reserved slot that holds no store yet.
fn manifest_store(container: &AvifContainer<'_>) -> Option<Vec<u8>> {
    container
        .c2pa_slots()
        .find_map(|slot| slot.store())
        .map(<[u8]>::to_vec)
}

/// Map a parsed AVIF image onto [`ImageMetadata`] — EXIF, XMP, ICC, and the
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

    // Record AVIF container facts in the generic table.
    let (width, height) = item_dims(&primary);
    let has_alpha = image.alpha_auxiliary_of(primary.id()).is_some();
    md.insert(
        MetadataKey::new(MetadataNamespace::Avif, "bit_depth"),
        MetadataValue::U64(bit_depth as u64),
    );
    md.insert(
        MetadataKey::new(MetadataNamespace::Avif, "has_alpha"),
        MetadataValue::U64(has_alpha as u64),
    );
    md.insert(
        MetadataKey::new(MetadataNamespace::Avif, "width"),
        MetadataValue::U64(width as u64),
    );
    md.insert(
        MetadataKey::new(MetadataNamespace::Avif, "height"),
        MetadataValue::U64(height as u64),
    );

    md
}

// ── rawshift-hwdec adapter ───────────────────────────────────────────────────

/// The adapter that plugs a [`rawshift_hwdec::HwStillDecoder`] into
/// gamut-avif's [`Av1CodestreamDecoder`] seam.
///
/// gamut-avif drives the whole decode pipeline (derivation, grid tiles,
/// colour, alpha, transforms) and calls
/// [`decode_still`](Av1CodestreamDecoder::decode_still) once per coded picture
/// the adapter [`supports`](Av1CodestreamDecoder::supports); the adapter lowers
/// each call to a [`StillDecodeRequest`](rawshift_hwdec::StillDecodeRequest) —
/// `av1C` config bytes + the raw OBU item payload, exactly the shape hardware
/// still-decode APIs consume — and lifts the returned surface back into
/// gamut-avif's planar frame. This module contains **no** platform code — that
/// lives exclusively in rawshift-hwdec.
#[cfg(feature = "hw")]
mod hw {
    use std::sync::{Arc, Mutex};

    use gamut_avif::{
        Av1CodestreamDecoder, Av1Config, ChromaSubsampling, DecodeLimits, DecodedFrame, Dimensions,
        HeifImage,
    };
    use gamut_codec_abi::Registry;
    use gamut_core::{Error as GamutError, Result as GamutResult};
    use rawshift_hwdec::{
        CodecConfig, DecodedFrame as HwFrame, HwDecodeError, HwStillDecoder, PixelFormat,
        StillDecodeRequest,
    };

    use rawshift_image_core::hw_planes::{
        deinterleave_8, deinterleave_16, read_plane_8, read_plane_16,
    };
    use rawshift_image_core::{RawResult, RgbImage};

    /// The message of the error [`HwAv1Adapter`] returns when the hardware
    /// turns out not to take the stream, which [`decode_item`] recognises.
    const HW_UNAVAILABLE: &str = "AVIF: hardware AV1 decoder unavailable";

    /// The message of the error [`HwAv1Adapter`] returns when the coded picture
    /// is past the caller's limits. [`RawError::gamut_decode`] reads the wording
    /// as a refused budget.
    ///
    /// [`RawError::gamut_decode`]: rawshift_image_core::RawError::gamut_decode
    const HW_LIMIT: &str = "AVIF: the coded picture exceeds the configured limit";

    /// Decode one item through `decoder`, or in software when it does not take
    /// the item's streams.
    ///
    /// The adapter declines up front what no backend can carry. What only the
    /// driver knows — whether it has the profile — surfaces from the decode
    /// call as [`HwDecodeError::Unavailable`], and the item is then decoded
    /// again without the hardware. A decoder that takes a stream and fails on
    /// it owns the failure: the software decoder is not a second opinion.
    pub(super) fn decode_item(
        image: &HeifImage,
        id: u32,
        decoder: Box<dyn HwStillDecoder>,
        limits: DecodeLimits,
    ) -> RawResult<RgbImage> {
        let mut backends: Registry<dyn Av1CodestreamDecoder + Send> = Registry::new();
        backends.push(Arc::new(Mutex::new(HwAv1Adapter { inner: decoder })));
        let mut decoded = super::decode_item_with(image, id, &backends, limits);
        if let Err(error) = &decoded
            && error.static_message() == Some(HW_UNAVAILABLE)
        {
            decoded = super::decode_item_with(image, id, &Registry::new(), limits);
        }
        super::present(decoded)
    }

    /// An [`Av1CodestreamDecoder`] over a hardware [`HwStillDecoder`].
    struct HwAv1Adapter {
        inner: Box<dyn HwStillDecoder>,
    }

    impl Av1CodestreamDecoder for HwAv1Adapter {
        /// Accepts AV1 Profile 0 (8/10-bit, 4:2:0 or monochrome): the profile
        /// every hardware backend is limited to, and the only one its 4:2:0
        /// surfaces can carry.
        fn supports(&mut self, config: &Av1Config) -> bool {
            config.seq_profile == 0
        }

        fn decode_still(
            &mut self,
            config: &Av1Config,
            payload: &[u8],
            limits: DecodeLimits,
        ) -> GamutResult<DecodedFrame> {
            let av1c = av1c_bytes(config);
            let request = StillDecodeRequest {
                config: CodecConfig::Av1c(&av1c),
                payload,
                // av1C carries no picture size; the coded bitstream (sequence
                // header) is authoritative and the backend reports the real
                // geometry.
                width: 0,
                height: 0,
                bit_depth: config.bit_depth(),
                chroma: config.chroma_subsampling(),
                limits,
            };
            match self.inner.decode_still(&request) {
                Ok(frame) => hw_frame_to_decoded(&frame, config.chroma_subsampling()),
                Err(error) => Err(match &error {
                    HwDecodeError::Unavailable { .. } => {
                        GamutError::unsupported(env!("CARGO_PKG_NAME"), HW_UNAVAILABLE)
                    }
                    HwDecodeError::LimitExceeded { .. } => {
                        GamutError::unsupported(env!("CARGO_PKG_NAME"), HW_LIMIT)
                    }
                    _ => GamutError::invalid_input(
                        env!("CARGO_PKG_NAME"),
                        "AVIF: hardware AV1 decode failed",
                    ),
                }
                .with_detail(error.to_string())),
            }
        }
    }

    /// Re-serialize a typed [`Av1Config`] to `av1C` record bytes (AV1-ISOBMFF
    /// v1.3.0 §2.3.3) for the hardware seam, which transports the raw record.
    /// Reserved bits are written as zero; gamut's parser masks them away, so
    /// `parse(av1c_bytes(c)) == c`. Infallible: every field is a bit-field
    /// that fits its slot by construction, and `configOBUs` are copied
    /// verbatim.
    ///
    /// gamut-avif is deliberately decode-only for the container read surface,
    /// so it exposes no serializer; this writer is rawshift-owned FFI glue,
    /// not duplicated upstream logic.
    pub(super) fn av1c_bytes(config: &Av1Config) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + config.config_obus.len());
        // marker(1) = 1 | version(7) = 1
        out.push(0x81);
        out.push((config.seq_profile << 5) | (config.seq_level_idx_0 & 0x1f));
        out.push(
            (config.seq_tier_0 << 7)
                | (u8::from(config.high_bitdepth) << 6)
                | (u8::from(config.twelve_bit) << 5)
                | (u8::from(config.monochrome) << 4)
                | ((config.chroma_subsampling_x & 0x01) << 3)
                | ((config.chroma_subsampling_y & 0x01) << 2)
                | (config.chroma_sample_position & 0x03),
        );
        out.push(match config.initial_presentation_delay_minus_one {
            Some(delay) => 0x10 | (delay & 0x0f),
            None => 0,
        });
        out.extend_from_slice(&config.config_obus);
        out
    }

    /// Lift a hardware surface ([`HwFrame`]: byte planes with strides) into
    /// gamut-avif's uniform-`u16` planar [`DecodedFrame`].
    ///
    /// The surfaces of an AV1 picture are 4:2:0 containers, but a **monochrome**
    /// coded stream (`av1C` `monochrome` — e.g. an alpha or depth auxiliary)
    /// still comes back from hardware in one of them, with neutral chroma
    /// planes. `coded_chroma` (from the `av1C`) decides: monochrome streams
    /// drop the surface's chroma planes and present as
    /// [`ChromaSubsampling::Cs400`]; 4:2:0 streams present as
    /// [`ChromaSubsampling::Cs420`]. A 4:2:2/4:4:4 coded stream, or a 4:2:2
    /// surface, is rejected: today's hardware backends only decode AV1
    /// Profile 0, which has neither.
    /// `DecodedFrame::new` revalidates the geometry.
    pub(super) fn hw_frame_to_decoded(
        frame: &HwFrame,
        coded_chroma: ChromaSubsampling,
    ) -> GamutResult<DecodedFrame> {
        let (w, h) = (frame.width(), frame.height());
        let dimensions = Dimensions::new(w, h)?;
        let bit_depth = frame.bit_depth();
        let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
        let planes = frame.planes();

        match coded_chroma {
            ChromaSubsampling::Cs400 => {
                let y = match frame.format() {
                    PixelFormat::I420 | PixelFormat::Nv12 => {
                        read_plane_8(&planes[0], w as usize, h as usize)
                    }
                    PixelFormat::I010 => {
                        read_plane_16(&planes[0], w as usize, h as usize, 0, bit_depth)
                    }
                    PixelFormat::P010 | PixelFormat::P210 => read_plane_16(
                        &planes[0],
                        w as usize,
                        h as usize,
                        16 - u32::from(bit_depth),
                        bit_depth,
                    ),
                };
                DecodedFrame::new(
                    dimensions,
                    bit_depth,
                    ChromaSubsampling::Cs400,
                    y,
                    vec![],
                    vec![],
                )
            }
            ChromaSubsampling::Cs420 => {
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
                    PixelFormat::I010 => (
                        read_plane_16(&planes[0], w as usize, h as usize, 0, bit_depth),
                        read_plane_16(&planes[1], cw, ch, 0, bit_depth),
                        read_plane_16(&planes[2], cw, ch, 0, bit_depth),
                    ),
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
                    PixelFormat::P210 => {
                        return Err(GamutError::unsupported(
                            env!("CARGO_PKG_NAME"),
                            "AVIF: a 4:2:2 hardware surface does not hold a 4:2:0 stream",
                        ));
                    }
                };
                DecodedFrame::new(dimensions, bit_depth, ChromaSubsampling::Cs420, y, cb, cr)
            }
            _ => Err(GamutError::unsupported(
                env!("CARGO_PKG_NAME"),
                "AVIF: a 4:2:0 hardware surface cannot carry a 4:2:2/4:4:4 stream",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamut_avif::{AvifEncoder, BitDepth, ChromaSubsampling, Dimensions};
    use gamut_core::{Cicp, EncodeImage, ImageRef, Rgb8, Rgba8};
    use gamut_isobmff::{IsoBmffImage, Item, ItemReference, Property, PropertyKind};

    /// A minimal `av1C`: marker+version, profile 0 / level 0, 8-bit 4:2:0.
    fn av1c_420() -> Vec<u8> {
        vec![0x81, 0x00, 0x0C, 0x00]
    }

    /// As [`av1c_420`] but monochrome (subsampling stays `(1, 1)`, as the
    /// spec requires) — the shape of an alpha/depth auxiliary's config.
    fn av1c_mono() -> Vec<u8> {
        vec![0x81, 0x00, 0x1C, 0x00]
    }

    /// A conforming still payload: a sequence header OBU with
    /// `reduced_still_picture_header = 1`, then a frame OBU. (The frame body
    /// is not a decodable codestream — the backend-less paths never decode
    /// it, and the honest-error test asserts a real decoder rejects it.)
    fn still_payload() -> Vec<u8> {
        vec![0x0A, 0x01, 0x18, 0x32, 0x03, 0xAA, 0xBB, 0xCC]
    }

    /// A coded av01 item: av1C config + a conforming still payload.
    fn coded_item(id: u32, width: u32, height: u32) -> Item {
        Item::new(id, *b"av01")
            .with_properties(vec![
                Property::new(
                    true,
                    PropertyKind::CodecConfiguration {
                        kind: *b"av1C",
                        data: av1c_420(),
                    },
                ),
                Property::new(false, PropertyKind::ImageSpatialExtents { width, height }),
                // BT.601 matrix, limited range.
                Property::new(
                    false,
                    PropertyKind::Colour(ColourInformation::Nclx(Cicp {
                        color_primaries: 1,
                        transfer_characteristics: 13,
                        matrix_coefficients: 6,
                        full_range: false,
                    })),
                ),
            ])
            .with_payload(still_payload())
    }

    /// A synthetic AVIF: primary image + thumbnail + alpha + depth
    /// auxiliaries + EXIF + XMP — everything the backend-less
    /// enumeration/metadata paths must see.
    fn synthetic_avif() -> Vec<u8> {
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
        let mut alpha = aux(3, ALPHA_AUX_URN);
        // An alpha plane is coded monochrome.
        alpha.properties[0] = Property::new(
            true,
            PropertyKind::CodecConfiguration {
                kind: *b"av1C",
                data: av1c_mono(),
            },
        );
        let depth = aux(4, DEPTH_AUX_URN);

        // EXIF item: 4-byte exif_tiff_header_offset (0) + a TIFF header stub.
        let exif = Item::new(5, *b"Exif")
            .with_references(vec![ItemReference::new(*b"cdsc", vec![1])])
            .with_payload([&[0u8, 0, 0, 0][..], &tiff_stub()[..]].concat());
        let xmp = Item::new(6, *b"mime")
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

        let image = IsoBmffImage::new(
            *b"avif",
            vec![*b"avif", *b"mif1", *b"miaf"],
            1,
            vec![primary, thumb, alpha, depth, exif, xmp],
        );
        image.to_bytes().expect("write synthetic AVIF")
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
        assert!(AvifFile::open(junk).is_err());
    }

    #[test]
    fn read_metadata_junk_returns_default() {
        let junk = vec![0u8; 64];
        assert_eq!(read_avif_metadata(&junk), ImageMetadata::default());
    }

    #[test]
    fn classify_aux_recognises_urns() {
        assert_eq!(classify_aux(Some(ALPHA_AUX_URN)), AvifAuxKind::Alpha);
        assert_eq!(classify_aux(Some(DEPTH_AUX_URN)), AvifAuxKind::DepthMap);
        assert_eq!(
            classify_aux(Some("urn:vendor:aux:disparity-map")),
            AvifAuxKind::DepthMap
        );
        assert_eq!(
            classify_aux(Some("urn:vendor:aux:something")),
            AvifAuxKind::Auxiliary
        );
        assert_eq!(classify_aux(None), AvifAuxKind::Auxiliary);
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
        let file = AvifFile::open(synthetic_avif()).expect("open synthetic AVIF");
        let aux = file.aux_images();
        assert_eq!(aux.len(), 3, "thumbnail + alpha + depth");

        let kind = |k: AvifAuxKind| aux.iter().filter(|a| a.kind == k).count();
        assert_eq!(kind(AvifAuxKind::Thumbnail), 1);
        assert_eq!(kind(AvifAuxKind::Alpha), 1);
        assert_eq!(kind(AvifAuxKind::DepthMap), 1);

        let thumb = aux
            .iter()
            .find(|a| a.kind == AvifAuxKind::Thumbnail)
            .unwrap();
        assert_eq!((thumb.width, thumb.height), (1, 1));
        let alpha = aux.iter().find(|a| a.kind == AvifAuxKind::Alpha).unwrap();
        assert_eq!(alpha.aux_type.as_deref(), Some(ALPHA_AUX_URN));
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
        let probe = |boxes| probe_avif_color(&with_colr(&synthetic_avif(), 1, boxes));
        assert_eq!(probe(vec![nclx(p3)]), p3);
        assert_eq!(probe(vec![]), ColorDescription::SRGB);
        // The profile is the colour space, whichever box comes first.
        let icc = || ColourInformation::UnrestrictedIcc(b"unclassifiable".to_vec());
        assert_eq!(probe(vec![nclx(p3), icc()]), ColorDescription::UNSPECIFIED);
        assert_eq!(probe(vec![icc(), nclx(p3)]), ColorDescription::UNSPECIFIED);
        assert_eq!(
            probe_avif_color(b"not a container"),
            ColorDescription::UNSPECIFIED
        );

        // Neither auxiliary has a `colr` of its own.
        let mut data = with_colr(&synthetic_avif(), 1, vec![nclx(p3)]);
        for item in [2, 3, 4] {
            data = with_colr(&data, item, vec![]);
        }
        let file = AvifFile::open(data).unwrap();
        let color = |kind| {
            let aux = file.aux_images().iter().find(|a| a.kind == kind).unwrap();
            item_color(&file.image, aux.item_id)
        };
        assert_eq!(color(AvifAuxKind::Thumbnail), p3);
        assert_eq!(color(AvifAuxKind::DepthMap), ColorDescription::UNSPECIFIED);
        assert_eq!(color(AvifAuxKind::Alpha), ColorDescription::UNSPECIFIED);
    }

    #[test]
    fn synthetic_container_metadata_backend_less() {
        let file = AvifFile::open(synthetic_avif()).expect("open synthetic AVIF");
        let md = file.metadata();
        assert_eq!(md.exif_raw.as_deref(), Some(&tiff_stub()[..]));
        assert!(
            md.xmp
                .as_deref()
                .is_some_and(|x| x.starts_with(b"<x:xmpmeta"))
        );
        assert_eq!(md.image.bit_depth, 8);
        assert_eq!(
            md.get(MetadataNamespace::Avif, "width"),
            Some(&MetadataValue::U64(2))
        );
        assert_eq!(
            md.get(MetadataNamespace::Avif, "height"),
            Some(&MetadataValue::U64(2))
        );
        assert_eq!(
            md.get(MetadataNamespace::Avif, "has_alpha"),
            Some(&MetadataValue::U64(1))
        );
    }

    /// The synthetic container's frame OBU is not a real codestream: software
    /// and hardware alike reject it as malformed, never as "unavailable".
    #[test]
    fn undecodable_payload_is_a_format_error() {
        let file = AvifFile::open(synthetic_avif()).expect("open synthetic AVIF");
        let err = file.decode_primary().unwrap_err();
        assert!(matches!(err, RawError::Format(_)), "got: {err}");
        let err = file.thumbnail().unwrap_err();
        assert!(matches!(err, RawError::Format(_)), "got: {err}");
    }

    #[test]
    fn oversized_image_is_refused() {
        let image = IsoBmffImage::new(
            *b"avif",
            vec![*b"avif", *b"mif1", *b"miaf"],
            1,
            vec![coded_item(1, 32_769, 1)],
        );
        let file = AvifFile::open(image.to_bytes().unwrap()).expect("open");
        let err = file.decode_primary().unwrap_err();
        assert!(matches!(err, RawError::LimitExceeded { .. }), "got: {err}");
    }

    // ── software decode: encode with gamut-avif, decode with no hardware ─────

    const WIDTH: u32 = 32;
    const HEIGHT: u32 = 24;

    /// A smooth full-scale 16-bit RGB gradient.
    fn gradient() -> Vec<u16> {
        let ramp = |i: u32, n: u32| (i * 65535 / (n - 1)) as u16;
        (0..HEIGHT)
            .flat_map(|y| (0..WIDTH).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                [
                    ramp(x, WIDTH),
                    ramp(y, HEIGHT),
                    ramp(x + y, WIDTH + HEIGHT - 1),
                ]
            })
            .collect()
    }

    fn encode_gradient(encoder: AvifEncoder, depth: BitDepth) -> Vec<u8> {
        let samples = gradient();
        let dimensions = Dimensions::new(WIDTH, HEIGHT).unwrap();
        // gamut-avif codes 8 bits from 8-bit input only; either way the coded
        // sample is the input's top `depth` bits.
        if depth == BitDepth::Eight {
            let samples: Vec<u8> = samples.iter().map(|&s| (s >> 8) as u8).collect();
            encoder.encode_to_vec(ImageRef::<Rgb8>::new(&samples, dimensions).unwrap())
        } else {
            encoder
                .with_bit_depth(depth)
                .encode_to_vec(ImageRef::<Rgb16>::new(&samples, dimensions).unwrap())
        }
        .expect("encode AVIF")
    }

    /// Asserts what the file really codes, so a decode test cannot pass on a
    /// stream of another depth or layout.
    fn assert_coded_as(data: &[u8], depth: BitDepth, chroma: ChromaSubsampling) {
        let container = AvifContainer::parse(data).unwrap();
        let config = container
            .av1_config(container.image().primary_item().id())
            .unwrap();
        assert_eq!(config.bit_depth(), depth.bits());
        assert_eq!(config.chroma_subsampling(), chroma);
    }

    /// Decodes with the software decoder alone, whatever this machine has.
    fn decode_in_software(data: &[u8]) -> RgbImage {
        let file = AvifFile::open(data.to_vec()).expect("open AVIF");
        let id = file.image.primary_item().id();
        present(decode_item_with(
            &file.image,
            id,
            &Registry::new(),
            DecodeLimits::new(),
        ))
        .expect("software decode")
    }

    /// Rewrites the primary item's properties of an encoded AVIF.
    fn edit_properties(data: &[u8], edit: impl Fn(&mut PropertyKind)) -> Vec<u8> {
        let mut image = IsoBmffImage::parse(data).unwrap();
        for item in &mut image.items {
            for property in &mut item.properties {
                edit(std::sync::Arc::make_mut(&mut property.kind));
            }
        }
        image.to_bytes().unwrap()
    }

    #[test]
    fn decoded_image_is_tagged_with_the_declared_colour_space() {
        use gamut_avif::ColorPrimaries;
        let encoder = AvifEncoder::lossy(80).with_primaries(ColorPrimaries::DisplayP3);
        let data = encode_gradient(encoder, BitDepth::Eight);
        let file = AvifFile::open(data).unwrap();
        assert_eq!(
            file.decode_primary().unwrap().color(),
            ColorDescription::DISPLAY_P3
        );
    }

    const PIXELS: u64 = (WIDTH * HEIGHT) as u64;

    #[test]
    fn caller_budget_holds_the_declared_size() {
        let data = encode_gradient(AvifEncoder::lossy(80), BitDepth::Eight);
        let decode = |limits| {
            AvifFile::open(data.clone())
                .unwrap()
                .with_limits(limits)
                .decode_primary()
        };
        let limits = DecodeLimits::new();
        assert!(decode(limits.with_max_pixels(PIXELS)).is_ok());
        for limits in [
            limits.with_max_pixels(PIXELS - 1),
            limits.with_max_width(WIDTH - 1),
            limits.with_max_height(HEIGHT - 1),
            limits.with_max_image_bytes(64),
        ] {
            let err = decode(limits).unwrap_err();
            assert!(matches!(err, RawError::LimitExceeded { .. }), "got: {err}");
        }
    }

    /// The container can understate the picture: the size in the AV1 sequence
    /// header is what the decoder allocates for, so it is held too.
    #[test]
    fn caller_budget_holds_the_coded_size_behind_a_lying_container() {
        let data = encode_gradient(AvifEncoder::lossy(80), BitDepth::Eight);
        let lying = edit_properties(&data, |kind| {
            if let PropertyKind::ImageSpatialExtents { width, height } = kind {
                (*width, *height) = (1, 1);
            }
        });
        let file = AvifFile::open(lying).unwrap();
        let id = file.image.primary_item().id();
        let err = present(decode_item_with(
            &file.image,
            id,
            &Registry::new(),
            DecodeLimits::new().with_max_pixels(PIXELS - 1),
        ))
        .unwrap_err();
        assert!(matches!(err, RawError::LimitExceeded { .. }), "got: {err}");
        assert!(err.to_string().contains("AV1"), "got: {err}");
    }

    #[test]
    fn unsupported_feature_is_not_reported_as_a_malformed_file() {
        // Identity matrix coefficients need 4:4:4 chroma; this stream is 4:2:0.
        let data = encode_gradient(AvifEncoder::lossy(80), BitDepth::Eight);
        let unsupported = edit_properties(&data, |kind| {
            if let PropertyKind::Colour(ColourInformation::Nclx(cicp)) = kind {
                cicp.matrix_coefficients = 0;
            }
        });
        let file = AvifFile::open(unsupported).unwrap();
        let err = file.decode_primary().unwrap_err();
        assert!(matches!(err, RawError::Unsupported(_)), "got: {err}");
        assert!(err.is_unsupported());
    }

    const DEPTHS: [BitDepth; 3] = [BitDepth::Eight, BitDepth::Ten, BitDepth::Twelve];

    #[test]
    fn software_decodes_lossless_444_exactly_at_every_depth() {
        for depth in DEPTHS {
            let data = encode_gradient(AvifEncoder::lossless(), depth);
            assert_coded_as(&data, depth, ChromaSubsampling::Cs444);
            let decoded = decode_in_software(&data);
            assert_eq!((decoded.width(), decoded.height()), (WIDTH, HEIGHT));

            // The encoder keeps the top `depth` bits; the decoder rescales
            // them to the full 16-bit range, rounding to nearest.
            let max = (1u32 << depth.bits()) - 1;
            let expected: Vec<u16> = gradient()
                .iter()
                .map(|&sample| u32::from(sample >> (16 - depth.bits())))
                .map(|code| ((code * 65535 + max / 2) / max) as u16)
                .collect();
            assert_eq!(decoded.data(), expected, "{}-bit 4:4:4", depth.bits());
        }
    }

    #[test]
    fn software_decodes_lossy_ycbcr_at_every_depth_and_layout() {
        for depth in DEPTHS {
            for chroma in [ChromaSubsampling::Cs420, ChromaSubsampling::Cs444] {
                let data = encode_gradient(AvifEncoder::lossy(100).with_chroma(chroma), depth);
                assert_coded_as(&data, depth, chroma);
                let decoded = decode_in_software(&data);
                assert_eq!((decoded.width(), decoded.height()), (WIDTH, HEIGHT));
                let worst = decoded
                    .data()
                    .iter()
                    .zip(gradient())
                    .map(|(&got, want)| got.abs_diff(want))
                    .max()
                    .unwrap();
                // 3% of full scale: 4:2:0 averages chroma across the ramps.
                assert!(
                    worst <= 2_000,
                    "{}-bit {chroma:?}: worst error {worst}",
                    depth.bits()
                );
            }
        }
    }

    /// An ICC profile states neither the YCbCr matrix nor the range, so both come
    /// from the AV1 sequence header when there is no `nclx` box.
    #[test]
    fn image_with_only_an_icc_profile_decodes_with_the_colour_of_its_codestream() {
        use gamut_avif::{ColorRange, MatrixCoefficients};
        let icc = b"unclassifiable".to_vec();
        for (matrix, range) in [
            (MatrixCoefficients::Bt709, ColorRange::Limited),
            (MatrixCoefficients::Bt709, ColorRange::Full),
            (MatrixCoefficients::Bt601, ColorRange::Limited),
        ] {
            let encoder = AvifEncoder::lossy(100)
                .with_matrix(matrix)
                .with_range(range);
            let data = encode_gradient(encoder, BitDepth::Eight);
            let expected = decode_in_software(&data);
            let primary = IsoBmffImage::parse(&data).unwrap().primary_item_id;
            for colr in [
                ColourInformation::UnrestrictedIcc(icc.clone()),
                ColourInformation::RestrictedIcc(icc.clone()),
            ] {
                let icc_only = with_colr(&data, primary, vec![colr]);
                assert_eq!(decode_in_software(&icc_only).data(), expected.data());

                let file = AvifFile::open(icc_only).unwrap();
                assert_eq!(file.metadata().icc_profile.as_deref(), Some(&icc[..]));
                assert_eq!(
                    file.decode_primary().unwrap().color(),
                    ColorDescription::UNSPECIFIED
                );
            }
        }
    }

    #[test]
    fn alpha_is_dropped_from_the_primary_and_decodable_on_its_own() {
        let rgba: Vec<u8> = (0..16u8)
            .flat_map(|i| [i * 3, 200 - i, i, i * 16])
            .collect();
        let dimensions = Dimensions::new(4, 4).unwrap();
        let data = AvifEncoder::lossless()
            .encode_to_vec(ImageRef::<Rgba8>::new(&rgba, dimensions).unwrap())
            .expect("encode AVIF");
        let file = AvifFile::open(data).expect("open AVIF");
        let widen = |sample: u8| u16::from(sample) * 257;

        let colour: Vec<u16> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[r, g, b, _]| [widen(r), widen(g), widen(b)])
            .collect();
        assert_eq!(file.decode_primary().unwrap().data(), colour);

        let [aux] = file.aux_images() else {
            panic!("one auxiliary image, got {:?}", file.aux_images());
        };
        assert_eq!(aux.kind, AvifAuxKind::Alpha);
        let alpha: Vec<u16> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|&[.., a]| [widen(a); 3])
            .collect();
        assert_eq!(file.decode_aux(aux).unwrap().data(), alpha);
    }

    // ── hardware adapter (compiled with the `hw` feature; exercised with a
    //    synthetic in-process decoder so #29's real backend plugs into an
    //    already-tested path) ─────────────────────────────────────────────────

    #[cfg(feature = "hw")]
    mod hw_adapter {
        use super::super::hw::{self, av1c_bytes, hw_frame_to_decoded};
        use super::*;
        use gamut_color::{ColorRange, bt601_ycbcr_to_rgb};
        use rawshift_hwdec::{
            CodecConfig, DecodedFrame as HwFrame, HwDecodeError, HwStillDecoder, PixelFormat,
            Plane, StillDecodeRequest,
        };

        #[test]
        fn av1c_round_trips_through_the_serializer() {
            // Header-only records: 8-bit 4:2:0 and monochrome.
            for raw in [av1c_420(), av1c_mono()] {
                let original = Av1Config::parse(&raw).unwrap();
                assert_eq!(av1c_bytes(&original), raw);
            }

            // Distinct, non-zero values in every field the writer packs: a
            // 4:2:2 12-bit professional-profile record with a presentation
            // delay and configOBUs (one empty temporal delimiter), so a
            // swapped shift or mask breaks the round trip.
            let raw = vec![
                0xFF, // marker 1, version... (0x7f) — not version 1!
            ];
            assert!(Av1Config::parse(&raw).is_err());
            let raw = vec![
                0x81,        // marker + version 1
                0b0101_0011, // profile 2, level 0x13
                0b1110_1000, // tier 1, hbd, 12-bit, colour, subsampling (1,0) = 4:2:2
                0x10 | 0x07, // presentation delay present, minus_one = 7
                0x12,
                0x00, // configOBUs: temporal delimiter with size 0
            ];
            let original = Av1Config::parse(&raw).unwrap();
            assert_eq!(original.bit_depth(), 12);
            assert_eq!(original.chroma_subsampling(), ChromaSubsampling::Cs422);
            let bytes = av1c_bytes(&original);
            assert_eq!(Av1Config::parse(&bytes).unwrap(), original);
        }

        fn hw_frame_nv12(width: u32, height: u32, y: u8, cb: u8, cr: u8) -> HwFrame {
            let (cw, ch) = (width.div_ceil(2) as usize, height.div_ceil(2) as usize);
            let mut cbcr = Vec::with_capacity(cw * ch * 2);
            for _ in 0..cw * ch {
                cbcr.extend_from_slice(&[cb, cr]);
            }
            HwFrame::new(
                PixelFormat::Nv12,
                width,
                height,
                8,
                gamut_color::ColorRange::Limited,
                vec![
                    Plane {
                        data: vec![y; (width * height) as usize],
                        stride: width as usize,
                    },
                    Plane {
                        data: cbcr,
                        stride: cw * 2,
                    },
                ],
            )
            .expect("valid NV12 frame")
        }

        #[test]
        fn nv12_and_i420_lift_to_the_same_planar_frame() {
            let nv12 = hw_frame_nv12(2, 2, 81, 90, 240);
            let frame = hw_frame_to_decoded(&nv12, ChromaSubsampling::Cs420).unwrap();
            assert_eq!(frame.y(), &[81u16; 4]);
            assert_eq!(frame.cb(), &[90]);
            assert_eq!(frame.cr(), &[240]);

            let i420 = HwFrame::new(
                PixelFormat::I420,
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
                        data: vec![90],
                        stride: 1,
                    },
                    Plane {
                        data: vec![240],
                        stride: 1,
                    },
                ],
            )
            .unwrap();
            assert_eq!(
                hw_frame_to_decoded(&i420, ChromaSubsampling::Cs420).unwrap(),
                frame
            );

            // A monochrome coded stream (alpha/depth) drops the surface's
            // neutral chroma planes.
            let mono = hw_frame_to_decoded(&nv12, ChromaSubsampling::Cs400).unwrap();
            assert_eq!(mono.chroma(), ChromaSubsampling::Cs400);
            assert_eq!(mono.y(), &[81u16; 4]);
            assert!(mono.cb().is_empty() && mono.cr().is_empty());

            // A 4:4:4 coded stream cannot be carried by a 4:2:0 surface.
            assert!(hw_frame_to_decoded(&nv12, ChromaSubsampling::Cs444).is_err());

            // Nor is a 4:2:2 surface what a 4:2:0 stream decodes to.
            let plane = || Plane {
                data: vec![0; 8],
                stride: 4,
            };
            let p210 = HwFrame::new(
                PixelFormat::P210,
                2,
                2,
                10,
                ColorRange::Limited,
                vec![plane(), plane()],
            )
            .unwrap();
            assert!(hw_frame_to_decoded(&p210, ChromaSubsampling::Cs420).is_err());
        }

        #[test]
        fn p010_lifts_with_correct_bit_positions() {
            // 10-bit value 612: P010 stores it << 6.
            let value: u16 = 612;
            let word = (value << 6).to_le_bytes();
            let p010 = HwFrame::new(
                PixelFormat::P010,
                2,
                1,
                10,
                ColorRange::Limited,
                vec![
                    Plane {
                        data: [word, word].concat(),
                        stride: 4,
                    },
                    Plane {
                        data: [word, word].concat(), // one CbCr pair
                        stride: 4,
                    },
                ],
            )
            .unwrap();
            let frame = hw_frame_to_decoded(&p010, ChromaSubsampling::Cs420).unwrap();
            assert_eq!(frame.y(), &[value, value]);
            assert_eq!((frame.cb(), frame.cr()), (&[value][..], &[value][..]));
            assert_eq!(frame.bit_depth(), 10);
        }

        /// A synthetic in-process "hardware" decoder: asserts the request the
        /// adapter lowers (av1C config variant round-tripping the record,
        /// payload passthrough) and returns a fixed NV12 frame per coded
        /// chroma — exactly the seam the VAAPI backend occupies.
        struct FakeAv1Decoder {
            y: u8,
            cb: u8,
            cr: u8,
            alpha: u8,
        }

        impl HwStillDecoder for FakeAv1Decoder {
            fn decode_still(
                &mut self,
                request: &StillDecodeRequest<'_>,
            ) -> Result<HwFrame, HwDecodeError> {
                assert_eq!(request.codec(), rawshift_hwdec::HwCodec::Av1);
                let CodecConfig::Av1c(av1c) = request.config else {
                    panic!("adapter must lower to an av1C config");
                };
                // The adapter hands the item payload through untouched (a raw
                // OBU stream) and the re-serialized av1C parses back.
                assert_eq!(request.payload, &still_payload()[..]);
                assert_eq!(request.bit_depth, 8);
                let config = Av1Config::parse(av1c).expect("valid av1C");
                if config.monochrome {
                    assert_eq!(request.chroma, ChromaSubsampling::Cs400);
                    // Alpha plane: hardware still hands back a 4:2:0 surface
                    // with neutral chroma.
                    Ok(hw_frame_nv12(2, 2, self.alpha, 128, 128))
                } else {
                    assert_eq!(request.chroma, ChromaSubsampling::Cs420);
                    Ok(hw_frame_nv12(2, 2, self.y, self.cb, self.cr))
                }
            }
        }

        #[test]
        fn accepted_streams_decode_through_the_hardware() {
            let (y, cb, cr, alpha) = (81u8, 90u8, 240u8, 0x40u8);
            let file = AvifFile::open(synthetic_avif()).unwrap();
            let decoder = Box::new(FakeAv1Decoder { y, cb, cr, alpha });
            let rgb = hw::decode_item(&file.image, 1, decoder, DecodeLimits::new())
                .expect("decode through the adapter");

            // As the synthetic container's `colr` says.
            let (r, g, b) = bt601_ycbcr_to_rgb(y, cb, cr, ColorRange::Limited);
            let expected = [r, g, b].map(|sample| u16::from(sample) * 257);
            assert_eq!((rgb.width(), rgb.height()), (2, 2));
            for &px in rgb.data().as_chunks::<3>().0 {
                assert_eq!(px, expected);
            }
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
                    Ok(hw_frame_nv12(2, 2, 81, 90, 240))
                }
            }
            let file = AvifFile::open(synthetic_avif()).unwrap();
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

        fn decode_with(data: &[u8], decoder: Failing) -> RawResult<RgbImage> {
            let file = AvifFile::open(data.to_vec()).unwrap();
            let id = file.image.primary_item().id();
            hw::decode_item(&file.image, id, Box::new(decoder), DecodeLimits::new())
        }

        /// A decoder that takes the stream and then fails owns the error: it
        /// reaches the caller, and software does not quietly take over.
        #[test]
        fn accepted_then_failed_decode_is_the_callers_error() {
            let data = encode_gradient(AvifEncoder::lossy(80), BitDepth::Eight);
            assert_coded_as(&data, BitDepth::Eight, ChromaSubsampling::Cs420);
            let failing = Failing(|codec| HwDecodeError::Decode {
                codec,
                message: "driver rejected the session".to_string(),
            });
            let err = decode_with(&data, failing).unwrap_err();
            assert!(matches!(err, RawError::Format(_)), "got: {err}");
            assert!(
                err.to_string().contains("driver rejected the session"),
                "the backend's message must survive: {err}"
            );
        }

        /// A container can understate the coded size, which only the backend
        /// then sees. Its refusal is the caller's error, not a reason to decode
        /// the item in software.
        #[test]
        fn coded_size_past_the_budget_is_a_refused_budget() {
            let data = encode_gradient(AvifEncoder::lossy(80), BitDepth::Eight);
            let refusing = Failing(|codec| HwDecodeError::LimitExceeded {
                codec,
                reason: "the 4000x3000 picture is too large".to_string(),
            });
            let err = decode_with(&data, refusing).unwrap_err();
            assert!(
                matches!(&err, RawError::LimitExceeded { reason, .. } if reason.contains("4000x3000")),
                "got: {err}"
            );
            assert!(!err.is_unsupported());
        }

        #[test]
        fn unavailable_hardware_falls_back_to_software() {
            let data = encode_gradient(AvifEncoder::lossy(80), BitDepth::Ten);
            let unavailable = Failing(|codec| HwDecodeError::Unavailable {
                codec,
                reason: "the driver lacks AV1 Profile 0 at VLD".to_string(),
            });
            assert_eq!(
                decode_with(&data, unavailable).unwrap().data(),
                decode_in_software(&data).data()
            );
        }

        /// 4:4:4 and 12-bit streams never reach the hardware.
        #[test]
        fn streams_outside_profile_0_go_straight_to_software() {
            let lossy = |chroma| AvifEncoder::lossy(80).with_chroma(chroma);
            for (encoder, depth) in [
                (lossy(ChromaSubsampling::Cs444), BitDepth::Eight),
                (lossy(ChromaSubsampling::Cs420), BitDepth::Twelve),
            ] {
                let data = encode_gradient(encoder, depth);
                let unreachable = Failing(|_| panic!("the stream must be declined"));
                assert_eq!(
                    decode_with(&data, unreachable).unwrap().data(),
                    decode_in_software(&data).data()
                );
            }
        }
    }
}
