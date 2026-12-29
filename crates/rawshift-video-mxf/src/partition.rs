//! Partitions: where the parts of a file are.

use std::io::{Read, Seek};

use rawshift_video_core::VideoResult;

use crate::header::Sets;
use crate::index::Segment;
use crate::klv::{Klv, Source, u32_at, u64_at};

/// The status in a partition key that says that its header metadata is final.
const CLOSED_AND_COMPLETE: u8 = 0x04;

/// The essence of one partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub body_sid: u32,
    /// How far into its essence container it starts.
    pub body_offset: u64,
    /// Where in the file it starts and ends.
    pub start: u64,
    pub end: u64,
}

/// What the partitions of a file hold.
#[derive(Default)]
pub struct Parts {
    /// The header metadata, from the best copy to the worst.
    pub metadata: Vec<Sets>,
    pub spans: Vec<Span>,
    pub index: Vec<Segment>,
}

/// A partition pack.
#[derive(Debug, Clone, Copy)]
struct Pack {
    klv: Klv,
    previous: u64,
    footer: u64,
    body_offset: u64,
    body_sid: u32,
}

impl Pack {
    fn read<R: Read + Seek>(source: &mut Source<R>, offset: u64) -> VideoResult<Option<Self>> {
        /// How much of the value has a fixed place.
        const FIXED: u64 = 64;

        let Some(klv) = source.klv(offset, u64::MAX)? else {
            return Ok(None);
        };
        if !klv.is_partition() || klv.len() < FIXED || klv.end > source.len() {
            return Ok(None);
        }
        let data = source.read(klv.value, klv.value + FIXED)?;
        let long = |at| u64_at(&data, at).unwrap_or(0);
        Ok(Some(Self {
            klv,
            previous: long(16),
            footer: long(24),
            body_offset: long(52),
            body_sid: u32_at(&data, 60).unwrap_or(0),
        }))
    }
}

/// Read every partition. Empty for a file that does not start with one.
pub fn read<R: Read + Seek>(source: &mut Source<R>) -> VideoResult<Parts> {
    let mut out = Parts::default();
    let Some(header) = Pack::read(source, 0)? else {
        return Ok(out);
    };
    // With where the last one ends.
    let (packs, end_of_last) = if let Some(found) = random_index(source)? {
        found
    } else if let Some(packs) = chain(source, header)? {
        (packs, source.len())
    } else {
        walk(source, header)?
    };

    let last = packs.len() - 1;
    for (at, pack) in packs.iter().enumerate() {
        let end = packs.get(at + 1).map_or(end_of_last, |next| next.klv.start);
        // The metadata of a body partition is one more copy.
        let mut sets = [0, last].contains(&at).then(Sets::default);
        out.partition(source, pack, end, sets.as_mut())?;
        if let Some(sets) = sets {
            out.metadata.push(sets);
        }
    }
    // A recorder that could not go back and finish the header writes the final
    // metadata at the end.
    if header.klv.key[14] != CLOSED_AND_COMPLETE {
        out.metadata.reverse();
    }
    Ok(out)
}

impl Parts {
    /// Read one partition up to its essence.
    fn partition<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        pack: &Pack,
        end: u64,
        mut sets: Option<&mut Sets>,
    ) -> VideoResult<()> {
        let mut position = pack.klv.end;
        while let Some(klv) = source.klv(position, end)? {
            if klv.is_partition() || klv.is_random_index() {
                break;
            }
            if klv.is_essence() {
                if pack.body_sid != 0 {
                    self.spans.push(Span {
                        body_sid: pack.body_sid,
                        body_offset: pack.body_offset,
                        start: klv.start,
                        end,
                    });
                }
                break;
            }
            // Cut off, or not an item at all.
            if klv.end > end {
                break;
            }
            if klv.is_index() {
                let data = source.read(klv.value, klv.end)?;
                self.index.push(Segment::read(&data));
            } else if let Some(sets) = sets.as_deref_mut()
                && let Some(kind) = klv.set_kind()
            {
                sets.push(kind, &source.read(klv.value, klv.end)?);
            }
            position = klv.end;
        }
        Ok(())
    }
}

/// The partitions that the random index pack at the end lists, and where that pack starts.
fn random_index<R: Read + Seek>(source: &mut Source<R>) -> VideoResult<Option<(Vec<Pack>, u64)>> {
    /// A key, a length, and the length of the whole pack.
    const SHORTEST: u64 = 16 + 1 + 4;
    const ENTRY: usize = 12;

    let len = source.len();
    let Some(at) = len.checked_sub(4) else {
        return Ok(None);
    };
    let size = u64::from(u32_at(&source.read(at, len)?, 0).unwrap_or(0));
    let Some(start) = len.checked_sub(size).filter(|_| size >= SHORTEST) else {
        return Ok(None);
    };
    let Some(klv) = source.klv(start, len)? else {
        return Ok(None);
    };
    if !klv.is_random_index() || klv.end != len {
        return Ok(None);
    }
    let data = source.read(klv.value, at.max(klv.value))?;
    let mut packs: Vec<Pack> = Vec::new();
    for entry in data.as_chunks::<ENTRY>().0 {
        let offset = u64_at(entry, 4).unwrap_or(0);
        // In order, so that no partition is read twice.
        let in_order = match packs.last() {
            Some(last) => offset > last.klv.start,
            None => offset == 0,
        };
        match Pack::read(source, offset)? {
            Some(pack) if in_order => packs.push(pack),
            _ => return Ok(None),
        }
    }
    Ok((!packs.is_empty()).then_some((packs, start)))
}

/// The partitions from the footer back, each of which names the one before.
fn chain<R: Read + Seek>(source: &mut Source<R>, header: Pack) -> VideoResult<Option<Vec<Pack>>> {
    let mut packs = Vec::new();
    let mut offset = header.footer;
    while offset != 0 {
        let Some(pack) = Pack::read(source, offset)? else {
            return Ok(None);
        };
        if pack.previous >= offset {
            return Ok(None);
        }
        packs.push(pack);
        offset = pack.previous;
    }
    if packs.is_empty() {
        return Ok(None);
    }
    packs.push(header);
    packs.reverse();
    Ok(Some(packs))
}

/// The partitions of a file that was never finished, found by reading over every
/// item in it, and where the last one ends.
///
/// That is at a random index pack, which can have other bytes behind it. With essence or one
/// more partition behind it, the pack ends nothing.
fn walk<R: Read + Seek>(source: &mut Source<R>, header: Pack) -> VideoResult<(Vec<Pack>, u64)> {
    let mut packs = vec![header];
    let mut end = None;
    let mut position = header.klv.end;
    while let Some(klv) = source.klv(position, u64::MAX)? {
        if klv.is_partition()
            && let Some(pack) = Pack::read(source, klv.start)?
        {
            packs.push(pack);
            end = None;
        } else if klv.is_essence() {
            end = None;
        } else if klv.is_random_index() {
            end = end.or(Some(klv.start));
        }
        position = klv.end;
    }
    Ok((packs, end.unwrap_or(source.len())))
}
