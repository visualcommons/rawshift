//! Demuxing Matroska and WebM files built in memory, element by element.

use std::collections::HashMap;
use std::io::Cursor;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rawshift_video_core::{
    ChromaSubsampling, CicpColor, ContainerId, Demuxer, Rotation, SeekMode, SeekTo, TrackId,
    VideoCodecId, VideoError, VideoTrack,
};
use rawshift_video_matroska::{MatroskaDemuxer, detect};

/// One EBML element: its id, a size of fixed width, and its body.
fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&(body.len() as u32 | 0x1000_0000).to_be_bytes());
    out.extend_from_slice(body);
    out
}

fn uint(id: &[u8], value: u64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

const SEGMENT: [u8; 4] = [0x18, 0x53, 0x80, 0x67];
const INFO: [u8; 4] = [0x15, 0x49, 0xa9, 0x66];
const TRACKS: [u8; 4] = [0x16, 0x54, 0xae, 0x6b];
const TAGS: [u8; 4] = [0x12, 0x54, 0xc3, 0x67];
const CLUSTER: [u8; 4] = [0x1f, 0x43, 0xb6, 0x75];
const CUES: [u8; 4] = [0x1c, 0x53, 0xbb, 0x6b];

const VIDEO: u8 = 1;
const AUDIO: u8 = 2;

/// AV1 temporal units holding one frame OBU each. The last byte tells the
/// packets apart.
const fn av1(key: bool, tag: u8) -> [u8; 4] {
    [0x32, 0x02, if key { 0x10 } else { 0x30 }, tag]
}

/// VP9 frames of profile 0.
const fn vp9(key: bool, tag: u8) -> [u8; 2] {
    [if key { 0x82 } else { 0x86 }, tag]
}

/// A track entry with an optional video size and `CodecPrivate`.
fn track(number: u8, codec: &str, size: Option<(u64, u64)>, private: &[u8]) -> Vec<u8> {
    let mut body = [
        uint(&[0xd7], number.into()),
        uint(&[0x73, 0xc5], number.into()),
        uint(&[0x83], if size.is_some() { 1 } else { 2 }),
        element(&[0x86], codec.as_bytes()),
    ]
    .concat();
    if !private.is_empty() {
        body.extend(element(&[0x63, 0xa2], private));
    }
    body.extend(match size {
        Some((width, height)) => {
            let size = [uint(&[0xb0], width), uint(&[0xba], height)].concat();
            element(&[0xe0], &size)
        }
        None => {
            let audio = [element(&[0xb5], &48_000f64.to_be_bytes()), uint(&[0x9f], 2)];
            element(&[0xe1], &audio.concat())
        }
    });
    element(&[0xae], &body)
}

fn block(track: u8, relative: i16, frame: &[u8]) -> Vec<u8> {
    let mut body = vec![0x80 | track];
    body.extend_from_slice(&relative.to_be_bytes());
    body.push(0);
    body.extend_from_slice(frame);
    element(&[0xa3], &body)
}

/// Where the cues are, and whether they name the first block of the cluster or
/// only the cluster.
#[derive(Clone, Copy, Debug, Default)]
struct Cues {
    at_end: bool,
    relative: bool,
    /// Whether a `Void` comes between cues in front and the clusters, as with FFmpeg's
    /// `-reserve_index_space`.
    reserved: bool,
}

/// A file of `tracks` and of clusters given as a start time and blocks, with a
/// cue at the start of every cluster.
fn file(doctype: &str, tracks: &[Vec<u8>], clusters: &[(u64, Vec<Vec<u8>>)]) -> Vec<u8> {
    file_with(doctype, tracks, clusters, Cues::default())
}

fn file_with(
    doctype: &str,
    tracks: &[Vec<u8>],
    clusters: &[(u64, Vec<Vec<u8>>)],
    layout: Cues,
) -> Vec<u8> {
    let info = [
        uint(&[0x2a, 0xd7, 0xb1], 1_000_000), // one tick is a millisecond
        element(&[0x44, 0x89], &4_000f64.to_be_bytes()),
        element(&[0x4d, 0x80], b"rawshift"),
        element(&[0x57, 0x41], b"rawshift"),
    ];
    let clusters: Vec<_> = clusters
        .iter()
        .map(|(time, blocks)| {
            let body = [uint(&[0xe7], *time), blocks.concat()].concat();
            (*time, element(&CLUSTER, &body))
        })
        .collect();
    let tag = [
        element(&[0x63, 0xc0], &[]),
        element(
            &[0x67, 0xc8],
            &[
                element(&[0x45, 0xa3], b"ENCODER"),
                element(&[0x44, 0x87], b"rawshift"),
            ]
            .concat(),
        ),
    ];
    let head = [
        element(&INFO, &info.concat()),
        element(&TRACKS, &tracks.concat()),
        element(&TAGS, &element(&[0x73, 0x73], &tag.concat())),
    ];
    let mut segment = head.concat();

    // Every integer has a fixed width, so the cues are as long with real
    // positions as with zeros.
    let cues = |mut position: u64| {
        let points: Vec<_> = clusters
            .iter()
            .map(|(time, cluster)| {
                let mut at = [uint(&[0xf7], VIDEO.into()), uint(&[0xf1], position)].concat();
                if layout.relative {
                    at.extend(uint(&[0xf0], uint(&[0xe7], *time).len() as u64));
                }
                position += cluster.len() as u64;
                element(
                    &[0xbb],
                    &[uint(&[0xb3], *time), element(&[0xb7], &at)].concat(),
                )
            })
            .collect();
        element(&CUES, &points.concat())
    };
    let bytes = clusters.iter().flat_map(|(_, bytes)| bytes);
    if layout.at_end {
        // As ffmpeg writes it: a seek head first, which points to the rest and to the cues,
        // and space for it to grow.
        let seek_head = |start: usize, cues: usize| {
            let mut to = start;
            let mut seeks = Vec::new();
            for (id, body) in [INFO, TRACKS, TAGS].iter().zip(&head) {
                seeks.push((*id, to));
                to += body.len();
            }
            seeks.push((CUES, cues));
            let seeks = seeks.into_iter().map(|(id, to)| {
                let seek = [element(&[0x53, 0xab], &id), uint(&[0x53, 0xac], to as u64)];
                element(&[0x4d, 0xbb], &seek.concat())
            });
            let seeks: Vec<_> = seeks.collect();
            [
                element(&[0x11, 0x4d, 0x9b, 0x74], &seeks.concat()),
                element(&[0xec], &[0; 16]),
            ]
            .concat()
        };
        let start = seek_head(0, 0).len();
        let first_cluster = start + segment.len();
        segment.extend(bytes);
        let head = seek_head(start, start + segment.len());
        segment.splice(0..0, head);
        segment.extend(cues(first_cluster as u64));
    } else {
        let void = if layout.reserved {
            element(&[0xec], &[0; 16])
        } else {
            Vec::new()
        };
        let first_cluster = segment.len() + cues(0).len() + void.len();
        segment.extend(cues(first_cluster as u64));
        segment.extend(void);
        segment.extend(bytes);
    }

    [
        element(
            &[0x1a, 0x45, 0xdf, 0xa3],
            &element(&[0x42, 0x82], doctype.as_bytes()),
        ),
        element(&SEGMENT, &segment),
    ]
    .concat()
}

fn open(bytes: Vec<u8>) -> MatroskaDemuxer {
    let container = detect(&bytes).expect("a Matroska signature");
    MatroskaDemuxer::open(Cursor::new(bytes), container).expect("the file opens")
}

/// Two seconds-long clusters of AV1 with a keyframe first, and audio between.
fn av1_file() -> Vec<u8> {
    let av1c = [0x81, 0x00, 0x4c, 0x00]; // 10-bit 4:2:0
    file(
        "matroska",
        &[
            track(VIDEO, "V_AV1", Some((1920, 1080)), &av1c),
            track(AUDIO, "A_OPUS", None, &[]),
        ],
        &[
            (
                0,
                vec![
                    block(VIDEO, 0, &av1(true, 0)),
                    block(AUDIO, 0, &[1]),
                    block(VIDEO, 1_000, &av1(false, 2)),
                    block(AUDIO, 1_000, &[3]),
                ],
            ),
            (
                2_000,
                vec![
                    block(VIDEO, 0, &av1(true, 4)),
                    block(AUDIO, 0, &[5]),
                    block(VIDEO, 1_000, &av1(false, 6)),
                ],
            ),
        ],
    )
}

/// The track, timestamp, last byte, and keyframe flag of every packet left.
fn drain(demuxer: &mut MatroskaDemuxer) -> Vec<(u8, i64, u8, bool)> {
    std::iter::from_fn(|| demuxer.next_packet().expect("packets read"))
        .map(|p| {
            let tag = *p.data.last().expect("no packet is empty");
            (
                p.track.get() as u8,
                p.pts.expect("a timestamp"),
                tag,
                p.is_keyframe,
            )
        })
        .collect()
}

#[test]
fn opening_reads_the_container_and_its_tracks() {
    let demuxer = open(av1_file());
    assert_eq!(demuxer.container(), ContainerId::Matroska);
    let container = &demuxer.metadata().container;
    assert_eq!(container.container, Some(ContainerId::Matroska));
    assert_eq!(container.duration, Some(Duration::from_secs(4)));

    let [video, audio] = demuxer.tracks() else {
        panic!("two tracks: {:?}", demuxer.tracks());
    };
    assert_eq!(audio.as_audio().and_then(|a| a.sample_rate), Some(48_000));
    let video = video.as_video().expect("the first track is video");
    assert_eq!(video.id, TrackId::new(VIDEO.into()));
    assert_eq!(video.codec, VideoCodecId::Av1);
    assert_eq!(
        video.dimensions.map(|d| (d.width(), d.height())),
        Some((1920, 1080))
    );
    assert_eq!(video.bit_depth.map(|d| d.bits()), Some(10));
    assert_eq!(video.chroma, Some(ChromaSubsampling::Cs420));
    // The file states neither of these.
    assert_eq!(video.rotation, Rotation::None);
    assert_eq!(video.color, CicpColor::UNSPECIFIED);
}

#[test]
fn the_frame_rate_is_that_of_the_default_duration() {
    // The entries of two video tracks, of which one states a duration.
    let stated = |number, nanos| {
        let entry = track(number, "V_VP9", Some((64, 64)), &[]);
        let body = [&entry[5..], &uint(&[0x23, 0xe3, 0x83], nanos)].concat();
        element(&[0xae], &body)
    };
    let bytes = file(
        "webm",
        &[
            stated(1, 33_366_667),
            track(2, "V_VP9", Some((64, 64)), &[]),
            track(3, "A_OPUS", None, &[]),
            stated(4, 40_000_000),
        ],
        &[(0, vec![block(1, 0, &vp9(true, 0))])],
    );
    let rates: Vec<_> = open(bytes)
        .tracks()
        .iter()
        .filter_map(|track| track.as_video())
        .map(|video| video.frame_rate.map(|r| (r.numerator, r.denominator)))
        .collect();
    assert_eq!(rates, [Some((30_000, 1_001)), None, Some((25, 1))]);
}

/// The `Video` element of a picture of 128x96 with more children.
fn video(children: &[Vec<u8>]) -> Vec<u8> {
    let size = [uint(&[0xb0], 128), uint(&[0xba], 96)].concat();
    element(&[0xe0], &[size, children.concat()].concat())
}

/// The `PixelCrop` elements for the left, right, top, and bottom edge.
fn crop(edges: [u64; 4]) -> Vec<Vec<u8>> {
    let ids = [[0x54, 0xcc], [0x54, 0xdd], [0x54, 0xbb], [0x54, 0xaa]];
    ids.iter().zip(edges).map(|(id, n)| uint(id, n)).collect()
}

/// A track with these `Video` elements, the last one of a picture of 128x96.
///
/// The rest of the file has to be read as it is without them.
fn video_track(videos: &[Vec<u8>]) -> VideoTrack {
    let entry = track(VIDEO, "V_VP9", None, &[]);
    // Without its `Audio` element.
    let audio = element(&[0xb5], &[0; 8]).len() + uint(&[0x9f], 2).len() + 5;
    let body = [&entry[5..entry.len() - audio], &videos.concat()].concat();
    let mut demuxer = open(file(
        "webm",
        &[element(&[0xae], &body), track(AUDIO, "A_OPUS", None, &[])],
        &[(
            0,
            vec![block(VIDEO, 0, &vp9(true, 0)), block(AUDIO, 5, &[1])],
        )],
    ));
    assert_eq!(demuxer.tracks().len(), 2);
    let video = demuxer.tracks()[0].as_video().expect("a video track");
    let video = video.clone();
    let size = video.dimensions.map(|d| (d.width(), d.height()));
    assert_eq!(size, Some((128, 96)));
    let packets = [(VIDEO, 0, 0, true), (AUDIO, 5, 1, false)];
    assert_eq!(drain(&mut demuxer), packets);
    video
}

/// The clean aperture of a track with these `Video` elements, as its position and size.
fn clean_aperture(videos: &[Vec<u8>]) -> Option<(u32, u32, u32, u32)> {
    video_track(videos)
        .clean_aperture
        .map(|r| (r.origin.x, r.origin.y, r.size.width(), r.size.height()))
}

#[test]
fn the_cropping_of_a_track_is_its_clean_aperture() {
    for (edges, expected) in [
        // The values that FFmpeg writes for an MP4 file with a clean aperture.
        ([8, 20, 12, 4], (8, 12, 100, 80)),
        ([1, 0, 0, 0], (1, 0, 127, 96)),
        ([0, 1, 0, 0], (0, 0, 127, 96)),
        ([0, 0, 1, 0], (0, 1, 128, 95)),
        ([0, 0, 0, 1], (0, 0, 128, 95)),
        // A single pixel is left.
        ([127, 0, 0, 95], (127, 0, 1, 1)),
    ] {
        let mut crop = crop(edges);
        assert_eq!(clean_aperture(&[video(&crop)]), Some(expected));
        // In another order, and next to a stretched size.
        crop.reverse();
        crop.extend([uint(&[0x54, 0xb0], 300), uint(&[0x54, 0xba], 96)]);
        assert_eq!(clean_aperture(&[video(&crop)]), Some(expected));
    }
    // An edge that the file does not state has nothing to cut off.
    let left = clean_aperture(&[video(&crop([8, 0, 0, 0])[..1])]);
    assert_eq!(left, Some((8, 0, 120, 96)));
}

#[test]
fn cropping_that_is_absent_or_excessive_changes_nothing() {
    assert_eq!(clean_aperture(&[video(&[])]), None);
    for edges in [
        [0, 0, 0, 0],
        // Nothing is left, or less.
        [128, 0, 0, 0],
        [64, 64, 0, 0],
        [0, 0, 48, 48],
        [64, 65, 0, 0],
        [0, 0, 0, 97],
        // Too much on one axis, where the other one is good.
        [200, 0, 12, 4],
        [8, 20, 0, 200],
        // Nothing wraps around.
        [u64::MAX, 1, 0, 0],
        [u64::MAX, u64::MAX, 0, 0],
        [u64::from(u32::MAX), 1, 0, 0],
        [1 << 32, 0, 0, 0],
        [0, 0, 0, 1 << 32 | 4],
    ] {
        assert_eq!(clean_aperture(&[video(&crop(edges))]), None, "{edges:?}");
    }
}

#[test]
fn damaged_cropping_changes_nothing() {
    let good = crop([8, 20, 12, 4]);
    for (what, child) in [
        ("nine bytes", element(&[0x54, 0xcc], &[0; 9])),
        ("past its parent", vec![0x54, 0xcc, 0x84, 0]),
        ("an open size", vec![0x54, 0xcc, 0xff]),
    ] {
        let damaged = video(&[good.concat(), child]);
        assert_eq!(clean_aperture(&[damaged]), None, "{what}");
    }
    // The whole element has an open size.
    let open = [&[0xe0, 0xff], &video(&good)[5..]].concat();
    assert_eq!(clean_aperture(&[open]), None);
}

#[test]
fn the_cropping_is_that_of_the_last_video_element() {
    let good = crop([8, 20, 12, 4]);
    // The backend takes the size of the last one, too.
    let other = |children: &[Vec<u8>]| {
        let size = [uint(&[0xb0], 64), uint(&[0xba], 48)].concat();
        element(&[0xe0], &[size, children.concat()].concat())
    };
    let expected = Some((8, 12, 100, 80));
    assert_eq!(clean_aperture(&[other(&[]), video(&good)]), expected);
    assert_eq!(
        clean_aperture(&[other(&crop([1, 1, 1, 1])), video(&good)]),
        expected
    );
    assert_eq!(clean_aperture(&[other(&good), video(&[])]), None);
}

const COLOUR: [u8; 2] = [0x55, 0xb0];
const MATRIX: [u8; 2] = [0x55, 0xb1];
const RANGE: [u8; 2] = [0x55, 0xb9];
const TRANSFER: [u8; 2] = [0x55, 0xba];
const PRIMARIES: [u8; 2] = [0x55, 0xbb];
const PROJECTION: [u8; 2] = [0x76, 0x70];
const PROJECTION_TYPE: [u8; 2] = [0x76, 0x71];
const YAW: [u8; 2] = [0x76, 0x73];
const PITCH: [u8; 2] = [0x76, 0x74];
const ROLL: [u8; 2] = [0x76, 0x75];

fn float(id: &[u8], value: f64) -> Vec<u8> {
    element(id, &value.to_be_bytes())
}

/// The colour of a track whose `Colour` element has these children.
fn color(children: &[Vec<u8>]) -> CicpColor {
    video_track(&[video(&[element(&COLOUR, &children.concat())])]).color
}

/// The rotation of a track whose `Projection` element has these children.
fn rotation(children: &[Vec<u8>]) -> Rotation {
    video_track(&[video(&[element(&PROJECTION, &children.concat())])]).rotation
}

#[test]
fn each_part_of_the_colour_is_that_of_the_file() {
    let none = CicpColor::UNSPECIFIED;
    let all = CicpColor {
        primaries: 9,
        transfer: 16,
        matrix: 10,
        full_range: true,
    };
    let mut children = vec![
        uint(&MATRIX, 10),
        uint(&RANGE, 2),
        uint(&TRANSFER, 16),
        uint(&PRIMARIES, 9),
    ];
    assert_eq!(color(&children), all);
    // In another order, and next to one that is not read.
    children.push(uint(&[0x55, 0xbc], 1000));
    children.reverse();
    assert_eq!(color(&children), all);

    let primaries = CicpColor {
        primaries: 9,
        ..none
    };
    let transfer = CicpColor {
        transfer: 16,
        ..none
    };
    let matrix = CicpColor { matrix: 10, ..none };
    let full = CicpColor {
        full_range: true,
        ..none
    };
    for (what, child, expected) in [
        ("primaries", uint(&PRIMARIES, 9), primaries),
        ("transfer", uint(&TRANSFER, 16), transfer),
        ("matrix", uint(&MATRIX, 10), matrix),
        ("RGB", uint(&MATRIX, 0), CicpColor { matrix: 0, ..none }),
        ("full range", uint(&RANGE, 2), full),
        ("limited range", uint(&RANGE, 1), none),
        ("unspecified range", uint(&RANGE, 0), none),
        ("range of the matrix", uint(&RANGE, 3), none),
        (
            "a code point too large",
            uint(&PRIMARIES, 1 << 16 | 9),
            none,
        ),
        // An empty element has the default of the specification.
        ("empty primaries", element(&PRIMARIES, &[]), none),
        ("empty transfer", element(&TRANSFER, &[]), none),
        ("empty matrix", element(&MATRIX, &[]), none),
        ("empty range", element(&RANGE, &[]), none),
    ] {
        assert_eq!(color(&[child]), expected, "{what}");
    }
}

#[test]
fn a_roll_of_a_quarter_turn_is_the_rotation_the_other_way_round() {
    use Rotation::{Clockwise90, Clockwise180, Clockwise270};
    for (roll, expected) in [
        (0.0, Rotation::None),
        (-90.0, Clockwise90),
        (90.0, Clockwise270),
        (180.0, Clockwise180),
        (-180.0, Clockwise180),
        // Rounded by the writer.
        (-89.98, Clockwise90),
        (90.02, Clockwise270),
        // Any other angle has none.
        (-89.5, Rotation::None),
        (-45.0, Rotation::None),
        (60.0, Rotation::None),
        (135.0, Rotation::None),
        (f64::NAN, Rotation::None),
        (f64::INFINITY, Rotation::None),
    ] {
        assert_eq!(rotation(&[float(&ROLL, roll)]), expected, "{roll}");
        // With the other elements that FFmpeg writes, and the shorter kind of float.
        let children = [
            uint(&PROJECTION_TYPE, 0),
            float(&YAW, 0.0),
            float(&PITCH, 0.0),
            element(&ROLL, &(roll as f32).to_be_bytes()),
        ];
        assert_eq!(rotation(&children), expected, "{roll} in four bytes");
    }
    assert_eq!(rotation(&[element(&ROLL, &[])]), Rotation::None);
}

#[test]
fn a_projection_that_is_more_than_a_turn_of_the_picture_is_no_rotation() {
    let roll = float(&ROLL, -90.0);
    for (what, child) in [
        ("equirectangular", uint(&PROJECTION_TYPE, 1)),
        ("a cube map", uint(&PROJECTION_TYPE, 2)),
        ("a mesh", uint(&PROJECTION_TYPE, 3)),
        ("mirrored", float(&YAW, 180.0)),
        ("a yaw", float(&YAW, 30.0)),
        ("a pitch", float(&PITCH, 30.0)),
    ] {
        assert_eq!(rotation(&[child, roll.clone()]), Rotation::None, "{what}");
    }
}

#[test]
fn a_track_without_colour_and_projection_has_neither() {
    let track = video_track(&[video(&[])]);
    assert_eq!(track.color, CicpColor::UNSPECIFIED);
    assert_eq!(track.rotation, Rotation::None);
}

/// Damage inside one of the two takes nothing from the other one or from the cropping.
#[test]
fn a_damaged_colour_or_projection_loses_itself_alone() {
    let colour = |children: &[u8]| element(&COLOUR, children);
    let projection = |children: &[u8]| element(&PROJECTION, children);
    let primaries = uint(&PRIMARIES, 9);
    let roll = float(&ROLL, -90.0);
    // What is read of a track with both elements in front of the cropping.
    let read = |colour: &[u8], projection: &[u8]| {
        let children = [colour, projection, &crop([8, 20, 12, 4]).concat()].concat();
        let track = video_track(&[video(&[children])]);
        let cropped = track.clean_aperture.is_some();
        (track.color.primaries, track.rotation, cropped)
    };
    let (good_colour, good_projection) = (colour(&primaries), projection(&roll));
    let turned = Rotation::Clockwise90;
    assert_eq!(read(&good_colour, &good_projection), (9, turned, true));

    for (what, damage) in [
        ("nine bytes", element(&[], &[0; 9])),
        ("past its parent", vec![0x84, 0]),
        ("an open size", vec![0xff]),
        ("half an element", vec![]),
        ("no element", vec![0x80, 0, 0, 0]),
    ] {
        let damaged = |good: &[u8], id: [u8; 2]| [good, &id, &damage].concat();
        let bad = colour(&damaged(&primaries, MATRIX));
        assert_eq!(read(&bad, &good_projection), (2, turned, true), "{what}");
        let bad = projection(&damaged(&roll, YAW));
        let expected = (9, Rotation::None, true);
        assert_eq!(read(&good_colour, &bad), expected, "{what}");
    }
    // A float has four or eight bytes.
    let bad = projection(&[roll.clone(), element(&PITCH, &[0; 5])].concat());
    assert_eq!(read(&good_colour, &bad), (9, Rotation::None, true));

    // Nothing tells where an element without a size ends, so all of the `Video` is lost. The
    // backend refuses the file when such an element has children.
    let nothing = (2, Rotation::None, false);
    let open = |id: [u8; 2]| [&id[..], &[0xff]].concat();
    assert_eq!(read(&open(COLOUR), &good_projection), nothing);
    assert_eq!(read(&good_colour, &open(PROJECTION)), nothing);
}

#[test]
fn the_last_colour_and_projection_count() {
    let colour = |n| element(&COLOUR, &uint(&PRIMARIES, n));
    let projection = |roll| element(&PROJECTION, &float(&ROLL, roll));
    let both = |n, roll| video(&[colour(n), projection(roll)]);
    let read = |videos: &[Vec<u8>]| {
        let track = video_track(videos);
        (track.color.primaries, track.rotation)
    };
    let last = (9, Rotation::Clockwise90);
    assert_eq!(read(&[both(1, 180.0), both(9, -90.0)]), last);
    let children = [colour(1), projection(180.0), colour(9), projection(-90.0)];
    assert_eq!(read(&[video(&children)]), last);
    let none = (2, Rotation::None);
    assert_eq!(read(&[both(9, -90.0), video(&[])]), none);
    // An empty one replaces the one before, too.
    let empty = [element(&COLOUR, &[]), element(&PROJECTION, &[])];
    let children = [&children[..], &empty].concat();
    assert_eq!(read(&[video(&children)]), none);
}

#[test]
fn every_track_has_the_codec_id_of_the_file() {
    let long = "V_".repeat(65);
    // The codec id in the file and the one reported, and whether the track is a video track.
    let video = [
        // Named by rawshift.
        ("V_MPEG4/ISO/AVC", Some("V_MPEG4/ISO/AVC"), true),
        ("V_VP9", Some("V_VP9"), true),
        ("V_AV1\0\0\0", Some("V_AV1"), true),
        // Named by the backend alone.
        ("V_VP8", Some("V_VP8"), true),
        ("V_MPEG4/ISO/ASP", Some("V_MPEG4/ISO/ASP"), true),
        // Named by neither.
        ("V_PRORES", Some("V_PRORES"), false),
        ("V_Unknown / 1 ", Some("V_Unknown / 1 "), false),
        // Not usable, which is no error.
        ("", None, false),
        (&long, None, false),
    ];
    let mut tracks: Vec<_> = (1..)
        .zip(video)
        .map(|(number, (id, ..))| track(number, id, Some((64, 64)), &[]))
        .collect();
    tracks.push(track(20, "A_OPUS", None, &[]));
    tracks.push(track(21, "A_UNKNOWN", None, &[]));
    tracks.push(track(22, "S_TEXT/UTF8", None, &[]));
    let demuxer = open(file("matroska", &tracks, &[(0, vec![block(1, 0, &[0])])]));

    let found = demuxer.tracks();
    assert_eq!(found.len(), tracks.len());
    for (track, (id, expected, is_video)) in found.iter().zip(video) {
        assert_eq!(track.codec_id(), expected, "{id:?}");
        assert_eq!(track.as_video().is_some(), is_video, "{id:?}");
    }
    let rest: Vec<_> = found[video.len()..].iter().map(|t| t.codec_id()).collect();
    assert_eq!(
        rest,
        [Some("A_OPUS"), Some("A_UNKNOWN"), Some("S_TEXT/UTF8")]
    );
    assert_eq!(
        found[video.len()].as_audio().unwrap().codec_id.as_deref(),
        Some("A_OPUS")
    );
}

/// Neither many tracks nor many durations make the other slower. Looking through all the
/// durations for every track would take 60 billion steps here.
#[test]
fn many_tracks_and_repeated_durations_open_fast() {
    let entry = track(1, "V_VP9", Some((64, 64)), &[]);
    let duration = [0x23, 0xe3, 0x83, 0x84, 0x02, 0x62, 0x5a, 0x00]; // 40 ms
    let repeated = [&entry[5..], &duration.repeat(1_000_000)].concat();
    let mut tracks = vec![track(2, "V_VP9", Some((64, 64)), &[]); 60_000];
    tracks.push(element(&[0xae], &repeated));
    let bytes = file("webm", &tracks, &[(0, vec![block(1, 0, &vp9(true, 0))])]);

    let start = Instant::now();
    let demuxer = open(bytes);
    let took = start.elapsed();
    let last = demuxer.tracks().last().and_then(|t| t.as_video());
    let rate = last.and_then(|video| video.frame_rate).expect("a rate");
    assert_eq!((rate.numerator, rate.denominator), (25, 1));
    eprintln!("opened in {took:?}");
    assert!(took < Duration::from_secs(5), "{took:?}");
}

#[test]
fn packets_come_in_stored_order_and_then_end() {
    let mut demuxer = open(av1_file());
    assert_eq!(
        drain(&mut demuxer),
        [
            (VIDEO, 0, 0, true),
            (AUDIO, 0, 1, false),
            (VIDEO, 1_000, 2, false),
            (AUDIO, 1_000, 3, false),
            (VIDEO, 2_000, 4, true),
            (AUDIO, 2_000, 5, false),
            (VIDEO, 3_000, 6, false),
        ]
    );
    assert!(demuxer.next_packet().expect("still at the end").is_none());
}

#[test]
fn seeking_moves_the_whole_file_forwards_and_back() {
    let mut demuxer = open(av1_file());
    let video = TrackId::new(VIDEO.into());

    let two_seconds = SeekTo::Time(Duration::from_secs(2));
    let landed = demuxer
        .seek(video, two_seconds, SeekMode::Precise)
        .expect("seeks forward");
    assert_eq!(landed, 2_000);
    let packet = demuxer.next_packet().expect("reads").expect("a packet");
    assert_eq!((packet.pts, packet.is_keyframe), (Some(2_000), true));

    let landed = demuxer
        .seek(video, SeekTo::Timestamp(0), SeekMode::Precise)
        .expect("seeks back");
    assert_eq!(landed, 0);
    assert_eq!(drain(&mut demuxer).len(), 7);

    let err = demuxer
        .seek(TrackId::new(9), SeekTo::Timestamp(0), SeekMode::Precise)
        .expect_err("there is no track 9");
    assert!(matches!(err, VideoError::NoSuchTrack { .. }), "{err}");
}

/// Seek the video track to `to`, and return where that lands and the first
/// packet after it.
fn seek(demuxer: &mut MatroskaDemuxer, to: i64) -> (i64, u8, bool) {
    let landed = demuxer
        .seek(
            TrackId::new(VIDEO.into()),
            SeekTo::Timestamp(to),
            SeekMode::Precise,
        )
        .expect("seeks");
    let packet = demuxer.next_packet().expect("reads").expect("a packet");
    assert_eq!(packet.pts, Some(landed));
    assert_eq!(packet.track, TrackId::new(VIDEO.into()));
    (
        landed,
        packet.data[packet.data.len() - 1],
        packet.is_keyframe,
    )
}

#[test]
fn a_seek_between_keyframes_lands_on_the_one_before() {
    let mut demuxer = open(av1_file());
    for (to, landed) in [
        (3_000, (2_000, 4, true)),
        (3_999, (2_000, 4, true)),
        (2_000, (2_000, 4, true)),
        (1_999, (0, 0, true)),
        (1_000, (0, 0, true)),
        (-5, (0, 0, true)),
    ] {
        assert_eq!(seek(&mut demuxer, to), landed, "to {to}");
    }
}

#[test]
fn a_seek_works_after_and_past_the_end_of_the_file() {
    let mut demuxer = open(av1_file());
    assert_eq!(drain(&mut demuxer).len(), 7);
    assert_eq!(seek(&mut demuxer, 1_500), (0, 0, true));
    drain(&mut demuxer);
    for past in [4_000, 1 << 40, i64::MAX] {
        assert_eq!(seek(&mut demuxer, past), (2_000, 4, true), "to {past}");
        assert_eq!(drain(&mut demuxer).len(), 2);
    }
}

#[test]
fn a_seek_steps_back_over_cues_that_are_not_keyframes() {
    // A cluster with a cue every two seconds, and one keyframe at 4 s.
    let clusters: Vec<_> = (0..20)
        .map(|n| {
            let frame = if n == 2 { av1(true, n) } else { av1(false, n) };
            (u64::from(n) * 2_000, vec![block(VIDEO, 0, &frame)])
        })
        .collect();
    let tracks = [track(VIDEO, "V_AV1", Some((64, 48)), &[])];
    let mut demuxer = open(file("matroska", &tracks, &clusters));
    assert_eq!(seek(&mut demuxer, 37_000), (4_000, 2, true));
    assert_eq!(demuxer.next_packet().unwrap().unwrap().pts, Some(6_000));
    // Nothing before it can be decoded, so the start of the track it is.
    assert_eq!(seek(&mut demuxer, 3_000), (0, 0, false));
}

#[test]
fn a_seek_on_a_track_without_keyframe_marks_lands_on_its_last_packet_in_time() {
    let mut demuxer = open(av1_file());
    let landed = demuxer
        .seek(
            TrackId::new(AUDIO.into()),
            SeekTo::Timestamp(1_700),
            SeekMode::Coarse,
        )
        .expect("seeks");
    assert_eq!(landed, 1_000);
    assert_eq!(drain(&mut demuxer)[0], (AUDIO, 1_000, 3, false));

    // The backend names VP8, and its frames do not say what they are.
    let tracks = [track(VIDEO, "V_VP8", Some((64, 48)), &[])];
    let blocks = vec![
        block(VIDEO, 0, &[0]),
        block(VIDEO, 40, &[1]),
        block(VIDEO, 80, &[2]),
    ];
    let mut demuxer = open(file("webm", &tracks, &[(0, blocks)]));
    assert_eq!(seek(&mut demuxer, 79), (40, 1, false));
}

#[test]
fn a_seek_keeps_the_times_of_a_cluster_whose_cue_names_a_block() {
    let tracks = [
        track(VIDEO, "V_AV1", Some((64, 48)), &[]),
        track(AUDIO, "A_OPUS", None, &[]),
    ];
    // Clusters longer than their own start time, with a packet of each track
    // every second and a keyframe every four.
    let clusters: Vec<_> = [0..1, 1..6, 6..11, 11..14u8]
        .into_iter()
        .map(|seconds| {
            let start = seconds.start;
            let blocks = seconds.flat_map(|n| {
                let relative = i16::from(n - start) * 1_000;
                [
                    block(VIDEO, relative, &av1(n % 4 == 0, n)),
                    block(AUDIO, relative, &[n]),
                ]
            });
            (u64::from(start) * 1_000, blocks.collect())
        })
        .collect();

    for (at_end, relative) in [(false, false), (false, true), (true, false), (true, true)] {
        let cues = Cues {
            at_end,
            relative,
            ..Cues::default()
        };
        let bytes = file_with("matroska", &tracks, &clusters, cues);
        let mut demuxer = open(bytes);
        let whole = drain(&mut demuxer);
        assert_eq!(whole.len(), 28, "{cues:?}");
        for (id, step) in [(VIDEO, 4), (AUDIO, 1)] {
            for to in (0..14_000).step_by(250) {
                let landing = to / 1_000 / step * step;
                let landed = demuxer
                    .seek(
                        TrackId::new(id.into()),
                        SeekTo::Timestamp(to),
                        SeekMode::Precise,
                    )
                    .expect("seeks");
                assert_eq!(landed, landing * 1_000, "{cues:?}, track {id} to {to}");
                let start = whole
                    .iter()
                    .position(|&(track, pts, ..)| (track, pts) == (id, landed))
                    .expect("a packet of the file");
                assert_eq!(
                    drain(&mut demuxer),
                    whole[start..],
                    "{cues:?}, track {id} to {to}"
                );
            }
        }
    }
}

/// The backend skips a child that is longer than its parent, and goes by the later cues.
#[test]
fn a_seek_keeps_the_times_after_a_damaged_cue() {
    let tracks = [track(VIDEO, "V_AV1", Some((64, 48)), &[])];
    // A keyframe every second, in clusters longer than their own start time.
    let clusters: Vec<_> = [0..1, 1..6, 6..14u8]
        .into_iter()
        .map(|seconds| {
            let start = seconds.start;
            let blocks = seconds.map(|n| block(VIDEO, i16::from(n - start) * 1_000, &av1(true, n)));
            (u64::from(start) * 1_000, blocks.collect())
        })
        .collect();
    let relative_position = uint(&[0xf0], uint(&[0xe7], 0).len() as u64);
    for at_end in [false, true] {
        let cues = Cues {
            at_end,
            relative: true,
            ..Cues::default()
        };
        let bytes = file_with("matroska", &tracks, &clusters, cues);
        let first = bytes
            .windows(relative_position.len())
            .position(|window| window == relative_position)
            .expect("a relative position");
        // One byte too long, past the cues, and past the file.
        for size in [9u32, 200, 0x0fff_fffe] {
            let mut bytes = bytes.clone();
            bytes[first + 1..first + 5].copy_from_slice(&(size | 0x1000_0000).to_be_bytes());
            let mut demuxer = open(bytes);
            for n in 0..14u8 {
                let time = i64::from(n) * 1_000;
                let landed = seek(&mut demuxer, time);
                assert_eq!(landed, (time, n, true), "{cues:?}, size {size}");
            }
        }
    }
}

/// The size of the cues ends them in front of their last relative position, which is then
/// directly in the segment.
#[test]
fn cues_that_end_too_early_do_not_hide_the_packets() {
    let tracks = [track(VIDEO, "V_AV1", Some((64, 48)), &[])];
    let clusters: Vec<_> = (0..3u8)
        .map(|n| (u64::from(n) * 1_000, vec![block(VIDEO, 0, &av1(true, n))]))
        .collect();
    let packets = [
        (VIDEO, 0, 0, true),
        (VIDEO, 1_000, 1, true),
        (VIDEO, 2_000, 2, true),
    ];
    for reserved in [false, true] {
        let cues = Cues {
            relative: true,
            reserved,
            ..Cues::default()
        };
        let mut bytes = file_with("matroska", &tracks, &clusters, cues);
        let at = bytes.windows(4).position(|id| id == CUES);
        // One byte, the last one of the size.
        let size = &mut bytes[at.expect("the cues") + 7];
        *size = size
            .checked_sub(uint(&[0xf0], 0).len() as u8)
            .expect("no borrow");
        let mut demuxer = open(bytes);
        assert_eq!(drain(&mut demuxer), packets, "{cues:?}");
        for (_, time, n, _) in packets {
            assert_eq!(seek(&mut demuxer, time), (time, n, true), "{cues:?}");
        }
    }
}

/// Generated files for damaging, and what their packets hold.
struct Undamaged {
    /// The bytes of a file, and where the bodies of its clusters are.
    files: Vec<(Vec<u8>, Vec<Range<usize>>)>,
    /// The time of every packet by its bytes, which are unlike those of any other.
    times: HashMap<Vec<u8>, i64>,
}

/// The pair of bytes `k` of frame `n`: much that looks like the relative position of a cue.
fn relative_positions(n: u8, k: u8) -> [u8; 2] {
    [0xf0, 0x80 | ((n + k) % 3)]
}

/// The same with a `Void` after each.
fn relative_positions_and_voids(_: u8, k: u8) -> [u8; 2] {
    [if k.is_multiple_of(2) { 0xf0 } else { 0xec }, 0x80]
}

/// Files whose frames consist of the pairs that `content` gives.
fn undamaged(content: fn(u8, u8) -> [u8; 2]) -> Undamaged {
    let mut times = HashMap::new();
    // A keyframe every second, in clusters longer than their own start time.
    let clusters: Vec<_> = [0..1, 1..6, 6..14u8]
        .into_iter()
        .map(|seconds| {
            let start = seconds.start;
            let blocks = seconds.map(|n| {
                let mut frame = av1(true, n).to_vec();
                for k in 0..12 {
                    frame.extend(content(n, k));
                }
                times.insert(frame.clone(), i64::from(n) * 1_000);
                block(VIDEO, i16::from(n - start) * 1_000, &frame)
            });
            (u64::from(start) * 1_000, blocks.collect())
        })
        .collect();
    let tracks = [track(VIDEO, "V_AV1", Some((64, 48)), &[])];

    let mut files = Vec::new();
    for at_end in [false, true] {
        let cues = Cues {
            at_end,
            relative: true,
            ..Cues::default()
        };
        let known = file_with("matroska", &tracks, &clusters, cues);
        let find = |id: [u8; 4]| {
            let at = known.windows(4).enumerate().filter(move |(_, w)| *w == id);
            at.map(|(at, _)| at)
        };
        let size = |at| u32::from_be_bytes(known[at..at + 4].try_into().unwrap()) & 0x0fff_ffff;
        let bodies: Vec<_> = find(CLUSTER)
            .map(|at| at + 8..at + 8 + size(at + 4) as usize)
            .collect();
        assert_eq!(bodies.len(), 3);
        // The sizes that writers may leave open, and those that only damage does. The seek
        // head holds ids too, so the last one is that of the element.
        for open in [
            &[][..],
            &[SEGMENT],
            &[SEGMENT, CLUSTER],
            &[SEGMENT, INFO, TRACKS, TAGS, CUES],
        ] {
            let mut file = known.clone();
            // The backend refuses cues of open size at the end of the file.
            for &id in open.iter().filter(|&&id| !(at_end && id == CUES)) {
                let at = find(id).next_back().expect("the element");
                file[at + 4..at + 8].copy_from_slice(&[0x1f, 0xff, 0xff, 0xff]);
            }
            files.push((file, bodies.clone()));
        }
    }
    Undamaged { files, times }
}

/// What a damaged file returns, against the undamaged one.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Outcome {
    opens: bool,
    /// Packets read from the start, and after seeks.
    from_the_start: usize,
    after_seeks: usize,
    /// Packets that no frame of the undamaged file has the bytes of.
    wrong_bytes: usize,
    /// Packets with another time than the frame of the undamaged file that they are.
    wrong_times: usize,
}

fn outcome(file: Vec<u8>, times: &HashMap<Vec<u8>, i64>) -> Outcome {
    let mut outcome = Outcome::default();
    let Ok(mut demuxer) = MatroskaDemuxer::open(Cursor::new(file), ContainerId::Matroska) else {
        return outcome;
    };
    outcome.opens = true;
    let mut judge = |demuxer: &mut MatroskaDemuxer| {
        let mut count = 0;
        while let Ok(Some(packet)) = demuxer.next_packet() {
            count += 1;
            match times.get(&*packet.data) {
                None => outcome.wrong_bytes += 1,
                Some(&time) if packet.pts != Some(time) => outcome.wrong_times += 1,
                Some(_) => {}
            }
        }
        count
    };
    let from_the_start = judge(&mut demuxer);
    let mut after_seeks = 0;
    for to in [3_500, 9_000, 13_000] {
        let to = SeekTo::Timestamp(to);
        if demuxer
            .seek(TrackId::new(VIDEO.into()), to, SeekMode::Precise)
            .is_ok()
        {
            after_seeks += judge(&mut demuxer);
        }
    }
    outcome.from_the_start = from_the_start;
    outcome.after_seeks = after_seeks;
    outcome
}

/// The largest size of an element that is not an open one.
const LARGEST_SIZE: [u8; 8] = [0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xfe];

/// Where the ids of the tags and of the first cluster start.
fn tags_and_cluster(file: &[u8], bodies: &[Range<usize>]) -> (usize, usize) {
    let cluster = bodies[0].start - 8;
    let tags = file[..cluster].windows(4).rposition(|id| id == TAGS);
    (tags.expect("the tags"), cluster)
}

/// Damage that ends the backend's search for the cues early, and makes it go by the seek head.
/// The first cluster is lost, so reading from the start gives no packets.
#[test]
fn a_seek_keeps_the_times_after_damage_in_front_of_the_clusters() {
    let Undamaged { files, times } = undamaged(relative_positions);
    let mut only_after_seeks = 0;
    for (n, (file, bodies)) in files.iter().enumerate() {
        let (tags, cluster) = tags_and_cluster(file, bodies);
        let mut damages = Vec::new();
        for at in [tags, cluster] {
            for id in [0x86, 0x9f, 0xa0, 0xbb, 0xf0, 0xff] {
                damages.push((at, vec![id]));
            }
        }
        for over_the_id in 1..=8 {
            let at = cluster + over_the_id - LARGEST_SIZE.len();
            damages.push((at, LARGEST_SIZE.to_vec()));
        }
        for (at, bytes) in damages {
            let mut damaged = file.clone();
            damaged[at..at + bytes.len()].copy_from_slice(&bytes);
            let outcome = outcome(damaged, &times);
            let what = format!("file {n}, {bytes:x?} at {at}: {outcome:?}");
            assert_eq!((outcome.wrong_bytes, outcome.wrong_times), (0, 0), "{what}");
            if outcome.from_the_start == 0 && outcome.after_seeks > 0 {
                only_after_seeks += 1;
            }
        }
    }
    eprintln!("{only_after_seeks} files with packets only after seeks");
    assert!(only_after_seeks >= 20, "{only_after_seeks}");
}

/// The first cluster as an unknown element, with every size that ends it within the second one,
/// where the search for the cues then goes on.
///
/// Two cases are left out, because the packet is changed there. In its last six bytes, what looks
/// like a relative position and a `Void` has a cluster after it, as at the end of cues that are
/// too short. And in an element of open size, everything up to the next cluster counts as part
/// of it.
#[test]
fn an_element_that_ends_in_a_packet_changes_no_packet() {
    for content in [relative_positions, relative_positions_and_voids] {
        let Undamaged { files, times } = undamaged(content);
        let mut with_packets = 0;
        // The last file of each layout has elements of open size in front of the clusters.
        for (n, (file, bodies)) in files.iter().enumerate().filter(|(n, _)| n % 4 != 3) {
            let body = bodies[0].start;
            for end in bodies[1].start..bodies[1].end - 6 {
                let size = (end - body) as u32 | 0x1000_0000;
                let mut damaged = file.clone();
                damaged[body - 7] = 0xa1;
                damaged[body - 4..body].copy_from_slice(&size.to_be_bytes());
                let outcome = outcome(damaged, &times);
                let what = format!(
                    "file {n}, {} from its end: {outcome:?}",
                    bodies[1].end - end
                );
                assert_eq!((outcome.wrong_bytes, outcome.wrong_times), (0, 0), "{what}");
                with_packets += usize::from(outcome.after_seeks > 0);
            }
        }
        eprintln!("{with_packets} files with packets after seeks");
        assert!(with_packets >= 20, "{with_packets}");
    }
}

#[test]
fn packets_of_randomly_damaged_files_are_those_of_the_undamaged_file() {
    check_randomly_damaged(undamaged(relative_positions));
}

/// A `Void` in a packet does not show that a relative position is in the cues.
#[test]
fn packets_of_randomly_damaged_files_with_voids_in_the_frames_are_those_of_the_undamaged_file() {
    check_randomly_damaged(undamaged(relative_positions_and_voids));
}

/// Damages everything but the bodies of the clusters, and compares every packet with the
/// undamaged file, because a damaged one can have no packets to read from its start.
///
/// `RAWSHIFT_DAMAGED_FILES` sets how many files to try, for a longer check.
fn check_randomly_damaged(Undamaged { files, times }: Undamaged) {
    const SEED: u64 = 237;
    const THREADS: u64 = 4;
    let count = std::env::var("RAWSHIFT_DAMAGED_FILES")
        .map_or(40_000, |count| count.parse().expect("a number of files"));
    for (n, (file, _)) in files.iter().enumerate() {
        let outcome = outcome(file.clone(), &times);
        assert_eq!((outcome.wrong_bytes, outcome.wrong_times), (0, 0), "{n}");
        assert_eq!(
            (outcome.from_the_start, outcome.after_seeks),
            (14, 11 + 5 + 1),
            "{n}"
        );
    }

    // The same damage for the same number, however many files there are.
    let damaged = |n: u64| {
        let mut state = SEED << 32 | n;
        let mut random = |below: usize| {
            // SplitMix64.
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            ((z ^ (z >> 31)) % below as u64) as usize
        };
        let (file, bodies) = &files[random(files.len())];
        let mut file = file.clone();
        let mut write = |random: &mut dyn FnMut(usize) -> usize, bytes: &[u8]| {
            loop {
                let at = random(file.len() - bytes.len());
                let end = at + bytes.len();
                if bodies.iter().all(|b| end <= b.start || b.end <= at) {
                    file[at..end].copy_from_slice(bytes);
                    break;
                }
            }
        };
        match random(4) {
            0 => write(&mut random, &LARGEST_SIZE),
            1 => {
                let length = 1 + random(4);
                write(&mut random, &[0xff; 4][..length]);
            }
            kind => {
                for _ in 1..kind {
                    let byte = random(256) as u8;
                    write(&mut random, &[byte]);
                }
            }
        }
        file
    };
    let judge = |thread: u64| {
        let judge = |n| (n, outcome(damaged(n), &times));
        (thread..count)
            .step_by(THREADS as usize)
            .map(judge)
            .collect::<Vec<_>>()
    };
    let outcomes: Vec<_> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..THREADS)
            .map(|n| scope.spawn(move || judge(n)))
            .collect();
        threads
            .into_iter()
            .flat_map(|t| t.join().expect("no panic"))
            .collect()
    });

    let having = |of: fn(&Outcome) -> bool| outcomes.iter().filter(|(_, o)| of(o)).count();
    let with_packets = having(|o| o.after_seeks > 0);
    let only_after_seeks = having(|o| o.after_seeks > 0 && o.from_the_start == 0);
    let wrong_bytes = having(|o| o.wrong_bytes > 0);
    let wrong_times = having(|o| o.wrong_times > 0);
    eprintln!(
        "seed {SEED}, {count} files: {} open, {with_packets} have packets after a seek and \
         {only_after_seeks} only there, {wrong_bytes} have wrong bytes, {wrong_times} wrong times",
        having(|o| o.opens),
    );
    let first = outcomes
        .iter()
        .filter(|(_, o)| o.wrong_bytes + o.wrong_times > 0)
        .min_by_key(|(n, _)| n);
    assert!(first.is_none(), "{first:?}");
    assert!(with_packets as u64 >= count / 4, "{with_packets}");
    assert!(only_after_seeks as u64 >= count / 200, "{only_after_seeks}");
}

#[test]
fn a_seek_on_a_track_without_packets_moves_nothing() {
    let tracks = [
        track(VIDEO, "V_AV1", Some((64, 48)), &[]),
        track(AUDIO, "A_OPUS", None, &[]),
    ];
    let blocks = vec![
        block(VIDEO, 0, &av1(true, 0)),
        block(VIDEO, 40, &av1(false, 1)),
    ];
    let mut demuxer = open(file("matroska", &tracks, &[(0, blocks)]));
    demuxer.next_packet().expect("reads").expect("a packet");
    demuxer
        .seek(
            TrackId::new(AUDIO.into()),
            SeekTo::Timestamp(40),
            SeekMode::Precise,
        )
        .expect_err("there is nowhere to land");
    assert_eq!(drain(&mut demuxer), [(VIDEO, 40, 1, false)]);
}

#[test]
fn webm_vp9_keyframes_come_from_the_bitstream() {
    let bytes = file(
        "webm",
        &[track(VIDEO, "V_VP9", Some((64, 48)), &[])],
        &[(
            0,
            vec![
                block(VIDEO, 0, &vp9(true, 0)),
                block(VIDEO, 40, &vp9(false, 1)),
            ],
        )],
    );
    let mut demuxer = open(bytes);
    assert_eq!(demuxer.container(), ContainerId::WebM);
    let video = demuxer.tracks()[0].as_video().expect("a video track");
    assert_eq!(video.codec, VideoCodecId::Vp9);
    assert_eq!(video.bit_depth, None, "nothing states it");
    assert_eq!(
        drain(&mut demuxer),
        [(VIDEO, 0, 0, true), (VIDEO, 40, 1, false)]
    );
}

#[test]
fn a_malformed_file_is_a_container_error() {
    let whole = av1_file();
    // Cut inside the track list, and before the segment.
    for length in [120, 24] {
        let err =
            MatroskaDemuxer::open(Cursor::new(whole[..length].to_vec()), ContainerId::Matroska)
                .err()
                .expect("the file is incomplete");
        assert!(!err.is_capability_gap(), "{err}");
    }
}

/// A source that counts the bytes read from it.
struct Counting(Cursor<Vec<u8>>, Arc<AtomicU64>);

impl std::io::Read for Counting {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let count = self.0.read(out)?;
        self.1.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

impl std::io::Seek for Counting {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.0.seek(to)
    }
}

/// However far apart a file states its times to be.
#[test]
fn a_seek_reads_a_bounded_amount() {
    const LATE: u64 = 1 << 52;
    let frame = [&av1(false, 0)[..], &[0; 1_000]].concat();
    let blocks = (0..200).map(|at| block(VIDEO, at, &frame)).collect();
    let mut bytes = file(
        "matroska",
        &[track(VIDEO, "V_AV1", Some((64, 64)), &[0x81, 0, 0x4c, 0])],
        &[(0, vec![block(VIDEO, 0, &frame)]), (LATE, blocks)],
    );
    let duration = 4_000f64.to_be_bytes();
    let at = bytes.windows(8).position(|w| w == duration);
    let at = at.expect("a duration");
    bytes[at..at + 8].copy_from_slice(&(LATE as f64 + 4_000.0).to_be_bytes());

    let length = bytes.len() as u64;
    let read = Arc::new(AtomicU64::new(0));
    let source = Counting(Cursor::new(bytes), read.clone());
    let mut demuxer = MatroskaDemuxer::open(source, ContainerId::Matroska).expect("opens");
    read.store(0, Ordering::Relaxed);
    let end = SeekTo::Timestamp(LATE as i64 + 199);
    let landed = demuxer.seek(TrackId::new(1), end, SeekMode::Precise);
    // There is no keyframe, so it goes to the start.
    assert_eq!(landed.expect("seeks"), 0);
    let read = read.load(Ordering::Relaxed);
    eprintln!("MKV {:.1}", read as f64 / length as f64);
    assert!(read <= 12 * length, "{read} bytes read of {length}");
}
