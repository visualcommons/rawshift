//! The clean aperture of a video track: the part of the picture that is meant to be shown.
//!
//! `allow.rs` keeps the `clap` atom from the box layer, which would drop it anyway, so it is
//! read from the sample entry itself.

use mp4_atom::{Clap, Decode, Visual};
use rawshift_core::{Dimensions, Rect};

use crate::index::child;

/// The clean aperture that `entry`, the body of a video sample entry, states for a picture of
/// the size `picture`.
///
/// `None` without a readable one, where the entry is for a picture of another size, where an
/// edge is not between two pixels, and where the aperture is empty or not inside the picture.
///
/// An entry has one `clap` atom at most. Of more, the first counts, where FFmpeg takes the last.
pub fn clean_aperture(mut entry: &[u8], picture: Dimensions) -> Option<Rect> {
    let visual = Visual::decode(&mut entry).ok()?;
    if (visual.width.into(), visual.height.into()) != (picture.width(), picture.height()) {
        return None;
    }
    let clap = child::<Clap>(entry)?;
    let (x, width) = extent(
        picture.width(),
        (clap.clean_aperture_width_n, clap.clean_aperture_width_d),
        (clap.horiz_off_n, clap.horiz_off_d),
    )?;
    let (y, height) = extent(
        picture.height(),
        (clap.clean_aperture_height_n, clap.clean_aperture_height_d),
        (clap.vert_off_n, clap.vert_off_d),
    )?;
    Rect::from_coords(x, y, width, height)
}

/// Where the aperture starts on one axis of a picture with `picture` pixels, and its length.
///
/// `length` is a fraction, and so is `offset`, from the middle of the picture to that of the
/// aperture.
fn extent(picture: u32, length: (u32, u32), offset: (i32, u32)) -> Option<(u32, u32)> {
    let length = (length.0.checked_rem(length.1)? == 0).then(|| length.0 / length.1)?;
    let margin = picture.checked_sub(length)?;
    // `margin / 2 + offset` as one fraction. The picture has at most 65,535 pixels, so no part
    // of it is near the limits of the type.
    let denominator = 2 * i64::from(offset.1);
    let start = i64::from(margin) * i64::from(offset.1) + 2 * i64::from(offset.0);
    if start.checked_rem(denominator)? != 0 {
        return None;
    }
    let start = u32::try_from(start / denominator).ok()?;
    (start <= margin).then_some((start, length))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offset_counts_from_the_middle_of_the_picture() {
        for (picture, length, offset, expected) in [
            // The two axes of the file from FFmpeg's test suite.
            (1920, (1888, 1), (0, 1), (16, 1888)),
            (1080, (1062, 1), (0, 1), (9, 1062)),
            // The whole picture.
            (1920, (1920, 1), (0, 1), (0, 1920)),
            // Fractions that are not in lowest terms.
            (100, (180, 2), (6, 3), (7, 90)),
            // Up to either edge, and with half a pixel where the margin is odd.
            (100, (90, 1), (-5, 1), (0, 90)),
            (100, (90, 1), (5, 1), (10, 90)),
            (100, (91, 1), (1, 2), (5, 91)),
            (100, (91, 1), (-9, 2), (0, 91)),
            (100, (1, 1), (99, 2), (99, 1)),
            // The largest denominator.
            (65_535, (u32::MAX, u32::MAX), (0, u32::MAX), (32_767, 1)),
        ] {
            assert_eq!(extent(picture, length, offset), Some(expected));
        }
    }

    #[test]
    fn what_is_not_whole_pixels_inside_the_picture_is_no_aperture() {
        for (picture, length, offset) in [
            // Denominators of zero.
            (100, (90, 0), (0, 1)),
            (100, (90, 1), (0, 0)),
            (100, (90, 1), (i32::MIN, 0)),
            (100, (0, 0), (0, 0)),
            // Edges inside a pixel.
            (100, (181, 2), (0, 1)),
            (100, (91, 1), (0, 1)),
            (100, (90, 1), (1, 2)),
            (100, (90, 1), (1, u32::MAX)),
            // Past an edge.
            (100, (101, 1), (0, 1)),
            (100, (90, 1), (-6, 1)),
            (100, (90, 1), (6, 1)),
            (100, (91, 1), (-11, 2)),
            (100, (100, 1), (1, 1)),
            // Huge values, also what a signed reading takes for a negative one.
            (65_535, (u32::MAX, 1), (0, 1)),
            (65_535, (-90i32 as u32, 1), (0, 1)),
            (65_535, (1, 1), (i32::MAX, 1)),
            (65_535, (1, 1), (i32::MIN, 1)),
            (65_535, (1, 1), (i32::MIN, u32::MAX)),
            (65_535, (1, 1), (i32::MAX, u32::MAX)),
        ] {
            assert_eq!(
                extent(picture, length, offset),
                None,
                "{picture} {length:?} {offset:?}"
            );
        }
        // An empty one passes here, and `Rect` refuses it.
        assert_eq!(extent(100, (0, 1), (0, 1)), Some((50, 0)));
        assert_eq!(Rect::from_coords(50, 0, 0, 100), None);
    }
}
