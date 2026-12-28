//! Safe parsing, framing, and error mapping shared by the platform hardware-decode backends.
//!
//! Each backend consumes a different subset of this module, because the
//! platform APIs sit at different levels. VAAPI is a slice-level API, so it
//! needs everything down to slice headers, tile groups and the
//! `build_*_param` builders. VideoToolbox takes the configuration record and
//! the coded sample almost as-is, so it only needs `hvcC`/`av1C` parsing, NAL
//! classification and the AV1 sequence header — it lets the framework do the
//! rest. The unused remainder is therefore expected rather than dead, and the
//! allow below keeps `-D warnings` builds honest for every backend selection
//! without scattering per-item `cfg`s that would couple this module to the
//! backend list.
#![allow(dead_code)]

pub(crate) mod av1;
pub(crate) mod bits;
pub(crate) mod dpb;
pub(crate) mod h264;
pub(crate) mod hevc;

use crate::{DecodeLimits, HwCodec, HwDecodeError};

/// The most slices that a picture can have. Each takes buffers of up to 3 kB, whatever its own
/// size. HEVC allows 600, and H.264 one for each macroblock, of which 1080p has 8160.
const MOST_SLICES: usize = 8192;
const TOO_MANY_SLICES: bits::HeaderError = bits::OutOfScope("a picture of more than 8192 slices");

/// Shorthand for a decode-stage failure.
pub(crate) fn decode_err(codec: HwCodec, message: impl Into<String>) -> HwDecodeError {
    HwDecodeError::Decode {
        codec,
        message: message.into(),
    }
}

/// Shorthand for a stream this backend or its driver does not decode.
pub(crate) fn unavailable(codec: HwCodec, reason: impl Into<String>) -> HwDecodeError {
    HwDecodeError::Unavailable {
        codec,
        reason: reason.into(),
    }
}

/// Lifts a header parser's error, keeping a stream outside the backend's scope
/// apart from a malformed one.
pub(crate) fn header_err(codec: HwCodec, error: bits::HeaderError) -> HwDecodeError {
    match error {
        bits::ParseError(message) => decode_err(codec, message),
        bits::OutOfScope(reason) => unavailable(codec, reason),
    }
}

/// Refuses a picture whose bitstream states a size past the caller's `limits`,
/// before any surface is allocated for it.
pub(crate) fn check_limits(
    codec: HwCodec,
    limits: &DecodeLimits,
    width: u32,
    height: u32,
) -> Result<(), HwDecodeError> {
    if limits.admits_dimensions(width, height) {
        return Ok(());
    }
    Err(HwDecodeError::LimitExceeded {
        codec,
        reason: format!("the {width}x{height} picture exceeds the configured decode limits"),
    })
}

/// Refuses a sequence whose `count` surfaces together hold more than one picture may, before
/// any is allocated. Returns the count.
///
/// A stream of the largest level of H.264 or HEVC fits the default limits, whatever number of
/// pictures it keeps. This stops one that states a huge picture and as many of them as the
/// buffer can hold.
pub(crate) fn check_surfaces(
    codec: HwCodec,
    limits: &DecodeLimits,
    width: u32,
    height: u32,
    count: usize,
) -> Result<u32, HwDecodeError> {
    let pixels = (u64::from(width) * u64::from(height)).saturating_mul(count as u64);
    match u32::try_from(count) {
        // One picture alone was checked by itself.
        Ok(1) => Ok(1),
        Ok(count) if pixels <= limits.max_pixels() => Ok(count),
        _ => Err(HwDecodeError::LimitExceeded {
            codec,
            reason: format!(
                "{count} pictures of {width}x{height}, which the stream keeps, exceed the \
                 configured decode limits"
            ),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_pictures_are_refused_before_allocation() {
        let limits = DecodeLimits::new().with_max_width(64).with_max_pixels(2048);
        assert!(check_limits(HwCodec::Av1, &limits, 64, 32).is_ok());
        for (width, height) in [(65, 1), (64, 33)] {
            let err = check_limits(HwCodec::Hevc, &limits, width, height).unwrap_err();
            assert!(
                matches!(err, HwDecodeError::LimitExceeded { .. }),
                "got: {err}"
            );
        }
    }

    #[test]
    fn sequences_that_keep_too_much_are_refused_before_allocation() {
        let check = |limits: &DecodeLimits, width, height, count| {
            check_surfaces(HwCodec::Hevc, limits, width, height, count)
        };
        let limits = DecodeLimits::new().with_max_pixels(4 * 64 * 32);
        assert_eq!(check(&limits, 64, 32, 4).expect("fits"), 4);
        assert_eq!(check(&limits, 128, 128, 1).expect("one picture"), 1);
        for (width, height, count) in [(64, 32, 5), (64, 33, 4), (u32::MAX, u32::MAX, 17)] {
            let error = check(&limits, width, height, count).expect_err("too many");
            assert!(
                matches!(error, HwDecodeError::LimitExceeded { .. }),
                "{error}"
            );
        }
        // What the highest levels allow: 8K with 6 pictures beside the current one, and with
        // as many as an SPS can state.
        let limits = DecodeLimits::default();
        assert_eq!(check(&limits, 8192, 4320, 7).expect("fits"), 7);
        assert_eq!(check(&limits, 4096, 2304, 17).expect("fits"), 17);
    }
}
