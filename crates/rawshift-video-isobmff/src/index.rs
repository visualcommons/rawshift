//! The sample index: turning a track's sample tables into a flat, ordered list
//! of samples with byte ranges and timestamps.
//!
//! ISOBMFF does not store a sample table. It stores five or six *compressed*
//! tables — sizes, chunk offsets, samples-per-chunk runs, decode-time runs,
//! composition offsets, and sync sample numbers — that have to be walked
//! together to recover where each sample lives and when it is shown. That
//! reconstruction is what this module does, and it is the part `mp4-atom`
//! deliberately leaves to its caller.
//!
//! Every table is attacker-controlled, so the walk is total: an inconsistent
//! table truncates the index rather than panicking or producing a byte range
//! that points outside the file.
//!
//! A fragmented file states most samples in the `moof` atoms that follow the
//! `moov`. [`index_fragment`] appends those to the index the tables gave.
//!
//! Uncompressed audio states one sample per audio frame, 48 000 or so a second.
//! Those are indexed in groups, so the index stays small next to the media.

use std::collections::HashMap;
use std::iter::{from_fn, repeat, repeat_n};

use mp4_atom::{
    Atom, DecodeMaybe, Edts, FourCC, Header, Stbl, StszSamples, Stts, Tfdt, Tfhd, Traf, Trex, Trun,
};
use rawshift_core::metadata::URational;

/// The most audio frames in one group: 85 ms at 48 kHz.
const GROUP_FRAMES: usize = 4096;
/// The most bytes in one group, unless a single audio frame is larger.
const GROUP_BYTES: usize = 1 << 20;

/// One sample, or one group of adjacent audio frames: where it is, when it
/// decodes, and when it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Byte offset from the start of the file.
    pub offset: u64,
    /// Size in bytes.
    pub size: u32,
    /// Decode timestamp, in the track's timescale.
    pub dts: i64,
    /// Presentation timestamp, in the track's timescale.
    ///
    /// Equal to `dts` unless a `ctts` composition offset applies, which is how
    /// reordered streams say a picture is decoded before it is shown.
    pub pts: i64,
    /// How long the sample occupies, in the track's timescale.
    pub duration: u64,
    /// Whether the container marks this as a sync sample.
    ///
    /// Advisory only: rawshift derives random access from the bitstream, which
    /// is authoritative. Kept because it names the candidates of a seek.
    pub is_sync: bool,
}

/// A track's samples, in decode order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SampleIndex {
    samples: Vec<Sample>,
    /// When the sample after the last one decodes, unless a fragment says.
    end: i64,
    /// What the timestamps have subtracted from them.
    shift: i64,
    /// The timescale of an audio track, whose short samples form groups.
    audio_timescale: Option<u32>,
    pace: Pace,
}

/// What the average frame rate is computed from, summed up while the samples are read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Pace {
    /// How many samples last any time.
    timed: u64,
    /// How long they last together.
    ticks: u64,
    /// The duration of the last sample.
    last: u32,
}

impl Pace {
    fn add(&mut self, duration: u32) {
        self.timed += u64::from(duration != 0);
        self.ticks = self.ticks.saturating_add(duration.into());
        self.last = duration;
    }
}

impl SampleIndex {
    /// Reconstruct the index from a track's sample tables.
    ///
    /// `audio_timescale` is the timescale of an audio track, and `None` for any
    /// other track. In an audio track, neighbouring samples of one size that
    /// each last less than a millisecond become one entry. No audio codec
    /// has packets that short, so such a sample is one frame of uncompressed
    /// audio, and any number of those are as good a packet as one.
    ///
    /// `shift` is subtracted from every timestamp; see [`presentation_shift`].
    ///
    /// `file_len` and `budget` bound the tables against reality, because a few
    /// bytes of table can claim billions of samples. No track holds more
    /// samples of a stated size than fit in the file. `budget` is the number of
    /// samples left to all tracks together, and the caller starts it at the
    /// file length: a sample occupies at least one byte. Each track takes what
    /// it walks, so memory and time follow the file size and not the number of
    /// tracks.
    ///
    /// Never fails: a malformed or inconsistent table stops the walk and
    /// yields the samples recovered so far, because a partly-readable track is
    /// more useful than none and the caller cannot act on a parse error here
    /// anyway.
    #[must_use]
    pub fn build(
        stbl: &Stbl,
        audio_timescale: Option<u32>,
        shift: i64,
        file_len: u64,
        budget: &mut u64,
    ) -> Self {
        let mut index = Self {
            samples: Vec::new(),
            end: 0i64.saturating_sub(shift),
            shift,
            audio_timescale,
            pace: Pace::default(),
        };
        let chunk_offsets: Vec<u64> = match (&stbl.stco, &stbl.co64) {
            // co64 wins when both are present: a file large enough to need
            // 64-bit offsets has a stco that cannot address it.
            (_, Some(co64)) => co64.entries.clone(),
            (Some(stco), None) => stco.entries.iter().map(|&o| u64::from(o)).collect(),
            (None, None) => return index,
        };

        // stss lists the sync samples by 1-based number. Its *absence* means
        // every sample is a sync sample — the convention for all-intra tracks —
        // which is the opposite of treating an absent table as "none".
        let sync: Option<std::collections::HashSet<u32>> = stbl
            .stss
            .as_ref()
            .map(|stss| stss.entries.iter().copied().collect());

        let claimed = match &stbl.stsz.samples {
            StszSamples::Identical { count, size } => {
                u64::from(*count).min(file_len / u64::from((*size).max(1)))
            }
            StszSamples::Different { sizes } => sizes.len() as u64,
        };
        let count = claimed.min(*budget) as usize;

        // A track whose stts covers fewer samples than stsz claims is
        // malformed. The samples left over keep the last timestamp and take no
        // time, rather than being dropped: their bytes are still readable.
        let mut durations = Durations::new(&stbl.stts);
        let mut composition = stbl
            .ctts
            .iter()
            .flat_map(|ctts| &ctts.entries)
            .flat_map(|run| repeat_n(run.sample_offset, run.sample_count as usize))
            .chain(repeat(0));

        // Composition offsets and sync marks belong to single samples, and
        // uncompressed audio has neither.
        let audio_timescale =
            audio_timescale.filter(|_| stbl.ctts.is_none() && stbl.stss.is_none());
        let mut is_frame = false;

        let mut number = 0usize;
        let mut dts = 0i64;

        // `stsc` stores runs: an entry applies from its `first_chunk` until the
        // next entry's. Within a chunk, samples are laid out back to back from
        // the chunk's offset.
        let runs = &stbl.stsc.entries;
        'walk: for (i, run) in runs.iter().enumerate() {
            // Chunk numbers are 1-based and increase from run to run. Going
            // back would also let a small table visit every chunk once per
            // entry.
            let first = run.first_chunk as usize;
            let end = runs.get(i + 1).map_or(chunk_offsets.len() + 1, |next| {
                (next.first_chunk as usize).min(chunk_offsets.len() + 1)
            });
            if first == 0 || end <= first {
                break;
            }

            for &chunk in &chunk_offsets[first - 1..end - 1] {
                let mut offset = chunk;
                let mut left = run.samples_per_chunk as usize;
                while left > 0 {
                    if number == count {
                        break 'walk;
                    }
                    let size = match &stbl.stsz.samples {
                        StszSamples::Identical { size, .. } => *size,
                        StszSamples::Different { sizes } => sizes[number],
                    };
                    let (delta, same_delta) = durations.current();
                    index.pace.add(delta);
                    // Samples that `stts` does not cover have no duration to
                    // judge by, so they are what the ones before them were.
                    if delta != 0 {
                        is_frame = audio_timescale
                            .is_some_and(|scale| u64::from(delta) * 1_000 < u64::from(scale));
                    }

                    let group = if is_frame {
                        let most = (GROUP_BYTES / (size as usize).max(1))
                            .clamp(1, GROUP_FRAMES)
                            .min(left)
                            .min(count - number)
                            .min(same_delta);
                        match &stbl.stsz.samples {
                            StszSamples::Identical { .. } => most,
                            StszSamples::Different { sizes } => sizes[number..number + most]
                                .iter()
                                .take_while(|&&s| s == size)
                                .count(),
                        }
                    } else {
                        1
                    };

                    // A sample that runs past the end of the file is not
                    // readable, so indexing it would only produce a failing
                    // read later.
                    let readable =
                        file_len
                            .checked_sub(offset)
                            .map_or(0, |rest| match u64::from(size) {
                                0 => group as u64,
                                size => (rest / size).min(group as u64),
                            });
                    let shown = dts.saturating_add(composition.next().unwrap_or(0));
                    if readable > 0 {
                        index.samples.push(Sample {
                            offset,
                            // More than one is at most GROUP_BYTES together.
                            size: size * readable as u32,
                            dts: dts.saturating_sub(shift),
                            pts: shown.saturating_sub(shift),
                            duration: u64::from(delta) * readable,
                            is_sync: sync
                                .as_ref()
                                .is_none_or(|set| set.contains(&(number as u32 + 1))),
                        });
                    }

                    offset = offset.saturating_add(u64::from(size) * group as u64);
                    dts = dts.saturating_add(i64::from(delta) * group as i64);
                    number += group;
                    left -= group;
                    durations.advance(group);
                }
            }
        }

        *budget -= number as u64;
        index.end = dts.saturating_sub(shift);
        index
    }

    /// Append the samples of one `trun`, given the body of that atom.
    ///
    /// `base` is what the run's own data offset counts from, and `follow` is
    /// where the data of the run before it ended, which is where a run without
    /// an offset starts. Either is `None` when it is not known.
    ///
    /// Returns where the data of this run ends. `None` means that the run was
    /// cut short, by its table, the file, the budget, or a sample whose size
    /// nothing states. The samples before that point are kept.
    ///
    /// `mp4-atom` can parse this atom too, but it expands a run of 16 bytes to
    /// 4096 entries in memory, and rejects a longer run that states no
    /// per-sample values, which is how constant-size audio is stored.
    fn push_run(
        &mut self,
        mut run: &[u8],
        base: Option<u64>,
        follow: Option<u64>,
        defaults: &SampleDefaults,
        file_len: u64,
        budget: &mut u64,
    ) -> Option<u64> {
        let present = take_u32(&mut run)?;
        let count = take_u32(&mut run)?;
        let mut offset = if present & RUN_DATA_OFFSET != 0 {
            base?.checked_add_signed(i64::from(take_u32(&mut run)?.cast_signed()))?
        } else {
            follow?
        };
        let mut first_flags = if present & RUN_FIRST_FLAGS != 0 {
            Some(take_u32(&mut run)?)
        } else {
            None
        };
        // As in `build`: composition offsets belong to single samples.
        let audio_timescale = self
            .audio_timescale
            .filter(|_| present & RUN_COMPOSITION == 0);
        // How many audio frames the last entry groups, or 0 when it is not one
        // of this run's groups.
        let mut frames = 0;

        for _ in 0..count {
            *budget = budget.checked_sub(1)?;
            let mut value = |field, default| {
                if present & field != 0 {
                    take_u32(&mut run)
                } else {
                    default
                }
            };
            let duration = value(RUN_DURATION, Some(defaults.duration))?;
            let size = value(RUN_SIZE, defaults.size)?;
            let flags = value(RUN_FLAGS, Some(defaults.flags))?;
            let composition = value(RUN_COMPOSITION, Some(0))?.cast_signed();

            let next = offset.checked_add(u64::from(size))?;
            if next > file_len {
                return None;
            }

            let is_sync = is_sync(first_flags.take().unwrap_or(flags));
            let is_frame = is_sync
                && duration != 0
                && audio_timescale
                    .is_some_and(|scale| u64::from(duration) * 1_000 < u64::from(scale));
            let most = (GROUP_BYTES / (size as usize).max(1)).clamp(1, GROUP_FRAMES) as u64;
            match self.samples.last_mut() {
                Some(group)
                    if is_frame
                        && (1..most).contains(&frames)
                        && u64::from(group.size) == u64::from(size) * frames
                        && group.duration == u64::from(duration) * frames =>
                {
                    // `most` keeps this within GROUP_BYTES.
                    group.size += size;
                    group.duration += u64::from(duration);
                    frames += 1;
                }
                _ => {
                    self.samples.push(Sample {
                        offset,
                        size,
                        dts: self.end,
                        pts: self.end.saturating_add(i64::from(composition)),
                        duration: u64::from(duration),
                        is_sync,
                    });
                    frames = u64::from(is_frame);
                }
            }

            offset = next;
            self.pace.add(duration);
            self.end = self.end.saturating_add(i64::from(duration));
        }
        Some(offset)
    }

    /// How long the samples last together, in the track's timescale.
    #[must_use]
    pub fn duration(&self) -> u64 {
        self.samples.iter().map(|s| s.duration).sum()
    }

    /// The average number of samples per second of a video track, whose timestamps
    /// count `time_base`. `None` when no sample lasts any time.
    ///
    /// The last sample does not count, unless it is the only one. No frame follows it, so
    /// writers give it whatever duration makes the track end where they want. Nor does a
    /// sample that lasts no time, such as one that `stts` leaves out. So a constant rate
    /// comes out exactly.
    #[must_use]
    pub fn frame_rate(&self, time_base: URational) -> Option<URational> {
        let Pace {
            mut timed,
            mut ticks,
            last,
        } = self.pace;
        if timed > 1 && last != 0 {
            timed -= 1;
            ticks -= u64::from(last);
        }
        reduced(
            u128::from(timed) * u128::from(time_base.denominator),
            u128::from(ticks) * u128::from(time_base.numerator),
        )
    }

    /// The samples, in decode order.
    #[must_use]
    pub fn samples(&self) -> &[Sample] {
        &self.samples
    }

    /// Mark every sample as a sync sample, for a codec whose frames all stand alone,
    /// whatever the file says.
    pub fn mark_all_sync(&mut self) {
        for sample in &mut self.samples {
            sample.is_sync = true;
        }
    }

    /// The indices of the sync samples at or before `timestamp` in presentation
    /// order, the last one first.
    ///
    /// These are where a seek can land: decoding can only resume at a random
    /// access point, so a request between two of them lands on the earlier
    /// one and the caller decodes forward.
    pub fn sync_samples_back_from(&self, timestamp: i64) -> impl Iterator<Item = usize> + '_ {
        let samples = self.samples.iter().enumerate().rev();
        samples
            .filter(move |(_, s)| s.is_sync && s.pts <= timestamp)
            .map(|(i, _)| i)
    }
}

/// A fraction in lowest terms, rounded where those do not fit. `None` when either part is
/// or rounds to zero.
fn reduced(numerator: u128, denominator: u128) -> Option<URational> {
    let (mut a, mut b) = (numerator, denominator);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let (mut numerator, mut denominator) = (numerator.checked_div(a)?, denominator.checked_div(a)?);
    let excess = (u128::BITS - (numerator | denominator).leading_zeros()).saturating_sub(u32::BITS);
    numerator >>= excess;
    denominator >>= excess;
    (numerator != 0 && denominator != 0)
        .then(|| URational::new(numerator as u32, denominator as u32))
}

/// The `trun` flags that say which values the run states.
const RUN_DATA_OFFSET: u32 = 0x1;
const RUN_FIRST_FLAGS: u32 = 0x4;
const RUN_DURATION: u32 = 0x100;
const RUN_SIZE: u32 = 0x200;
const RUN_FLAGS: u32 = 0x400;
const RUN_COMPOSITION: u32 = 0x800;

/// Whether the flags of a fragment's sample mark it as a sync sample.
///
/// Some writers leave the non-sync bit clear and state only that the sample
/// depends on others, which a sync sample cannot.
fn is_sync(flags: u32) -> bool {
    let is_non_sync = flags & 0x1_0000 != 0;
    let depends_on = (flags >> 24) & 3;
    !is_non_sync && depends_on != 1
}

/// What a sample has where its run does not say.
struct SampleDefaults {
    duration: u32,
    /// `None` when the file does not say. Taking that for 0 would misplace the
    /// data that follows.
    size: Option<u32>,
    flags: u32,
}

/// Append the samples of one movie fragment to the tracks they belong to.
///
/// `moof` is the body of the atom, which starts at `moof_start` in the file.
/// `tracks` holds the samples found so far, and `defaults` what each track has
/// where a fragment does not say. Both are keyed by track id. `file_len` and
/// `budget` are those of [`SampleIndex::build`].
///
/// Never fails, for the reason given there. A part that cannot be read, or whose
/// data cannot be located, adds no samples.
pub fn index_fragment(
    moof: &[u8],
    moof_start: u64,
    tracks: &mut HashMap<u32, &mut SampleIndex>,
    defaults: &HashMap<u32, &Trex>,
    file_len: u64,
    budget: &mut u64,
) {
    // Where the data of the preceding track fragment ended.
    let mut data_end = Some(moof_start);
    for traf in children(moof, Traf::KIND) {
        let Some(tfhd) = child::<Tfhd>(traf) else {
            data_end = None;
            continue;
        };
        // A track the movie does not list still moves `data_end`.
        let mut unlisted = SampleIndex::default();
        let index = match tracks.get_mut(&tfhd.track_id) {
            Some(index) => &mut **index,
            None => &mut unlisted,
        };
        let trex = defaults.get(&tfhd.track_id);
        let defaults = SampleDefaults {
            duration: tfhd
                .default_sample_duration
                .or(trex.map(|trex| trex.default_sample_duration))
                .unwrap_or(0),
            size: tfhd
                .default_sample_size
                .or(trex.map(|trex| trex.default_sample_size)),
            flags: tfhd
                .default_sample_flags
                .or(trex.map(|trex| trex.default_sample_flags))
                .unwrap_or(0),
        };

        // Without a `tfdt`, the fragment continues where the last one ended.
        if let Some(tfdt) = child::<Tfdt>(traf) {
            index.end = i64::try_from(tfdt.base_media_decode_time)
                .unwrap_or(i64::MAX)
                .saturating_sub(index.shift);
        }
        if tfhd.duration_is_empty {
            index.end = index.end.saturating_add(i64::from(defaults.duration));
        }

        let base = match tfhd.base_data_offset {
            Some(offset) => Some(offset),
            None if tfhd.default_base_is_moof => Some(moof_start),
            None => data_end,
        };
        data_end = base;
        for run in children(traf, Trun::KIND) {
            data_end = index.push_run(run, base, data_end, &defaults, file_len, budget);
        }
    }
}

/// The bodies of the atoms of one kind among `atoms`, up to the first atom that
/// does not fit.
pub fn children(atoms: &[u8], kind: FourCC) -> impl Iterator<Item = &[u8]> {
    all_children(atoms).filter_map(move |(of, body)| (of == kind).then_some(body))
}

/// The kinds and bodies of `atoms`, up to the first atom that does not fit.
pub fn all_children(mut atoms: &[u8]) -> impl Iterator<Item = (FourCC, &[u8])> {
    from_fn(move || {
        let header = Header::decode_maybe(&mut atoms).ok()??;
        let size = header.size.unwrap_or(atoms.len());
        let (body, rest) = atoms.split_at_checked(size)?;
        atoms = rest;
        Some((header.kind, body))
    })
}

/// The first `A` among `atoms`, if it is readable.
pub fn child<A: Atom>(atoms: &[u8]) -> Option<A> {
    let mut body = children(atoms, A::KIND).next()?;
    A::decode_body(&mut body).ok()
}

/// Take a big-endian number off the front of `bytes`.
fn take_u32(bytes: &mut &[u8]) -> Option<u32> {
    let (value, rest) = bytes.split_first_chunk()?;
    *bytes = rest;
    Some(u32::from_be_bytes(*value))
}

/// A walk over the runs of an `stts` table.
struct Durations<'a> {
    stts: &'a Stts,
    run: usize,
    /// How many samples of the current run are used up.
    used: usize,
}

impl<'a> Durations<'a> {
    fn new(stts: &'a Stts) -> Self {
        let mut durations = Self {
            stts,
            run: 0,
            used: 0,
        };
        durations.advance(0);
        durations
    }

    /// The duration of the next sample, and how many samples from there on
    /// share its run. Past the end of the table, samples take no time.
    fn current(&self) -> (u32, usize) {
        self.stts
            .entries
            .get(self.run)
            .map_or((0, usize::MAX), |run| {
                (run.sample_delta, run.sample_count as usize - self.used)
            })
    }

    /// Step over `count` samples, no more than [`current`](Self::current) states.
    fn advance(&mut self, count: usize) {
        self.used += count;
        while let Some(run) = self.stts.entries.get(self.run)
            && self.used >= run.sample_count as usize
        {
            self.run += 1;
            self.used = 0;
        }
    }
}

/// How far to shift a track's timeline, in its own ticks, to put its samples
/// where its edit list shows them.
///
/// An `elst` maps presentation time onto media time. Encoders that reorder
/// write an edit whose `media_time` equals the composition delay, which says
/// "presentation begins this far into the media" — the first frame is shown at
/// time zero even though its composition timestamp is not. Ignoring it leaves
/// every timestamp offset by the reorder delay, disagreeing with every other
/// tool that reads the file. A track that starts later than the others has
/// empty edits before that one, which delay it by their length.
///
/// Those two shapes are honoured. Several media edits are a genuine cut list
/// that would have to trim and reorder samples; that is out of scope, and
/// ignoring it yields untrimmed media rather than wrong media.
pub fn presentation_shift(edts: Option<&Edts>, movie_timescale: u32, media_timescale: u32) -> i64 {
    let Some([delays @ .., edit]) = edts
        .and_then(|e| e.elst.as_ref())
        .map(|elst| elst.entries.as_slice())
    else {
        return 0;
    };
    // An empty edit (media_time == -1, spelled None here) is a dwell with no
    // media.
    let Some(media_time) = edit.media_time else {
        return 0;
    };
    if delays.iter().any(|delay| delay.media_time.is_some()) {
        return 0;
    }

    // Edit durations count in the movie's timescale, not in the track's.
    let delay: u128 = delays.iter().map(|d| u128::from(d.segment_duration)).sum();
    let delay =
        delay.saturating_mul(u128::from(media_timescale)) / u128::from(movie_timescale.max(1));

    let media_time = i64::try_from(media_time).unwrap_or(0);
    i64::try_from(delay).map_or(0, |delay| media_time.saturating_sub(delay))
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Generous bound for tests that are not about the file-length clamp.
    const TEST_FILE_LEN: u64 = 1 << 20;

    use mp4_atom::{
        Co64, Ctts, CttsEntry, Elst, ElstEntry, Stco, Stsc, StscEntry, Stsd, Stss, Stsz, Stts,
        SttsEntry,
    };

    impl SampleIndex {
        fn len(&self) -> usize {
            self.samples.len()
        }

        fn is_empty(&self) -> bool {
            self.samples.is_empty()
        }
    }

    /// The index of a file holding one track, whose movie and media timescales
    /// are equal.
    fn build(stbl: &Stbl, edts: Option<&Edts>, file_len: u64) -> SampleIndex {
        let shift = presentation_shift(edts, 1_000, 1_000);
        SampleIndex::build(stbl, None, shift, file_len, &mut file_len.clone())
    }

    /// A minimal `stbl` from the parts a test cares about.
    fn stbl(
        sizes: StszSamples,
        stsc: Vec<StscEntry>,
        chunks: Vec<u32>,
        stts: Vec<SttsEntry>,
        ctts: Option<Vec<CttsEntry>>,
        stss: Option<Vec<u32>>,
    ) -> Stbl {
        Stbl {
            stsd: Stsd { codecs: vec![] },
            stts: Stts { entries: stts },
            ctts: ctts.map(|entries| Ctts { entries }),
            stss: stss.map(|entries| Stss { entries }),
            stsc: Stsc { entries: stsc },
            stsz: Stsz { samples: sizes },
            stco: Some(Stco { entries: chunks }),
            co64: None,
            sbgp: vec![],
            sgpd: vec![],
            subs: vec![],
            saiz: vec![],
            saio: vec![],
            cslg: None,
        }
    }

    fn run(count: u32, delta: u32) -> SttsEntry {
        SttsEntry {
            sample_count: count,
            sample_delta: delta,
        }
    }

    #[test]
    fn samples_are_laid_out_back_to_back_within_a_chunk() {
        // Two chunks of two samples each, at offsets 100 and 500.
        let index = build(
            &stbl(
                StszSamples::Different {
                    sizes: vec![10, 20, 30, 40],
                },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 2,
                    sample_description_index: 1,
                }],
                vec![100, 500],
                vec![run(4, 512)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        let offsets: Vec<_> = index.samples().iter().map(|s| s.offset).collect();
        assert_eq!(offsets, vec![100, 110, 500, 530]);
        let sizes: Vec<_> = index.samples().iter().map(|s| s.size).collect();
        assert_eq!(sizes, vec![10, 20, 30, 40]);
    }

    #[test]
    fn a_second_stsc_run_changes_the_samples_per_chunk() {
        // Chunk 1 holds one sample; chunks 2 and 3 hold two each.
        let index = build(
            &stbl(
                StszSamples::Identical { count: 5, size: 10 },
                vec![
                    StscEntry {
                        first_chunk: 1,
                        samples_per_chunk: 1,
                        sample_description_index: 1,
                    },
                    StscEntry {
                        first_chunk: 2,
                        samples_per_chunk: 2,
                        sample_description_index: 1,
                    },
                ],
                vec![1000, 2000, 3000],
                vec![run(5, 100)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        let offsets: Vec<_> = index.samples().iter().map(|s| s.offset).collect();
        assert_eq!(offsets, vec![1000, 2000, 2010, 3000, 3010]);
    }

    #[test]
    fn decode_timestamps_accumulate_across_stts_runs() {
        let index = build(
            &stbl(
                StszSamples::Identical { count: 5, size: 1 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 5,
                    sample_description_index: 1,
                }],
                vec![0],
                // Three samples of 100, then two of 50.
                vec![run(3, 100), run(2, 50)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        let dts: Vec<_> = index.samples().iter().map(|s| s.dts).collect();
        assert_eq!(dts, vec![0, 100, 200, 300, 350]);
        let durations: Vec<_> = index.samples().iter().map(|s| s.duration).collect();
        assert_eq!(durations, vec![100, 100, 100, 50, 50]);
    }

    /// The rate of a track of `count` samples whose `stts` holds `runs`.
    fn rate(timescale: u32, count: u32, runs: Vec<SttsEntry>) -> Option<(u32, u32)> {
        let table = stbl(
            StszSamples::Identical { count, size: 1 },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: count,
                sample_description_index: 1,
            }],
            vec![0],
            runs,
            None,
            None,
        );
        build(&table, None, TEST_FILE_LEN)
            .frame_rate(URational::new(1, timescale))
            .map(|rate| (rate.numerator, rate.denominator))
    }

    #[test]
    fn a_constant_frame_rate_is_exact_whatever_the_last_sample_lasts() {
        for (timescale, delta, expected) in [
            (12_800, 512, (25, 1)),
            (24_000, 1_001, (24_000, 1_001)),
            (90_000, 3_003, (30_000, 1_001)),
            (60_000, 1_001, (60_000, 1_001)),
        ] {
            for runs in [
                vec![run(10, delta)],
                vec![run(9, delta), run(1, 1)],
                vec![run(9, delta), run(1, delta * 50)],
                vec![run(9, delta), run(1, 0)],
                // Damaged: the last samples have no duration.
                vec![run(7, delta)],
                vec![run(3, delta), run(2, 0), run(5, delta)],
            ] {
                assert_eq!(rate(timescale, 10, runs), Some(expected));
            }
            assert_eq!(rate(timescale, 1, vec![run(1, delta)]), Some(expected));
        }
    }

    #[test]
    fn a_variable_frame_rate_is_the_average_without_the_last_sample() {
        // Six frames in 0.3 s, and one that is held for five seconds.
        let runs = || vec![run(2, 100), run(4, 25), run(1, 5_000)];
        assert_eq!(rate(1_000, 7, runs()), Some((20, 1)));
        // The held one counts once another frame follows it.
        let mut held = runs();
        held.push(run(1, 25));
        assert_eq!(rate(1_000, 8, held), Some((70, 53)));
        // 30000/1001 in milliseconds.
        let rounded = vec![run(18, 33), run(11, 34), run(1, 33)];
        assert_eq!(rate(1_000, 30, rounded), Some((3_625, 121)));
    }

    #[test]
    fn a_frame_rate_never_divides_by_zero_or_overflows() {
        assert_eq!(rate(600, 0, vec![]), None);
        assert_eq!(rate(600, 5, vec![]), None);
        assert_eq!(rate(600, 5, vec![run(5, 0)]), None);
        assert_eq!(rate(1, 1, vec![run(1, u32::MAX)]), Some((1, u32::MAX)));
        assert_eq!(rate(u32::MAX, 3, vec![run(3, 1)]), Some((u32::MAX, 1)));

        // 10^6 frames of which one is longer: too large for the parts, but near 30000/1001.
        let runs = vec![run(1, 1_002), run(999_999, 1_001)];
        let (numerator, denominator) = rate(30_000, 1_000_000, runs).expect("a rate");
        let found = f64::from(numerator) / f64::from(denominator);
        let expected = 999_999.0 * 30_000.0 / (999_999.0 * 1_001.0 + 1.0);
        assert!((found - expected).abs() < 1e-6, "{found} is not {expected}");

        let largest = SampleIndex {
            pace: Pace {
                timed: u64::MAX,
                ticks: u64::MAX,
                last: u32::MAX,
            },
            ..Default::default()
        };
        let rate = largest.frame_rate(URational::new(1, u32::MAX));
        assert_eq!(
            rate.map(|r| (r.numerator, r.denominator)),
            Some((u32::MAX, 1))
        );
    }

    #[test]
    fn composition_offsets_separate_presentation_from_decode_order() {
        // The classic reordered pattern: an I frame, a P frame shown last, and
        // two B frames shown in between.
        let index = build(
            &stbl(
                StszSamples::Identical { count: 4, size: 1 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 4,
                    sample_description_index: 1,
                }],
                vec![0],
                vec![run(4, 100)],
                Some(vec![
                    CttsEntry {
                        sample_count: 1,
                        sample_offset: 0,
                    },
                    CttsEntry {
                        sample_count: 1,
                        sample_offset: 300,
                    },
                    CttsEntry {
                        sample_count: 2,
                        sample_offset: 0,
                    },
                ]),
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        let dts: Vec<_> = index.samples().iter().map(|s| s.dts).collect();
        let pts: Vec<_> = index.samples().iter().map(|s| s.pts).collect();
        assert_eq!(dts, vec![0, 100, 200, 300]);
        // The second sample decodes at 100 but is shown at 400, after the two
        // B frames at 200 and 300.
        assert_eq!(pts, vec![0, 400, 200, 300]);
    }

    #[test]
    fn a_negative_composition_offset_is_honoured() {
        // Version 1 ctts allows negative offsets, which move presentation
        // earlier than decode.
        let index = build(
            &stbl(
                StszSamples::Identical { count: 2, size: 1 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 2,
                    sample_description_index: 1,
                }],
                vec![0],
                vec![run(2, 100)],
                Some(vec![CttsEntry {
                    sample_count: 2,
                    sample_offset: -100,
                }]),
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        let pts: Vec<_> = index.samples().iter().map(|s| s.pts).collect();
        assert_eq!(pts, vec![-100, 0]);
    }

    #[test]
    fn an_absent_stss_means_every_sample_is_a_sync_sample() {
        // The all-intra convention. Reading an absent table as "no sync
        // samples" would make such a track unseekable.
        let index = build(
            &stbl(
                StszSamples::Identical { count: 3, size: 1 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 3,
                    sample_description_index: 1,
                }],
                vec![0],
                vec![run(3, 100)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        assert!(index.samples().iter().all(|s| s.is_sync));
    }

    #[test]
    fn stss_marks_sync_samples_by_one_based_number() {
        let index = build(
            &stbl(
                StszSamples::Identical { count: 5, size: 1 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 5,
                    sample_description_index: 1,
                }],
                vec![0],
                vec![run(5, 100)],
                None,
                // Samples 1 and 4, one-based: indices 0 and 3.
                Some(vec![1, 4]),
            ),
            None,
            TEST_FILE_LEN,
        );

        let sync: Vec<_> = index.samples().iter().map(|s| s.is_sync).collect();
        assert_eq!(sync, vec![true, false, false, true, false]);
    }

    #[test]
    fn co64_wins_over_stco_when_both_are_present() {
        // A file large enough to need 64-bit offsets has an stco that cannot
        // address it, so preferring stco would place samples wrongly.
        let mut tables = stbl(
            StszSamples::Identical { count: 1, size: 4 },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: 1,
                sample_description_index: 1,
            }],
            vec![42],
            vec![run(1, 100)],
            None,
            None,
        );
        tables.co64 = Some(Co64 {
            entries: vec![0x1_0000_0000],
        });

        // Addressing past 4 GB is the whole point of co64, so this needs a
        // file length that can hold it.
        let index = build(&tables, None, 0x1_0000_0100);
        assert_eq!(index.samples()[0].offset, 0x1_0000_0000);
    }

    #[test]
    fn a_seek_goes_back_over_the_sync_samples_at_or_before_the_request() {
        let index = build(
            &stbl(
                StszSamples::Identical { count: 6, size: 1 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 6,
                    sample_description_index: 1,
                }],
                vec![0],
                vec![run(6, 100)],
                None,
                Some(vec![1, 4]), // sync at pts 0 and 300
            ),
            None,
            TEST_FILE_LEN,
        );

        let back_from =
            |timestamp| -> Vec<usize> { index.sync_samples_back_from(timestamp).collect() };
        // Exactly on a sync sample.
        assert_eq!(back_from(300), [3, 0]);
        // Between two: must land on the earlier one, never the later.
        assert_eq!(back_from(250), [0]);
        assert_eq!(back_from(450), [3, 0]);
        // Past the end: the last sync sample.
        assert_eq!(back_from(99_999), [3, 0]);
        // Before the first there is none.
        assert!(back_from(-100).is_empty());
    }

    fn edts(media_time: Option<u64>) -> Edts {
        Edts {
            elst: Some(Elst {
                entries: vec![ElstEntry {
                    segment_duration: 1_000,
                    media_time,
                    media_rate: 1.into(),
                }],
            }),
        }
    }

    fn reordered_tables() -> Stbl {
        // Two frames with a composition delay of 100, as a reordering encoder
        // writes: composition timestamps start at 100, not 0.
        stbl(
            StszSamples::Identical { count: 2, size: 1 },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: 2,
                sample_description_index: 1,
            }],
            vec![0],
            vec![run(2, 100)],
            Some(vec![CttsEntry {
                sample_count: 2,
                sample_offset: 100,
            }]),
            None,
        )
    }

    #[test]
    fn an_edit_list_shifts_presentation_to_start_at_zero() {
        // Without the edit list every timestamp is offset by the reorder
        // delay, and rawshift would disagree with every other tool reading the
        // same file.
        let unshifted = build(&reordered_tables(), None, TEST_FILE_LEN);
        assert_eq!(unshifted.samples()[0].pts, 100);

        let shifted = build(&reordered_tables(), Some(&edts(Some(100))), TEST_FILE_LEN);
        assert_eq!(shifted.samples()[0].pts, 0, "presentation must start at 0");
        // Decode time goes negative, which is correct: the frame is decoded
        // before the presentation timeline begins.
        assert_eq!(shifted.samples()[0].dts, -100);
    }

    #[test]
    fn an_empty_edit_shifts_nothing() {
        // media_time == -1 is a dwell with no media, not an offset.
        let index = build(&reordered_tables(), Some(&edts(None)), TEST_FILE_LEN);
        assert_eq!(index.samples()[0].pts, 100);
    }

    #[test]
    fn an_empty_edit_before_the_media_edit_delays_the_track() {
        let entry = |segment_duration, media_time| ElstEntry {
            segment_duration,
            media_time,
            media_rate: 1.into(),
        };
        let shift = |entries| {
            let edts = Edts {
                elst: Some(Elst { entries }),
            };
            // The movie counts in 600ths of a second, the track in 48000ths.
            presentation_shift(Some(&edts), 600, 48_000)
        };

        // Half a second of nothing, then media from the reorder delay on.
        assert_eq!(
            shift(vec![entry(300, None), entry(9, Some(100))]),
            100 - 24_000
        );
        assert_eq!(
            shift(vec![entry(150, None), entry(150, None), entry(9, Some(0))]),
            -24_000
        );
        assert_eq!(shift(vec![entry(9, Some(100))]), 100);
        assert_eq!(shift(vec![]), 0);
        // Values no real file has must not overflow.
        assert_eq!(shift(vec![entry(u64::MAX, None), entry(9, Some(100))]), 0);
    }

    #[test]
    fn a_cut_list_is_ignored_rather_than_half_applied() {
        // A real cut list would have to trim and reorder samples. Ignoring it
        // yields untrimmed media, which is recoverable; applying only its
        // first entry would yield wrong media, which is not.
        let cut_list = Edts {
            elst: Some(Elst {
                entries: vec![
                    ElstEntry {
                        segment_duration: 500,
                        media_time: Some(100),
                        media_rate: 1.into(),
                    },
                    ElstEntry {
                        segment_duration: 500,
                        media_time: Some(900),
                        media_rate: 1.into(),
                    },
                ],
            }),
        };
        let index = build(&reordered_tables(), Some(&cut_list), TEST_FILE_LEN);
        assert_eq!(index.samples()[0].pts, 100, "left untrimmed, not shifted");
    }

    #[test]
    fn seeking_an_empty_index_yields_nothing() {
        assert_eq!(
            SampleIndex::default().sync_samples_back_from(0).next(),
            None
        );
        assert!(SampleIndex::default().is_empty());
    }

    #[test]
    fn a_chunk_offset_table_shorter_than_stsc_claims_truncates_cleanly() {
        // stsc describes three chunks; stco lists one. The walk must stop at
        // what it can place rather than indexing past the table.
        let index = build(
            &stbl(
                StszSamples::Identical { count: 6, size: 10 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 2,
                    sample_description_index: 1,
                }],
                vec![100],
                vec![run(6, 100)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        assert_eq!(index.len(), 2, "only the samples in the known chunk");
    }

    /// Tables claiming `count` samples of `size` bytes, in one chunk at the
    /// start of the file.
    fn one_chunk(count: u32, size: u32) -> Stbl {
        stbl(
            StszSamples::Identical { count, size },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: u32::MAX,
                sample_description_index: 1,
            }],
            vec![0],
            vec![run(u32::MAX, 100)],
            None,
            None,
        )
    }

    #[test]
    fn a_track_claims_no_more_samples_than_fit_in_the_file() {
        for (size, expected) in [(1, 64), (10, 6), (65, 0)] {
            let mut budget = 64;
            let index = SampleIndex::build(&one_chunk(u32::MAX, size), None, 0, 64, &mut budget);
            assert_eq!(index.len(), expected, "samples of {size} bytes");
            assert_eq!(budget, 64 - expected as u64);
        }
    }

    #[test]
    fn all_tracks_together_claim_no_more_samples_than_the_file_has_bytes() {
        // Without a shared budget, each ~470-byte track of a crafted file can
        // claim one sample per byte of it.
        let tables = one_chunk(u32::MAX, 2);
        let mut budget = 100;
        let lengths: Vec<_> = (0..4)
            .map(|_| SampleIndex::build(&tables, None, 0, 100, &mut budget).len())
            .collect();
        assert_eq!(lengths, [50, 50, 0, 0]);
    }

    #[test]
    fn a_run_that_goes_back_to_an_earlier_chunk_ends_the_walk() {
        // Alternating first_chunk values used to visit every chunk once per
        // entry, for no output.
        let entry = |first_chunk, samples_per_chunk| StscEntry {
            first_chunk,
            samples_per_chunk,
            sample_description_index: 1,
        };
        let with_runs = |runs| {
            build(
                &stbl(
                    StszSamples::Identical { count: 9, size: 1 },
                    runs,
                    vec![10, 20, 30],
                    vec![run(9, 100)],
                    None,
                    None,
                ),
                None,
                TEST_FILE_LEN,
            )
            .samples()
            .iter()
            .map(|s| s.offset)
            .collect::<Vec<_>>()
        };

        assert_eq!(
            with_runs(vec![entry(1, 1), entry(3, 1), entry(1, 1), entry(3, 1)]),
            [10, 20]
        );
        assert_eq!(with_runs(vec![entry(1, 1), entry(1, 1)]), [0u64; 0]);
        // Runs past the last known chunk describe nothing.
        assert_eq!(with_runs(vec![entry(1, 1), entry(9, 1)]), [10, 20, 30]);
        assert_eq!(with_runs(vec![entry(9, 1)]), [0u64; 0]);
    }

    #[test]
    fn an_explicit_size_table_longer_than_the_file_is_truncated() {
        let tables = stbl(
            StszSamples::Different {
                sizes: vec![1; 10_000],
            },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: 10_000,
                sample_description_index: 1,
            }],
            vec![0],
            vec![run(10_000, 1)],
            None,
            None,
        );
        assert!(build(&tables, None, 32).len() <= 32);
    }

    #[test]
    fn a_sample_running_past_the_end_of_the_file_is_dropped() {
        // Indexing it would only produce a failing read later, and a size of
        // u32::MAX would allocate four gigabytes to do it.
        let tables = stbl(
            StszSamples::Different {
                sizes: vec![10, u32::MAX],
            },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: 2,
                sample_description_index: 1,
            }],
            vec![0],
            vec![run(2, 100)],
            None,
            None,
        );

        let index = build(&tables, None, 100);
        assert_eq!(index.len(), 1, "only the sample that fits");
        assert_eq!(index.samples()[0].size, 10);
    }

    #[test]
    fn an_offset_plus_size_that_overflows_is_dropped_rather_than_wrapping() {
        // Only a 64-bit co64 offset can get near the top of the range; two
        // 32-bit values cannot overflow a u64 between them.
        let mut tables = stbl(
            StszSamples::Different {
                sizes: vec![u32::MAX],
            },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: 1,
                sample_description_index: 1,
            }],
            vec![0],
            vec![run(1, 100)],
            None,
            None,
        );
        tables.stco = None;
        tables.co64 = Some(Co64 {
            entries: vec![u64::MAX - 1],
        });

        // Wrapping would place the sample at a small offset and read the
        // wrong bytes; it must be dropped instead.
        assert!(build(&tables, None, u64::MAX).is_empty());
    }

    #[test]
    fn a_zero_first_chunk_does_not_underflow() {
        // first_chunk is 1-based; a zero is malformed and must not wrap.
        let index = build(
            &stbl(
                StszSamples::Identical { count: 2, size: 10 },
                vec![StscEntry {
                    first_chunk: 0,
                    samples_per_chunk: 2,
                    sample_description_index: 1,
                }],
                vec![100],
                vec![run(2, 100)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );
        assert!(index.is_empty());
    }

    #[test]
    fn a_track_with_no_chunk_offsets_yields_no_samples() {
        let mut tables = stbl(
            StszSamples::Identical { count: 4, size: 10 },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: 2,
                sample_description_index: 1,
            }],
            vec![],
            vec![run(4, 100)],
            None,
            None,
        );
        tables.stco = None;
        assert!(build(&tables, None, TEST_FILE_LEN).is_empty());
    }

    #[test]
    fn an_stts_shorter_than_stsz_still_yields_every_sample() {
        // Malformed, but the sample bytes are readable, so they are kept with
        // the last known timestamp rather than dropped.
        let index = build(
            &stbl(
                StszSamples::Identical { count: 4, size: 10 },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 4,
                    sample_description_index: 1,
                }],
                vec![0],
                vec![run(2, 100)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        assert_eq!(index.len(), 4);
        assert_eq!(index.samples()[3].dts, 200);
        assert_eq!(index.samples()[3].duration, 0);
    }

    #[test]
    fn an_identical_size_table_expands_to_every_sample() {
        let index = build(
            &stbl(
                StszSamples::Identical {
                    count: 3,
                    size: 1234,
                },
                vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: 3,
                    sample_description_index: 1,
                }],
                vec![0],
                vec![run(3, 100)],
                None,
                None,
            ),
            None,
            TEST_FILE_LEN,
        );

        assert_eq!(index.len(), 3);
        assert!(index.samples().iter().all(|s| s.size == 1234));
    }

    /// The index of an audio track that counts in 48000ths of a second.
    fn build_audio(stbl: &Stbl, file_len: u64) -> SampleIndex {
        SampleIndex::build(stbl, Some(48_000), 0, file_len, &mut file_len.clone())
    }

    /// Uncompressed audio of `count` frames in chunks of `per_chunk`, laid out
    /// back to back from the start of the file.
    fn pcm(count: u32, size: u32, per_chunk: u32) -> Stbl {
        stbl(
            StszSamples::Identical { count, size },
            vec![StscEntry {
                first_chunk: 1,
                samples_per_chunk: per_chunk,
                sample_description_index: 1,
            }],
            (0..count.div_ceil(per_chunk))
                .map(|chunk| chunk * per_chunk * size)
                .collect(),
            vec![run(count, 1)],
            None,
            None,
        )
    }

    /// The offset, size, timestamp, and duration of every entry.
    fn entries(index: &SampleIndex) -> Vec<(u64, u32, i64, u64)> {
        index
            .samples()
            .iter()
            .map(|s| (s.offset, s.size, s.pts, s.duration))
            .collect()
    }

    #[test]
    fn uncompressed_audio_is_indexed_in_groups_that_end_with_the_chunk() {
        // Chunks of 5000 stereo 16-bit frames, and a last one of 2000.
        let index = build_audio(&pcm(12_000, 4, 5_000), 48_000);
        assert_eq!(
            entries(&index),
            [
                (0, 16_384, 0, 4_096),
                (16_384, 3_616, 4_096, 904),
                (20_000, 16_384, 5_000, 4_096),
                (36_384, 3_616, 9_096, 904),
                (40_000, 8_000, 10_000, 2_000),
            ]
        );
        assert!(index.samples().iter().all(|s| s.is_sync));
        assert_eq!(index.sync_samples_back_from(9_999).next(), Some(3));
    }

    #[test]
    fn ten_minutes_of_uncompressed_audio_need_a_small_index() {
        // One entry per audio frame would be 28.8 million of them.
        let index = build_audio(&pcm(28_800_000, 4, 24_000), 28_800_000 * 4);
        assert_eq!(index.len(), 1_200 * 6);
        let bytes: u64 = index.samples().iter().map(|s| u64::from(s.size)).sum();
        assert_eq!(bytes, 28_800_000 * 4, "every byte is still delivered");
    }

    #[test]
    fn a_group_of_large_audio_frames_is_bounded_in_bytes() {
        let index = build_audio(&pcm(1_000, 4_096, 1_000), 1 << 22);
        assert_eq!(
            index.samples().iter().map(|s| s.size).collect::<Vec<_>>(),
            [1 << 20, 1 << 20, 1 << 20, (1_000 - 768) * 4_096]
        );
        // One frame larger than the bound is still one packet.
        assert_eq!(build_audio(&pcm(2, 1 << 21, 2), 1 << 22).len(), 2);
    }

    #[test]
    fn only_audio_samples_under_a_millisecond_are_grouped() {
        // 48 ticks of 1/48000 s are a millisecond.
        for (delta, expected) in [(1, 1), (47, 1), (48, 10), (1_536, 10)] {
            let mut tables = pcm(10, 4, 10);
            tables.stts.entries = vec![run(10, delta)];
            assert_eq!(build_audio(&tables, 40).len(), expected, "{delta} ticks");
        }
        // The same tables on a track that is not audio.
        assert_eq!(build(&pcm(10, 4, 10), None, 40).len(), 10);
        // Sync marks and composition offsets are per sample.
        let mut tables = pcm(10, 4, 10);
        tables.stss = Some(Stss { entries: vec![1] });
        assert_eq!(build_audio(&tables, 40).len(), 10);
        let mut tables = pcm(10, 4, 10);
        tables.ctts = Some(Ctts { entries: vec![] });
        assert_eq!(build_audio(&tables, 40).len(), 10);
    }

    #[test]
    fn a_group_ends_where_the_size_or_the_duration_changes() {
        let mut tables = pcm(6, 4, 6);
        tables.stsz.samples = StszSamples::Different {
            sizes: vec![4, 4, 6, 6, 6, 6],
        };
        tables.stts.entries = vec![run(0, 9), run(3, 1), run(1, 2)];
        assert_eq!(
            entries(&build_audio(&tables, 100)),
            [
                (0, 8, 0, 2),
                (8, 6, 2, 1),
                (14, 6, 3, 2),
                // Past the end of the durations, and still one group.
                (20, 12, 5, 0),
            ]
        );
    }

    #[test]
    fn samples_of_unknown_duration_are_not_taken_for_audio_frames() {
        let mut tables = pcm(4, 4, 4);
        tables.stts.entries = vec![];
        assert_eq!(build_audio(&tables, 16).len(), 4);
    }

    #[test]
    fn a_group_keeps_only_the_audio_frames_inside_the_file() {
        let mut tables = pcm(8, 4, 4);
        tables.stco = Some(Stco {
            entries: vec![22, 100],
        });
        let mut budget = 32;
        let index = SampleIndex::build(&tables, Some(48_000), 0, 32, &mut budget);
        assert_eq!(entries(&index), [(22, 8, 0, 2)]);
        assert_eq!(budget, 24, "the budget counts samples, not groups");
    }
}
