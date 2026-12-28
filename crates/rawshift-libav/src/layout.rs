//! What a decoded picture looks like in memory, and how it is held to a budget.
//! Plain functions over names and sizes, without FFI.

use crate::{ChromaSubsampling, DecodeLimits};

/// The sample layout of a planar FFmpeg pixel format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Layout {
    pub chroma: ChromaSubsampling,
    pub bit_depth: u8,
    /// Set by the deprecated `yuvj` formats, whose name states full range.
    pub full_range: bool,
}

impl Layout {
    /// Reads the name `av_get_pix_fmt_name` gives, such as `yuv420p10le`. Names are
    /// used rather than the numbers of `AVPixelFormat`, because they never change.
    ///
    /// `None` for a format this crate does not copy: packed, semi-planar, with an
    /// alpha plane, in floating point, or big-endian.
    pub fn from_name(name: &str) -> Option<Self> {
        const FAMILIES: [(&str, ChromaSubsampling, bool); 8] = [
            ("yuvj420p", ChromaSubsampling::Cs420, true),
            ("yuvj422p", ChromaSubsampling::Cs422, true),
            ("yuvj444p", ChromaSubsampling::Cs444, true),
            ("yuv420p", ChromaSubsampling::Cs420, false),
            ("yuv422p", ChromaSubsampling::Cs422, false),
            ("yuv444p", ChromaSubsampling::Cs444, false),
            ("gbrp", ChromaSubsampling::Cs444, false),
            ("gray", ChromaSubsampling::Cs400, false),
        ];
        let (suffix, chroma, full_range) = FAMILIES
            .into_iter()
            .find_map(|(family, chroma, full)| Some((name.strip_prefix(family)?, chroma, full)))?;
        let bit_depth = if suffix.is_empty() {
            8
        } else {
            suffix
                .strip_suffix("le")?
                .parse()
                .ok()
                .filter(|depth| (9..=16).contains(depth))?
        };
        Some(Self {
            chroma,
            bit_depth,
            full_range,
        })
    }

    /// The width and height of each plane of a `width` x `height` picture. A plane
    /// that a monochrome picture lacks is empty.
    pub fn plane_sizes(self, width: u32, height: u32) -> [(usize, usize); 3] {
        let luma = (width as usize, height as usize);
        let chroma = match self.chroma {
            ChromaSubsampling::Cs400 => (0, 0),
            chroma => {
                let (width, height) = chroma.chroma_dimensions(width, height);
                (width as usize, height as usize)
            }
        };
        [luma, chroma, chroma]
    }
}

/// Holds a picture to `limits`: each side, the pixels, and the bytes of its planes at
/// two bytes per sample, which is how [`Frame`](crate::Frame) stores them.
///
/// # Errors
///
/// The size that was refused.
pub(crate) fn check_size(
    limits: DecodeLimits,
    width: u32,
    height: u32,
    layout: Option<Layout>,
) -> Result<(), String> {
    if !limits.admits_dimensions(width, height) {
        return Err(format!("the {width}x{height} picture is too large"));
    }
    if let Some(layout) = layout {
        let bytes = layout
            .plane_sizes(width, height)
            .iter()
            .map(|&(width, height)| width as u64 * height as u64 * 2)
            .sum();
        if !limits.admits_bytes(bytes) {
            return Err(format!(
                "the {width}x{height} picture needs {bytes} bytes, which is too many"
            ));
        }
    }
    Ok(())
}

/// The blocks a codec rounds a picture up to are at most this wide and high.
const CODED_PADDING: u32 = 64;

/// The limits for the size a picture is coded at, which is what FFmpeg allocates.
///
/// A codec rounds the size up to whole blocks and crops the result, so a picture that
/// is exactly as large as `limits` allow is coded larger. This leaves room for that
/// and no more, so a stream cannot hide a large picture behind a small crop.
pub(crate) fn coded_limits(limits: DecodeLimits) -> DecodeLimits {
    let width = limits.max_width().saturating_add(CODED_PADDING);
    let height = limits.max_height().saturating_add(CODED_PADDING);
    // A picture of p pixels has sides whose sum is at most p + 1, and at most the
    // sum of the largest sides.
    let sides = (u64::from(limits.max_width()) + u64::from(limits.max_height()))
        .min(limits.max_pixels().saturating_add(1));
    let padding = u64::from(CODED_PADDING) * (sides + u64::from(CODED_PADDING));
    limits
        .with_max_width(width)
        .with_max_height(height)
        .with_max_pixels(limits.max_pixels().saturating_add(padding))
}

/// The most pixels a picture within `limits` can have, for a decoder that is told only
/// that. At least one, because such a decoder takes zero as no limit.
pub(crate) fn pixel_cap(limits: DecodeLimits) -> i64 {
    // `check_size` counts two bytes for each luma sample.
    let of_bytes = limits.max_image_bytes() as u64 / 2;
    (u64::from(limits.max_width()) * u64::from(limits.max_height()))
        .min(limits.max_pixels())
        .min(of_bytes)
        .clamp(1, i32::MAX as u64) as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixel_format_names_are_read() {
        let layout =
            |name| Layout::from_name(name).map(|l: Layout| (l.chroma, l.bit_depth, l.full_range));
        assert_eq!(
            layout("yuv420p"),
            Some((ChromaSubsampling::Cs420, 8, false))
        );
        assert_eq!(
            layout("yuvj420p"),
            Some((ChromaSubsampling::Cs420, 8, true))
        );
        assert_eq!(
            layout("yuv422p10le"),
            Some((ChromaSubsampling::Cs422, 10, false))
        );
        assert_eq!(
            layout("yuv444p12le"),
            Some((ChromaSubsampling::Cs444, 12, false))
        );
        assert_eq!(layout("gray"), Some((ChromaSubsampling::Cs400, 8, false)));
        assert_eq!(
            layout("gray10le"),
            Some((ChromaSubsampling::Cs400, 10, false))
        );
        assert_eq!(layout("gbrp"), Some((ChromaSubsampling::Cs444, 8, false)));
        for refused in [
            "",
            "nv12",
            "p010le",
            "yuva420p",
            "yuv420p10be",
            "yuv410p",
            "grayf32le",
            "gray8a",
            "gbrap",
            "gbrpf32le",
            "yuv420p10",
            "yuv420p32le",
            "yuv420p10msble",
            "vaapi",
        ] {
            assert_eq!(layout(refused), None, "{refused}");
        }
    }

    #[test]
    fn odd_sizes_round_chroma_up() {
        let sizes = |name| Layout::from_name(name).unwrap().plane_sizes(5, 3);
        assert_eq!(sizes("yuv420p"), [(5, 3), (3, 2), (3, 2)]);
        assert_eq!(sizes("yuv422p"), [(5, 3), (3, 3), (3, 3)]);
        assert_eq!(sizes("yuv444p"), [(5, 3), (5, 3), (5, 3)]);
        assert_eq!(sizes("gray"), [(5, 3), (0, 0), (0, 0)]);
    }

    #[test]
    fn a_budget_covers_sides_pixels_and_bytes() {
        let layout = Layout::from_name("yuv420p");
        let limits = DecodeLimits::new();
        assert!(check_size(limits, 4, 4, layout).is_ok());
        assert!(check_size(limits.with_max_width(3), 4, 4, layout).is_err());
        assert!(check_size(limits.with_max_height(3), 4, 4, layout).is_err());
        assert!(check_size(limits.with_max_pixels(15), 4, 4, layout).is_err());
        // 16 luma and 8 chroma samples.
        assert!(check_size(limits.with_max_image_bytes(48), 4, 4, layout).is_ok());
        assert!(check_size(limits.with_max_image_bytes(47), 4, 4, layout).is_err());
        assert!(check_size(limits.with_max_image_bytes(47), 4, 4, None).is_ok());
    }

    #[test]
    fn a_pixel_cap_covers_every_limit() {
        let limits = DecodeLimits::new()
            .with_max_width(40)
            .with_max_height(30)
            .with_max_pixels(1000)
            .with_max_image_bytes(1600);
        assert_eq!(pixel_cap(limits), 800);
        assert_eq!(pixel_cap(limits.with_max_image_bytes(usize::MAX)), 1000);
        assert_eq!(pixel_cap(limits.with_max_width(2)), 60);
        // Zero would mean no limit at all.
        assert_eq!(pixel_cap(limits.with_max_width(0)), 1);
        let huge = limits
            .with_max_width(u32::MAX)
            .with_max_height(u32::MAX)
            .with_max_pixels(u64::MAX)
            .with_max_image_bytes(usize::MAX);
        assert_eq!(pixel_cap(huge), i64::from(i32::MAX));
    }

    #[test]
    fn coded_limits_leave_room_for_block_rounding_only() {
        for (width, height) in [(1920, 1080), (1, 1), (4096, 1), (65, 129)] {
            let exact = DecodeLimits::new()
                .with_max_width(width)
                .with_max_height(height)
                .with_max_pixels(u64::from(width) * u64::from(height));
            let coded = coded_limits(exact);
            let (w, h) = (width.next_multiple_of(64), height.next_multiple_of(64));
            assert!(coded.admits_dimensions(w, h), "{width}x{height}");
            assert!(!coded.admits_dimensions(w + 65, h), "{width}x{height}");
        }
        // Where only the pixels are bounded, any shape of them still fits.
        let coded = coded_limits(DecodeLimits::new().with_max_pixels(1000));
        assert!(coded.admits_dimensions(1024, 64));
        assert!(!coded.admits_dimensions(1024, 1024));
        // Nothing overflows.
        let huge = DecodeLimits::new()
            .with_max_width(u32::MAX)
            .with_max_height(u32::MAX)
            .with_max_pixels(u64::MAX);
        assert!(coded_limits(huge).admits_dimensions(u32::MAX, u32::MAX));
    }
}
