//! Demuxing of files built here item by item, so that every offset, flag, and
//! time is known.

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rawshift_core::metadata::URational;
use rawshift_core::{BitDepth, MetadataNamespace, MetadataValue};
use rawshift_video_core::{
    AudioCodecId, ChromaSubsampling, ContainerId, Demuxer, SeekMode, SeekTo, Track, TrackId,
    VideoCodecId, VideoError, VideoResult,
};
use rawshift_video_mxf::MxfDemuxer;

const VIDEO: TrackId = TrackId::new(2);
const AUDIO: TrackId = TrackId::new(3);
const PICTURE: [u8; 4] = [0x15, 1, 5, 1];
const SOUND: [u8; 4] = [0x16, 1, 1, 1];

const MPEG_2: [u8; 8] = [4, 1, 2, 2, 1, 4, 3, 0];
const DNXHD: [u8; 8] = [4, 1, 2, 2, 0x71, 0, 0, 0];
const FRAME_MPEG: [u8; 8] = [0x0d, 1, 3, 1, 2, 4, 0x60, 1];
const FRAME_VC3: [u8; 8] = [0x0d, 1, 3, 1, 2, 0x11, 1, 0];
const CLIP_VC3: [u8; 8] = [0x0d, 1, 3, 1, 2, 0x11, 2, 0];
const FRAME_WAVE: [u8; 8] = [0x0d, 1, 3, 1, 2, 6, 1, 0];
const CLIP_WAVE: [u8; 8] = [0x0d, 1, 3, 1, 2, 6, 2, 0];

const CLOSED: u8 = 4;
const OPEN: u8 = 1;

fn label(name: [u8; 8]) -> Vec<u8> {
    [&[6, 0x0e, 0x2b, 0x34, 4, 1, 1, 1][..], &name].concat()
}

fn klv(key: [u8; 12], value: &[u8]) -> Vec<u8> {
    let mut out = vec![6, 0x0e, 0x2b, 0x34];
    out.extend(key);
    out.push(0x83);
    out.extend(&(value.len() as u32).to_be_bytes()[1..]);
    out.extend(value);
    out
}

fn element(number: [u8; 4], value: &[u8]) -> Vec<u8> {
    let [a, b, c, d] = number;
    klv([1, 2, 1, 1, 0x0d, 1, 3, 1, a, b, c, d], value)
}

fn fill(size: usize) -> Vec<u8> {
    klv([1, 1, 1, 2, 3, 1, 2, 0x10, 1, 0, 0, 0], &vec![0; size])
}

fn items(items: &[(u16, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (tag, value) in items {
        out.extend(tag.to_be_bytes());
        out.extend((value.len() as u16).to_be_bytes());
        out.extend(value);
    }
    out
}

/// A set with the instance identifier `id`.
fn set(kind: u8, id: u8, mut properties: Vec<(u16, Vec<u8>)>) -> Vec<u8> {
    properties.push((0x3c0a, uid(id)));
    let key = [2, 0x53, 1, 1, 0x0d, 1, 1, 1, 1, 1, kind, 0];
    klv(key, &items(&properties))
}

fn uid(id: u8) -> Vec<u8> {
    vec![id; 16]
}

fn uids(ids: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 0, ids.len() as u8, 0, 0, 0, 16];
    out.extend(ids.iter().flat_map(|&id| uid(id)));
    out
}

fn word(value: u32) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn long(value: i64) -> Vec<u8> {
    value.to_be_bytes().to_vec()
}

fn rate(units: u32, seconds: u32) -> Vec<u8> {
    [word(units), word(seconds)].concat()
}

fn text(value: &str) -> Vec<u8> {
    value.encode_utf16().flat_map(u16::to_be_bytes).collect()
}

/// A track to put into a file.
struct Spec {
    id: u32,
    number: [u8; 4],
    /// 1 for pictures and 2 for sound.
    definition: u8,
    edit_rate: (u32, u32),
    duration: i64,
    body_sid: u32,
    /// The kind and the properties of its descriptor.
    descriptor: (u8, Vec<(u16, Vec<u8>)>),
}

fn video(coding: [u8; 8], container: [u8; 8], duration: i64) -> Spec {
    let descriptor = vec![
        (0x3201, label(coding)),
        (0x3004, label(container)),
        (0x3203, word(1920)),
        (0x3202, word(1088)),
        (0x3205, word(1920)),
        (0x3204, word(1080)),
        (0x3301, word(10)),
        (0x3302, word(2)),
        (0x3304, word(0)),
        (0x3305, word(1023)),
        (0x3219, label([4, 1, 1, 1, 3, 4, 0, 0])),
        (0x3210, label([4, 1, 1, 1, 1, 11, 0, 0])),
        (0x321a, label([4, 1, 1, 1, 2, 6, 0, 0])),
    ];
    Spec {
        id: VIDEO.get(),
        number: PICTURE,
        definition: 1,
        edit_rate: (30_000, 1001),
        duration,
        body_sid: 1,
        descriptor: (0x28, descriptor),
    }
}

/// 48 kHz mono in 16 bits.
fn audio(container: [u8; 8], edit_rate: (u32, u32), duration: i64) -> Spec {
    let descriptor = vec![
        (0x3004, label(container)),
        (0x3d03, rate(48_000, 1)),
        (0x3d07, word(1)),
        (0x3d01, word(16)),
        (0x3d0a, vec![0, 2]),
    ];
    Spec {
        id: AUDIO.get(),
        number: SOUND,
        definition: 2,
        edit_rate,
        duration,
        body_sid: 1,
        descriptor: (0x48, descriptor),
    }
}

/// The header metadata: a primer pack, and the sets for `specs`. There is one
/// package per essence container.
fn metadata(specs: &[Spec]) -> Vec<u8> {
    let primer = klv([2, 5, 1, 1, 0x0d, 1, 2, 1, 1, 5, 1, 0], &[0; 8]);
    let time = vec![0x07, 0xe8, 1, 6, 10, 20, 30, 0];
    let mut out = [
        primer,
        // A private item, whose key is not in the register.
        [&[0x80; 16][..], &[3, 1, 2, 3]].concat(),
        fill(20),
        set(0x2f, 200, vec![(0x3b02, time.clone())]),
        set(
            0x30,
            201,
            vec![(0x3c01, text("Maker")), (0x3c02, text("Recorder"))],
        ),
        set(0x36, 202, vec![(0x4405, time)]),
    ]
    .concat();
    let mut sids: Vec<_> = specs.iter().map(|spec| spec.body_sid).collect();
    sids.dedup();
    for sid in sids {
        let base = sid as u8 * 40;
        let (mut tracks, mut descriptors) = (Vec::new(), Vec::new());
        for (spec, id) in specs.iter().filter(|s| s.body_sid == sid).zip(base + 10..) {
            let definition = label([1, 3, 2, 2, spec.definition, 0, 0, 0]);
            let (units, seconds) = spec.edit_rate;
            out.extend(set(
                0x3b,
                id,
                vec![
                    (0x4801, word(spec.id)),
                    (0x4804, spec.number.to_vec()),
                    (0x4b01, rate(units, seconds)),
                    (0x4803, uid(id + 10)),
                ],
            ));
            out.extend(set(
                0x0f,
                id + 10,
                vec![(0x0201, definition), (0x0202, long(spec.duration))],
            ));
            let (kind, mut descriptor) = spec.descriptor.clone();
            descriptor.push((0x3006, word(spec.id)));
            out.extend(set(kind, id + 20, descriptor));
            tracks.push(id);
            descriptors.push(id + 20);
        }
        // A timecode track has no essence.
        out.extend(set(
            0x3b,
            base,
            vec![(0x4801, word(1)), (0x4803, uid(base + 1))],
        ));
        let timecode = label([1, 3, 2, 1, 1, 0, 0, 0]);
        out.extend(set(0x0f, base + 1, vec![(0x0201, timecode)]));
        tracks.push(base);

        out.extend(set(0x44, base + 2, vec![(0x3f01, uids(&descriptors))]));
        let package = [sid as u8; 32].to_vec();
        out.extend(set(
            0x37,
            base + 3,
            vec![
                (0x4401, package.clone()),
                (0x4403, uids(&tracks)),
                (0x4701, uid(base + 2)),
            ],
        ));
        out.extend(set(
            0x23,
            base + 4,
            vec![
                (0x2701, package),
                (0x3f07, word(sid)),
                (0x3f06, word(sid + 10)),
            ],
        ));
    }
    out
}

/// A segment for the index of body 1. `units` are `(temporal offset, flags, offset)`.
fn index(start: i64, unit_size: u32, units: &[(i8, u8, u64)]) -> Vec<u8> {
    index_of(1, start, unit_size, units)
}

/// A segment that names its index and not its body, as [`metadata`] links them.
fn index_of(body_sid: u32, start: i64, unit_size: u32, units: &[(i8, u8, u64)]) -> Vec<u8> {
    let mut properties = vec![
        (0x3f0b, rate(30_000, 1001)),
        (0x3f0c, long(start)),
        (0x3f0d, long(units.len() as i64)),
        (0x3f05, word(unit_size)),
        (0x3f06, word(body_sid + 10)),
    ];
    if !units.is_empty() {
        let mut entries = [word(units.len() as u32), word(11)].concat();
        for (temporal, flags, offset) in units {
            entries.extend([*temporal as u8, 0, *flags]);
            entries.extend(offset.to_be_bytes());
        }
        properties.push((0x3f0a, entries));
    }
    klv(
        [2, 0x53, 1, 1, 0x0d, 1, 2, 1, 1, 0x10, 1, 0],
        &items(&properties),
    )
}

/// One partition of a file.
#[derive(Default)]
struct Part {
    /// Metadata and index segments.
    head: Vec<u8>,
    body_sid: u32,
    body_offset: u64,
    essence: Vec<u8>,
}

/// How a reader can find the partitions.
#[derive(Clone, Copy, PartialEq)]
enum Finish {
    /// By the pack at the end.
    RandomIndex,
    /// By the footer's place in the header.
    Footer,
    /// Not at all, as in a recording that was cut off.
    Nothing,
}

/// Put a file together. The first part is the header, and the last the footer.
fn file(status: u8, parts: &[Part], finish: Finish) -> Vec<u8> {
    const PACK: usize = 20 + 88;

    let mut starts = Vec::new();
    let mut at = 0;
    for part in parts {
        starts.push(at as u64);
        at += PACK + part.head.len() + part.essence.len();
    }
    let footer = match finish {
        Finish::Nothing => 0,
        _ => *starts.last().unwrap(),
    };
    let mut out = Vec::new();
    for (at, part) in parts.iter().enumerate() {
        let kind = match at {
            0 => 2,
            _ if at == parts.len() - 1 => 4,
            _ => 3,
        };
        let status = if at == 0 { status } else { CLOSED };
        let mut value = vec![0, 1, 0, 2, 0, 0, 0, 1];
        let previous = at.checked_sub(1).map_or(0, |at| starts[at]);
        for place in [starts[at], previous, footer, 0, 0] {
            value.extend(place.to_be_bytes());
        }
        value.extend(word(0));
        value.extend(part.body_offset.to_be_bytes());
        value.extend(word(part.body_sid));
        value.resize(88, 0);
        out.extend(klv([2, 5, 1, 1, 0x0d, 1, 2, 1, 1, kind, status, 0], &value));
        out.extend(&part.head);
        out.extend(&part.essence);
    }
    if finish == Finish::RandomIndex {
        let mut value = Vec::new();
        for (part, start) in parts.iter().zip(&starts) {
            value.extend(word(part.body_sid));
            value.extend(start.to_be_bytes());
        }
        value.extend(word(20 + value.len() as u32 + 4));
        out.extend(klv([2, 5, 1, 1, 0x0d, 1, 2, 1, 1, 0x11, 1, 0], &value));
    }
    out
}

/// `(temporal offset, picture type)` of I P B B I P B B, as they are stored.
const PICTURES: [(i8, u8); 8] = [
    (0, 0x00),
    (1, 0x20),
    (1, 0x30),
    (-2, 0x30),
    (0, 0x00),
    (1, 0x20),
    (1, 0x30),
    (-2, 0x30),
];

/// The samples in each content package at 29.97 frames per second.
const SAMPLES: [usize; 8] = [1602, 1601, 1602, 1601, 1602, 1602, 1601, 1602];

/// Eight content packages, each with a system item, a picture, and sound, in
/// two body partitions.
fn camera_file(status: u8, finish: Finish, with_index: bool, duration: i64) -> Vec<u8> {
    let mut packages = Vec::new();
    let mut units = Vec::new();
    let mut offset = 0;
    for (at, (&samples, &(temporal, flags))) in SAMPLES.iter().zip(&PICTURES).enumerate() {
        let package = [
            klv([2, 0x53, 1, 1, 0x0d, 1, 3, 1, 4, 1, 1, 0], &[9; 5]),
            element(PICTURE, &vec![at as u8; 100 + at]),
            fill(30),
            element(SOUND, &vec![0x80 | at as u8; samples * 2]),
        ]
        .concat();
        units.push((temporal, flags, offset));
        offset += package.len() as u64;
        packages.push(package);
    }
    let specs = [
        video(MPEG_2, FRAME_MPEG, duration),
        audio(FRAME_WAVE, (30_000, 1001), duration),
    ];
    let body = |from: usize, to: usize| Part {
        head: fill(10),
        body_sid: 1,
        body_offset: units[from].2,
        essence: packages[from..to].concat(),
    };
    let mut parts = vec![
        Part {
            head: metadata(&specs),
            ..Part::default()
        },
        body(0, 5),
        body(5, 8),
    ];
    if finish != Finish::Nothing {
        let mut head = metadata(&specs);
        if with_index {
            head.extend(index(0, 0, &units[..5]));
            head.extend(index(5, 0, &units[5..]));
        }
        parts.push(Part {
            head,
            ..Part::default()
        });
    }
    file(status, &parts, finish)
}

/// A file with one element for the whole of one track.
fn clip_file(spec: Spec, index: Vec<u8>, element: Vec<u8>) -> Vec<u8> {
    let header = Part {
        head: metadata(&[spec]),
        ..Part::default()
    };
    let body = Part {
        head: index,
        body_sid: 1,
        essence: element,
        ..Part::default()
    };
    let parts = [header, body, Part::default()];
    file(CLOSED, &parts, Finish::RandomIndex)
}

fn open(file: Vec<u8>) -> VideoResult<MxfDemuxer<Cursor<Vec<u8>>>> {
    MxfDemuxer::open(Cursor::new(file))
}

/// `(track, pts, dts, duration, keyframe, first byte, size)`.
type Seen = (u32, Option<i64>, i64, u64, bool, u8, usize);

/// Every packet left.
fn rest(demuxer: &mut impl Demuxer) -> Vec<Seen> {
    std::iter::from_fn(|| demuxer.next_packet().expect("a packet"))
        .map(|p| {
            let (dts, duration) = (p.dts.unwrap(), p.duration.unwrap());
            let track = p.track.get();
            (
                track,
                p.pts,
                dts,
                duration,
                p.is_keyframe,
                p.data[0],
                p.data.len(),
            )
        })
        .collect()
}

/// What [`camera_file`] holds. Without an index, only the first picture has a
/// known type, and no picture has a known time.
fn expected(with_index: bool) -> Vec<Seen> {
    let shown = [0, 3, 1, 2, 4, 7, 5, 6];
    let mut out = Vec::new();
    let mut sample = 0;
    for (at, samples) in (0i64..).zip(SAMPLES) {
        let (pts, dts, key) = if with_index {
            (Some(shown[at as usize]), at - 1, at % 4 == 0)
        } else {
            (None, at, at == 0)
        };
        let tag = at as u8;
        out.push((2, pts, dts, 1, key, tag, 100 + at as usize));
        let length = samples as u64;
        out.push((
            3,
            Some(sample),
            sample,
            length,
            true,
            0x80 | tag,
            samples * 2,
        ));
        sample += samples as i64;
    }
    out
}

#[test]
fn a_camera_file_reads_across_its_partitions() {
    for finish in [Finish::RandomIndex, Finish::Footer] {
        let mut demuxer = open(camera_file(CLOSED, finish, true, 8)).unwrap();
        assert_eq!(demuxer.container(), ContainerId::Mxf);
        assert_eq!(rest(&mut demuxer), expected(true));
        assert!(demuxer.next_packet().unwrap().is_none());
    }
}

#[test]
fn descriptors_become_tracks() {
    let demuxer = open(camera_file(CLOSED, Finish::RandomIndex, true, 8)).unwrap();
    // The timecode track is not listed.
    let [Track::Video(video), Track::Audio(audio)] = demuxer.tracks() else {
        panic!("{:?}", demuxer.tracks());
    };
    assert_eq!((video.id, audio.id), (VIDEO, AUDIO));
    assert_eq!((video.codec, video.fourcc), (VideoCodecId::Other, None));
    let size = video.dimensions.unwrap();
    assert_eq!((size.width(), size.height()), (1920, 1080));
    assert_eq!(video.bit_depth, Some(BitDepth::Ten));
    assert_eq!(video.chroma, Some(ChromaSubsampling::Cs422));
    let color = video.color;
    assert_eq!((color.primaries, color.transfer, color.matrix), (9, 18, 9));
    assert!(color.full_range);
    assert_eq!(video.time_base, URational::new(1001, 30_000));
    assert_eq!(video.frame_rate, Some(URational::new(30_000, 1001)));
    assert_eq!(video.frame_count, Some(8));
    let duration = Duration::from_secs_f64(8.0 * 1001.0 / 30_000.0);
    assert_eq!(video.duration, Some(duration));

    assert_eq!(audio.codec, AudioCodecId::Pcm);
    assert_eq!((audio.sample_rate, audio.channels), (Some(48_000), Some(1)));
    assert_eq!(audio.time_base, URational::new(1, 48_000));

    let metadata = demuxer.metadata();
    assert_eq!(metadata.container.duration, Some(duration));
    assert_eq!(
        metadata.container.creation_time.as_deref(),
        Some("2024-01-06T10:20:30")
    );
    assert_eq!(metadata.container.writing_app.as_deref(), Some("Recorder"));
    assert_eq!(
        metadata.container_entry(MetadataNamespace::Other, "mxf.CompanyName"),
        Some(&MetadataValue::Text("Maker".into()))
    );
}

#[test]
fn the_metadata_at_the_end_wins_when_the_header_was_left_open() {
    let count = |status| {
        let mut file = camera_file(status, Finish::RandomIndex, true, 8);
        // Only the header's copy says that there are 9 frames.
        let duration = items(&[(0x0202, long(8))]);
        let at = file.windows(12).position(|w| w == duration).unwrap();
        file[at + 11] = 9;
        let demuxer = open(file).unwrap();
        demuxer.tracks()[0].as_video().unwrap().frame_count
    };
    assert_eq!(count(CLOSED), Some(9));
    assert_eq!(count(OPEN), Some(8));
}

#[test]
fn an_unfinished_recording_reads_up_to_its_last_whole_element() {
    let mut file = camera_file(OPEN, Finish::Nothing, false, -1);
    file.truncate(file.len() - 7);
    let mut demuxer = open(file).unwrap();
    let track = demuxer.tracks()[0].as_video().unwrap();
    assert_eq!((track.duration, track.frame_count), (None, None));
    let mut left = expected(false);
    left.pop();
    assert_eq!(rest(&mut demuxer), left);
}

#[test]
fn a_seek_lands_on_a_picture_that_needs_no_other() {
    let mut demuxer = open(camera_file(CLOSED, Finish::RandomIndex, true, 8)).unwrap();
    let mut seek = |track, to| {
        let landed = demuxer.seek(track, to, SeekMode::Precise).unwrap();
        (landed, rest(&mut demuxer))
    };
    let all = expected(true);
    let time = |frames: f64| SeekTo::Time(Duration::from_secs_f64(frames * 1001.0 / 30_000.0));

    assert_eq!(seek(VIDEO, SeekTo::Timestamp(6)), (4, all[8..].to_vec()));
    assert_eq!(seek(VIDEO, SeekTo::Timestamp(3)), (0, all.clone()));
    assert_eq!(seek(VIDEO, time(4.5)).0, 4);
    assert_eq!(seek(VIDEO, SeekTo::Timestamp(-9)).0, 0);
    assert_eq!(seek(VIDEO, SeekTo::Timestamp(i64::MAX)).0, 4);
    // Sound lands where the pictures do.
    let (landed, packets) = seek(AUDIO, SeekTo::Timestamp(8_100));
    assert_eq!((landed, &packets[..]), (6_406, &all[8..]));

    let missing = demuxer.seek(TrackId::new(1), SeekTo::Timestamp(0), SeekMode::Precise);
    assert!(matches!(missing, Err(VideoError::NoSuchTrack { .. })));
}

#[test]
fn without_an_index_a_seek_counts_from_the_start() {
    let mut demuxer = open(camera_file(CLOSED, Finish::RandomIndex, false, 8)).unwrap();
    assert_eq!(rest(&mut demuxer), expected(false));
    // Which pictures need others is not known.
    let landed = demuxer.seek(VIDEO, SeekTo::Timestamp(6), SeekMode::Precise);
    assert_eq!(landed.unwrap(), 0);
    assert_eq!(rest(&mut demuxer), expected(false));

    // Every picture of this codec stands on its own.
    let essence: Vec<_> = (0..5u8).map(|at| element(PICTURE, &[at; 40])).collect();
    let file = clip_file(video(DNXHD, FRAME_VC3, 5), vec![], essence.concat());
    let mut demuxer = open(file).unwrap();
    for (to, landed) in [(3, 3), (99, 4), (0, 0)] {
        let time = demuxer.seek(VIDEO, SeekTo::Timestamp(to), SeekMode::Precise);
        assert_eq!(time.unwrap(), landed);
        let packets = rest(&mut demuxer);
        assert_eq!(packets.len(), 5 - landed as usize);
        let first = (2, Some(landed), landed, 1, true, landed as u8, 40);
        assert_eq!(packets[0], first);
    }
}

#[test]
fn sound_in_one_piece_is_split_and_starts_anywhere() {
    let samples = 10_000u32;
    let data: Vec<_> = (0..samples)
        .flat_map(|n| (n as u16).to_be_bytes())
        .collect();
    // One label says it is in one piece, and one is wrong about that.
    for container in [CLIP_WAVE, FRAME_WAVE] {
        let spec = audio(container, (48_000, 1), samples.into());
        let mut demuxer = open(clip_file(spec, vec![], element(SOUND, &data))).unwrap();
        let times: Vec<_> = rest(&mut demuxer)
            .iter()
            .map(|p| (p.1.unwrap(), p.3, p.6))
            .collect();
        assert_eq!(
            times,
            [(0, 4096, 8192), (4096, 4096, 8192), (8192, 1808, 3616)]
        );
        let landed = demuxer.seek(AUDIO, SeekTo::Timestamp(9_000), SeekMode::Precise);
        assert_eq!(landed.unwrap(), 9_000);
        let packet = demuxer.next_packet().unwrap().unwrap();
        assert_eq!(packet.data[..2], 9_000u16.to_be_bytes());
        assert_eq!((packet.pts, packet.duration), (Some(9_000), Some(1_000)));
        assert!(demuxer.next_packet().unwrap().is_none());
        let landed = demuxer.seek(AUDIO, SeekTo::Timestamp(99_999), SeekMode::Precise);
        assert_eq!(landed.unwrap(), 9_999);
    }
}

#[test]
fn pictures_in_one_piece_are_split_by_the_index() {
    let clip: Vec<_> = (0..4u8).flat_map(|at| [at; 50]).collect();
    let equal = index(0, 50, &[]);
    let listed = index(0, 0, &[(0, 0, 0), (0, 0, 50), (0, 0, 100), (0, 0, 150)]);
    for (container, index) in [
        (CLIP_VC3, equal.clone()),
        (CLIP_VC3, listed),
        // As some writers label their OP-Atom files.
        (FRAME_VC3, equal),
    ] {
        let spec = video(DNXHD, container, 4);
        let mut demuxer = open(clip_file(spec, index, element(PICTURE, &clip))).unwrap();
        let all: Vec<Seen> = (0..4)
            .map(|at| (2, Some(at), at, 1, true, at as u8, 50))
            .collect();
        assert_eq!(rest(&mut demuxer), all);
        let landed = demuxer.seek(VIDEO, SeekTo::Timestamp(2), SeekMode::Precise);
        assert_eq!(
            (landed.unwrap(), rest(&mut demuxer)),
            (2, all[2..].to_vec())
        );
    }
}

/// A NAL unit of the bits in `text`, and ones up to a whole byte.
fn unit(header: u8, text: &str) -> Vec<u8> {
    let bits: Vec<_> = text.bytes().filter(|&bit| bit != b' ').collect();
    let byte =
        |bits: &[u8]| (0..8).fold(0, |byte, at| byte << 1 | bits.get(at).map_or(1, |b| b & 1));
    let mut out = vec![header];
    out.extend(bits.chunks(8).map(byte));
    out
}

/// H.264 pictures I P B B, and an open group I B B P, as they are stored: whether decoding can
/// start there, the header, the type of the slice, and the number in the order of display.
const AVC_PICTURES: [(bool, u8, &str, u8); 8] = [
    (true, 0x65, "0001000", 0),
    (false, 0x61, "1", 6),
    (false, 0x01, "010", 2),
    (false, 0x01, "010", 4),
    (true, 0x61, "0001000", 12),
    (false, 0x01, "010", 8),
    (false, 0x01, "010", 10),
    (false, 0x61, "1", 18),
];
/// When each is shown.
const AVC_SHOWN: [i64; 8] = [0, 3, 1, 2, 6, 4, 5, 7];
const AVC: [u8; 8] = [4, 1, 2, 2, 1, 0x31, 0x20, 0];
const FRAME_AVC: [u8; 8] = [0x0d, 1, 3, 1, 2, 0x10, 0x60, 1];
const CLIP_AVC: [u8; 8] = [0x0d, 1, 3, 1, 2, 0x10, 0x60, 2];

/// The units of the pictures in [`AVC_PICTURES`]. The first has parameter sets, and that of the
/// open group a recovery point.
fn avc_units() -> Vec<Vec<Vec<u8>>> {
    let profile = "01001101 00000000 00011110";
    let sequence = format!("{profile} 1 1 1 011 00101 0 0001000 00100 1 1");
    let sets = [
        unit(0x67, &sequence),
        unit(0x68, "1 1 00 1 1 1 000 1 1 1 100 1"),
    ];
    let mut out: Vec<_> = AVC_PICTURES
        .iter()
        .map(|(_, header, kind, order)| {
            let id = if *header == 0x65 { "1" } else { "" };
            let slice = format!("1 {kind} 1 0000 {id} {order:06b} 000000 11111111");
            vec![unit(*header, &slice)]
        })
        .collect();
    out[0].splice(0..0, sets);
    out[4].insert(0, vec![6, 6, 1, 0xc4, 0x80]);
    out
}

fn with_start_codes(units: &[Vec<u8>]) -> Vec<u8> {
    let units = units.iter().map(|unit| [&[0, 0, 1], &unit[..]].concat());
    [vec![0], units.collect::<Vec<_>>().concat()].concat()
}

fn with_lengths(units: &[Vec<u8>]) -> Vec<u8> {
    let units = units.iter();
    let units = units.map(|unit| [&(unit.len() as u32).to_be_bytes(), &unit[..]].concat());
    units.collect::<Vec<_>>().concat()
}

/// H.264 in elements of one frame, or in one piece, with an index that has the temporal
/// offsets of the pictures or not, and marks the pictures in `marked`.
fn avc_file(in_one_piece: bool, has_order: bool, marked: Option<&[usize]>) -> Vec<u8> {
    let (mut essence, mut entries) = (Vec::new(), Vec::new());
    for (at, units) in avc_units().iter().enumerate() {
        let data = with_start_codes(units);
        let flags = match marked {
            Some(marked) if marked.contains(&at) => 0x80,
            _ => 0x30,
        };
        // Which stored picture is shown at this place.
        let stored = AVC_SHOWN.iter().position(|&shown| shown == at as i64);
        let temporal = stored.unwrap() as i64 - at as i64;
        let temporal = if has_order { temporal as i8 } else { 0 };
        entries.push((temporal, flags, essence.len() as u64));
        essence.extend(if in_one_piece {
            data
        } else {
            element(PICTURE, &data)
        });
    }
    let container = if in_one_piece { CLIP_AVC } else { FRAME_AVC };
    let mut spec = video(AVC, container, 8);
    // The bitstream has to tell the format.
    spec.descriptor
        .1
        .retain(|(tag, _)| !matches!(tag, 0x3301 | 0x3302));
    let essence = if in_one_piece {
        element(PICTURE, &essence)
    } else {
        essence
    };
    let index = marked.map(|_| index(0, 0, &entries)).unwrap_or_default();
    clip_file(spec, index, essence)
}

#[test]
fn h264_with_start_codes_gets_a_record_lengths_and_display_times() {
    let units = avc_units();
    for (in_one_piece, has_order, marked) in [
        (false, false, Some(&[0, 4][..])),
        (false, true, Some(&[0, 4])),
        // The index marks a picture too many.
        (false, false, Some(&[0, 1, 4, 6])),
        (false, true, Some(&[0, 1, 4, 6])),
        (false, false, None),
        (true, false, Some(&[0, 4])),
        (true, true, Some(&[0, 1, 4])),
    ] {
        let what = format!("in one piece {in_one_piece}, order {has_order}, marks {marked:?}");
        let mut demuxer = open(avc_file(in_one_piece, has_order, marked)).unwrap();
        let track = demuxer.tracks()[0].as_video().unwrap();
        assert_eq!(track.codec, VideoCodecId::H264);
        let record = track.codec_config.as_bytes();
        assert_eq!(record[..6], [1, 77, 0, 30, 0xff, 0xe1]);
        assert_eq!(track.bit_depth, Some(BitDepth::Eight));

        let packets: Vec<_> = std::iter::from_fn(|| demuxer.next_packet().unwrap()).collect();
        assert_eq!(packets.len(), 8, "{what}");
        for (at, packet) in packets.iter().enumerate() {
            assert_eq!(packet.data, with_lengths(&units[at]), "{what}");
            assert_eq!(packet.pts, Some(AVC_SHOWN[at]), "{what}, packet {at}");
            assert_eq!(
                packet.is_keyframe, AVC_PICTURES[at].0,
                "{what}, packet {at}"
            );
        }

        for (target, open_group) in [(7, true), (6, true), (5, false), (0, false), (99, true)] {
            let to = SeekTo::Timestamp(target);
            let landed = demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap();
            let left: Vec<_> = std::iter::from_fn(|| demuxer.next_packet().unwrap()).collect();
            // Without an index, only the first picture is known to be a start.
            let from = if open_group && marked.is_some() { 4 } else { 0 };
            assert_eq!(landed, AVC_SHOWN[from], "{what}, seek to {target}");
            assert!(left == packets[from..], "{what}, seek to {target}");
        }
    }
}

/// The index marks every picture, and only two are a start. A seek asks 4096 of them.
#[test]
fn a_seek_that_asks_too_many_frames_lands_on_the_first() {
    let last = 10 + 4096;
    let (mut essence, mut entries) = (Vec::new(), Vec::new());
    for at in 0..=last {
        let units = match at {
            0 => avc_units().remove(0),
            10 => avc_units()[0][2..].to_vec(),
            _ => {
                let order = at % 32 * 2;
                vec![unit(
                    0x61,
                    &format!("1 1 1 0000 {order:06b} 000000 11111111"),
                )]
            }
        };
        entries.push((0, 0x80, essence.len() as u64));
        essence.extend(element(PICTURE, &with_start_codes(&units)));
    }
    let segments = entries.chunks(200).enumerate();
    let segments: Vec<_> = segments
        .map(|(at, entries)| index(at as i64 * 200, 0, entries))
        .collect();
    let spec = video(AVC, FRAME_AVC, last + 1);
    let mut demuxer = open(clip_file(spec, segments.concat(), essence)).unwrap();
    for (target, expected) in [(last - 1, 10), (last, 0)] {
        let to = SeekTo::Timestamp(target);
        let landed = demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap();
        assert_eq!(landed, expected, "seek to {target}");
        let packet = demuxer.next_packet().unwrap().unwrap();
        assert_eq!((packet.pts, packet.is_keyframe), (Some(expected), true));
    }
}

/// AVC-Intra of some cameras has no parameter sets, and the label says that every picture
/// stands on its own. It is listed and read, and a decoder refuses it for lack of a record.
#[test]
fn avc_intra_without_parameter_sets_is_read_as_it_is_stored() {
    const AVC_INTRA: [u8; 8] = [4, 1, 2, 2, 1, 0x32, 0x21, 1];
    let pictures: Vec<_> = (0..3)
        .map(|_| with_start_codes(&avc_units()[0][2..]))
        .collect();
    let essence: Vec<_> = pictures.iter().map(|data| element(PICTURE, data)).collect();
    let spec = video(AVC_INTRA, FRAME_AVC, 3);
    let mut demuxer = open(clip_file(spec, vec![], essence.concat())).unwrap();
    let track = demuxer.tracks()[0].as_video().unwrap();
    assert_eq!(track.codec, VideoCodecId::H264);
    assert!(track.codec_config.is_empty());
    // What the file states stays.
    assert_eq!(track.bit_depth, Some(BitDepth::Ten));
    for at in 0..3 {
        let packet = demuxer.next_packet().unwrap().unwrap();
        assert_eq!((packet.data, packet.pts), (pictures[0].clone(), Some(at)));
        assert!(packet.is_keyframe);
    }
    let landed = demuxer.seek(VIDEO, SeekTo::Timestamp(2), SeekMode::Precise);
    assert_eq!(landed.unwrap(), 2);
}

#[test]
fn pictures_in_one_piece_without_an_index_are_an_error() {
    let spec = video(DNXHD, CLIP_VC3, 4);
    let mut demuxer = open(clip_file(spec, vec![], element(PICTURE, &[1; 200]))).unwrap();
    assert_eq!(demuxer.tracks().len(), 1);
    let error = demuxer.next_packet().unwrap_err().to_string();
    assert!(error.contains("no index table"), "{error}");
    assert!(demuxer.next_packet().unwrap().is_none());
}

/// An index segment with a duration, and entries of the 15 bytes that `ffmpeg` writes. `frames`
/// of 3 bytes have one each, their number is given as `declared`, and `state` changes the
/// length in their tag. The identifiers come last, where a reader has to find them.
fn long_index(
    duration: i64,
    frames: u32,
    declared: u32,
    state: impl Fn(usize) -> usize,
) -> Vec<u8> {
    let mut entries = [word(declared), word(15)].concat();
    for at in 0..frames {
        entries.extend([0; 3]);
        entries.extend((u64::from(at) * 3).to_be_bytes());
        entries.extend([0; 4]);
    }
    let mut set = items(&[(0x3f0c, long(0)), (0x3f0d, long(duration))]);
    set.extend([0x3f, 0x0a]);
    set.extend((state(entries.len()) as u16).to_be_bytes());
    set.extend(entries);
    set.extend(items(&[(0x3f05, word(0)), (0x3f06, word(11))]));
    klv([2, 0x53, 1, 1, 0x0d, 1, 2, 1, 1, 0x10, 1, 0], &set)
}

/// `frames` frames of 3 bytes, which hold their number.
fn tiny_frames(frames: u32) -> Vec<u8> {
    (0..frames)
        .flat_map(|at| at.to_be_bytes()[1..].to_vec())
        .collect()
}

/// Checks that frames `from` to `to` come next, and then the end: with one error if frames are
/// missing.
fn assert_tiny_frames(demuxer: &mut impl Demuxer, from: u32, to: u32, is_short: bool) {
    for at in from..to {
        let packet = demuxer.next_packet().unwrap().unwrap();
        assert_eq!(packet.data, at.to_be_bytes()[1..], "frame {at}");
        assert_eq!(packet.pts, Some(at.into()));
    }
    if is_short {
        let error = demuxer.next_packet().unwrap_err().to_string();
        assert!(error.contains("frames are missing"), "{error}");
    }
    for _ in 0..2 {
        assert!(demuxer.next_packet().unwrap().is_none());
    }
}

/// The length of the entries wraps to 7 bytes at 4,369 frames, and to none at 34,952.
#[test]
fn an_index_longer_than_its_tag_can_say_is_read_whole() {
    for frames in [4_368, 4_369, 4_400, 34_952] {
        // Some writers give a file in one piece the label of one with a frame per element.
        for container in [CLIP_VC3, FRAME_VC3] {
            let index = long_index(frames.into(), frames, frames, |size| size);
            let spec = video(DNXHD, container, frames.into());
            let file = clip_file(spec, index, element(PICTURE, &tiny_frames(frames)));
            let mut demuxer = open(file).unwrap();
            assert_tiny_frames(&mut demuxer, 0, frames, false);
            for target in [frames - 1, 4_367, 40] {
                let to = SeekTo::Timestamp(target.into());
                let landed = demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap();
                assert_eq!(landed, i64::from(target));
                assert_tiny_frames(&mut demuxer, target, frames, false);
            }
        }
    }
}

#[test]
fn an_index_that_is_too_short_ends_a_track_in_one_piece_with_an_error() {
    let clip = element(PICTURE, &tiny_frames(8));
    // The frames that come out, and what the index states: the frames in all, the entries that
    // are there, and the number and the length that their array gives.
    type State = fn(usize) -> usize;
    let cases: [(u32, i64, u32, u32, State); 6] = [
        // The end of the last frame with an entry is not known.
        (4, 8, 5, 5, |size| size),
        (0, 8, 1, 1, |size| size),
        // More entries than the set has room for. Only the length tells which are there.
        (4, 8, 5, 5_000, |size| size),
        // Damaged lengths.
        (4, 8, 8, 8, |_| 8 + 5 * 15),
        (4, 0, 8, 8, |_| 8 + 5 * 15),
        (0, 8, 8, 8, |_| 8 + 15 + 3),
    ];
    for (read, duration, frames, declared, state) in cases {
        // The identifiers behind a damaged array are not read, so one goes in front of it.
        let index = long_index(duration, frames, declared, state);
        let index = with_body_sid(&index);
        for container in [CLIP_VC3, FRAME_VC3] {
            let spec = video(DNXHD, container, 8);
            let mut demuxer = open(clip_file(spec, index.clone(), clip.clone())).unwrap();
            assert_tiny_frames(&mut demuxer, 0, read, true);
            // The same after a seek, also past the last frame that is known.
            for target in [0, 7] {
                let to = SeekTo::Timestamp(target);
                let landed = demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap();
                assert!(landed <= read.into());
                assert_tiny_frames(&mut demuxer, landed as u32, read, true);
            }
        }
    }
}

/// Puts the identifier of body 1 at the start of an index segment.
fn with_body_sid(segment: &[u8]) -> Vec<u8> {
    let set = [items(&[(0x3f07, word(1))]), segment[20..].to_vec()].concat();
    klv([2, 0x53, 1, 1, 0x0d, 1, 2, 1, 1, 0x10, 1, 0], &set)
}

/// Without any entry, no frame can be told from the rest, whatever the label says.
#[test]
fn an_index_that_lost_all_entries_does_not_make_one_frame_of_a_track() {
    let index = with_body_sid(&long_index(8, 8, 8, |_| 7));
    for container in [CLIP_VC3, FRAME_VC3] {
        let spec = video(DNXHD, container, 8);
        let clip = element(PICTURE, &tiny_frames(8));
        let mut demuxer = open(clip_file(spec, index.clone(), clip)).unwrap();
        let error = demuxer.next_packet().unwrap_err().to_string();
        assert!(error.contains("no index table"), "{error}");
        assert!(demuxer.next_packet().unwrap().is_none());
    }
}

#[test]
fn a_track_in_one_piece_that_is_cut_off_ends_with_an_error() {
    let listed: Vec<_> = (0..8).map(|at| (0, 0, at * 3)).collect();
    for index in [index(0, 0, &listed), index(0, 3, &[])] {
        // In the middle of a frame, at the start of one, and in the last one.
        for (kept, whole) in [(16, 5), (15, 5), (23, 7), (0, 0)] {
            let clip = element(PICTURE, &tiny_frames(8));
            let start = clip.len() - 24;
            let parts = [
                Part {
                    head: metadata(&[video(DNXHD, CLIP_VC3, 8)]),
                    ..Part::default()
                },
                Part {
                    head: index.clone(),
                    body_sid: 1,
                    essence: clip[..start + kept].to_vec(),
                    ..Part::default()
                },
            ];
            // The last part is the footer, but nothing refers to it as one.
            let mut demuxer = open(file(OPEN, &parts, Finish::Nothing)).unwrap();
            assert_tiny_frames(&mut demuxer, 0, whole, true);
        }
    }
}

/// The start of a file with `specs`: its header, and one partition with the first `kept` bytes
/// of `essence`.
fn cut_file(specs: &[Spec], essence: &[u8], kept: usize) -> Vec<u8> {
    let parts = [
        Part {
            head: metadata(specs),
            ..Part::default()
        },
        Part {
            body_sid: 1,
            essence: essence[..kept].to_vec(),
            ..Part::default()
        },
    ];
    without_footer(&parts, Finish::Nothing)
}

/// A file whose last part is a body partition, where [`file`] makes it the footer.
fn without_footer(parts: &[Part], finish: Finish) -> Vec<u8> {
    let mut file = file(OPEN, parts, finish);
    let last: usize = parts[..parts.len() - 1]
        .iter()
        .map(|part| 108 + part.head.len() + part.essence.len())
        .sum();
    file[last + 13] = 3;
    file
}

/// Checks that `count` packets come, then one error if a track is lost, and then the end.
fn assert_lost(demuxer: &mut impl Demuxer, count: usize, is_lost: bool, case: &str) {
    for _ in 0..count {
        assert!(demuxer.next_packet().unwrap().is_some(), "{case}");
    }
    if is_lost {
        let error = demuxer.next_packet().expect_err(case).to_string();
        assert!(error.contains("no whole frame"), "{case}: {error}");
    }
    for _ in 0..2 {
        assert!(demuxer.next_packet().unwrap().is_none(), "{case}");
    }
}

/// An OP-Atom file has its index at the end, and its label can say one frame per element.
#[test]
fn a_track_that_lost_its_index_and_its_end_is_an_error() {
    let essence = element(PICTURE, &[1; 1_200]);
    for duration in [30, -1] {
        // In the element, right behind its key and length, in those, and before them.
        for kept in [800, 20, 10, 0] {
            let case = format!("duration {duration}, {kept} bytes");
            let specs = [video(DNXHD, FRAME_VC3, duration)];
            let mut demuxer = open(cut_file(&specs, &essence, kept)).unwrap();
            assert_lost(&mut demuxer, 0, true, &case);
            // Again after a seek, where there is anything to seek in.
            for target in [0, 29] {
                let landed = demuxer.seek(VIDEO, SeekTo::Timestamp(target), SeekMode::Precise);
                assert_eq!(landed.is_ok(), kept >= 20, "{case}");
                assert_lost(&mut demuxer, 0, kept >= 20, &case);
            }
        }
    }
    // The file can also end in its header.
    let specs = [video(DNXHD, FRAME_VC3, 30)];
    let mut file = cut_file(&specs, &essence, 0);
    file.truncate(file.len() - 108);
    assert_lost(&mut open(file).unwrap(), 0, true, "header");
}

#[test]
fn a_recording_that_is_cut_off_in_its_first_frame_is_an_error() {
    let essence = [element(PICTURE, &[1; 40]), element(PICTURE, &[2; 40])].concat();
    let specs = [video(DNXHD, FRAME_VC3, 2)];
    let whole = essence.len() / 2;
    // Behind a whole frame, the end is as quiet as that of any unfinished recording.
    for (kept, count) in [(whole - 1, 0), (whole, 1), (whole + 30, 1), (2 * whole, 2)] {
        let mut demuxer = open(cut_file(&specs, &essence, kept)).unwrap();
        assert_lost(&mut demuxer, count, count == 0, &format!("{kept} bytes"));
    }
}

#[test]
fn a_track_that_is_cut_off_before_its_first_element_ends_is_an_error() {
    let picture = element(PICTURE, &[1; 40]);
    let sound = element(SOUND, &[2; 3_200]);
    let package = [picture.clone(), sound.clone()].concat();
    let essence = [package.clone(), package.clone()].concat();
    let specs = |sound: i64| {
        [
            video(DNXHD, FRAME_VC3, 2),
            audio(FRAME_WAVE, (30_000, 1001), sound),
        ]
    };
    let (one, two) = (picture.len(), package.len());
    for (kept, count, is_lost) in [
        (one - 1, 0, true),
        (one, 1, true),
        (two - 1, 1, true),
        (two, 2, false),
        (two + one - 1, 2, false),
        (two + one, 3, false),
        (2 * two, 4, false),
    ] {
        let mut demuxer = open(cut_file(&specs(2), &essence, kept)).unwrap();
        assert_lost(&mut demuxer, count, is_lost, &format!("{kept} bytes"));
    }
    // Sound that states a duration of 0 is not missing.
    let mut demuxer = open(cut_file(&specs(0), &essence, one)).unwrap();
    assert_lost(&mut demuxer, 1, false, "no sound");

    // Sound that was never written: the second picture tells, without a footer.
    let pictures = [picture.clone(), picture.clone()].concat();
    // It does not have to be whole.
    for (kept, count) in [(2 * one, 2), (2 * one - 1, 1)] {
        let mut demuxer = open(cut_file(&specs(2), &pictures, kept)).unwrap();
        assert_lost(&mut demuxer, count, false, "two pictures");
    }
    // An empty element gives no packet, so its track has nothing yet.
    let empty = [picture.clone(), element(SOUND, &[])].concat();
    let mut demuxer = open(cut_file(&specs(2), &empty, empty.len())).unwrap();
    assert_lost(&mut demuxer, 1, true, "empty sound");
    // With one picture, the footer tells.
    let parts = [
        Part {
            head: metadata(&specs(2)),
            ..Part::default()
        },
        Part {
            body_sid: 1,
            essence: picture,
            ..Part::default()
        },
        Part::default(),
    ];
    for finish in [Finish::RandomIndex, Finish::Footer, Finish::Nothing] {
        let mut demuxer = open(file(CLOSED, &parts, finish)).unwrap();
        assert_lost(&mut demuxer, 1, false, "footer");
    }
    // So does a random index pack, right behind the essence or behind one more partition.
    for parts in [&parts[..2], &parts] {
        let mut demuxer = open(without_footer(parts, Finish::RandomIndex)).unwrap();
        assert_lost(&mut demuxer, 1, false, "random index pack");
    }
    // A picture whose length runs past the end of the file is lost, footer or not.
    let mut parts = parts;
    parts[1].essence[17] = 1;
    let mut demuxer = open(file(CLOSED, &parts, Finish::Footer)).unwrap();
    assert_lost(&mut demuxer, 0, true, "damaged length");
}

/// A random index pack of one partition. Only its key matters where it does not end the file.
fn random_index_pack() -> Vec<u8> {
    let value = [vec![0; 12], word(20 + 12 + 4)].concat();
    klv([2, 5, 1, 1, 0x0d, 1, 2, 1, 1, 0x11, 1, 0], &value)
}

/// No footer is named in the header, so the partitions are found by reading over every item.
#[test]
fn a_random_index_pack_with_a_byte_behind_it_still_ends_the_file() {
    let specs = [
        video(DNXHD, FRAME_VC3, 1),
        audio(FRAME_WAVE, (30_000, 1001), 1),
    ];
    let essence = element(PICTURE, &[1; 40]);
    let mut file = cut_file(&specs, &essence, essence.len());
    file.extend(random_index_pack());
    file.push(0);
    // The sound was never written, which is no loss in a finished file.
    assert_lost(&mut open(file).unwrap(), 1, false, "one more byte");
}

#[test]
fn a_random_index_pack_between_two_elements_hides_nothing() {
    let pictures = [element(PICTURE, &[1; 40]), element(PICTURE, &[2; 40])];
    let essence = pictures.join(&random_index_pack()[..]);
    let specs = [video(DNXHD, FRAME_VC3, 2)];
    let mut demuxer = open(cut_file(&specs, &essence, essence.len())).unwrap();
    assert_lost(&mut demuxer, 2, false, "pack between pictures");

    // Nor before a partition without essence, which has the only metadata here.
    let [picture, _] = pictures;
    let parts = [
        Part::default(),
        Part {
            body_sid: 1,
            essence: [picture, random_index_pack()].concat(),
            ..Part::default()
        },
        Part {
            head: metadata(&specs),
            ..Part::default()
        },
    ];
    let mut demuxer = open(file(OPEN, &parts, Finish::Nothing)).unwrap();
    assert_lost(&mut demuxer, 1, false, "pack before metadata");
}

/// A file that counts the bytes read from it.
struct Counted(Cursor<Vec<u8>>, Arc<AtomicUsize>);

impl Read for Counted {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let size = self.0.read(out)?;
        self.1.fetch_add(size, Ordering::Relaxed);
        Ok(size)
    }
}

impl Seek for Counted {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

#[test]
fn the_end_of_the_file_is_read_once_for_all_containers_without_essence() {
    let mut specs = vec![video(DNXHD, FRAME_VC3, 1)];
    for body_sid in 2..=4 {
        let mut sound = audio(FRAME_WAVE, (30_000, 1001), 1);
        sound.body_sid = body_sid;
        specs.push(sound);
    }
    let end = fill(0).repeat(20_000);
    let size = end.len();
    let parts = [
        Part {
            head: metadata(&specs),
            ..Part::default()
        },
        Part {
            body_sid: 1,
            essence: element(PICTURE, &[1; 40]),
            ..Part::default()
        },
        Part {
            essence: end,
            ..Part::default()
        },
    ];
    let count = Arc::new(AtomicUsize::new(0));
    let file = without_footer(&parts, Finish::RandomIndex);
    let mut demuxer = MxfDemuxer::open(Counted(Cursor::new(file), count.clone())).unwrap();
    let before = count.load(Ordering::Relaxed);
    assert_lost(&mut demuxer, 1, false, "finished");
    let read = count.load(Ordering::Relaxed) - before;
    // Opening has left the first few in the buffer.
    assert!((size / 2..size * 3 / 2).contains(&read), "{read} of {size}");
}

/// Many recorders declare a data track that they do not write.
#[test]
fn a_data_track_is_lost_only_where_its_element_is_cut_off() {
    const DATA: [u8; 4] = [0x17, 1, 2, 1];

    let specs = || {
        let mut data = audio(FRAME_WAVE, (30_000, 1001), 2);
        data.number = DATA;
        data.definition = 3;
        data.descriptor = (0x43, Vec::new());
        [video(DNXHD, FRAME_VC3, 2), data]
    };
    let picture = element(PICTURE, &[1; 40]);
    let essence = [picture.clone(), element(DATA, &[2; 90])].concat();
    let (one, all) = (picture.len(), essence.len());
    for (kept, count, is_lost) in [(one, 1, false), (all - 1, 1, true), (all, 2, false)] {
        let mut demuxer = open(cut_file(&specs(), &essence, kept)).unwrap();
        assert!(matches!(demuxer.tracks()[1], Track::Other(_)));
        assert_lost(&mut demuxer, count, is_lost, &format!("{kept} bytes"));
    }
}

#[test]
fn a_track_without_essence_that_states_no_duration_is_empty() {
    let specs = [video(DNXHD, FRAME_VC3, 0)];
    let mut demuxer = open(cut_file(&specs, &[], 0)).unwrap();
    assert_lost(&mut demuxer, 0, false, "cut off");
    let mut demuxer = open(clip_file(video(DNXHD, FRAME_VC3, 0), vec![], vec![])).unwrap();
    assert_lost(&mut demuxer, 0, false, "finished");
}

#[test]
fn a_container_that_the_file_ends_before_is_lost_and_told_once() {
    // Whole pictures, and pictures in one piece that have an error of their own.
    // The last ones are cut off in their second frame, and have their index in front.
    let two_frames = index(0, 0, &[(0, 0, 0), (0, 0, 30)]);
    for (label, head, kept, count, error) in [
        (FRAME_VC3, vec![], 60, 1, "no whole frame"),
        (CLIP_VC3, vec![], 60, 0, "no index table"),
        (CLIP_VC3, two_frames, 50, 1, "frames are missing at the end"),
    ] {
        let mut sound = audio(CLIP_WAVE, (48_000, 1), 1_600);
        sound.body_sid = 2;
        let essence = element(PICTURE, &[1; 60]);
        let parts = [
            Part {
                head: metadata(&[video(DNXHD, label, 2), sound]),
                ..Part::default()
            },
            Part {
                head,
                body_sid: 1,
                essence: essence[..essence.len() - 60 + kept].to_vec(),
                ..Part::default()
            },
        ];
        let mut demuxer = open(without_footer(&parts, Finish::Nothing)).unwrap();
        for _ in 0..count {
            assert!(demuxer.next_packet().unwrap().is_some());
        }
        let told = demuxer.next_packet().unwrap_err().to_string();
        assert!(told.contains(error), "{told}");
        assert_lost(&mut demuxer, 0, false, "told");
    }
}

#[test]
fn sound_in_one_piece_is_lost_only_without_a_whole_sample() {
    let essence = element(SOUND, &[1; 20_000]);
    let specs = [audio(CLIP_WAVE, (48_000, 1), 10_000)];
    let start = essence.len() - 20_000;
    for (kept, count) in [(0, 0), (1, 0), (2, 1), (10_000, 2)] {
        let mut demuxer = open(cut_file(&specs, &essence, start + kept)).unwrap();
        assert_lost(&mut demuxer, count, count == 0, &format!("{kept} bytes"));
        // A seek behind what is left gives no packet, and is no loss.
        let to = SeekTo::Timestamp(9_999);
        demuxer.seek(AUDIO, to, SeekMode::Precise).unwrap();
        assert_lost(&mut demuxer, 0, count == 0, &format!("{kept} bytes, seek"));
    }
}

/// The index goes over all pieces, so the end of the first is not the end of the frames.
#[test]
fn a_track_in_two_pieces_is_read_on_and_only_the_last_can_be_short() {
    let whole = long_index(8, 8, 8, |size| size);
    let short = with_body_sid(&long_index(8, 8, 8, |_| 8 + 7 * 15));
    // An entry after the last frame that is not behind it does not take that frame away. It is
    // one more than the frames, so the end is still in doubt.
    let mut units: Vec<_> = (0..8).map(|at| (0, 0, at * 3)).collect();
    units.push((0, 0, 0));
    let wrong_end = index(0, 0, &units);
    for (index, read, is_short) in [(whole, 8, false), (short, 6, true), (wrong_end, 8, true)] {
        let frames = tiny_frames(8);
        let mut parts = vec![Part {
            head: [metadata(&[video(DNXHD, CLIP_VC3, 8)]), index].concat(),
            ..Part::default()
        }];
        for (from, to) in [(0, 9), (9, 24)] {
            parts.push(Part {
                body_sid: 1,
                body_offset: from as u64,
                essence: element(PICTURE, &frames[from..to]),
                ..Part::default()
            });
        }
        parts.push(Part::default());
        let mut demuxer = open(file(CLOSED, &parts, Finish::RandomIndex)).unwrap();
        assert_tiny_frames(&mut demuxer, 0, read, is_short);
    }
}

/// The key of an index segment, around its items.
fn segment(set: &[(u16, Vec<u8>)]) -> Vec<u8> {
    klv([2, 0x53, 1, 1, 0x0d, 1, 2, 1, 1, 0x10, 1, 0], &items(set))
}

/// The index has an entry for each of 8 frames, and states 9 or more.
#[test]
fn an_index_that_states_too_many_frames_loses_none() {
    // The first half and the second, each with the duration of the whole.
    let half = |start: u64| {
        let mut entries = [word(4), word(11)].concat();
        for at in start..start + 4 {
            entries.extend([0; 3]);
            entries.extend((at * 3).to_be_bytes());
        }
        segment(&[
            (0x3f07, word(1)),
            (0x3f0c, long(start as i64)),
            (0x3f0d, long(8)),
            (0x3f0a, entries),
        ])
    };
    let indexes = [
        long_index(9, 8, 8, |size| size),
        [half(0), half(4)].concat(),
        // The number of entries is wrong, and no duration corrects it.
        long_index(0, 8, 9, |size| size),
    ];
    for index in indexes {
        for container in [CLIP_VC3, FRAME_VC3] {
            // The track has 8 by its own duration, or does not say, or is wrong as well. All
            // frames come out, and only the first of these can tell that none is missing.
            for (duration, is_short) in [(8, false), (0, true), (-1, true), (3, true)] {
                let spec = video(DNXHD, container, duration);
                let clip = element(PICTURE, &tiny_frames(8));
                let mut demuxer = open(clip_file(spec, index.clone(), clip)).unwrap();
                assert_tiny_frames(&mut demuxer, 0, 8, is_short);
                let to = SeekTo::Timestamp(7);
                assert_eq!(demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap(), 7);
                assert_tiny_frames(&mut demuxer, 7, 8, is_short);
            }
        }
    }
}

/// A label that says one frame per element holds, unless the track has several frames by its own
/// duration.
#[test]
fn an_only_frame_is_read_where_the_index_states_two() {
    // By its duration, and by the number of its entries.
    for index in [
        long_index(2, 1, 1, |size| size),
        long_index(0, 1, 2, |size| size),
    ] {
        for duration in [1, 0, -1] {
            let spec = video(DNXHD, FRAME_VC3, duration);
            let frame = element(PICTURE, &tiny_frames(1));
            let mut demuxer = open(clip_file(spec, index.clone(), frame)).unwrap();
            assert_tiny_frames(&mut demuxer, 0, 1, false);
        }
    }
}

/// The items behind entries of no length, or of a wrong number, say whose index it is and how
/// large its units are.
#[test]
fn an_index_is_read_on_after_damaged_entries() {
    let empty = segment(&[
        (0x3f0a, vec![]),
        (0x3f05, word(3)),
        (0x3f06, word(11)),
        (0x3f07, word(1)),
    ]);
    let miscounted = long_index(8, 8, 9, |size| size);
    for index in [empty, miscounted] {
        for container in [CLIP_VC3, FRAME_VC3] {
            let spec = video(DNXHD, container, 8);
            let clip = element(PICTURE, &tiny_frames(8));
            let mut demuxer = open(clip_file(spec, index.clone(), clip)).unwrap();
            assert_tiny_frames(&mut demuxer, 0, 8, false);
        }
    }
}

/// An entry for the end of the track is not a frame, also where no duration says so.
#[test]
fn an_entry_for_the_end_is_not_a_missing_frame() {
    for duration in [0, 8] {
        let index = long_index(duration, 9, 9, |size| size);
        let spec = video(DNXHD, CLIP_VC3, 8);
        let file = clip_file(spec, index, element(PICTURE, &tiny_frames(8)));
        assert_tiny_frames(&mut open(file).unwrap(), 0, 8, false);
    }
}

/// Avid writes an entry for each field, and one for the end.
#[test]
fn a_long_index_with_two_entries_per_frame_is_read() {
    const FRAMES: u32 = 3_000;
    let mut entries = [word(2 * FRAMES + 1), word(11)].concat();
    for at in 0..=2 * FRAMES {
        entries.extend([0; 3]);
        entries.extend((u64::from(at / 2) * 3 + u64::from(at % 2)).to_be_bytes());
    }
    for (kept, read) in [(entries.len(), FRAMES), (8 + 11 * 11, 5)] {
        let mut set = items(&[(0x3f07, word(1)), (0x3f0d, long(FRAMES.into()))]);
        set.extend([0x3f, 0x0a]);
        set.extend((kept as u16).to_be_bytes());
        set.extend(&entries);
        let index = klv([2, 0x53, 1, 1, 0x0d, 1, 2, 1, 1, 0x10, 1, 0], &set);
        let spec = video(DNXHD, CLIP_VC3, FRAMES.into());
        let file = clip_file(spec, index, element(PICTURE, &tiny_frames(FRAMES)));
        assert_tiny_frames(&mut open(file).unwrap(), 0, read, read < FRAMES);
    }
}

/// Frames that are elements of their own are all found by walking, so none is missing.
#[test]
fn a_short_index_loses_no_frame_that_is_an_element() {
    let essence: Vec<_> = (0..8u32)
        .map(|at| element(PICTURE, &at.to_be_bytes()[1..]))
        .collect();
    let mut entries = [word(8), word(11)].concat();
    for at in 0..8u64 {
        entries.extend([0; 3]);
        entries.extend((at * essence[0].len() as u64).to_be_bytes());
    }
    for kept in [0, 1, 5, 8] {
        let mut set = items(&[(0x3f07, word(1)), (0x3f0d, long(8))]);
        set.extend([0x3f, 0x0a]);
        set.extend((8 + kept as u16 * 11).to_be_bytes());
        set.extend(&entries);
        let index = klv([2, 0x53, 1, 1, 0x0d, 1, 2, 1, 1, 0x10, 1, 0], &set);
        let spec = video(DNXHD, FRAME_VC3, 8);
        let mut demuxer = open(clip_file(spec, index, essence.concat())).unwrap();
        assert_tiny_frames(&mut demuxer, 0, 8, false);
    }
}

#[test]
fn a_frame_larger_than_the_first_unit_is_still_one_frame() {
    const PRORES: [u8; 8] = [4, 1, 2, 2, 3, 6, 3, 0];
    const FRAME_PRORES: [u8; 8] = [0x0d, 1, 3, 1, 2, 0x1c, 1, 0];
    let sizes = [100usize, 300, 90, 400, 100, 101];
    let mut units = Vec::new();
    let mut essence = Vec::new();
    for (at, size) in sizes.into_iter().enumerate() {
        units.push((0, 0, essence.len() as u64));
        essence.extend(element(PICTURE, &vec![at as u8; size]));
    }
    let all: Vec<Seen> = (0i64..)
        .zip(sizes)
        .map(|(at, size)| (2, Some(at), at, 1, true, at as u8, size))
        .collect();
    for (coding, container) in [(MPEG_2, FRAME_MPEG), (PRORES, FRAME_PRORES)] {
        let spec = video(coding, container, 6);
        let file = clip_file(spec, index(0, 0, &units), essence.clone());
        let mut demuxer = open(file.clone()).unwrap();
        assert_eq!(rest(&mut demuxer), all);
        // A seek asks the first element too, and not the one it lands on.
        for mut demuxer in [demuxer, open(file).unwrap()] {
            let landed = demuxer.seek(VIDEO, SeekTo::Timestamp(3), SeekMode::Precise);
            assert_eq!(landed.unwrap(), 3);
            assert_eq!(rest(&mut demuxer), all[3..]);
        }
    }
}

#[test]
fn several_tracks_in_one_piece_in_one_container_are_refused() {
    let mut second = audio(CLIP_WAVE, (48_000, 1), 5_000);
    second.id = 4;
    second.number = [0x16, 2, 1, 2];
    let sound = audio(CLIP_WAVE, (48_000, 1), 5_000);
    for specs in [[video(DNXHD, CLIP_VC3, 4), second], {
        let mut other = audio(FRAME_WAVE, (48_000, 1), 5_000);
        other.id = 4;
        [sound, other]
    }] {
        let header = Part {
            head: metadata(&specs),
            ..Part::default()
        };
        let parts = [header, Part::default()];
        let error = open(file(CLOSED, &parts, Finish::RandomIndex)).err();
        let error = error.unwrap().to_string();
        assert!(error.contains("share an essence container"), "{error}");
    }
}

#[test]
fn sound_in_several_pieces_goes_on_where_the_last_one_ended() {
    let samples: Vec<_> = (0..11_000u16).flat_map(u16::to_be_bytes).collect();
    let essence = [
        element(SOUND, &samples[..10_000]),
        element(SOUND, &samples[10_000..20_000]),
        element(SOUND, &samples[20_000..]),
    ];
    let spec = audio(FRAME_WAVE, (48_000, 1), 11_000);
    let mut demuxer = open(clip_file(spec, vec![], essence.concat())).unwrap();
    let mut read = || {
        std::iter::from_fn(|| demuxer.next_packet().unwrap())
            .map(|p| {
                let first = u16::from_be_bytes([p.data[0], p.data[1]]);
                (p.pts.unwrap(), i64::from(first), p.data.len() / 2)
            })
            .collect::<Vec<_>>()
    };
    let all = [
        (0, 0, 4096),
        (4096, 4096, 904),
        (5_000, 5_000, 4096),
        (9_096, 9_096, 904),
        (10_000, 10_000, 1_000),
    ];
    assert_eq!(read(), all);
    let landed = demuxer.seek(AUDIO, SeekTo::Timestamp(9_500), SeekMode::Precise);
    assert_eq!(landed.unwrap(), 9_500);
    let packet = demuxer.next_packet().unwrap().unwrap();
    assert_eq!(packet.data[..2], 9_500u16.to_be_bytes());
    assert_eq!((packet.pts, packet.duration), (Some(9_500), Some(500)));
}

#[test]
fn an_only_track_may_leave_its_number_out() {
    let mut spec = video(DNXHD, FRAME_VC3, 2);
    spec.number = [0; 4];
    let essence = [element(PICTURE, &[0; 40]), element(PICTURE, &[1; 40])];
    let mut demuxer = open(clip_file(spec, vec![], essence.concat())).unwrap();
    assert_eq!(rest(&mut demuxer).len(), 2);
}

#[test]
fn each_container_is_read_by_its_own_index() {
    let mut second = video(DNXHD, CLIP_VC3, 3);
    second.body_sid = 2;
    second.id = AUDIO.get();
    let specs = [video(DNXHD, CLIP_VC3, 2), second];
    let part = |body_sid, size| Part {
        body_sid,
        essence: element(PICTURE, &[7; 120][..size]),
        ..Part::default()
    };
    let head = [
        metadata(&specs),
        index_of(2, 0, 40, &[]),
        index_of(1, 0, 50, &[]),
    ];
    let header = Part {
        head: head.concat(),
        ..Part::default()
    };
    let parts = [header, part(1, 100), part(2, 120), Part::default()];
    let mut demuxer = open(file(CLOSED, &parts, Finish::RandomIndex)).unwrap();
    let sizes: Vec<_> = rest(&mut demuxer).iter().map(|p| (p.0, p.6)).collect();
    assert_eq!(sizes, [(2, 50), (2, 50), (3, 40), (3, 40), (3, 40)]);
}

#[test]
fn tracks_in_containers_of_their_own_seek_together() {
    let mut sound = audio(CLIP_WAVE, (48_000, 1), 8_008);
    sound.body_sid = 2;
    // Both packages number their track the same.
    sound.id = VIDEO.get();
    let specs = [video(DNXHD, FRAME_VC3, 5), sound];
    let pictures: Vec<_> = (0..5u8).map(|at| element(PICTURE, &[at; 40])).collect();
    let part = |body_sid, essence| Part {
        body_sid,
        essence,
        ..Part::default()
    };
    let parts = [
        Part {
            head: metadata(&specs),
            ..Part::default()
        },
        part(1, pictures.concat()),
        part(2, element(SOUND, &[7; 16_016])),
        Part::default(),
    ];
    let mut demuxer = open(file(CLOSED, &parts, Finish::RandomIndex)).unwrap();
    let ids: Vec<_> = demuxer.tracks().iter().map(|t| t.id().get()).collect();
    assert_eq!(ids, [2, 3]);
    assert_eq!(rest(&mut demuxer).len(), 5 + 2);

    let landed = demuxer.seek(VIDEO, SeekTo::Timestamp(3), SeekMode::Precise);
    assert_eq!(landed.unwrap(), 3);
    let packets = rest(&mut demuxer);
    let times: Vec<_> = packets.iter().map(|p| (p.0, p.2)).collect();
    // 3 frames of 1001/30000 s are 4804.8 samples.
    assert_eq!(times, [(2, 3), (2, 4), (3, 4_804)]);
}

#[test]
fn a_file_without_partitions_or_tracks_is_refused() {
    let message = |file| open(file).err().unwrap().to_string();
    assert!(message(Vec::new()).contains("no partition pack"));
    assert!(message(vec![0; 500]).contains("no partition pack"));
    let empty = file(CLOSED, &[Part::default()], Finish::Nothing);
    assert!(message(empty).contains("no track with essence"));
}

/// Truncated and altered files may fail, but must not panic, hang, or give more
/// data than they hold.
#[test]
fn damaged_files_end_cleanly() {
    let clip: Vec<_> = (0..4u8).flat_map(|at| [at; 50]).collect();
    let files = [
        camera_file(CLOSED, Finish::RandomIndex, true, 8),
        camera_file(OPEN, Finish::Nothing, false, -1),
        clip_file(
            video(DNXHD, CLIP_VC3, 4),
            index(0, 50, &[]),
            element(PICTURE, &clip),
        ),
        avc_file(false, false, Some(&[0, 4])),
        avc_file(true, true, Some(&[0, 4])),
    ];
    for file in files {
        let check = |damaged: Vec<u8>| {
            let limit = damaged.len();
            let Ok(mut demuxer) = open(damaged) else {
                return;
            };
            for track in [VIDEO, AUDIO] {
                let _ = demuxer.seek(track, SeekTo::Timestamp(5), SeekMode::Precise);
            }
            for _ in 0..limit {
                match demuxer.next_packet() {
                    Ok(Some(packet)) => assert!(packet.data.len() <= limit),
                    Ok(None) | Err(_) => return,
                }
            }
            panic!("more packets than bytes");
        };
        // The samples and the pictures themselves are not worth altering.
        let interesting: Vec<_> = (0..file.len())
            .filter(|&at| at < 64 || at + 64 > file.len() || file[at - 8..at + 8] != [file[at]; 16])
            .collect();
        for &at in &interesting {
            check(file[..at].to_vec());
            for byte in [0, 1, 0x7f, 0x80, 0xff] {
                let mut damaged = file.clone();
                damaged[at] = byte;
                check(damaged);
            }
        }
    }
}
