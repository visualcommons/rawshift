//! Standard (non-RAW) image formats: JPEG, PNG, WebP, GIF, TIFF, JXL, AVIF, HEIC,
//! SVG, APV, and PPM.
//!
//! Each job has its own module: telling the formats apart, decoding one to an
//! [`RgbImage`](crate::core::RgbImage), probing its header, and reading its
//! metadata.

mod decode;
mod detect;
mod format;
mod metadata;
mod probe;

pub use decode::{
    AvifDecodeConfig, DecodeOptions, GifDecodeConfig, HeicDecodeConfig, JpegDecodeConfig,
    JxlDecodeConfig, PngDecodeConfig, ResvgDecodeConfig, TiffDecodeConfig, WebpDecodeConfig,
    ZunePpmDecodeConfig, decode_standard_image, decode_standard_image_with,
};
pub use detect::detect_standard_format;
pub use format::StandardFormat;
pub use metadata::read_standard_image_metadata;
pub use probe::{ImageProbe, probe_standard_image};
