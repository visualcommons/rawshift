//! Finding the `CueRelativePosition` elements of a file, to hide them from the
//! backend.
//!
//! A cue names a cluster and, optionally, the block in it. Given the block, the
//! backend jumps over the cluster's `Timestamp` and derives that time from the
//! cue instead, wrongly: it takes the cue to count nanoseconds rather than
//! ticks. Every packet up to the next cluster then has the wrong time, and
//! nothing tells the caller. Without the block, it reads the cluster from its
//! start, and the times are right.
//!
//! The same walk collects the `DefaultDuration` of the tracks, which the backend
//! reads but does not tell.

use std::io::{BufReader, ErrorKind, Read, Result, Seek, SeekFrom};

/// The id of an element that readers skip. It is as long as that of
/// `CueRelativePosition`, so it can take its place.
pub const VOID: u8 = 0xec;

const EBML: u32 = 0x1a45_dfa3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114d_9b74;
const SEEK: u32 = 0x4dbb;
const SEEK_POSITION: u32 = 0x53ac;
const CLUSTER: u32 = 0x1f43_b675;
const TRACKS: u32 = 0x1654_ae6b;
const TRACK_ENTRY: u32 = 0xae;
const TRACK_NUMBER: u32 = 0xd7;
const DEFAULT_DURATION: u32 = 0x23_e383;
const CUES: u32 = 0x1c53_bb6b;
const CUE_POINT: u32 = 0xbb;
const CUE_TRACK_POSITIONS: u32 = 0xb7;
const CUE_RELATIVE_POSITION: u32 = 0xf0;

/// What the walk over a file finds.
#[derive(Debug, Default)]
pub struct Found {
    /// Where the id of every `CueRelativePosition` is, in order.
    pub relative_positions: Vec<u64>,
    /// The number of a track and its `DefaultDuration`, neither of them zero, for the
    /// tracks that state one. The backend goes by the last element of a kind, so the last
    /// pair of a number counts.
    pub default_durations: Vec<(u64, u64)>,
}

/// Find what [`Found`] lists in `source`.
///
/// This looks where the backend does: before the first cluster, and where a
/// `SeekHead` there points. A malformed file ends the search early, and is left
/// for the backend to judge.
///
/// # Errors
///
/// Any failure of the reader other than the end of the file.
pub fn find<R: Read + Seek>(source: R) -> Result<Found> {
    let mut walk = Walk {
        reader: BufReader::new(source),
        position: 0,
        seeks: Vec::new(),
        track: (0, 0),
        found: Found::default(),
    };
    match walk.file() {
        Err(e) if e.kind() != ErrorKind::UnexpectedEof => Err(e),
        _ => Ok(walk.found),
    }
}

/// An element, up to where its body starts.
struct Header {
    id: u32,
    start: u64,
    /// The size of the body, or `None` when the file leaves it open.
    size: Option<u64>,
}

struct Walk<R> {
    reader: BufReader<R>,
    position: u64,
    /// The `SeekPosition` values seen, which count from the segment's body.
    seeks: Vec<u64>,
    /// The number and `DefaultDuration` of the current track, or 0 until they are read.
    track: (u64, u64),
    found: Found,
}

impl<R: Read + Seek> Walk<R> {
    fn file(&mut self) -> Result<()> {
        match self.header()? {
            Some(Header {
                id: EBML,
                size: Some(size),
                ..
            }) => self.skip(size)?,
            _ => return Ok(()),
        }
        if self.header()?.is_none_or(|h| h.id != SEGMENT) {
            return Ok(());
        }
        let segment = self.position;
        self.elements(u64::MAX)?;

        let mut seeks = std::mem::take(&mut self.seeks);
        seeks.sort_unstable();
        for seek in seeks {
            let Some(start) = segment
                .checked_add(seek)
                .filter(|&at| at <= i64::MAX as u64)
            else {
                break;
            };
            // What comes before has been read, so no byte is read twice.
            if start < self.position {
                continue;
            }
            self.reader.seek(SeekFrom::Start(start))?;
            self.position = start;
            if let Some(Header {
                id: CUES | TRACKS,
                size,
                ..
            }) = self.header()?
            {
                let end = size.map_or(u64::MAX, |size| self.position.saturating_add(size));
                self.elements(end)?;
            }
        }
        Ok(())
    }

    /// Read elements up to `end` or the next cluster, whatever their depth.
    fn elements(&mut self, end: u64) -> Result<()> {
        while self.position < end {
            let Some(header) = self.header()? else { break };
            match (header.id, header.size) {
                (CLUSTER, _) => break,
                // The children come next.
                (SEEK_HEAD | SEEK | TRACKS | CUES | CUE_POINT | CUE_TRACK_POSITIONS, _) => {}
                (TRACK_ENTRY, _) => self.track = (0, 0),
                (id @ (TRACK_NUMBER | DEFAULT_DURATION), Some(size @ 0..=8)) => {
                    let value = self.uint(0, size)?;
                    if id == TRACK_NUMBER {
                        self.track.0 = value;
                    } else {
                        self.track.1 = value;
                    }
                    if self.track.0 != 0 && self.track.1 != 0 {
                        self.found.default_durations.push(self.track);
                    }
                }
                (SEEK_POSITION, Some(size @ 0..=8)) => {
                    let value = self.uint(0, size)?;
                    self.seeks.push(value);
                }
                (id, Some(size)) => {
                    if id == CUE_RELATIVE_POSITION {
                        self.found.relative_positions.push(header.start);
                    }
                    self.skip(size)?;
                }
                (_, None) => break,
            }
        }
        Ok(())
    }

    /// The next element, or `None` when what follows is not one.
    fn header(&mut self) -> Result<Option<Header>> {
        let start = self.position;
        let first = self.byte()?;
        let extra = first.leading_zeros();
        if extra > 3 {
            return Ok(None);
        }
        // At most four bytes, so it fits.
        let id = self.uint(first.into(), extra.into())? as u32;

        let first = self.byte()?;
        let extra = first.leading_zeros();
        if extra > 7 {
            return Ok(None);
        }
        let marker = 0x80 >> extra;
        let size = self.uint((first ^ marker).into(), extra.into())?;
        let open = (1 << (7 * (extra + 1))) - 1;
        Ok(Some(Header {
            id,
            start,
            size: (size != open).then_some(size),
        }))
    }

    /// A big-endian integer that starts with `value` and has `count` more bytes.
    fn uint(&mut self, mut value: u64, count: u64) -> Result<u64> {
        for _ in 0..count {
            value = value << 8 | u64::from(self.byte()?);
        }
        Ok(value)
    }

    fn byte(&mut self) -> Result<u8> {
        let mut byte = [0];
        self.reader.read_exact(&mut byte)?;
        self.position += 1;
        Ok(byte[0])
    }

    /// Move over `size` bytes. A header states at most 2^56.
    fn skip(&mut self, size: u64) -> Result<()> {
        self.reader.seek_relative(size as i64)?;
        self.position += size;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// A segment of open size with a seek head that points to cues past a
    /// cluster. The relative position is at offset 40.
    const FILE: [u8; 42] = [
        0x1a, 0x45, 0xdf, 0xa3, 0x80, // EBML header
        0x18, 0x53, 0x80, 0x67, 0xff, // segment, whose body starts at 10
        0x11, 0x4d, 0x9b, 0x74, 0x87, 0x4d, 0xbb, 0x84, 0x53, 0xac, 0x81, 21, // seek head
        0x1f, 0x43, 0xb6, 0x75, 0x84, 0xf0, 0x80, 0xf0, 0x80, // cluster
        0x1c, 0x53, 0xbb, 0x6b, 0x86, 0xbb, 0x84, 0xb7, 0x82, 0xf0, 0x80, // cues
    ];

    #[test]
    fn a_seek_head_leads_to_the_cues() {
        let found = find(Cursor::new(FILE)).unwrap();
        assert_eq!(found.relative_positions, [40]);
    }

    #[test]
    fn a_track_and_its_default_duration_are_found_in_either_order() {
        let mut file = FILE[..10].to_vec();
        // A seek head that points to the tracks, past a cluster.
        file.extend([
            0x11, 0x4d, 0x9b, 0x74, 0x87, 0x4d, 0xbb, 0x84, 0x53, 0xac, 0x81, 17,
        ]);
        file.extend([0x1f, 0x43, 0xb6, 0x75, 0x80]);
        file.extend([0x16, 0x54, 0xae, 0x6b, 0xff]);
        file.extend([0xae, 0x88, 0xd7, 0x81, 1, 0x23, 0xe3, 0x83, 0x81, 40]);
        file.extend([0xae, 0x83, 0xd7, 0x81, 2]); // none stated
        file.extend([0xae, 0x88, 0x23, 0xe3, 0x83, 0x81, 50, 0xd7, 0x81, 3]);
        file.extend([0xae, 0x88, 0xd7, 0x81, 4, 0x23, 0xe3, 0x83, 0x81, 0]); // zero
        let found = find(Cursor::new(file)).unwrap();
        assert_eq!(found.default_durations, [(1, 40), (3, 50)]);
    }

    #[test]
    fn a_malformed_file_ends_the_search() {
        for length in 0..FILE.len() - 1 {
            let found = find(Cursor::new(&FILE[..length])).unwrap();
            assert!(
                found.relative_positions.is_empty(),
                "{length} bytes: {found:?}"
            );
        }
        for at in 0..FILE.len() {
            for byte in 0..=0xff {
                let mut file = FILE;
                file[at] = byte;
                let found = find(Cursor::new(file)).unwrap();
                assert!(
                    found.relative_positions.len() <= 3,
                    "{byte:#x} at {at}: {found:?}"
                );
            }
        }
    }

    #[test]
    fn a_reader_failure_is_reported() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> Result<usize> {
                Err(ErrorKind::PermissionDenied.into())
            }
        }
        impl Seek for Broken {
            fn seek(&mut self, _: SeekFrom) -> Result<u64> {
                Ok(0)
            }
        }
        let error = find(Broken).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }
}
