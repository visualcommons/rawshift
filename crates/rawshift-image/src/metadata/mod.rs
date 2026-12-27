//! Internal access to the shared EXIF parser.
#![forbid(unsafe_code)]

#[cfg(feature = "exif")]
pub use rawshift_image_metadata::exif;
