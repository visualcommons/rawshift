//! HDR to SDR conversion.
//!
//! [`convert_hdr_to_srgb`] fits a PQ or HLG image into sRGB. It is a separate call
//! from [`convert_to_srgb`](super::convert_to_srgb), which refuses such an image,
//! so that nobody gets tone mapping without asking for it.

use gamut_color::linalg::matvec3;
use gamut_color::matrix::rgb_to_xyz_matrix;
use gamut_color::transfer::srgb_oetf;
use gamut_core::luminance::HDR_REFERENCE_WHITE_NITS;
use gamut_tonemap::{ApplyMode, Bt2390, HdrToSdr, ToneMapper};
use rayon::prelude::*;

use super::color::linear_to_srgb_matrix;
use crate::core::{ColorDescription, ColorPrimaries, RgbImage, TransferCharacteristics};
use crate::error::{RawError, RawResult};

/// Luminances [`convert_hdr_to_srgb`] maps between, in cd/m² (nits).
///
/// Both must lie in `(0, 10000]`, the range PQ encodes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HdrToSrgbOptions {
    /// The brightest luminance of the content. It becomes `target_nits`, and
    /// anything brighter is clipped to it. Default: `1000`.
    ///
    /// For PQ, set it to the peak of the mastering display or the content light
    /// level (MaxCLL) where the file states one. For HLG, whose signal is relative,
    /// it is the nominal peak of the display the signal is rendered for, which also
    /// sets the HLG system gamma; `1000` is the reference display of BT.2100.
    pub peak_nits: f32,
    /// The luminance sRGB white stands for. Default: `203`, the HDR reference white
    /// of Report ITU-R BT.2408.
    ///
    /// With the default, the shadows and midtones of the HDR image keep their
    /// brightness relative to its diffuse white. A lower value gives a brighter
    /// image with more strongly compressed highlights; `100` is the classic SDR
    /// reference white.
    ///
    /// Content is never brightened to reach the target: with `peak_nits` below
    /// `target_nits` there is no compression, and the peak is darker than sRGB white.
    pub target_nits: f32,
}

impl Default for HdrToSrgbOptions {
    fn default() -> Self {
        Self {
            peak_nits: 1000.0,
            target_nits: HDR_REFERENCE_WHITE_NITS as f32,
        }
    }
}

/// Tone map a PQ or HLG [`RgbImage`] into sRGB, in place.
///
/// 1. The signal becomes display light in cd/m². For HLG that includes the BT.2100
///    system gamma for a display of [`peak_nits`](HdrToSrgbOptions::peak_nits).
/// 2. The BT.2390 EETF compresses `[0, peak_nits]` into
///    `[0, target_nits]`. It is applied to the largest channel of each pixel and
///    scales all three alike, which keeps their ratios. Shadows and midtones below its
///    knee are untouched.
/// 3. The result is converted to sRGB primaries in linear light, clipped to the
///    sRGB gamut as [`convert_to_srgb`](super::convert_to_srgb) does, and encoded.
///
/// On success the image's color description is updated to `SRGB`.
///
/// # Errors
///
/// The image is unchanged on error.
///
/// - [`RawError::Unsupported`] if the image is not tagged as PQ or HLG, or if its
///   primaries are unspecified.
/// - [`RawError::Gamut`] if a luminance in `options` is out of range.
///
/// # Example
///
/// ```
/// use rawshift_image::core::{ColorDescription, RgbImage};
/// use rawshift_image::transforms::{HdrToSrgbOptions, convert_hdr_to_srgb};
///
/// // BT.2020 primaries (9) with PQ (16).
/// let hdr10 = ColorDescription::from_code_points(9, 16).unwrap();
/// let mut image = RgbImage::with_color(1, 1, vec![38000, 30000, 20000], hdr10)?;
/// let options = HdrToSrgbOptions {
///     peak_nits: 4000.0,
///     ..Default::default()
/// };
/// convert_hdr_to_srgb(&mut image, &options)?;
/// assert_eq!(image.color(), ColorDescription::SRGB);
/// # Ok::<(), rawshift_image::error::RawError>(())
/// ```
pub fn convert_hdr_to_srgb(image: &mut RgbImage, options: &HdrToSrgbOptions) -> RawResult<()> {
    let color = image.color();
    let unsupported = || {
        RawError::Unsupported(format!(
            "HDR to sRGB conversion from {} {:?}",
            color.name(),
            color.code_points()
        ))
    };
    let invalid = |source| RawError::gamut("HDR to sRGB conversion", source);

    let to_srgb = linear_to_srgb_matrix(color.primaries).ok_or_else(unsupported)?;
    let eetf = Bt2390::new(options.peak_nits, options.target_nits)
        .and_then(|eetf| eetf.mapper(ApplyMode::MaxRgb))
        .map_err(invalid)?;
    match color.transfer {
        TransferCharacteristics::Pq => {
            let convert = to_linear_sdr(TransferCharacteristics::Pq, eetf, options);
            apply(image, &convert.map_err(invalid)?, &to_srgb);
        }
        TransferCharacteristics::Hlg => {
            let mapper = HlgDisplayLight {
                luminance: luminance_weights(color.primaries).ok_or_else(unsupported)?,
                peak: f64::from(options.peak_nits),
                gamma: hlg_system_gamma(f64::from(options.peak_nits)),
                display: eetf,
            };
            let convert = to_linear_sdr(TransferCharacteristics::Hlg, mapper, options)
                .and_then(|convert| convert.with_hlg_peak(options.peak_nits));
            apply(image, &convert.map_err(invalid)?, &to_srgb);
        }
        _ => return Err(unsupported()),
    }
    image.set_color(ColorDescription::SRGB);
    Ok(())
}

/// The conversion from a `source` signal to linear light on the source's primaries,
/// where `1.0` is the target luminance. `mapper` works in cd/m² on both sides.
fn to_linear_sdr<M: ToneMapper>(
    source: TransferCharacteristics,
    mapper: M,
    options: &HdrToSrgbOptions,
) -> gamut_core::Result<HdrToSdr<M>> {
    HdrToSdr::new(source, mapper)?
        .with_target(TransferCharacteristics::Linear)?
        .with_reference_white(1.0)?
        .with_output_white(options.target_nits)
}

/// Run `convert` over every pixel, then convert to sRGB primaries, clip, and encode.
fn apply<M: ToneMapper + Sync>(
    image: &mut RgbImage,
    convert: &HdrToSdr<M>,
    to_srgb: &[[f64; 3]; 3],
) {
    /// Samples per parallel task: a whole number of pixels.
    const TASK: usize = 3 * 4096;

    image.data_mut().par_chunks_mut(TASK).for_each(|task| {
        for pixel in task.as_chunks_mut::<3>().0 {
            let linear = convert.convert_rgb(pixel.map(|v| f32::from(v) / 65535.0));
            *pixel = matvec3(to_srgb, linear.map(f64::from))
                .map(|v| (srgb_oetf(v.clamp(0.0, 1.0)) * 65535.0).round() as u16);
        }
    });
}

/// Turns the scene light of an HLG signal into display light for the mapper behind it.
///
/// `HdrToSdr` hands a mapper HLG scene light scaled to the display's peak, and leaves
/// the BT.2100 OOTF to a mapper that needs display light, as the EETF does:
/// `F = L_W · Y^(γ − 1) · E`, with `Y` the luminance of the scene-light pixel `E`.
struct HlgDisplayLight<M> {
    /// Weight of each linear channel in the luminance.
    luminance: [f64; 3],
    /// `L_W`, in cd/m².
    peak: f64,
    /// `γ`.
    gamma: f64,
    display: M,
}

impl<M: ToneMapper> ToneMapper for HlgDisplayLight<M> {
    fn map_rgb(&self, rgb: [f32; 3]) -> [f32; 3] {
        let scene = rgb.map(f64::from);
        let [r, g, b] = self.luminance;
        let y = (r * scene[0] + g * scene[1] + b * scene[2]) / self.peak;
        // Black stays black: a gamma below 1 would raise 0 to a negative power.
        let gain = if y > 0.0 {
            y.powf(self.gamma - 1.0)
        } else {
            0.0
        };
        self.display.map_rgb(scene.map(|v| (v * gain) as f32))
    }
}

/// The HLG system gamma for a display of `peak` cd/m², in the extended form of Report
/// ITU-R BT.2390, which holds for any peak: `γ = 1.2 · 1.111^log2(L_W / 1000)`.
fn hlg_system_gamma(peak: f64) -> f64 {
    1.2 * 1.111_f64.powf((peak / 1000.0).log2())
}

/// The weight of each linear RGB channel in the luminance, or `None` when the
/// primaries are unspecified.
fn luminance_weights(primaries: ColorPrimaries) -> Option<[f64; 3]> {
    let source = primaries.chromaticities()?;
    Some(rgb_to_xyz_matrix(&source.primaries, source.white)?[1])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transforms::convert_to_srgb;

    const PQ: u16 = 16;
    const HLG: u16 = 18;
    const BT2020: u16 = 9;
    const P3: u16 = 12;

    fn tag(primaries: u16, transfer: u16) -> ColorDescription {
        ColorDescription::from_code_points(primaries, transfer).unwrap()
    }

    fn nits(peak_nits: f32, target_nits: f32) -> HdrToSrgbOptions {
        HdrToSrgbOptions {
            peak_nits,
            target_nits,
        }
    }

    fn converted(color: ColorDescription, pixel: [u16; 3], options: &HdrToSrgbOptions) -> [u16; 3] {
        let mut image = RgbImage::with_color(1, 1, pixel.to_vec(), color).unwrap();
        convert_hdr_to_srgb(&mut image, options).unwrap();
        assert_eq!(image.color(), ColorDescription::SRGB);
        [image.data()[0], image.data()[1], image.data()[2]]
    }

    /// Allows for the `f32` signal and mapper, and for H.273's rounded HLG constants.
    fn assert_near(got: [u16; 3], want: [u16; 3], what: &str) {
        assert!(
            got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 2),
            "{what}: got {got:?}, want {want:?}"
        );
    }

    #[test]
    fn defaults_are_the_documented_luminances() {
        assert_eq!(HdrToSrgbOptions::default(), nits(1000.0, 203.0));
    }

    // The expected values of the next three tests come from a script that shares no code
    // with rawshift or gamut. It evaluates ST 2084, the HLG inverse OETF and OOTF of
    // BT.2100, the EETF of BT.2408 Annex 5, the matrices from the chromaticities, and
    // the sRGB curve, in double precision.

    #[test]
    fn pq_greys_match_reference_values() {
        // The PQ signals of 1, 26, 203, 1000, and 4000 cd/m².
        let signals = [9827, 24905, 38055, 49271, 59150];
        for (peak, target, expected) in [
            (1000.0, 203.0, [3951, 25760, 58850, 65535, 65535]),
            (1000.0, 100.0, [6544, 35837, 62024, 65535, 65535]),
            (4000.0, 203.0, [3951, 25760, 53435, 64197, 65535]),
            // A peak below the target is clipped to, not stretched.
            (100.0, 203.0, [3951, 25760, 47871, 47871, 47871]),
        ] {
            for (signal, want) in signals.into_iter().zip(expected) {
                let got = converted(tag(BT2020, PQ), [signal; 3], &nits(peak, target));
                assert_near(got, [want; 3], &format!("{signal} at {peak} to {target}"));
            }
        }
    }

    #[test]
    fn hlg_greys_match_reference_values() {
        // The signals 10 %, 38 %, 50 %, 75 %, and 100 %.
        let signals = [6554, 24903, 32768, 49151, 65535];
        for (peak, target, expected) in [
            (1000.0, 203.0, [4153, 25873, 35182, 58859, 65535]),
            (1000.0, 100.0, [6816, 35988, 46699, 62029, 65535]),
            (400.0, 203.0, [4066, 20901, 27510, 47861, 65535]),
            // A system gamma below 1.
            (100.0, 203.0, [3291, 14065, 17836, 28628, 47871]),
        ] {
            for (signal, want) in signals.into_iter().zip(expected) {
                let got = converted(tag(BT2020, HLG), [signal; 3], &nits(peak, target));
                assert_near(got, [want; 3], &format!("{signal} at {peak} to {target}"));
            }
        }
    }

    #[test]
    fn colors_match_reference_values() {
        let default = HdrToSrgbOptions::default();
        let bright = nits(4000.0, 100.0);
        let orange = [38000, 30000, 20000];
        let highlight = [52000, 48000, 44000];
        for (color, pixel, options, want) in [
            (tag(BT2020, PQ), orange, default, [65535, 29111, 6066]),
            (tag(BT2020, PQ), highlight, bright, [65535, 48776, 37363]),
            (tag(BT2020, HLG), orange, default, [45878, 31092, 20026]),
            (tag(BT2020, HLG), orange, bright, [59994, 40991, 26767]),
            (tag(P3, PQ), orange, default, [62683, 32451, 7346]),
            (tag(P3, HLG), orange, default, [42418, 31790, 20243]),
            (tag(P3, HLG), highlight, bright, [65314, 55056, 47474]),
        ] {
            let got = converted(color, pixel, &options);
            assert_near(got, want, &format!("{} {pixel:?}", color.name()));
        }
    }

    /// Report ITU-R BT.2408 Table 1 puts HDR reference white, 203 cd/m², at 58 % PQ and
    /// at 75 % HLG on a 1000 cd/m² display, so both signals must give one result.
    #[test]
    fn pq_and_hlg_agree_on_reference_white() {
        let default = HdrToSrgbOptions::default();
        let [pq, ..] = converted(tag(BT2020, PQ), [38010; 3], &default);
        let [hlg, ..] = converted(tag(BT2020, HLG), [49151; 3], &default);
        // The Report rounds the signals to whole percents.
        assert!(pq.abs_diff(hlg) < 200, "PQ {pq}, HLG {hlg}");
    }

    #[test]
    fn neutrals_stay_neutral_and_ordered() {
        // 13108 pixels from black to white, which is more than one parallel task.
        let grays: Vec<u16> = (0..=u16::MAX).step_by(5).flat_map(|v| [v; 3]).collect();
        for transfer in [PQ, HLG] {
            let mut image =
                RgbImage::with_color(13108, 1, grays.clone(), tag(BT2020, transfer)).unwrap();
            convert_hdr_to_srgb(&mut image, &HdrToSrgbOptions::default()).unwrap();
            let pixels = image.data().as_chunks::<3>().0;
            // The matrix rows sum to 1 only within rounding.
            assert!(
                pixels
                    .iter()
                    .all(|&[r, g, b]| r.abs_diff(g) <= 1 && g.abs_diff(b) <= 1)
            );
            assert!(
                pixels
                    .windows(2)
                    .all(|p| p[0][1].saturating_sub(p[1][1]) <= 1)
            );
            assert_eq!(pixels[0], [0; 3]);
            assert_eq!(pixels[13107], [65535; 3]);
        }
    }

    #[test]
    fn refusals_leave_the_image_unchanged() {
        let default = HdrToSrgbOptions::default();
        let pixel = [40000u16, 30000, 20000];
        let refused = |color, options: &HdrToSrgbOptions| {
            let mut image = RgbImage::with_color(1, 1, pixel.to_vec(), color).unwrap();
            let error = convert_hdr_to_srgb(&mut image, options).unwrap_err();
            assert_eq!((image.data(), image.color()), (&pixel[..], color));
            error
        };
        // SDR images, and HDR ones with unspecified primaries.
        for color in [
            ColorDescription::SRGB,
            ColorDescription::LINEAR_SRGB,
            ColorDescription::REC2020,
            ColorDescription::UNSPECIFIED,
            tag(2, PQ),
            tag(2, HLG),
        ] {
            let error = refused(color, &default);
            assert!(matches!(error, RawError::Unsupported(_)), "got: {error}");
        }
        for transfer in [PQ, HLG] {
            for bad in [0.0, -1.0, 10_001.0, f32::INFINITY, f32::NAN] {
                for options in [nits(bad, 203.0), nits(1000.0, bad)] {
                    let error = refused(tag(BT2020, transfer), &options);
                    assert!(matches!(error, RawError::Gamut { .. }), "got: {error}");
                }
            }
        }
    }

    #[test]
    fn convert_to_srgb_still_refuses_hdr() {
        for transfer in [PQ, HLG] {
            let mut image =
                RgbImage::with_color(1, 1, vec![40000; 3], tag(BT2020, transfer)).unwrap();
            let error = convert_to_srgb(&mut image).unwrap_err();
            assert!(matches!(error, RawError::Unsupported(_)), "got: {error}");
        }
    }
}
