//! HEIC and HEIF format support.
#![forbid(unsafe_code)]

#[cfg(feature = "decode")]
mod decoder;
#[cfg(feature = "decode")]
pub use decoder::*;

use gamut_core::DecodeLimits;

/// Decode configuration for the HEIC decoder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct HeicDecodeConfig {
    /// The budget each coded picture and the assembled image must fit: 32768
    /// pixels per side and 2^28 pixels by default, with no byte budget.
    ///
    /// The size the container declares and the size the codestream itself
    /// declares are both checked, before memory is reserved for the picture.
    pub limits: DecodeLimits,
}

/// HEIC/HEIF format marker.
pub struct Heic;

impl rawshift_image_core::FormatSniffer for Heic {
    const FORMAT: rawshift_image_core::FormatId = rawshift_image_core::FormatId::Heic;
    fn matches(data: &[u8]) -> bool {
        data.len() >= 12
            && &data[4..8] == b"ftyp"
            && matches!(&data[8..12], b"heic" | b"heis" | b"hevc" | b"hevx")
    }
}

#[cfg(feature = "decode")]
impl rawshift_image_core::ImageDecoder for Heic {
    type Options = HeicDecodeConfig;
    type Output = rawshift_image_core::RgbImage;
    fn decode(data: &[u8], config: &Self::Options) -> rawshift_image_core::RawResult<Self::Output> {
        HeicFile::open(data.to_vec())?
            .with_limits(config.limits)
            .decode_primary()
    }
}
