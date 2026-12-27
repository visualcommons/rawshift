//! Conversion of gamut's unified [`gamut_metadata::Metadata`] model into
//! rawshift's [`ImageMetadata`].
//!
//! [`from_gamut`] fills the typed EXIF fields, mirrors every EXIF tag into
//! `extra`, and stores the XMP and ICC carriers as blobs.

use crate::exif::ExifParser;
use gamut_exif::ExifWriter;
use gamut_metadata::Metadata;
use rawshift_core::metadata::ImageMetadata;

/// Map a gamut [`Metadata`] model onto an [`ImageMetadata`].
///
/// The EXIF model is converted with the same tag mapping the decode-side
/// parser uses (typed fields plus the generic `extra` mirror, and the
/// re-serialized blob in `exif_raw`); XMP and ICC are serialized back into
/// their blob fields.
pub fn from_gamut(metadata: &Metadata) -> ImageMetadata {
    let mut md = match &metadata.exif {
        Some(exif) => ExifParser::parse_metadata(exif),
        None => ImageMetadata::default(),
    };

    if let Some(exif) = &metadata.exif {
        // A bare TIFF stream, matching what decode paths store in `exif_raw`.
        md.exif_raw = ExifWriter::new().with_marker(false).write(exif).ok();
    }
    if let Some(xmp) = &metadata.xmp {
        md.xmp = Some(xmp.to_bytes());
    }
    if let Some(icc) = &metadata.icc {
        md.icc_profile = icc.to_bytes().ok();
    }

    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamut_exif::{ByteOrder, Exif, ExifTag, Value};

    #[test]
    fn every_carrier_is_mapped() {
        let mut exif = Exif::new(ByteOrder::LittleEndian);
        exif.set_tag(ExifTag::Make, Value::Ascii("SONY".into()));
        let icc = crate::icc::IccProfile::srgb();
        let model = Metadata::from_carriers(
            Some(exif),
            Some(gamut_xmp::XmpMeta::new()),
            Some(gamut_icc::IccProfile::parse(icc.as_bytes()).unwrap()),
        );

        let md = from_gamut(&model);
        assert_eq!(md.camera.make, "SONY");
        let raw = md.exif_raw.expect("exif_raw must carry the blob");
        assert_eq!(ExifParser::parse_exif_blob(&raw).camera.make, "SONY");
        assert!(md.xmp.is_some());
        assert_eq!(md.icc_profile.as_deref(), Some(icc.as_bytes()));
    }

    #[test]
    fn an_empty_model_gives_empty_metadata() {
        let model = Metadata::from_carriers(None, None, None);
        assert_eq!(from_gamut(&model), ImageMetadata::default());
    }
}
