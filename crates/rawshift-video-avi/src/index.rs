//! Where every chunk of every stream is.
//!
//! An AVI can hold two indexes. `idx1` covers the first `RIFF` chunk and has
//! 32-bit offsets. The OpenDML index covers the whole file. A recording that was
//! cut short has neither, or one that stops early, so the last resort is to walk
//! the chunk headers themselves.

use std::io::{Read, Seek};

use rawshift_video_core::VideoResult;

use crate::header::Stream;
use crate::riff::{Source, u16_at, u32_at, u64_at};

/// The size of an entry of `idx1`.
const IDX1_ENTRY: usize = 16;
/// The `idx1` flag of a keyframe.
const IDX1_KEYFRAME: u32 = 0x10;
/// The size of the header of an OpenDML index.
const ODML_HEADER: usize = 24;
/// Set in the size field of an OpenDML entry whose frame is not a keyframe.
const ODML_DELTA: u32 = 1 << 31;

/// Where the parts of a file are.
#[derive(Debug, Default)]
pub struct Layout {
    /// The `movi` lists, each from its type to its end.
    pub movies: Vec<(u64, u64)>,
    /// The `idx1` chunk: where its body starts, and its size.
    pub idx1: Option<(u64, u32)>,
}

/// One chunk of a stream, as an index lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    /// Where the data starts, past the chunk header.
    offset: u64,
    size: u32,
    is_sync: bool,
}

/// One chunk of a stream, with its time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    pub offset: u64,
    pub size: u32,
    /// The time it is stored for, in ticks of the stream.
    pub time: i64,
    pub ticks: u32,
    pub is_sync: bool,
}

/// The chunks of one stream, in order.
#[derive(Debug, Default)]
pub struct StreamIndex {
    pub samples: Vec<Sample>,
    /// The time at which the last chunk ends.
    pub end: i64,
    /// Whether the index marks any keyframe.
    pub is_marked: bool,
}

impl StreamIndex {
    fn new(stream: &Stream, entries: &[Entry], file_len: u64) -> Self {
        // A file with no mark at all still starts on a keyframe.
        let unmarked = !entries.iter().any(|entry| entry.is_sync);
        let mut time = i64::from(stream.start);
        let mut samples = Vec::with_capacity(entries.len());
        for (at, entry) in entries.iter().enumerate() {
            let ticks = stream.pace.ticks(entry.size);
            // An empty chunk shows the previous frame for longer. A chunk past
            // the end was cut off.
            let end = entry.offset.checked_add(entry.size.into());
            if entry.size != 0 && end.is_some_and(|end| end <= file_len) {
                samples.push(Sample {
                    offset: entry.offset,
                    size: entry.size,
                    time,
                    ticks,
                    is_sync: stream.all_sync || entry.is_sync || (unmarked && at == 0),
                });
            }
            time = time.saturating_add(ticks.into());
        }
        Self {
            samples,
            end: time,
            is_marked: stream.all_sync || !unmarked,
        }
    }

    /// The chunks at or before `time` that a decoder could start on, the last one first. Those
    /// are the marked ones, or all of them where nothing is marked.
    pub fn starts_back_from(&self, time: i64) -> impl Iterator<Item = usize> + '_ {
        let end = self.samples.partition_point(|sample| sample.time <= time);
        let samples = self.samples[..end].iter().enumerate().rev();
        samples
            .filter(|(_, sample)| sample.is_sync || !self.is_marked)
            .map(|(at, _)| at)
    }

    /// The last chunk at or before `time` that decoding can start on, or the
    /// first chunk when there is none.
    pub fn sync_at_or_before(&self, time: i64) -> usize {
        let end = self.samples.partition_point(|sample| sample.time <= time);
        self.samples[..end]
            .iter()
            .rposition(|sample| sample.is_sync)
            .unwrap_or(0)
    }
}

/// Index every stream, from the best source the file has.
pub fn build<R: Read + Seek>(
    source: &mut Source<R>,
    streams: &[Stream],
    layout: &Layout,
) -> VideoResult<Vec<StreamIndex>> {
    let entries = if let Some(entries) = open_dml(source, streams, layout)? {
        entries
    } else if let Some(entries) = idx1(source, streams, layout)? {
        entries
    } else {
        scan(source, streams, layout)?
    };
    Ok(streams
        .iter()
        .zip(&entries)
        .map(|(stream, entries)| StreamIndex::new(stream, entries, source.len()))
        .collect())
}

/// The stream that a chunk belongs to, or `None` for a chunk that holds no data
/// of a stream. That is a list, an index, or a palette change.
fn slot(id: [u8; 4], streams: usize) -> Option<usize> {
    let [tens @ b'0'..=b'9', ones @ b'0'..=b'9', kind @ ..] = id else {
        return None;
    };
    let slot = usize::from(tens - b'0') * 10 + usize::from(ones - b'0');
    (slot < streams && !kind.eq_ignore_ascii_case(b"pc")).then_some(slot)
}

/// The OpenDML index, or `None` when it is missing, damaged, or incomplete.
fn open_dml<R: Read + Seek>(
    source: &mut Source<R>,
    streams: &[Stream],
    layout: &Layout,
) -> VideoResult<Option<Vec<Vec<Entry>>>> {
    let mut out = Vec::with_capacity(streams.len());
    for stream in streams {
        let entries = match &stream.index {
            Some(index) => stream_index(source, index)?,
            None => None,
        };
        match entries {
            Some(entries) if !entries.is_empty() || stream.length == 0 => out.push(entries),
            _ => return Ok(None),
        }
    }
    // A recorder fills the index in as it goes, so one that was cut off has
    // nothing about the end of its file.
    let last = layout.movies.last().copied().unwrap_or_default();
    let covered = out
        .iter()
        .filter_map(|entries| entries.last())
        .any(|entry| (last.0..last.1).contains(&entry.offset));
    Ok(covered.then_some(out))
}

/// The entries of one stream, whose `indx` chunk either holds them or lists the
/// chunks that do.
fn stream_index<R: Read + Seek>(
    source: &mut Source<R>,
    index: &[u8],
) -> VideoResult<Option<Vec<Entry>>> {
    const INDEX_OF_INDEXES: u8 = 0;

    let mut out = Vec::new();
    if index.get(3) != Some(&INDEX_OF_INDEXES) {
        return Ok(chunk_index(index, &mut out).map(|()| out));
    }
    let Some((count, body)) = u32_at(index, 4).zip(index.get(ODML_HEADER..)) else {
        return Ok(None);
    };
    // The parts are in file order. Requiring that bounds the work by the size
    // of the file, however many entries repeat one part.
    let mut end = 0;
    for entry in body.as_chunks::<16>().0.iter().take(count as usize) {
        let Some(offset) = u64_at(entry, 0).filter(|&offset| offset >= end) else {
            return Ok(None);
        };
        let Some(chunk) = source.chunk(offset, u64::MAX)? else {
            return Ok(None);
        };
        if chunk.end() > source.len() || !matches!(&chunk.id, [b'i', b'x', _, _]) {
            return Ok(None);
        }
        end = chunk.end();
        let part = source.read(chunk.body, chunk.size)?;
        if chunk_index(&part, &mut out).is_none() {
            return Ok(None);
        }
    }
    Ok(Some(out))
}

/// Add the entries of one index of chunks to `out`.
fn chunk_index(index: &[u8], out: &mut Vec<Entry>) -> Option<()> {
    const INDEX_OF_CHUNKS: u8 = 1;

    // An index of fields has a third value per entry, for the second field.
    let stride = 4 * usize::from(u16_at(index, 0)?);
    if *index.get(3)? != INDEX_OF_CHUNKS || stride < 8 {
        return None;
    }
    let count = u32_at(index, 4)? as usize;
    let base = u64_at(index, 12)?;
    for entry in index.get(ODML_HEADER..)?.chunks_exact(stride).take(count) {
        let size = u32_at(entry, 4)?;
        out.push(Entry {
            offset: base.checked_add(u32_at(entry, 0)?.into())?,
            size: size & !ODML_DELTA,
            is_sync: size & ODML_DELTA == 0,
        });
    }
    Some(())
}

/// The `idx1` index, or `None` when it is missing, does not match the file,
/// covers only a part of it, or was cut off itself.
fn idx1<R: Read + Seek>(
    source: &mut Source<R>,
    streams: &[Stream],
    layout: &Layout,
) -> VideoResult<Option<Vec<Vec<Entry>>>> {
    let (Some((body, size)), &[(movi, _)]) = (layout.idx1, layout.movies.as_slice()) else {
        return Ok(None);
    };
    if u64::from(size) > source.len() - body {
        return Ok(None);
    }
    let index = source.read(body, size)?;
    let mut entries = index
        .as_chunks::<IDX1_ENTRY>()
        .0
        .iter()
        .filter_map(|entry| {
            let id = *entry.first_chunk()?;
            let slot = slot(id, streams.len())?;
            let word = |at| u32_at(entry, at);
            Some((id, slot, word(4)?, word(8)?, word(12)?))
        });

    // Offsets count from the type of the list, or, in the files of some writers,
    // from the start of the file. The chunks themselves tell which.
    let (Some(first), last) = (entries.clone().next(), entries.clone().next_back()) else {
        return Ok(None);
    };
    let mut base = None;
    for candidate in [movi, 0] {
        let mut fits = true;
        for (id, _, _, offset, size) in [Some(first), last].into_iter().flatten() {
            let chunk = source.chunk(candidate + u64::from(offset), u64::MAX)?;
            fits &= chunk.is_some_and(|chunk| (chunk.id, chunk.size) == (id, size));
        }
        if fits {
            base = Some(candidate);
            break;
        }
    }
    let Some(base) = base else {
        return Ok(None);
    };

    let mut out = vec![Vec::new(); streams.len()];
    for (_, slot, flags, offset, size) in entries.by_ref() {
        out[slot].push(Entry {
            offset: base + u64::from(offset) + 8,
            size,
            is_sync: flags & IDX1_KEYFRAME != 0,
        });
    }
    Ok(Some(out))
}

/// Walk the chunks. This finds everything but the keyframe marks, which are in
/// the indexes only.
fn scan<R: Read + Seek>(
    source: &mut Source<R>,
    streams: &[Stream],
    layout: &Layout,
) -> VideoResult<Vec<Vec<Entry>>> {
    let mut out = vec![Vec::new(); streams.len()];
    for &(start, end) in &layout.movies {
        let mut position = start + 4;
        while let Some(chunk) = source.chunk(position, end)? {
            if chunk.id == *b"LIST" {
                // A `rec ` list groups chunks that are read together.
                position = chunk.body + 4;
                continue;
            }
            // What follows the last whole chunk is not chunks.
            if !chunk.id.iter().all(u8::is_ascii_graphic) || chunk.end() > end {
                break;
            }
            if let Some(slot) = slot(chunk.id, streams.len()) {
                out[slot].push(Entry {
                    offset: chunk.body,
                    size: chunk.size,
                    is_sync: false,
                });
            }
            position = chunk.next();
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_ids_name_their_stream() {
        assert_eq!(slot(*b"00dc", 2), Some(0));
        assert_eq!(slot(*b"01wb", 2), Some(1));
        assert_eq!(slot(*b"12db", 13), Some(12));
        assert_eq!(slot(*b"02dc", 2), None, "no such stream");
        assert_eq!(slot(*b"00pc", 2), None, "a palette change");
        assert_eq!(slot(*b"ix00", 2), None, "an index");
        assert_eq!(slot(*b"rec ", 2), None);
    }

    #[test]
    fn a_field_index_is_read_by_its_own_stride() {
        let mut index = vec![3, 0, 1, 1, 2, 0, 0, 0];
        index.extend_from_slice(b"00dc");
        index.extend_from_slice(&1_000u64.to_le_bytes());
        index.extend_from_slice(&[0; 4]);
        for word in [8, 50, 30, 100, ODML_DELTA | 60, 130, 999, 999, 999] {
            index.extend_from_slice(&u32::to_le_bytes(word));
        }
        let mut out = Vec::new();
        chunk_index(&index, &mut out).unwrap();
        let entry = |offset, size, is_sync| Entry {
            offset,
            size,
            is_sync,
        };
        // The third entry is not in use.
        assert_eq!(out, [entry(1_008, 50, true), entry(1_100, 60, false)]);

        assert_eq!(chunk_index(&index[..20], &mut out), None);
        index[0] = 1;
        assert_eq!(chunk_index(&index, &mut out), None);
    }
}
