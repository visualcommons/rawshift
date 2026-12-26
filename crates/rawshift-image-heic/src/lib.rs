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
    /// `mif1` says only that a file is HEIF. Its compatible brands name the codec,
    /// and a `mif1` file is taken for HEIC when they name HEVC and not AV1.
    fn matches(data: &[u8]) -> bool {
        if data.len() < 12 || &data[4..8] != b"ftyp" {
            return false;
        }
        match &data[8..12] {
            b"mif1" => {
                compatible_brands(data).any(is_heic_brand)
                    && !compatible_brands(data).any(is_avif_brand)
            }
            major => is_heic_brand(major),
        }
    }
}

/// HEVC images, then HEVC image sequences. `rawshift-image-avif` repeats this list
/// to leave such files to this crate. The two lists must stay equal.
fn is_heic_brand(brand: &[u8]) -> bool {
    matches!(
        brand,
        b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx"
    )
}

fn is_avif_brand(brand: &[u8]) -> bool {
    matches!(brand, b"avif" | b"avis")
}

/// The compatible brands of the `ftyp` box that `data` starts with, as far as
/// `data` reaches.
fn compatible_brands(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let size = data
        .first_chunk()
        .map_or(0, |size| u32::from_be_bytes(*size) as usize);
    data.get(16..size.min(data.len()))
        .unwrap_or_default()
        .as_chunks::<4>()
        .0
        .iter()
        .map(<[u8; 4]>::as_slice)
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

#[cfg(test)]
mod tests {
    use super::*;
    use rawshift_image_core::FormatSniffer;

    fn ftyp(major: &[u8; 4], compatible: &[&[u8; 4]]) -> Vec<u8> {
        let size = 16 + 4 * compatible.len() as u32;
        let mut data = size.to_be_bytes().to_vec();
        data.extend_from_slice(b"ftyp");
        data.extend_from_slice(major);
        data.extend_from_slice(&[0; 4]);
        for brand in compatible {
            data.extend_from_slice(*brand);
        }
        data
    }

    #[test]
    fn matches_heic_major_brands() {
        for major in [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"] {
            assert!(Heic::matches(&ftyp(major, &[b"mif1"])), "{major:?}");
        }
        assert!(!Heic::matches(&ftyp(b"avif", &[b"mif1", b"heic"])));
        assert!(!Heic::matches(&ftyp(b"crx ", &[b"heic"])));
    }

    #[test]
    fn mif1_is_heic_when_only_hevc_is_named() {
        assert!(Heic::matches(&ftyp(b"mif1", &[b"heic", b"mif1"])));
        assert!(Heic::matches(&ftyp(b"mif1", &[b"mif1", b"miaf", b"heix"])));
        assert!(!Heic::matches(&ftyp(b"mif1", &[b"heic", b"avif"])));
        assert!(!Heic::matches(&ftyp(b"mif1", &[b"miaf"])));
    }

    #[test]
    fn brands_past_the_ftyp_box_or_the_data_are_not_read() {
        let mut data = ftyp(b"mif1", &[b"miaf"]);
        data.extend_from_slice(b"heic");
        assert!(!Heic::matches(&data));

        let data = ftyp(b"mif1", &[b"miaf", b"heic"]);
        for len in 0..data.len() {
            assert!(!Heic::matches(&data[..len]), "{len}");
        }
    }
}
