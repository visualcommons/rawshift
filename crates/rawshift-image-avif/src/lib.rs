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
    fn matches(data: &[u8]) -> bool {
        data.len() >= 12
            && &data[4..8] == b"ftyp"
            && matches!(&data[8..12], b"avif" | b"avis" | b"mif1")
    }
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

/// Declare on `encoder` the colour space of samples tagged `color`, given the ICC
/// profile in the image's metadata.
///
/// The `nclx` colour box is always written, because decoders need it to pick the
/// YCbCr matrix, so it must not contradict a profile beside it: next to one with
/// no CICP expression it says "unspecified". Without a source profile, a tag other
/// than sRGB is written as code points alone. `embed_icc` turns off the profiles
/// only.
#[cfg(feature = "encode")]
#[must_use]
pub fn with_color(
    encoder: gamut_avif::AvifEncoder,
    color: rawshift_image_core::ColorDescription,
    icc: Option<&[u8]>,
    embed_icc: bool,
) -> gamut_avif::AvifEncoder {
    use rawshift_image_core::{ColorDescription, DeclaredColor};

    let srgb = rawshift_image_metadata::icc::IccProfile::srgb();
    let (code_points, profile) = match rawshift_image_core::declare_color(color, icc) {
        DeclaredColor::Srgb => (ColorDescription::SRGB, Some(srgb.as_bytes())),
        DeclaredColor::Profile(profile) => (color, Some(profile)),
        DeclaredColor::CodePoints(color) => (color, None),
    };
    let encoder = encoder
        .with_primaries(code_points.primaries)
        .with_transfer(code_points.transfer);
    match profile.filter(|_| embed_icc) {
        Some(profile) => encoder.with_icc_profile(profile),
        None => encoder,
    }
}

#[cfg(feature = "encode")]
impl rawshift_image_core::ImageEncoder for Avif {
    type Options = ();
    type Input = rawshift_image_core::RgbImage;
    fn encode_to_writer<W: std::io::Write>(
        input: &Self::Input,
        metadata: &rawshift_image_core::ImageMetadata,
        _: &Self::Options,
        mut writer: W,
    ) -> rawshift_image_core::RawResult<()> {
        use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8};
        use rawshift_image_metadata::{exif::ExifBuilder, xmp};
        let error = |error: gamut_core::Error| {
            rawshift_image_core::RawError::Encode(rawshift_image_core::EncodeError::Encoding {
                format: "AVIF",
                message: error.to_string(),
            })
        };
        let dimensions = Dimensions::new(input.width(), input.height()).map_err(error)?;
        let samples: Vec<u8> = input
            .data()
            .iter()
            .map(|value| (value >> 8) as u8)
            .collect();
        let image = ImageRef::<Rgb8>::new(&samples, dimensions).map_err(error)?;
        let mut encoder = with_color(
            gamut_avif::AvifEncoder::lossless(),
            input.color(),
            metadata.icc_profile.as_deref(),
            true,
        );
        if let Ok(exif) = ExifBuilder::new(metadata).build_bytes() {
            encoder = encoder.with_exif(&exif);
        }
        if let Some(packet) = metadata.xmp.as_deref()
            && xmp::validate(packet).is_ok()
        {
            encoder = encoder.with_xmp(packet);
        }
        let mut output = Vec::new();
        encoder.encode_image(image, &mut output).map_err(error)?;
        writer.write_all(&output)?;
        Ok(())
    }
}

#[cfg(all(test, feature = "encode", feature = "decode"))]
mod tests {
    use super::{Avif, AvifDecodeConfig};
    use rawshift_image_core::{ImageDecoder, ImageEncoder, ImageMetadata, RgbImage};

    #[test]
    fn encoded_file_decodes_exactly_and_keeps_its_metadata() {
        let samples: Vec<u16> = (0..8 * 8 * 3u16).map(|v| v * 257).collect();
        let image = RgbImage::new(8, 8, samples.clone()).unwrap();
        let xmp = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
            <rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/>\
            </x:xmpmeta>";
        let mut written = ImageMetadata {
            xmp: Some(xmp.to_vec()),
            ..ImageMetadata::default()
        };
        written.camera.make = "RawshiftTest".to_owned();
        let mut bytes = Vec::new();
        Avif::encode_to_writer(&image, &written, &(), &mut bytes).unwrap();

        assert_eq!(
            Avif::decode(&bytes, &AvifDecodeConfig::default())
                .unwrap()
                .data(),
            samples
        );
        let metadata = super::AvifFile::open(bytes).unwrap().metadata();
        assert!(metadata.icc_profile.is_some());
        assert_eq!(metadata.camera.make, "RawshiftTest");
        assert_eq!(metadata.xmp, written.xmp);
    }
}
