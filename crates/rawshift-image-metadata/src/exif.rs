//! EXIF metadata parsing.
//!
//! Parses EXIF blobs with `gamut-exif` (the upstream home for the EXIF model —
//! see the Upstream-First Policy) and converts them to [`ImageMetadata`].
//! Locating a blob in a file belongs to each format's gamut codec.

use gamut_exif::{
    AltitudeRef, Exif, ExifTag, Ifd, LatitudeRef, LongitudeRef, MakerNoteVendor, Value,
};
use rawshift_core::metadata::ImageMetadata;

// ── ExifParser ────────────────────────────────────────────────────────────────

/// The container an EXIF blob is located in before parsing.
///
/// Selects the decode-side blob-location strategy of
/// [`ExifParser::parse_from_bytes`]: which segment/chunk/item of the file
/// carries the EXIF TIFF stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExifContainer {
    /// TIFF — the whole file is the TIFF stream.
    Tiff,
}

/// Parses EXIF metadata from image file bytes into an [`ImageMetadata`].
///
/// Locates the EXIF blob in the container ([`ExifContainer`]) and parses it
/// with `gamut-exif`.
pub struct ExifParser;

impl ExifParser {
    /// Read EXIF from `file_data` and convert to [`ImageMetadata`].
    ///
    /// Returns a default (empty) [`ImageMetadata`] if the file has no EXIF or
    /// the container/blob is malformed.
    pub fn parse_from_bytes(file_data: &[u8], container: ExifContainer) -> ImageMetadata {
        let blob = match container {
            ExifContainer::Tiff => Some(file_data.to_vec()),
        };
        match blob {
            Some(blob) => Self::parse_exif_blob(&blob),
            None => ImageMetadata::default(),
        }
    }

    /// Parse a raw EXIF blob (a TIFF stream, with or without the `Exif\0\0`
    /// marker) into [`ImageMetadata`].
    ///
    /// Returns a default (empty) [`ImageMetadata`] if the blob is malformed.
    pub fn parse_exif_blob(blob: &[u8]) -> ImageMetadata {
        match Exif::parse(blob) {
            Ok(exif) => Self::parse_metadata(&exif),
            Err(_) => ImageMetadata::default(),
        }
    }

    /// Convert an already-parsed [`gamut_exif::Exif`] into [`ImageMetadata`].
    pub fn parse_metadata(exif: &Exif) -> ImageMetadata {
        use rawshift_core::metadata::*;

        let mut md = ImageMetadata::default();

        // ── Camera info ───────────────────────────────────────────────────────
        if let Some(s) = exif.get_tag(ExifTag::Make).and_then(value_text) {
            md.camera.make = s;
        }
        if let Some(s) = exif.get_tag(ExifTag::Model).and_then(value_text) {
            md.camera.model = s;
        }
        md.camera.lens_make = nonempty_text(exif, ExifTag::LensMake);
        md.camera.lens_model = nonempty_text(exif, ExifTag::LensModel);
        md.camera.serial_number = nonempty_text(exif, ExifTag::BodySerialNumber);

        // ── EXIF exposure settings ────────────────────────────────────────────
        md.exif.iso = exif
            .get_tag(ExifTag::PhotographicSensitivity)
            .and_then(first_u32);
        md.exif.exposure_time = exif
            .get_tag(ExifTag::ExposureTime)
            .and_then(first_urational);
        md.exif.f_number = exif.get_tag(ExifTag::FNumber).and_then(first_urational);
        md.exif.focal_length = exif.get_tag(ExifTag::FocalLength).and_then(first_urational);
        md.exif.focal_length_35mm = exif
            .get_tag(ExifTag::FocalLengthIn35mmFilm)
            .and_then(first_u16);
        md.exif.exposure_program = exif.get_tag(ExifTag::ExposureProgram).and_then(first_u16);
        md.exif.metering_mode = exif.get_tag(ExifTag::MeteringMode).and_then(first_u16);
        md.exif.flash = exif.get_tag(ExifTag::Flash).and_then(first_u16);
        md.exif.exposure_compensation = exif
            .get_tag(ExifTag::ExposureBiasValue)
            .and_then(first_srational);
        md.exif.max_aperture = exif
            .get_tag(ExifTag::MaxApertureValue)
            .and_then(first_urational);
        md.exif.brightness_value = exif
            .get_tag(ExifTag::BrightnessValue)
            .and_then(first_srational);

        // ── Date/time ─────────────────────────────────────────────────────────
        md.datetime.datetime_original = nonempty_text(exif, ExifTag::DateTimeOriginal);
        md.datetime.create_date = nonempty_text(exif, ExifTag::DateTimeDigitized);
        md.datetime.modify_date = nonempty_text(exif, ExifTag::DateTime);
        md.datetime.offset_time = nonempty_text(exif, ExifTag::OffsetTime);
        md.datetime.subsec_time = nonempty_text(exif, ExifTag::SubSecTime);

        // ── GPS ───────────────────────────────────────────────────────────────
        // Positioning tags come from the typed view; the remaining tags the
        // typed view does not model are read from the GPS sub-IFD directly.
        if let Some(gps) = exif.gps() {
            let to_ur = |r: gamut_exif::Rational| URational::new(r.num, r.den);
            if let Some(lat) = gps.latitude {
                md.gps.latitude =
                    Some([to_ur(lat.degrees), to_ur(lat.minutes), to_ur(lat.seconds)]);
                md.gps.latitude_ref = Some(match lat.reference {
                    LatitudeRef::North => 'N',
                    LatitudeRef::South => 'S',
                });
            }
            if let Some(lon) = gps.longitude {
                md.gps.longitude =
                    Some([to_ur(lon.degrees), to_ur(lon.minutes), to_ur(lon.seconds)]);
                md.gps.longitude_ref = Some(match lon.reference {
                    LongitudeRef::East => 'E',
                    LongitudeRef::West => 'W',
                });
            }
            if let Some(alt) = gps.altitude {
                md.gps.altitude = Some(to_ur(alt.meters));
                md.gps.altitude_ref = Some(match alt.reference {
                    AltitudeRef::AboveEllipsoid | AltitudeRef::AboveSeaLevel => 0,
                    AltitudeRef::BelowEllipsoid | AltitudeRef::BelowSeaLevel => 1,
                });
            }
        }
        if let Some(gps_ifd) = exif.gps_ifd() {
            if let Some(Value::Rational(v)) = gps_ifd.get(ExifTag::GpsTimeStamp.tag_id())
                && v.len() >= 3
            {
                md.gps.timestamp = Some([
                    URational::new(v[0].0, v[0].1),
                    URational::new(v[1].0, v[1].1),
                    URational::new(v[2].0, v[2].1),
                ]);
            }
            md.gps.datestamp = gps_ifd
                .get(ExifTag::GpsDateStamp.tag_id())
                .and_then(value_text)
                .filter(|s| !s.is_empty());
            md.gps.speed = gps_ifd
                .get(ExifTag::GpsSpeed.tag_id())
                .and_then(first_urational);
            md.gps.img_direction = gps_ifd
                .get(ExifTag::GpsImgDirection.tag_id())
                .and_then(first_urational);
        }

        // ── Image info ────────────────────────────────────────────────────────
        md.image.orientation = exif.orientation();
        md.content_identifier = content_identifier(exif);

        // ── Generic tag table ─────────────────────────────────────────────────
        // Mirror every EXIF tag into the typed `extra` table so nothing is lost,
        // even tags the curated fields above do not model.
        Self::populate_extra(exif, &mut md);

        md
    }

    /// Populate [`ImageMetadata::extra`] with a typed mirror of every EXIF tag.
    fn populate_extra(exif: &Exif, md: &mut rawshift_core::metadata::ImageMetadata) {
        use rawshift_core::metadata::{MetadataKey, MetadataNamespace};

        let directories: [(MetadataNamespace, Option<&Ifd>); 5] = [
            (MetadataNamespace::Exif, Some(exif.image())),
            (MetadataNamespace::Exif, exif.exif_ifd()),
            (MetadataNamespace::Gps, exif.gps_ifd()),
            (MetadataNamespace::Exif, exif.interop_ifd()),
            (MetadataNamespace::Exif, exif.thumbnail_ifd()),
        ];
        for (namespace, ifd) in directories {
            let Some(ifd) = ifd else { continue };
            for field in ifd.fields() {
                let key = MetadataKey::new(namespace, format!("0x{:04x}", field.tag));
                md.insert(key, exif_value_to_metadata(&field.value));
            }
        }
    }
}

/// The Live Photo identifier in Apple's MakerNote, for
/// [`ImageMetadata::content_identifier`].
///
/// `None` if there is no such note, or it is damaged, or its value is not valid.
pub fn content_identifier(exif: &Exif) -> Option<String> {
    let mut note = exif.maker_note()?;
    // Apple's notes start with a signature, which decides. Some tools drop `Make`, and the
    // Exif model of a DNG does not have it.
    note.vendor = MakerNoteVendor::Apple;
    // The offsets in the note count from its own start, so its place does not matter.
    let note = note.apple(exif.byte_order(), 0).ok()??;
    ImageMetadata::parse_content_identifier(note.content_identifier()?)
}

/// A text value with trailing NUL padding stripped.
fn value_text(value: &Value) -> Option<String> {
    value.as_str().map(|s| s.trim_end_matches('\0').to_string())
}

/// A non-empty text value of `tag`, NUL padding stripped.
fn nonempty_text(exif: &Exif, tag: ExifTag) -> Option<String> {
    exif.get_tag(tag)
        .and_then(value_text)
        .filter(|s| !s.is_empty())
}

/// The first element of an unsigned-integer value, as `u32`.
fn first_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Byte(v) => v.first().map(|&b| u32::from(b)),
        Value::Short(v) => v.first().map(|&s| u32::from(s)),
        Value::Long(v) | Value::Ifd(v) => v.first().copied(),
        _ => None,
    }
}

/// The first element of an unsigned-integer value, as `u16`.
fn first_u16(value: &Value) -> Option<u16> {
    first_u32(value).and_then(|v| u16::try_from(v).ok())
}

/// The first element of a `RATIONAL` value, as a [`URational`].
fn first_urational(value: &Value) -> Option<rawshift_core::metadata::URational> {
    match value {
        Value::Rational(v) => v
            .first()
            .map(|&(n, d)| rawshift_core::metadata::URational::new(n, d)),
        _ => None,
    }
}

/// The first element of an `SRATIONAL` value, as an [`SRational`].
fn first_srational(value: &Value) -> Option<rawshift_core::metadata::SRational> {
    match value {
        Value::SRational(v) => v
            .first()
            .map(|&(n, d)| rawshift_core::metadata::SRational::new(n, d)),
        _ => None,
    }
}

/// Convert a single `gamut_ifd::Value` into a typed [`MetadataValue`].
///
/// Single-element values collapse to a scalar; multi-element values become a
/// [`MetadataValue::Array`].
fn exif_value_to_metadata(value: &Value) -> rawshift_core::metadata::MetadataValue {
    use rawshift_core::metadata::{MetadataValue, SRational, URational};

    fn collapse(mut vals: Vec<MetadataValue>) -> MetadataValue {
        if vals.len() == 1 {
            vals.pop().unwrap()
        } else {
            MetadataValue::Array(vals)
        }
    }

    match value {
        Value::Ascii(s) | Value::Utf8(s) => {
            MetadataValue::Text(s.trim_end_matches('\0').to_string())
        }
        Value::Undefined(b) => MetadataValue::Bytes(b.clone()),
        Value::Byte(v) => collapse(
            v.iter()
                .map(|&b| MetadataValue::U64(u64::from(b)))
                .collect(),
        ),
        Value::SByte(v) => collapse(
            v.iter()
                .map(|&b| MetadataValue::I64(i64::from(b)))
                .collect(),
        ),
        Value::Short(v) => collapse(
            v.iter()
                .map(|&s| MetadataValue::U64(u64::from(s)))
                .collect(),
        ),
        Value::SShort(v) => collapse(
            v.iter()
                .map(|&s| MetadataValue::I64(i64::from(s)))
                .collect(),
        ),
        Value::Long(v) | Value::Ifd(v) => collapse(
            v.iter()
                .map(|&l| MetadataValue::U64(u64::from(l)))
                .collect(),
        ),
        Value::SLong(v) => collapse(
            v.iter()
                .map(|&l| MetadataValue::I64(i64::from(l)))
                .collect(),
        ),
        Value::Float(v) => collapse(
            v.iter()
                .map(|&f| MetadataValue::F64(f64::from(f)))
                .collect(),
        ),
        Value::Double(v) => collapse(v.iter().map(|&f| MetadataValue::F64(f)).collect()),
        Value::Rational(v) => collapse(
            v.iter()
                .map(|&(n, d)| MetadataValue::URational(URational::new(n, d)))
                .collect(),
        ),
        Value::SRational(v) => collapse(
            v.iter()
                .map(|&(n, d)| MetadataValue::SRational(SRational::new(n, d)))
                .collect(),
        ),
        // BigTIFF 64-bit types: these `gamut_ifd::Value` variants exist only
        // when *something* in the build graph enables gamut-ifd's `bigtiff`
        // (the RAW decoders' `ifd-parser` feature, or the dev-dependency used
        // by integration tests — Cargo unifies features across the graph, so
        // a cfg on our own feature cannot track their presence). EXIF streams
        // themselves are classic TIFF, so these arms are effectively dead
        // here; they exist for exhaustiveness under every feature unification.
        #[cfg(feature = "ifd-parser")]
        Value::Long8(v) | Value::Ifd8(v) => {
            collapse(v.iter().map(|&l| MetadataValue::U64(l)).collect())
        }
        #[cfg(feature = "ifd-parser")]
        Value::SLong8(v) => collapse(v.iter().map(|&l| MetadataValue::I64(l)).collect()),
        // An entry whose field type is unrecognised: keep the verbatim
        // value/offset word so nothing is silently dropped. The wildcard also
        // absorbs the bigtiff variants when they exist but `ifd-parser` is off
        // (see above) — without it, that feature unification fails to compile.
        #[allow(unreachable_patterns)]
        other => match other {
            Value::Unknown(u) => MetadataValue::Bytes(u.word().to_vec()),
            _ => MetadataValue::Bytes(Vec::new()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawshift_core::metadata::*;

    /// A TIFF stream with camera, exposure, date, and position tags.
    fn sample_blob() -> Vec<u8> {
        use gamut_exif::{ByteOrder, ExifWriter};

        let ascii = |s: &str| Value::Ascii(s.into());
        let mut exif = Exif::new(ByteOrder::LittleEndian);
        for (tag, value) in [
            (ExifTag::Make, ascii("SONY")),
            (ExifTag::Model, ascii("ILCE-6700")),
            (ExifTag::LensModel, ascii("E 18-135mm F3.5-5.6 OSS")),
            (ExifTag::PhotographicSensitivity, Value::Short(vec![800])),
            (ExifTag::ExposureTime, Value::Rational(vec![(1, 250)])),
            (ExifTag::FNumber, Value::Rational(vec![(56, 10)])),
            (ExifTag::FocalLengthIn35mmFilm, Value::Short(vec![52])),
            (ExifTag::ExposureProgram, Value::Short(vec![3])),
            (ExifTag::MeteringMode, Value::Short(vec![5])),
            (ExifTag::ExposureBiasValue, Value::SRational(vec![(-1, 3)])),
            (ExifTag::DateTimeOriginal, ascii("2025:12:01 14:30:00")),
            (ExifTag::OffsetTime, ascii("-05:00")),
            (ExifTag::Orientation, Value::Short(vec![6])),
            (
                ExifTag::GpsLatitude,
                Value::Rational(vec![(40, 1), (44, 1), (0, 1)]),
            ),
            (ExifTag::GpsLatitudeRef, ascii("N")),
            (
                ExifTag::GpsLongitude,
                Value::Rational(vec![(73, 1), (59, 1), (0, 1)]),
            ),
            (ExifTag::GpsLongitudeRef, ascii("W")),
            (ExifTag::GpsAltitude, Value::Rational(vec![(10, 1)])),
            (ExifTag::GpsAltitudeRef, Value::Byte(vec![0])),
            (ExifTag::GpsDateStamp, ascii("2025:12:01")),
        ] {
            exif.set_tag(tag, value);
        }
        ExifWriter::new().with_marker(false).write(&exif).unwrap()
    }

    #[test]
    fn tags_fill_the_typed_fields_and_the_generic_table() {
        let parsed = ExifParser::parse_exif_blob(&sample_blob());

        assert_eq!(parsed.camera.make, "SONY");
        assert_eq!(parsed.camera.model, "ILCE-6700");
        assert_eq!(
            parsed.camera.lens_model.as_deref(),
            Some("E 18-135mm F3.5-5.6 OSS")
        );
        assert_eq!(parsed.exif.iso, Some(800));
        assert_eq!(parsed.exif.exposure_time, Some(URational::new(1, 250)));
        assert_eq!(parsed.exif.f_number, Some(URational::new(56, 10)));
        assert_eq!(parsed.exif.focal_length_35mm, Some(52));
        assert_eq!(parsed.exif.exposure_program, Some(3));
        assert_eq!(parsed.exif.metering_mode, Some(5));
        assert_eq!(
            parsed.datetime.datetime_original.as_deref(),
            Some("2025:12:01 14:30:00")
        );
        assert_eq!(
            parsed.gps.latitude,
            Some([
                URational::new(40, 1),
                URational::new(44, 1),
                URational::new(0, 1),
            ])
        );
        assert_eq!(parsed.gps.latitude_ref, Some('N'));
        assert_eq!(parsed.gps.longitude_ref, Some('W'));
        assert_eq!(parsed.gps.altitude, Some(URational::new(10, 1)));
        assert_eq!(parsed.gps.altitude_ref, Some(0));
        assert_eq!(parsed.gps.datestamp.as_deref(), Some("2025:12:01"));
        assert_eq!(
            parsed.exif.exposure_compensation,
            Some(SRational::new(-1, 3))
        );
        assert_eq!(parsed.datetime.offset_time.as_deref(), Some("-05:00"));
        assert_eq!(parsed.image.orientation, Some(6));
        // The generic table mirrors the tags too.
        assert!(
            parsed.get(MetadataNamespace::Exif, "0x010f").is_some(),
            "Make must be mirrored into `extra`"
        );
        assert!(
            parsed.get(MetadataNamespace::Gps, "0x0002").is_some(),
            "GPSLatitude must be mirrored into `extra`"
        );
    }

    /// Made up.
    const IDENTIFIER: &str = "01234567-89AB-4CDE-8F01-23456789ABCD";

    /// An Apple MakerNote with one entry, `tag`, whose value is outside of the entry.
    fn apple_note(tag: u16, kind: u16, value: &[u8]) -> Vec<u8> {
        let mut note = b"Apple iOS\0\0\x01MM\0\x01".to_vec();
        note.extend(tag.to_be_bytes());
        note.extend(kind.to_be_bytes());
        note.extend((value.len() as u32).to_be_bytes());
        // After the header, the entry count, this entry, and the pointer to the next directory.
        note.extend(32u32.to_be_bytes());
        note.extend(0u32.to_be_bytes());
        note.extend(value);
        note
    }

    /// The identifier in a TIFF stream with this `Make` and MakerNote.
    fn identifier(make: Option<&str>, note: Vec<u8>) -> Option<String> {
        use gamut_exif::{ByteOrder, ExifWriter};

        let mut exif = Exif::new(ByteOrder::LittleEndian);
        if let Some(make) = make {
            exif.set_tag(ExifTag::Make, Value::Ascii(make.into()));
        }
        exif.set_tag(ExifTag::MakerNote, Value::Undefined(note));
        let blob = ExifWriter::new().with_marker(false).write(&exif).unwrap();
        let md = ExifParser::parse_exif_blob(&blob);
        assert_eq!(md.camera.make, make.unwrap_or_default());
        md.content_identifier
    }

    #[test]
    fn the_live_photo_identifier_is_read_from_apples_note() {
        let note = apple_note(0x11, 2, format!("{IDENTIFIER}\0").as_bytes());
        for make in [Some("Apple"), None] {
            assert_eq!(identifier(make, note.clone()).as_deref(), Some(IDENTIFIER));
        }
    }

    #[test]
    fn a_note_without_a_valid_identifier_is_no_value_and_no_error() {
        let text = format!("{IDENTIFIER}\0");
        let whole = apple_note(0x11, 2, text.as_bytes());
        let mut damaged = vec![
            // The identifier of one image, and not of a Live Photo.
            apple_note(0x15, 2, text.as_bytes()),
            // Not text, no text, not UTF-8, and too long.
            apple_note(0x11, 7, text.as_bytes()),
            apple_note(0x11, 2, &[0; 8]),
            apple_note(0x11, 2, b"\xff\xfe\xfd\xfc\xfb\0"),
            apple_note(0x11, 2, &[b'x'; 5000]),
            // Another vendor's signature.
            [b"Nokia iOS", &whole[9..]].concat(),
        ];
        // Cut short anywhere.
        for len in 0..whole.len() {
            damaged.push(whole[..len].to_vec());
        }
        // Counts and offsets past the end: of the directory, and of the value.
        for at in [14, 20, 24] {
            let mut note = whole.clone();
            note[at..at + 2].fill(0xff);
            damaged.push(note);
        }
        for note in damaged {
            assert_eq!(identifier(Some("Apple"), note.clone()), None, "{note:x?}");
        }
    }

    #[test]
    fn test_parse_garbage_returns_default() {
        assert_eq!(
            ExifParser::parse_exif_blob(b"not a tiff stream"),
            ImageMetadata::default()
        );
    }
}
