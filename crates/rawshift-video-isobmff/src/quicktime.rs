//! QuickTime metadata: the `meta` atoms that name their values in a `keys` table.
//!
//! The box layer keeps neither the table nor the values, and refuses a whole `moov` for one
//! damaged `meta` atom, or for two of them. So rawshift reads the atoms itself, and hides them
//! from the box layer.

use mp4_atom::{Atom, DecodeMaybe, FourCC, Free, Header, Ilst, Meta, Trak, Udta};
use rawshift_core::metadata::DateTimeInfo;

use crate::index::children;

/// The local time of recording, with its offset from UTC, as Apple devices write it.
const CREATION_DATE: &str = "com.apple.quicktime.creationdate";

/// The type of a `data` atom that holds UTF-8 text.
const UTF8: u32 = 1;

/// The local creation time that `moov`, the body of the atom, states for the movie.
pub fn creation_date(moov: &[u8]) -> Option<DateTimeInfo> {
    texts(moov, CREATION_DATE).find_map(parse_date)
}

/// Every text that the metadata of the movie holds for `key`, in the order to prefer them.
///
/// Apple writes the `meta` atom into `moov`, and FFmpeg into `moov/udta`. The metadata of a
/// track describes that track, so it does not count.
fn texts<'a>(moov: &'a [u8], key: &'a str) -> impl Iterator<Item = &'a str> {
    let user_data = children(moov, Udta::KIND).flat_map(|udta| children(udta, Meta::KIND));
    children(moov, Meta::KIND)
        .chain(user_data)
        .flat_map(move |meta| texts_of(meta, key).into_iter().flatten())
}

/// The texts for `key` in the body of one `meta` atom.
fn texts_of<'a>(meta: &'a [u8], key: &str) -> Option<impl Iterator<Item = &'a str>> {
    // In MP4 the atom starts with a version and flags, which are zero. In QuickTime it starts
    // with the size of its first child, which is not.
    let atoms = meta.strip_prefix(&[0; 4]).unwrap_or(meta);
    let table = children(atoms, FourCC::new(b"keys")).next()?;
    let number = key_number(table, key)?;
    let list = children(atoms, Ilst::KIND).next()?;
    // An item has the number of its key where other atoms have their type.
    let texts = children(list, FourCC::from(number))
        .flat_map(|item| children(item, FourCC::new(b"data")))
        .filter_map(|data| {
            let (kind, data) = data.split_first_chunk()?;
            // The locale comes before the value.
            let (_, value) = data.split_first_chunk::<4>()?;
            (u32::from_be_bytes(*kind) == UTF8).then(|| std::str::from_utf8(value).ok())?
        });
    Some(texts)
}

/// The one-based number of `key` in the body of a `keys` atom.
fn key_number(table: &[u8], key: &str) -> Option<u32> {
    let (_version, table) = table.split_first_chunk::<4>()?;
    let (count, mut entries) = table.split_first_chunk()?;
    // The count can be anything, but the walk ends with the bytes of the table.
    for number in 1..=u32::from_be_bytes(*count) {
        let size = u32::from_be_bytes(*entries.first_chunk()?);
        let (entry, rest) = entries.split_at_checked(usize::try_from(size).ok()?)?;
        // An entry is no shorter than its size and namespace, so each step moves forward.
        let (namespace, name) = entry.get(4..)?.split_first_chunk()?;
        if namespace == b"mdta" && name == key.as_bytes() {
            return Some(number);
        }
        entries = rest;
    }
    None
}

/// Rename the metadata atoms of the movie and its tracks to `free`, which the box layer skips.
/// `moov` is the body of the atom.
pub fn hide_metadata(moov: &mut [u8]) {
    for_each_child(moov, |kind, atom, body| match kind {
        Meta::KIND | Udta::KIND => hide(atom),
        Trak::KIND => for_each_child(&mut atom[body..], |kind, atom, _| {
            if matches!(kind, Meta::KIND | Udta::KIND) {
                hide(atom);
            }
        }),
        _ => {}
    });
}

fn hide(atom: &mut [u8]) {
    // The type follows the 32-bit size, also where a 64-bit one follows the type.
    atom[4..8].copy_from_slice(Free::KIND.as_ref());
}

/// Call `f` with the type of every atom in `atoms`, its bytes, and where its body starts.
/// Ends where [`children`] does.
fn for_each_child(mut atoms: &mut [u8], mut f: impl FnMut(FourCC, &mut [u8], usize)) {
    loop {
        let mut rest = &*atoms;
        let Ok(Some(header)) = Header::decode_maybe(&mut rest) else {
            return;
        };
        let body = atoms.len() - rest.len();
        let end = body.saturating_add(header.size.unwrap_or(rest.len()));
        let Some((atom, rest)) = atoms.split_at_mut_checked(end) else {
            return;
        };
        f(header.kind, atom, body);
        atoms = rest;
    }
}

/// Read `2023-07-14T21:03:11+0200`, where the seconds can have a fraction after a `.` or a `,`,
/// and the offset can also be `+02:00`, `+02`, `Z`, or absent.
///
/// `None` for anything else, for a date or time that does not exist, for an offset that no
/// place uses, and for the zero of the QuickTime or the Unix clock, which means "not set".
fn parse_date(text: &str) -> Option<DateTimeInfo> {
    let (date_time, rest) = text.split_at_checked(19)?;
    let numbers = digits(date_time, "0000-00-00T00:00:00")?;
    let number = |at: std::ops::Range<usize>| {
        numbers[at]
            .iter()
            .fold(0, |all, digit| all * 10 + u32::from(*digit))
    };
    let (year, month, day) = (number(0..4), number(4..6), number(6..8));
    let (hour, minute, second) = (number(8..10), number(10..12), number(12..14));
    let exists = year > 0
        && (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60;
    if !exists {
        return None;
    }

    let (fraction, offset) = match rest.strip_prefix(['.', ',']) {
        Some(rest) => {
            let end = rest.find(|c: char| !c.is_ascii_digit());
            let (fraction, offset) = rest.split_at(end.unwrap_or(rest.len()));
            (Some(fraction).filter(|digits| !digits.is_empty())?, offset)
        }
        None => ("", rest),
    };
    let (offset_minutes, offset_time) = match offset {
        "" => (0, None),
        "Z" => (0, Some("+00:00".to_owned())),
        _ => {
            let (minutes, text) = parse_offset(offset)?;
            (minutes, Some(text))
        }
    };

    // A clock at zero shows its offset as the local time, which can be in the year before.
    let since_midnight = (hour * 60 + minute) as i32;
    let since_new_year = match (month, day) {
        (1, 1) => Some((year, since_midnight)),
        (12, 31) => Some((year + 1, since_midnight - 24 * 60)),
        _ => None,
    };
    let at_epoch = matches!(since_new_year, Some((1904 | 1970, m)) if m == offset_minutes);
    if at_epoch && second == 0 && fraction.bytes().all(|digit| digit == b'0') {
        return None;
    }

    Some(DateTimeInfo {
        datetime_original: Some(format!(
            "{year:04}:{month:02}:{day:02} {hour:02}:{minute:02}:{second:02}"
        )),
        offset_time,
        subsec_time: (!fraction.is_empty()).then(|| fraction.to_owned()),
        ..Default::default()
    })
}

/// `+0200`, `+02:00`, or `+02`, as minutes and as `+02:00`.
fn parse_offset(text: &str) -> Option<(i32, String)> {
    let (sign, limit) = match text.as_bytes().first()? {
        b'+' => ('+', 14 * 60),
        b'-' => ('-', 12 * 60),
        _ => return None,
    };
    let time = &text[1..];
    let digits = ["0000", "00:00", "00"]
        .iter()
        .find_map(|pattern| digits(time, pattern))?;
    let number = |at: usize| {
        digits
            .get(at..at + 2)
            .map_or(0, |d| i32::from(d[0] * 10 + d[1]))
    };
    let (hours, minutes) = (number(0), number(2));
    let total = hours * 60 + minutes;
    (minutes < 60 && total <= limit).then(|| {
        let signed = if sign == '-' { -total } else { total };
        (signed, format!("{sign}{hours:02}:{minutes:02}"))
    })
}

/// The digits of `text`, if it has one wherever `pattern` has `0`, and is equal elsewhere.
fn digits(text: &str, pattern: &str) -> Option<Vec<u8>> {
    if text.len() != pattern.len() {
        return None;
    }
    let mut digits = Vec::with_capacity(pattern.len());
    for (byte, expected) in text.bytes().zip(pattern.bytes()) {
        match expected {
            b'0' if byte.is_ascii_digit() => digits.push(byte - b'0'),
            b'0' => return None,
            _ if byte == expected => {}
            _ => return None,
        }
    }
    Some(digits)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Option<(String, Option<String>)> {
        let date = parse_date(text)?;
        Some((date.datetime_original?, date.offset_time))
    }

    #[test]
    fn every_form_of_the_offset_is_read_exactly() {
        for (offset, expected) in [
            ("+0200", Some("+02:00")),
            ("+02:00", Some("+02:00")),
            ("+02", Some("+02:00")),
            ("-11", Some("-11:00")),
            ("-0330", Some("-03:30")),
            ("+05:45", Some("+05:45")),
            ("+1400", Some("+14:00")),
            ("-12:00", Some("-12:00")),
            ("+0000", Some("+00:00")),
            ("Z", Some("+00:00")),
            ("", None),
        ] {
            assert_eq!(
                read(&format!("2023-07-14T21:03:11{offset}")),
                Some(("2023:07:14 21:03:11".into(), expected.map(Into::into))),
                "{offset}"
            );
        }
    }

    #[test]
    fn the_fraction_of_a_second_is_kept_as_written() {
        for (rest, fraction, offset) in [
            (".123+0200", Some("123"), Some("+02:00")),
            (",5-03", Some("5"), Some("-03:00")),
            (".000Z", Some("000"), Some("+00:00")),
            (".050", Some("050"), None),
            ("+0200", None, Some("+02:00")),
        ] {
            let date = parse_date(&format!("2023-07-14T21:03:11{rest}")).expect(rest);
            assert_eq!(
                date.datetime_original.as_deref(),
                Some("2023:07:14 21:03:11")
            );
            assert_eq!(date.subsec_time.as_deref(), fraction, "{rest}");
            assert_eq!(date.offset_time.as_deref(), offset, "{rest}");
        }
    }

    #[test]
    fn a_clock_at_zero_is_no_value_in_any_offset() {
        for text in [
            "1904-01-01T00:00:00",
            "1904-01-01T00:00:00Z",
            "1903-12-31T19:00:00-0500",
            "1904-01-01T05:45:00+05:45",
            "1970-01-01T00:00:00",
            "1970-01-01T00:00:00Z",
            "1970-01-01T00:00:00.000Z",
            "1970-01-01T01:00:00+0100",
            "1970-01-01T14:00:00+14",
            "1969-12-31T19:00:00-0500",
            "1969-12-31T12:00:00-1200",
        ] {
            assert_eq!(read(text), None, "{text}");
        }
        // These show midnight or an offset, but are not zero.
        for text in [
            "1970-01-01T00:00:00+0200",
            "1904-01-01T00:00:00-0500",
            "1970-01-01T01:00:00",
            "1970-01-01T01:00:00-0100",
            "1970-01-01T01:00:01+0100",
            "1970-01-01T00:00:00.001Z",
            "1970-12-31T19:00:00-0500",
            "1971-01-01T00:00:00Z",
        ] {
            assert!(read(text).is_some(), "{text}");
        }
    }

    #[test]
    fn dates_and_times_that_exist_are_read() {
        for text in [
            "2024-02-29T00:00:00",
            "2000-02-29T23:59:59",
            "2023-12-31T00:00:00",
            "1970-01-01T00:00:01",
        ] {
            assert!(read(text).is_some(), "{text}");
        }
    }

    #[test]
    fn a_malformed_zero_or_impossible_value_is_no_value() {
        for text in [
            "",
            "2023",
            "2023-07-14",
            "2023-07-14 21:03:11+0200",
            "2023:07:14T21:03:11+0200",
            " 2023-07-14T21:03:11",
            "+023-07-14T21:03:11",
            "2023-07-14T21:03:1é",
            "2023-07-14T21:03:é",
            // Zero.
            "0000-00-00T00:00:00Z",
            "0000-01-01T00:00:00Z",
            // Out of range.
            "2023-00-14T21:03:11Z",
            "2023-13-14T21:03:11Z",
            "2023-07-00T21:03:11Z",
            "2023-07-32T21:03:11Z",
            "2023-06-31T21:03:11Z",
            "2023-02-29T21:03:11Z",
            "1900-02-29T21:03:11Z",
            "2023-07-14T24:00:00Z",
            "2023-07-14T21:60:11Z",
            "2023-07-14T21:03:60Z",
            // The fraction.
            "2023-07-14T21:03:11.",
            "2023-07-14T21:03:11.+0200",
            "2023-07-14T21:03:11.1.2Z",
            "2023-07-14T21:03:11.1é",
            "2023-07-14T21:03:11:123Z",
            // The offset.
            "2023-07-14T21:03:11z",
            "2023-07-14T21:03:11+",
            "2023-07-14T21:03:11+2",
            "2023-07-14T21:03:11+15",
            "2023-07-14T21:03:11-13",
            "2023-07-14T21:03:11+02:",
            "2023-07-14T21:03:11+2:00",
            "2023-07-14T21:03:11+02:0",
            "2023-07-14T21:03:11+020",
            "2023-07-14T21:03:11+02000",
            "2023-07-14T21:03:11 0200",
            "2023-07-14T21:03:11é200",
            "2023-07-14T21:03:11+é00",
            "2023-07-14T21:03:11+0260",
            "2023-07-14T21:03:11+1401",
            "2023-07-14T21:03:11-1201",
            "2023-07-14T21:03:11+9900",
            "2023-07-14T21:03:11+0200\0",
            "2023-07-14T21:03:11Z\n",
        ] {
            assert_eq!(read(text), None, "{text:?}");
        }
    }

    fn table(count: u32, entries: &[(u32, &[u8])]) -> Vec<u8> {
        let mut table = [0u32.to_be_bytes(), count.to_be_bytes()].concat();
        for (size, entry) in entries {
            table.extend(size.to_be_bytes());
            table.extend(*entry);
        }
        table
    }

    #[test]
    fn a_key_is_found_by_its_place_whatever_the_table_claims() {
        let entries: [(u32, &[u8]); 3] = [(9, b"mdtaa"), (9, b"udtab"), (9, b"mdtab")];
        assert_eq!(key_number(&table(3, &entries), "b"), Some(3));
        assert_eq!(key_number(&table(3, &entries), "c"), None);
        // The count ends the table early, and a false one does not extend it.
        assert_eq!(key_number(&table(2, &entries), "b"), None);
        assert_eq!(key_number(&table(0, &entries), "a"), None);
        assert_eq!(key_number(&table(u32::MAX, &entries), "b"), Some(3));
        assert_eq!(key_number(&table(u32::MAX, &entries), "c"), None);
        // A size that cannot be right ends it, also one that does not move forward.
        for size in [0, 4, 7, 10, u32::MAX] {
            let entries: [(u32, &[u8]); 2] = [(size, b"mdta"), (9, b"mdtab")];
            assert_eq!(key_number(&table(u32::MAX, &entries), "b"), None, "{size}");
        }
        for short in 0..8 {
            assert_eq!(key_number(&vec![0xff; short], "b"), None);
        }
    }

    #[test]
    fn only_the_metadata_of_the_movie_and_its_tracks_is_hidden() {
        let atom = |kind: &[u8; 4], body: &[u8]| {
            let size = body.len() as u32 + 8;
            [&size.to_be_bytes()[..], kind, body].concat()
        };
        let movie = |meta: &[u8; 4], udta: &[u8; 4]| {
            let long = [&[0, 0, 0, 1], &udta[..], &[0, 0, 0, 0, 0, 0, 0, 18], b"xy"].concat();
            let trak = [
                atom(udta, b""),
                atom(b"mdia", &atom(b"meta", b"")),
                atom(meta, b"1"),
            ];
            [
                atom(b"mvhd", b"meta"),
                atom(meta, b"123"),
                atom(b"trak", &trak.concat()),
                long,
                atom(meta, b""),
                // Cut short.
                b"\0\0\0\x09meta".to_vec(),
            ]
            .concat()
        };
        let mut hidden = movie(b"meta", b"udta");
        hide_metadata(&mut hidden);
        assert_eq!(hidden, movie(b"free", b"free"));
    }
}
