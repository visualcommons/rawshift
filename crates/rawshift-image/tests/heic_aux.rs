//! HEIC auxiliary-image and metadata integration tests.
//!
//! These exercise the `HeicFile` API on gamut-heic. Container parsing,
//! metadata extraction, and auxiliary-image enumeration are **backend-less**
//! — they must pass with no HEVC decoder at all. Pixel decode adapts to the
//! build and the machine: with a GPU or a system FFmpeg that decodes HEVC it
//! must really decode; without either it must report the matchable
//! `RawError::HwDecoderUnavailable`. The end-to-end assertions live in
//! `heic_hw_decode.rs` and `heic_libav_decode.rs`.
//!
//! Two fixture sources:
//! - A synthetic HEIF container (built with gamut-isobmff) that always runs.
//! - An on-disk HEIC in `test_data/standard/heic/` when present (e.g. a real
//!   camera file); skipped gracefully otherwise.

use rawshift_image::core::MetadataNamespace;
use rawshift_image::error::RawError;
use rawshift_image::formats::{HeicAuxKind, HeicFile, heic_decode_available};
use std::path::PathBuf;

// ── fixture sources ──────────────────────────────────────────────────────────

/// Locate an on-disk HEIC file to test against, or `None` to skip.
fn sample_heic() -> Option<Vec<u8>> {
    let fixture_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test_data/standard/heic");
    if let Ok(entries) = std::fs::read_dir(&fixture_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_heic = path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("heic") || s.eq_ignore_ascii_case("heif"))
                .unwrap_or(false);
            if is_heic && let Ok(data) = std::fs::read(&path) {
                return Some(data);
            }
        }
    }
    None
}

macro_rules! heic_or_skip {
    () => {
        match sample_heic() {
            Some(data) => data,
            None => {
                eprintln!("Skipping HEIC fixture test: no file in test_data/standard/heic");
                return;
            }
        }
    };
}

/// A made-up Live Photo identifier.
const IDENTIFIER: &str = "01234567-89AB-4CDE-8F01-23456789ABCD";

/// A synthetic HEIC container: an hvc1 primary with a thumbnail, depth /
/// gain-map / alpha auxiliaries, and EXIF + XMP metadata items. Pure
/// container bytes — decodable structure with no real HEVC codestream, which
/// is exactly what the backend-less paths consume.
fn synthetic_heic() -> Vec<u8> {
    use gamut_exif::{ByteOrder, Exif, ExifTag, ExifWriter, Value};
    use gamut_isobmff::{IsoBmffImage, Item, ItemReference, Property, PropertyKind};

    // Minimal valid hvcC: version 1, 4:2:0, 4-byte NAL length prefixes.
    let mut hvcc = vec![0u8; 23];
    hvcc[0] = 1;
    hvcc[16] = 0b0000_0001;
    hvcc[21] = 0b0000_0011;

    let coded = |id: u32, width: u32, height: u32| {
        Item::new(id, *b"hvc1")
            .with_properties(vec![
                Property::new(
                    true,
                    PropertyKind::CodecConfiguration {
                        kind: *b"hvcC",
                        data: hvcc.clone(),
                    },
                ),
                Property::new(false, PropertyKind::ImageSpatialExtents { width, height }),
            ])
            .with_payload(vec![0x00, 0x00, 0x00, 0x03, 0x26, 0x01, 0xDD])
    };

    let primary = coded(1, 8, 6);
    let mut thumb = coded(2, 4, 3);
    thumb.references.push(ItemReference::new(*b"thmb", vec![1]));
    let aux = |id: u32, urn: &str| {
        let mut item = coded(id, 8, 6);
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
    let alpha = aux(5, "urn:mpeg:mpegB:cicp:systems:auxiliary:alpha");

    // EXIF item: 4-byte exif_tiff_header_offset + a TIFF stream with Apple's MakerNote,
    // which has the Live Photo identifier alone.
    let note = [
        b"Apple iOS\0\0\x01MM\0\x01\0\x11\0\x02\0\0\0\x25\0\0\0\x20\0\0\0\0",
        IDENTIFIER.as_bytes(),
        b"\0",
    ]
    .concat();
    let mut exif = Exif::new(ByteOrder::BigEndian);
    exif.set_tag(ExifTag::MakerNote, Value::Undefined(note));
    let tiff = ExifWriter::new().with_marker(false).write(&exif).unwrap();
    let exif_payload = [&[0; 4][..], &tiff].concat();
    let exif = Item::new(6, *b"Exif")
        .with_references(vec![ItemReference::new(*b"cdsc", vec![1])])
        .with_payload(exif_payload);

    IsoBmffImage::new(
        *b"heic",
        vec![*b"heic", *b"mif1"],
        1,
        vec![primary, thumb, depth, gain, alpha, exif],
    )
    .to_bytes()
    .expect("write synthetic HEIC")
}

// ── backend-less paths: synthetic container (always runs) ───────────────────

#[test]
fn synthetic_heic_enumerates_aux_images_backend_less() {
    let file = HeicFile::open(synthetic_heic()).expect("open synthetic HEIC");
    let aux = file.aux_images();
    assert_eq!(aux.len(), 4, "thumbnail + depth + gain map + alpha");
    let count = |k: HeicAuxKind| aux.iter().filter(|a| a.kind == k).count();
    assert_eq!(count(HeicAuxKind::Thumbnail), 1);
    assert_eq!(count(HeicAuxKind::DepthMap), 1);
    assert_eq!(count(HeicAuxKind::GainMap), 1);
    assert_eq!(count(HeicAuxKind::Auxiliary), 1, "alpha lists as Auxiliary");

    let thumb = aux
        .iter()
        .find(|a| a.kind == HeicAuxKind::Thumbnail)
        .unwrap();
    assert_eq!((thumb.width, thumb.height), (4, 3));
}

#[test]
fn synthetic_heic_metadata_backend_less() {
    let file = HeicFile::open(synthetic_heic()).expect("open synthetic HEIC");
    let md = file.metadata();
    assert!(md.exif_raw.is_some(), "EXIF item must surface");
    assert_eq!(md.content_identifier.as_deref(), Some(IDENTIFIER));
    assert_eq!(
        md.get(MetadataNamespace::Heic, "width"),
        Some(&rawshift_image::core::MetadataValue::U64(8))
    );
    assert_eq!(
        md.get(MetadataNamespace::Heic, "height"),
        Some(&rawshift_image::core::MetadataValue::U64(6))
    );
    assert_eq!(
        md.get(MetadataNamespace::Heic, "has_alpha"),
        Some(&rawshift_image::core::MetadataValue::U64(1))
    );
    assert!(md.image.bit_depth >= 8, "bit depth must be populated");
}

/// Without a decoder, pixel decode reports `HwDecoderUnavailable` and says what
/// is missing. With one, the made-up stream is a malformed file.
#[test]
fn synthetic_heic_pixel_decode_reports_unavailable_without_backend() {
    let file = HeicFile::open(synthetic_heic()).expect("open synthetic HEIC");
    if heic_decode_available() {
        let err = file.decode_primary().unwrap_err();
        assert!(matches!(err, RawError::Format(_)), "got: {err}");
        return;
    }
    let err = file.decode_primary().unwrap_err();
    assert!(
        matches!(
            &err,
            RawError::HwDecoderUnavailable { codec: "HEVC", reason }
                if reason.contains("hardware: ") && reason.contains("FFmpeg: ")
        ),
        "expected HwDecoderUnavailable with both reasons, got: {err}"
    );
    for aux in file.aux_images() {
        let err = file.decode_aux(aux).unwrap_err();
        assert!(matches!(err, RawError::HwDecoderUnavailable { .. }));
    }
    // thumbnail() decodes, so it reports the same unavailability.
    assert!(matches!(
        file.thumbnail(),
        Err(RawError::HwDecoderUnavailable { .. })
    ));
}

// ── backend-less paths: on-disk fixture (skips without a file) ──────────────

#[test]
fn heic_fixture_opens_and_enumerates_backend_less() {
    let data = heic_or_skip!();
    let file = HeicFile::open(data).expect("open HEIC");
    // Enumeration itself must work; a real camera file usually carries at
    // least a thumbnail, but that is fixture-dependent — only shape-check.
    for aux in file.aux_images() {
        assert!(aux.width > 0, "aux items should carry ispe dimensions");
        assert!(aux.height > 0);
    }
}

#[test]
fn heic_fixture_metadata_carries_container_facts() {
    let data = heic_or_skip!();
    let file = HeicFile::open(data).expect("open HEIC");
    let md = file.metadata();
    assert!(
        md.get(MetadataNamespace::Heic, "width").is_some(),
        "HEIC width must be recorded in the generic metadata table"
    );
    assert!(
        md.get(MetadataNamespace::Heic, "height").is_some(),
        "HEIC height must be recorded in the generic metadata table"
    );
    assert!(md.image.bit_depth >= 8, "bit depth must be populated");
}

#[test]
fn heic_fixture_pixel_decode_matches_advertised_availability() {
    let data = heic_or_skip!();
    let file = HeicFile::open(data).expect("open HEIC");
    if heic_decode_available() {
        // A decoder exists, so decode must actually work.
        let img = file.decode_primary().expect("decode primary");
        assert!(img.width() > 0 && img.height() > 0);
        assert_eq!(
            img.data().len(),
            img.width() as usize * img.height() as usize * 3
        );
    } else {
        let err = file.decode_primary().unwrap_err();
        assert!(
            matches!(err, RawError::HwDecoderUnavailable { codec: "HEVC", .. }),
            "expected HwDecoderUnavailable, got: {err}"
        );
    }
}

#[test]
fn heic_fixture_thumbnail_agrees_with_aux_listing() {
    let data = heic_or_skip!();
    let file = HeicFile::open(data).expect("open HEIC");
    let has_thumb = file
        .aux_images()
        .iter()
        .any(|a| a.kind == HeicAuxKind::Thumbnail);
    match file.thumbnail() {
        Ok(thumb) => assert_eq!(
            has_thumb,
            thumb.is_some(),
            "thumbnail() must agree with the aux_images() listing"
        ),
        // Without a decoder the listing may know a thumbnail exists
        // while decoding it is unavailable.
        Err(RawError::HwDecoderUnavailable { .. }) => {
            assert!(has_thumb, "unavailability implies a thumbnail was listed");
            assert!(!heic_decode_available());
        }
        Err(other) => panic!("unexpected thumbnail error: {other}"),
    }
}
