//! ICC profile handling for image export.
//!
//! The profile bytes themselves are built and validated with `gamut-icc` (the
//! upstream home for ICC parsing/serialization); every format embeds them
//! through its gamut encoder.

/// Embedded ICC profile data.
#[derive(Debug, Clone)]
pub struct IccProfile {
    data: Vec<u8>,
}

impl IccProfile {
    /// Create an sRGB ICC profile.
    ///
    /// This is a minimal sRGB profile suitable for embedding in most images.
    /// The profile is based on the sRGB IEC61966-2.1 specification.
    pub fn srgb() -> Self {
        Self {
            data: build_srgb_profile(),
        }
    }

    /// Create an ICC profile from raw bytes.
    #[allow(dead_code)]
    pub fn from_bytes(data: Vec<u8>) -> Self {
        Self { data }
    }

    /// Get the ICC profile bytes.
    #[allow(dead_code)]
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Check if this is a valid ICC profile.
    ///
    /// Validates by parsing the profile with `gamut-icc` (header, tag table,
    /// and every tag's element data).
    #[allow(dead_code)]
    pub fn is_valid(&self) -> bool {
        gamut_icc::IccProfile::parse(&self.data).is_ok()
    }
}

/// Build the minimal sRGB profile bytes from gamut-icc typed parts.
///
/// A v2.1 display profile carrying the sRGB colorants under the D50 PCS
/// (chromatically adapted, the exact `s15Fixed16` encodings the previous
/// hand-rolled profile used), a shared gamma-2.2 tone curve (`u8Fixed8`
/// `0x0238`), a description, and a copyright tag.
fn build_srgb_profile() -> Vec<u8> {
    use gamut_icc::{
        ColorSpace, Curve, DeviceClass, IccProfile as GamutIccProfile, ProfileHeader,
        ProfileVersion, S15Fixed16, Signature, Tag, TagData, TextDescription, U8Fixed8, XyzNumber,
    };

    let xyz = |x: i32, y: i32, z: i32| {
        TagData::Xyz(vec![XyzNumber {
            x: S15Fixed16(x),
            y: S15Fixed16(y),
            z: S15Fixed16(z),
        }])
    };
    // Gamma 2.2 approximation as u8Fixed8 (0x0238 ≈ 2.21875).
    let trc = TagData::Curve(Curve::Gamma(U8Fixed8(0x0238)));

    let mut header = ProfileHeader::new(DeviceClass::Display, ColorSpace::Rgb);
    // v2.1, matching the widest-compatibility profile this crate always
    // embedded (v2 uses the `desc`/`text` element types below).
    header.version = ProfileVersion {
        major: 2,
        minor: 1,
        bugfix: 0,
    };
    // `ProfileHeader::new` already sets the mandated D50 PCS illuminant.
    debug_assert_eq!(header.pcs_illuminant, XyzNumber::D50);

    let profile = GamutIccProfile {
        header,
        tags: vec![
            Tag::new(
                Signature(*b"desc"),
                TagData::TextDescription(TextDescription {
                    ascii: "sRGB".into(),
                    unicode_language: 0,
                    unicode: String::new(),
                    script_code: 0,
                    macintosh: Vec::new(),
                }),
            ),
            Tag::new(Signature(*b"cprt"), TagData::Text("Public Domain".into())),
            // Media white point: D50 (ICC PCS standard).
            Tag::new(
                Signature(*b"wtpt"),
                xyz(0x0000_F6D6, 0x0001_0000, 0x0000_D32D),
            ),
            // sRGB colorants, D50-adapted.
            Tag::new(
                Signature(*b"rXYZ"),
                xyz(0x0000_6FA2, 0x0000_38F5, 0x0000_0390),
            ),
            Tag::new(
                Signature(*b"gXYZ"),
                xyz(0x0000_6299, 0x0000_B786, 0x0000_1852),
            ),
            Tag::new(
                Signature(*b"bXYZ"),
                xyz(0x0000_24A0, 0x0000_0F84, 0x0000_B6CF),
            ),
            Tag::new(Signature(*b"rTRC"), trc.clone()),
            Tag::new(Signature(*b"gTRC"), trc.clone()),
            Tag::new(Signature(*b"bTRC"), trc),
        ],
    };

    // The model above is fixed, spec-valid data; serialization can only fail
    // on hand-built invariant violations (duplicate signatures, contradictory
    // LUT shapes), none of which apply here.
    profile
        .to_bytes()
        .expect("static sRGB profile must serialize")
}

impl Default for IccProfile {
    fn default() -> Self {
        Self::srgb()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_srgb_profile_valid() {
        let profile = IccProfile::srgb();
        assert!(profile.is_valid(), "sRGB profile should be valid");
    }

    #[test]
    fn test_srgb_profile_size() {
        let profile = IccProfile::srgb();
        let bytes = profile.as_bytes();
        // Minimal sRGB profile should be ~300-600 bytes
        assert!(
            bytes.len() > 200,
            "sRGB profile should be at least 200 bytes, got {}",
            bytes.len()
        );
        assert!(
            bytes.len() < 2000,
            "sRGB profile should be under 2KB, got {}",
            bytes.len()
        );
    }

    #[test]
    fn test_srgb_profile_header() {
        let profile = IccProfile::srgb();
        let bytes = profile.as_bytes();

        // Check magic 'acsp' at offset 36
        assert_eq!(&bytes[36..40], b"acsp", "ICC magic should be 'acsp'");

        // Check profile version (2.1.0.0)
        assert_eq!(bytes[8], 2, "Major version should be 2");
        assert_eq!(bytes[9], 0x10, "Minor version should be 1.0");

        // Check device class 'mntr' at offset 12
        assert_eq!(&bytes[12..16], b"mntr", "Device class should be 'mntr'");

        // Check color space 'RGB ' at offset 16
        assert_eq!(&bytes[16..20], b"RGB ", "Color space should be 'RGB '");
    }

    #[test]
    fn test_srgb_profile_content() {
        // The typed values must survive a parse round-trip with the exact
        // fixed-point encodings the previous hand-rolled profile carried.
        use gamut_icc::{KnownTag, S15Fixed16, TagData};

        let parsed = gamut_icc::IccProfile::parse(IccProfile::srgb().as_bytes()).expect("parse");
        match parsed.get(KnownTag::RedColorant) {
            Some(TagData::Xyz(v)) => {
                assert_eq!(v[0].x, S15Fixed16(0x0000_6FA2));
                assert_eq!(v[0].y, S15Fixed16(0x0000_38F5));
                assert_eq!(v[0].z, S15Fixed16(0x0000_0390));
            }
            other => panic!("rXYZ must be an XYZ tag, got {other:?}"),
        }
        match parsed.get(KnownTag::MediaWhitePoint) {
            Some(TagData::Xyz(v)) => {
                assert_eq!(v[0].y, S15Fixed16(0x0001_0000));
            }
            other => panic!("wtpt must be an XYZ tag, got {other:?}"),
        }
        assert!(
            matches!(parsed.get(KnownTag::RedTrc), Some(TagData::Curve(_))),
            "rTRC must be a curve tag"
        );
    }

    #[test]
    fn test_profile_from_bytes() {
        let fake_profile = vec![0u8; 100];
        let profile = IccProfile::from_bytes(fake_profile);
        assert!(!profile.is_valid(), "Fake profile should not be valid");
    }
}
