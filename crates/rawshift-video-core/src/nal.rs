//! NAL-unit framing for the H.264 and HEVC families.
//!
//! A [`Packet`](crate::Packet) holds an H.264/HEVC access unit as
//! **length-prefixed** NAL units, with the prefix width declared once, in the
//! track's `avcC`/`hvcC` configuration record. MP4 and Matroska store them so.
//! AVI and MXF normally store Annex B start codes, and [`NalStream`](crate::NalStream)
//! converts those. Both the demuxers and the decoders need to walk that framing,
//! so it lives here rather than in either.
//!
//! This module reads framing, NAL headers, and the one message that tells where
//! decoding can start, the recovery point of H.264. It never parses a parameter
//! set or a slice, which [`h264`](crate::h264) does as far as the order of the
//! pictures needs it.

use crate::id::VideoCodecId;
use crate::track::CodecConfig;

/// The width, in bytes, of the length prefix before each NAL unit.
///
/// Legal values are 1, 2 and 4. Three-byte prefixes are representable in the
/// configuration record's two-bit field but are not legal, and are rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NalLengthSize(u8);

impl NalLengthSize {
    /// Wrap a prefix width, rejecting anything but 1, 2, or 4.
    #[must_use]
    pub const fn new(bytes: u8) -> Option<Self> {
        match bytes {
            1 | 2 | 4 => Some(Self(bytes)),
            _ => None,
        }
    }

    /// The width in bytes.
    #[must_use]
    pub const fn get(self) -> usize {
        self.0 as usize
    }

    /// Read the prefix width from an `avcC` or `hvcC` record body.
    ///
    /// Both records store `lengthSizeMinusOne` in the low two bits of a byte:
    /// offset 4 for `avcC` (ISO/IEC 14496-15 §5.3.3.1), offset 21 for `hvcC`
    /// (§8.3.3.1).
    ///
    /// Returns `None` for a record that is too short, states an illegal
    /// 3-byte prefix, or belongs to a codec with no such record.
    #[must_use]
    pub fn from_config(codec: VideoCodecId, config: &CodecConfig) -> Option<Self> {
        let bytes = config.as_bytes();
        let offset = match codec {
            VideoCodecId::H264 => 4,
            VideoCodecId::Hevc => 21,
            _ => return None,
        };
        let field = bytes.get(offset)?;
        Self::new((field & 0b11) + 1)
    }
}

/// Walk the length-prefixed NAL units of one access unit.
///
/// Yields each NAL's payload, prefix excluded. Stops at the first prefix that
/// overruns the buffer rather than panicking or yielding a truncated unit: a
/// container is untrusted input, and a truncated tail is the common shape of
/// a damaged file.
pub fn split_length_prefixed(data: &[u8], length_size: NalLengthSize) -> NalUnits<'_> {
    NalUnits {
        data,
        offset: 0,
        length_size: length_size.get(),
    }
}

/// Iterator over the NAL units of one access unit. See
/// [`split_length_prefixed`].
#[derive(Debug, Clone)]
pub struct NalUnits<'a> {
    data: &'a [u8],
    offset: usize,
    length_size: usize,
}

impl<'a> Iterator for NalUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let header_end = self.offset.checked_add(self.length_size)?;
        if header_end > self.data.len() {
            return None;
        }

        let mut length = 0usize;
        for &byte in &self.data[self.offset..header_end] {
            // At most 4 bytes, so this cannot overflow a usize on any target
            // rawshift supports (all are 32-bit or wider).
            length = (length << 8) | byte as usize;
        }

        let payload_end = header_end.checked_add(length)?;
        if payload_end > self.data.len() {
            // Truncated: stop cleanly rather than yielding a short NAL.
            return None;
        }

        self.offset = payload_end;
        Some(&self.data[header_end..payload_end])
    }
}

/// Walk the NAL units of a byte stream with start codes (ITU-T H.264 and H.265, Annex B).
///
/// A start code is two zero bytes and a one, and the zeros before it belong to
/// no unit. What comes before the first start code is left out.
pub(crate) fn split_start_codes(data: &[u8]) -> StartCodeUnits<'_> {
    StartCodeUnits {
        rest: find_start_code(data).map(|at| &data[at + 3..]),
    }
}

/// Iterator over the NAL units between start codes. See [`split_start_codes`].
#[derive(Debug, Clone)]
pub(crate) struct StartCodeUnits<'a> {
    /// What follows the last start code found.
    rest: Option<&'a [u8]>,
}

impl<'a> Iterator for StartCodeUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        loop {
            let data = self.rest?;
            let next = find_start_code(data);
            self.rest = next.map(|at| &data[at + 3..]);
            let unit = &data[..next.unwrap_or(data.len())];
            // A unit never ends with a zero byte (§7.4.1).
            let end = unit.iter().rposition(|&byte| byte != 0);
            if let Some(end) = end {
                return Some(&unit[..=end]);
            }
        }
    }
}

/// Where the first `00 00 01` of `data` is.
fn find_start_code(data: &[u8]) -> Option<usize> {
    let mut at = 0;
    // The last byte of three tells how far the next start code is at least.
    while let Some(&[a, b, c]) = data.get(at..).and_then(<[u8]>::first_chunk) {
        match (a, b, c) {
            (0, 0, 1) => return Some(at),
            (_, _, 0) => at += 1,
            _ => at += 3,
        }
    }
    None
}

/// The parameter sets, and other NAL units, in the body of an `avcC` or `hvcC` record
/// (ISO/IEC 14496-15 §5.3.3.1 and §8.3.3.1). Those of a damaged record end where it does.
pub(crate) fn configuration_units(codec: VideoCodecId, record: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    match codec {
        VideoCodecId::H264 => avcc_units(record, &mut out),
        VideoCodecId::Hevc => hvcc_units(record, &mut out),
        _ => None,
    };
    out
}

fn avcc_units<'a>(record: &'a [u8], out: &mut Vec<&'a [u8]>) -> Option<()> {
    let mut rest = record.get(5..)?;
    for mask in [0x1f, 0xff] {
        let (&count, units) = rest.split_first()?;
        rest = sized_units(units, (count & mask).into(), out)?;
    }
    Some(())
}

fn hvcc_units<'a>(record: &'a [u8], out: &mut Vec<&'a [u8]>) -> Option<()> {
    let (&arrays, mut rest) = record.get(22..)?.split_first()?;
    for _ in 0..arrays {
        let (&[_kind, high, low], units) = rest.split_first_chunk()?;
        rest = sized_units(units, u16::from_be_bytes([high, low]), out)?;
    }
    Some(())
}

/// Adds `count` units, each behind its length in two bytes, and returns what follows.
fn sized_units<'a>(mut rest: &'a [u8], count: u16, out: &mut Vec<&'a [u8]>) -> Option<&'a [u8]> {
    for _ in 0..count {
        let (size, tail) = rest.split_first_chunk()?;
        let (unit, tail) = tail.split_at_checked(u16::from_be_bytes(*size).into())?;
        out.push(unit);
        rest = tail;
    }
    Some(rest)
}

/// Whether an access unit is a random access point — a picture a decoder can
/// start on with no earlier data, and get it and every picture shown after it
/// exactly as when decoding from the start.
///
/// Read from the bitstream rather than from the container's sync-sample table,
/// because the bitstream is authoritative and container indices are a
/// well-known source of wrong keyframe flags.
///
/// - **H.264**: an IDR picture, or a reference picture with a recovery point
///   message that promises an exact match from that picture on, as the first
///   picture of an open group has. An intra picture without that message does not
///   count, because later pictures can refer past it. Nor does the start of a
///   gradual refresh, which takes several pictures to complete.
/// - **HEVC**: an IRAP picture of the base layer: BLA, IDR, or CRA. The leading
///   pictures of a CRA picture that cannot be decoded are shown before it. A
///   gradual refresh does not count here either.
///
/// `None` when this function cannot tell: the codec has no NAL framing (AV1,
/// VP9, ProRes), or `config` states no legal prefix width. A demuxer then uses
/// what its container says. `Some(false)` for a malformed or empty access unit.
#[must_use]
pub fn is_random_access_point(
    codec: VideoCodecId,
    config: &CodecConfig,
    access_unit: &[u8],
) -> Option<bool> {
    let length_size = NalLengthSize::from_config(codec, config)?;

    let units = split_length_prefixed(access_unit, length_size);
    Some(starts_decoding(codec, units))
}

/// Whether the NAL units of an access unit make it a random access point, as
/// [`is_random_access_point`] describes it.
pub(crate) fn starts_decoding<'a>(
    codec: VideoCodecId,
    mut units: impl Iterator<Item = &'a [u8]>,
) -> bool {
    match codec {
        VideoCodecId::H264 => h264_random_access_point(units),
        // HEVC (ITU-T H.265 §7.3.1.2 and Table 7-1): a bit, six bits of type, six
        // of layer, and three of temporal id. Types 16..=21 are BLA, IDR and CRA,
        // every one of which is a random access point. 22 and 23 are reserved, and
        // decoders skip them.
        VideoCodecId::Hevc => units.any(|nal| {
            matches!(nal, [first, second, ..]
                if matches!(first >> 1, 16..=21) && first & 1 == 0 && second >> 3 == 0)
        }),
        _ => false,
    }
}

/// The H.264 part of [`is_random_access_point`].
fn h264_random_access_point<'a>(units: impl Iterator<Item = &'a [u8]>) -> bool {
    let mut recovers = false;
    for unit in units {
        let Some(&header) = unit.first() else {
            continue;
        };
        // ITU-T H.264 Table 7-1. The messages of a picture come before its slices, so
        // the first slice decides. One of a second field can still follow.
        match header & 0x1f {
            5 => return true,
            // `nal_ref_idc` 0 is a picture that nothing refers to, so those after it
            // refer to earlier ones.
            1 | 2 => return recovers && header & 0x60 != 0,
            6 => recovers |= recovers_at_once(unit).unwrap_or(false),
            _ => {}
        }
    }
    false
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

/// Whether a supplemental enhancement unit has a recovery point message, type 6, with a
/// `recovery_frame_cnt` of 0 and `exact_match_flag` set (§D.1.8 and §D.2.8).
fn recovers_at_once(unit: &[u8]) -> Option<bool> {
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
            // The count is an Exp-Golomb code, which writes 0 as the bit 1. The flag follows.
            return Some(size > 0 && bytes.next()? >> 6 == 0b11);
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

    /// Frame `nals` with 4-byte length prefixes, as MP4 stores them.
    fn framed(nals: &[&[u8]]) -> Vec<u8> {
        let mut out = Vec::new();
        for nal in nals {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
        out
    }

    fn four() -> NalLengthSize {
        NalLengthSize::new(4).expect("4 is legal")
    }

    #[test]
    fn only_legal_prefix_widths_are_accepted() {
        assert!(NalLengthSize::new(1).is_some());
        assert!(NalLengthSize::new(2).is_some());
        assert!(NalLengthSize::new(4).is_some());
        // 3 is representable in the two-bit field but is not legal.
        assert!(NalLengthSize::new(3).is_none());
        assert!(NalLengthSize::new(0).is_none());
        assert!(NalLengthSize::new(8).is_none());
    }

    #[test]
    fn avcc_length_size_comes_from_byte_four() {
        // lengthSizeMinusOne = 3 -> 4-byte prefixes. 0xff sets the reserved
        // high bits too, as real records do.
        let cfg = CodecConfig::new(vec![0x01, 0x64, 0x00, 0x28, 0xff]);
        assert_eq!(
            NalLengthSize::from_config(VideoCodecId::H264, &cfg).map(NalLengthSize::get),
            Some(4)
        );

        // lengthSizeMinusOne = 1 -> 2-byte prefixes.
        let cfg = CodecConfig::new(vec![0x01, 0x64, 0x00, 0x28, 0xfd]);
        assert_eq!(
            NalLengthSize::from_config(VideoCodecId::H264, &cfg).map(NalLengthSize::get),
            Some(2)
        );
    }

    #[test]
    fn hvcc_length_size_comes_from_byte_twenty_one() {
        let mut bytes = vec![0u8; 22];
        bytes[21] = 0xff; // lengthSizeMinusOne = 3
        let cfg = CodecConfig::new(bytes);
        assert_eq!(
            NalLengthSize::from_config(VideoCodecId::Hevc, &cfg).map(NalLengthSize::get),
            Some(4)
        );
    }

    #[test]
    fn an_illegal_three_byte_prefix_is_rejected_not_rounded() {
        // lengthSizeMinusOne = 2 means a 3-byte prefix, which is illegal.
        let cfg = CodecConfig::new(vec![0x01, 0x64, 0x00, 0x28, 0xfe]);
        assert_eq!(NalLengthSize::from_config(VideoCodecId::H264, &cfg), None);
    }

    #[test]
    fn a_truncated_config_record_yields_no_length_size() {
        assert_eq!(
            NalLengthSize::from_config(VideoCodecId::H264, &CodecConfig::new(vec![0x01, 0x64])),
            None
        );
        assert_eq!(
            NalLengthSize::from_config(VideoCodecId::Hevc, &CodecConfig::new(vec![0u8; 10])),
            None
        );
        assert_eq!(
            NalLengthSize::from_config(VideoCodecId::H264, &CodecConfig::default()),
            None
        );
    }

    #[test]
    fn codecs_without_nal_framing_have_no_length_size() {
        let cfg = CodecConfig::new(vec![0xff; 32]);
        assert_eq!(NalLengthSize::from_config(VideoCodecId::Av1, &cfg), None);
        assert_eq!(NalLengthSize::from_config(VideoCodecId::ProRes, &cfg), None);
    }

    #[test]
    fn splitting_yields_each_nal_without_its_prefix() {
        let au = framed(&[&[0x65, 0xaa], &[0x41, 0xbb, 0xcc]]);
        let nals: Vec<_> = split_length_prefixed(&au, four()).collect();
        assert_eq!(nals, vec![&[0x65, 0xaa][..], &[0x41, 0xbb, 0xcc][..]]);
    }

    #[test]
    fn splitting_handles_every_legal_prefix_width() {
        for width in [1u8, 2, 4] {
            let size = NalLengthSize::new(width).expect("legal");
            let mut au = Vec::new();
            let payload = [0x65, 0x01, 0x02];
            au.extend_from_slice(&(payload.len() as u32).to_be_bytes()[4 - size.get()..]);
            au.extend_from_slice(&payload);

            let nals: Vec<_> = split_length_prefixed(&au, size).collect();
            assert_eq!(nals, vec![&payload[..]], "width {width}");
        }
    }

    #[test]
    fn a_truncated_trailing_nal_is_dropped_not_yielded_short() {
        // A well-formed NAL, then a prefix claiming 100 bytes with 2 present.
        let mut au = framed(&[&[0x65, 0xaa]]);
        au.extend_from_slice(&100u32.to_be_bytes());
        au.extend_from_slice(&[0xde, 0xad]);

        let nals: Vec<_> = split_length_prefixed(&au, four()).collect();
        assert_eq!(nals, vec![&[0x65, 0xaa][..]], "the good NAL must survive");
    }

    #[test]
    fn a_truncated_prefix_terminates_cleanly() {
        let au = vec![0x00, 0x00]; // two bytes of a four-byte prefix
        assert_eq!(split_length_prefixed(&au, four()).count(), 0);
    }

    #[test]
    fn empty_input_yields_nothing() {
        assert_eq!(split_length_prefixed(&[], four()).count(), 0);
    }

    #[test]
    fn a_zero_length_nal_does_not_stall_the_iterator() {
        // A zero-length NAL is degenerate but must not loop forever.
        let au = framed(&[&[], &[0x65]]);
        let nals: Vec<_> = split_length_prefixed(&au, four()).collect();
        assert_eq!(nals.len(), 2);
        assert!(nals[0].is_empty());
    }

    fn avcc() -> CodecConfig {
        CodecConfig::new(vec![0x01, 0x64, 0x00, 0x28, 0xff])
    }

    fn hvcc() -> CodecConfig {
        let mut bytes = vec![0u8; 22];
        bytes[21] = 0xff;
        CodecConfig::new(bytes)
    }

    #[test]
    fn h264_idr_slices_are_random_access_points() {
        // NAL type 5 = IDR.
        let idr = framed(&[&[0x65, 0x88]]);
        let is_rap = |au: &[u8]| is_random_access_point(VideoCodecId::H264, &avcc(), au);
        assert_eq!(is_rap(&idr), Some(true));

        // NAL type 1 = a non-IDR slice.
        let inter = framed(&[&[0x41, 0x9a]]);
        assert_eq!(is_rap(&inter), Some(false));
    }

    const SPS: &[u8] = &[0x67, 1, 2];
    const REFERENCE_SLICE: &[u8] = &[0x61, 0b1000_1000];
    const LAST_SLICE: &[u8] = &[0x01, 0b1001_1100];

    /// A recovery point message that starts with `bits`, after a message of 256 bytes.
    fn recovery_point(bits: u8) -> Vec<u8> {
        let mut unit = vec![0x06, 5, 255, 1];
        unit.extend([7; 256]);
        unit.extend([6, 1, bits, 0x80]);
        unit
    }

    #[test]
    fn h264_recovery_points_count_where_everything_after_them_is_exact() {
        let is_rap = |units: &[&[u8]]| {
            is_random_access_point(VideoCodecId::H264, &avcc(), &framed(units)).unwrap()
        };
        // `recovery_frame_cnt` 0 is the bit 1, and `exact_match_flag` is the next.
        let at_once = recovery_point(0b1100_0100);
        assert!(is_rap(&[SPS, &at_once, REFERENCE_SLICE]));
        assert!(is_rap(&[&at_once, REFERENCE_SLICE, LAST_SLICE]));
        // A count of 1 and one of 19, as at the start of a gradual refresh.
        for later in [0b0101_0010, 0b0000_1010] {
            assert!(!is_rap(&[&recovery_point(later), REFERENCE_SLICE]));
        }
        let inexact = recovery_point(0b1000_0100);
        assert!(!is_rap(&[&inexact, REFERENCE_SLICE]));
        assert!(!is_rap(&[&at_once, LAST_SLICE]), "not a reference picture");
        assert!(!is_rap(&[REFERENCE_SLICE, &at_once]), "of a second field");
        // An intra picture alone, which later pictures can refer past.
        assert!(!is_rap(&[SPS, REFERENCE_SLICE]));
        // Without a picture there is nothing to start on.
        assert!(!is_rap(&[&at_once]));
        assert!(!is_rap(&[]));
        for cut in [
            &[0x06][..],
            &[0x06, 255],
            &[0x06, 5, 9, 1],
            &[0x06, 6, 0, 0xff],
            &[0x06, 6, 1],
        ] {
            assert!(!is_rap(&[cut, REFERENCE_SLICE]), "{cut:?}");
        }
    }

    #[test]
    fn emulation_prevention_is_not_part_of_a_message() {
        // Without the 3 taken out, the size would end one byte early, before a recovery point.
        let unit = [0x06, 5, 4, 0, 0, 3, 1, 6, 1, 0xc4, 0x80];
        assert_ne!(recovers_at_once(&unit), Some(true));
    }

    #[test]
    fn h264_parameter_sets_before_the_idr_do_not_hide_it() {
        // Real keyframe access units lead with SPS (7) and PPS (8).
        let au = framed(&[&[0x67, 0x64], &[0x68, 0xee], &[0x65, 0x88]]);
        assert_eq!(
            is_random_access_point(VideoCodecId::H264, &avcc(), &au),
            Some(true)
        );
    }

    #[test]
    fn hevc_irap_types_are_random_access_points() {
        // Types 16..=21 are the IRAP types in use; check the edges and the middle.
        for nal_type in [16u8, 19, 20, 21] {
            let au = framed(&[&[nal_type << 1, 0x01]]);
            assert_eq!(
                is_random_access_point(VideoCodecId::Hevc, &hvcc(), &au),
                Some(true),
                "type {nal_type} should be IRAP"
            );
        }
    }

    #[test]
    fn hevc_trailing_pictures_are_not_random_access_points() {
        // Types 0..=15 are the non-IRAP leading/trailing range; 22+ is
        // reserved or non-VCL.
        for nal_type in [0u8, 1, 8, 9, 15, 22, 23, 24, 32] {
            let au = framed(&[&[nal_type << 1, 0x01]]);
            assert_eq!(
                is_random_access_point(VideoCodecId::Hevc, &hvcc(), &au),
                Some(false),
                "type {nal_type} should not be IRAP"
            );
        }
    }

    #[test]
    fn only_the_base_layer_makes_an_hevc_random_access_point() {
        // A second view or layer can have a keyframe of its own.
        for second in [0b0000_1001, 0b1000_0001] {
            let au = framed(&[&[1 << 1, 0x01], &[19 << 1, second]]);
            assert_eq!(
                is_random_access_point(VideoCodecId::Hevc, &hvcc(), &au),
                Some(false)
            );
        }
        let au = framed(&[&[19 << 1 | 1, 0x01]]);
        assert_eq!(
            is_random_access_point(VideoCodecId::Hevc, &hvcc(), &au),
            Some(false)
        );
    }

    #[test]
    fn without_framing_the_answer_is_unknown_rather_than_no() {
        // A demuxer falls back to its container on None, so "no" here would
        // hide every keyframe of an AV1, VP9, or ProRes track.
        let au = framed(&[&[0x65, 0x88]]);
        for codec in [VideoCodecId::Av1, VideoCodecId::Vp9, VideoCodecId::ProRes] {
            assert_eq!(is_random_access_point(codec, &avcc(), &au), None);
        }
        // Nor can an H.264 track without a usable record be read.
        assert_eq!(
            is_random_access_point(VideoCodecId::H264, &CodecConfig::default(), &au),
            None
        );
    }

    #[test]
    fn a_malformed_access_unit_is_not_a_random_access_point() {
        for au in [&[][..], &[0x00, 0x00]] {
            assert_eq!(
                is_random_access_point(VideoCodecId::H264, &avcc(), au),
                Some(false)
            );
        }
    }
}
