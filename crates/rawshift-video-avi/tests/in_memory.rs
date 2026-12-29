//! Demuxing of files built here byte by byte, so that every size, flag, and
//! offset is known.

use std::io::Cursor;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;

use rawshift_core::{MetadataNamespace, MetadataValue};
use rawshift_video_avi::AviDemuxer;
use rawshift_video_core::{
    ContainerId, Demuxer, SeekMode, SeekTo, Track, TrackId, VideoError, VideoResult,
};

const VIDEO: TrackId = TrackId::new(0);
const AUDIO: TrackId = TrackId::new(1);
const KEYFRAME: u32 = 0x10;

fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = id.to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out.resize(out.len().next_multiple_of(2), 0);
    out
}

fn list(kind: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    chunk(b"LIST", &[&kind[..], &children.concat()].concat())
}

fn words(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn strh(kind: &[u8; 4], scale: u32, rate: u32, length: u32, sample_size: u32) -> Vec<u8> {
    let mut out = kind.to_vec();
    out.extend(words(&[0, 0, 0, 0, scale, rate, 0, length, 0, 0]));
    out.extend(words(&[sample_size, 0, 0]));
    chunk(b"strh", &out)
}

/// A 64x48 stream at 25 frames per second.
fn video(code: &[u8; 4], frames: u32, index: Vec<u8>) -> Vec<u8> {
    let mut format = words(&[40, 64, 48, 1 | 24 << 16]);
    format.extend_from_slice(code);
    format.extend(words(&[0; 5]));
    let header = strh(b"vids", 1, 25, frames, 0);
    list(b"strl", &[header, chunk(b"strf", &format), index])
}

/// Mono 16-bit PCM at 8000 Hz.
fn audio(samples: u32, index: Vec<u8>) -> Vec<u8> {
    let format = words(&[1 | 1 << 16, 8_000, 16_000, 2 | 16 << 16, 0]);
    let header = strh(b"auds", 2, 16_000, samples, 2);
    list(b"strl", &[header, chunk(b"strf", &format[..18]), index])
}

fn riff(kind: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    chunk(b"RIFF", &[&kind[..], &children.concat()].concat())
}

/// Five frames, of which 0 and 3 are keyframes and 2 is empty, with the audio
/// of each between them. Returns the media list and its `idx1`, whose offsets
/// count from `base` bytes before the list's type.
fn movie(base: u32) -> (Vec<u8>, Vec<u8>) {
    let (mut media, mut index) = (Vec::new(), Vec::new());
    for frame in 0..5u8 {
        let data = vec![
            frame;
            if frame == 2 {
                0
            } else {
                5 + usize::from(frame)
            }
        ];
        for (id, data) in [(b"00dc", data), (b"01wb", vec![0x80 | frame; 640])] {
            let flags = if id == b"01wb" || frame % 3 == 0 {
                KEYFRAME
            } else {
                0
            };
            index.extend_from_slice(id);
            let offset = base + 4 + media.len() as u32;
            index.extend(words(&[flags, offset, data.len() as u32]));
            media.extend(chunk(id, &data));
        }
    }
    (list(b"movi", &[media]), chunk(b"idx1", &index))
}

fn headers(code: &[u8; 4]) -> Vec<u8> {
    let streams = [video(code, 5, vec![]), audio(1_600, vec![])];
    let mut children = vec![chunk(b"avih", &words(&[40_000]))];
    children.extend(streams);
    list(b"hdrl", &children)
}

/// The usual shape of a file: headers, media, `idx1`.
fn plain(code: &[u8; 4]) -> Vec<u8> {
    let (movi, idx1) = movie(0);
    riff(b"AVI ", &[headers(code), movi, idx1])
}

fn open(file: Vec<u8>) -> VideoResult<AviDemuxer<Cursor<Vec<u8>>>> {
    AviDemuxer::open(Cursor::new(file))
}

/// `(track, dts, duration, keyframe, first byte, size)` of every packet left.
fn rest(demuxer: &mut impl Demuxer) -> Vec<(u32, i64, u64, bool, u8, usize)> {
    std::iter::from_fn(|| demuxer.next_packet().expect("a packet"))
        .map(|p| {
            let (dts, duration) = (p.dts.unwrap(), p.duration.unwrap());
            let track = p.track.get();
            (track, dts, duration, p.is_keyframe, p.data[0], p.data.len())
        })
        .collect()
}

/// What [`movie`] holds, when only `keyframes` are known as such.
fn expected(keyframes: &[i64]) -> Vec<(u32, i64, u64, bool, u8, usize)> {
    let mut out = Vec::new();
    for frame in 0..5u8 {
        let time = i64::from(frame);
        // The empty frame takes its time and gives no packet.
        if frame != 2 {
            let is_key = keyframes.contains(&time);
            out.push((0, time, 1, is_key, frame, 5 + usize::from(frame)));
        }
        out.push((1, time * 320, 320, true, 0x80 | frame, 640));
    }
    out
}

#[test]
fn a_file_with_an_index_reads_in_stored_order() {
    let mut demuxer = open(plain(b"XVID")).unwrap();
    assert_eq!(demuxer.container(), ContainerId::Avi);
    let [Track::Video(video), Track::Audio(audio)] = demuxer.tracks() else {
        panic!("{:?}", demuxer.tracks());
    };
    assert_eq!((video.id, audio.id), (VIDEO, AUDIO));
    assert_eq!(video.fourcc.unwrap().to_string(), "XVID");
    let size = video.dimensions.unwrap();
    assert_eq!((size.width(), size.height()), (64, 48));
    assert_eq!(video.frame_count, Some(4));
    assert_eq!(video.duration, Some(Duration::from_millis(200)));
    assert_eq!(audio.duration, Some(Duration::from_millis(200)));
    assert_eq!((audio.sample_rate, audio.channels), (Some(8_000), Some(1)));
    assert_eq!(
        demuxer.metadata().container.duration,
        Some(Duration::from_millis(200))
    );
    assert_eq!(rest(&mut demuxer), expected(&[0, 3]));
    assert!(demuxer.next_packet().unwrap().is_none());
}

#[test]
fn index_offsets_may_count_from_the_start_of_the_file() {
    let headers = headers(b"XVID");
    // RIFF and its type, the headers, then LIST and its size.
    let (movi, idx1) = movie(12 + headers.len() as u32 + 8);
    let mut demuxer = open(riff(b"AVI ", &[headers, movi, idx1])).unwrap();
    assert_eq!(rest(&mut demuxer), expected(&[0, 3]));
}

#[test]
fn an_index_that_does_not_match_the_file_is_not_used() {
    let headers = headers(b"XVID");
    let (movi, idx1) = movie(7);
    let mut demuxer = open(riff(b"AVI ", &[headers, movi, idx1])).unwrap();
    assert_eq!(rest(&mut demuxer), expected(&[0]));
}

#[test]
fn display_times_are_given_only_where_the_codec_allows_it() {
    let pts = |code| {
        let mut demuxer = open(plain(code)).unwrap();
        demuxer.next_packet().unwrap().unwrap().pts
    };
    assert_eq!(pts(b"MJPG"), Some(0));
    assert_eq!(pts(b"XVID"), None);
}

#[test]
fn every_frame_of_an_intra_codec_is_a_keyframe() {
    let mut demuxer = open(plain(b"MJPG")).unwrap();
    assert_eq!(rest(&mut demuxer), expected(&[0, 1, 3, 4]));
}

#[test]
fn a_recording_that_was_cut_off_keeps_its_whole_chunks() {
    let headers = headers(b"XVID");
    let (movi, _) = movie(0);
    let start = 12 + headers.len();
    let whole = riff(b"AVI ", &[headers, movi]);
    // The last audio chunk loses its end, and the sizes were never filled in.
    for size in [0, u32::MAX] {
        let mut file = whole[..whole.len() - 10].to_vec();
        file[4..8].copy_from_slice(&size.to_le_bytes());
        file[start + 4..start + 8].copy_from_slice(&size.to_le_bytes());
        let mut demuxer = open(file).unwrap();
        let mut left = expected(&[0]);
        left.pop();
        assert_eq!(rest(&mut demuxer), left);
    }
}

#[test]
fn chunks_grouped_in_record_lists_are_found() {
    let records = [0u8, 1].map(|frame| {
        let picture = chunk(b"00dc", &[frame; 6]);
        list(b"rec ", &[picture, chunk(b"01wb", &[frame; 640])])
    });
    let palette = chunk(b"00pc", &[9; 4]);
    let movi = list(b"movi", &[records[0].clone(), palette, records[1].clone()]);
    let mut demuxer = open(riff(b"AVI ", &[headers(b"XVID"), movi])).unwrap();
    let packets = rest(&mut demuxer);
    let order: Vec<_> = packets.iter().map(|p| (p.0, p.1)).collect();
    assert_eq!(order, [(0, 0), (1, 0), (0, 1), (1, 320)]);
}

/// An OpenDML file of two `RIFF` chunks with a frame each. The second frame is
/// not a keyframe. `broken` changes the second entry of the index of indexes.
fn open_dml(broken: impl Fn(&mut u64), idx1: bool) -> Vec<u8> {
    let index = |parts: &[u64]| {
        let mut out = vec![4, 0, 0, 0];
        out.extend(words(&[parts.len() as u32]));
        out.extend_from_slice(b"00dc");
        out.extend(words(&[0; 3]));
        for part in parts {
            out.extend_from_slice(&part.to_le_bytes());
            out.extend(words(&[0, 1]));
        }
        chunk(b"indx", &out)
    };
    // One chunk of the index, for one frame of 6 bytes right before it.
    let part = |frame_at: u64, delta: bool| {
        let mut out = vec![2, 0, 0, 1];
        out.extend(words(&[1]));
        out.extend_from_slice(b"00dc");
        out.extend_from_slice(&(frame_at - 100).to_le_bytes());
        out.extend(words(&[0, 100, 6 | u32::from(delta) << 31]));
        chunk(b"ix00", &out)
    };
    let hdrl = |parts: &[u64]| list(b"hdrl", &[video(b"XVID", 2, index(parts))]);

    let first = 12 + hdrl(&[0, 0]).len() as u64 + 12;
    let frame = |tag| chunk(b"00dc", &[tag; 6]);
    let movi = |at, tag| list(b"movi", &[frame(tag), part(at + 8, tag != 0)]);
    let old = if idx1 {
        let mut entry = b"00dc".to_vec();
        entry.extend(words(&[KEYFRAME, 4, 6]));
        chunk(b"idx1", &entry)
    } else {
        vec![]
    };
    let second = first + (movi(first, 0).len() + old.len()) as u64 - 12 + 24;
    let mut parts = [first + 14, second + 14];
    broken(&mut parts[1]);
    [
        riff(b"AVI ", &[hdrl(&parts), movi(first, 0), old]),
        riff(b"AVIX", &[movi(second, 1)]),
    ]
    .concat()
}

#[test]
fn an_open_dml_file_reads_across_its_parts() {
    let frames = |keyframe| [(0, 0, 1, true, 0, 6), (0, 1, 1, keyframe, 1, 6)];
    let mut demuxer = open(open_dml(|_| {}, true)).unwrap();
    assert_eq!(rest(&mut demuxer), frames(false));
    let landed = demuxer.seek(VIDEO, SeekTo::Timestamp(1), SeekMode::Precise);
    assert_eq!(landed.unwrap(), 0, "frame 1 is not a keyframe");
}

#[test]
fn a_damaged_open_dml_index_gives_way_to_a_walk() {
    // `idx1` covers the first part only, so it cannot stand in.
    let past_the_end = |at: &mut u64| *at = u64::MAX;
    let back_to_the_first = |at: &mut u64| *at = 0;
    for file in [
        open_dml(past_the_end, true),
        open_dml(back_to_the_first, false),
    ] {
        let mut demuxer = open(file).unwrap();
        let order: Vec<_> = rest(&mut demuxer).iter().map(|p| (p.1, p.4)).collect();
        assert_eq!(order, [(0, 0), (1, 1)]);
    }
}

#[test]
fn an_open_dml_index_that_stops_early_gives_way_to_a_walk() {
    let mut file = open_dml(|_| {}, false);
    // The index of indexes is valid, and lists only the first of its two parts.
    let at = file.windows(4).position(|id| id == b"indx").unwrap();
    assert_eq!(file[at + 12..at + 16], [2, 0, 0, 0]);
    file[at + 12] = 1;
    let mut demuxer = open(file).unwrap();
    let order: Vec<_> = rest(&mut demuxer).iter().map(|p| (p.1, p.4)).collect();
    assert_eq!(order, [(0, 0), (1, 1)]);
}

#[test]
fn an_index_that_was_cut_off_gives_way_to_a_walk() {
    let whole = plain(b"XVID");
    // Between entries, and inside one.
    for cut in [16, 100] {
        let mut demuxer = open(whole[..whole.len() - cut].to_vec()).unwrap();
        assert_eq!(rest(&mut demuxer), expected(&[0]));
    }
}

#[test]
fn a_configuration_record_lets_the_frames_tell_which_are_keyframes() {
    // Records that state NAL lengths of 4 bytes, then a frame that others need
    // and one that needs others, by the type in the first byte of the NAL.
    let avc = [&[1, 100, 0, 30, 0xff][..], &[0; 2]].concat();
    let mut hevc = vec![1; 23];
    hevc[21] = 3;
    hevc[22] = 0;
    for (code, record, key, delta) in [(b"H264", avc, 0x65, 0x41), (b"HEVC", hevc, 19 << 1, 1 << 1)]
    {
        let mut format = words(&[40, 64, 48, 1 | 24 << 16]);
        format.extend_from_slice(code);
        format.extend(words(&[0; 5]));
        format.extend(record);
        let header = strh(b"vids", 1, 25, 2, 0);
        let stream = list(b"strl", &[header, chunk(b"strf", &format)]);
        let frame = |kind| chunk(b"00dc", &[0, 0, 0, 2, kind, 1]);
        let movi = list(b"movi", &[frame(delta), frame(key)]);
        // The index has the marks the wrong way round.
        let mut index = Vec::new();
        for (flags, offset) in [(KEYFRAME, 4), (0, 18)] {
            index.extend_from_slice(b"00dc");
            index.extend(words(&[flags, offset, 6]));
        }
        let hdrl = list(b"hdrl", &[stream]);
        let file = riff(b"AVI ", &[hdrl, movi, chunk(b"idx1", &index)]);
        let marks: Vec<_> = rest(&mut open(file).unwrap()).iter().map(|p| p.3).collect();
        assert_eq!(marks, [false, true], "{}", code.escape_ascii());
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

/// Main profile at level 3, with a count of pictures that has 6 bits, and one reference to it.
fn parameter_sets() -> [Vec<u8>; 2] {
    let profile = "01001101 00000000 00011110";
    let sequence = format!("{profile} 1 1 1 011 00101 0 0001000 00100 1 1");
    let picture = "1 1 00 1 1 1 000 1 1 1 100 1";
    [unit(0x67, &sequence), unit(0x68, picture)]
}

/// The picture at `order`, by the letter of its type. `R` is one with a recovery point.
fn picture(kind: char, order: u8) -> Vec<Vec<u8>> {
    let (header, kind, id) = match kind {
        'K' => (0x65, "0001000", "1"),
        'R' => (0x61, "0001000", ""),
        'P' => (0x61, "1", ""),
        _ => (0x01, "010", ""),
    };
    let slice = unit(
        header,
        &format!("1 {kind} 1 0000 {id} {order:06b} 000000 11111111"),
    );
    if header == 0x61 && kind == "0001000" {
        vec![vec![6, 6, 1, 0xc4, 0x80], slice]
    } else {
        vec![slice]
    }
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

/// An IDR picture and an open group, as they are stored.
const PICTURES: [(char, u8); 8] = [
    ('K', 0),
    ('P', 6),
    ('B', 2),
    ('B', 4),
    ('R', 12),
    ('B', 8),
    ('B', 10),
    ('P', 18),
];
/// When each is shown.
const SHOWN: [i64; 8] = [0, 3, 1, 2, 6, 4, 5, 7];

/// The access units of [`PICTURES`], the first with the parameter sets.
fn h264() -> Vec<Vec<Vec<u8>>> {
    let mut out: Vec<_> = PICTURES.map(|(kind, order)| picture(kind, order)).into();
    out[0].splice(0..0, parameter_sets());
    out
}

/// A file with a frame for each of `chunks`, whose index marks the frames in `marked`, or which
/// has no index.
fn h264_file(chunks: &[Vec<u8>], marked: Option<&[usize]>) -> Vec<u8> {
    let count = chunks.len() as u32;
    let hdrl = list(b"hdrl", &[video(b"H264", count, vec![])]);
    let (mut media, mut index) = (Vec::new(), Vec::new());
    for (at, data) in chunks.iter().enumerate() {
        let is_marked = marked.is_some_and(|marked| marked.contains(&at));
        index.extend_from_slice(b"00dc");
        let offset = 4 + media.len() as u32;
        index.extend(words(&[
            if is_marked { KEYFRAME } else { 0 },
            offset,
            data.len() as u32,
        ]));
        media.extend(chunk(b"00dc", data));
    }
    let mut children = vec![hdrl, list(b"movi", &[media])];
    if marked.is_some() {
        children.push(chunk(b"idx1", &index));
    }
    riff(b"AVI ", &children)
}

#[test]
fn h264_with_start_codes_gets_a_record_lengths_and_display_times() {
    let units = h264();
    let chunks: Vec<_> = units.iter().map(|units| with_start_codes(units)).collect();
    // The marks of the index are right, wrong, or missing, and the frames tell anyway.
    for marked in [Some(&[0, 4][..]), Some(&[0, 1, 4, 6]), Some(&[]), None] {
        let mut demuxer = open(h264_file(&chunks, marked)).unwrap();
        let track = demuxer.tracks()[0].as_video().unwrap();
        let record = track.codec_config.as_bytes();
        assert_eq!(record[..6], [1, 77, 0, 30, 0xff, 0xe1]);
        assert_eq!(track.bit_depth.map(|depth| depth.bits()), Some(8));

        let packets: Vec<_> = std::iter::from_fn(|| demuxer.next_packet().unwrap()).collect();
        for (at, packet) in packets.iter().enumerate() {
            assert_eq!(packet.data, with_lengths(&units[at]));
            assert_eq!(packet.pts, Some(SHOWN[at]), "{marked:?}, packet {at}");
            assert_eq!(packet.dts, Some(at as i64));
            assert_eq!(packet.is_keyframe, [0, 4].contains(&at), "packet {at}");
        }
        assert_eq!(packets.len(), 8);

        // The open group starts with picture 6, so what is shown before is not in it.
        for (target, landed) in [(7, 6), (6, 6), (5, 0), (4, 0), (0, 0), (-1, 0), (99, 6)] {
            let to = SeekTo::Timestamp(target);
            let time = demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap();
            assert_eq!(time, landed, "{marked:?}, seek to {target}");
            let left: Vec<_> = std::iter::from_fn(|| demuxer.next_packet().unwrap()).collect();
            let from = if landed == 6 { 4 } else { 0 };
            assert!(left == packets[from..], "{marked:?}, seek to {target}");
        }
    }
}

/// The index marks every frame, and only two are a start. A seek asks 4096 of them.
#[test]
fn a_seek_that_asks_too_many_frames_lands_on_the_first() {
    let frame = |at: usize| match at {
        0 => h264().remove(0),
        10 => picture('K', 0),
        _ => picture('P', (at % 32 * 2) as u8),
    };
    let last = 10 + 4096;
    let chunks: Vec<_> = (0..=last).map(|at| with_start_codes(&frame(at))).collect();
    let marked: Vec<_> = (0..=last).collect();
    let mut demuxer = open(h264_file(&chunks, Some(&marked))).unwrap();
    for (target, expected) in [(last - 1, 10), (last, 0)] {
        let to = SeekTo::Timestamp(target as i64);
        let landed = demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap();
        assert_eq!(landed, expected, "seek to {target}");
        let packet = demuxer.next_packet().unwrap().unwrap();
        assert_eq!((packet.pts, packet.is_keyframe), (Some(expected), true));
    }
}

/// Frames that hide their first slice behind 256 KiB cost a seek that much each, up to 256 MiB.
#[test]
fn a_seek_that_reads_too_much_lands_on_the_first_frame() {
    let hidden = [&[0, 0, 1, 6, 5][..], &[0xff; 256 << 10]].concat();
    let chunks = [
        with_start_codes(&h264()[0]),
        with_start_codes(&picture('K', 0)),
        hidden,
    ];
    let mut file = h264_file(&chunks, Some(&[0, 1, 2]));
    // The index names the last frame 1100 times.
    let index = file.len() - 3 * 16;
    let entry = file[index + 2 * 16..].to_vec();
    file.extend(entry.repeat(1099));
    let size = (file.len() - index) as u32;
    file[index - 4..index].copy_from_slice(&size.to_le_bytes());
    let size = file.len() as u32 - 8;
    file[4..8].copy_from_slice(&size.to_le_bytes());

    let mut demuxer = open(file).unwrap();
    for (target, expected) in [(700, 1), (1100, 0)] {
        let to = SeekTo::Timestamp(target);
        let landed = demuxer.seek(VIDEO, to, SeekMode::Precise).unwrap();
        assert_eq!(landed, expected, "seek to {target}");
    }
}

#[test]
fn a_dropped_h264_frame_keeps_the_times_of_the_others() {
    let mut units = h264();
    units.insert(2, Vec::new());
    let mut chunks: Vec<_> = units.iter().map(|units| with_start_codes(units)).collect();
    chunks[2].clear();
    let mut demuxer = open(h264_file(&chunks, Some(&[0, 5]))).unwrap();
    let times: Vec<_> = std::iter::from_fn(|| demuxer.next_packet().unwrap())
        .map(|packet| (packet.dts.unwrap(), packet.pts.unwrap()))
        .collect();
    // Tick 2 has no frame, and the one before it is shown for longer.
    let expected = [
        (0, 0),
        (1, 4),
        (3, 1),
        (4, 3),
        (5, 7),
        (6, 5),
        (7, 6),
        (8, 8),
    ];
    assert_eq!(times, expected);
}

/// Fails once, when it is read past `fails_at`.
struct Unreliable {
    file: Cursor<Vec<u8>>,
    fails_at: Arc<AtomicU64>,
}

impl std::io::Read for Unreliable {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let end = self.file.position() + out.len() as u64;
        if self.fails_at.load(Relaxed) < end {
            self.fails_at.store(u64::MAX, Relaxed);
            return Err(std::io::Error::other("a bad sector"));
        }
        self.file.read(out)
    }
}

impl std::io::Seek for Unreliable {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.file.seek(to)
    }
}

/// Reading ahead can fail for a frame that is there. The ones after it keep their times.
#[test]
fn an_error_while_reading_ahead_does_not_shift_the_times() {
    // Larger than what is buffered, so that each is read on its own.
    let mut units = h264();
    for units in &mut units {
        units.last_mut().unwrap().resize(20_000, 0xaa);
    }
    let chunks: Vec<_> = units.iter().map(|units| with_start_codes(units)).collect();
    let file = h264_file(&chunks, Some(&[0, 4]));
    let third = file
        .windows(9)
        .rposition(|at| at == &chunks[3][..9])
        .unwrap();
    let fails_at = Arc::new(AtomicU64::new(u64::MAX));
    let file = Unreliable {
        file: Cursor::new(file),
        fails_at: fails_at.clone(),
    };
    let mut demuxer = AviDemuxer::open(file).unwrap();
    let mut results = Vec::new();
    fails_at.store(third as u64, Relaxed);
    for _ in 0..8 {
        let packet = demuxer.next_packet().map(|packet| packet.unwrap().pts);
        results.push(packet.ok().flatten());
    }
    assert!(results.contains(&None), "{results:?}");
    for (result, shown) in results.iter().zip(SHOWN) {
        assert!(result.is_none_or(|time| time == shown), "{results:?}");
    }
}

#[test]
fn h264_without_parameter_sets_is_listed_and_read_as_it_is_stored() {
    let chunks: Vec<_> = h264().iter().map(|units| with_start_codes(units)).collect();
    let mut demuxer = open(h264_file(&chunks[1..4], Some(&[0]))).unwrap();
    assert!(
        demuxer.tracks()[0]
            .as_video()
            .unwrap()
            .codec_config
            .is_empty()
    );
    for chunk in &chunks[1..4] {
        let packet = demuxer.next_packet().unwrap().unwrap();
        assert_eq!((&packet.data, packet.pts), (chunk, None));
        assert!(!packet.is_keyframe);
    }
}

#[test]
fn a_seek_lands_on_a_keyframe_and_takes_the_audio_along() {
    let mut demuxer = open(plain(b"XVID")).unwrap();
    let mut seek = |track, to| {
        let landed = demuxer.seek(track, to, SeekMode::Precise).unwrap();
        (landed, rest(&mut demuxer))
    };
    let all = expected(&[0, 3]);

    let (landed, packets) = seek(VIDEO, SeekTo::Timestamp(4));
    assert_eq!(landed, 3);
    // Frame 3 is packet 5, because frame 2 gives none.
    assert_eq!(packets, all[5..]);
    let (landed, packets) = seek(VIDEO, SeekTo::Time(Duration::from_millis(119)));
    assert_eq!((landed, packets), (0, all.clone()));
    assert_eq!(seek(VIDEO, SeekTo::Timestamp(-5)).0, 0);
    // Audio starts anywhere, and the video before it starts on a keyframe.
    let (landed, packets) = seek(AUDIO, SeekTo::Time(Duration::from_millis(170)));
    assert_eq!(landed, 1_280);
    assert_eq!(packets[0], all[5]);
    assert_eq!(packets.last(), all.last());

    let missing = demuxer.seek(TrackId::new(9), SeekTo::Timestamp(0), SeekMode::Precise);
    assert!(matches!(missing, Err(VideoError::NoSuchTrack { .. })));
}

#[test]
fn the_info_list_and_the_recording_date_become_metadata() {
    let info = list(
        b"INFO",
        &[chunk(b"ISFT", b"Tool 1\0"), chunk(b"ICRD", b"2024\0")],
    );
    let (movi, idx1) = movie(0);
    let mut file = riff(
        b"AVI ",
        &[headers(b"XVID"), info.clone(), movi.clone(), idx1.clone()],
    );
    let demuxer = open(file).unwrap();
    let metadata = demuxer.metadata();
    assert_eq!(
        metadata.container_entry(MetadataNamespace::Other, "riff.INFO.ISFT"),
        Some(&MetadataValue::Text("Tool 1".into()))
    );
    assert_eq!(metadata.container.creation_time.as_deref(), Some("2024"));

    // The date a camera writes is closer to the recording.
    let date = chunk(b"IDIT", b"SAT JAN 06 10:00:00 2024\n\0");
    let hdrl = list(b"hdrl", &[date, video(b"XVID", 5, vec![])]);
    file = riff(b"AVI ", &[hdrl, info, movi, idx1]);
    assert_eq!(
        open(file)
            .unwrap()
            .metadata()
            .container
            .creation_time
            .as_deref(),
        Some("SAT JAN 06 10:00:00 2024")
    );
}

#[test]
fn a_file_without_headers_or_media_is_refused() {
    let message = |file| open(file).err().unwrap().to_string();
    let (movi, _) = movie(0);
    assert!(message(riff(b"AVI ", &[movi])).contains("no stream headers"));
    assert!(message(riff(b"AVI ", &[headers(b"XVID")])).contains("no `movi` list"));
    assert!(message(Vec::new()).contains("AVI container error"));
}

/// Truncated and altered files may fail, but must not panic, hang, or give more
/// data than they hold.
#[test]
fn damaged_files_end_cleanly() {
    let coded: Vec<_> = h264().iter().map(|units| with_start_codes(units)).collect();
    let files = [
        plain(b"XVID"),
        open_dml(|_| {}, true),
        h264_file(&coded, Some(&[0, 4])),
    ];
    for file in files {
        let check = |damaged: Vec<u8>| {
            let limit = damaged.len();
            let Ok(mut demuxer) = open(damaged) else {
                return;
            };
            let _ = demuxer.seek(VIDEO, SeekTo::Timestamp(3), SeekMode::Precise);
            for _ in 0..limit {
                match demuxer.next_packet() {
                    Ok(Some(packet)) => assert!(packet.data.len() <= limit),
                    Ok(None) | Err(_) => return,
                }
            }
            panic!("more packets than bytes");
        };
        for length in 0..file.len() {
            check(file[..length].to_vec());
        }
        for at in 0..file.len() {
            for byte in [0, 1, 0x7f, 0x80, 0xff] {
                let mut damaged = file.clone();
                damaged[at] = byte;
                check(damaged);
            }
        }
    }
}
