//! Container detection from the first bytes of a file.
//!
//! It lives here, and not in the container crates, because recognising a
//! container must not depend on which demuxers a build includes: "this is an
//! MP4 and this build cannot read it" is a different answer from "this is not
//! a video file".

use crate::id::ContainerId;

/// The EBML magic every Matroska and WebM file starts with.
const EBML_MAGIC: [u8; 4] = [0x1a, 0x45, 0xdf, 0xa3];

/// The first eleven bytes of an MXF partition pack key (SMPTE ST 377-1), which
/// starts every MXF file without a run-in.
const MXF_PARTITION_PACK: [u8; 11] = [
    0x06, 0x0e, 0x2b, 0x34, 0x02, 0x05, 0x01, 0x01, 0x0d, 0x01, 0x02,
];

/// Which container `data`, a prefix of a file, looks like.
///
/// 64 bytes are enough for every container. Shorter input is fine, and gives
/// `None` where it ends before the signature does. A result says what the
/// signature claims, not that the file is valid or that this build can open it.
#[must_use]
pub fn detect(data: &[u8]) -> Option<ContainerId> {
    if data.starts_with(&EBML_MAGIC) {
        // WebM is Matroska restricted to royalty-free codecs, and says so in
        // the DocType string of this header. The header is small, so looking
        // for the string in a short prefix avoids an EBML parser here. The
        // bound keeps track content from being read as a DocType.
        let header = &data[..data.len().min(64)];
        return Some(if header.windows(4).any(|w| w == b"webm") {
            ContainerId::WebM
        } else {
            ContainerId::Matroska
        });
    }
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"AVI ") {
        return Some(ContainerId::Avi);
    }
    if data.starts_with(&MXF_PARTITION_PACK) {
        return Some(ContainerId::Mxf);
    }

    match data.get(4..8)? {
        // The major brand follows the box header. QuickTime's is `qt  `; every
        // other brand in practice means MP4.
        b"ftyp" if data.get(8..12) == Some(b"qt  ") => Some(ContainerId::Mov),
        b"ftyp" => Some(ContainerId::Mp4),
        // Old QuickTime files have no `ftyp` at all.
        b"moov" | b"mdat" | b"wide" | b"skip" | b"free" => Some(ContainerId::Mov),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avi_and_mxf_are_named() {
        assert_eq!(detect(b"RIFF\x24\0\0\0AVI LIST"), Some(ContainerId::Avi));
        // RIFF also holds WAV and WebP.
        assert_eq!(detect(b"RIFF\x24\0\0\0WAVEfmt "), None);
        assert_eq!(detect(b"RIFF\x24\0\0\0WEBPVP8 "), None);

        let mut mxf = MXF_PARTITION_PACK.to_vec();
        mxf.extend_from_slice(&[0x01, 0x01, 0x02, 0x04, 0x00]);
        assert_eq!(detect(&mxf), Some(ContainerId::Mxf));
        // An SMPTE key that is not a partition pack.
        mxf[10] = 0x01;
        assert_eq!(detect(&mxf), None);
    }

    #[test]
    fn short_input_is_none_and_never_panics() {
        for file in [&b"RIFF\0\0\0\0AVI "[..], &MXF_PARTITION_PACK, &EBML_MAGIC] {
            for len in 0..file.len() {
                assert_eq!(detect(&file[..len]), None, "{len} bytes");
            }
            assert!(detect(file).is_some());
        }
    }
}
