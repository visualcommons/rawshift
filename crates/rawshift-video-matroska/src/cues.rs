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
//! reads but does not tell. Damage within the tracks loses their durations at most: the
//! search for the cues goes on after them.

use std::collections::HashMap;
use std::io::{BufReader, Error, ErrorKind, Read, Result, Seek, SeekFrom};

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
const INFO: u32 = 0x1549_a966;
const CHAPTERS: u32 = 0x1043_a770;
const ATTACHMENTS: u32 = 0x1941_a469;
const TAGS: u32 = 0x1254_c367;

/// What the walk over a file finds.
#[derive(Debug, Default)]
pub struct Found {
    /// Where the id of every `CueRelativePosition` is, in order.
    pub relative_positions: Vec<u64>,
    /// The `DefaultDuration` by the number of the track, neither of them zero, for the
    /// tracks that state one. The backend goes by the last element of a kind, so the last
    /// one of a number counts.
    pub default_durations: HashMap<u64, u64>,
}

/// Find what [`Found`] lists in `source`.
///
/// This looks where the backend does: before the first cluster, and where a
/// `SeekHead` there points. A malformed file ends the search early, and is left
/// for the backend to judge.
///
/// # Errors
///
/// Any failure of the reader, except that the file ends or that it refuses an offset.
pub fn find<R: Read + Seek>(source: R) -> Result<Found> {
    let mut walk = Walk {
        reader: BufReader::new(source),
        position: 0,
        seeks: Vec::new(),
        tracks_read: 0,
        found: Found::default(),
    };
    match walk.file() {
        Err(e) if !past_the_end(&e) => return Err(e),
        _ => {}
    }
    // Cues after tracks of open size can be read twice.
    let mut found = walk.found;
    found.relative_positions.sort_unstable();
    found.relative_positions.dedup();
    Ok(found)
}

/// Whether `error` means that a damaged size or position led past the end of the file.
///
/// Most readers let a seek go there and then read nothing. A file system refuses an offset
/// larger than any file it can hold, which is 2^44 on ext4, with `InvalidInput`. That comes
/// from the seek, or from the next read when the reader puts the seek off until then.
fn past_the_end(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::UnexpectedEof | ErrorKind::InvalidInput
    )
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
    /// Where the last read of tracks stopped.
    tracks_read: u64,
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
        let mut open_tracks = self.elements(u64::MAX)?;

        // Whatever comes of tracks of open size, a seek to any place after their start is
        // still followed.
        let stopped = self.position;
        while open_tracks && self.tracks(u64::MAX)? {
            open_tracks = match self.elements(u64::MAX) {
                Err(e) if past_the_end(&e) => false,
                other => other?,
            };
        }
        self.position = stopped;

        let mut seeks = std::mem::take(&mut self.seeks);
        seeks.sort_unstable();
        for seek in seeks {
            let Some(start) = segment
                .checked_add(seek)
                .filter(|&at| at <= i64::MAX as u64)
            else {
                break;
            };
            // What comes before has been read.
            if start < self.position {
                continue;
            }
            self.reader.seek(SeekFrom::Start(start))?;
            self.position = start;
            let Some(Header { id, size, .. }) = self.header()? else {
                continue;
            };
            let body = self.position;
            let end = size.map_or(u64::MAX, |size| body.saturating_add(size));
            match id {
                CUES => {
                    self.elements(end)?;
                }
                TRACKS => {
                    self.tracks(end)?;
                    // A wrong size does not keep the walk from cues within it.
                    self.position = body;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Read elements up to `end`, the next cluster, or the body of tracks of open size,
    /// whatever their depth. Tell whether it is such tracks that ended it.
    fn elements(&mut self, end: u64) -> Result<bool> {
        // Where the current parents end, from the outermost in. Levels that are not in use,
        // and parents of open size, take the end of the one around them.
        let mut ends = [end; 4];
        while let Some(&parent_end) = ends.iter().rfind(|&&end| self.position < end) {
            // The backend ignores what is too short for an element.
            if parent_end - self.position < 2 {
                self.go_to(parent_end)?;
                continue;
            }
            let Some(header) = self.header()? else { break };
            let body_end = header
                .size
                .map_or(parent_end, |size| self.position.saturating_add(size));
            // Also when it is too long: where it does not belong, the backend refuses the file
            // because of it, but accepts a `VOID`.
            if header.id == CUE_RELATIVE_POSITION && header.size.is_some() {
                self.found.relative_positions.push(header.start);
            }
            match (header.id, header.size) {
                (CLUSTER, _) => break,
                // The backend ignores a child that is longer than its parent, and what
                // follows it there.
                _ if self.position.max(body_end) > parent_end => self.go_to(parent_end)?,
                (TRACKS, None) => return Ok(true),
                (TRACKS, Some(_)) => {
                    self.tracks(body_end)?;
                    // Whatever the children say.
                    self.go_to(body_end)?;
                }
                // The children come next.
                (SEEK_HEAD | CUES, _) => ends[1..].fill(body_end),
                (SEEK | CUE_POINT, _) => ends[2..].fill(body_end),
                (CUE_TRACK_POSITIONS, _) => ends[3] = body_end,
                (SEEK_POSITION, Some(size @ 0..=8)) => {
                    let value = self.uint(0, size)?;
                    self.seeks.push(value);
                }
                (_, Some(size)) => self.skip(size)?,
                // The backend goes on right after the header.
                (_, None) => {}
            }
        }
        Ok(false)
    }

    /// Read the body of tracks that ends at `end`, or that is open when that is
    /// [`u64::MAX`]. Tell whether the next element of the segment ended it, which then
    /// comes next. Otherwise the place this stops at means nothing.
    fn tracks(&mut self, end: u64) -> Result<bool> {
        // Tracks can hold what looks like tracks, and seeks can lead to each.
        if self.position < self.tracks_read {
            return Ok(false);
        }
        let ended = match self.track_entries(end) {
            Err(e) if past_the_end(&e) => Ok(false),
            other => other,
        };
        self.tracks_read = self.position;
        ended
    }

    fn track_entries(&mut self, end: u64) -> Result<bool> {
        // The number and `DefaultDuration` of the current track, or 0 until they are read.
        let mut track = (0, 0);
        // Where the closest parent of known size ends.
        let mut parent_end = end;
        while self.position < end {
            if self.position >= parent_end {
                parent_end = end;
            }
            let Some(header) = self.header()? else {
                if parent_end == u64::MAX {
                    break;
                }
                self.go_to(parent_end)?;
                continue;
            };
            let body_end = header
                .size
                .map_or(parent_end, |size| self.position.saturating_add(size));
            match (header.id, header.size) {
                (SEEK_HEAD | INFO | TRACKS | CLUSTER | CUES | CHAPTERS | ATTACHMENTS | TAGS, _)
                    if parent_end == u64::MAX =>
                {
                    self.go_to(header.start)?;
                    return Ok(true);
                }
                // The backend ignores a child that is longer than its parent, and what
                // follows it there.
                _ if body_end > parent_end => self.go_to(parent_end)?,
                (TRACK_ENTRY, _) => {
                    track = (0, 0);
                    parent_end = body_end;
                }
                (id @ (TRACK_NUMBER | DEFAULT_DURATION), Some(size @ 0..=8)) => {
                    let value = self.uint(0, size)?;
                    if id == TRACK_NUMBER {
                        track.0 = value;
                    } else {
                        track.1 = value;
                    }
                    if track.0 != 0 && track.1 != 0 {
                        self.found.default_durations.insert(track.0, track.1);
                    }
                }
                (_, Some(size)) => self.skip(size)?,
                // The children come next.
                (_, None) => {}
            }
        }
        Ok(false)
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

    /// Move to `position`, which can be behind.
    fn go_to(&mut self, position: u64) -> Result<()> {
        self.reader
            .seek_relative(position as i64 - self.position as i64)?;
        self.position = position;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Cursor;
    use std::rc::Rc;

    use super::*;
    use crate::bridge::SharedSource;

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
        assert_eq!(found.default_durations, HashMap::from([(1, 40), (3, 50)]));
    }

    /// An element with a size of one byte.
    fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &[0x80 | body.len() as u8], body].concat()
    }

    /// An element of open size.
    fn open(id: &[u8], body: &[u8]) -> Vec<u8> {
        [id, &[0xff], body].concat()
    }

    const TRACKS_ID: [u8; 4] = [0x16, 0x54, 0xae, 0x6b];
    const NUMBER: [u8; 3] = [0xd7, 0x81, 1];
    const DURATION: [u8; 5] = [0x23, 0xe3, 0x83, 0x81, 40];

    /// What a walk finds in a segment that holds `tracks` and then the cues of [`FILE`],
    /// and where the relative position is.
    fn with_cues_after(tracks: &[u8]) -> (Found, u64) {
        let file = [&FILE[..10], tracks, &FILE[31..]].concat();
        let at = file.len() as u64 - 2;
        (find(Cursor::new(file)).unwrap(), at)
    }

    #[test]
    fn damaged_tracks_of_known_size_do_not_hide_the_cues() {
        let entry = element(&[0xae], &[&NUMBER[..], &DURATION].concat());
        let stated = HashMap::from([(1, 40)]);
        let within = |child: &[u8]| {
            let body = [&NUMBER[..], &DURATION, child].concat();
            [element(&[0xae], &body), element(&[0xae], &[0xd7, 0x81, 2])].concat()
        };
        for (what, body, durations) in [
            (
                "an open child",
                [&open(&[0x86], &[])[..], &entry].concat(),
                &stated,
            ),
            (
                "an open cluster",
                [&entry[..], &open(&FILE[22..26], &[])].concat(),
                &stated,
            ),
            ("an open entry", open(&[0xae], &entry[2..]), &stated),
            (
                "an open child of an entry",
                within(&[0xe0, 0xff, 0xb0, 0x81, 9]),
                &stated,
            ),
            ("a child past its entry", within(&[0x86, 0xc0]), &stated),
            (
                "a child past the file",
                within(&[0x86, 0x10, 0xff, 0xff, 0xff]),
                &stated,
            ),
            ("no element in an entry", within(&[0, 0, 0]), &stated),
            ("half an element in an entry", within(&[0x53]), &stated),
            (
                "a number past its entry",
                vec![0xae, 0x82, 0xd7, 0x84],
                &HashMap::new(),
            ),
            (
                "an entry past the tracks",
                [&entry[..], &[0xae, 0xc0, 0xd7]].concat(),
                &stated,
            ),
            ("no element", [&entry[..], &[0, 0]].concat(), &stated),
        ] {
            let (found, at) = with_cues_after(&element(&TRACKS_ID, &body));
            assert_eq!(found.relative_positions, [at], "{what}");
            assert_eq!(found.default_durations, *durations, "{what}");
        }
    }

    #[test]
    fn tracks_and_entries_of_open_size_end_where_the_next_element_shows_it() {
        let second = [0xd7, 0x81, 2, 0x23, 0xe3, 0x83, 0x81, 50];
        let first = [&NUMBER[..], &DURATION].concat();
        let entries = [open(&[0xae], &first), open(&[0xae], &second)].concat();
        let both = HashMap::from([(1, 40), (2, 50)]);
        for tracks in [
            open(&TRACKS_ID, &entries),
            element(&TRACKS_ID, &entries),
            open(
                &TRACKS_ID,
                &[element(&[0xae], &first), element(&[0xae], &second)].concat(),
            ),
            // Each kind, one after the other.
            [
                open(&TRACKS_ID, &open(&[0xae], &first)),
                element(&[0x15, 0x49, 0xa9, 0x66], &[]),
                open(&TRACKS_ID, &open(&[0xae], &second)),
            ]
            .concat(),
        ] {
            let (found, at) = with_cues_after(&tracks);
            assert_eq!(found.relative_positions, [at], "{tracks:x?}");
            assert_eq!(found.default_durations, both, "{tracks:x?}");
        }
    }

    #[test]
    fn a_seek_head_leads_past_damaged_tracks() {
        let entry = element(&[0xae], &[&NUMBER[..], &DURATION].concat());
        // Tracks that seem to hold the cues, or whose child ends past the file.
        let past = [&entry[..], &[0x86, 0x10, 0xff, 0xff, 0xff]].concat();
        for tracks in [
            [&TRACKS_ID[..], &[0xbf], &entry].concat(),
            [&TRACKS_ID[..], &[0x10, 0xff, 0xff, 0xff], &past].concat(),
            open(&TRACKS_ID, &past),
        ] {
            for after_cluster in [false, true] {
                // The size of the tracks is only wrong for the walk that comes to them by
                // a seek. The one that reads them in order goes by it, as the backend does.
                if !after_cluster && tracks[4] != 0xff {
                    continue;
                }
                let cluster = if after_cluster { &FILE[22..31] } else { &[] };
                let seek = |to: usize| element(&[0x4d, 0xbb], &[0x53, 0xac, 0x81, to as u8]);
                let to_tracks = 19 + cluster.len();
                let seeks = [seek(to_tracks), seek(to_tracks + tracks.len())].concat();
                let head = element(&FILE[10..14], &seeks);
                assert_eq!(head.len(), 19);
                let file = [&FILE[..10], &head, cluster, &tracks, &FILE[31..]].concat();
                let at = file.len() as u64 - 2;
                let found = find(Cursor::new(file)).unwrap();
                assert_eq!(found.relative_positions, [at], "{tracks:x?}");
                assert_eq!(found.default_durations, HashMap::from([(1, 40)]));
            }
        }
    }

    /// Refuses offsets that no file on some file systems can reach.
    #[derive(Clone)]
    struct Limited(Cursor<Vec<u8>>);
    impl Read for Limited {
        fn read(&mut self, out: &mut [u8]) -> Result<usize> {
            self.0.read(out)
        }
    }
    impl Seek for Limited {
        fn seek(&mut self, to: SeekFrom) -> Result<u64> {
            let before = self.0.position();
            let position = self.0.seek(to)?;
            if position > 1 << 44 {
                self.0.set_position(before);
                return Err(ErrorKind::InvalidInput.into());
            }
            Ok(position)
        }
    }

    /// The largest size that is not an open one.
    const DAMAGED: [u8; 8] = [0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe];

    #[test]
    fn a_refused_seek_ends_the_search_as_the_end_of_the_file_does() {
        let entry = element(&[0xae], &[&NUMBER[..], &DURATION].concat());
        let child = [&entry[..], &[0x86], &DAMAGED].concat();
        let info = [&[0x15, 0x49, 0xa9, 0x66][..], &DAMAGED].concat();
        let cluster = &FILE[22..31];
        for (what, before, tracks, cues_are_found) in [
            ("open tracks", &[][..], open(&TRACKS_ID, &child), true),
            (
                "open tracks after a seek",
                cluster,
                open(&TRACKS_ID, &child),
                true,
            ),
            (
                "tracks of known size after a seek",
                cluster,
                element(&TRACKS_ID, &child),
                true,
            ),
            (
                "an element after open tracks",
                &[],
                [open(&TRACKS_ID, &entry), info].concat(),
                true,
            ),
            // The walk goes by their size, as the backend does, so it does not come to the
            // seeks.
            (
                "the size of the tracks",
                &[],
                [&TRACKS_ID[..], &DAMAGED, &entry].concat(),
                false,
            ),
        ] {
            let seek = |to: usize| element(&[0x4d, 0xbb], &[0x53, 0xac, 0x81, to as u8]);
            let to_tracks = 19 + before.len();
            let seeks = [seek(to_tracks), seek(to_tracks + tracks.len())].concat();
            let head = element(&FILE[10..14], &seeks);
            assert_eq!(head.len(), 19);
            let file = [&FILE[..10], &head, before, &tracks, &FILE[31..]].concat();
            let at = file.len() - 2;
            let positions = if cues_are_found {
                vec![at as u64]
            } else {
                vec![]
            };
            let durations = HashMap::from([(1, 40)]);
            let reader = Limited(Cursor::new(file));

            let found = find(reader.clone()).expect(what);
            assert_eq!(found.relative_positions, positions, "{what}");
            assert_eq!(found.default_durations, durations, "{what}");

            // This one refuses at the read after the seek.
            let (mut view, found) = SharedSource::new(reader).expect(what);
            assert_eq!(found, durations, "{what}, shared");
            let mut shown = Vec::new();
            view.read_to_end(&mut shown).expect(what);
            assert_eq!(shown[at] == VOID, cues_are_found, "{what}, shared");
        }
    }

    #[test]
    fn a_damaged_child_hides_no_later_cue() {
        const HIDDEN: [u8; 2] = [CUE_RELATIVE_POSITION as u8, 0x80];
        let point = |body: &[u8]| element(&[0xbb], body);
        let positions = |body: &[u8]| element(&[0xb7], body);
        // One past the end of its parent, one past that of every parent, one past the end of
        // the file, and one that readers refuse.
        let sizes: [&[u8]; 4] = [&[0x81], &[0xa0], &[0x1f, 0xff, 0xff, 0xfe], &DAMAGED];
        let long = sizes.map(|size| [&[VOID], size].concat());
        let long_id = |id: u8| sizes.map(|size| [&[id], size].concat());

        let mut firsts = vec![
            ("an open child", point(&positions(&[VOID, 0xff]))),
            (
                "a byte left over",
                point(&[&positions(&HIDDEN)[..], &[0x53]].concat()),
            ),
            (
                "a zero left over",
                point(&[&positions(&HIDDEN)[..], &[0]].concat()),
            ),
            ("an id without a size", point(&positions(&[0x53, 0x78]))),
            (
                "an id before what seems an open size",
                point(
                    &[
                        &positions(&[0x53, 0x78])[..],
                        &[0xff, 0x80],
                        &positions(&HIDDEN),
                    ]
                    .concat(),
                ),
            ),
        ];
        for child in &long {
            firsts.push(("a child of the positions", point(&positions(child))));
            let after = [&positions(&HIDDEN)[..], child].concat();
            firsts.push(("a child of the point", point(&after)));
        }
        for child in long_id(CUE_RELATIVE_POSITION as u8) {
            firsts.push(("the relative position", point(&positions(&child))));
        }
        for child in long_id(0xb7) {
            firsts.push(("the positions", point(&child)));
        }
        for (what, first) in firsts {
            let last = point(&positions(&HIDDEN));
            let cues = element(&FILE[31..35], &[&first[..], &last].concat());
            let file = [&FILE[..10], &cues].concat();
            let at = file.len() as u64 - 2;
            for found in [
                find(Cursor::new(file.clone())),
                find(Limited(Cursor::new(file.clone()))),
            ] {
                let found = found.expect(what).relative_positions;
                assert_eq!(found.last(), Some(&at), "{what}: {first:x?}");
                if [
                    "the relative position",
                    "an id before what seems an open size",
                ]
                .contains(&what)
                {
                    assert_eq!(found.len(), 2, "{first:x?}");
                }
            }
        }

        // The seek to the cues comes after the damage.
        let mut seeks = vec![vec![VOID, 0xff], vec![0x53]];
        seeks.extend(long);
        for child in seeks {
            let first = element(&[0x4d, 0xbb], &child);
            let to = 5 + first.len() + 7 + 9;
            let second = element(&[0x4d, 0xbb], &[0x53, 0xac, 0x81, to as u8]);
            let head = element(&FILE[10..14], &[first, second].concat());
            let file = [&FILE[..10], &head, &FILE[22..]].concat();
            let at = file.len() as u64 - 2;
            for found in [
                find(Cursor::new(file.clone())),
                find(Limited(Cursor::new(file.clone()))),
            ] {
                assert_eq!(found.unwrap().relative_positions, [at], "{child:x?}");
            }
        }
    }

    #[test]
    fn a_repeated_default_duration_replaces_the_one_before() {
        // Repeated in an entry, and in another entry of the same number.
        let mut body = NUMBER.to_vec();
        for n in 0..=20 {
            body.extend([0x23, 0xe3, 0x83, 0x81, 30 + n]);
        }
        let tracks = element(&TRACKS_ID, &element(&[0xae], &body));
        assert_eq!(
            with_cues_after(&tracks).0.default_durations,
            HashMap::from([(1, 50)])
        );
        let again = element(&[0xae], &[&NUMBER[..], &DURATION].concat());
        let tracks = [tracks, element(&TRACKS_ID, &again)].concat();
        assert_eq!(
            with_cues_after(&tracks).0.default_durations,
            HashMap::from([(1, 40)])
        );
    }

    /// However many seeks lead to tracks that hold the same elements.
    #[test]
    fn tracks_are_read_once() {
        struct Counting(Cursor<Vec<u8>>, Rc<Cell<usize>>);
        impl Read for Counting {
            fn read(&mut self, out: &mut [u8]) -> Result<usize> {
                let count = self.0.read(out)?;
                self.1.set(self.1.get() + count);
                Ok(count)
            }
        }
        impl Seek for Counting {
            fn seek(&mut self, to: SeekFrom) -> Result<u64> {
                self.0.seek(to)
            }
        }

        const COUNT: u32 = 100;
        const VOIDS: u32 = 500_000;
        let size = |n: u32| (n | 0x1000_0000).to_be_bytes();
        let mut file = FILE[..14].to_vec();
        file.extend(size(10 * COUNT));
        for n in 0..COUNT {
            // Past the seek head, the cluster, and the start of a void element.
            let to = (8 + 10 * COUNT + 5 + 10 * n + 2).to_be_bytes();
            file.extend([&[0x4d, 0xbb, 0x87, 0x53, 0xac, 0x84][..], &to].concat());
        }
        file.extend([0x1f, 0x43, 0xb6, 0x75, 0x80]);
        for n in 1..=COUNT {
            // A void element that holds the start of tracks, which end with the file.
            file.extend([&[0xec, 0x88][..], &TRACKS_ID].concat());
            file.extend(size(10 * (COUNT - n) + 2 * VOIDS + 8));
        }
        file.extend([0xec, 0x80].repeat(VOIDS as usize));
        file.extend([NUMBER.as_slice(), &DURATION].concat());

        let length = file.len();
        let read = Rc::new(Cell::new(0));
        let found = find(Counting(Cursor::new(file), Rc::clone(&read))).unwrap();
        assert_eq!(found.default_durations, HashMap::from([(1, 40)]));
        // A seek drops what the walk has buffered, so it reads that again.
        let read = read.get();
        assert!(read < 4 * length, "{read} bytes read of {length}");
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

    #[test]
    fn a_reader_failure_is_reported_wherever_it_happens() {
        /// Fails the first time that it is read at a position.
        struct FailsOnce(Cursor<Vec<u8>>, u64, Rc<Cell<bool>>);
        impl Read for FailsOnce {
            fn read(&mut self, out: &mut [u8]) -> Result<usize> {
                let mut length = out.len();
                if !self.2.get() && self.0.position() <= self.1 {
                    let before = (self.1 - self.0.position()) as usize;
                    if before == 0 {
                        self.2.set(true);
                        return Err(ErrorKind::PermissionDenied.into());
                    }
                    length = length.min(before);
                }
                self.0.read(&mut out[..length])
            }
        }
        impl Seek for FailsOnce {
            fn seek(&mut self, to: SeekFrom) -> Result<u64> {
                self.0.seek(to)
            }
        }

        let entry = element(&[0xae], &[&NUMBER[..], &DURATION].concat());
        let info = element(&[0x15, 0x49, 0xa9, 0x66], &[]);
        for (what, tracks) in [
            ("tracks of known size", element(&TRACKS_ID, &entry)),
            ("open tracks", open(&TRACKS_ID, &entry)),
        ] {
            let file = [&FILE[..10], &tracks, &info, &FILE[31..]].concat();
            // Every byte of it is read.
            for at in 0..file.len() {
                let failed = Rc::new(Cell::new(false));
                let source = FailsOnce(Cursor::new(file.clone()), at as u64, Rc::clone(&failed));
                let result = find(source).map_err(|error| error.kind());
                assert!(failed.get(), "{what}, at {at}");
                assert_eq!(
                    result.err(),
                    Some(ErrorKind::PermissionDenied),
                    "{what}, at {at}"
                );
            }
        }
    }
}
