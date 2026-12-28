//! What the box layer gets to see of a `moov`: only the atoms that rawshift uses.
//!
//! `mp4-atom` decodes every atom it knows, wherever it is, before it drops those that do not
//! belong there. Some grow in memory without using up bytes of the file, and others recurse as
//! deep as the file nests them. A failed allocation or a full stack aborts the process, which no
//! caller can catch. So this is a list of what may pass, and not of what may not: the box layer
//! can learn new atoms.

use std::ops::Range;

use mp4_atom::{Atom, DecodeMaybe, Error, FourCC, Header, Mdia, Minf, Moov, Result, Stbl, Stsd};

use crate::index::children;

/// The size of the fields of a video sample entry, which come before its atoms.
const VISUAL_BYTES: usize = 78;

/// Atoms that may pass, and what is checked in each. All others are left out.
type Listed = &'static [(&'static [u8; 4], Rule)];

/// How an atom passes.
enum Rule {
    /// As it is. For an atom that takes no more memory than a small multiple of its size.
    Whole,
    /// As it is, if it is as long as the number of its entries, of this many bytes, demands.
    Table(u64),
    /// As [`Rule::Table`], for an `elst`, whose entries depend on its version.
    Edits,
    /// As [`Rule::Table`], for an `stsz`, which has entries only without a common size.
    Sizes,
    /// With these children.
    Holds(Listed),
    /// An `stsd` with its first entry, the only one that counts, if it is one of these.
    FirstEntry(Listed),
    /// A video sample entry, with these children.
    Visual(Listed),
}

use Rule::{Edits, FirstEntry, Holds, Sizes, Table, Visual, Whole};

/// The children of the `moov`. The list has an end, so the depth of what passes has one too.
///
/// rawshift does not use `dref`, but the box layer requires it. No audio sample entry is here:
/// rawshift uses only its type, which [`first_entry`] reads, and the descriptors in an `esds`
/// can be nested without end.
const MOOV: Listed = &[
    (b"mvhd", Whole),
    (b"mvex", Holds(&[(b"mehd", Whole), (b"trex", Whole)])),
    (
        b"trak",
        Holds(&[
            (b"tkhd", Whole),
            (b"edts", Holds(&[(b"elst", Edits)])),
            (
                b"mdia",
                Holds(&[
                    (b"mdhd", Whole),
                    (b"hdlr", Whole),
                    (
                        b"minf",
                        Holds(&[
                            (b"dinf", Holds(&[(b"dref", Table(12))])),
                            (b"stbl", Holds(STBL)),
                        ]),
                    ),
                ]),
            ),
        ]),
    ),
];

const STBL: Listed = &[
    (
        b"stsd",
        FirstEntry(&[
            (b"avc1", Visual(&[(b"avcC", Whole), (b"colr", Whole)])),
            (b"hvc1", Visual(&[(b"hvcC", Whole), (b"colr", Whole)])),
            (b"hev1", Visual(&[(b"hvcC", Whole), (b"colr", Whole)])),
            (b"av01", Visual(&[(b"av1C", Whole), (b"colr", Whole)])),
            (b"vp09", Visual(&[(b"vpcC", Whole), (b"colr", Whole)])),
        ]),
    ),
    (b"stts", Table(8)),
    (b"ctts", Table(8)),
    (b"stss", Table(4)),
    (b"stsc", Table(12)),
    (b"stsz", Sizes),
    (b"stco", Table(4)),
    (b"co64", Table(8)),
];

/// Cut `moov`, the body of the atom, down to what may pass.
///
/// This is done in place, because a second buffer costs more time than the walk does. What has
/// to be read of the other atoms has to be read before.
///
/// # Errors
///
/// For an atom that does not fit into the one around it, and for a table that is too short for
/// its entries. The errors are those that the box layer has for them. What is inside an atom
/// that does not pass is not looked at. `moov` is of no use after an error.
pub fn keep_listed_atoms(moov: &mut Vec<u8>) -> Result<()> {
    let atoms = 0..moov.len();
    let mut kept = Kept {
        bytes: moov,
        end: 0,
    };
    kept.atoms(atoms, Moov::KIND, MOOV)?;
    let end = kept.end;
    moov.truncate(end);
    Ok(())
}

/// The type and the body of the first sample entry of `trak`, the body of the atom.
pub fn first_entry(trak: &[u8]) -> Option<(FourCC, Vec<u8>)> {
    let mut body = trak;
    for kind in [Mdia::KIND, Minf::KIND, Stbl::KIND, Stsd::KIND] {
        body = children(body, kind).next()?;
    }
    let (kind, entry) = entry_of(body, 0..body.len()).ok()??;
    Some((kind, body[entry].to_vec()))
}

/// The type and the body of the first entry of `stsd`, the body of the atom in `bytes`, or
/// `None` when it says that it has none.
fn entry_of(bytes: &[u8], stsd: Range<usize>) -> Result<Option<(FourCC, Range<usize>)>> {
    // A version and flags, and the number of entries.
    let (&[_, _, _, _, count @ ..], _) = bytes[stsd.clone()]
        .split_first_chunk::<8>()
        .ok_or(Error::OverDecode(Stsd::KIND))?;
    if count == [0; 4] {
        return Ok(None);
    }
    next_atom(bytes, &mut (stsd.start + 8..stsd.end))?
        .map(Some)
        .ok_or(Error::OverDecode(Stsd::KIND))
}

/// Take the type and the body of the atom at the front of `atoms`, a part of `bytes`, or `None`
/// if there is no whole one.
fn next_atom(bytes: &[u8], atoms: &mut Range<usize>) -> Result<Option<(FourCC, Range<usize>)>> {
    let mut rest = &bytes[atoms.clone()];
    let Some(header) = Header::decode_maybe(&mut rest)? else {
        return Ok(None);
    };
    let size = header.size.unwrap_or(rest.len());
    if size > rest.len() {
        return Ok(None);
    }
    let start = atoms.end - rest.len();
    atoms.start = start + size;
    Ok(Some((header.kind, start..atoms.start)))
}

/// The atoms that pass, moved to the front of the bytes they are in.
///
/// What is written for an atom is never longer than what was read of it by then, so `end` does
/// not get past the bytes that are still to be read.
struct Kept<'a> {
    bytes: &'a mut [u8],
    /// Where the atoms that pass end.
    end: usize,
}

impl Kept<'_> {
    fn write(&mut self, new: &[u8]) {
        self.bytes[self.end..][..new.len()].copy_from_slice(new);
        self.end += new.len();
    }

    fn keep(&mut self, part: Range<usize>) {
        let len = part.len();
        self.bytes.copy_within(part, self.end);
        self.end += len;
    }

    /// Keep those of `atoms`, the children of `parent`, that are `listed`.
    fn atoms(&mut self, mut atoms: Range<usize>, parent: FourCC, listed: Listed) -> Result<()> {
        while let Some((kind, body)) = next_atom(self.bytes, &mut atoms)? {
            if let Some((_, rule)) = listed.iter().find(|(name, _)| *name == kind.as_ref()) {
                self.atom(kind, body, rule)?;
            }
        }
        // Fewer bytes than a header are padding, which QuickTime writes.
        if atoms.len() >= 8 {
            return Err(Error::UnderDecode(parent));
        }
        Ok(())
    }

    fn atom(&mut self, kind: FourCC, body: Range<usize>, rule: &Rule) -> Result<()> {
        let start = self.end;
        self.write(&[0; 4]);
        self.write(kind.as_ref());

        let bytes = &self.bytes[body.clone()];
        let entry_bytes = match rule {
            Table(size) => Some((4, *size)),
            Edits if bytes.first() == Some(&1) => Some((4, 20)),
            Edits => Some((4, 12)),
            Sizes if bytes.get(4..8) == Some(&[0; 4]) => Some((8, 4)),
            _ => None,
        };
        if let Some((count_at, entry_bytes)) = entry_bytes {
            let (_, table) = bytes
                .split_at_checked(count_at)
                .ok_or(Error::OverDecode(kind))?;
            let (count, entries) = table.split_first_chunk().ok_or(Error::OverDecode(kind))?;
            if u64::from(u32::from_be_bytes(*count)) * entry_bytes > entries.len() as u64 {
                return Err(Error::OverDecode(kind));
            }
        }

        match rule {
            Whole | Table(_) | Edits | Sizes => self.keep(body),
            Holds(listed) => self.atoms(body, kind, listed)?,
            FirstEntry(listed) => {
                let entry = entry_of(self.bytes, body)?.and_then(|(kind, entry)| {
                    let (_, rule) = listed.iter().find(|(name, _)| *name == kind.as_ref())?;
                    Some((kind, entry, rule))
                });
                self.write(&[0; 4]);
                self.write(&u32::from(entry.is_some()).to_be_bytes());
                if let Some((kind, entry, rule)) = entry {
                    self.atom(kind, entry, rule)?;
                }
            }
            Visual(listed) => {
                if body.len() < VISUAL_BYTES {
                    return Err(Error::OverDecode(kind));
                }
                let atoms = body.start + VISUAL_BYTES..body.end;
                self.keep(body.start..atoms.start);
                self.atoms(atoms, kind, listed)?;
            }
        }

        let size = u32::try_from(self.end - start).map_err(|_| Error::TooLarge(kind))?;
        self.bytes[start..start + 4].copy_from_slice(&size.to_be_bytes());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What is left of `moov`.
    fn listed_atoms(moov: &[u8]) -> Result<Vec<u8>> {
        let mut moov = moov.to_vec();
        keep_listed_atoms(&mut moov)?;
        Ok(moov)
    }

    fn atom(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let body = parts.concat();
        let size = body.len() as u32 + 8;
        [&size.to_be_bytes()[..], kind, &body].concat()
    }

    /// An `stsd` that counts `count` entries.
    fn stsd(count: u32, entries: &[&[u8]]) -> Vec<u8> {
        atom(b"stsd", &[&[0; 4], &count.to_be_bytes(), &entries.concat()])
    }

    /// The body of a `moov` whose track holds `in_stbl`.
    fn moov(in_stbl: &[u8]) -> Vec<u8> {
        let minf = atom(b"minf", &[&atom(b"stbl", &[in_stbl])]);
        atom(b"trak", &[&atom(b"mdia", &[&minf])])
    }

    #[test]
    fn only_listed_atoms_pass_and_only_in_their_place() {
        // `extra` holds atoms that are listed elsewhere, or nowhere.
        let movie = |extra: &[u8]| {
            let entry = atom(
                b"avc1",
                &[&[7; VISUAL_BYTES], extra, &atom(b"avcC", &[b"c"]), extra],
            );
            let stbl = atom(b"stbl", &[&stsd(1, &[&entry]), extra]);
            let dref = atom(b"dref", &[&[0; 8]]);
            let minf = atom(b"minf", &[extra, &atom(b"dinf", &[extra, &dref]), &stbl]);
            let mdia = atom(b"mdia", &[&atom(b"mdhd", &[b"m"]), extra, &minf]);
            let edts = atom(b"edts", &[extra, &atom(b"elst", &[&[0; 8]])]);
            [
                atom(b"mvhd", &[b"h"]),
                extra.to_vec(),
                atom(b"trak", &[&atom(b"tkhd", &[b"t"]), extra, &edts, &mdia]),
                atom(b"mvex", &[&atom(b"trex", &[b"x"]), extra]),
            ]
            .concat()
        };
        let extra = [
            atom(b"meta", &[&[0xff; 9]]),
            atom(b"udta", &[&atom(b"mvhd", &[])]),
            atom(b"free", &[]),
            atom(b"sgpd", &[&[0xff; 32]]),
            atom(b"moov", &[]),
            // With a 64-bit size.
            [&[0, 0, 0, 1], &b"iloc"[..], &18u64.to_be_bytes(), b"xy"].concat(),
        ]
        .concat();
        assert_eq!(listed_atoms(&movie(&extra)).unwrap(), movie(b""));
        assert_eq!(listed_atoms(&movie(b"")).unwrap(), movie(b""));
    }

    #[test]
    fn an_atom_that_does_not_fit_is_refused_only_in_an_atom_that_passes() {
        for (size, short) in [
            (0x7fff_ffffu32, 0),
            (17, 0),
            (1, 0),
            (2, 0),
            (7, 0),
            (16, 1),
        ] {
            let whole = [&size.to_be_bytes()[..], b"skip", &[0; 8]].concat();
            let damaged = &whole[..whole.len() - short];
            assert!(listed_atoms(damaged).is_err(), "{size}");
            assert!(listed_atoms(&atom(b"trak", &[damaged])).is_err(), "{size}");
            assert!(listed_atoms(&moov(damaged)).is_err(), "{size}");
            assert_eq!(listed_atoms(&atom(b"udta", &[damaged])).unwrap(), b"");
        }
        // Padding, and an atom without a size, which takes the rest.
        assert_eq!(listed_atoms(&[0xff; 7]).unwrap(), b"");
        let open_ended = [&[0; 4], &b"mvhd"[..], b"rest"].concat();
        assert_eq!(
            listed_atoms(&open_ended).unwrap(),
            atom(b"mvhd", &[b"rest"])
        );
    }

    #[test]
    fn a_table_passes_when_it_has_the_bytes_for_its_entries() {
        let passes = |table: &[u8]| {
            let kind = table[4..8].try_into().expect("a type");
            let movie = match &kind {
                b"elst" => atom(b"trak", &[&atom(b"edts", &[table])]),
                b"dref" => {
                    let minf = atom(b"minf", &[&atom(b"dinf", &[table])]);
                    atom(b"trak", &[&atom(b"mdia", &[&minf])])
                }
                _ => moov(table),
            };
            match listed_atoms(&movie) {
                Ok(copy) => {
                    assert_eq!(copy, movie);
                    true
                }
                Err(Error::OverDecode(refused)) => {
                    assert_eq!(refused, FourCC::from(kind));
                    false
                }
                Err(other) => panic!("{other}"),
            }
        };
        for (kind, before, entry) in [
            (b"stts", &[0; 4][..], 8),
            (b"ctts", &[1, 0, 0, 0], 8),
            (b"stsc", &[0; 4], 12),
            (b"stss", &[0; 4], 4),
            (b"stco", &[0; 4], 4),
            (b"co64", &[0; 4], 8),
            (b"stsz", &[0; 8], 4),
            (b"elst", &[0; 4], 12),
            (b"elst", &[1, 0, 0, 0], 20),
            (b"dref", &[0; 4], 12),
        ] {
            let table =
                |count: u32, bytes| atom(kind, &[before, &count.to_be_bytes(), &vec![0; bytes]]);
            assert!(passes(&table(0, 0)));
            assert!(passes(&table(3, 3 * entry)));
            assert!(!passes(&table(3, 3 * entry - 1)));
            assert!(!passes(&table(4, 3 * entry)));
            assert!(!passes(&table(u32::MAX, 3 * entry)));
            // Too short for a count.
            assert!(!passes(&atom(kind, &[before, &[0; 3]])));
        }
        // With a common size, there are no entries.
        let common = [1u32.to_be_bytes(), u32::MAX.to_be_bytes()].concat();
        assert!(passes(&atom(b"stsz", &[&[0; 4], &common])));
    }

    #[test]
    fn the_first_sample_entry_passes_only_if_it_is_video() {
        let (sound, video) = (
            atom(b"mp4a", &[b"sound"]),
            atom(b"vp09", &[&[1; VISUAL_BYTES]]),
        );
        let first = |stsd: &[u8]| {
            let movie = moov(stsd);
            let trak = children(&movie, FourCC::new(b"trak")).next().unwrap();
            first_entry(trak).map(|(kind, body)| (<[u8; 4]>::from(kind), body))
        };

        let entries = stsd(2, &[&video, &sound]);
        assert_eq!(
            listed_atoms(&moov(&entries)).unwrap(),
            moov(&stsd(1, &[&video]))
        );
        assert_eq!(first(&entries), Some((*b"vp09", vec![1; VISUAL_BYTES])));

        let entries = stsd(2, &[&sound, &video]);
        assert_eq!(listed_atoms(&moov(&entries)).unwrap(), moov(&stsd(0, &[])));
        assert_eq!(first(&entries), Some((*b"mp4a", b"sound".to_vec())));

        let none = stsd(0, &[]);
        assert_eq!(listed_atoms(&moov(&none)).unwrap(), moov(&none));
        assert_eq!(first(&none), None);

        // Cut short: the count, the entry, its header, and the fields of a video entry.
        for damaged in [
            atom(b"stsd", &[&[0; 7]]),
            stsd(1, &[&video[..video.len() - 1]]),
            stsd(1, &[&sound[..7]]),
            stsd(1, &[]),
        ] {
            assert!(listed_atoms(&moov(&damaged)).is_err());
            assert_eq!(first(&damaged), None);
        }
        let short = atom(b"vp09", &[&[1; VISUAL_BYTES - 1]]);
        assert!(listed_atoms(&moov(&stsd(1, &[&short]))).is_err());
    }
}
