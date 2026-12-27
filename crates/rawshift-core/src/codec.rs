//! Codec identity.
//!
//! These types are format-agnostic so `rawshift-image` and a future
//! `rawshift-video` can describe their codecs with one shared vocabulary.

use std::fmt;

/// A stable identifier for one codec implementation, in `"{format}/{impl}"` form.
///
/// For example `"jpeg/gamut"` or `"avif/gamut"`. The string is stable across
/// releases, so callers may use it as part of a cache key.
///
/// Only [`Serialize`](serde::Serialize) is derived: the `&'static str` is
/// discovered at runtime by enumerating compiled codecs, never deserialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CodecId {
    /// The `"{format}/{impl}"` identifier string.
    pub id: &'static str,
}

impl CodecId {
    /// Create a codec id from a static `"{format}/{impl}"` string.
    pub const fn new(id: &'static str) -> Self {
        Self { id }
    }
}

impl fmt::Display for CodecId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id)
    }
}

/// Identity and version of one compiled-in codec implementation.
///
/// Returned by `available_decoders` in `rawshift-image` and `rawshift-video`.
/// Serialize-only, because it embeds a [`CodecId`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CodecInfo {
    /// Stable implementation identifier.
    pub id: CodecId,
    /// Backend version string — a crate version for pure-Rust backends, or a
    /// runtime-reported library version for C/C++ backends.
    pub version: String,
}

impl CodecInfo {
    /// Construct a [`CodecInfo`].
    pub fn new(id: CodecId, version: impl Into<String>) -> Self {
        Self {
            id,
            version: version.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_id_display() {
        let id = CodecId::new("jpeg/mozjpeg");
        assert_eq!(id.to_string(), "jpeg/mozjpeg");
    }
}
