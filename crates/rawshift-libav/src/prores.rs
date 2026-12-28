//! What has to be known about a ProRes frame before FFmpeg gets it.
//!
//! FFmpeg does not ask `get_format` when only the size of a ProRes frame changes, before
//! version 9. And it does not notice a frame whose second field is missing. Both are in the
//! frame header (SMPTE RDD 36, 5.1 and 5.2), so this reads them. Pure functions over bytes.

use crate::ChromaSubsampling;
use crate::layout::Layout;

/// The start of the frame header in a packet, after the size and the `icpf` mark.
const FRAME_HEADER: usize = 8;

/// The facts about a coded frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Header {
    pub width: u32,
    pub height: u32,
    pub layout: Layout,
    /// Whether the frame is coded as two fields and ends after the first.
    pub lacks_field: bool,
}

impl Header {
    /// Reads the header of the frame in `packet`. `None` for one that FFmpeg refuses for
    /// its header alone.
    pub fn read(packet: &[u8]) -> Option<Self> {
        // The shortest packet that FFmpeg looks into.
        if packet.len() < 28 || &packet[4..8] != b"icpf" {
            return None;
        }
        let header = &packet[FRAME_HEADER..];
        let size = |at| u32::from(u16::from_be_bytes([header[at], header[at + 1]]));
        // Where the first picture is, its header has its size after one byte.
        let first = header.get(size(0) as usize..)?;
        let is_interlaced = header[12] >> 2 & 3 != 0;
        let picture = first
            .get(1..5)
            .map(|bytes| u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        Some(Self {
            width: size(8),
            height: size(10),
            layout: Layout {
                chroma: if header[12] >> 6 == 3 {
                    ChromaSubsampling::Cs444
                } else {
                    ChromaSubsampling::Cs422
                },
                // The code of the container says whether it is 10 or 12. The samples take
                // the same space.
                bit_depth: 10,
                full_range: false,
                alpha: header[17] & 0xf != 0,
            },
            lacks_field: is_interlaced
                && picture.is_some_and(|picture| picture as usize == first.len()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame with a header of 20 bytes and `pictures` of those lengths.
    fn frame(flags: u8, alpha: u8, pictures: &[usize]) -> Vec<u8> {
        let mut out = b"\0\0\0\0icpf".to_vec();
        let mut header = [0; 20];
        header[1] = 20;
        header[8..12].copy_from_slice(&[0x07, 0x80, 0x04, 0x38]);
        header[12] = flags;
        header[17] = alpha;
        out.extend(header);
        for &length in pictures {
            let mut picture = vec![0; length];
            picture[0] = 8 << 3;
            picture[1..5].copy_from_slice(&(length as u32).to_be_bytes());
            out.extend(picture);
        }
        out
    }

    #[test]
    fn the_size_chroma_and_alpha_are_read() {
        let read = |flags, alpha| {
            let header = Header::read(&frame(flags, alpha, &[8])).unwrap();
            assert_eq!((header.width, header.height), (1920, 1080));
            (header.layout.chroma, header.layout.alpha)
        };
        assert_eq!(read(0x80, 0), (ChromaSubsampling::Cs422, false));
        assert_eq!(read(0xc0, 0), (ChromaSubsampling::Cs444, false));
        assert_eq!(read(0xc0, 2), (ChromaSubsampling::Cs444, true));
        // The high bits next to the alpha mode are reserved.
        assert_eq!(read(0x80, 0x10), (ChromaSubsampling::Cs422, false));
    }

    #[test]
    fn a_missing_second_field_is_found() {
        let lacks = |flags, pictures: &[usize]| {
            let packet = frame(flags, 0, pictures);
            Header::read(&packet).unwrap().lacks_field
        };
        // Progressive, and the two orders of fields.
        assert!(!lacks(0x80, &[64]));
        for flags in [0x84, 0x88] {
            assert!(lacks(flags, &[64]));
            assert!(!lacks(flags, &[64, 64]));
        }
        // FFmpeg sees what is left of a cut second field, and fails.
        let mut cut = frame(0x84, 0, &[64, 64]);
        cut.truncate(28 + 65);
        assert!(!Header::read(&cut).unwrap().lacks_field);
    }

    #[test]
    fn other_bytes_are_left_to_ffmpeg() {
        let whole = frame(0x84, 0, &[64, 64]);
        for length in 0..28 {
            assert_eq!(Header::read(&whole[..length]), None);
        }
        for length in 28..whole.len() {
            assert!(Header::read(&whole[..length]).is_some());
        }
        let mut other = whole.clone();
        other[4] = b'x';
        assert_eq!(Header::read(&other), None);
        // A header that is longer than the packet.
        let mut long = whole;
        long[8] = 0xff;
        assert_eq!(Header::read(&long), None);
    }
}
