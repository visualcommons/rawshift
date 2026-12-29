//! Index tables: where each edit unit is, and in what order they are shown.

use crate::klv::{INDEX_ENTRIES, batch, local_set, u32_at, u64_at};

/// The bits of an entry's flags that hold the type of its picture. They are
/// zero for a picture that needs no other.
const PICTURE_TYPE: u8 = 0x30;

/// One edit unit. The offset to its display position is of the unit shown at
/// this place, and the rest of the one stored here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Entry {
    temporal: i8,
    flags: u8,
    offset: u64,
}

/// One segment, as the file has it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub index_sid: u32,
    pub body_sid: u32,
    /// Edit units per second, as a fraction.
    pub rate: Option<(u32, u32)>,
    start: u64,
    duration: u64,
    /// The size of every edit unit, or 0 when they differ and have entries.
    unit_size: u32,
    entries: Vec<Entry>,
    /// How many entries the file says there are, which can be more than it has.
    declared: u32,
}

impl Segment {
    /// Read the local set of a segment.
    pub fn read(data: &[u8]) -> Self {
        let mut out = Self {
            index_sid: 0,
            body_sid: 0,
            rate: None,
            start: 0,
            duration: 0,
            unit_size: 0,
            entries: Vec::new(),
            declared: 0,
        };
        for (tag, value) in local_set(data) {
            let long = || u64_at(value, 0).unwrap_or(0);
            let word = || u32_at(value, 0).unwrap_or(0);
            match tag {
                0x3f05 => out.unit_size = word(),
                0x3f06 => out.index_sid = word(),
                0x3f07 => out.body_sid = word(),
                INDEX_ENTRIES => {
                    out.declared = word();
                    out.entries = batch(value)
                        .filter_map(|entry| {
                            Some(Entry {
                                temporal: *entry.first()? as i8,
                                flags: *entry.get(2)?,
                                offset: u64_at(entry, 3)?,
                            })
                        })
                        .collect();
                }
                0x3f0b => out.rate = u32_at(value, 0).zip(u32_at(value, 4)),
                0x3f0c => out.start = long(),
                0x3f0d => out.duration = long(),
                _ => {}
            }
        }
        // Avid adds an entry for the end, and may write two per frame.
        let duration = usize::try_from(out.duration).unwrap_or(usize::MAX);
        if duration > 0 {
            // Damage can change the number that is declared, and the number that is there.
            let doubled = out.duration.saturating_mul(2).saturating_add(1);
            if [out.declared.into(), out.entries.len() as u64].contains(&doubled) {
                let mut at = 0;
                out.entries.retain_mut(|entry| {
                    at += 1;
                    entry.temporal /= 2;
                    at % 2 == 1
                });
            }
            out.entries.truncate(duration);
        }
        out
    }

    /// The number of edit units from the first of the container to the end of this segment, as
    /// the file states it. 0 for units of one size, which need no entries.
    fn promised(&self) -> u64 {
        // Writers put -1 for what they do not know.
        let known = |value: &u64| i64::try_from(*value).is_ok();
        if self.unit_size != 0 || !known(&self.start) {
            return 0;
        }
        let duration = Some(self.duration).filter(|value| *value != 0 && known(value));
        let count = duration.unwrap_or(self.declared.into());
        if count == 0 { 0 } else { self.start + count }
    }
}

/// The index of one essence container.
#[derive(Debug, Default)]
pub struct IndexTable {
    /// The entries from the first edit unit on, without a gap.
    entries: Vec<Entry>,
    /// The size of every edit unit, when there are no entries.
    unit_size: Option<u32>,
    /// The display position of each stored unit, when any differs.
    display: Vec<Option<i64>>,
    /// How far a unit can be stored after its display position.
    lag: i64,
    /// Whether the order of display is known.
    ordered: bool,
    /// How many edit units the segments say there are.
    promised: u64,
}

impl IndexTable {
    /// Join the segments of one container. Files repeat them, and spread them
    /// over partitions.
    pub fn new(mut segments: Vec<Segment>) -> Self {
        segments.sort_by_key(|segment| segment.start);
        let mut out = Self::default();
        for segment in segments {
            out.promised = out.promised.max(segment.promised());
            let next = out.entries.len() as u64;
            if segment.entries.is_empty() {
                if segment.unit_size != 0 && out.entries.is_empty() {
                    out.unit_size.get_or_insert(segment.unit_size);
                }
            } else if segment.start <= next {
                // A repeat adds nothing, and a longer one adds its tail.
                let known = (next - segment.start) as usize;
                out.entries.extend(segment.entries.iter().skip(known));
            }
        }
        if !out.entries.is_empty() {
            out.unit_size = None;
            out.order();
        }
        out
    }

    /// Work out when each stored unit is shown.
    fn order(&mut self) {
        // Pictures that lie between others are never stored in display order.
        // With no offsets to say so, the order is unknown.
        let moved = self.entries.iter().any(|entry| entry.temporal != 0);
        let between = |entry: &Entry| entry.flags & PICTURE_TYPE == PICTURE_TYPE;
        self.ordered = moved || !self.entries.iter().any(between);
        if !moved {
            return;
        }
        self.display = vec![None; self.entries.len()];
        for (shown, entry) in (0i64..).zip(&self.entries) {
            let stored = usize::try_from(shown + i64::from(entry.temporal));
            if let Some(slot) = stored.ok().and_then(|at| self.display.get_mut(at)) {
                *slot = Some(shown);
                self.lag = self.lag.max(entry.temporal.into());
            }
        }
    }

    /// Whether there is nothing in this index.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.unit_size.is_none()
    }

    /// Whether every unit has a size and a picture type of its own.
    pub fn has_entries(&self) -> bool {
        !self.entries.is_empty()
    }

    /// Whether the index says of any picture that it is shown in another place than it is
    /// stored in. If not, some writers just do not tell.
    pub fn states_order(&self) -> bool {
        !self.display.is_empty()
    }

    /// The stored units that decoding may be able to start on and that are shown at `time` or
    /// before, the last one first. `bytes` is the size of the container. Where the order of
    /// display is not known, a unit counts from its place in the order of storage, which is
    /// never after the one it is shown in.
    pub fn starts_back_from(&self, time: i64, bytes: u64) -> impl Iterator<Item = u64> + '_ {
        let count = match self.unit_size {
            Some(size) => bytes.div_ceil(size.max(1).into()),
            None => self.entries.len() as u64,
        };
        let last = if self.states_order() {
            count
        } else {
            count.min(u64::try_from(time).map_or(0, |time| time.saturating_add(1)))
        };
        (0..last).rev().filter(move |&at| {
            self.is_sync(at) == Some(true)
                && (!self.states_order() || self.display_time(at).is_some_and(|at| at <= time))
        })
    }

    /// The number of edit units, when the index states it.
    pub fn len(&self) -> Option<u64> {
        self.has_entries().then_some(self.entries.len() as u64)
    }

    /// The number of edit units that there have to be, by the index alone. It is more than
    /// [`Self::len`] when entries are missing or this number is wrong, and 0 when all units have
    /// one size, which says nothing about it.
    pub fn promised(&self) -> u64 {
        match self.unit_size {
            Some(_) => 0,
            None => self.promised.max(self.entries.len() as u64),
        }
    }

    /// Where the stored unit `at` starts, in bytes from the start of its
    /// container.
    pub fn offset(&self, at: u64) -> Option<u64> {
        match self.unit_size {
            Some(size) => at.checked_mul(size.into()),
            None => self.entry(at).map(|entry| entry.offset),
        }
    }

    fn entry(&self, at: u64) -> Option<&Entry> {
        self.entries.get(usize::try_from(at).ok()?)
    }

    /// When the stored unit `at` is shown, in edit units.
    pub fn display_time(&self, at: u64) -> Option<i64> {
        if self.display.is_empty() {
            return (self.unit_size.is_some() || (self.ordered && self.entry(at).is_some()))
                .then_some(i64::try_from(at).ok()?);
        }
        *self.display.get(usize::try_from(at).ok()?)?
    }

    /// When the stored unit `at` is decoded, which is never after it is shown.
    pub fn decode_time(&self, at: u64) -> i64 {
        i64::try_from(at)
            .unwrap_or(i64::MAX)
            .saturating_sub(self.lag)
    }

    /// Whether decoding can start on the stored unit `at`. `None` when the index
    /// does not say.
    pub fn is_sync(&self, at: u64) -> Option<bool> {
        if self.unit_size.is_some() {
            // Pictures that depend on each other do not come in one size.
            return Some(true);
        }
        self.entry(at).map(|entry| entry.flags & PICTURE_TYPE == 0)
    }

    /// The last stored unit that decoding can start on and that is shown at
    /// `time` or before, or the first unit when there is none.
    pub fn sync_at_or_before(&self, time: i64) -> u64 {
        (0..self.entries.len() as u64)
            .rev()
            .find(|&at| {
                self.is_sync(at) == Some(true)
                    && self.display_time(at).unwrap_or(self.decode_time(at)) <= time
            })
            .unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const I: u8 = 0x00;
    const P: u8 = 0x20;
    const B: u8 = 0x30;

    /// A segment at `start` with `(temporal offset, flags)` per unit. Each unit
    /// is 100 bytes.
    fn segment(start: u64, duration: u64, units: &[(i8, u8)]) -> Segment {
        let mut entries = vec![0, 0, 0, units.len() as u8, 0, 0, 0, 11];
        for (at, &(temporal, flags)) in (start..).zip(units) {
            entries.extend([temporal as u8, 0, flags]);
            entries.extend((at * 100).to_be_bytes());
        }
        let mut data = Vec::new();
        let mut item = |tag: u16, value: &[u8]| {
            data.extend(tag.to_be_bytes());
            data.extend((value.len() as u16).to_be_bytes());
            data.extend(value);
        };
        item(0x3f07, &[0, 0, 0, 1]);
        item(0x3f0b, &[0, 0, 0, 25, 0, 0, 0, 1]);
        item(0x3f0c, &start.to_be_bytes());
        item(0x3f0d, &duration.to_be_bytes());
        if !units.is_empty() {
            item(0x3f0a, &entries);
        }
        Segment::read(&data)
    }

    /// I P B B P B B, stored in decode order.
    const REORDERED: [(i8, u8); 7] = [(0, I), (1, P), (1, B), (-2, B), (1, P), (1, B), (-2, B)];

    #[test]
    fn temporal_offsets_give_display_and_decode_times() {
        let table = IndexTable::new(vec![segment(0, 7, &REORDERED)]);
        let times: Vec<_> = (0..7)
            .map(|at| (table.display_time(at).unwrap(), table.decode_time(at)))
            .collect();
        assert_eq!(
            times,
            [(0, -1), (3, 0), (1, 1), (2, 2), (6, 3), (4, 4), (5, 5)]
        );
        assert_eq!(table.display_time(7), None);
    }

    #[test]
    fn segments_join_and_repeats_are_dropped() {
        let first = segment(0, 2, &[(0, I), (0, P)]);
        let second = segment(2, 2, &[(0, I), (0, P)]);
        let table = IndexTable::new(vec![second.clone(), first.clone(), second, first]);
        assert_eq!(table.len(), Some(4));
        assert_eq!(table.offset(3), Some(300));
        assert_eq!(table.offset(4), None);
        let sync: Vec<_> = (0..5).map(|at| table.is_sync(at)).collect();
        let expected = [Some(true), Some(false), Some(true), Some(false), None];
        assert_eq!(sync, expected);
        assert_eq!(
            [-1, 1, 2, 9].map(|time| table.sync_at_or_before(time)),
            [0, 0, 2, 2]
        );
    }

    #[test]
    fn what_follows_a_gap_is_left_out() {
        let table = IndexTable::new(vec![segment(0, 1, &[(0, I)]), segment(5, 1, &[(0, I)])]);
        assert_eq!(table.len(), Some(1));
    }

    #[test]
    fn units_of_one_size_need_no_entries() {
        let mut constant = segment(0, 0, &[]);
        constant.unit_size = 250;
        let table = IndexTable::new(vec![constant]);
        assert!(!table.is_empty() && !table.has_entries());
        assert_eq!(table.offset(4), Some(1_000));
        assert_eq!((table.display_time(4), table.len()), (Some(4), None));
        assert_eq!(table.is_sync(4), Some(true));
    }

    #[test]
    fn a_reordered_stream_without_offsets_has_no_display_times() {
        let table = IndexTable::new(vec![segment(0, 3, &[(0, I), (0, P), (0, B)])]);
        assert_eq!(table.display_time(1), None);
        assert_eq!(table.sync_at_or_before(2), 0);
    }

    #[test]
    fn two_entries_per_frame_and_an_end_mark_are_read_as_one() {
        let fields = [(0, I), (0, I), (2, P), (2, P), (0, I)];
        let segment = segment(0, 2, &fields);
        assert_eq!(segment.entries.len(), 2);
        assert_eq!(segment.entries[1].offset, 200);
        assert_eq!(segment.entries[1].temporal, 1);
    }

    /// The local set of a segment whose tag for the entries states only `kept` of them.
    fn damaged(start: i64, duration: i64, declared: u32, kept: usize) -> Segment {
        let mut data = Vec::new();
        for (tag, value) in [(0x3f0c_u16, start), (0x3f0d, duration)] {
            data.extend(tag.to_be_bytes());
            data.extend([0, 8]);
            data.extend(value.to_be_bytes());
        }
        data.extend(INDEX_ENTRIES.to_be_bytes());
        data.extend((8 + kept as u16 * 11).to_be_bytes());
        data.extend(declared.to_be_bytes());
        data.extend(11u32.to_be_bytes());
        for at in 0..u64::from(declared) {
            data.extend([0, 0, 0]);
            data.extend((at * 100).to_be_bytes());
        }
        Segment::read(&data)
    }

    #[test]
    fn a_table_knows_how_many_units_it_should_have() {
        let state = |segments| {
            let table = IndexTable::new(segments);
            (table.len(), table.promised())
        };
        assert_eq!(state(vec![damaged(0, 5, 5, 5)]), (Some(5), 5));
        assert_eq!(state(vec![damaged(0, 5, 5, 2)]), (Some(2), 5));
        assert_eq!(state(vec![damaged(0, 5, 5, 0)]), (None, 5));
        // Without a duration, the entries say it. -1 stands for none.
        assert_eq!(state(vec![damaged(0, 0, 6, 2)]), (Some(2), 6));
        assert_eq!(state(vec![damaged(0, -1, 6, 2)]), (Some(2), 6));
        assert_eq!(state(vec![damaged(-1, 5, 5, 5)]), (None, 0));
        // An undamaged copy makes up for it, and one after a gap does not.
        let copy = vec![damaged(0, 5, 5, 2), damaged(0, 5, 5, 5)];
        assert_eq!(state(copy), (Some(5), 5));
        let gap = vec![damaged(0, 5, 5, 2), damaged(5, 5, 5, 5)];
        assert_eq!(state(gap), (Some(2), 10));
        // Units of one size have no entries to miss.
        let mut constant = segment(0, 9, &[]);
        constant.unit_size = 250;
        assert_eq!(state(vec![constant]), (None, 0));
    }

    #[test]
    fn two_entries_per_frame_are_known_by_the_number_that_is_declared_or_there() {
        // 4 frames in 9 entries, of which 5 are left: frames 0, 1, and 2.
        let segment = damaged(0, 4, 9, 5);
        let offsets: Vec<_> = segment.entries.iter().map(|entry| entry.offset).collect();
        assert_eq!(offsets, [0, 200, 400]);
        assert_eq!(segment.promised(), 4);
        // 2 frames in 5 entries, whose number is given as 6.
        assert_eq!(damaged(0, 2, 6, 5).entries[1].offset, 200);
        // Neither number is the two each, and one, of 2 frames.
        assert_eq!(damaged(0, 2, 6, 4).entries[1].offset, 100);
    }
}
