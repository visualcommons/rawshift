//! Metadata serialization for image export.
//!
//! This module provides utilities for converting `ImageMetadata` into
//! format-specific representations (EXIF, ICC, XMP) for embedding in output
//! images, and the bridge to gamut's unified `Metadata` model.

#[cfg(feature = "exif")]
#[allow(unused_imports)]
pub use rawshift_image_metadata::bridge;
#[cfg(feature = "exif")]
pub use rawshift_image_metadata::exif;
#[allow(unused_imports)]
pub use rawshift_image_metadata::icc;
#[cfg(feature = "avif-encode")]
pub use rawshift_image_metadata::xmp;
