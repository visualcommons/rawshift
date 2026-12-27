//! AVIF format support.
#![forbid(unsafe_code)]

#[cfg(feature = "decode")]
mod decoder;
#[cfg(feature = "decode")]
pub use decoder::*;

use gamut_core::DecodeLimits;

/// Decode configuration for the AVIF decoder.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(default)
)]
pub struct AvifDecodeConfig {
    /// The budget each coded picture and the assembled image must fit: 32768
    /// pixels per side and 2^28 pixels by default, with no byte budget.
    ///
    /// The size the container declares and the size the codestream itself
    /// declares are both checked, before memory is reserved for the picture.
    pub limits: DecodeLimits,
}

/// AVIF format marker.
pub struct Avif;

impl rawshift_image_core::FormatSniffer for Avif {
    const FORMAT: rawshift_image_core::FormatId = rawshift_image_core::FormatId::Avif;
    /// `mif1` says only that a file is HEIF. Its compatible brands name the codec,
    /// and a `mif1` file is taken for AVIF unless they name HEVC and not AV1.
    fn matches(data: &[u8]) -> bool {
        if data.len() < 12 || &data[4..8] != b"ftyp" {
            return false;
        }
        match &data[8..12] {
            b"mif1" => {
                compatible_brands(data).any(is_avif_brand)
                    || !compatible_brands(data).any(is_heic_brand)
            }
            major => is_avif_brand(major),
        }
    }
}

fn is_avif_brand(brand: &[u8]) -> bool {
    matches!(brand, b"avif" | b"avis")
}

/// The brands `rawshift-image-heic` accepts. The two lists must stay equal.
fn is_heic_brand(brand: &[u8]) -> bool {
    matches!(
        brand,
        b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx"
    )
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
impl rawshift_image_core::ImageDecoder for Avif {
    type Options = AvifDecodeConfig;
    type Output = rawshift_image_core::RgbImage;
    fn decode(data: &[u8], config: &Self::Options) -> rawshift_image_core::RawResult<Self::Output> {
        AvifFile::open(data.to_vec())?
            .with_limits(config.limits)
            .decode_primary()
    }
}

#[cfg(test)]
mod sniff_tests {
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
    fn matches_avif_major_brands() {
        assert!(Avif::matches(&ftyp(b"avif", &[b"mif1", b"heic"])));
        assert!(Avif::matches(&ftyp(b"avis", &[])));
        assert!(!Avif::matches(&ftyp(b"heix", &[b"mif1", b"avif"])));
    }

    #[test]
    fn mif1_is_avif_unless_only_hevc_is_named() {
        assert!(Avif::matches(&ftyp(b"mif1", &[b"miaf", b"avif"])));
        assert!(Avif::matches(&ftyp(b"mif1", &[b"heic", b"avif"])));
        assert!(Avif::matches(&ftyp(b"mif1", &[b"miaf"])));
        assert!(!Avif::matches(&ftyp(b"mif1", &[b"miaf", b"heic"])));
        assert!(!Avif::matches(&ftyp(b"mif1", &[b"heix", b"mif1"])));
    }

    #[test]
    fn brands_past_the_ftyp_box_or_the_data_are_not_read() {
        let mut data = ftyp(b"mif1", &[b"miaf"]);
        data.extend_from_slice(b"heic");
        assert!(Avif::matches(&data));

        let data = ftyp(b"mif1", &[b"miaf", b"heic"]);
        for len in 12..data.len() {
            assert!(Avif::matches(&data[..len]), "{len}");
        }
        assert!(!Avif::matches(&data[..11]));
    }
}
