//! Where decoding can start.

use rawshift_video_core::{
    NalLengthSize, Packet, VideoCodecId, VideoTrack, is_random_access_point, split_length_prefixed,
};

/// Whether a decoder without any earlier picture can start on `packet`.
///
/// For HEVC and H.264 the coded picture answers. For the other codecs the demuxer has
/// already read it, or trusts the container.
pub fn can_start_on(track: &VideoTrack, packet: &Packet) -> bool {
    let (codec, config) = (track.codec, &track.codec_config);
    if codec == VideoCodecId::H264
        && let Some(prefix) = NalLengthSize::from_config(codec, config)
    {
        return h264(split_length_prefixed(&packet.data, prefix));
    }
    is_random_access_point(codec, config, &packet.data).unwrap_or(packet.is_keyframe)
}

/// H.264 streams with open groups of pictures, or with a gradual refresh, have few IDR
/// pictures or a single one. Their other starting points are a picture of I slices only,
/// or one with a recovery point message. FFmpeg holds back what it cannot decode exactly
/// after such a start.
fn h264<'a>(units: impl Iterator<Item = &'a [u8]>) -> bool {
    let mut slices = 0;
    let mut intra = true;
    for unit in units {
        // ITU-T H.264 Table 7-1.
        match unit.first().map(|header| header & 0x1f) {
            Some(1) => {
                slices += 1;
                intra &= is_intra_slice(unit).unwrap_or(false);
            }
            Some(5) => return true,
            Some(6) if has_recovery_point(unit).unwrap_or(false) => return true,
            _ => {}
        }
    }
    slices > 0 && intra
}

/// The bytes of a NAL unit after its header, without emulation prevention (§7.4.1).
fn payload(unit: &[u8]) -> impl Iterator<Item = u8> + '_ {
    let mut zeros = 0;
    unit.iter().skip(1).copied().filter(move |&byte| {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            return false;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        true
    })
}

/// Reads `slice_type`, the second field of a slice header (§7.3.3). 2 is I and 4 is SI,
/// and five more says that the whole picture is so.
fn is_intra_slice(unit: &[u8]) -> Option<bool> {
    let mut bits = payload(unit).flat_map(|byte| (0..8).rev().map(move |at| byte >> at & 1));
    // An unsigned Exp-Golomb code (§9.1).
    let mut code = || {
        let zeros = bits.by_ref().position(|bit| bit == 1)?;
        if zeros > 31 {
            return None;
        }
        let mut value = 1u64;
        for _ in 0..zeros {
            value = value << 1 | u64::from(bits.next()?);
        }
        Some(value - 1)
    };
    let _first_mb_in_slice = code()?;
    Some(matches!(code()? % 5, 2 | 4))
}

/// Whether a supplemental enhancement unit has a recovery point message, type 6 (§D.1.8).
fn has_recovery_point(unit: &[u8]) -> Option<bool> {
    let mut bytes = payload(unit).peekable();
    // The unit ends with a byte that holds the stop bit alone.
    while *bytes.peek()? != 0x80 {
        // A type or size is the sum of its bytes, the last of which is not 255 (§7.3.2.3.1).
        let mut sum = || {
            let mut sum = 0usize;
            loop {
                let byte = bytes.next()?;
                sum += usize::from(byte);
                if byte != 255 {
                    return Some(sum);
                }
            }
        };
        let (kind, size) = (sum()?, sum()?);
        if kind == 6 {
            return Some(true);
        }
        if size > 0 {
            bytes.nth(size - 1)?;
        }
    }
    Some(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rawshift_core::metadata::URational;
    use rawshift_video_core::{CodecConfig, TrackId};

    fn track(codec: VideoCodecId, config: Vec<u8>) -> VideoTrack {
        VideoTrack::new(TrackId::new(1), codec, None, URational::new(1, 1000))
            .with_codec_config(CodecConfig::new(config))
    }

    fn packet(units: &[&[u8]]) -> Packet {
        let framed = units.iter().flat_map(|unit| {
            let length = (unit.len() as u32).to_be_bytes();
            [&length[..], unit].concat()
        });
        Packet::new(TrackId::new(1), framed.collect())
    }

    // `first_mb_in_slice` 0 is the bit 1. Then `slice_type`: 7 is 0001000, 5 is 00110,
    // 2 is 011, and 6 is 00111.
    const I_SLICE: &[u8] = &[0x61, 0b1000_1000];
    const I_SLICE_ALONE: &[u8] = &[0x61, 0b1011_0000];
    const P_SLICE: &[u8] = &[0x41, 0b1001_1000];
    const B_SLICE: &[u8] = &[0x01, 0b1001_1100];

    #[test]
    fn h264_starts_on_idr_intra_and_recovery_point_pictures() {
        let track = track(VideoCodecId::H264, vec![1, 100, 0, 40, 0xff]);
        let starts = |units: &[&[u8]]| can_start_on(&track, &packet(units));
        assert!(starts(&[&[0x65, 0x88]]), "IDR");
        assert!(starts(&[I_SLICE]));
        assert!(starts(&[&[0x67, 1, 2], I_SLICE, I_SLICE_ALONE]));
        assert!(!starts(&[P_SLICE]));
        assert!(!starts(&[B_SLICE]));
        assert!(!starts(&[I_SLICE, P_SLICE]), "one slice is not intra");
        // The recovery point after a message with a size of 256.
        let mut unit = vec![0x06, 5, 255, 1];
        unit.extend([7; 256]);
        assert!(!starts(&[&[&unit[..], &[0x80]].concat(), P_SLICE]));
        unit.extend([6, 1, 0xc4, 0x80]);
        assert!(starts(&[&unit, P_SLICE]));
        // Nothing to go by.
        assert!(!starts(&[]));
        assert!(!starts(&[&[0x67, 1, 2]]));
        for cut in [
            &[0x06][..],
            &[0x06, 255],
            &[0x06, 5, 9, 1],
            &[0x61],
            &[0x61, 0],
        ] {
            assert!(!starts(&[cut]), "{cut:?}");
        }
    }

    #[test]
    fn emulation_prevention_is_not_part_of_a_message() {
        // Without the 3 taken out, the size would end one byte early and leave a 6.
        let unit = [0x06, 5, 4, 0, 0, 3, 1, 6, 9, 0, 0x80];
        assert_eq!(has_recovery_point(&unit), Some(false));
    }

    #[test]
    fn the_other_codecs_use_what_there_is() {
        let mut config = vec![0; 22];
        config[21] = 3;
        let hevc = track(VideoCodecId::Hevc, config);
        assert!(can_start_on(&hevc, &packet(&[&[21 << 1, 1]])), "CRA");
        assert!(!can_start_on(&hevc, &packet(&[&[1 << 1, 1]])));

        let vp9 = track(VideoCodecId::Vp9, Vec::new());
        let mut coded = packet(&[&[1]]);
        assert!(!can_start_on(&vp9, &coded));
        coded.is_keyframe = true;
        assert!(can_start_on(&vp9, &coded));
    }
}
