//! What the registered labels in a descriptor mean.

use rawshift_video_core::{AudioCodecId, CicpColor, FourCc, VideoCodecId};

use crate::klv::Label;

/// What a label names, past the prefix and the version that all share.
fn name(label: Option<Label>) -> [u8; 8] {
    label.map_or([0; 8], |label| {
        let [_, _, _, _, _, _, _, _, name @ ..] = label;
        name
    })
}

/// How the essence of a track is mapped into the generic container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    kind: u8,
    /// The two bytes that each mapping defines for itself.
    detail: [u8; 2],
}

impl Mapping {
    const D10: u8 = 0x01;
    const DV: u8 = 0x02;
    const MPEG: u8 = 0x04;
    const UNCOMPRESSED: u8 = 0x05;
    const WAVE: u8 = 0x06;
    const JPEG_2000: u8 = 0x0c;
    /// H.264 as NAL units, and as a byte stream. The register tells them apart, and also
    /// for HEVC.
    const AVC_UNITS: u8 = 0x0f;
    const AVC: u8 = 0x10;
    const VC3: u8 = 0x11;
    const AAC: [u8; 3] = [0x16, 0x17, 0x18];
    const PRORES: u8 = 0x1c;
    const HEVC_UNITS: u8 = 0x1f;
    const HEVC: u8 = 0x20;

    /// Read an essence container label. `None` for one outside the register,
    /// such as those of Avid.
    pub fn new(label: Option<Label>) -> Option<Self> {
        match name(label) {
            [0x0d, 0x01, 0x03, 0x01, 0x02, kind, a, b] => Some(Self {
                kind,
                detail: [a, b],
            }),
            _ => None,
        }
    }

    /// Whether the samples are plain PCM, whose size gives their count.
    pub fn is_wave(self) -> bool {
        self.kind == Self::WAVE
    }

    /// Whether the essence is one element for the whole track, and not one per
    /// frame. `None` for a wrapping that this does not know.
    pub fn is_clip_wrapped(self) -> Option<bool> {
        let [a, b] = self.detail;
        let is_coded_by_mpeg = matches!(
            self.kind,
            Self::MPEG | Self::AVC_UNITS | Self::AVC | Self::HEVC_UNITS | Self::HEVC
        );
        match (self.kind, a, b) {
            (Self::D10, ..) => Some(false),
            (kind, _, 1) if is_coded_by_mpeg || kind == Self::DV => Some(false),
            (kind, _, 2) if is_coded_by_mpeg || kind == Self::DV => Some(true),
            _ if is_coded_by_mpeg => None,
            (Self::UNCOMPRESSED, _, b) if b % 4 == 1 => Some(false),
            (Self::UNCOMPRESSED, _, b) if b % 4 == 2 => Some(true),
            (Self::UNCOMPRESSED | Self::DV, ..) => None,
            // Broadcast Wave and AES3, in that order.
            (Self::WAVE, 1 | 3, _) => Some(false),
            (Self::WAVE, 2 | 4, _) => Some(true),
            (Self::WAVE, ..) => None,
            (_, 1, _) => Some(false),
            (_, 2, _) => Some(true),
            _ => None,
        }
    }
}

/// The codec of a picture track, from the label of its coding and, where that is
/// missing or general, from its mapping.
pub fn video_codec(coding: Option<Label>, mapping: Option<Mapping>) -> VideoCodecId {
    match (name(coding), mapping.map(|mapping| mapping.kind)) {
        ([0x04, 0x01, 0x02, 0x02, 0x01, 0x30..=0x3f, ..], _) => VideoCodecId::H264,
        ([0x04, 0x01, 0x02, 0x02, 0x01, 0x40..=0x46, ..], _) => VideoCodecId::Hevc,
        // The register's label, and that of Avid.
        (
            [0x04, 0x01, 0x02, 0x02, 0x03, 0x06, ..] | [0x0e, 0x04, 0x02, 0x01, 0x02, 0x11, ..],
            _,
        ) => VideoCodecId::ProRes,
        ([0x04, 0x01, 0x02, ..], _) => VideoCodecId::Other,
        (_, Some(Mapping::AVC_UNITS | Mapping::AVC)) => VideoCodecId::H264,
        (_, Some(Mapping::HEVC_UNITS | Mapping::HEVC)) => VideoCodecId::Hevc,
        (_, Some(Mapping::PRORES)) => VideoCodecId::ProRes,
        _ => VideoCodecId::Other,
    }
}

/// The four-character code of a ProRes profile, which QuickTime files store and the label
/// of the coding names. `None` for any other label.
pub fn prores_code(coding: Option<Label>) -> Option<FourCc> {
    let [0x04, 0x01, 0x02, 0x02, 0x03, 0x06, profile, _] = name(coding) else {
        return None;
    };
    let code = match profile {
        1 => b"apco",
        2 => b"apcs",
        3 => b"apcn",
        4 => b"apch",
        5 => b"ap4h",
        6 => b"ap4x",
        _ => return None,
    };
    Some(FourCc::new(*code))
}

/// Whether every picture of a track stands on its own, by its labels.
pub fn is_intra(coding: Option<Label>, mapping: Option<Mapping>) -> bool {
    let by_coding = match name(coding) {
        // Uncompressed, and DV.
        [0x04, 0x01, 0x02, 0x01, ..] | [0x04, 0x01, 0x02, 0x02, 0x02, ..] => true,
        // D-10, and the Intra profiles of H.264 and HEVC.
        [0x04, 0x01, 0x02, 0x02, 0x01, 0x02 | 0x32 | 0x44..=0x46, ..] => true,
        // JPEG 2000, VC-3, ProRes, and JPEG XS.
        [0x04, 0x01, 0x02, 0x02, 0x03, 0x01 | 0x02 | 0x06 | 0x08, ..] => true,
        // VC-3 again, under its older name.
        [0x04, 0x01, 0x02, 0x02, 0x71, ..] => true,
        _ => false,
    };
    let by_mapping = mapping.is_some_and(|mapping| {
        matches!(
            mapping.kind,
            Mapping::D10
                | Mapping::DV
                | Mapping::UNCOMPRESSED
                | Mapping::JPEG_2000
                | Mapping::VC3
                | Mapping::PRORES
        )
    });
    by_coding || by_mapping
}

/// The codec of a sound track.
///
/// `is_wave` says that its descriptor is one for Broadcast Wave or AES3, which
/// tells more than the labels of older Avid files.
pub fn audio_codec(coding: Option<Label>, mapping: Option<Mapping>, is_wave: bool) -> AudioCodecId {
    match (name(coding), mapping) {
        // D-10 packs its samples with flags into AES3 words.
        (_, Some(mapping)) if mapping.kind == Mapping::D10 => AudioCodecId::Other,
        ([0x04, 0x02, 0x02, 0x01, ..], _) => AudioCodecId::Pcm,
        ([0x04, 0x02, 0x02, 0x02, 0x03, 0x02, 0x01, _], _) => AudioCodecId::Ac3,
        ([0x04, 0x02, 0x02, 0x02, 0x03, 0x03, ..], _)
        | ([0x04, 0x02, 0x02, 0x02, 0x04, 0x03 | 0x04, ..], _) => AudioCodecId::Aac,
        ([0x04, 0x02, 0x02, 0x02, ..], _) => AudioCodecId::Other,
        (_, Some(mapping)) if mapping.is_wave() => AudioCodecId::Pcm,
        (_, Some(mapping)) if Mapping::AAC.contains(&mapping.kind) => AudioCodecId::Aac,
        (_, None) if is_wave => AudioCodecId::Pcm,
        _ => AudioCodecId::Other,
    }
}

/// The colour that three labels state, in the code points of ITU-T H.273.
///
/// `full_range` is left false, because no label states it.
pub fn color(
    primaries: Option<Label>,
    transfer: Option<Label>,
    matrix: Option<Label>,
) -> CicpColor {
    // The three registers differ in the fifth byte, and number their entries in
    // the sixth.
    let entry = |label, register| match name(label) {
        [0x04, 0x01, 0x01, 0x01, r, entry, ..] if r == register => entry,
        _ => 0,
    };
    let mut out = CicpColor::UNSPECIFIED;
    out.primaries = match entry(primaries, 0x03) {
        0x01 => 6,         // SMPTE 170M
        0x02 => 5,         // BT.470 B/G
        0x03 => 1,         // BT.709
        0x04 => 9,         // BT.2020
        0x05 | 0x08 => 10, // CIE XYZ
        0x06 => 12,        // P3 D65
        0x0a => 11,        // DCI-P3
        _ => 2,
    };
    out.transfer = match entry(transfer, 0x01) {
        0x01 => 4,        // BT.470, gamma 2.2
        0x02 | 0x04 => 1, // BT.709, and SMPTE 274M and 296M, which use its curve
        0x03 => 7,        // SMPTE 240M
        0x05 => 12,       // BT.1361
        0x06 => 8,        // linear
        0x07 => 17,       // SMPTE ST 428-1
        0x08 => 11,       // xvYCC
        0x09 => 14,       // BT.2020
        0x0a => 16,       // PQ
        0x0b => 18,       // HLG
        _ => 2,
    };
    out.matrix = match entry(matrix, 0x02) {
        0x01 => 6, // BT.601
        0x02 => 1, // BT.709
        0x03 => 7, // SMPTE 240M
        0x04 => 8, // YCgCo
        0x05 => 0, // RGB
        0x06 => 9, // BT.2020, non-constant luminance
        _ => 2,
    };
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(name: [u8; 8]) -> Option<Label> {
        let mut out = [6, 0x0e, 0x2b, 0x34, 4, 1, 1, 9, 0, 0, 0, 0, 0, 0, 0, 0];
        out[8..].copy_from_slice(&name);
        Some(out)
    }

    fn mapping(kind: u8, a: u8, b: u8) -> Option<Mapping> {
        Mapping::new(label([0x0d, 1, 3, 1, 2, kind, a, b]))
    }

    #[test]
    fn a_picture_codec_comes_from_its_coding_or_its_mapping() {
        use VideoCodecId::{H264, Hevc, Other, ProRes};
        let codec = |coding, mapping| video_codec(coding, mapping);
        let avc = mapping(0x10, 0x60, 1);
        assert_eq!(codec(label([4, 1, 2, 2, 1, 0x31, 0x11, 1]), None), H264);
        assert_eq!(codec(None, avc), H264);
        assert_eq!(codec(None, mapping(0x0f, 0x60, 1)), H264);
        assert_eq!(codec(label([4, 1, 2, 2, 1, 0x41, 0x20, 1]), None), Hevc);
        assert_eq!(codec(label([4, 1, 2, 2, 1, 0x45, 0x20, 0]), None), Hevc);
        assert_eq!(codec(None, mapping(0x1f, 0x60, 1)), Hevc);
        assert_eq!(codec(None, mapping(0x20, 0x60, 2)), Hevc);
        assert_eq!(codec(label([4, 1, 2, 2, 3, 6, 3, 0]), None), ProRes);
        assert_eq!(codec(label([0x0e, 4, 2, 1, 2, 0x11, 0, 0]), None), ProRes);
        assert_eq!(codec(None, mapping(0x1c, 1, 0)), ProRes);
        for (profile, code) in [(1, Some(b"apco")), (6, Some(b"ap4x")), (0, None), (7, None)] {
            let coding = label([4, 1, 2, 2, 3, 6, profile, 0]);
            assert_eq!(prores_code(coding).map(FourCc::get), code.copied());
        }
        assert_eq!(prores_code(label([4, 1, 2, 2, 3, 2, 1, 0])), None);
        // MPEG-2, whatever the mapping says.
        assert_eq!(codec(label([4, 1, 2, 2, 1, 4, 3, 0]), avc), Other);
        assert_eq!(codec(None, None), Other);
    }

    #[test]
    fn intra_codecs_are_known_by_either_label() {
        assert!(is_intra(label([4, 1, 2, 2, 1, 0x32, 0x21, 1]), None));
        assert!(!is_intra(label([4, 1, 2, 2, 1, 0x31, 0x11, 1]), None));
        assert!(is_intra(label([4, 1, 2, 2, 1, 0x45, 0x20, 0]), None));
        assert!(!is_intra(label([4, 1, 2, 2, 1, 0x42, 0x20, 0]), None));
        assert!(!is_intra(None, mapping(0x10, 0x60, 1)));
        assert!(is_intra(None, mapping(0x02, 0x41, 1)));
        assert!(!is_intra(None, None));
    }

    #[test]
    fn a_sound_codec_comes_from_its_coding_or_its_mapping() {
        let codec = |coding, mapping| audio_codec(coding, mapping, false);
        let wave = mapping(0x06, 1, 0);
        assert_eq!(codec(None, wave), AudioCodecId::Pcm);
        let pcm = label([4, 2, 2, 1, 0x7f, 0, 0, 0]);
        assert_eq!(codec(pcm, None), AudioCodecId::Pcm);
        assert_eq!(codec(pcm, mapping(1, 1, 1)), AudioCodecId::Other);
        let aac = label([4, 2, 2, 2, 4, 4, 0, 0]);
        assert_eq!(codec(aac, None), AudioCodecId::Aac);
        assert_eq!(codec(None, mapping(0x17, 1, 0)), AudioCodecId::Aac);
        let ac3 = label([4, 2, 2, 2, 3, 2, 1, 0]);
        assert_eq!(codec(ac3, wave), AudioCodecId::Ac3);
        assert_eq!(codec(None, None), AudioCodecId::Other);
        assert_eq!(audio_codec(None, None, true), AudioCodecId::Pcm);
        assert_eq!(audio_codec(aac, None, true), AudioCodecId::Aac);
    }

    #[test]
    fn each_mapping_states_its_wrapping_in_its_own_place() {
        let clip = |kind, a, b| mapping(kind, a, b).unwrap().is_clip_wrapped();
        assert_eq!(clip(0x01, 1, 2), Some(false));
        assert_eq!(clip(0x02, 0x41, 2), Some(true));
        assert_eq!(clip(0x04, 0x60, 1), Some(false));
        assert_eq!(clip(0x04, 0x60, 3), None);
        for kind in [0x0f, 0x10, 0x1f, 0x20] {
            let wrapping = [1, 2, 9].map(|b| clip(kind, 0x60, b));
            assert_eq!(wrapping, [Some(false), Some(true), None]);
        }
        assert_eq!(clip(0x05, 1, 0x71), Some(false));
        assert_eq!(clip(0x05, 1, 0x72), Some(true));
        assert_eq!(clip(0x06, 3, 0), Some(false));
        assert_eq!(clip(0x06, 2, 0), Some(true));
        assert_eq!(clip(0x06, 8, 0), None);
        assert_eq!(clip(0x11, 2, 0), Some(true));
        assert_eq!(Mapping::new(label([0x0e, 4, 3, 1, 2, 1, 1, 1])), None);
    }

    #[test]
    fn colour_labels_become_code_points() {
        let of = |register, entry| label([4, 1, 1, 1, register, entry, 0, 0]);
        let hdr = color(of(3, 4), of(1, 10), of(2, 6));
        assert_eq!((hdr.primaries, hdr.transfer, hdr.matrix), (9, 16, 9));
        assert!(!hdr.full_range);
        assert_eq!(color(None, None, None), CicpColor::UNSPECIFIED);
        // A label from the wrong register says nothing.
        assert_eq!(color(of(1, 4), of(2, 2), of(3, 2)), CicpColor::UNSPECIFIED);
    }
}
