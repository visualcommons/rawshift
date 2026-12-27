//! JPEG XL format support.
#![forbid(unsafe_code)]

#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct JxlDecodeConfig {}

pub struct Jxl;

impl rawshift_image_core::FormatSniffer for Jxl {
    const FORMAT: rawshift_image_core::FormatId = rawshift_image_core::FormatId::Jxl;
    fn matches(data: &[u8]) -> bool {
        data.starts_with(&[0xff, 0x0a]) || (data.len() >= 8 && &data[4..8] == b"JXL ")
    }
}

#[cfg(feature = "decode")]
impl rawshift_image_core::ImageDecoder for Jxl {
    type Options = JxlDecodeConfig;
    type Output = rawshift_image_core::RgbImage;
    fn decode(data: &[u8], _: &Self::Options) -> rawshift_image_core::RawResult<Self::Output> {
        use gamut_core::convert::{AlphaPolicy, ConvertPolicy};
        use gamut_core::{DecodeImage, ImageBuf, Rgb16};
        let decoded: ImageBuf<Rgb16> = gamut_jxl::JxlDecoder::new()
            // RGB output: an alpha channel is dropped, never refused.
            .with_convert_policy(ConvertPolicy::lossless().with_alpha(AlphaPolicy::Drop))
            .decode_image(data)
            .map_err(|error| {
                rawshift_image_core::RawError::Format(
                    rawshift_image_core::FormatError::ImageDecode {
                        format: "JXL",
                        message: error.to_string(),
                    },
                )
            })?;
        let dims = decoded.dimensions();
        rawshift_image_core::RgbImage::with_color(
            dims.width(),
            dims.height(),
            decoded.into_samples(),
            probe_color(data),
        )
    }
}

/// The colour space of the samples a JPEG XL stream decodes to.
///
/// - A stream with a structured colour encoding, such as sRGB, Display P3, or PQ,
///   decodes to that space, whether it is lossless or lossy. Most lossy files are
///   of this kind, because libjxl replaces a profile that a structured encoding
///   expresses, such as an sRGB one.
/// - A lossless stream with an ICC profile has the space the profile describes.
/// - An XYB (lossy) stream with a profile is sRGB: the decoder renders it to sRGB,
///   and the profile describes the image before it was encoded.
///
/// A space that [`ColorDescription`](rawshift_image_core::ColorDescription) cannot
/// hold is [`UNSPECIFIED`](rawshift_image_core::ColorDescription::UNSPECIFIED).
/// CICP code points cannot express some, such as custom primaries or a pure gamma.
/// Others have code points that `ColorDescription` does not model: the DCI-P3
/// primaries with the DCI white (11), and the DCI transfer (17).
///
/// Reads the image headers; no pixels are decoded. Headers that cannot be read
/// give `UNSPECIFIED` too.
#[cfg(feature = "decode")]
#[must_use]
pub fn probe_color(data: &[u8]) -> rawshift_image_core::ColorDescription {
    use gamut_jxl::JxlColorEncoding;
    use rawshift_image_core::{ColorDescription, ContainerColor, resolve_color};

    let decoder = gamut_jxl::JxlDecoder::new();
    let Ok(info) = decoder.info(data) else {
        return ColorDescription::UNSPECIFIED;
    };
    match info.color_encoding {
        JxlColorEncoding::Cicp(cicp) => resolve_color(ContainerColor {
            cicp: Some(rgb_code_points(
                cicp.color_primaries,
                cicp.transfer_characteristics,
            )),
            icc: None,
        }),
        JxlColorEncoding::Icc if !info.uses_original_profile => ColorDescription::SRGB,
        JxlColorEncoding::Icc => match decoder.embedded_icc_profile(data) {
            Ok(Some(icc)) => resolve_color(ContainerColor {
                cicp: None,
                icc: Some(&icc),
            }),
            _ => ColorDescription::UNSPECIFIED,
        },
        _ => ColorDescription::UNSPECIFIED,
    }
}

/// The code points of the RGB samples that a structured encoding decodes to.
///
/// A grayscale encoding names no primaries, only a D65 white. Its samples are
/// expanded to equal red, green, and blue, which are the same colour on any
/// primaries with that white. They get those the transfer is defined with:
/// BT.2020 for PQ and HLG, and BT.709, which are sRGB's, for the others.
#[cfg(feature = "decode")]
fn rgb_code_points(primaries: u16, transfer: u16) -> (u16, u16) {
    match (primaries, transfer) {
        (2, 16 | 18) => (9, transfer),
        (2, _) => (1, transfer),
        named => named,
    }
}

/// The ICC profile that describes the samples a JPEG XL stream decodes to.
///
/// `None` for an XYB (lossy) stream, whose profile does not describe them (see
/// [`probe_color`]), and for a stream without a profile or with unreadable headers.
#[cfg(feature = "decode")]
#[must_use]
pub fn read_icc_profile(data: &[u8]) -> Option<Vec<u8>> {
    let decoder = gamut_jxl::JxlDecoder::new();
    let icc = decoder.embedded_icc_profile(data).ok()??;
    let info = decoder.info(data).ok()?;
    info.uses_original_profile.then_some(icc)
}

#[cfg(all(test, feature = "decode"))]
mod tests {
    use super::*;

    /// A 2x1 lossless 16-bit RGBA file written by libjxl, with alpha 32768 and 1.
    #[rustfmt::skip]
    const RGBA_JXL: [u8; 95] = [
        0x00, 0x00, 0x00, 0x0c, 0x4a, 0x58, 0x4c, 0x20, 0x0d, 0x0a, 0x87, 0x0a,
        0x00, 0x00, 0x00, 0x14, 0x66, 0x74, 0x79, 0x70, 0x6a, 0x78, 0x6c, 0x20,
        0x00, 0x00, 0x00, 0x00, 0x6a, 0x78, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x09,
        0x6a, 0x78, 0x6c, 0x6c, 0x0a, 0x00, 0x00, 0x00, 0x36, 0x6a, 0x78, 0x6c,
        0x63, 0xff, 0x0a, 0x00, 0x70, 0xfc, 0x08, 0x7e, 0x80, 0x04, 0x08, 0x00,
        0x10, 0x00, 0x7c, 0x00, 0x4b, 0x18, 0x8b, 0x15, 0x42, 0x0a, 0xd8, 0xb8,
        0x1f, 0x80, 0x77, 0x17, 0x10, 0x01, 0x40, 0xf8, 0xff, 0x03, 0x40, 0x42,
        0xff, 0xff, 0x93, 0xd1, 0x03, 0x00, 0xed, 0xff, 0xfb, 0xff, 0xc3,
    ];

    #[test]
    fn decode_drops_an_alpha_channel() {
        use rawshift_image_core::ImageDecoder;

        let decoded = Jxl::decode(&RGBA_JXL, &JxlDecodeConfig::default()).expect("decode JXL");
        assert_eq!((decoded.width(), decoded.height()), (2, 1));
        assert_eq!(decoded.data(), [65535, 0, 4096, 0, 65535, 257]);
    }

    #[test]
    fn a_structured_srgb_encoding_is_srgb_and_unreadable_headers_are_unspecified() {
        use rawshift_image_core::ColorDescription;

        assert_eq!(probe_color(&RGBA_JXL), ColorDescription::SRGB);
        assert_eq!(probe_color(&RGBA_JXL[..53]), ColorDescription::UNSPECIFIED);
        assert_eq!(probe_color(b""), ColorDescription::UNSPECIFIED);
    }

    #[test]
    fn grayscale_encodings_get_the_primaries_of_their_transfer() {
        for (transfer, primaries) in [(1, 1), (8, 1), (13, 1), (16, 9), (18, 9)] {
            assert_eq!(rgb_code_points(2, transfer), (primaries, transfer));
        }
        assert_eq!(rgb_code_points(12, 16), (12, 16));
    }
}
