//! Which H.264 packets tell a decoder to forget pictures from before a recovery point.
//!
//! A picture can name earlier reference pictures that are not needed any more (ITU-T H.264
//! §8.2.5.4). Where decoding started on a recovery point, the decoder never had those from
//! before it. FFmpeg cannot tell such a name from one of a picture that was lost, and refuses
//! both. The numbers in the stream can: `frame_num` counts the reference pictures, and a name
//! says how far back the picture is. One that is further back than the recovery point is no
//! sign of damage.
//!
//! `rawshift-video-core` reads the slice headers that hold them.

use rawshift_video_core::h264::{Headers, Slice};
use rawshift_video_core::{CodecConfig, NalLengthSize, VideoCodecId, split_length_prefixed};

/// Follows a stream packet by packet.
pub struct References {
    length_size: Option<NalLengthSize>,
    headers: Headers,
    /// The recovery point that decoding went through last, unless every picture from before
    /// it is forgotten since.
    recovery: Option<Recovery>,
    /// Whether the last packet was one field of a frame, whose other one can be the next
    /// packet: if it was the bottom field, and its display time.
    first_field: Option<(bool, Option<i64>)>,
}

struct Recovery {
    /// The `frame_num` of the last picture.
    frame_num: u32,
    /// How many reference pictures it is after the recovery point.
    since: u32,
}

impl References {
    /// For a track with this `avcC` record.
    pub fn new(config: &CodecConfig) -> Self {
        let mut this = Self {
            length_size: NalLengthSize::from_config(VideoCodecId::H264, config),
            headers: Headers::default(),
            recovery: None,
            first_field: None,
        };
        this.headers.read_configuration(config.as_bytes());
        this
    }

    /// Forgets where in the stream this is, as before a seek.
    pub fn reset(&mut self) {
        self.recovery = None;
        self.first_field = None;
    }

    /// The display time of the packet that a frame began with, for the packet that comes next in
    /// the stream. That is another packet than this one if each has a field of the frame.
    ///
    /// A packet that cannot be read counts as the second field, where one is due.
    pub fn frame_begins(&mut self, packet: &[u8], pts: Option<i64>) -> Option<i64> {
        let units = self
            .length_size
            .map(|size| split_length_prefixed(packet, size));
        let slices = units.into_iter().flatten().filter_map(|unit| {
            let is_slice = matches!(unit.first()? & 0x1f, 1 | 5);
            is_slice.then(|| self.headers.slice(unit)).flatten()
        });
        let (mut top, mut bottom, mut frame) = (false, false, false);
        for slice in slices {
            frame |= !slice.is_field;
            top |= slice.is_field && !slice.is_bottom;
            bottom |= slice.is_bottom;
        }
        let first = self.first_field.take();
        let is_whole = frame || (top && bottom);
        let is_unknown = !(frame || top || bottom);
        match first {
            Some((first, begun)) if !is_whole && (is_unknown || first != bottom) => begun,
            _ => {
                self.first_field = (!is_whole && !is_unknown).then_some((bottom, pts));
                pts
            }
        }
    }

    /// Whether a packet names a picture from before the last recovery point. `starts` is
    /// whether the packet itself is a point that decoding can start on.
    ///
    /// Not where a slice header cannot be read, whatever the other slices name: a decoder that
    /// stays strict reports that damage.
    pub fn names_earlier(&mut self, packet: &[u8], starts: bool) -> bool {
        let Some(length_size) = self.length_size else {
            return false;
        };
        let mut starts = starts;
        let mut earlier = false;
        for unit in split_length_prefixed(packet, length_size) {
            match unit.first().map(|header| header & 0x1f) {
                Some(7 | 8) => self.headers.read_parameters(unit),
                // An IDR picture forgets all others itself.
                Some(5) => {
                    self.recovery = None;
                    starts = false;
                }
                Some(1) if starts || self.recovery.is_some() => match self.headers.slice(unit) {
                    Some(slice) => {
                        earlier |= self.follow(&slice, starts);
                        starts = false;
                    }
                    None => return false,
                },
                _ => {}
            }
        }
        earlier
    }

    /// Whether every picture is shown in the order it is stored in, by the parameter sets up to
    /// the packet that [`names_earlier`](Self::names_earlier) read last.
    pub fn keeps_storage_order(&self) -> bool {
        self.headers.keeps_storage_order()
    }

    /// Goes on to a slice, and tells whether it names an earlier picture than the recovery
    /// point.
    fn follow(&mut self, slice: &Slice, starts: bool) -> bool {
        let since = match &self.recovery {
            Some(last) if !starts => {
                let step = slice.frame_num.wrapping_sub(last.frame_num) % slice.frame_num_limit;
                last.since.saturating_add(step)
            }
            _ => 0,
        };
        self.recovery = (!slice.all).then_some(Recovery {
            frame_num: slice.frame_num,
            since,
        });
        slice.forgotten.iter().any(|&back| back > since)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes the bits of a NAL unit.
    #[derive(Default)]
    struct Writer {
        bits: Vec<bool>,
    }

    impl Writer {
        fn put(mut self, count: u32, value: u32) -> Self {
            self.bits
                .extend((0..count).rev().map(|at| value >> at & 1 == 1));
            self
        }

        /// Exp-Golomb codes.
        fn codes(mut self, values: &[u32]) -> Self {
            for &value in values {
                let length = (value + 1).ilog2();
                self = self.put(length, 0).put(length + 1, value + 1);
            }
            self
        }

        /// The unit behind `header`, with a stop bit and emulation prevention.
        fn unit(self, header: u8) -> Vec<u8> {
            let mut out = vec![header];
            let mut zeros = 0;
            for byte in self.put(1, 1).bits.chunks(8) {
                let bits = byte.iter().zip((0..8).rev());
                let byte = bits.fold(0, |byte, (&bit, at)| byte | u8::from(bit) << at);
                if zeros == 2 && byte <= 3 {
                    out.push(3);
                    zeros = 0;
                }
                zeros = if byte == 0 { zeros + 1 } else { 0 };
                out.push(byte);
            }
            out
        }
    }

    /// Main profile, a `frame_num` of 4 bits, an order count of 6 bits, 4 references.
    fn sequence(frames_only: bool) -> Vec<u8> {
        Writer::default()
            .put(24, 77 << 16 | 30)
            .codes(&[0, 0, 0, 2, 4])
            .put(1, 0)
            .codes(&[7, 3])
            .put(1, frames_only.into())
            .unit(0x67)
    }

    /// Number `id`, with two references for P pictures and one for B pictures.
    fn picture(id: u32, weighted: bool) -> Vec<u8> {
        Writer::default()
            .codes(&[id, 0])
            .put(2, 0b10)
            .codes(&[0, 1, 0])
            .put(1, weighted.into())
            .put(2, u32::from(weighted))
            .codes(&[0, 0, 0])
            .put(3, 0b100)
            .unit(0x68)
    }

    /// The parameter sets, in an `avcC` record.
    fn config(frames_only: bool) -> CodecConfig {
        let mut record = vec![1, 77, 0, 30, 0xff, 0xe1];
        let mut push = |unit: Vec<u8>| {
            record.extend((unit.len() as u16).to_be_bytes());
            record.extend(unit);
        };
        push(sequence(frames_only));
        let pictures = [picture(0, false), picture(1, true)];
        let mut tail = vec![2];
        for unit in pictures {
            tail.extend((unit.len() as u16).to_be_bytes());
            tail.extend(unit);
        }
        record.extend(tail);
        CodecConfig::new(record)
    }

    fn packet(units: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        for unit in units {
            out.extend((unit.len() as u32).to_be_bytes());
            out.extend(unit);
        }
        out
    }

    const P: u32 = 5;
    const I: u32 = 7;

    /// A reference picture that applies `operations` to the ones before it.
    fn slice(kind: u32, frame_num: u32, operations: &[u32]) -> Vec<u8> {
        let writer = Writer::default().codes(&[0, kind, 0]);
        let mut writer = writer.put(4, frame_num).put(6, 0);
        if kind != I {
            // One list, no number of its own, and in the usual order.
            writer = writer.put(2, 0);
        }
        writer = writer.put(1, u32::from(!operations.is_empty()));
        if !operations.is_empty() {
            writer = writer.codes(operations).codes(&[0]);
        }
        // Some data of the slice.
        writer.put(24, 0xabcdef).unit(0x61)
    }

    /// Forgets the picture that is `back` reference pictures before.
    fn forget(back: u32) -> [u32; 2] {
        [1, back - 1]
    }

    #[test]
    fn only_a_name_from_before_the_recovery_point_counts() {
        let mut stream = References::new(&config(true));
        let mut names = |unit: Vec<u8>, starts| stream.names_earlier(&packet(&[unit]), starts);
        // From the start of the stream there is nothing before it.
        assert!(!names(vec![0x65, 0x88], true));
        assert!(!names(slice(P, 1, &forget(3)), false));
        // The recovery point is picture 14, and the numbers start again after 15.
        assert!(!names(slice(I, 14, &[]), true));
        assert!(names(slice(P, 15, &forget(2)), false));
        assert!(!names(slice(P, 15, &forget(1)), false));
        assert!(!names(slice(P, 0, &[]), false));
        assert!(!names(slice(P, 1, &forget(3)), false));
        assert!(names(slice(P, 1, &forget(4)), false));
        // To a long-term picture, with others that are not from before it.
        assert!(names(slice(P, 1, &[1, 0, 2, 0, 3, 7, 0, 4, 1]), false));
        assert!(!names(slice(P, 1, &[1, 0, 2, 0, 3, 1, 0, 4, 1]), false));
        // The next one can also name earlier pictures itself.
        assert!(names(slice(I, 2, &forget(1)), true));
        assert!(names(slice(P, 3, &forget(2)), false));
        // A reset leaves the point behind, and so does an IDR picture.
        stream.reset();
        let mut names = |unit: Vec<u8>, starts| stream.names_earlier(&packet(&[unit]), starts);
        assert!(!names(slice(P, 3, &forget(2)), false));
        assert!(!names(slice(I, 4, &[]), true));
        assert!(!names(vec![0x65, 0x88], true));
        assert!(!names(slice(P, 1, &forget(2)), false));
        // So does a picture that forgets all others.
        assert!(!names(slice(I, 4, &[]), true));
        assert!(!names(slice(P, 5, &[5]), false));
        assert!(!names(slice(P, 1, &forget(9)), false));
    }

    #[test]
    fn a_header_that_cannot_be_read_names_no_picture() {
        let unknown = Writer::default().codes(&[0, P, 9]).unit(0x61);
        let cut = slice(P, 15, &forget(1))[..3].to_vec();
        for unit in [unknown, cut, vec![0x61]] {
            let mut stream = References::new(&config(true));
            let unit = packet(&[unit]);
            assert!(!stream.names_earlier(&unit, false));
            assert!(!stream.names_earlier(&packet(&[slice(I, 14, &[])]), true));
            assert!(!stream.names_earlier(&unit, false));
        }
        // Nor do the slices around it.
        let (names, cut) = (
            slice(P, 15, &forget(2)),
            slice(P, 15, &forget(2))[..3].to_vec(),
        );
        for (units, earlier) in [
            (vec![names.clone(), names.clone()], true),
            (vec![names.clone(), cut.clone()], false),
            (vec![cut, names], false),
        ] {
            let mut stream = References::new(&config(true));
            assert!(!stream.names_earlier(&packet(&[slice(I, 14, &[])]), true));
            assert_eq!(stream.names_earlier(&packet(&units), false), earlier);
        }
        // A damaged record is no reason to fail, and the packets can bring the same.
        for record in [vec![], vec![1; 6], vec![0xff; 40]] {
            let mut stream = References::new(&CodecConfig::new(record));
            let units = [sequence(true), picture(0, false), slice(I, 14, &[])];
            stream.names_earlier(&packet(&units), true);
        }
    }

    #[test]
    fn a_frame_begins_with_its_first_field() {
        let field = |bottom: u32| {
            let writer = Writer::default().codes(&[0, I, 0]).put(4, 3);
            writer.put(2, 2 | bottom).put(30, 0).unit(0x61)
        };
        let whole = Writer::default().codes(&[0, I, 0]).put(30, 0).unit(0x61);
        let mut stream = References::new(&config(false));
        for (units, pts, begins) in [
            // Two pairs, the second with the bottom field first.
            (vec![field(0)], 0, 0),
            (vec![field(1)], 1, 0),
            (vec![field(1)], 2, 2),
            (vec![field(0)], 3, 2),
            // Both fields in a packet, and a frame.
            (vec![field(0), field(1)], 4, 4),
            (vec![whole.clone()], 5, 5),
            // A field without its other one, before another top field and before a frame.
            (vec![field(0)], 6, 6),
            (vec![field(0)], 7, 7),
            (vec![whole], 8, 8),
            // A packet that cannot be read, with and without a field before it.
            (vec![field(0)], 9, 9),
            (vec![vec![0x61]], 10, 9),
            (vec![vec![0x61]], 11, 11),
        ] {
            let begun = stream.frame_begins(&packet(&units), Some(pts));
            assert_eq!(begun, Some(begins), "{pts}");
        }
        stream.frame_begins(&packet(&[field(0)]), Some(12));
        stream.reset();
        let begun = stream.frame_begins(&packet(&[field(1)]), Some(13));
        assert_eq!(begun, Some(13));
    }

    #[test]
    fn the_fields_of_a_frame_count_as_one_picture() {
        let field = |bottom: u32, back: u32| {
            Writer::default()
                .codes(&[0, P, 0])
                .put(4, 3)
                .put(2, 2 | bottom)
                .put(6, 0)
                .put(3, 1)
                .codes(&[1, back - 1, 0])
                .unit(0x61)
        };
        // Both fields of the recovery point, and its number in frames.
        for (back, earlier) in [(1, false), (2, false), (3, false), (4, true), (5, true)] {
            let mut stream = References::new(&config(false));
            let start = Writer::default()
                .codes(&[0, I, 0])
                .put(4, 2)
                .put(9, 0)
                .unit(0x61);
            assert!(!stream.names_earlier(&packet(&[start]), true));
            // One frame later. Its first field is `2 * 3 + 1`.
            let units = packet(&[field(0, back)]);
            assert_eq!(stream.names_earlier(&units, false), earlier, "{back}");
            let units = packet(&[field(0, 1), field(1, back)]);
            assert_eq!(stream.names_earlier(&units, false), earlier, "{back}");
        }
    }
}
