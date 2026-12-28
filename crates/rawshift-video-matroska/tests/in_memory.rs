//! Demuxing Matroska and WebM files built in memory, element by element.

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rawshift_video_core::{
    ChromaSubsampling, CicpColor, ContainerId, Demuxer, Rotation, SeekMode, SeekTo, TrackId,
    VideoCodecId, VideoError,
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
#[derive(Clone, Copy, Debug)]
struct Cues {
    at_end: bool,
    relative: bool,
}

/// A file of `tracks` and of clusters given as a start time and blocks, with a
/// cue at the start of every cluster.
fn file(doctype: &str, tracks: &[Vec<u8>], clusters: &[(u64, Vec<Vec<u8>>)]) -> Vec<u8> {
    let cues = Cues {
        at_end: false,
        relative: false,
    };
    file_with(doctype, tracks, clusters, cues)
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
            (*time, element(&[0x1f, 0x43, 0xb6, 0x75], &body))
        })
        .collect();
    let mut segment = [
        element(&[0x15, 0x49, 0xa9, 0x66], &info.concat()),
        element(&[0x16, 0x54, 0xae, 0x6b], &tracks.concat()),
    ]
    .concat();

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
        element(&[0x1c, 0x53, 0xbb, 0x6b], &points.concat())
    };
    let bytes = clusters.iter().flat_map(|(_, bytes)| bytes);
    if layout.at_end {
        // As ffmpeg writes it: a seek head first, which points to the cues.
        let seek_head = |position: usize| {
            let seek = [
                element(&[0x53, 0xab], &[0x1c, 0x53, 0xbb, 0x6b]),
                uint(&[0x53, 0xac], position as u64),
            ];
            let seek = element(&[0x4d, 0xbb], &seek.concat());
            element(&[0x11, 0x4d, 0x9b, 0x74], &seek)
        };
        let first_cluster = seek_head(0).len() + segment.len();
        segment.extend(bytes);
        let head = seek_head(seek_head(0).len() + segment.len());
        segment.splice(0..0, head);
        segment.extend(cues(first_cluster as u64));
    } else {
        let first_cluster = segment.len() + cues(0).len();
        segment.extend(cues(first_cluster as u64));
        segment.extend(bytes);
    }

    [
        element(
            &[0x1a, 0x45, 0xdf, 0xa3],
            &element(&[0x42, 0x82], doctype.as_bytes()),
        ),
        element(&[0x18, 0x53, 0x80, 0x67], &segment),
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
    // The backend surfaces neither of these.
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
        let cues = Cues { at_end, relative };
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
