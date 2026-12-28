//! What has to be known about a ProRes frame before FFmpeg gets it.
//!
//! FFmpeg does not ask `get_format` when only the size of a ProRes frame changes, before
//! version 9. And it does not notice a frame whose second field is missing, or a slice
//! without its alpha, and leaves old memory there. The headers of the frame, its pictures,
//! and its slices show all of that (SMPTE RDD 36, 5.1 to 5.3), so this reads them. Pure
//! functions over bytes.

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
    is_interlaced: bool,
    /// Where the first picture starts in the packet.
    first: usize,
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
        let length = size(0) as usize;
        let first = header.get(length..)?;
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
            is_interlaced,
            first: FRAME_HEADER + length,
        })
    }

    /// Whether the frame has alpha and one of its slices does not. Every slice of such a
    /// frame has at least one run of it (RDD 36, 5.3 and 5.3.3), also where it is opaque or
    /// empty. FFmpeg would leave what its buffer held before.
    ///
    /// `packet` is the one this header was read from. The work is bounded by its length,
    /// whatever size it states. `false` for a frame that FFmpeg refuses before that.
    pub fn lacks_alpha(&self, packet: &[u8]) -> bool {
        if !self.layout.alpha {
            return false;
        }
        let (fields, lines) = if self.is_interlaced { (2, 32) } else { (1, 16) };
        let columns = self.width.div_ceil(16);
        let rows = self.height.div_ceil(lines);
        let mut rest = packet.get(self.first..);
        for _ in 0..fields {
            let Some((length, mut slices)) = rest.and_then(|data| picture(data, columns, rows))
            else {
                return false;
            };
            if slices.any(ends_before_alpha) {
                return true;
            }
            rest = rest.and_then(|data| data.get(length..));
        }
        false
    }
}

/// The length that the picture at the start of `data` states, and its slices, up to the
/// first that is out of bounds. `None` for one that FFmpeg refuses.
fn picture(data: &[u8], columns: u32, rows: u32) -> Option<(usize, impl Iterator<Item = &[u8]>)> {
    let header = data.get(..8)?;
    let length = u32::from_be_bytes([header[1], header[2], header[3], header[4]]);
    let width_log2 = header[7] >> 4;
    if width_log2 > 3 || header[7] & 0xf != 0 {
        return None;
    }
    // Slices of the full width, and then ever narrower ones for the rest of the row. The
    // count in the header is not used, as FFmpeg does not either.
    let narrower = columns & ((1 << width_log2) - 1);
    let count = rows * ((columns >> width_log2) + narrower.count_ones());
    let table = data.get(usize::from(header[0] >> 3)..)?;
    let (table, mut rest) = table.split_at_checked(count as usize * 2)?;
    let slices = table.as_chunks().0.iter().map_while(move |&size| {
        let (slice, after) = rest.split_at_checked(u16::from_be_bytes(size).into())?;
        rest = after;
        Some(slice)
    });
    Some((length as usize, slices))
}

/// Whether nothing is left in a slice for the alpha, which comes after the other planes. Its
/// header has the sizes of those three, and without the third, that one takes the rest.
fn ends_before_alpha(slice: &[u8]) -> bool {
    let header = usize::from(slice.first().map_or(0, |byte| byte >> 3));
    let size = |at| usize::from(u16::from_be_bytes([slice[at], slice[at + 1]]));
    header < 8 || slice.len() >= 8 && header + size(2) + size(4) + size(6) == slice.len()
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

    /// A slice with a header of `header` bytes, one byte for each colour plane, and `alpha`
    /// bytes after them.
    fn slice(header: u8, alpha: usize) -> Vec<u8> {
        let mut out = vec![header << 3, 1, 0, 1, 0, 1, 0, 1];
        out.resize(usize::from(header), 0);
        out.resize(usize::from(header) + 3 + alpha, 0xff);
        out
    }

    /// A frame of `width` by 32 with slices of up to `1 << width_log2` macroblocks. Each of
    /// `pictures` has the slices given.
    fn sliced(width: u16, flags: u8, width_log2: u8, pictures: &[&[Vec<u8>]]) -> Vec<u8> {
        let mut out = frame(flags, 2, &[]);
        out[16..18].copy_from_slice(&width.to_be_bytes());
        out[18..20].copy_from_slice(&32_u16.to_be_bytes());
        for slices in pictures {
            let length = 8 + slices.iter().map(|slice| 2 + slice.len()).sum::<usize>();
            out.push(8 << 3);
            out.extend((length as u32).to_be_bytes());
            out.extend([0, 0, width_log2 << 4]);
            for slice in *slices {
                out.extend((slice.len() as u16).to_be_bytes());
            }
            out.extend(slices.concat());
        }
        out
    }

    fn lacks_alpha(packet: &[u8]) -> bool {
        Header::read(packet).unwrap().lacks_alpha(packet)
    }

    #[test]
    fn a_slice_without_alpha_is_found_wherever_it_is() {
        // 7 macroblocks take slices of 4, 2, and 1. A progressive picture has 2 rows here,
        // and a field has 1.
        for (flags, fields, count) in [(0x80, 1, 6), (0x84, 2, 3), (0x88, 2, 3)] {
            let whole = vec![vec![slice(8, 1); count]; fields];
            let packet = |pictures: &[Vec<Vec<u8>>]| {
                let pictures: Vec<_> = pictures.iter().map(Vec::as_slice).collect();
                sliced(97, flags, 2, &pictures)
            };
            assert!(!lacks_alpha(&packet(&whole)));
            for field in 0..fields {
                for at in 0..count {
                    // With a header that has the size of the third plane, and without it.
                    for short in [slice(8, 0), slice(6, 0), slice(6, 9)] {
                        let mut pictures = whole.clone();
                        pictures[field][at] = short;
                        let mut packet = packet(&pictures);
                        assert!(lacks_alpha(&packet), "{flags:x}, {field}, {at}");
                        // No alpha is due.
                        packet[FRAME_HEADER + 17] = 0;
                        assert!(!lacks_alpha(&packet));
                    }
                }
            }
        }
    }

    #[test]
    fn the_smallest_slices_are_checked() {
        let one = |slice: Vec<u8>| lacks_alpha(&sliced(16, 0x80, 0, &[&[slice.clone(), slice]]));
        // FFmpeg takes a slice of 6 bytes, all of them its header.
        assert!(one(vec![6 << 3, 1, 0, 0, 0, 0]));
        assert!(one(vec![8 << 3, 1, 0, 0, 0, 0, 0, 0]));
        assert!(!one(vec![8 << 3, 1, 0, 0, 0, 0, 0, 0, 0]));
        // A header that is longer than its slice, and planes that are: FFmpeg reports those.
        assert!(!one(vec![8 << 3, 1, 0, 0, 0, 0, 0]));
        assert!(!one(vec![8 << 3, 1, 0xff, 0xff, 0, 1, 0, 1, 0]));
    }

    #[test]
    fn untrusted_tables_of_slices_are_bounded() {
        let whole = sliced(16, 0x84, 0, &[&[slice(8, 1)], &[slice(8, 1)]]);
        assert!(!lacks_alpha(&whole));
        for length in 28..whole.len() {
            assert!(!lacks_alpha(&whole[..length]), "{length} bytes");
        }
        // Any value of any byte, for panics only.
        for at in 0..whole.len() {
            for value in 0..=u8::MAX {
                let mut packet = whole.clone();
                packet[at] = value;
                if let Some(header) = Header::read(&packet) {
                    header.lacks_alpha(&packet);
                }
            }
        }
        // A size whose table does not fit, and a slice height and width that are not allowed.
        let mut large = whole.clone();
        large[16..20].fill(0xff);
        assert!(!lacks_alpha(&large));
        for size in [0x01, 0x40] {
            let mut packet = sliced(16, 0x80, 0, &[&[slice(8, 0), slice(8, 0)]]);
            assert!(lacks_alpha(&packet));
            packet[28 + 7] = size;
            assert!(!lacks_alpha(&packet));
        }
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
