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
//! The walk goes where the backend goes: over the children of the segment until the
//! first cluster or the first element that does not belong there, and then to where the
//! seek heads point from that place on. Past that place the bytes can be those of packets,
//! so nothing there is taken for an element unless a seek leads to it.
//!
//! The same walk collects the `DefaultDuration` and the `CodecID` of the tracks, which the
//! backend reads but does not tell, and the cropping, colour, and projection of the `Video`
//! elements, which it does not tell either.
//! Damage within the tracks loses these at most: the search for the cues goes on after them.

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
const CODEC_ID: u32 = 0x86;
const VIDEO: u32 = 0xe0;
const PIXEL_CROP_BOTTOM: u32 = 0x54aa;
const PIXEL_CROP_TOP: u32 = 0x54bb;
const PIXEL_CROP_LEFT: u32 = 0x54cc;
const PIXEL_CROP_RIGHT: u32 = 0x54dd;
const COLOUR: u32 = 0x55b0;
const MATRIX_COEFFICIENTS: u32 = 0x55b1;
const RANGE: u32 = 0x55b9;
const TRANSFER_CHARACTERISTICS: u32 = 0x55ba;
const PRIMARIES: u32 = 0x55bb;
const PROJECTION: u32 = 0x7670;
const PROJECTION_TYPE: u32 = 0x7671;
const PROJECTION_POSE_YAW: u32 = 0x7673;
const PROJECTION_POSE_PITCH: u32 = 0x7674;
const PROJECTION_POSE_ROLL: u32 = 0x7675;
const CUES: u32 = 0x1c53_bb6b;
const CUE_POINT: u32 = 0xbb;
const CUE_TRACK_POSITIONS: u32 = 0xb7;
const CUE_RELATIVE_POSITION: u32 = 0xf0;
const INFO: u32 = 0x1549_a966;
const CHAPTERS: u32 = 0x1043_a770;
const ATTACHMENTS: u32 = 0x1941_a469;
const TAGS: u32 = 0x1254_c367;

/// What belongs directly in the segment. An element of open size ends where one of these
/// starts.
const SEGMENT_CHILDREN: [u32; 8] = [
    SEEK_HEAD,
    INFO,
    TRACKS,
    CLUSTER,
    CUES,
    CHAPTERS,
    ATTACHMENTS,
    TAGS,
];

/// How many bytes a `CodecID` can have, with its padding. The longest one that the Matroska
/// specification lists has fewer than 32.
const CODEC_ID_BYTES: usize = 128;

/// What the walk over a file finds.
#[derive(Debug, Default)]
pub struct Found {
    /// Where the id of every `CueRelativePosition` is, in order.
    pub relative_positions: Vec<u64>,
    /// The `DefaultDuration` by the number of the track, neither of them zero, for the
    /// tracks that state one. The backend goes by the last element of a kind, so the last
    /// one of a number counts.
    pub default_durations: HashMap<u64, u64>,
    /// The `CodecID` by the number of the track, for the tracks where it is text. The last
    /// one of a number counts, so there is none when that one is not text.
    pub codec_ids: HashMap<u64, String>,
    /// What the `Video` element states by the number of the track, for the tracks with one.
    /// The last one of a number counts.
    pub videos: HashMap<u64, Video>,
}

/// What a `Video` element states. Each part is its default when the element is damaged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Video {
    pub crop: PixelCrop,
    pub colour: Colour,
    pub projection: Projection,
}

/// How many pixels to cut off each edge of the picture, as the file states it. All zero when
/// it states nothing, or when the `Video` element that states it is damaged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelCrop {
    pub left: u64,
    pub right: u64,
    pub top: u64,
    pub bottom: u64,
}

/// The colour of a picture, as the file states it. The default when the file states nothing, or
/// when the `Colour` element is damaged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colour {
    /// These three are the code points of ITU-T H.273. 2 is unspecified.
    pub primaries: u64,
    pub transfer: u64,
    pub matrix: u64,
    /// 0 is unspecified, 1 limited, 2 full, and 3 up to the transfer and the matrix.
    pub range: u64,
}

impl Default for Colour {
    fn default() -> Self {
        Self {
            primaries: 2,
            transfer: 2,
            matrix: 2,
            range: 0,
        }
    }
}

/// How to project a picture for display, as the file states it. All zero, which changes
/// nothing, when the file states nothing, or when the `Projection` element is damaged.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Projection {
    /// 0 is a flat picture. The others are spherical.
    pub kind: u64,
    /// Turns in degrees, counter-clockwise for the yaw and the roll.
    pub yaw: f64,
    pub pitch: f64,
    pub roll: f64,
}

/// Find what [`Found`] lists in `source`.
///
/// This looks where the backend does; see the [module](self). A malformed file ends the
/// search early, and is left for the backend to judge.
///
/// # Errors
///
/// Any failure of the reader, except that the file ends or that it refuses an offset, and
/// except one within a `Video` element, which only loses what that element states.
pub fn find<R: Read + Seek>(source: R) -> Result<Found> {
    let mut walk = Walk {
        reader: BufReader::new(source),
        position: 0,
        limit: u64::MAX,
        seeks: Vec::new(),
        tracks_read: 0,
        track: TrackEntry::default(),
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
    /// Where [`Walk::byte`] stops as at the end of the file: the end of a `Video` element, or of
    /// one in it, while the walk reads its children, and [`u64::MAX`] otherwise.
    limit: u64,
    /// The `SeekPosition` values seen, which count from the segment's body.
    seeks: Vec<u64>,
    /// Where the last read of tracks stopped.
    tracks_read: u64,
    /// What the current track entry states so far.
    track: TrackEntry,
    found: Found,
}

/// The elements of a track entry that the walk reads, each the last one of its kind.
#[derive(Default)]
struct TrackEntry {
    /// 0 until it is read, as is the duration.
    number: u64,
    default_duration: u64,
    /// `None` until it is read, and `Some(None)` when it is not text.
    codec_id: Option<Option<String>>,
    /// `None` until a `Video` element starts.
    video: Option<Video>,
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
        self.segment()?;

        let mut seeks = std::mem::take(&mut self.seeks);
        seeks.sort_unstable();
        for seek in seeks {
            let Some(start) = segment
                .checked_add(seek)
                .filter(|&at| at <= i64::MAX as u64)
            else {
                break;
            };
            // The backend follows no seek to before the place where it stopped.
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
                CUES => self.children(end)?,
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

    /// Read the children of the segment, and stop where the backend does: at the first
    /// cluster, at an element that does not belong here, or at what is not an element.
    fn segment(&mut self) -> Result<()> {
        while let Some(Header { id, start, size }) = self.header()? {
            let body = self.position;
            match (id, size) {
                (CLUSTER, _) => break,
                (TRACKS, Some(size)) => {
                    let end = body.saturating_add(size);
                    self.tracks(end)?;
                    // Whatever the children say.
                    self.go_to(end)?;
                }
                (TRACKS, None) => {
                    if !self.tracks(u64::MAX)? {
                        // A seek to any place after their start is still followed.
                        self.position = body;
                        break;
                    }
                }
                (SEEK_HEAD | CUES, Some(size)) => self.children(body.saturating_add(size))?,
                (id, None) if SEGMENT_CHILDREN.contains(&id) => self.children(u64::MAX)?,
                (CUE_RELATIVE_POSITION, Some(size)) if self.child_follows(size)? => {
                    self.found.relative_positions.push(start);
                }
                _ if NOT_IN_SEGMENT.binary_search(&id).is_ok() => {
                    self.go_to(start)?;
                    break;
                }
                (_, Some(size)) => self.skip(size)?,
                // Of an unknown element, the backend goes on right after the header.
                (_, None) => {}
            }
        }
        Ok(())
    }

    /// Move over `size` bytes if a child of the segment comes after them, directly or after one
    /// `VOID`, and tell whether one does.
    ///
    /// After a `CueRelativePosition` it does when that is a damaged `VOID`, or the last one of
    /// cues whose size is too small, so the backend can go on if it sees a `VOID` there. When
    /// it does not, this can be the data of a packet, which has to stay as it is. A `VOID`
    /// alone does not tell the two apart, because its id is a single byte, too.
    ///
    /// A `CRC-32` does not count: it comes first in its parent, so never after either of them.
    fn child_follows(&mut self, size: u64) -> Result<bool> {
        let body = self.position;
        let follows = match self.skip(size).and_then(|()| self.child_is_next()) {
            Err(e) if past_the_end(&e) => false,
            follows => follows?,
        };
        self.position = if follows { body + size } else { body };
        self.reader.seek(SeekFrom::Start(self.position))?;
        Ok(follows)
    }

    /// Whether a child of the segment comes next, directly or after one `VOID` of known size.
    /// The place this stops at means nothing.
    fn child_is_next(&mut self) -> Result<bool> {
        let mut header = self.header()?;
        if let Some(Header {
            id,
            size: Some(size),
            ..
        }) = header
            && id == u32::from(VOID)
        {
            self.skip(size)?;
            header = self.header()?;
        }
        Ok(header.is_some_and(|h| SEGMENT_CHILDREN.contains(&h.id)))
    }

    /// Read the body of a child of the segment, whatever the depth of the elements in it. It
    /// ends at `end`, or where the next child of the segment starts when that is
    /// [`u64::MAX`], for an open size.
    fn children(&mut self, end: u64) -> Result<()> {
        // Where the current parents end, from the outermost in. Levels that are not in use,
        // and parents of open size, take the end of the one around them.
        let mut ends = [end; 3];
        while let Some(&parent_end) = ends.iter().rfind(|&&end| self.position < end) {
            // The backend ignores what is too short for an element.
            if parent_end - self.position < 2 {
                self.go_to(parent_end)?;
                continue;
            }
            let Some(header) = self.header()? else { break };
            if parent_end == u64::MAX && SEGMENT_CHILDREN.contains(&header.id) {
                return self.go_to(header.start);
            }
            let body_end = header
                .size
                .map_or(parent_end, |size| self.position.saturating_add(size));
            // Also when it is too long: where it does not belong, the backend refuses the file
            // because of it, but accepts a `VOID`.
            if header.id == CUE_RELATIVE_POSITION && header.size.is_some() {
                self.found.relative_positions.push(header.start);
            }
            match (header.id, header.size) {
                // The backend ignores a child that is longer than its parent, and what
                // follows it there.
                _ if self.position.max(body_end) > parent_end => self.go_to(parent_end)?,
                // The children come next.
                (SEEK | CUE_POINT, _) => ends[1..].fill(body_end),
                (CUE_TRACK_POSITIONS, _) => ends[2] = body_end,
                (SEEK_POSITION, Some(size @ 0..=8)) => {
                    let value = self.uint(0, size)?;
                    self.seeks.push(value);
                }
                (_, Some(size)) => self.skip(size)?,
                // The backend goes on right after the header.
                (_, None) => {}
            }
        }
        Ok(())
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
        // The last entry ends here, however the tracks do.
        self.note_track();
        self.tracks_read = self.position;
        ended
    }

    fn track_entries(&mut self, end: u64) -> Result<bool> {
        // Where the closest parent of known size ends.
        let mut parent_end = end;
        while self.position < end {
            if self.position >= parent_end {
                self.note_track();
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
                (id, _) if parent_end == u64::MAX && SEGMENT_CHILDREN.contains(&id) => {
                    self.go_to(header.start)?;
                    return Ok(true);
                }
                // The backend ignores a child that is longer than its parent, and what
                // follows it there.
                _ if body_end > parent_end => self.go_to(parent_end)?,
                (TRACK_ENTRY, _) => {
                    self.note_track();
                    parent_end = body_end;
                }
                (TRACK_NUMBER, Some(size @ 0..=8)) => self.track.number = self.uint(0, size)?,
                (DEFAULT_DURATION, Some(size @ 0..=8)) => {
                    self.track.default_duration = self.uint(0, size)?;
                }
                (CODEC_ID, Some(size)) => self.track.codec_id = Some(self.text(size)?),
                (VIDEO, size) => {
                    // This element replaces an earlier one, also when it is damaged.
                    self.track.video = Some(Video::default());
                    if let Some(size) = size {
                        let body = self.position;
                        self.limit = body_end;
                        // The walk goes on as if it had not read the children, also after an
                        // error. A reader that keeps failing is reported by what follows.
                        self.track.video = Some(self.video().unwrap_or_default());
                        self.limit = u64::MAX;
                        self.go_to(body)?;
                        self.skip(size)?;
                    }
                }
                (_, Some(size)) => self.skip(size)?,
                // The children come next.
                (_, None) => {}
            }
        }
        Ok(false)
    }

    /// Note what the current track entry stated, now that it has ended. The backend uses the
    /// last element of each kind, so an earlier number in the entry gets nothing.
    fn note_track(&mut self) {
        let track = std::mem::take(&mut self.track);
        if track.number == 0 {
            return;
        }
        if track.default_duration != 0 {
            let durations = &mut self.found.default_durations;
            durations.insert(track.number, track.default_duration);
        }
        match track.codec_id {
            Some(Some(text)) => {
                self.found.codec_ids.insert(track.number, text);
            }
            Some(None) => {
                self.found.codec_ids.remove(&track.number);
            }
            None => {}
        }
        if let Some(video) = track.video {
            self.found.videos.insert(track.number, video);
        }
    }

    /// Read the body of a `Video` element that ends at the limit. An error means that it is
    /// damaged, and then the place this stops at means nothing.
    fn video(&mut self) -> Result<Video> {
        let mut video = Video::default();
        while let Some((id, size)) = self.child()? {
            match id {
                PIXEL_CROP_LEFT => video.crop.left = self.number(size, 0)?,
                PIXEL_CROP_RIGHT => video.crop.right = self.number(size, 0)?,
                PIXEL_CROP_TOP => video.crop.top = self.number(size, 0)?,
                PIXEL_CROP_BOTTOM => video.crop.bottom = self.number(size, 0)?,
                COLOUR => video.colour = self.within(size, Self::colour)?,
                PROJECTION => video.projection = self.within(size, Self::projection)?,
                _ => self.skip(size)?,
            }
        }
        Ok(video)
    }

    /// Like [`Walk::video`], for a `Colour` element.
    fn colour(&mut self) -> Result<Colour> {
        let none = Colour::default();
        let mut colour = none;
        while let Some((id, size)) = self.child()? {
            match id {
                PRIMARIES => colour.primaries = self.number(size, none.primaries)?,
                TRANSFER_CHARACTERISTICS => colour.transfer = self.number(size, none.transfer)?,
                MATRIX_COEFFICIENTS => colour.matrix = self.number(size, none.matrix)?,
                RANGE => colour.range = self.number(size, none.range)?,
                _ => self.skip(size)?,
            }
        }
        Ok(colour)
    }

    /// Like [`Walk::video`], for a `Projection` element.
    fn projection(&mut self) -> Result<Projection> {
        let mut projection = Projection::default();
        while let Some((id, size)) = self.child()? {
            match id {
                PROJECTION_TYPE => projection.kind = self.number(size, 0)?,
                PROJECTION_POSE_YAW => projection.yaw = self.float(size)?,
                PROJECTION_POSE_PITCH => projection.pitch = self.float(size)?,
                PROJECTION_POSE_ROLL => projection.roll = self.float(size)?,
                _ => self.skip(size)?,
            }
        }
        Ok(projection)
    }

    /// Read an element of `size` bytes, which ends before the limit, with `read`. It is the
    /// default when it is damaged, and the walk goes on after it either way.
    fn within<T: Default>(
        &mut self,
        size: u64,
        read: impl FnOnce(&mut Self) -> Result<T>,
    ) -> Result<T> {
        let end = self.position + size;
        let outer = std::mem::replace(&mut self.limit, end);
        let value = read(self).unwrap_or_default();
        self.limit = outer;
        self.go_to(end)?;
        Ok(value)
    }

    /// The id and the size of the next child of an element that ends at the limit, or `None`
    /// at its end. It is an error when the child is not an element, has an open size, or ends
    /// after the limit. A header across the limit is one too, like one across the end of the
    /// file.
    fn child(&mut self) -> Result<Option<(u32, u64)>> {
        // The backend ignores what is too short for an element.
        if self.limit - self.position < 2 {
            return Ok(None);
        }
        match self.header()? {
            Some(Header {
                id,
                size: Some(size),
                ..
            }) if self.position.saturating_add(size) <= self.limit => Ok(Some((id, size))),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }

    /// The value of an integer element, which is `default` when it is empty. One of more than
    /// eight bytes is an error.
    fn number(&mut self, size: u64, default: u64) -> Result<u64> {
        match size {
            0 => Ok(default),
            1..=8 => self.uint(0, size),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }

    /// The value of a float element, which is zero when it is empty. One that has neither four
    /// nor eight bytes is an error.
    fn float(&mut self, size: u64) -> Result<f64> {
        match size {
            0 => Ok(0.0),
            4 => Ok(f32::from_bits(self.uint(0, size)? as u32).into()),
            8 => Ok(f64::from_bits(self.uint(0, size)?)),
            _ => Err(ErrorKind::InvalidData.into()),
        }
    }

    /// Read a string of `size` bytes, up to the first zero, as the backend does. `None` when
    /// it is empty, not UTF-8, or in more than [`CODEC_ID_BYTES`], which are not read.
    fn text(&mut self, size: u64) -> Result<Option<String>> {
        if size > CODEC_ID_BYTES as u64 {
            self.skip(size)?;
            return Ok(None);
        }
        let mut bytes = [0; CODEC_ID_BYTES];
        for byte in &mut bytes[..size as usize] {
            *byte = self.byte()?;
        }
        let text = bytes.split(|&byte| byte == 0).next().unwrap_or_default();
        let text = std::str::from_utf8(text).ok();
        Ok(text.filter(|text| !text.is_empty()).map(str::to_owned))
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
        if self.position >= self.limit {
            return Err(ErrorKind::UnexpectedEof.into());
        }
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

/// The known elements that do not belong directly in the segment, in order. The backend
/// stops at each of them there, and goes past an element that it does not know.
///
/// The ids are those of the Matroska element registry (RFC 9559, section 27.1), the EBML
/// element registry (RFC 8794, section 17.1), and the elements that the Matroska
/// specification lists beyond them, without `TagBlockAddIDValue` (0x63c7), which the backend
/// does not know. A test compares them with the backend.
const NOT_IN_SEGMENT: [u32; 262] = [
    0x80, 0x83, 0x85, 0x86, 0x88, 0x89, 0x8e, 0x8f, 0x91, 0x92, 0x96, 0x97, 0x98, 0x9a, 0x9b, 0x9c,
    0x9d, 0x9f, 0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xaa, 0xab, 0xae, 0xaf, 0xb0, 0xb2,
    0xb3, 0xb5, 0xb6, 0xb7, 0xb9, 0xba, 0xbb, 0xc0, 0xc1, 0xc4, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xcb,
    0xcc, 0xcd, 0xce, 0xcf, 0xd7, 0xdb, 0xe0, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9,
    0xea, 0xeb, 0xed, 0xee, 0xf0, 0xf1, 0xf7, 0xfa, 0xfb, 0xfd, 0x41a4, 0x41e4, 0x41e7, 0x41ed,
    0x41f0, 0x4254, 0x4255, 0x4281, 0x4282, 0x4283, 0x4284, 0x4285, 0x4286, 0x4287, 0x42f2, 0x42f3,
    0x42f7, 0x437c, 0x437d, 0x437e, 0x4444, 0x4461, 0x447a, 0x447b, 0x4484, 0x4485, 0x4487, 0x4489,
    0x44b4, 0x450d, 0x4520, 0x4521, 0x4588, 0x4598, 0x45a3, 0x45b9, 0x45bc, 0x45bd, 0x45db, 0x45dd,
    0x45e4, 0x465c, 0x4660, 0x4661, 0x4662, 0x466e, 0x4675, 0x467e, 0x46ae, 0x47e1, 0x47e2, 0x47e3,
    0x47e4, 0x47e5, 0x47e6, 0x47e7, 0x47e8, 0x4d80, 0x4dbb, 0x5031, 0x5032, 0x5033, 0x5034, 0x5035,
    0x52f1, 0x535f, 0x536e, 0x5378, 0x537f, 0x53ab, 0x53ac, 0x53b8, 0x53b9, 0x53c0, 0x54aa, 0x54b0,
    0x54b2, 0x54b3, 0x54ba, 0x54bb, 0x54cc, 0x54dd, 0x55aa, 0x55ab, 0x55ac, 0x55ad, 0x55ae, 0x55af,
    0x55b0, 0x55b1, 0x55b2, 0x55b3, 0x55b4, 0x55b5, 0x55b6, 0x55b7, 0x55b8, 0x55b9, 0x55ba, 0x55bb,
    0x55bc, 0x55bd, 0x55d0, 0x55d1, 0x55d2, 0x55d3, 0x55d4, 0x55d5, 0x55d6, 0x55d7, 0x55d8, 0x55d9,
    0x55da, 0x55ee, 0x5654, 0x56aa, 0x56bb, 0x5741, 0x5854, 0x58d7, 0x61a7, 0x6240, 0x6264, 0x63a2,
    0x63c0, 0x63c3, 0x63c4, 0x63c5, 0x63c6, 0x63c9, 0x63ca, 0x6624, 0x66a5, 0x66bf, 0x66fc, 0x67c8,
    0x68ca, 0x6911, 0x6922, 0x6924, 0x6933, 0x6944, 0x6955, 0x69a5, 0x69bf, 0x69fc, 0x6d80, 0x6de7,
    0x6df8, 0x6e67, 0x6ebc, 0x6fab, 0x7373, 0x7384, 0x73a4, 0x73c4, 0x73c5, 0x7446, 0x75a1, 0x75a2,
    0x7670, 0x7671, 0x7672, 0x7673, 0x7674, 0x7675, 0x78b5, 0x7ba9, 0x7d7b, 0x22_b59c, 0x22_b59d,
    0x23_314f, 0x23_4e7a, 0x23_83e3, 0x23_e383, 0x25_8688, 0x26_b240, 0x2a_d7b1, 0x2e_b524,
    0x2f_b523, 0x3a_9697, 0x3b_4040, 0x3c_83ab, 0x3c_b923, 0x3e_83bb, 0x3e_b923, SEGMENT, EBML,
];

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::io::Cursor;
    use std::rc::Rc;

    use symphonia_core::io::MediaSourceStream;
    use symphonia_format_mkv::MkvReader;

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

    const TAGS_ID: [u8; 4] = [0x12, 0x54, 0xc3, 0x67];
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
        let both = HashMap::from([(1, 40), (2, 50)]);
        let within = |child: &[u8]| {
            let body = [&NUMBER[..], &DURATION, child].concat();
            let second = [0xd7, 0x81, 2, 0x23, 0xe3, 0x83, 0x81, 50];
            [element(&[0xae], &body), element(&[0xae], &second)].concat()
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
                &both,
            ),
            ("a child past its entry", within(&[0x86, 0xc0]), &both),
            (
                "a child past the file",
                within(&[0x86, 0x10, 0xff, 0xff, 0xff]),
                &both,
            ),
            ("no element in an entry", within(&[0, 0, 0]), &both),
            ("half an element in an entry", within(&[0x53]), &both),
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
    fn a_damaged_video_element_loses_its_cropping_and_nothing_else() {
        const LEFT: [u8; 4] = [0x54, 0xcc, 0x81, 8];
        let video = |body: &[u8]| element(&[0xe0], body);
        let good = video(&LEFT);
        for (what, videos, left) in [
            ("undamaged", good.clone(), Some(8)),
            ("an empty value", video(&[0x54, 0xcc, 0x80]), Some(0)),
            (
                "a value of eight bytes",
                video(&[0x54, 0xcc, 0x88, 0, 0, 0, 0, 0, 0, 1, 2]),
                Some(258),
            ),
            (
                "a value of nine bytes",
                video(&[&LEFT[..], &[0x54, 0xdd, 0x89, 0, 0, 0, 0, 0, 0, 0, 0, 1]].concat()),
                Some(0),
            ),
            (
                "a value past the element",
                video(&[&LEFT[..], &[0x54, 0xdd, 0x82, 1]].concat()),
                Some(0),
            ),
            (
                "a value past the file",
                video(&[&LEFT[..], &[0x54, 0xdd], &DAMAGED].concat()),
                Some(0),
            ),
            (
                "a value of open size",
                video(&[&LEFT[..], &[0x54, 0xdd, 0xff, 1]].concat()),
                Some(0),
            ),
            (
                "half an element",
                video(&[&LEFT[..], &[0x54, 0xdd]].concat()),
                Some(0),
            ),
            // Too short for an element, so it is ignored, as the backend does.
            (
                "a stray byte",
                video(&[&LEFT[..], &[0x10]].concat()),
                Some(8),
            ),
            (
                "no element",
                video(&[&LEFT[..], &[0, 0, 0]].concat()),
                Some(0),
            ),
            ("an open size", open(&[0xe0], &LEFT), Some(0)),
            // The last one counts, as for the backend.
            (
                "a second one without cropping",
                [&good[..], &video(&[])].concat(),
                Some(0),
            ),
            (
                "a second one that is damaged",
                [&good[..], &video(&[0, 0])].concat(),
                Some(0),
            ),
            (
                "a second one of open size",
                [&good[..], &open(&[0xe0], &[])].concat(),
                Some(0),
            ),
            (
                "a second one with cropping",
                [&video(&[]), &good[..]].concat(),
                Some(8),
            ),
        ] {
            // What follows the element in the entry, in the tracks, and after them is found.
            let first = [&NUMBER[..], &videos, &DURATION].concat();
            let second = [&[0xd7, 0x81, 2][..], &good, &[0x23, 0xe3, 0x83, 0x81, 50]].concat();
            let entries = [element(&[0xae], &first), element(&[0xae], &second)].concat();
            for tracks in [element(&TRACKS_ID, &entries), open(&TRACKS_ID, &entries)] {
                let (found, at) = with_cues_after(&tracks);
                assert_eq!(found.relative_positions, [at], "{what}");
                let durations = HashMap::from([(1, 40), (2, 50)]);
                assert_eq!(found.default_durations, durations, "{what}");
                let crop = |number| found.videos.get(&number).map(|video| video.crop.left);
                assert_eq!((crop(1), crop(2)), (left, Some(8)), "{what}");
            }
        }
    }

    #[test]
    fn a_video_element_that_the_file_cuts_off_has_no_cropping() {
        let video = |left| element(&[0xe0], &[0x54, 0xcc, 0x81, left, 0x54, 0xdd, 0x81, 1]);
        let entry = element(&[0xae], &[&NUMBER[..], &video(8), &video(9)].concat());
        let file = [&FILE[..10], &element(&TRACKS_ID, &entry)].concat();
        let left = |file: &[u8]| find(Cursor::new(file)).unwrap().videos[&1].crop.left;
        assert_eq!(left(&file), 9);
        assert_eq!(left(&file[..file.len() - 1]), 0);
        // Not even the header of the second one is there.
        assert_eq!(left(&file[..file.len() - 9]), 8);
    }

    #[test]
    fn the_end_of_a_video_element_hides_nothing_after_it_at_the_end_of_the_file() {
        let id = element(&[CODEC_ID as u8], b"V_VP9");
        for (tail, left) in [
            (&[][..], 8),
            // A stray byte.
            (&[0x10], 8),
            // An id, a size, and a value that go on after the element.
            (&[0x10, 0x54], 0),
            (&[0x54, 0xdd], 0),
            (&[0x54, 0xdd, 0x01], 0),
            (&[0x54, 0xdd, 0x88], 0),
        ] {
            let video = element(&[0xe0], &[&[0x54, 0xcc, 0x81, 8], tail].concat());
            // The number comes last, in the file too.
            let entry = track_entry(&[&DURATION, &id, &video, &NUMBER]);
            let file = [&FILE[..10], &element(&TRACKS_ID, &entry)].concat();
            let found = find(Cursor::new(file)).unwrap();
            let ids = HashMap::from([(1, "V_VP9".to_owned())]);
            assert_eq!(found.codec_ids, ids, "{tail:x?}");
            let durations = HashMap::from([(1, 40)]);
            assert_eq!(found.default_durations, durations, "{tail:x?}");
            assert_eq!(found.videos[&1].crop.left, left, "{tail:x?}");
        }
    }

    #[test]
    fn the_last_entry_of_a_number_with_a_video_element_has_its_cropping() {
        let video = |left| element(&[0xe0], &[0x54, 0xcc, 0x81, left]);
        let entry = |children: &[u8]| track_entry(&[&NUMBER, children]);
        let other = track_entry(&[&[0xd7, 0x81, 2], &video(7)]);
        for (what, entries, left) in [
            ("two", vec![entry(&video(8)), entry(&video(9))], 9),
            (
                "three, with another number between them",
                vec![entry(&video(8)), entry(&video(9)), other, entry(&video(3))],
                3,
            ),
            (
                "the last one without cropping",
                vec![entry(&video(8)), entry(&element(&[0xe0], &[]))],
                0,
            ),
            (
                "the last one damaged",
                vec![entry(&video(8)), entry(&element(&[0xe0], &[0, 0]))],
                0,
            ),
            (
                "the last one without the element",
                vec![entry(&video(8)), entry(&DURATION)],
                8,
            ),
        ] {
            let (found, _) = with_cues_after(&element(&TRACKS_ID, &entries.concat()));
            assert_eq!(found.videos[&1].crop.left, left, "{what}");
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
        // Between the first cluster and the cues, the walk goes by the size of an element,
        // as the backend does, so it does not come to the seeks.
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
                false,
            ),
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
            assert_eq!(found.default_durations, durations, "{what}, shared");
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

    /// Files with damage before the cues, which a seek head points to.
    #[test]
    fn a_seek_head_leads_past_what_does_not_belong_in_the_segment() {
        const SIZE: u32 = 16_000;
        let tags = element(&TAGS_ID, &element(&[VOID], &[0; 10]));
        // The cluster is long, and holds what looks like relative positions.
        let data = [
            &[0xe7, 0x81, 0][..],
            &[0xf0, 0x80].repeat(SIZE as usize / 2),
        ]
        .concat();
        let size = (0x1000_0000 | data.len() as u32).to_be_bytes();
        let undamaged = [&tags[..], &FILE[22..26], &size, &data].concat();
        let check = |at: usize, bytes: &[u8]| {
            let mut damaged = undamaged.clone();
            damaged[at..at + bytes.len()].copy_from_slice(bytes);
            let to = (15 + damaged.len() as u32).to_be_bytes();
            let seek = element(&[0x4d, 0xbb], &[&[0x53, 0xac, 0x84][..], &to].concat());
            let head = element(&FILE[10..14], &seek);
            assert_eq!(head.len(), 15);
            let file = [&FILE[..10], &head, &damaged, &FILE[31..]].concat();
            let cue = file.len() as u64 - 2;
            let found = find(Cursor::new(file)).unwrap();
            assert_eq!(found.relative_positions, [cue], "{bytes:x?} at {at}");
        };

        // One byte makes an id that of an element in a track entry, and another its size an
        // open one.
        for at in [0, tags.len()] {
            for id in [0x86, 0x9f] {
                check(at, &[id]);
                check(at, &[id, 0xff]);
            }
        }
        // The largest size, over the end of the tags and the id of the cluster, of which it
        // leaves unknown elements.
        for over_the_id in 1..=4 {
            let at = tags.len() + over_the_id - DAMAGED.len();
            check(at, &DAMAGED);
        }
        // An unknown element of open size, and then the children of the cluster.
        check(tags.len(), &[0xff; 8]);
        // A relative position, and then no child of the segment.
        check(
            tags.len(),
            &[0xf0, 0x80, 0xff, 0x80, 0xf0, 0x80, 0xff, 0x80],
        );
    }

    /// The backend then goes on after it.
    #[test]
    fn a_damaged_void_between_children_of_the_segment_is_a_void_again() {
        let (found, at) = with_cues_after(&[0xf0, 0x82, 0xf0, 0x80]);
        assert_eq!(found.relative_positions, [10, at]);
    }

    /// Otherwise the two can be the data of a packet.
    #[test]
    fn a_void_after_a_relative_position_counts_only_before_a_child_of_the_segment() {
        const POSITION: [u8; 3] = [CUE_RELATIVE_POSITION as u8, 0x81, 0];
        let tags = element(&TAGS_ID, &[]);
        let void = element(&[VOID], &[0; 3]);
        // The last one leads past the end of the file, and for some readers too far.
        let past = [&[VOID], &DAMAGED[..]].concat();
        for (what, after, is_hidden) in [
            ("a child", tags.clone(), true),
            ("a void and a child", [&void[..], &tags].concat(), true),
            (
                "a void and no child",
                [&void[..], &POSITION].concat(),
                false,
            ),
            (
                "a void and no element",
                [&void[..], &[0; 9]].concat(),
                false,
            ),
            ("a void and the end", void.clone(), false),
            ("two voids", [&void[..], &void, &tags].concat(), false),
            (
                "an open void",
                [&open(&[VOID], &[])[..], &tags].concat(),
                false,
            ),
            ("a void past the end", [&past[..], &tags].concat(), false),
        ] {
            let file = [&FILE[..10], &POSITION, &after].concat();
            let expected: &[u64] = if is_hidden { &[10] } else { &[] };
            for found in [
                find(Cursor::new(file.clone())),
                find(Limited(Cursor::new(file))),
            ] {
                assert_eq!(found.expect(what).relative_positions, expected, "{what}");
            }
        }
    }

    #[test]
    fn an_unknown_element_does_not_hide_the_cues_after_it() {
        for unknown in [&[0xff, 0x82, 0xf0, 0x80][..], &[0xff, 0xff], &[VOID, 0xff]] {
            let (found, at) = with_cues_after(unknown);
            assert_eq!(found.relative_positions, [at], "{unknown:x?}");
        }
    }

    /// Their children do not belong directly in the segment, but do not end the walk.
    #[test]
    fn elements_of_open_size_end_where_the_next_child_of_the_segment_starts() {
        let info = open(&[0x15, 0x49, 0xa9, 0x66], &[0x4d, 0x80, 0x81, b'a']);
        let tags = open(&TAGS_ID, &open(&[0x73, 0x73], &[0x63, 0xc0, 0x80]));
        let chapters = open(&[0x10, 0x43, 0xa7, 0x70], &[0x45, 0xb9, 0x80]);
        let attachments = open(&[0x19, 0x41, 0xa4, 0x69], &[0x61, 0xa7, 0x80]);
        let point = open(&[0xbb], &open(&[0xb7], &[0xf7, 0x81, 1, 0xf0, 0x80]));
        let cues = open(&FILE[31..35], &[&point[..], &point].concat());
        let head = open(&FILE[10..14], &FILE[15..22]);
        for elements in [&info, &tags, &chapters, &attachments, &head] {
            let (found, at) = with_cues_after(elements);
            assert_eq!(found.relative_positions, [at], "{elements:x?}");
        }
        let all = [
            &info[..],
            &tags,
            &chapters,
            &attachments,
            &cues,
            &head,
            &info,
        ]
        .concat();
        let (found, at) = with_cues_after(&all);
        assert_eq!(found.relative_positions.len(), 3);
        assert_eq!(found.relative_positions.last(), Some(&at));
    }

    /// The backend finds the tracks of a file only if it goes past the element before them.
    #[test]
    fn the_backend_stops_at_the_same_elements() {
        let info = [
            &element(&[0x4d, 0x80], b"a")[..],
            &element(&[0x57, 0x41], b"a"),
        ]
        .concat();
        let entry = [
            &NUMBER[..],
            &[0x73, 0xc5, 0x81, 1, 0x83, 0x81, 1, 0x86, 0x81, b'a'],
        ]
        .concat();
        let after = [
            element(&[0x15, 0x49, 0xa9, 0x66], &info),
            element(&TRACKS_ID, &element(&[0xae], &entry)),
        ]
        .concat();
        let goes_past = |id: u32| {
            let id = id.to_be_bytes();
            let id = &id[id.iter().position(|&byte| byte != 0).unwrap()..];
            let file = [
                &element(&FILE[..4], &element(&[0x42, 0x82], b"webm"))[..],
                &FILE[5..10],
                &element(id, &[]),
                &after,
            ]
            .concat();
            let source = MediaSourceStream::new(Box::new(Cursor::new(file)), Default::default());
            MkvReader::try_new(source, Default::default()).is_ok()
        };

        // Every id of one or two bytes, and of the longer ones those of the table and their
        // neighbours.
        let long = NOT_IN_SEGMENT.into_iter().filter(|&id| id > 0xffff);
        let ids = (0x80..=0xff)
            .chain(0x4000..=0x7fff)
            .chain(long.flat_map(|id| [id - 1, id, id + 1]));
        for id in ids {
            let stops = NOT_IN_SEGMENT.contains(&id);
            assert_eq!(goes_past(id), !stops, "{id:#x}");
        }
        for id in SEGMENT_CHILDREN {
            assert!(!NOT_IN_SEGMENT.contains(&id), "{id:#x}");
        }
        assert!(NOT_IN_SEGMENT.is_sorted());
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

    /// The codec ids that a walk finds in tracks that hold `entries`.
    fn codec_ids(entries: &[Vec<u8>]) -> HashMap<u64, String> {
        let (found, at) = with_cues_after(&element(&TRACKS_ID, &entries.concat()));
        assert_eq!(found.relative_positions, [at], "{entries:x?}");
        found.codec_ids
    }

    fn track_entry(children: &[&[u8]]) -> Vec<u8> {
        element(&[0xae], &children.concat())
    }

    #[test]
    fn a_codec_id_is_text_up_to_its_padding() {
        for (bytes, expected) in [
            (&b"V_VP9"[..], Some("V_VP9")),
            (b" V_x / y ", Some(" V_x / y ")),
            ("V_\u{e9}".as_bytes(), Some("V_\u{e9}")),
            (b"V_VP9\0", Some("V_VP9")),
            (b"V_VP9\0\0\0", Some("V_VP9")),
            (b"V_VP9\0V_AV1\xff", Some("V_VP9")),
            (b"", None),
            (b"\0\0", None),
            (b"\0V_VP9", None),
            (b"V_\xff", None),
        ] {
            let id = element(&[CODEC_ID as u8], bytes);
            let expected = expected.map(|text| (1, text.to_owned()));
            let expected: HashMap<_, _> = expected.into_iter().collect();
            for children in [[&NUMBER[..], &id], [&id, &NUMBER[..]]] {
                assert_eq!(codec_ids(&[track_entry(&children)]), expected, "{bytes:x?}");
            }
        }
    }

    #[test]
    fn the_last_codec_id_of_a_track_counts() {
        let id = |text: &[u8]| element(&[CODEC_ID as u8], text);
        let (vp9, av1, bad) = (id(b"V_VP9"), id(b"V_AV1"), id(b"\xff"));
        let second = [0xd7, 0x81, 2];
        let entry = track_entry;
        for (entries, expected) in [
            (vec![entry(&[&NUMBER, &vp9, &av1])], vec![(1, "V_AV1")]),
            (vec![entry(&[&NUMBER, &vp9, &bad])], vec![]),
            (vec![entry(&[&NUMBER, &bad, &av1])], vec![(1, "V_AV1")]),
            // In another entry of the same number.
            (
                vec![entry(&[&NUMBER, &vp9]), entry(&[&av1, &NUMBER])],
                vec![(1, "V_AV1")],
            ),
            (
                vec![entry(&[&NUMBER, &vp9]), entry(&[&bad, &NUMBER])],
                vec![],
            ),
            // None is taken over from the entry before.
            (
                vec![entry(&[&NUMBER, &vp9]), entry(&[&second])],
                vec![(1, "V_VP9")],
            ),
            (vec![entry(&[&vp9]), entry(&[&second])], vec![]),
            // Longer than its entry.
            (
                vec![
                    entry(&[&NUMBER, &[CODEC_ID as u8, 0x90], b"V_VP9"]),
                    entry(&[&second, &av1]),
                ],
                vec![(2, "V_AV1")],
            ),
        ] {
            let expected = expected.into_iter().map(|(n, id)| (n, id.to_owned()));
            assert_eq!(codec_ids(&entries), expected.collect(), "{entries:x?}");
        }
    }

    #[test]
    fn only_the_last_number_of_an_entry_counts() {
        let id = |text: &[u8]| element(&[CODEC_ID as u8], text);
        let (opus, prores, bad) = (id(b"A_OPUS"), id(b"V_PRORES"), id(b"\xff"));
        let second = [0xd7, 0x81, 2];
        let duration = [0x23, 0xe3, 0x83, 0x81, 50];
        let first = track_entry(&[&NUMBER, &DURATION, &opus]);
        let both = [(1, "A_OPUS"), (2, "V_PRORES")];
        for (children, ids) in [
            ([&NUMBER[..], &duration, &prores, &second], &both[..]),
            ([&duration, &prores, &NUMBER, &second], &both),
            ([&NUMBER, &duration, &bad, &second], &both[..1]),
        ] {
            let damaged = children.concat();
            let known = element(&[0xae], &damaged);
            let next = track_entry(&[&[0xd7, 0x81, 3]]);
            for tracks in [
                element(&TRACKS_ID, &[&first[..], &known].concat()),
                element(&TRACKS_ID, &[&first[..], &known, &next].concat()),
                open(&TRACKS_ID, &[&first[..], &known].concat()),
                open(
                    &TRACKS_ID,
                    &[&first[..], &open(&[0xae], &damaged), &next].concat(),
                ),
            ] {
                let (found, at) = with_cues_after(&tracks);
                assert_eq!(found.relative_positions, [at], "{tracks:x?}");
                let ids = ids.iter().map(|&(n, id)| (n, id.to_owned()));
                assert_eq!(found.codec_ids, ids.collect(), "{tracks:x?}");
                let durations = HashMap::from([(1, 40), (2, 50)]);
                assert_eq!(found.default_durations, durations, "{tracks:x?}");
            }
        }
    }

    /// Counts the bytes read from it.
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

    #[test]
    fn a_codec_id_costs_no_more_reading() {
        // What a walk finds, and how much it reads, with an element of `size` bytes in the
        // track.
        let walk = |id: u8, size: usize| {
            let head = (0x1000_0000 | size as u32).to_be_bytes();
            let child = [&[id][..], &head, &vec![b'V'; size]].concat();
            let body = [&NUMBER[..], &child].concat();
            let sized = |id: &[u8], body: &[u8]| {
                [id, &(0x1000_0000 | body.len() as u32).to_be_bytes(), body].concat()
            };
            let tracks = sized(&TRACKS_ID, &sized(&[0xae], &body));
            let file = [&FILE[..10], &tracks, &FILE[31..]].concat();
            let read = Rc::new(Cell::new(0));
            let found = find(Counting(Cursor::new(file), Rc::clone(&read))).unwrap();
            assert_eq!(found.relative_positions.len(), 1);
            (found.codec_ids.get(&1).map(|id| id.len()), read.get())
        };
        for (size, found) in [
            (1, Some(1)),
            (CODEC_ID_BYTES, Some(CODEC_ID_BYTES)),
            (CODEC_ID_BYTES + 1, None),
            (1 << 20, None),
        ] {
            let (nothing, skipped) = walk(VOID, size);
            assert_eq!(nothing, None);
            assert_eq!(walk(CODEC_ID as u8, size), (found, skipped), "{size}");
        }
    }

    /// A text across the end of the read buffer moves where the next one starts.
    #[test]
    fn a_codec_id_across_the_end_of_the_buffer_costs_at_most_one_more() {
        const BUFFER: usize = 8 * 1024;
        let sized = |id: &[u8], body: &[u8]| {
            [id, &(0x1000_0000 | body.len() as u32).to_be_bytes(), body].concat()
        };
        let read = |id: u8, before: usize, after: usize| {
            let void = sized(&[VOID], &vec![0; before]);
            let body = [&NUMBER[..], &void, &element(&[id], b"V_MPEG4/ISO/AVC")].concat();
            let tracks = sized(&TRACKS_ID, &sized(&[0xae], &body));
            let voids = [VOID, 0x80].repeat(after);
            // The end of the file cuts no read of the cues short.
            let rest = sized(&[VOID], &[0; 2 * BUFFER]);
            let file = [&FILE[..10], &tracks, &voids, &FILE[31..], &rest].concat();
            let read = Rc::new(Cell::new(0));
            let found = find(Counting(Cursor::new(file), Rc::clone(&read))).unwrap();
            assert_eq!(found.relative_positions.len(), 1);
            assert_eq!(found.codec_ids.len(), usize::from(id != VOID));
            read.get()
        };
        let mut most = 0;
        for before in BUFFER - 70..BUFFER {
            for after in BUFFER / 2 - 20..BUFFER / 2 + 5 {
                let more =
                    read(CODEC_ID as u8, before, after).saturating_sub(read(VOID, before, after));
                most = most.max(more);
            }
        }
        assert_eq!(most, BUFFER);
    }

    /// However many seeks lead to tracks that hold the same elements.
    #[test]
    fn tracks_are_read_once() {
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

        // Within a `Video` element it loses the cropping, and nothing else.
        let video = element(&[0xe0], &[0x54, 0xcc, 0x81, 8]);
        let entry = track_entry(&[&video, &NUMBER, &DURATION]);
        let file = [&FILE[..10], &element(&TRACKS_ID, &entry), &FILE[31..]].concat();
        let body = 10 + 5 + 2 + 2;
        for at in body..body + 4 {
            let failed = Rc::new(Cell::new(false));
            let source = FailsOnce(Cursor::new(file.clone()), at, Rc::clone(&failed));
            let found = find(source).unwrap();
            assert!(failed.get(), "at {at}");
            assert_eq!(found.videos[&1], Video::default(), "at {at}");
            assert_eq!(found.default_durations, HashMap::from([(1, 40)]));
            assert_eq!(found.relative_positions, [file.len() as u64 - 2]);
        }

        // Within an element in it, it loses that one alone.
        let colour = element(&[0x55, 0xb0], &[0x55, 0xbb, 0x81, 9]);
        let video = element(&[0xe0], &[&[0x54, 0xcc, 0x81, 8], &colour[..]].concat());
        let entry = track_entry(&[&video, &NUMBER, &DURATION]);
        let file = [&FILE[..10], &element(&TRACKS_ID, &entry), &FILE[31..]].concat();
        for at in body + 7..body + 11 {
            let failed = Rc::new(Cell::new(false));
            let source = FailsOnce(Cursor::new(file.clone()), at, Rc::clone(&failed));
            let found = find(source).unwrap();
            assert!(failed.get(), "at {at}");
            assert_eq!(found.videos[&1].colour, Colour::default(), "at {at}");
            assert_eq!(found.videos[&1].crop.left, 8, "at {at}");
            assert_eq!(found.relative_positions, [file.len() as u64 - 2]);
        }

        // Right after one, it is reported: a header across the end of the element is not read
        // any further than that.
        let video = element(&[0xe0], &[0x54, 0xcc]);
        let entry = track_entry(&[&video, &NUMBER, &DURATION]);
        let file = [&FILE[..10], &element(&TRACKS_ID, &entry), &FILE[31..]].concat();
        let failed = Rc::new(Cell::new(false));
        let error = find(FailsOnce(Cursor::new(file), body + 2, failed)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
    }
}
