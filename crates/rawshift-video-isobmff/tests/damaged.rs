//! Damaged files that would fill the memory or the stack, which aborts the process.
//!
//! A test of such files runs itself again in a process that may use little memory, so that a
//! regression fails that test, and does not take down the machine or the other tests.

// Other systems have no `ulimit -v`, or do not enforce it.
#![cfg(target_os = "linux")]

use std::io::Cursor;
use std::process::Command;

use rawshift_video_core::{Demuxer, Track};
use rawshift_video_isobmff::IsoBmffDemuxer;

/// Set in the process with the limits.
const LIMITED: &str = "RAWSHIFT_TEST_LIMITED";
/// What that process prints at the end. Without it, a filter that matches no test would pass.
const DONE: &str = "every damaged file was read";
/// The address space of that process, in KiB. A test needs about 0.2 GB of it, mostly unused.
const MEMORY_KIB: &str = "1000000";
/// The stack of the thread that opens the files: the default of a Rust thread.
const STACK_BYTES: usize = 2 << 20;

/// Run `test`, the body of the test called `name`, under the limits.
fn limited(name: &str, test: fn()) {
    if std::env::var_os(LIMITED).is_some() {
        let thread = std::thread::Builder::new().stack_size(STACK_BYTES);
        let result = thread.spawn(test).expect("a thread").join();
        assert!(result.is_ok(), "see the panic above");
        println!("{DONE}");
        return;
    }

    let output = Command::new("sh")
        // Without a core dump, if it aborts.
        .args([
            "-c",
            r#"ulimit -c 0; ulimit -v "$0" && exec "$@""#,
            MEMORY_KIB,
        ])
        .arg(std::env::current_exe().expect("the path of this test"))
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(LIMITED, "1")
        .output()
        .expect("sh runs");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The last line names the file that was read when the process ended.
    let end: Vec<_> = stderr.lines().rev().take(8).collect();
    assert!(
        output.status.success() && stdout.contains(DONE),
        "{}, and from the last line back: {end:#?}",
        output.status
    );
}

/// The types of the atoms in [`file`] that hold others.
const HOLDERS: [&str; 13] = [
    "moov", "trak", "edts", "mdia", "minf", "dinf", "stbl", "avc1", "mp4a", "mvex", "udta", "moof",
    "traf",
];

fn atom(kind: &str, body: &[u8]) -> Vec<u8> {
    let size = u32::try_from(body.len() + 8).expect("a small atom");
    [&size.to_be_bytes()[..], kind.as_bytes(), body].concat()
}

/// Big-endian numbers.
fn numbers(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

const MATRIX: [u32; 9] = [1 << 16, 0, 0, 0, 1 << 16, 0, 0, 0, 1 << 30];

/// A file with a video and an audio track, and one fragment. `change` gets the type and the
/// body of each atom in the `moov` and the `moof`, the inner ones first.
fn file(change: &dyn Fn(&str, &mut Vec<u8>)) -> Vec<u8> {
    let atom = |kind: &str, parts: &[&[u8]]| {
        let mut body = parts.concat();
        change(kind, &mut body);
        atom(kind, &body)
    };
    let track = |id: u32, handler: &[u8; 4], entry: &[u8], tables: &[&[u8]]| {
        let samples = [
            atom("stsd", &[&numbers(&[0, 1]), entry]),
            atom("stts", &[&numbers(&[0, 1, 4, 10])]),
            atom("stsc", &[&numbers(&[0, 1, 1, 4, 1])]),
            atom("stsz", &[&numbers(&[0, 0, 4, 4, 4, 4, 4])]),
            // As FFmpeg writes it for AAC.
            atom(
                "sgpd",
                &[&[1, 0, 0, 0], b"roll", &numbers(&[2, 1]), &[0xff; 2]],
            ),
        ];
        let url = atom("url ", &[&numbers(&[1])]);
        let dinf = atom("dinf", &[&atom("dref", &[&numbers(&[0, 1]), &url])]);
        let stbl = atom("stbl", &[&samples.concat(), &tables.concat()]);
        let mdia = [
            atom("mdhd", &[&numbers(&[0, 0, 0, 1000, 40, 0])]),
            atom("hdlr", &[&[0; 8], handler, &[0; 13]]),
            atom("minf", &[&dinf, &stbl]),
        ];
        let size = [numbers(&MATRIX), numbers(&[64 << 16, 48 << 16])].concat();
        let trak = [
            atom(
                "tkhd",
                &[&numbers(&[3, 0, 0, id, 0, 40, 0, 0, 0, 0]), &size],
            ),
            atom(
                "edts",
                &[&atom("elst", &[&numbers(&[0, 1, 40, 0, 1 << 16])])],
            ),
            atom("mdia", &[&mdia.concat()]),
        ];
        atom("trak", &[&trak.concat()])
    };

    let mut visual = [0; 78];
    (visual[25], visual[27]) = (64, 48);
    let avcc = atom(
        "avcC",
        &[&[1, 66, 0, 30, 0xff, 0xe1, 0, 1, 0x67, 1, 0, 1, 0x68]],
    );
    let colr = atom("colr", &[b"nclx", &[0, 1, 0, 1, 0, 1, 0]]);
    let video = track(
        1,
        b"vide",
        &atom("avc1", &[&visual, &avcc, &colr]),
        &[
            &atom("ctts", &[&numbers(&[0, 1, 4, 0])]),
            &atom("stss", &[&numbers(&[0, 1, 1])]),
            &atom("stco", &[&numbers(&[0, 1, 24])]),
        ],
    );
    let config = [&[4, 13, 0x40, 0x15][..], &[0; 11], &[6, 1, 2]].concat();
    let esds = atom("esds", &[&[0; 4], &[3, 21, 0, 1, 0], &config]);
    let audio = track(
        2,
        b"soun",
        &atom("mp4a", &[&[0; 28], &esds]),
        &[&atom("co64", &[&numbers(&[0, 1, 0, 40])])],
    );

    let mvhd = [numbers(&[0, 0, 0, 1000, 40]), vec![0; 80]].concat();
    let trex = |id| atom("trex", &[&numbers(&[0, id, 1, 10, 4, 0])]);
    let moov = [
        atom("mvhd", &[&mvhd]),
        video,
        audio,
        atom("mvex", &[&atom("mehd", &[&[0; 8]]), &trex(1), &trex(2)]),
        atom("udta", &[]),
    ];
    // Its data starts with the one of the file.
    let traf = [
        atom("tfhd", &[&numbers(&[1, 1, 0, 24])]),
        atom("tfdt", &[&numbers(&[0, 40])]),
        atom("trun", &[&numbers(&[0, 2])]),
    ];
    [
        self::atom("ftyp", b"isom\0\0\0\0"),
        self::atom("mdat", &[0x65; 256]),
        atom("moov", &[&moov.concat()]),
        atom("moof", &[&atom("traf", &[&traf.concat()])]),
    ]
    .concat()
}

/// [`file`] with `extra` at the end of every atom of type `place`.
fn file_with(place: &str, extra: &[u8]) -> Vec<u8> {
    file(&|kind, body| {
        if kind == place {
            body.extend(extra);
        }
    })
}

/// Open a file and read it to the end, and tell its tracks and the number of its packets, or
/// `None` if it does not open. `what` describes the file.
fn read(what: &str, bytes: Vec<u8>) -> Option<(Vec<Track>, usize)> {
    eprintln!("{what}");
    let mut demuxer = IsoBmffDemuxer::open(Cursor::new(bytes)).ok()?;
    let packets = std::iter::from_fn(|| demuxer.next_packet().expect("samples are in the file"));
    let packets = packets.count();
    Some((demuxer.tracks().to_vec(), packets))
}

/// Read the file without damage.
fn undamaged() -> Option<(Vec<Track>, usize)> {
    let read = read("undamaged", file(&|_, _| {}));
    let (tracks, packets) = read.as_ref().expect("it opens");
    assert!(matches!(tracks[..], [Track::Video(_), Track::Audio(_)]));
    assert_eq!(*packets, 4 + 4 + 2);
    read
}

/// Check that atoms that rawshift does not use change nothing, wherever they are.
fn assert_unused(what: &str, extra: &[u8]) {
    let expected = undamaged();
    for place in HOLDERS {
        let damaged = file_with(place, extra);
        assert_eq!(read(&format!("{what} in {place}"), damaged), expected);
    }
}

/// `depth` atoms of type `kind`, each in the one before, after `fields`.
fn nested(kind: &str, fields: &[u8], depth: usize) -> Vec<u8> {
    let step = 8 + fields.len();
    (1..=depth)
        .rev()
        .flat_map(|left| {
            [
                &((left * step) as u32).to_be_bytes(),
                kind.as_bytes(),
                fields,
            ]
            .concat()
        })
        .collect()
}

/// `depth` descriptors with this tag, each in the one before, after `fields`.
fn nested_descriptors(tag: u8, fields: &[u8], depth: usize) -> Vec<u8> {
    let step = 5 + fields.len();
    (1..=depth)
        .rev()
        .flat_map(|left| {
            let size = left * step - 5;
            let digit = |place: u32| ((size >> (7 * place)) & 0x7f) as u8;
            let size = [digit(3) | 0x80, digit(2) | 0x80, digit(1) | 0x80, digit(0)];
            [&[tag][..], &size, fields].concat()
        })
        .collect()
}

#[test]
fn a_sample_group_description_with_a_false_count() {
    limited("a_sample_group_description_with_a_false_count", || {
        // One changed byte of what FFmpeg writes, and the most it can claim.
        for count in [0xff00_0001, u32::MAX] {
            let counts = [2, count].map(u32::to_be_bytes).concat();
            let sgpd = atom(
                "sgpd",
                &[b"\x01\0\0\0roll", &counts[..], b"\xff\xff"].concat(),
            );
            assert_unused("sgpd", &sgpd);
        }
    });
}

#[test]
fn item_locations_that_take_no_bytes() {
    limited("item_locations_that_take_no_bytes", || {
        // Each has 65535 extents, and all sizes are 0.
        let items = [0, 0, 0, 0, 0xff, 0xff].repeat(4000);
        let iloc = [&[0; 6], &4000u16.to_be_bytes()[..], &items].concat();
        assert_unused("iloc", &atom("iloc", &iloc));
    });
}

#[test]
fn many_runs_that_state_nothing_about_their_samples() {
    limited("many_runs_that_state_nothing_about_their_samples", || {
        let runs = atom("trun", &numbers(&[0, 4096])).repeat(40_000);
        let traf = [atom("tfhd", &numbers(&[0, 1])), runs.clone()].concat();
        let expected = undamaged();
        for place in HOLDERS {
            // In a `moof`, it is a fragment of the first track, whose samples end with the file.
            let read = read(
                &format!("traf in {place}"),
                file_with(place, &atom("traf", &traf)),
            );
            if place != "moof" {
                assert_eq!(read, expected);
            }
            assert!(read.is_some());
        }
        for place in ["moov", "stbl", "moof", "traf"] {
            assert!(read(&format!("trun in {place}"), file_with(place, &runs)).is_some());
        }
    });
}

#[test]
fn every_other_unused_atom_with_a_false_count() {
    limited("every_other_unused_atom_with_a_false_count", || {
        for kind in [
            "sgpd",
            "sbgp",
            "subs",
            "saiz",
            "saio",
            "senc",
            "tref",
            "cslg",
            "tfra",
            "mfra",
            "sidx",
            "emsg",
            "prft",
            "iloc",
            "iinf",
            "iprp",
            "ipco",
            "ipma",
            "iref",
            "pitm",
            "ilst",
            "meta",
            "udta",
            "keys",
            "cmpd",
            "uncC",
            "uncv",
            "ftab",
            "tx3g",
            "chnl",
            "pcmC",
            "ipcm",
            "lpcm",
            "dOps",
            "Opus",
            "dfLa",
            "fLaC",
            "dac3",
            "dec3",
            "damr",
            "samr",
            "wave",
            "esds",
            "lhvC",
            "vp08",
            "wvtt",
            "free",
            "skip",
            "\u{fffd}!",
        ] {
            for start in [0u8, 1, 2, 0xff] {
                let body = [&[start, 0, 0, 0][..], &[0xff; 60]].concat();
                assert_unused(kind, &atom(kind, &body));
                // Counts that start later, after a type or a small number.
                let body = [&[start, 0, 0, 0][..], &[0; 8], &[0xff; 52]].concat();
                assert_unused(kind, &atom(kind, &body));
            }
        }
    });
}

#[test]
fn every_used_table_with_a_false_count() {
    limited("every_used_table_with_a_false_count", || {
        undamaged();
        for (table, count_at) in [
            ("stts", 4),
            ("ctts", 4),
            ("stss", 4),
            ("stsc", 4),
            ("stsz", 8),
            ("stco", 4),
            ("co64", 4),
            ("elst", 4),
            ("dref", 4),
        ] {
            for count in [0, 5, 0xff00_0001, u32::MAX] {
                let damaged = file(&|kind, body| {
                    if kind == table {
                        body[count_at..count_at + 4].copy_from_slice(&count.to_be_bytes());
                    }
                });
                assert_eq!(read(&format!("{table} of {count}"), damaged), None);
            }
        }
        // A common size of the samples makes the table end there, whatever their number.
        let damaged = file(&|kind, body| {
            if kind == "stsz" {
                *body = numbers(&[0, 1, u32::MAX]);
            }
        });
        assert!(read("stsz with a common size", damaged).is_some());

        // Only the first sample entry is read.
        let damaged = file(&|kind, body| {
            if kind == "stsd" {
                body[4..8].fill(0xff);
            }
        });
        assert_eq!(read("stsd", damaged), undamaged());

        // The counts of NAL units, in the configuration records.
        let hvcc = |counts: &[u8]| [&[1; 22], counts].concat();
        for (entry, config, record) in [
            ("avc1", "avcC", [1, 66, 0, 30, 0xff, 0xff].to_vec()),
            ("avc1", "avcC", [1, 66, 0, 30, 0xff, 0xe0, 0xff].to_vec()),
            ("hvc1", "hvcC", hvcc(&[0xff])),
            ("hvc1", "hvcC", hvcc(&[1, 0, 0xff, 0xff])),
            (
                "hev1",
                "hvcC",
                hvcc(&[&[1, 0, 0x01, 0xff][..], &[0; 64]].concat()),
            ),
        ] {
            let entry = atom(entry, &[&[0; 78][..], &atom(config, &record)].concat());
            let damaged = file(&|kind, body| {
                if kind == "stsd" {
                    *body = [&numbers(&[0, 1]), &entry[..]].concat();
                }
            });
            assert_eq!(read(config, damaged), None);
        }
    });
}

#[test]
fn atoms_nested_without_end() {
    limited("atoms_nested_without_end", || {
        let expected = undamaged();
        for kind in [
            "moov", "trak", "edts", "mdia", "minf", "dinf", "stbl", "mvex", "moof", "traf", "udta",
            "mfra", "iprp", "ipco", "stsd", "dref", "meta", "iinf", "avc1", "mp4a", "wave", "free",
        ] {
            let fields = match kind {
                "stsd" | "dref" => numbers(&[0, 1]),
                "meta" => [vec![0; 4], atom("hdlr", &[0; 25])].concat(),
                "iinf" => [0, 0, 0, 0, 0, 1].to_vec(),
                "avc1" => vec![0; 78],
                "mp4a" => vec![0; 28],
                _ => Vec::new(),
            };
            let extra = nested(kind, &fields, 5000);
            for place in HOLDERS {
                let read = read(
                    &format!("nested {kind} in {place}"),
                    file_with(place, &extra),
                );
                // No atom of these types belongs into one of its own type.
                if kind == place && place != "moof" {
                    assert_eq!(read, expected);
                }
            }
        }
    });
}

#[test]
fn descriptors_nested_without_end() {
    limited("descriptors_nested_without_end", || {
        let expected = undamaged();
        for (tag, fields) in [(3, 3), (4, 13)] {
            let descriptors = nested_descriptors(tag, &vec![0; fields], 5000);
            let esds = atom("esds", &[&[0; 4], &descriptors[..]].concat());
            for esds in [atom("wave", &esds), esds] {
                assert_eq!(read("esds in mp4a", file_with("mp4a", &esds)), expected);
                assert_eq!(read("esds in avc1", file_with("avc1", &esds)), expected);
                assert_eq!(read("esds in stbl", file_with("stbl", &esds)), expected);
            }
        }
    });
}

#[test]
fn any_four_bytes_of_the_headers_overwritten() {
    limited("any_four_bytes_of_the_headers_overwritten", || {
        undamaged();
        let whole = file(&|_, _| {});
        let headers = 16 + 8 + 256..whole.len() - 3;
        let mut opened = 0;
        for at in headers.clone() {
            let mut damaged = whole.clone();
            damaged[at..at + 4].fill(0xff);
            opened += usize::from(read(&format!("overwritten at {at}"), damaged).is_some());
        }
        // Much of the damage is to numbers that do not keep a file from opening.
        assert!(opened > headers.len() / 4, "{opened} of {headers:?}");
    });
}

/// FFmpeg writes AC-3 into MOV files without the atom that `mp4-atom` requires.
#[test]
fn an_audio_track_needs_only_the_type_of_its_sample_entry() {
    use rawshift_video_core::AudioCodecId::{Aac, Ac3, Flac, Opus};

    for (kind, codec) in [
        (b"mp4a", Aac),
        (b"Opus", Opus),
        (b"fLaC", Flac),
        (b"ac-3", Ac3),
        (b"ec-3", Ac3),
    ] {
        let mut bytes = file(&|kind, body| {
            if kind == "mp4a" {
                body.clear();
            }
        });
        let at = bytes.windows(4).position(|four| four == b"mp4a");
        let at = at.expect("the sample entry is there");
        bytes[at..at + 4].copy_from_slice(kind);
        let (tracks, packets) = read("an empty audio entry", bytes).expect("it opens");
        let audio = tracks[1].as_audio().expect("an audio track");
        assert_eq!((&audio.codec, packets), (&codec, 10));
    }
}
