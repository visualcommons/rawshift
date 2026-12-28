//! Software decode through the FFmpeg that is already installed on the machine.
//!
//! rawshift ships no codec here and links to none. On linux-gnu this crate opens
//! `libavcodec` and `libavutil` at run time, as `rawshift-hwdec` opens libva. On
//! every other target, and on a machine without a supported FFmpeg, each entry
//! point fails with [`LibavError::Unavailable`], which says why.
//!
//! # Supported FFmpeg versions
//!
//! FFmpeg changes its structure layouts between major versions, so only these are
//! accepted, newest first. Any other is refused rather than guessed at.
//!
//! | FFmpeg | libavcodec | libavutil |
//! | --- | --- | --- |
//! | 9.x | 63 | 61 |
//! | 8.x | 62 | 60 |
//! | 7.x | 61 | 59 |
//!
//! Where several are installed, the newest one that has the codec is used.
//!
//! # Use
//!
//! ```no_run
//! use rawshift_libav::{Codec, DecodeLimits, Decoder};
//!
//! # fn run(parameter_sets: &[u8], picture: &[u8]) -> Result<(), rawshift_libav::LibavError> {
//! let mut decoder = Decoder::open(Codec::Hevc, parameter_sets, DecodeLimits::new())?;
//! decoder.send_packet(picture, None)?;
//! decoder.flush()?;
//! while let Some(frame) = decoder.receive_frame()? {
//!     println!("{}x{}", frame.width(), frame.height());
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Safety boundary
//!
//! All FFmpeg FFI of rawshift lives in this crate. Every public item is safe, and
//! every `unsafe` block states what it relies on. What the wrapper cannot promise is
//! that FFmpeg's own decoder is free of memory errors: a program that decodes hostile
//! files should keep the system's FFmpeg up to date.

#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
mod decoder;
#[cfg(any(
    test,
    all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")
))]
mod layout;
#[cfg(any(
    test,
    all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")
))]
mod prores;
#[cfg(not(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")))]
mod stub;
#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
mod sys;

#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
pub use decoder::{Decoder, probe};
#[cfg(not(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")))]
pub use stub::{Decoder, probe};

pub use gamut_color::ChromaSubsampling;
pub use gamut_core::{Cicp, DecodeLimits};

use thiserror::Error;

/// A codec this crate decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Codec {
    /// HEVC / H.265.
    Hevc,
    /// H.264 / AVC.
    H264,
    /// AV1. FFmpeg decodes it in software through libdav1d, which its build may lack.
    Av1,
    /// VP9.
    Vp9,
    /// Apple ProRes 422 and 4444. ProRes RAW is another codec, and not this one.
    ProRes,
}

impl Codec {
    /// The conventional display name of the codec.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Codec::Hevc => "HEVC",
            Codec::H264 => "H.264",
            Codec::Av1 => "AV1",
            Codec::Vp9 => "VP9",
            Codec::ProRes => "ProRes",
        }
    }
}

impl std::fmt::Display for Codec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// The version of a loaded `libavcodec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LibavVersion {
    /// The major version, which fixes the binary interface: 61 is FFmpeg 7.
    pub major: u32,
    /// The minor version.
    pub minor: u32,
    /// The micro version.
    pub micro: u32,
}

impl std::fmt::Display for LibavVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "libavcodec {}.{}.{}", self.major, self.minor, self.micro)
    }
}

/// Why a decode through FFmpeg failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum LibavError {
    /// Nothing here can decode the stream: no supported FFmpeg is installed, it was
    /// built without the codec, or it does not implement a feature of the stream.
    /// This says nothing against the stream itself.
    #[error("no FFmpeg decoder available for {codec}: {reason}")]
    Unavailable {
        /// The codec that was asked for.
        codec: Codec,
        /// What is missing.
        reason: String,
    },
    /// The picture is past the caller's [`DecodeLimits`].
    #[error("FFmpeg {codec} decode refused: {reason}")]
    LimitExceeded {
        /// The codec being decoded.
        codec: Codec,
        /// Which size was refused.
        reason: String,
    },
    /// The stream is malformed, or FFmpeg failed while decoding it.
    #[error("FFmpeg {codec} decode failed: {message}")]
    Decode {
        /// The codec being decoded.
        codec: Codec,
        /// What failed.
        message: String,
    },
    /// A picture came out that FFmpeg reports as damaged. This one is lost, and pictures
    /// that refer to it may be wrong.
    #[error("FFmpeg {codec} decode failed: the picture is damaged")]
    Damaged {
        /// The codec being decoded.
        codec: Codec,
        /// The timestamp of the packet the picture was coded in.
        pts: Option<i64>,
    },
}

/// A decoded picture: planar samples at their coded depth and chroma format, with
/// the cropping the stream asks for applied.
///
/// `S` is what the planes are made of: whole samples from
/// [`Decoder::receive_frame`], and bytes from [`Decoder::receive_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame<S = u16> {
    width: u32,
    height: u32,
    bit_depth: u8,
    chroma: ChromaSubsampling,
    colour: Cicp,
    pts: Option<i64>,
    planes: [Vec<S>; 3],
    alpha: Option<Vec<S>>,
}

impl<S> Frame<S> {
    /// The luma width in pixels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The luma height in pixels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The bits per sample. A sample sits in the low bits of its 16-bit word.
    #[must_use]
    pub fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    /// The chroma format.
    #[must_use]
    pub fn chroma(&self) -> ChromaSubsampling {
        self.chroma
    }

    /// What the stream states about its colours. A code point it does not state is
    /// 2, "unspecified", and a range it does not state is limited.
    ///
    /// Where a stream starts to state its colours in the middle, FFmpeg also gives them to
    /// the pictures before that point that it still held back.
    #[must_use]
    pub fn colour(&self) -> Cicp {
        self.colour
    }

    /// The timestamp of the packet this picture was coded in.
    #[must_use]
    pub fn pts(&self) -> Option<i64> {
        self.pts
    }

    /// The Y, Cb, and Cr samples without row padding. Cb and Cr are empty for a
    /// monochrome picture. For an RGB stream, whose matrix is 0, the planes are G,
    /// B, and R.
    #[must_use]
    pub fn planes(&self) -> &[Vec<S>; 3] {
        &self.planes
    }

    /// The alpha samples, at the size and depth of the luma ones, for a picture that has
    /// them. Zero is transparent, and the largest value opaque, also where the range of
    /// the colours is limited. Only ProRes has them here.
    #[must_use]
    pub fn alpha(&self) -> Option<&[S]> {
        self.alpha.as_deref()
    }

    /// Takes the alpha samples out of the frame, which has none after that.
    #[must_use]
    pub fn take_alpha(&mut self) -> Option<Vec<S>> {
        self.alpha.take()
    }

    /// Takes the planes out of the frame. The [`alpha`](Self::alpha) samples are not among
    /// them.
    #[must_use]
    pub fn into_planes(self) -> [Vec<S>; 3] {
        self.planes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_the_codec_and_the_reason() {
        let error = LibavError::Unavailable {
            codec: Codec::Hevc,
            reason: "no library".to_string(),
        };
        assert_eq!(
            error.to_string(),
            "no FFmpeg decoder available for HEVC: no library"
        );
    }

    /// Whatever is installed, the probe and `open` agree, and a failure says why.
    #[test]
    fn probe_agrees_with_open() {
        for wanted in [
            Codec::Hevc,
            Codec::H264,
            Codec::Av1,
            Codec::Vp9,
            Codec::ProRes,
        ] {
            let opened = Decoder::open(wanted, &[], DecodeLimits::new());
            match probe(wanted) {
                Ok(version) => assert!(opened.is_ok(), "{version}: {opened:?}"),
                Err(LibavError::Unavailable { codec, reason }) => {
                    assert_eq!(codec, wanted);
                    assert!(!reason.is_empty());
                    assert!(matches!(opened, Err(LibavError::Unavailable { .. })));
                }
                Err(other) => panic!("a probe can only be unavailable, got: {other}"),
            }
        }
    }

    /// Whatever is installed, a code that is none does not open.
    #[test]
    fn a_container_code_has_four_bytes() {
        for code in [&b"apc"[..], b"apch1"] {
            let error = Decoder::open(Codec::ProRes, code, DecodeLimits::new()).unwrap_err();
            match probe(Codec::ProRes) {
                Ok(_) => assert!(matches!(error, LibavError::Decode { .. }), "{error}"),
                Err(missing) => assert_eq!(error, missing),
            }
        }
    }
}
