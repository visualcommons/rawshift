//! Keyframes of the codecs that have no NAL units.
//!
//! Matroska marks keyframes on its blocks, but the backend drops that mark, so
//! the coded frame has to say. AV1 and VP9 both state it in the first bits of a
//! frame header.

use rawshift_video_core::VideoCodecId;

/// Whether `frame`, one Matroska block, is a frame that decoding can start on.
///
/// `false` for a codec other than AV1 and VP9, and for a malformed frame.
pub fn is_keyframe(codec: VideoCodecId, frame: &[u8]) -> bool {
    match codec {
        VideoCodecId::Av1 => av1(frame).unwrap_or(false),
        VideoCodecId::Vp9 => vp9(frame).unwrap_or(false),
        _ => false,
    }
}

/// VP9 bitstream specification §6.2, `uncompressed_header()`. A superframe
/// starts with its first frame, so the same bits answer for it.
fn vp9(frame: &[u8]) -> Option<bool> {
    let first = *frame.first()?;
    if first >> 6 != 0b10 {
        return None; // frame_marker
    }
    // Profile 3 has a reserved bit before the two that matter here.
    let bits = if first & 0x30 == 0x30 {
        first >> 1
    } else {
        first >> 2
    };
    // show_existing_frame, then frame_type, where 0 is a keyframe.
    Some(bits & 0b11 == 0)
}

/// AV1 bitstream specification §5.3 to §5.9: the first frame header of the
/// temporal unit decides.
fn av1(mut unit: &[u8]) -> Option<bool> {
    const SEQUENCE_HEADER: u8 = 1;
    const FRAME_HEADER: u8 = 3;
    const FRAME: u8 = 6;

    let mut take = |count: usize| {
        let (head, tail) = unit.split_at_checked(count)?;
        unit = tail;
        Some(head)
    };
    loop {
        let header = take(1)?[0];
        if header & 0x04 != 0 {
            take(1)?; // obu_extension_header
        }
        // Without a size, the OBU is the last one and runs to the end.
        let size = if header & 0x02 != 0 {
            let mut size = 0u64;
            for shift in (0..56).step_by(7) {
                let byte = take(1)?[0];
                size |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
            }
            Some(usize::try_from(size).ok()?)
        } else {
            None
        };

        let kind = (header >> 3) & 0x0f;
        if matches!(kind, FRAME_HEADER | FRAME) {
            // show_existing_frame 0, frame_type KEY_FRAME, show_frame 1. A
            // keyframe that is not shown is a starting point only together
            // with the later frame that shows it.
            return Some(take(1)?[0] >> 4 == 0b0001);
        }
        let payload = take(size?)?;
        // reduced_still_picture_header: the one frame is a keyframe, and its
        // header states none of the bits above.
        if kind == SEQUENCE_HEADER && payload.first()? & 0x08 != 0 {
            return Some(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vp9_keyframes_are_read_from_the_frame_header() {
        let key = |frame: &[u8]| is_keyframe(VideoCodecId::Vp9, frame);
        assert!(key(&[0b1000_0010, 0x49]));
        assert!(!key(&[0b1000_0110]), "an inter frame");
        assert!(!key(&[0b1000_1000]), "a frame shown again");
        // Profile 3, with its reserved bit.
        assert!(key(&[0b1011_0001]));
        assert!(!key(&[0b1011_0010]));
        assert!(!key(&[0b0000_0000]), "no frame marker");
        assert!(!key(&[]));
    }

    #[test]
    fn av1_keyframes_are_read_from_the_first_frame_header() {
        let key = |unit: &[u8]| is_keyframe(VideoCodecId::Av1, unit);
        let delimiter = [0x12, 0x00];
        let sequence = [0x0a, 0x02, 0x00, 0x00];
        let unit = |frame: &[u8]| [&delimiter[..], &sequence, frame].concat();

        assert!(key(&unit(&[0x32, 0x02, 0b0001_0000, 0])));
        assert!(!key(&unit(&[0x32, 0x02, 0b0011_0000, 0])), "an inter frame");
        assert!(!key(&unit(&[0x32, 0x02, 0b0000_0000, 0])), "not shown");
        assert!(!key(&unit(&[0x1a, 0x01, 0b1000_0000])), "shown again");
        // A frame header OBU, with an extension byte and without a size.
        assert!(key(&unit(&[0x1c, 0x00, 0b0001_0000])));
        // A two-byte size field.
        let mut long = vec![0x0a, 0x80, 0x01];
        long.extend_from_slice(&[0; 128]);
        long.extend_from_slice(&[0x32, 0x01, 0b0001_0000]);
        assert!(key(&long));
        // A still picture states nothing in its frame header.
        assert!(key(&[0x0a, 0x01, 0x18, 0x32, 0x01, 0xff]));
    }

    #[test]
    fn a_malformed_av1_unit_is_not_a_keyframe() {
        for unit in [
            &[][..],
            &[0x0a],
            &[0x0a, 0x7f, 0x00],
            &[0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            &[0x08, 0x00, 0x32, 0x01, 0x10],
            &[0x32, 0x01],
        ] {
            assert!(!is_keyframe(VideoCodecId::Av1, unit), "{unit:02x?}");
        }
    }
}
