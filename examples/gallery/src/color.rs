//! Colour management for display.
//!
//! Two layers of the problem, addressed separately:
//!
//! **Container level.** What did the file actually say its colour space was?
//! rawshift answers this — [`RgbImage::color`] carries the resolved
//! [`ColorDescription`] and the raw profile is in
//! [`ImageMetadata::icc_profile`]. [`describe`] renders both.
//!
//! **Display level.** Getting the samples into the viewer's space. A tag that
//! names the colour space goes through rawshift's own
//! `transforms::convert_to_srgb`. An image whose embedded profile is the only
//! description of its colour goes through `gamut-cmm`, the ICC
//! colour-management module, which applies the profile itself.
//!
//! # Cost
//!
//! `Pipeline::eval` is scalar `f64` over interleaved samples, so it runs once
//! per image when the display buffer is built, via rayon — never per frame.

use gamut_icc::{IccProfile, RenderingIntent};
use rawshift_core::ColorDescription;
use rawshift_image::core::RgbImage;
use rawshift_image::core::metadata::ImageMetadata;
use rawshift_image::transforms::convert_to_srgb;
use rayon::prelude::*;

/// How an image's colour was determined, and what was done to display it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorReport {
    /// The tag rawshift resolved from the container.
    pub tag: ColorDescription,
    /// The size of the embedded ICC profile, when the container carried one.
    pub icc_bytes: Option<usize>,
    /// What was actually applied to the samples.
    pub transform: Transform,
    /// Set when the display path could not honour the source colour and fell
    /// back to treating it as sRGB.
    pub warning: Option<String>,
}

/// The transform applied on the way to the display buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transform {
    /// Already display sRGB; only bit-depth reduction ran.
    None,
    /// The colour space is unknown or could not be converted, so the samples
    /// are shown as if they were sRGB. [`ColorReport::warning`] says why.
    AssumedSrgb,
    /// rawshift's own conversion from the tagged colour space to sRGB.
    Tagged,
    /// A full ICC transform through gamut-cmm, source profile → sRGB.
    Icc,
}

impl Transform {
    pub fn label(self) -> &'static str {
        match self {
            Transform::None => "none (already sRGB)",
            Transform::AssumedSrgb => "none (assumed sRGB)",
            Transform::Tagged => "tagged colour space to sRGB (rawshift)",
            Transform::Icc => "ICC to sRGB (gamut-cmm)",
        }
    }
}

/// Convert a decoded image to an 8-bit RGBA buffer in display sRGB.
///
/// Returns the buffer alongside a [`ColorReport`] describing what was done, so
/// the UI can state the provenance rather than silently producing pixels.
///
/// Never fails. A profile gamut-cmm cannot link — LUT-based ones, since its
/// phase P5 is unimplemented — falls back to treating the samples as sRGB and
/// records a warning: drawing the image with a caveat beats refusing to draw
/// it.
pub fn to_display_rgba(image: &RgbImage, metadata: &ImageMetadata) -> (Vec<u8>, ColorReport) {
    let tag = image.color();
    let icc = metadata.icc_profile.as_deref();
    let mut warning = None;

    // An ICC-authoritative source: the profile *is* the colour space, so a
    // real transform is both possible and necessary.
    if tag == ColorDescription::UNSPECIFIED
        && let Some(bytes) = icc
    {
        match icc_to_srgb(image, bytes) {
            Ok(rgba) => {
                return (
                    rgba,
                    ColorReport {
                        tag,
                        icc_bytes: Some(bytes.len()),
                        transform: Transform::Icc,
                        warning: None,
                    },
                );
            }
            Err(e) => warning = Some(format!("ICC transform unavailable ({e}); shown as sRGB")),
        }
    }

    // Every other source is described by its tag. `convert_to_srgb` refuses what
    // it cannot convert faithfully, such as PQ and HLG, and leaves the image as
    // it was.
    let (rgba, transform) = match tag {
        ColorDescription::SRGB => (pack_rgba(image), Transform::None),
        ColorDescription::UNSPECIFIED => {
            warning.get_or_insert_with(|| "unknown colour space; shown as sRGB".to_owned());
            (pack_rgba(image), Transform::AssumedSrgb)
        }
        _ => {
            let mut converted = image.clone();
            let transform = match convert_to_srgb(&mut converted) {
                Ok(()) => Transform::Tagged,
                Err(e) => {
                    warning = Some(format!("{e}; shown as sRGB"));
                    Transform::AssumedSrgb
                }
            };
            (pack_rgba(&converted), transform)
        }
    };
    (
        rgba,
        ColorReport {
            tag,
            icc_bytes: icc.map(<[u8]>::len),
            transform,
            warning,
        },
    )
}

/// Transform through gamut-cmm: source profile → PCS → sRGB.
fn icc_to_srgb(image: &RgbImage, profile_bytes: &[u8]) -> Result<Vec<u8>, String> {
    let source =
        IccProfile::parse(profile_bytes).map_err(|e| format!("unparsable profile: {e}"))?;
    let destination = IccProfile::parse(rawshift_image::core::IccProfile::srgb().as_bytes())
        .map_err(|e| format!("sRGB profile: {e}"))?;

    let intent = RenderingIntent::MediaRelativeColorimetric;
    let to_pcs = gamut_cmm::link::device_to_pcs(&source, intent).map_err(|e| e.to_string())?;
    let from_pcs =
        gamut_cmm::link::pcs_to_device(&destination, intent).map_err(|e| e.to_string())?;
    let pipeline = to_pcs.compose(from_pcs).map_err(|e| e.to_string())?;

    if pipeline.input_channels() != 3 || pipeline.output_channels() != 3 {
        return Err(format!(
            "expected a 3-to-3 transform, got {}-to-{}",
            pipeline.input_channels(),
            pipeline.output_channels()
        ));
    }

    let scale = f64::from(u16::MAX);
    let rgba = image
        .data()
        .par_chunks_exact(3)
        .flat_map_iter(|px| {
            let input = [
                f64::from(px[0]) / scale,
                f64::from(px[1]) / scale,
                f64::from(px[2]) / scale,
            ];
            let mut output = [0.0f64; 3];
            // A per-pixel failure cannot be reported from inside the map, and
            // a pipeline that evaluates for one pixel evaluates for all: the
            // only failure modes are channel-count and buffer-length
            // mismatches, both checked once above. Passing the input through
            // on the impossible branch keeps the image readable.
            if pipeline.eval(&input, &mut output).is_err() {
                output = input;
            }
            [
                to_u8(output[0]),
                to_u8(output[1]),
                to_u8(output[2]),
                u8::MAX,
            ]
        })
        .collect();
    Ok(rgba)
}

/// Pack 16-bit RGB into 8-bit RGBA, taking the high byte of each sample.
fn pack_rgba(image: &RgbImage) -> Vec<u8> {
    image
        .data()
        .par_chunks_exact(3)
        .flat_map_iter(|px| {
            [
                (px[0] >> 8) as u8,
                (px[1] >> 8) as u8,
                (px[2] >> 8) as u8,
                u8::MAX,
            ]
        })
        .collect()
}

/// Clamp and quantise a `[0, 1]` value to 8 bits.
fn to_u8(v: f64) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// A human-readable account of an image's colour, for the detail panel.
pub fn describe(report: &ColorReport) -> Vec<(String, String)> {
    let (primaries, transfer) = report.tag.code_points();
    let mut rows = vec![
        ("rawshift tag".to_owned(), report.tag.name().to_owned()),
        (
            "CICP code points".to_owned(),
            format!("primaries {primaries}, transfer {transfer}"),
        ),
        (
            "embedded ICC".to_owned(),
            match report.icc_bytes {
                Some(n) => format!("{n} bytes"),
                None => "none".to_owned(),
            },
        ),
        (
            "display transform".to_owned(),
            report.transform.label().to_owned(),
        ),
    ];
    if let Some(warning) = &report.warning {
        rows.push(("warning".to_owned(), warning.clone()));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(fill: u16, color: ColorDescription) -> RgbImage {
        RgbImage::with_color(2, 2, vec![fill; 2 * 2 * 3], color).expect("valid buffer")
    }

    fn profile(colorants: [[f64; 3]; 3]) -> Vec<u8> {
        use gamut_icc::{
            ColorSpace, Curve, DeviceClass, ProfileHeader, Signature, Tag, TagData, U8Fixed8,
            XyzNumber,
        };
        let xyz = |v: [f64; 3]| TagData::Xyz(vec![XyzNumber::from_f64(v)]);
        let trc = TagData::Curve(Curve::Gamma(U8Fixed8(0x0238)));
        IccProfile {
            header: ProfileHeader::new(DeviceClass::Display, ColorSpace::Rgb),
            tags: vec![
                Tag::new(Signature(*b"rXYZ"), xyz(colorants[0])),
                Tag::new(Signature(*b"gXYZ"), xyz(colorants[1])),
                Tag::new(Signature(*b"bXYZ"), xyz(colorants[2])),
                Tag::new(Signature(*b"rTRC"), trc.clone()),
                Tag::new(Signature(*b"gTRC"), trc.clone()),
                Tag::new(Signature(*b"bTRC"), trc),
            ],
        }
        .to_bytes()
        .expect("fixture serialises")
    }

    /// Adobe RGB (1998), D50-adapted.
    const ADOBE_RGB: [[f64; 3]; 3] = [
        [0.609_74, 0.311_11, 0.019_47],
        [0.205_28, 0.625_67, 0.060_87],
        [0.149_19, 0.063_22, 0.744_57],
    ];

    #[test]
    fn srgb_source_needs_no_transform() {
        let (rgba, report) = to_display_rgba(
            &image(0xFFFF, ColorDescription::SRGB),
            &ImageMetadata::default(),
        );
        assert_eq!(report.transform, Transform::None);
        assert!(report.warning.is_none());
        assert_eq!(rgba.len(), 2 * 2 * 4);
        assert_eq!(&rgba[..4], &[255, 255, 255, 255]);
    }

    #[test]
    fn linear_source_gets_the_srgb_oetf() {
        // Linear 0.5 encodes to roughly 0.74 — that gap is the whole point.
        let (rgba, report) = to_display_rgba(
            &image(0x8000, ColorDescription::LINEAR_SRGB),
            &ImageMetadata::default(),
        );
        assert_eq!(report.transform, Transform::Tagged);
        assert!(
            rgba[0] > 180,
            "linear 0.5 should encode well above 128, got {}",
            rgba[0]
        );
    }

    #[test]
    fn wide_gamut_without_a_profile_is_converted() {
        let samples = [0x4000, 0xC000, 0x4000].repeat(2 * 2);
        let source = RgbImage::with_color(2, 2, samples, ColorDescription::DISPLAY_P3)
            .expect("valid buffer");
        let (rgba, report) = to_display_rgba(&source, &ImageMetadata::default());
        assert_eq!(report.transform, Transform::Tagged);
        assert!(report.warning.is_none(), "got: {:?}", report.warning);
        // The same color needs less red and more green in the smaller sRGB gamut.
        assert!(rgba[0] < 0x40 && rgba[1] > 0xC0, "got: {:?}", &rgba[..4]);
    }

    /// BT.2020 primaries with the PQ transfer, which has no single right
    /// conversion to sRGB.
    fn pq() -> ColorDescription {
        ColorDescription::from_code_points(9, 16).expect("known code points")
    }

    #[test]
    fn hdr_warns_rather_than_failing() {
        let (rgba, report) = to_display_rgba(&image(0x8000, pq()), &ImageMetadata::default());
        assert_eq!(rgba, [0x80, 0x80, 0x80, 0xFF].repeat(2 * 2), "still drawn");
        assert_eq!(report.transform, Transform::AssumedSrgb);
        assert!(report.warning.is_some(), "a caveat must be recorded");
    }

    /// The load-bearing case: an ICC-authoritative source is transformed
    /// through gamut-cmm rather than shown as-is.
    #[test]
    fn icc_authoritative_source_goes_through_gamut_cmm() {
        let metadata = ImageMetadata {
            icc_profile: Some(profile(ADOBE_RGB)),
            ..ImageMetadata::default()
        };
        let (rgba, report) =
            to_display_rgba(&image(0x8000, ColorDescription::UNSPECIFIED), &metadata);
        assert_eq!(
            report.transform,
            Transform::Icc,
            "warning was: {:?}",
            report.warning
        );
        assert!(report.warning.is_none());
        assert_eq!(rgba.len(), 2 * 2 * 4);
        // Adobe RGB's wider primaries put a mid grey at a different sRGB value
        // than a straight pass-through would.
        assert_ne!(
            rgba[0], 0x80,
            "a real transform must change the sample, not pass it through"
        );
    }

    #[test]
    fn unparsable_profile_falls_back_with_a_warning() {
        let metadata = ImageMetadata {
            icc_profile: Some(b"not a profile".to_vec()),
            ..ImageMetadata::default()
        };
        let (rgba, report) =
            to_display_rgba(&image(0x8000, ColorDescription::UNSPECIFIED), &metadata);
        assert_eq!(rgba.len(), 2 * 2 * 4);
        assert_eq!(report.transform, Transform::AssumedSrgb);
        assert!(report.warning.is_some());
    }

    /// An AVIF whose code points rawshift does not model arrives like this.
    #[test]
    fn an_unknown_colour_space_is_not_reported_as_srgb() {
        let (rgba, report) = to_display_rgba(
            &image(0x8000, ColorDescription::UNSPECIFIED),
            &ImageMetadata::default(),
        );
        assert_eq!(rgba, [0x80, 0x80, 0x80, 0xFF].repeat(2 * 2), "still drawn");
        assert_eq!(report.transform, Transform::AssumedSrgb);
        let rows = describe(&report);
        assert!(
            rows.contains(&(
                "display transform".to_owned(),
                "none (assumed sRGB)".to_owned()
            )),
            "got: {rows:?}"
        );
        assert!(rows.iter().any(|(key, _)| key == "warning"));
    }

    #[test]
    fn the_destination_srgb_profile_links() {
        let srgb = rawshift_image::core::IccProfile::srgb();
        let parsed = IccProfile::parse(srgb.as_bytes()).expect("parses");
        gamut_cmm::link::pcs_to_device(&parsed, RenderingIntent::MediaRelativeColorimetric)
            .expect("the destination profile must link, or nothing can be displayed");
    }

    #[test]
    fn describe_reports_the_warning_when_there_is_one() {
        let (_, report) = to_display_rgba(&image(0, pq()), &ImageMetadata::default());
        let rows = describe(&report);
        assert!(rows.iter().any(|(k, _)| k == "warning"));
        assert!(
            rows.iter()
                .any(|(k, v)| k == "CICP code points" && v == "primaries 9, transfer 16")
        );
    }
}
