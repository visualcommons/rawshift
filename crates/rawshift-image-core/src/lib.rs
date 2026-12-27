//! Shared still-image contracts for rawshift's per-format crates.
#![forbid(unsafe_code)]

pub mod color_resolve;
pub mod error;
#[cfg(feature = "hw-planes")]
#[doc(hidden)]
pub mod hw_planes;
mod rgb_image;

pub use color_resolve::{ContainerColor, resolve_color};
pub use error::{FormatError, ParseError, ProcessingError, RawError, RawResult};
pub use rawshift_core::*;
pub use rgb_image::RgbImage;

/// Stable identity for every image format known to rawshift.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum FormatId {
    Gif,
    Jpeg,
    Png,
    WebP,
    Jxl,
    Tiff,
    Avif,
    Heic,
    Svg,
    Apv,
    Ppm,
    Arw,
    Cr2,
    Cr3,
    Crw,
    Dng,
    Nef,
    Raf,
}

/// Header-level facts available without a full image decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageProbe {
    pub format: FormatId,
    pub dimensions: Dimensions,
    pub bit_depth: Option<u8>,
}

/// Compile-time capabilities for one known format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatCapabilities {
    pub format: FormatId,
    pub sniff: bool,
    pub probe: bool,
    pub metadata: bool,
    pub decode: bool,
    pub decoder: Option<CodecInfo>,
}

impl FormatCapabilities {
    pub fn unavailable(format: FormatId) -> Self {
        Self {
            format,
            sniff: false,
            probe: false,
            metadata: false,
            decode: false,
            decoder: None,
        }
    }
}

/// Cheap signature detection for one encoded format.
pub trait FormatSniffer {
    const FORMAT: FormatId;
    fn matches(data: &[u8]) -> bool;
}

/// Header probing for one encoded format.
pub trait FormatProber: FormatSniffer {
    fn probe(data: &[u8]) -> RawResult<ImageProbe>;
}

/// Embedded metadata extraction for one encoded format.
pub trait MetadataReader: FormatSniffer {
    fn read_metadata(data: &[u8]) -> RawResult<ImageMetadata>;
}

/// Pixel or sensor decode for one encoded format.
pub trait ImageDecoder: FormatSniffer {
    type Options: Default;
    type Output;

    fn decode(data: &[u8], options: &Self::Options) -> RawResult<Self::Output>;
}
