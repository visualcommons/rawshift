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
pub(crate) mod h264;
pub(crate) mod hevc;

use crate::{DecodeLimits, HwCodec, HwDecodeError};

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
}
