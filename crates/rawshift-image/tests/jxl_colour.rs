//! The colour space that a JPEG XL is tagged with.
//!
//! libjxl 0.12 wrote the files in `data/jxl/`, through gamut-jxl, because its
//! encoder needs a C++ toolchain. Every RGB file holds [`PIXEL`] throughout, and
//! every grey one 30,000: 4x4 pixels when lossless, and 64x64 at distance 1 when
//! lossy.

#![cfg(feature = "jxl-decode")]

use rawshift_image::core::{ColorDescription, RgbImage};
use rawshift_image::formats::{
    StandardFormat, decode_standard_image, probe_standard_image, read_standard_image_metadata,
};

const PIXEL: [u16; 3] = [40_000, 25_000, 20_000];

macro_rules! jxl {
    ($name:literal) => {
        include_bytes!(concat!("data/jxl/", $name, ".jxl")).as_slice()
    };
}

/// The colour space that decoding and probing agree on, and the decoded samples.
fn decode(bytes: &[u8]) -> (ColorDescription, Vec<u16>) {
    let decoded = decode_standard_image(bytes, StandardFormat::Jxl).unwrap();
    let probed = probe_standard_image(bytes).unwrap().color_space;
    assert_eq!(probed, decoded.color(), "probe and decode must agree");
    (decoded.color(), decoded.data().to_vec())
}

fn icc_profile(bytes: &[u8]) -> Option<Vec<u8>> {
    read_standard_image_metadata(bytes, StandardFormat::Jxl).icc_profile
}

/// The largest difference between a sample and the one expected at its place in the
/// pixel.
fn worst(samples: &[u16], expected: [u16; 3]) -> u16 {
    let pixels = samples.as_chunks::<3>().0.iter();
    pixels
        .flat_map(|pixel| pixel.iter().zip(expected))
        .map(|(&got, want)| got.abs_diff(want))
        .max()
        .unwrap()
}

#[test]
fn a_structured_encoding_decides_the_tag() {
    for (lossless, lossy, gray, code_points) in [
        (
            jxl!("lossless_srgb"),
            jxl!("lossy_srgb"),
            jxl!("gray_srgb"),
            (1, 13),
        ),
        (
            jxl!("lossless_linear_srgb"),
            jxl!("lossy_linear_srgb"),
            jxl!("gray_linear_srgb"),
            (1, 8),
        ),
        (
            jxl!("lossless_pq"),
            jxl!("lossy_pq"),
            jxl!("gray_pq"),
            (9, 16),
        ),
        (
            jxl!("lossless_hlg"),
            jxl!("lossy_hlg"),
            jxl!("gray_hlg"),
            (9, 18),
        ),
    ] {
        for (bytes, expected, tolerance) in [
            (lossless, PIXEL, 0),
            (lossy, PIXEL, 700),
            (gray, [30_000; 3], 0),
        ] {
            let (color, samples) = decode(bytes);
            assert_eq!(color.code_points(), code_points);
            let worst = worst(&samples, expected);
            assert!(worst <= tolerance, "{code_points:?}: {worst}");
            assert_eq!(icc_profile(bytes), None);
        }
    }
}

#[test]
fn the_profile_of_a_lossless_file_describes_its_samples() {
    let bytes = jxl!("lossless_adobe_rgb");
    let (color, samples) = decode(bytes);
    assert_eq!(color, ColorDescription::UNSPECIFIED);
    assert_eq!(worst(&samples, PIXEL), 0);
    let expected = include_bytes!("data/adobe_rgb.icc").as_slice();
    assert!(icc_profile(bytes).as_deref() == Some(expected));
}

/// A lossy JPEG XL that holds a profile decodes to sRGB samples, not to samples in
/// the profile's space, so neither the tag nor the metadata may claim it.
#[test]
fn a_lossy_file_with_a_profile_decodes_to_srgb() {
    // Display P3 colorants. libjxl keeps the profile because no structured encoding
    // has a different curve for each channel.
    let bytes = jxl!("lossy_per_channel_curves");
    let (color, samples) = decode(bytes);
    assert_eq!(color, ColorDescription::SRGB);
    assert_eq!(icc_profile(bytes), None);

    let linear = [(PIXEL[0], 1.5), (PIXEL[1], 2.0), (PIXEL[2], 2.5)]
        .map(|(v, gamma)| ((f64::from(v) / 65535.0).powf(gamma) * 65535.0).round() as u16);
    let p3 = ColorDescription::from_code_points(12, 8).unwrap();
    let mut expected = RgbImage::with_color(1, 1, linear.to_vec(), p3).unwrap();
    rawshift_image::transforms::color::convert_to_srgb(&mut expected).unwrap();
    let expected: [u16; 3] = expected.data().try_into().unwrap();
    assert!(worst(&expected, PIXEL) > 2000, "{expected:?}");
    // Lossy coding is least exact at the edges, so this looks at the centre pixel.
    let centre = &samples[(32 * 64 + 32) * 3..][..3];
    let worst = worst(centre, expected);
    assert!(worst < 700, "{expected:?}: {worst}");
}

/// In a lossy file, libjxl replaces a profile that a structured encoding expresses.
/// The samples decode to that space.
#[test]
fn a_lossy_file_with_a_replaced_profile_keeps_its_space() {
    let bytes = jxl!("lossy_display_p3");
    let (color, samples) = decode(bytes);
    assert_eq!(color, ColorDescription::DISPLAY_P3);
    assert_eq!(icc_profile(bytes), None);
    assert!(worst(&samples, PIXEL) < 700);
}

/// gamut-jxl has no constant for these structured encodings, which other encoders
/// can write. So the header of the PQ file is rewritten to name each of them.
///
/// `ColorDescription` models neither the DCI-P3 primaries nor the DCI transfer.
#[test]
fn a_structured_p3_encoding_is_tagged_if_modelled() {
    let pq_bytes = jxl!("lossless_pq");

    // The colour encoding bundle, least significant bit first: not the default, no
    // ICC profile, RGB, the white point, the primaries, no gamma, the transfer. An
    // enumerated value of 1 is the selector 1 in two bits. One from 2 to 17 is the
    // selector 2, then the value less 2 in four bits.
    const BITS: usize = 19;
    let bundle = |white: u32, primaries: u32, transfer: u32| {
        let value = |v: u32| {
            if v == 1 {
                (1, 2)
            } else {
                (2 | (v - 2) << 2, 6)
            }
        };
        let (mut bits, mut at) = (0, 4);
        for (field, width) in [value(white), value(primaries), (0, 1), value(transfer)] {
            bits |= field << at;
            at += width;
        }
        assert_eq!(at, BITS, "the bundle must keep its length");
        bits
    };
    let pq_bundle = bundle(1, 9, 16);
    let bit = |bytes: &[u8], at: usize| u32::from(bytes[at / 8] >> (at % 8) & 1);
    let is_pq = |&start: &usize| (0..BITS).all(|i| bit(pq_bytes, start + i) == pq_bundle >> i & 1);
    // The bundle is in the image header, which starts the codestream in the
    // container's `jxlc` box.
    let codestream = 8 * (4 + pq_bytes.windows(4).position(|w| w == b"jxlc").unwrap());
    let mut candidates = (codestream + 16..codestream + 128).filter(is_pq);
    let start = candidates.next().expect("a PQ colour encoding");
    assert_eq!(candidates.next(), None, "ambiguous colour encoding");

    // White point 1 is D65 and 11 is DCI. Primaries 11 are P3 with either.
    for (encoding, expected) in [
        (bundle(1, 11, 13), ColorDescription::DISPLAY_P3),
        (bundle(1, 11, 17), ColorDescription::UNSPECIFIED),
        (bundle(11, 11, 1), ColorDescription::UNSPECIFIED),
    ] {
        let mut bytes = pq_bytes.to_vec();
        for i in 0..BITS {
            let at = start + i;
            bytes[at / 8] &= !(1 << (at % 8));
            bytes[at / 8] |= ((encoding >> i & 1) as u8) << (at % 8);
        }
        let (color, samples) = decode(&bytes);
        assert_eq!(color, expected);
        assert_eq!(worst(&samples, PIXEL), 0);
    }
}
