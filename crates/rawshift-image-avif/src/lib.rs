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
        use rawshift_image_metadata::{
            exif::ExifBuilder, icc::IccProfile, xmp::append_xmp_to_avif,
        };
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
        let mut output = Vec::new();
        gamut_avif::AvifEncoder::lossless()
            .with_icc_profile(IccProfile::srgb().as_bytes())
            .encode_image(image, &mut output)
            .map_err(error)?;
        if let Ok(with_exif) = ExifBuilder::new(metadata).append_to_avif(output.clone()) {
            output = with_exif;
        }
        if let Some(xmp) = metadata.xmp.as_deref()
            && let Ok(with_xmp) = append_xmp_to_avif(xmp, output.clone())
        {
            output = with_xmp;
        }
        writer.write_all(&output)?;
        Ok(())
    }
}

#[cfg(all(test, feature = "encode", feature = "decode"))]
mod tests {
    use super::{Avif, AvifDecodeConfig};
    use rawshift_image_core::{ImageDecoder, ImageEncoder, ImageMetadata, RgbImage};

    #[test]
    fn encoded_file_decodes_exactly_and_keeps_its_icc_profile() {
        let samples: Vec<u16> = (0..8 * 8 * 3u16).map(|v| v * 257).collect();
        let image = RgbImage::new(8, 8, samples.clone()).unwrap();
        let mut bytes = Vec::new();
        Avif::encode_to_writer(&image, &ImageMetadata::default(), &(), &mut bytes).unwrap();

        assert_eq!(
            Avif::decode(&bytes, &AvifDecodeConfig::default())
                .unwrap()
                .data(),
            samples
        );
        let metadata = super::AvifFile::open(bytes).unwrap().metadata();
        assert!(metadata.icc_profile.is_some());
    }
}
