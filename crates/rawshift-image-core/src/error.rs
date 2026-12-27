//! Error types for RAW image processing.
//!
//! This module defines comprehensive error types for TIFF parsing,
//! format-specific errors, and I/O errors.
//!
//! Errors are organized into categories:
//! - [`ParseError`] — TIFF/binary parse issues
//! - [`FormatError`] — Format-specific decode failures
//! - [`ProcessingError`] — Demosaic, color, tonemap
//! - [`EncodeError`] — Output encoding
//! - [`RawError::Unsupported`] / [`RawError::HwDecoderUnavailable`] — the input
//!   may be well formed, but this build or machine cannot decode it (see
//!   [`RawError::is_unsupported`])
//! - [`RawError::LimitExceeded`] — a decode budget refused the input
//! - [`RawError::FormatMismatch`] — the file is not of the family asked for

use std::io;
use thiserror::Error;

use crate::{BitDepth, FormatId};

/// Main error type for the rawshift library.
#[derive(Debug, Error)]
pub enum RawError {
    /// I/O error during file operations.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),

    /// TIFF/binary parse error.
    #[error(transparent)]
    Parse(#[from] ParseError),

    /// Format-specific decode error.
    #[error(transparent)]
    Format(#[from] FormatError),

    /// Processing pipeline error.
    #[error(transparent)]
    Processing(#[from] ProcessingError),

    /// Output encoding error.
    #[error(transparent)]
    Encode(#[from] EncodeError),

    /// The input uses a feature, compression, or format that no compiled
    /// decoder handles. This says nothing against the input itself.
    #[error("Unsupported: {0}")]
    Unsupported(String),

    /// A decode budget (`gamut_core::DecodeLimits`, or a cap gamut sets on its
    /// own work) refused the input before the allocation it bounds.
    ///
    /// The input may be well formed: a caller that trusts it can retry with a
    /// larger budget.
    #[error("{context}: {reason}")]
    LimitExceeded {
        /// The rawshift operation that was refused.
        context: &'static str,
        /// Which budget was exceeded.
        reason: String,
    },

    /// The file belongs to another family than the one it was opened as.
    #[error("file is not of the expected family: expected {expected:?}, found {found:?}")]
    FormatMismatch {
        /// The family the caller named.
        expected: FormatId,
        /// The family the file's own header states.
        found: FormatId,
    },

    /// Error surfaced by a gamut primitive (buffer/dimension validation,
    /// codec-independent invariants).
    ///
    /// `context` names the rawshift operation that invoked gamut. `source` says
    /// where gamut failed: its `origin`, `byte_offset`, and `detail`, where known.
    #[error("{context}: {source}")]
    Gamut {
        /// The rawshift operation that invoked gamut.
        context: &'static str,
        /// The underlying gamut error.
        #[source]
        source: gamut_core::Error,
    },

    /// Pixel decode was requested for a codec that rawshift has no decoder of
    /// its own for (HEVC/HEIC), and none on this machine takes the stream.
    ///
    /// Such a codec is decoded by the GPU (`hw`/`hw-*`) or by the FFmpeg
    /// installed on the system (`libav`). Each may be left out of the build, not
    /// exist on the target (see `docs/SUPPORT.md`), be missing on the machine, or
    /// not decode this stream's profile, coding tools, or size. The reason says
    /// which it is for both.
    ///
    /// Container parsing, metadata, and auxiliary-image enumeration always
    /// work regardless; only pixel decode fails with this error. Probe
    /// availability up front with `formats::heic_decode_available()`
    /// (requires the `heic` feature).
    #[error("no hardware decoder available for {codec}, nor a software one: {reason}")]
    HwDecoderUnavailable {
        /// The codec that needed a decoder (e.g. `"HEVC"`).
        codec: &'static str,
        /// Why no decoder is available.
        reason: String,
    },
}

impl RawError {
    /// Wrap a gamut error with the rawshift operation it occurred in.
    pub fn gamut(context: &'static str, source: gamut_core::Error) -> Self {
        RawError::Gamut { context, source }
    }

    /// Classifies an error from a gamut *decode* by what the caller can do
    /// about it: a refused budget becomes [`RawError::LimitExceeded`],
    /// something gamut does not decode becomes [`RawError::Unsupported`], and
    /// malformed input or failed I/O stays a [`RawError::Gamut`].
    pub fn gamut_decode(context: &'static str, source: gamut_core::Error) -> Self {
        if source.kind() != gamut_core::ErrorKind::Unsupported {
            return RawError::gamut(context, source);
        }
        let reason = source.to_string();
        if is_limit_refusal(&reason) {
            RawError::LimitExceeded { context, reason }
        } else {
            RawError::Unsupported(format!("{context}: {reason}"))
        }
    }

    /// Whether the input was refused because this build or machine has no
    /// decoder for it, rather than because the input is malformed or past a
    /// budget.
    pub fn is_unsupported(&self) -> bool {
        match self {
            RawError::Unsupported(_) | RawError::HwDecoderUnavailable { .. } => true,
            RawError::Gamut { source, .. } => {
                source.kind() == gamut_core::ErrorKind::Unsupported
                    && !is_limit_refusal(&source.to_string())
            }
            _ => false,
        }
    }
}

/// Whether the message of an `Unsupported` gamut error reports a decode limit.
///
/// gamut gives a limit refusal the kind of an unsupported feature, so the
/// message is the only thing that tells the two apart. The DNG, AVIF, HEIC, and
/// TIFF crates' tests provoke real size refusals, so a reworded one fails there.
/// The AVIF and HEIC hardware adapters word their own refusals to match.
fn is_limit_refusal(message: &str) -> bool {
    [
        "DecodeLimits::max_",           // gamut-heif: ispe, grid, overlay, buffers
        "DecodeOptions::max_",          // gamut-heif: item counts
        "out of memory",                // gamut-heif: a decode buffer
        "exceed the decode limits",     // gamut-dng: image and tile dimensions
        "exceeds the decode limits",    // gamut-dng: decoded bytes
        "exceed the configured limit",  // gamut-av1: sequence-header dimensions
        "exceeds the configured limit", // gamut-av1: decoded bytes, tiles; hardware adapters
        "exceeds the size limit",       // gamut-tiff: stored bytes, tiles
    ]
    .iter()
    .any(|phrase| message.contains(phrase))
}

/// TIFF and binary parse errors.
#[derive(Debug, Error)]
pub enum ParseError {
    /// Invalid TIFF magic number.
    #[error("Invalid TIFF magic number: expected {expected}, found {found}")]
    InvalidMagic {
        /// Expected magic number
        expected: u16,
        /// Actual magic number found
        found: u16,
    },

    /// Invalid byte order marker.
    #[error("Invalid byte order marker: 0x{0:04X} (expected 'II' or 'MM')")]
    InvalidByteOrder(u16),

    /// Invalid or malformed IFD.
    #[error("Invalid IFD at offset {offset}: {reason}")]
    InvalidIfd {
        /// Offset where the IFD was expected
        offset: u64,
        /// Description of what's wrong
        reason: String,
    },

    /// Required tag not found, identified by its raw 16-bit id.
    ///
    /// Used by the gamut-ifd-based decoders, which address tags numerically.
    #[error("Required tag not found: 0x{0:04X}")]
    MissingTag(u16),

    /// Offset exceeds file boundaries.
    #[error("Offset out of bounds: offset {offset} + size {size} exceeds file size {file_size}")]
    OffsetOutOfBounds {
        /// The offset that's out of bounds
        offset: u64,
        /// Size of data being accessed
        size: u64,
        /// Total file size
        file_size: u64,
    },

    /// Unknown TIFF data type.
    #[error("Unknown TIFF data type: {0}")]
    UnknownDataType(u16),

    /// Invalid image dimensions.
    #[error("Invalid image dimensions: {width}x{height}")]
    InvalidDimensions {
        /// Image width
        width: u32,
        /// Image height
        height: u32,
    },

    /// Circular reference detected in IFD chain.
    #[error("Circular reference detected in IFD chain at offset {0}")]
    CircularReference(u64),

    /// Binary parse error (from format-specific binary parsers).
    #[error("Binary parse error: {0}")]
    BinaryParse(String),
}

/// Format-specific decode errors.
#[derive(Debug, Error)]
pub enum FormatError {
    /// Canon CR2 format error.
    #[cfg(feature = "cr2-decode")]
    #[error("CR2 error: {0}")]
    Cr2(String),

    /// Nikon NEF format error.
    #[cfg(feature = "nef-decode")]
    #[error("NEF error: {0}")]
    Nef(String),

    /// Canon CR3/ISOBMFF format error.
    #[cfg(feature = "cr3-decode")]
    #[error("CR3 error: {0}")]
    Cr3(String),

    /// Fujifilm RAF format error.
    #[cfg(feature = "raf-decode")]
    #[error("RAF error: {0}")]
    Raf(String),

    /// Canon CRW/CIFF format error.
    #[cfg(feature = "crw-decode")]
    #[error("CRW error: {0}")]
    Crw(String),

    /// Standard image format decoding error.
    #[error("Image decode error ({format}): {message}")]
    ImageDecode {
        /// Format name (e.g., "JPEG", "PNG")
        format: &'static str,
        /// Error description
        message: String,
    },

    /// Decompression error.
    #[error("Decompression error: {0}")]
    Decompression(String),
}

/// Processing pipeline errors.
#[derive(Debug, Error)]
pub enum ProcessingError {
    /// Demosaicing error.
    #[error("Demosaic error: {0}")]
    Demosaic(String),

    /// Color processing error.
    #[error("Color processing error: {0}")]
    Color(String),
}

/// Output encoding errors.
///
/// `#[non_exhaustive]`: new encoder backends may introduce new error variants
/// without that being a breaking change.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum EncodeError {
    /// Generic encoding/export error.
    #[error("Encoding error ({format}): {message}")]
    Encoding {
        /// Format name (e.g., "JPEG", "PNG")
        format: &'static str,
        /// Error description
        message: String,
    },

    /// The selected encoder does not support the requested output bit depth.
    #[error("{format} encoder does not support {requested:?} output")]
    UnsupportedBitDepth {
        /// Format name (e.g., "JPEG", "AVIF")
        format: &'static str,
        /// The bit depth that was requested but is not supported.
        requested: BitDepth,
    },
}

/// Result type alias using RawError.
pub type RawResult<T> = Result<T, RawError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_error_display() {
        let err = RawError::Parse(ParseError::InvalidMagic {
            expected: 42,
            found: 0,
        });
        let s = format!("{}", err);
        assert!(s.contains("Invalid TIFF magic"));

        let err = RawError::Parse(ParseError::MissingTag(0x0100));
        let s = format!("{}", err);
        assert!(s.contains("0x0100"));
    }

    #[test]
    fn gamut_decode_errors_are_classified_by_cause() {
        use gamut_core::Error;
        let classify = |e| RawError::gamut_decode("DNG: decode", e);

        let corrupt = classify(Error::invalid_input("gamut-dng", "DNG: truncated strip"));
        assert!(matches!(corrupt, RawError::Gamut { .. }), "{corrupt}");
        assert!(!corrupt.is_unsupported());

        let unsupported = classify(Error::unsupported("gamut-dng", "DNG: unknown compression"));
        assert!(
            matches!(&unsupported, RawError::Unsupported(m) if m.contains("unknown compression")),
            "{unsupported}"
        );
        assert!(unsupported.is_unsupported());

        let limit = classify(Error::unsupported(
            "gamut-dng",
            "DNG: image dimensions exceed the decode limits",
        ));
        assert!(matches!(limit, RawError::LimitExceeded { .. }), "{limit}");
        assert!(!limit.is_unsupported());
    }

    #[test]
    fn is_unsupported_covers_missing_decoders_but_not_bad_input() {
        let gamut = |e| RawError::gamut("test", e);
        assert!(gamut(gamut_core::Error::unsupported("gamut", "no such codec")).is_unsupported());
        assert!(!gamut(gamut_core::Error::invalid_input("gamut", "bad magic")).is_unsupported());
        assert!(
            RawError::HwDecoderUnavailable {
                codec: "HEVC",
                reason: String::new(),
            }
            .is_unsupported()
        );
        assert!(!RawError::Parse(ParseError::MissingTag(1)).is_unsupported());
        let mismatch = RawError::FormatMismatch {
            expected: FormatId::Arw,
            found: FormatId::Dng,
        };
        assert!(!mismatch.is_unsupported());
        assert_eq!(
            mismatch.to_string(),
            "file is not of the expected family: expected Arw, found Dng"
        );
    }

    #[test]
    fn test_io_error_conversion() {
        let io_err = io::Error::new(io::ErrorKind::NotFound, "file not found");
        let raw_err: RawError = io_err.into();
        assert!(matches!(raw_err, RawError::Io(_)));
    }

    #[test]
    fn test_parse_error_conversion() {
        let parse_err = ParseError::InvalidByteOrder(0x1234);
        let raw_err: RawError = parse_err.into();
        assert!(matches!(
            raw_err,
            RawError::Parse(ParseError::InvalidByteOrder(0x1234))
        ));
    }

    #[cfg(feature = "cr2-decode")]
    #[test]
    fn test_format_error_conversion() {
        let fmt_err = FormatError::Cr2("test error".to_string());
        let raw_err: RawError = fmt_err.into();
        assert!(matches!(raw_err, RawError::Format(FormatError::Cr2(_))));
    }

    #[test]
    fn test_encode_error_conversion() {
        let enc_err = EncodeError::Encoding {
            format: "PNG",
            message: "test".to_string(),
        };
        let raw_err: RawError = enc_err.into();
        assert!(matches!(
            raw_err,
            RawError::Encode(EncodeError::Encoding { .. })
        ));
    }
}
