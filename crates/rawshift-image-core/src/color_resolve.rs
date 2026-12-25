//! Colour spaces in containers: resolving what one declared, and choosing what
//! an encoder declares.
//!
//! Every standard decoder produces RGB, but *which* RGB is a property of the
//! source container, not of the decoder. This module turns the two things a
//! container can say — a CICP code-point pair, and an embedded ICC profile —
//! into the [`ColorDescription`] tag carried by [`RgbImage`](crate::RgbImage).
//!
//! # Precedence
//!
//! 1. A CICP pair that gamut-color models is used directly.
//! 2. Otherwise an embedded ICC profile is inspected:
//!    - a `cicp` tag inside the profile (ICC.1:2022 §10.3) is used directly;
//!    - a matrix/TRC profile with BT.709, Display P3, or BT.2020 colorants and
//!      an sRGB, BT.709-family, or linear curve resolves to that pair;
//!    - anything else resolves to [`ColorDescription::UNSPECIFIED`].
//! 3. With no profile, a pair that gamut-color does not model resolves to
//!    [`ColorDescription::UNSPECIFIED`], and no declaration at all to
//!    [`ColorDescription::SRGB`], the default of the delivery formats.
//!
//! That is PNG's order, where `cICP` outranks `iCCP`. HEIF has the opposite
//! one: a profile outranks the `nclx` pair beside it, so the AVIF and HEIC
//! decoders pass the pair only when there is no profile.
//!
//! `UNSPECIFIED` is deliberate, not a shortfall. [`ColorDescription`] is a CICP
//! pair, and ICC-authoritative spaces such as Adobe RGB and ProPhoto RGB have no
//! CICP expression; inventing a pair for them would misdescribe the samples. The
//! profile itself is preserved verbatim in
//! [`ImageMetadata::icc_profile`](rawshift_core::metadata::ImageMetadata).

use std::borrow::Cow;

use gamut_color::{linalg, matrix, transfer};
use gamut_icc::{ColorSpace, Curve, IccProfile, KnownTag, TagData};
use rawshift_core::{ColorDescription, ColorPrimaries, TransferCharacteristics};

/// Tolerance for a colorant match.
///
/// Wide enough to accept every sRGB profile in circulation, which disagree by
/// more than rounding: the ICC's own releases put the green colorant's Z at
/// 0.09708, while the HP/Microsoft "sRGB IEC61966-2.1" profile that most
/// encoders (rawshift's own included) embed puts it at 0.09500.
///
/// It stays far from a false positive: the nearest pair of recognised spaces,
/// sRGB and Display P3, differ by 0.079 in the red colorant's X.
const COLORANT_TOLERANCE: f64 = 4e-3;

/// Tolerance for a sampled or parametric tone curve against a known transfer.
///
/// Profiles express the same curve as a parametric function or as a 1024- or
/// 4096-entry table, and those disagree by a few parts in a thousand.
/// Pure-gamma curves do not go through this path — see [`curve_transfer`].
const CURVE_TOLERANCE: f64 = 5e-3;

/// The gamma range accepted as an approximation of the sRGB curve, on BT.709
/// colorants only.
///
/// A `curveType` with a single entry is a pure power law, which is how most v2
/// sRGB profiles approximate the curve — rawshift's own embedded profile uses
/// the `u8Fixed8` value 0x0238 (2.21875). The sRGB curve is not a power law, so
/// this is matched by exponent rather than by sampling.
const SRGB_GAMMA_RANGE: std::ops::RangeInclusive<f64> = 2.1..=2.3;

/// The gamma range accepted as linear.
const LINEAR_GAMMA_RANGE: std::ops::RangeInclusive<f64> = 0.99..=1.01;

/// Points at which a curve is compared against a known transfer.
const CURVE_SAMPLES: [f64; 6] = [0.0, 0.04, 0.25, 0.5, 0.75, 1.0];

/// What a container declared about an image's colour space.
///
/// Both fields record what the *container* said, not what the decoder
/// produced. Build one per decode and pass it to [`resolve_color`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ContainerColor<'a> {
    /// The CICP `(primaries, transfer)` pair, when the container carried one.
    pub cicp: Option<(u16, u16)>,
    /// The embedded ICC profile, unparsed.
    pub icc: Option<&'a [u8]>,
}

/// Resolve the [`ColorDescription`] to tag a decoded image with.
///
/// See the [module documentation](self) for the precedence rules. This never
/// fails: a malformed or unclassifiable ICC profile resolves to
/// [`ColorDescription::UNSPECIFIED`], because a profile rawshift cannot
/// classify is no reason to reject an otherwise good decode.
#[must_use]
pub fn resolve_color(declared: ContainerColor<'_>) -> ColorDescription {
    let unspecified = ColorDescription::UNSPECIFIED;
    // "Unspecified, unspecified" is what a container writes when it has nothing
    // to say, so it must not shadow a profile that does.
    let pair = declared
        .cicp
        .filter(|&pair| pair != unspecified.code_points());
    if let Some((primaries, transfer)) = pair
        && let Some(color) = ColorDescription::from_code_points(primaries, transfer)
    {
        return color;
    }
    match (declared.icc, pair) {
        (Some(icc), _) => IccProfile::parse(icc)
            .ok()
            .and_then(|profile| profile_color(&profile))
            .unwrap_or(unspecified),
        (None, Some(_)) => unspecified,
        (None, None) => ColorDescription::SRGB,
    }
}

/// The CICP pair a profile describes, if there is one.
fn profile_color(profile: &IccProfile) -> Option<ColorDescription> {
    if let Some(TagData::Cicp(cicp)) = profile.get(KnownTag::Cicp)
        && let Some(color) =
            ColorDescription::from_code_points(cicp.color_primaries, cicp.transfer_characteristics)
        && color != ColorDescription::UNSPECIFIED
    {
        return Some(color);
    }
    let primaries = [
        ColorPrimaries::Bt709,
        ColorPrimaries::DisplayP3,
        ColorPrimaries::Bt2020,
    ]
    .into_iter()
    .find(|&primaries| has_colorants(profile, primaries))?;

    let transfer = curve_transfer(profile, KnownTag::RedTrc, primaries)?;
    let agrees = |tag| curve_transfer(profile, tag, primaries) == Some(transfer);
    (agrees(KnownTag::GreenTrc) && agrees(KnownTag::BlueTrc)).then_some(ColorDescription {
        primaries,
        transfer,
    })
}

/// Whether a profile's colorants are those of `primaries`, adapted to the ICC
/// connection space's D50 white.
fn has_colorants(profile: &IccProfile, primaries: ColorPrimaries) -> bool {
    let expected = primaries.chromaticities().and_then(|space| {
        let to_xyz = matrix::rgb_to_xyz_matrix(&space.primaries, space.white)?;
        let adapt = matrix::bradford_adapt(space.white, matrix::D50)?;
        Some(linalg::mat_mul3(&adapt, &to_xyz))
    });
    let Some(expected) = expected else {
        return false;
    };
    [
        KnownTag::RedColorant,
        KnownTag::GreenColorant,
        KnownTag::BlueColorant,
    ]
    .into_iter()
    .enumerate()
    .all(|(channel, tag)| {
        let Some(TagData::Xyz(values)) = profile.get(tag) else {
            return false;
        };
        values.first().is_some_and(|value| {
            value
                .to_f64()
                .iter()
                .zip(&expected)
                .all(|(actual, row)| (actual - row[channel]).abs() <= COLORANT_TOLERANCE)
        })
    })
}

/// The transfer that one tone curve tag of a profile on `primaries` encodes.
fn curve_transfer(
    profile: &IccProfile,
    tag: KnownTag,
    primaries: ColorPrimaries,
) -> Option<TransferCharacteristics> {
    use TransferCharacteristics::{Bt709, Bt2020_10, Linear, Srgb};

    // H.273 gives BT.709 and BT.2020 one curve under separate code points.
    let bt709_family = if primaries == ColorPrimaries::Bt2020 {
        Bt2020_10
    } else {
        Bt709
    };
    let sampled = |eval: &dyn Fn(f64) -> f64| {
        [Srgb, bt709_family, Linear].into_iter().find(|&transfer| {
            transfer::standard_eotf_for(transfer).is_some_and(|eotf| {
                CURVE_SAMPLES
                    .into_iter()
                    .all(|x| (eval(x) - eotf(x)).abs() <= CURVE_TOLERANCE)
            })
        })
    };
    match profile.get(tag)? {
        TagData::Curve(Curve::Gamma(gamma)) => {
            let gamma = gamma.to_f64();
            if LINEAR_GAMMA_RANGE.contains(&gamma) {
                Some(Linear)
            } else if primaries == ColorPrimaries::Bt709 && SRGB_GAMMA_RANGE.contains(&gamma) {
                Some(Srgb)
            } else {
                None
            }
        }
        TagData::Curve(curve) => sampled(&|x| curve.eval(x)),
        TagData::ParametricCurve(curve) => sampled(&|x| curve.eval(x)),
        _ => None,
    }
}

/// The transfer to decode samples tagged `color` with.
///
/// That is the tag's own, except that an unspecified transfer on BT.2020
/// primaries — [`ColorDescription::REC2020`] — means the BT.2020 10-bit curve.
/// BT.2020 defines no other: H.273 gives its 12-bit code point the same one. On
/// other primaries it stays unspecified.
#[must_use]
pub fn effective_transfer(color: ColorDescription) -> TransferCharacteristics {
    match (color.primaries, color.transfer) {
        (ColorPrimaries::Bt2020, TransferCharacteristics::Unspecified) => {
            TransferCharacteristics::Bt2020_10
        }
        (_, transfer) => transfer,
    }
}

/// How an encoder declares the colour space of the samples it writes.
///
/// Choose one with [`declare_color`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclaredColor<'a> {
    /// sRGB, for which every encoder embeds rawshift's own profile.
    Srgb,
    /// The source's ICC profile, to embed verbatim.
    Profile(&'a [u8]),
    /// CICP code points. A container without a field for them takes the
    /// equivalent profile from [`to_icc_profile`](Self::to_icc_profile).
    CodePoints(ColorDescription),
}

/// Choose how to declare samples tagged `color`, given the ICC profile in the
/// image's metadata.
///
/// The profile is used when it describes these samples: when it resolves to
/// `color`, or when `color` is [`ColorDescription::UNSPECIFIED`], which is how a
/// decoder tags a colour space that only a profile can express. Any other
/// profile describes something else — a developed RAW is sRGB while its metadata
/// may hold the camera's profile — and so does one that is not an RGB profile,
/// because the samples always are RGB.
///
/// Without a usable profile, `UNSPECIFIED` samples are assumed to be sRGB.
#[must_use]
pub fn declare_color(color: ColorDescription, icc: Option<&[u8]>) -> DeclaredColor<'_> {
    let is_unspecified = color == ColorDescription::UNSPECIFIED;
    if let Some(bytes) = icc
        && let Ok(profile) = IccProfile::parse(bytes)
        && profile.header.data_color_space == ColorSpace::Rgb
    {
        let describes_samples = profile_color(&profile).is_some_and(|described| {
            described.primaries == color.primaries
                && described.transfer == effective_transfer(color)
        });
        if is_unspecified || describes_samples {
            return DeclaredColor::Profile(bytes);
        }
    }
    if is_unspecified || color == ColorDescription::SRGB {
        DeclaredColor::Srgb
    } else {
        DeclaredColor::CodePoints(color)
    }
}

impl<'a> DeclaredColor<'a> {
    /// The declaration as an ICC profile, given rawshift's sRGB one.
    ///
    /// `None` for code points that no matrix/TRC profile expresses, such as HLG
    /// or unspecified primaries. An encoder with no other field for them then
    /// writes no declaration, and readers assume sRGB. Convert the samples first
    /// to avoid that.
    #[must_use]
    pub fn to_icc_profile(self, srgb: &'a [u8]) -> Option<Cow<'a, [u8]>> {
        match self {
            Self::Srgb => Some(Cow::Borrowed(srgb)),
            Self::Profile(profile) => Some(Cow::Borrowed(profile)),
            Self::CodePoints(color) => {
                let profile = IccProfile::from_cicp(gamut_core::Cicp {
                    color_primaries: color.primaries.code_point(),
                    transfer_characteristics: effective_transfer(color).code_point(),
                    matrix_coefficients: 0,
                    full_range: true,
                })?;
                profile.to_bytes().ok().map(Cow::Owned)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamut_icc::{
        DeviceClass, ParametricCurve, ProfileHeader, S15Fixed16, Signature, Tag, U8Fixed8,
        XyzNumber,
    };

    /// A matrix/TRC profile with one shared tone curve.
    fn profile(colorants: [[f64; 3]; 3], trc: TagData) -> Vec<u8> {
        let xyz = |v: [f64; 3]| TagData::Xyz(vec![XyzNumber::from_f64(v)]);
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
        .expect("hand-built matrix/TRC fixture serialises")
    }

    /// Gamma 2.21875, the value rawshift's own embedded sRGB profile uses.
    fn gamma_22() -> TagData {
        TagData::Curve(Curve::Gamma(U8Fixed8(0x0238)))
    }

    /// An ICC parametric function type 3.
    fn parametric(params: [f64; 5]) -> TagData {
        TagData::ParametricCurve(ParametricCurve {
            function_type: 3,
            params: params
                .iter()
                .map(|v| S15Fixed16((v * 65536.0).round() as i32))
                .collect(),
        })
    }

    fn srgb_curve() -> TagData {
        parametric([2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045])
    }

    fn bt709_curve() -> TagData {
        parametric([1.0 / 0.45, 1.0 / 1.0993, 0.0993 / 1.0993, 1.0 / 4.5, 0.081])
    }

    /// The HP/Microsoft "sRGB IEC61966-2.1" colorants, which rawshift embeds.
    const HP_SRGB: [[f64; 3]; 3] = [
        [0.436_07, 0.222_49, 0.013_92],
        [0.385_15, 0.716_86, 0.095_00],
        [0.143_07, 0.060_61, 0.714_07],
    ];
    /// The ICC's own sRGB colorants.
    const ICC_SRGB: [[f64; 3]; 3] = [
        [0.436_07, 0.222_49, 0.013_92],
        [0.385_15, 0.716_87, 0.097_08],
        [0.143_07, 0.060_61, 0.714_10],
    ];
    /// The colorants of Apple's Display P3 profile.
    const DISPLAY_P3: [[f64; 3]; 3] = [
        [0.515_12, 0.241_20, -0.001_05],
        [0.291_98, 0.692_25, 0.041_89],
        [0.157_10, 0.066_57, 0.784_07],
    ];
    /// BT.2020, D50-adapted.
    const BT2020: [[f64; 3]; 3] = [
        [0.673_46, 0.279_03, -0.001_94],
        [0.165_66, 0.675_34, 0.029_98],
        [0.125_05, 0.045_61, 0.796_86],
    ];
    /// Adobe RGB (1998), D50-adapted.
    const ADOBE_RGB: [[f64; 3]; 3] = [
        [0.609_74, 0.311_11, 0.019_47],
        [0.205_28, 0.625_67, 0.060_87],
        [0.149_19, 0.063_22, 0.744_57],
    ];

    fn resolve(cicp: Option<(u16, u16)>, icc: Option<&[u8]>) -> ColorDescription {
        resolve_color(ContainerColor { cicp, icc })
    }

    #[test]
    fn nothing_declared_defaults_to_srgb() {
        assert_eq!(resolve(None, None), ColorDescription::SRGB);
        assert_eq!(resolve(Some((2, 2)), None), ColorDescription::SRGB);
    }

    #[test]
    fn a_modelled_pair_wins_over_the_profile() {
        let icc = profile(ICC_SRGB, srgb_curve());
        for color in [ColorDescription::DISPLAY_P3, ColorDescription::REC2020] {
            assert_eq!(resolve(Some(color.code_points()), Some(&icc)), color);
        }
    }

    #[test]
    fn a_pair_that_says_nothing_falls_through_to_the_profile() {
        let icc = profile(DISPLAY_P3, srgb_curve());
        for pair in [(2, 2), (250, 250)] {
            assert_eq!(
                resolve(Some(pair), Some(&icc)),
                ColorDescription::DISPLAY_P3
            );
        }
    }

    /// DCI-P3 (primaries 11, transfer 17) is a declaration that is not sRGB.
    #[test]
    fn an_unmodelled_pair_is_not_reported_as_srgb() {
        assert_eq!(resolve(Some((11, 17)), None), ColorDescription::UNSPECIFIED);
    }

    #[test]
    fn profiles_with_a_cicp_expression_are_recognised() {
        let color =
            |primaries, transfer| ColorDescription::from_code_points(primaries, transfer).unwrap();
        let linear = || TagData::Curve(Curve::Identity);
        for (colorants, curve, expected) in [
            (ICC_SRGB, srgb_curve(), ColorDescription::SRGB),
            // rawshift's own profile: other colorants, and a pure gamma.
            (HP_SRGB, gamma_22(), ColorDescription::SRGB),
            (ICC_SRGB, linear(), ColorDescription::LINEAR_SRGB),
            (ICC_SRGB, bt709_curve(), color(1, 1)),
            (DISPLAY_P3, srgb_curve(), ColorDescription::DISPLAY_P3),
            (DISPLAY_P3, linear(), color(12, 8)),
            (BT2020, bt709_curve(), color(9, 14)),
        ] {
            assert_eq!(resolve(None, Some(&profile(colorants, curve))), expected);
        }
    }

    #[test]
    fn profiles_without_a_cicp_expression_are_unspecified() {
        for icc in [
            profile(ADOBE_RGB, gamma_22()),
            // A pure gamma stands for the sRGB curve on sRGB's primaries only.
            profile(DISPLAY_P3, gamma_22()),
            b"not a profile".to_vec(),
        ] {
            assert_eq!(resolve(None, Some(&icc)), ColorDescription::UNSPECIFIED);
        }
    }

    #[test]
    fn a_cicp_tag_in_the_profile_is_read() {
        let pq = gamut_core::Cicp {
            color_primaries: 9,
            transfer_characteristics: 16,
            matrix_coefficients: 0,
            full_range: true,
        };
        let icc = IccProfile::from_cicp(pq).unwrap().to_bytes().unwrap();
        assert_eq!(resolve(None, Some(&icc)).code_points(), (9, 16));
    }

    #[test]
    fn a_profile_is_embedded_only_when_it_describes_the_samples() {
        let srgb = profile(ICC_SRGB, srgb_curve());
        let p3 = profile(DISPLAY_P3, srgb_curve());
        let bt2020 = profile(BT2020, bt709_curve());
        let adobe = profile(ADOBE_RGB, gamma_22());
        for (color, icc) in [
            (ColorDescription::SRGB, &srgb),
            (ColorDescription::DISPLAY_P3, &p3),
            // Its transfer is unspecified, and read as the profile's.
            (ColorDescription::REC2020, &bt2020),
            (ColorDescription::UNSPECIFIED, &adobe),
        ] {
            assert_eq!(declare_color(color, Some(icc)), DeclaredColor::Profile(icc));
        }
        for other in [None, Some(adobe.as_slice()), Some(b"junk")] {
            assert_eq!(
                declare_color(ColorDescription::SRGB, other),
                DeclaredColor::Srgb
            );
            for color in [
                ColorDescription::DISPLAY_P3,
                ColorDescription::REC2020,
                ColorDescription::LINEAR_SRGB,
            ] {
                assert_eq!(
                    declare_color(color, other),
                    DeclaredColor::CodePoints(color)
                );
            }
        }
    }

    /// A greyscale source decodes to RGB samples, which its profile cannot
    /// describe.
    #[test]
    fn a_profile_that_is_not_rgb_or_not_readable_is_not_embedded() {
        let gray = IccProfile {
            header: ProfileHeader::new(DeviceClass::Display, ColorSpace::Gray),
            tags: vec![Tag::new(Signature(*b"kTRC"), gamma_22())],
        }
        .to_bytes()
        .unwrap();
        for icc in [None, Some(gray.as_slice()), Some(b"junk")] {
            assert_eq!(
                declare_color(ColorDescription::UNSPECIFIED, icc),
                DeclaredColor::Srgb
            );
        }
    }

    #[test]
    fn code_points_become_an_equivalent_profile() {
        let to_profile = |color| DeclaredColor::CodePoints(color).to_icc_profile(b"srgb");
        for (color, expected) in [
            (ColorDescription::DISPLAY_P3, (12, 13)),
            (ColorDescription::REC2020, (9, 14)),
        ] {
            let icc = to_profile(color).unwrap();
            assert_eq!(resolve(None, Some(&icc)).code_points(), expected);
        }
        let hlg = ColorDescription::from_code_points(9, 18).unwrap();
        assert_eq!(to_profile(hlg), None);
        let srgb = DeclaredColor::Srgb.to_icc_profile(b"srgb");
        assert_eq!(srgb.as_deref(), Some(&b"srgb"[..]));
    }
}
