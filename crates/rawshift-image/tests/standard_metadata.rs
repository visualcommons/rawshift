//! Metadata blocks and colour spaces of standard files, read without and with
//! decoding pixels. gamut's encoders write the files.

#![cfg(all(
    feature = "avif-decode",
    feature = "jpeg-decode",
    feature = "png-decode",
    feature = "tiff-decode",
    feature = "webp-decode"
))]

use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8};
use gamut_exif::{ByteOrder, Exif, ExifTag, ExifWriter, Value};
use rawshift_image::core::{ColorDescription, IccProfile, ImageMetadata};
use rawshift_image::formats::{
    StandardFormat, decode_standard_image, detect_standard_format, probe_standard_image,
    read_standard_image_metadata,
};

/// Adobe RGB (1998), which has no CICP expression.
const ADOBE_RGB: &[u8] = include_bytes!("data/adobe_rgb.icc");

/// One property: gamut takes a packet without any for no XMP at all.
const XMP: &[u8] = br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmp:CreatorTool="rawshift test"/></rdf:RDF></x:xmpmeta>"#;

/// The smallest thing shaped like a C2PA manifest store: one JUMBF box holding its
/// own length.
const STORE: &[u8; 26] = b"\x00\x00\x00\x1ajumbopaque to rawshift";

/// A made-up Live Photo identifier.
const IDENTIFIER: &str = "01234567-89AB-4CDE-8F01-23456789ABCD";

/// The metadata blocks one file is given.
#[derive(Clone, Copy, Default)]
struct Blocks<'a> {
    exif: Option<&'a [u8]>,
    xmp: Option<&'a [u8]>,
    icc: Option<&'a [u8]>,
    c2pa: Option<&'a [u8]>,
}

/// The formats that rawshift reads a C2PA store from, and JPEG.
const FORMATS: [StandardFormat; 5] = [
    StandardFormat::Png,
    StandardFormat::Jpeg,
    StandardFormat::WebP,
    StandardFormat::Avif,
    StandardFormat::Tiff,
];

fn encode(format: StandardFormat, blocks: Blocks<'_>) -> Vec<u8> {
    let samples: Vec<u8> = (0..16 * 16 * 3).map(|v| (v % 251) as u8).collect();
    let image = ImageRef::<Rgb8>::new(&samples, Dimensions::new(16, 16).unwrap()).unwrap();
    macro_rules! with_blocks {
        ($encoder:expr, xmp: |$e:ident, $x:ident| $xmp:expr, exif: |$f:ident, $y:ident| $exif:expr) => {{
            let mut encoder = $encoder;
            if let Some($y) = blocks.exif {
                let $f = encoder;
                encoder = $exif;
            }
            if let Some($x) = blocks.xmp {
                let $e = encoder;
                encoder = $xmp;
            }
            if let Some(icc) = blocks.icc {
                encoder = encoder.with_icc_profile(icc);
            }
            encoder
        }};
    }
    macro_rules! with_store {
        ($encoder:expr) => {{
            let encoder = $encoder;
            match blocks.c2pa {
                Some(store) => encoder.with_c2pa(store),
                None => encoder,
            }
        }};
    }
    match format {
        StandardFormat::Png => with_store!(with_blocks!(
            gamut_png::PngEncoder::new(),
            xmp: |e, x| e.with_xmp(x).unwrap(),
            exif: |e, x| e.with_exif(x)
        ))
        .encode_to_vec(image),
        StandardFormat::Jpeg => with_blocks!(
            gamut_jpeg::JpegEncoder::new(),
            xmp: |e, x| e.with_xmp(x),
            exif: |e, x| e.with_exif(x)
        )
        .encode_to_vec(image),
        StandardFormat::WebP => with_store!(with_blocks!(
            gamut_webp::WebpEncoder::lossless(),
            xmp: |e, x| e.with_xmp(x),
            exif: |e, x| e.with_exif(x)
        ))
        .encode_to_vec(image),
        StandardFormat::Avif => with_store!(with_blocks!(
            // The nclx box must not contradict the profile beside it.
            match blocks.icc {
                Some(_) => gamut_avif::AvifEncoder::lossless()
                    .with_primaries(ColorDescription::UNSPECIFIED.primaries)
                    .with_transfer(ColorDescription::UNSPECIFIED.transfer),
                None => gamut_avif::AvifEncoder::lossless(),
            },
            xmp: |e, x| e.with_xmp(x),
            exif: |e, x| e.with_exif(x)
        ))
        .encode_to_vec(image),
        StandardFormat::Tiff => with_store!(with_blocks!(
            gamut_tiff::TiffEncoder::new(),
            xmp: |e, x| e.with_xmp(x),
            exif: |e, x| e.with_exif(x).unwrap()
        ))
        .encode_to_vec(image),
        other => unreachable!("{other} is not under test"),
    }
    .unwrap_or_else(|e| panic!("{format}: {e}"))
}

fn exif() -> Vec<u8> {
    let mut exif = Exif::new(ByteOrder::LittleEndian);
    exif.set_tag(ExifTag::Make, Value::Ascii("TestMake".into()));
    exif.set_tag(ExifTag::PhotographicSensitivity, Value::Short(vec![400]));
    exif.set_tag(ExifTag::FocalLength, Value::Rational(vec![(50, 1)]));
    // Apple's, with the Live Photo identifier alone.
    let note = [
        b"Apple iOS\0\0\x01MM\0\x01\0\x11\0\x02\0\0\0\x25\0\0\0\x20\0\0\0\0",
        IDENTIFIER.as_bytes(),
        b"\0",
    ]
    .concat();
    exif.set_tag(ExifTag::MakerNote, Value::Undefined(note));
    ExifWriter::new().with_marker(false).write(&exif).unwrap()
}

/// The colour tag that the decode and the probe of `data` agree on.
fn colour(format: StandardFormat, data: &[u8]) -> ColorDescription {
    assert_eq!(detect_standard_format(data), Some(format));
    let decoded = decode_standard_image(data, format).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (16, 16), "{format}");
    let probed = probe_standard_image(data).unwrap();
    assert_eq!((probed.size.width(), probed.size.height()), (16, 16));
    assert_eq!(probed.color_space, decoded.color(), "{format}");
    decoded.color()
}

#[test]
fn exif_xmp_and_icc_are_read_from_every_format() {
    let exif = exif();
    let srgb = IccProfile::srgb();
    let blocks = Blocks {
        exif: Some(&exif),
        xmp: Some(XMP),
        icc: Some(srgb.as_bytes()),
        ..Blocks::default()
    };
    for format in FORMATS {
        let read = read_standard_image_metadata(&encode(format, blocks), format);
        assert_eq!(read.camera.make, "TestMake", "{format}");
        assert_eq!(read.exif.iso, Some(400), "{format}");
        let focal_length = read.exif.focal_length.map(|r| (r.numerator, r.denominator));
        assert_eq!(focal_length, Some((50, 1)), "{format}");
        let identifier = read.content_identifier.as_deref();
        assert_eq!(identifier, Some(IDENTIFIER), "{format}");
        assert!(read.xmp.is_some(), "{format}");
        let icc = read.icc_profile.as_deref();
        assert!(icc == Some(srgb.as_bytes()), "{format}");
        assert_eq!(read.c2pa, None, "{format}");
    }
}

#[test]
fn a_file_without_blocks_has_empty_metadata() {
    for format in FORMATS {
        let read = read_standard_image_metadata(&encode(format, Blocks::default()), format);
        let ImageMetadata {
            camera,
            xmp,
            icc_profile,
            c2pa,
            content_identifier,
            ..
        } = read;
        assert_eq!(camera.make, "", "{format}");
        assert_eq!(content_identifier, None, "{format}");
        assert_eq!((xmp, icc_profile, c2pa), (None, None, None), "{format}");
    }
}

#[test]
fn a_profile_decides_the_colour_tag() {
    use gamut_icc::BuiltinProfile::DisplayP3;

    let srgb = IccProfile::srgb();
    let p3 = gamut_icc::IccProfile::builtin(DisplayP3)
        .and_then(|profile| profile.to_bytes().ok())
        .unwrap();
    for (icc, expected) in [
        (None, ColorDescription::SRGB),
        (Some(srgb.as_bytes()), ColorDescription::SRGB),
        (Some(p3.as_slice()), ColorDescription::DISPLAY_P3),
        (Some(ADOBE_RGB), ColorDescription::UNSPECIFIED),
    ] {
        for format in FORMATS {
            let blocks = Blocks {
                icc,
                ..Blocks::default()
            };
            let data = encode(format, blocks);
            assert_eq!(colour(format, &data), expected, "{format}");
            let read = read_standard_image_metadata(&data, format);
            assert!(read.icc_profile.as_deref() == icc, "{format}");
        }
    }
}

#[test]
fn png_code_points_outrank_its_profile() {
    let image = ImageRef::<Rgb8>::new(&[0; 16 * 16 * 3], Dimensions::new(16, 16).unwrap());
    let data = gamut_png::PngEncoder::new()
        .with_cicp(gamut_png::Cicp::new(9, 16, true))
        .with_icc_profile(ADOBE_RGB)
        .encode_to_vec(image.unwrap())
        .unwrap();
    assert_eq!(colour(StandardFormat::Png, &data).code_points(), (9, 16));
}

#[test]
fn a_c2pa_store_is_read_verbatim() {
    let blocks = Blocks {
        c2pa: Some(STORE),
        ..Blocks::default()
    };
    for format in FORMATS {
        if format == StandardFormat::Jpeg {
            continue; // rawshift does not locate a store in a JPEG.
        }
        let data = encode(format, blocks);
        let read = read_standard_image_metadata(&data, format);
        assert_eq!(read.c2pa.as_deref(), Some(&STORE[..]), "{format}");
    }
}

/// A signer may need less than it reserved: the AVIF slot is then longer than the
/// store, whose own header gives its length.
#[test]
fn padding_after_an_avif_store_is_not_part_of_it() {
    let image = ImageRef::<Rgb8>::new(&[0; 16 * 16 * 3], Dimensions::new(16, 16).unwrap());
    let mut data = Vec::new();
    let report = gamut_avif::AvifEncoder::lossless()
        .with_c2pa_reserved(STORE.len() + 100)
        .unwrap()
        .encode_with_report(image.unwrap(), &mut data)
        .unwrap();
    let start = report.c2pa.unwrap().start as usize;
    data[start..start + STORE.len()].copy_from_slice(STORE);

    let read = read_standard_image_metadata(&data, StandardFormat::Avif);
    assert_eq!(read.c2pa.as_deref(), Some(&STORE[..]));
    let file = rawshift_image::formats::AvifFile::open(data).unwrap();
    assert_eq!(file.metadata().c2pa.as_deref(), Some(&STORE[..]));
}
