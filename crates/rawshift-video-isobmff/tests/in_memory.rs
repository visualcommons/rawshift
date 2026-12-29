//! Demuxing files built in memory, box by box.
//!
//! These reach what `demux_fixtures.rs` cannot: files no encoder writes, and
//! codecs an installed ffmpeg may lack. Nothing here skips.

use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mp4_atom::{
    Atom, Audio, Av01, Av1c, Avc1, Avcc, Codec, Colr, Dops, Edts, Elst, ElstEntry, Encode, FourCC,
    Ftyp, Hdlr, Hvc1, Hvcc, Matrix, Mdhd, Mdia, Mehd, Minf, Moof, Moov, Mvex, Mvhd, Opus, Sowt,
    Stbl, Stco, Stsc, StscEntry, Stsd, Stss, Stsz, StszSamples, Stts, SttsEntry, Tfdt, Tfhd, Tkhd,
    Traf, Trak, Trex, Trun, TrunEntry, Visual,
};
use rawshift_video_core::{
    ChromaSubsampling, Demuxer, FourCc, Rotation, SeekMode, SeekTo, Track, TrackId, VideoCodecId,
    VideoError,
};
use rawshift_video_isobmff::IsoBmffDemuxer;

const VISUAL: (u16, u16) = (64, 48);

fn visual() -> Visual {
    Visual {
        width: VISUAL.0,
        height: VISUAL.1,
        ..Default::default()
    }
}

/// One track, in chunks of `per_chunk` samples.
struct TestTrack {
    codec: Codec,
    handler: &'static [u8; 4],
    timescale: u32,
    /// Ticks per sample.
    delta: u32,
    /// Where each chunk starts, counted from the start of the media.
    offsets: Vec<u32>,
    per_chunk: u32,
    /// One-based numbers of the sync samples, or `None` for all of them.
    sync: Option<Vec<u32>>,
    edits: Vec<ElstEntry>,
    matrix: Matrix,
}

/// Every sample is this long, and holds its own offset byte.
const SAMPLE_BYTES: u32 = 4;
const FTYP_BYTES: u32 = 16;
/// The media starts after `ftyp` and the header of `mdat`.
const MEDIA_START: u32 = FTYP_BYTES + 8;

impl TestTrack {
    fn new(codec: impl Into<Codec>, handler: &'static [u8; 4], timescale: u32) -> Self {
        Self {
            codec: codec.into(),
            handler,
            timescale,
            delta: 1,
            offsets: vec![0],
            per_chunk: 1,
            sync: None,
            edits: Vec::new(),
            matrix: Matrix::default(),
        }
    }

    fn trak(&self, id: u32) -> Trak {
        let count = self.offsets.len() as u32 * self.per_chunk;
        let stbl = Stbl {
            stsd: Stsd {
                codecs: vec![self.codec.clone()],
            },
            stts: Stts {
                entries: vec![SttsEntry {
                    sample_count: count,
                    sample_delta: self.delta,
                }],
            },
            stss: self.sync.clone().map(|entries| Stss { entries }),
            stsc: Stsc {
                entries: vec![StscEntry {
                    first_chunk: 1,
                    samples_per_chunk: self.per_chunk,
                    sample_description_index: 1,
                }],
            },
            stsz: Stsz {
                samples: StszSamples::Identical {
                    count,
                    size: SAMPLE_BYTES,
                },
            },
            stco: Some(Stco {
                entries: self.offsets.iter().map(|o| MEDIA_START + o).collect(),
            }),
            ..Default::default()
        };
        Trak {
            tkhd: Tkhd {
                track_id: id,
                width: VISUAL.0.into(),
                height: VISUAL.1.into(),
                matrix: self.matrix.clone(),
                ..Default::default()
            },
            edts: (!self.edits.is_empty()).then(|| Edts {
                elst: Some(Elst {
                    entries: self.edits.clone(),
                }),
            }),
            mdia: Mdia {
                mdhd: Mdhd {
                    timescale: self.timescale,
                    duration: u64::from(count * self.delta),
                    language: "und".to_owned(),
                    ..Default::default()
                },
                hdlr: Hdlr {
                    handler: FourCC::new(self.handler),
                    name: String::new(),
                },
                minf: Minf {
                    stbl,
                    ..Default::default()
                },
            },
            ..Default::default()
        }
    }
}

/// A file of 256 media bytes and `tracks`, numbered from 1.
fn file(tracks: &[TestTrack]) -> Vec<u8> {
    movie(tracks, None)
}

/// As [`file`], with the atom that announces fragments.
fn movie(tracks: &[TestTrack], mvex: Option<Mvex>) -> Vec<u8> {
    let mut out = Vec::new();
    Ftyp {
        major_brand: FourCC::new(b"isom"),
        minor_version: 0,
        compatible_brands: vec![],
    }
    .encode(&mut out)
    .expect("ftyp");
    assert_eq!(out.len(), FTYP_BYTES as usize);
    out.extend_from_slice(&(8u32 + 256).to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.extend(0..=255u8);

    Moov {
        mvhd: Mvhd {
            timescale: 1_000,
            ..Default::default()
        },
        trak: tracks
            .iter()
            .zip(1..)
            .map(|(track, id)| track.trak(id))
            .collect(),
        mvex,
        ..Default::default()
    }
    .encode(&mut out)
    .expect("moov");
    out
}

fn open(bytes: Vec<u8>) -> IsoBmffDemuxer<Cursor<Vec<u8>>> {
    IsoBmffDemuxer::open(Cursor::new(bytes)).expect("the file opens")
}

/// The track, first byte, and keyframe flag of every packet left.
fn drain(demuxer: &mut IsoBmffDemuxer<Cursor<Vec<u8>>>) -> Vec<(u32, u8, bool)> {
    std::iter::from_fn(|| demuxer.next_packet().expect("packets read"))
        .map(|p| (p.track.get(), p.data[0], p.is_keyframe))
        .collect()
}

fn hevc(chroma_format_idc: u8, depth_minus8: u8) -> Hvc1 {
    Hvc1 {
        visual: visual(),
        hvcc: Hvcc {
            chroma_format_idc,
            bit_depth_luma_minus8: depth_minus8,
            bit_depth_chroma_minus8: depth_minus8,
            length_size_minus_one: 3,
            ..Hvcc::new()
        },
        ..Default::default()
    }
}

fn av1() -> Av01 {
    Av01 {
        visual: visual(),
        av1c: Av1c {
            chroma_subsampling_x: true,
            chroma_subsampling_y: true,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn opus() -> Opus {
    Opus {
        audio: Audio {
            data_reference_index: 1,
            channel_count: 2,
            sample_size: 16,
            sample_rate: 48_000.into(),
        },
        dops: Dops {
            output_channel_count: 2,
            pre_skip: 0,
            input_sample_rate: 48_000,
            output_gain: 0,
        },
        btrt: None,
    }
}

/// Uncompressed little-endian 16-bit audio, as QuickTime names it.
fn sowt() -> Sowt {
    Sowt {
        audio: opus().audio,
        pcmc: None,
        chnl: None,
        btrt: None,
    }
}

#[test]
fn an_atom_that_runs_past_the_end_of_the_file_ends_the_walk() {
    // The second atom states a 64-bit size of 2^64 - 8. Read as a signed
    // distance that is a step backwards, onto the same atom, forever.
    let mut backwards = b"\0\0\0\x08free\0\0\0\x01free".to_vec();
    backwards.extend_from_slice(&(u64::MAX - 7).to_be_bytes());
    let err = IsoBmffDemuxer::open(Cursor::new(backwards))
        .err()
        .expect("there is no moov");
    assert!(err.to_string().contains("no moov"), "{err}");

    // A moov cut short says so.
    let whole = file(&[TestTrack::new(av1(), b"vide", 600)]);
    let err = IsoBmffDemuxer::open(Cursor::new(whole[..whole.len() - 1].to_vec()))
        .err()
        .expect("the moov is incomplete");
    assert!(err.to_string().contains("moov atom runs past"), "{err}");

    // A damaged atom after the moov does not take the file with it.
    let mut trailing = whole;
    trailing.extend_from_slice(b"\xff\xff\xff\xfffree");
    assert_eq!(open(trailing).tracks().len(), 1);
}

#[test]
fn packets_follow_the_order_they_are_stored_in() {
    // Video counts in 600ths of a second and audio in 48000ths, so audio ticks
    // run far ahead of video ticks for the same moment.
    let mut video = TestTrack::new(av1(), b"vide", 600);
    video.delta = 20;
    video.offsets = vec![0, 8, 16];
    let mut audio = TestTrack::new(opus(), b"soun", 48_000);
    audio.delta = 1_600;
    audio.offsets = vec![4, 12, 20];

    let order: Vec<_> = drain(&mut open(file(&[video, audio])))
        .into_iter()
        .map(|(track, offset, _)| (track, offset))
        .collect();
    assert_eq!(order, [(1, 0), (2, 4), (1, 8), (2, 12), (1, 16), (2, 20)]);
}

#[test]
fn uncompressed_audio_comes_one_packet_per_chunk() {
    // Two video frames, each followed by ten stereo 16-bit audio frames.
    let mut video = TestTrack::new(av1(), b"vide", 4_800);
    video.offsets = vec![0, 44];
    let mut audio = TestTrack::new(sowt(), b"soun", 48_000);
    audio.offsets = vec![4, 48];
    audio.per_chunk = 10;

    let mut demuxer = open(file(&[video, audio]));
    let audio = TrackId::new(2);
    let packets: Vec<_> = std::iter::from_fn(|| demuxer.next_packet().expect("packets read"))
        .filter(|p| p.track == audio)
        .map(|p| (p.data, p.pts, p.dts, p.duration))
        .collect();
    assert_eq!(
        packets,
        [
            ((4..44).collect(), Some(0), Some(0), Some(10)),
            ((48..88).collect(), Some(10), Some(10), Some(10)),
        ]
    );

    // A seek lands on the packet that holds the requested audio frame.
    let landed = demuxer
        .seek(audio, SeekTo::Timestamp(15), SeekMode::Precise)
        .expect("seeks");
    assert_eq!(landed, 10);
}

#[test]
fn seeking_moves_every_track_to_the_same_moment() {
    // Four video samples a second apart, sync at 0 s and 2 s, and audio at
    // half-second steps.
    let mut video = TestTrack::new(av1(), b"vide", 600);
    video.delta = 600;
    video.offsets = vec![0, 12, 24, 36];
    video.sync = Some(vec![1, 3]);
    let mut audio = TestTrack::new(opus(), b"soun", 48_000);
    audio.delta = 24_000;
    audio.offsets = vec![4, 8, 16, 20, 28, 32, 40, 44];

    let mut demuxer = open(file(&[video, audio]));
    let landed = demuxer
        .seek(
            TrackId::new(1),
            SeekTo::Time(std::time::Duration::from_millis(3_500)),
            SeekMode::Precise,
        )
        .expect("seek succeeds");
    assert_eq!(landed, 1_200);
    assert_eq!(
        drain(&mut demuxer),
        [
            (1, 24, true),
            (2, 28, true),
            (2, 32, true),
            (1, 36, false),
            (2, 40, true),
            (2, 44, true),
        ]
    );
}

#[test]
fn a_seek_passes_over_sync_samples_that_decoding_cannot_start_on() {
    let avc1 = Avc1 {
        visual: visual(),
        avcc: Avcc {
            configuration_version: 1,
            length_size: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    // An IDR slice, or another one, behind a length of one byte.
    let open_with = |kinds: [u8; 5]| {
        let mut video = TestTrack::new(avc1.clone(), b"vide", 600);
        video.offsets = vec![0, 4, 8, 12, 16];
        // As a muxer marks the start of a gradual refresh too.
        video.sync = Some(vec![1, 3, 4]);
        let mut audio = TestTrack::new(opus(), b"soun", 600);
        audio.offsets = vec![100, 104, 108, 112, 116];
        let mut bytes = file(&[video, audio]);
        for (at, kind) in kinds.into_iter().enumerate() {
            let at = MEDIA_START as usize + 4 * at;
            bytes[at..at + 4].copy_from_slice(&[3, kind, 0x88, at as u8]);
        }
        open(bytes)
    };
    let seek = |demuxer: &mut IsoBmffDemuxer<_>, track, to| {
        demuxer
            .seek(
                TrackId::new(track),
                SeekTo::Timestamp(to),
                SeekMode::Precise,
            )
            .expect("seeks")
    };
    const IDR: u8 = 0x65;
    const OTHER: u8 = 0x61;

    let mut demuxer = open_with([IDR, OTHER, IDR, OTHER, OTHER]);
    let landings = [4, 3, 2, 1, 0].map(|to| seek(&mut demuxer, 1, to));
    assert_eq!(landings, [2, 2, 2, 0, 0]);
    // The picture goes to a point to start on too when another track is asked.
    assert_eq!(seek(&mut demuxer, 2, 3), 3);
    let first = demuxer.next_packet().unwrap().unwrap();
    assert_eq!((first.pts, first.is_keyframe), (Some(2), true));

    // With none at all, the start of the track.
    let mut demuxer = open_with([OTHER; 5]);
    assert_eq!(seek(&mut demuxer, 1, 4), 0);
    assert!(
        drain(&mut demuxer)
            .iter()
            .all(|&(track, _, key)| track == 2 || !key)
    );
}

/// A source that counts what is read from it.
struct Counting {
    inner: Cursor<Vec<u8>>,
    /// Calls that returned data, and the bytes they returned.
    read: Arc<Mutex<(u64, u64)>>,
}

impl std::io::Read for Counting {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let count = self.inner.read(out)?;
        let mut read = self.read.lock().unwrap();
        *read = (read.0 + 1, read.1 + count as u64);
        Ok(count)
    }
}

impl std::io::Seek for Counting {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

/// A few bytes of table can place any number of samples on the same bytes, and mark all of
/// them. A seek reads no more than the file holds, or 4096 samples, for all tracks together.
#[test]
fn a_seek_among_overlapping_samples_reads_a_bounded_amount() {
    // The size of every sample, how many there are, and the sample that is an IDR picture.
    let landing = |size: u32, count: u32, tracks: usize, idr: Option<u32>| {
        let avc1 = Avc1 {
            visual: visual(),
            avcc: Avcc {
                configuration_version: 1,
                length_size: 4,
                ..Default::default()
            },
            ..Default::default()
        };
        // All at the same place, but for the IDR picture.
        let place = |at| if Some(at) == idr { size } else { 0 };
        let mut video = TestTrack::new(avc1, b"vide", 600);
        video.offsets = (0..count).map(place).collect();
        let traks = (1..=tracks as u32).map(|id| {
            let mut trak = video.trak(id);
            // One size for all would hold them to the length of the file.
            let sizes = vec![size; count as usize];
            trak.mdia.minf.stbl.stsz.samples = StszSamples::Different { sizes };
            // The media follows the `moov` here.
            let offsets = trak.mdia.minf.stbl.stco.as_mut().expect("is some");
            for offset in &mut offsets.entries {
                *offset -= MEDIA_START;
            }
            trak
        });
        let mut moov = Moov {
            mvhd: Mvhd {
                timescale: 1_000,
                ..Default::default()
            },
            trak: traks.collect(),
            ..Default::default()
        };
        let mut head = Vec::new();
        moov.encode(&mut head).expect("moov");
        let media = FTYP_BYTES + head.len() as u32 + 8;
        for trak in &mut moov.trak {
            let offsets = trak.mdia.minf.stbl.stco.as_mut().expect("is some");
            for offset in &mut offsets.entries {
                *offset += media;
            }
        }
        let mut bytes = Vec::new();
        Ftyp {
            major_brand: FourCC::new(b"isom"),
            minor_version: 0,
            compatible_brands: vec![],
        }
        .encode(&mut bytes)
        .expect("ftyp");
        moov.encode(&mut bytes).expect("moov");
        bytes.extend_from_slice(&(8 + 2 * size).to_be_bytes());
        bytes.extend_from_slice(b"mdat");
        assert_eq!(bytes.len(), media as usize);
        for kind in [0x61, 0x65] {
            let mut sample = (size - 4).to_be_bytes().to_vec();
            sample.push(kind);
            sample.resize(size as usize, 0x88);
            bytes.extend(sample);
        }

        let length = bytes.len() as u64;
        let read = Arc::new(Mutex::new((0, 0)));
        let mut demuxer = IsoBmffDemuxer::open(Counting {
            inner: Cursor::new(bytes),
            read: read.clone(),
        })
        .expect("the file opens");
        *read.lock().unwrap() = (0, 0);
        let end = SeekTo::Timestamp(i64::from(count) - 1);
        let landed = demuxer.seek(TrackId::new(1), end, SeekMode::Precise);
        let (calls, total) = *read.lock().unwrap();
        assert!(total <= length, "{total} bytes read of {length}");
        assert!(calls <= 4096, "{calls} samples read");
        let landed = landed.expect("seeks");
        if landed == 0 {
            let first = demuxer.next_packet().expect("reads").expect("a packet");
            assert_eq!(first.pts, Some(0));
        }
        (landed, calls)
    };

    // 20 000 samples on the same 100 KB, which are 2 GB, and then two such tracks.
    for tracks in [1, 2] {
        let (landed, calls) = landing(100_000, 20_000, tracks, None);
        assert_eq!((landed, calls), (0, calls), "{tracks} tracks");
        assert!((1..10).contains(&calls), "{calls} samples read");
    }
    // Many small ones.
    assert_eq!(landing(5, 60_000, 1, None), (0, 4096));
    // A point to start on is found up to the last sample that is read, and not after that.
    assert_eq!(landing(5, 60_000, 1, Some(60_000 - 4096)), (55_904, 4096));
    assert_eq!(landing(5, 60_000, 1, Some(60_000 - 4097)), (0, 4096));
}

#[test]
fn a_codec_without_nal_units_takes_keyframes_from_the_sync_table() {
    let mut video = TestTrack::new(av1(), b"vide", 600);
    video.offsets = vec![0, 4, 8];
    video.sync = Some(vec![1, 3]);
    let flags: Vec<_> = drain(&mut open(file(&[video])))
        .into_iter()
        .map(|(.., key)| key)
        .collect();
    assert_eq!(flags, [true, false, true]);
}

#[test]
fn hevc_takes_keyframes_from_the_bitstream() {
    // Each sample is the length prefix 0x00010203 or the like, so no sample
    // holds a NAL unit, whatever the table says.
    let mut video = TestTrack::new(hevc(1, 0), b"vide", 600);
    video.sync = Some(vec![1]);
    assert_eq!(drain(&mut open(file(&[video]))), [(1, 0, false)]);
}

#[test]
fn the_sample_format_comes_from_the_configuration_record() {
    let format = |codec: Codec| {
        let demuxer = open(file(&[TestTrack::new(codec, b"vide", 600)]));
        let video = demuxer.tracks()[0].as_video().expect("a video track");
        (video.bit_depth.map(|d| d.bits()), video.chroma)
    };
    assert_eq!(
        format(hevc(2, 2).into()),
        (Some(10), Some(ChromaSubsampling::Cs422))
    );
    assert_eq!(
        format(av1().into()),
        (Some(8), Some(ChromaSubsampling::Cs420))
    );
    let vp9 = mp4_atom::Vp09 {
        visual: visual(),
        vpcc: mp4_atom::VpcC {
            bit_depth: 12,
            chroma_subsampling: 3,
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        format(vp9.into()),
        (Some(12), Some(ChromaSubsampling::Cs444))
    );
}

/// `bytes` with the one sample entry of type `from` renamed to `to`.
fn retag(mut bytes: Vec<u8>, from: FourCC, to: &[u8; 4]) -> Vec<u8> {
    let at = bytes
        .windows(4)
        .position(|w| w == from.as_ref())
        .expect("the sample entry is there");
    bytes[at..at + 4].copy_from_slice(to);
    bytes
}

#[test]
fn a_video_track_of_an_unread_codec_is_still_a_video_track() {
    let avc1 = Avc1 {
        visual: visual(),
        avcc: Avcc {
            length_size: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    let read = |kind: &[u8; 4], handler| {
        let mut track = TestTrack::new(avc1.clone(), handler, 600);
        track.delta = 300;
        // The matrix a phone writes for a portrait recording.
        (track.matrix.a, track.matrix.b) = (0, 1 << 16);
        (track.matrix.c, track.matrix.d) = (-1 << 16, 0);
        let bytes = file(&[track]);
        let mut demuxer = open(retag(bytes, Avc1::KIND, kind));
        // Its packets are delivered, with the sync table's keyframe flags.
        let track = demuxer.tracks()[0].clone();
        assert_eq!(drain(&mut demuxer), [(1, 0, true)]);
        track
    };

    for (kind, codec) in [
        (b"apch", VideoCodecId::ProRes),
        (b"apcn", VideoCodecId::ProRes),
        (b"apcs", VideoCodecId::ProRes),
        (b"apco", VideoCodecId::ProRes),
        (b"ap4h", VideoCodecId::ProRes),
        (b"ap4x", VideoCodecId::ProRes),
        // ProRes RAW is another codec.
        (b"aprn", VideoCodecId::Other),
        (b"aprh", VideoCodecId::Other),
        (b"mp4v", VideoCodecId::Other),
        (b"s263", VideoCodecId::Other),
    ] {
        let track = read(kind, b"vide");
        let video = track.as_video().expect("the handler says video");
        assert_eq!(video.codec, codec);
        assert_eq!(video.fourcc, Some(FourCc::new(*kind)));
        assert_eq!(video.rotation, Rotation::Clockwise90);
        assert_eq!(video.duration, Some(Duration::from_millis(500)));
        assert_eq!(
            video.dimensions.map(|d| (d.width(), d.height())),
            Some((64, 48))
        );
        // The sample entry does not state these, or is not read.
        assert_eq!((video.bit_depth, video.chroma), (None, None));
    }
    assert!(matches!(read(b"tmcd", b"tmcd"), Track::Other(_)));

    // An audio sample entry in a video track names no video codec.
    let demuxer = open(file(&[TestTrack::new(opus(), b"vide", 600)]));
    let video = demuxer.tracks()[0].as_video().expect("a video handler");
    assert_eq!((video.codec, video.fourcc), (VideoCodecId::Other, None));
}

/// A ProRes track whose sample entry states `colr`, after a track of another kind.
fn prores(colr: Option<Colr>, sync: Option<Vec<u32>>) -> Vec<u8> {
    let entry = Avc1 {
        visual: Visual {
            width: 72,
            height: 50,
            ..Default::default()
        },
        colr,
        avcc: Avcc {
            length_size: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut track = TestTrack::new(entry, b"vide", 600);
    track.offsets = vec![0, 4, 8, 12];
    track.sync = sync;
    let sound = TestTrack::new(opus(), b"soun", 48_000);
    retag(file(&[sound, track]), Avc1::KIND, b"ap4h")
}

#[test]
fn a_prores_entry_states_the_coded_size_and_the_colour() {
    let nclc = Colr::Nclc {
        colour_primaries: 9,
        transfer_characteristics: 16,
        matrix_coefficients: 9,
    };
    for (colr, expected) in [(Some(nclc), (9, 16, 9)), (None, (2, 2, 2))] {
        let demuxer = open(prores(colr, None));
        let video = demuxer.tracks()[1].as_video().expect("a video track");
        assert_eq!(video.codec, VideoCodecId::ProRes);
        // Not that of the track header.
        let size = video.dimensions.map(|d| (d.width(), d.height()));
        assert_eq!(size, Some((72, 50)));
        let colour = video.color;
        assert_eq!((colour.primaries, colour.transfer, colour.matrix), expected);
        assert!(!colour.full_range);
    }
}

/// Every ProRes frame stands alone, also where the sync table leaves some out.
#[test]
fn every_prores_frame_is_a_keyframe() {
    for sync in [None, Some(vec![1]), Some(vec![])] {
        let mut demuxer = open(prores(None, sync));
        let track = demuxer.tracks()[1].id();
        for target in (0..4).rev() {
            let at = SeekTo::Timestamp(target);
            let landed = demuxer.seek(track, at, SeekMode::Precise).unwrap();
            assert_eq!(landed, target);
            let packets = std::iter::from_fn(|| demuxer.next_packet().unwrap());
            let packets: Vec<_> = packets.filter(|packet| packet.track == track).collect();
            assert_eq!(packets.len() as i64, 4 - target);
            assert!(packets.iter().all(|packet| packet.is_keyframe));
        }
    }
}

#[test]
fn an_empty_edit_delays_only_its_own_track() {
    let edit = |segment_duration, media_time| ElstEntry {
        segment_duration,
        media_time,
        media_rate: 1.into(),
    };
    let video = TestTrack::new(av1(), b"vide", 600);
    let mut audio = TestTrack::new(opus(), b"soun", 48_000);
    audio.offsets = vec![4];
    // Half a second late, in the movie's 1000ths.
    audio.edits = vec![edit(500, None), edit(1_000, Some(0))];

    let mut demuxer = open(file(&[video, audio]));
    let mut pts = || demuxer.next_packet().expect("reads").and_then(|p| p.pts);
    assert_eq!((pts(), pts()), (Some(0), Some(24_000)));
}

#[test]
fn a_seek_on_an_unknown_track_is_an_error() {
    let mut demuxer = open(file(&[TestTrack::new(av1(), b"vide", 600)]));
    let err = demuxer
        .seek(TrackId::new(9), SeekTo::Timestamp(0), SeekMode::Precise)
        .expect_err("there is no track 9");
    assert!(matches!(err, VideoError::NoSuchTrack { .. }), "{err}");
}

#[test]
fn many_tracks_claiming_the_whole_file_share_one_budget() {
    // Each track claims four billion one-byte samples in one chunk. The packet
    // count is what the index holds, so it bounds the memory too.
    let mut bytes = file(
        &(0..50)
            .map(|_| TestTrack::new(av1(), b"vide", 600))
            .collect::<Vec<_>>(),
    );
    for at in 0..bytes.len() - 20 {
        match &bytes[at..at + 4] {
            // Version and flags, sample size, sample count.
            b"stsz" => bytes[at + 8..at + 16].copy_from_slice(&[0, 0, 0, 1, 255, 255, 255, 255]),
            // Version and flags, entry count, first chunk, samples per chunk.
            b"stsc" => bytes[at + 16..at + 20].copy_from_slice(&[255; 4]),
            _ => {}
        }
    }
    let length = bytes.len();
    let packets = drain(&mut open(bytes)).len();
    assert!(packets > 1_000, "{packets}");
    assert!(packets <= length, "{packets} samples in {length} bytes");
}

/// A sample that depends on no other, and one that depends on others.
const SYNC: u32 = 0x0200_0000;
const NON_SYNC: u32 = 0x0101_0000;

/// Track defaults of one size and duration, with every sample a sync sample.
fn trex(track_id: u32, duration: u32, size: u32) -> Trex {
    Trex {
        track_id,
        default_sample_description_index: 1,
        default_sample_duration: duration,
        default_sample_size: size,
        default_sample_flags: SYNC,
    }
}

fn mvex(trex: Vec<Trex>) -> Option<Mvex> {
    Some(Mvex { mehd: None, trex })
}

/// A track with nothing in its sample tables.
fn empty_track(codec: impl Into<Codec>, handler: &'static [u8; 4], timescale: u32) -> TestTrack {
    let mut track = TestTrack::new(codec, handler, timescale);
    track.offsets = vec![];
    track
}

/// A track fragment whose data offsets count from the `moof`.
fn traf(track_id: u32, time: Option<u64>, runs: Vec<Trun>) -> Traf {
    Traf {
        tfhd: Tfhd {
            track_id,
            default_base_is_moof: true,
            ..Default::default()
        },
        tfdt: time.map(|base_media_decode_time| Tfdt {
            base_media_decode_time,
        }),
        trun: runs,
        ..Default::default()
    }
}

/// `count` samples that take every value from the defaults.
fn run(data_offset: Option<i32>, count: usize) -> Trun {
    Trun {
        data_offset,
        entries: vec![TrunEntry::default(); count],
    }
}

/// Append a fragment. `trafs` is given the offset of `media` from the `moof`.
fn push_fragment(out: &mut Vec<u8>, trafs: impl Fn(i32) -> Vec<Traf>, media: &[u8]) {
    let encode = |media_offset| {
        let mut moof = Vec::new();
        Moof {
            traf: trafs(media_offset),
            ..Default::default()
        }
        .encode(&mut moof)
        .expect("moof");
        moof
    };
    let length = encode(0).len();
    out.extend(encode(length as i32 + 8));
    out.extend_from_slice(&(8 + media.len() as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    out.extend_from_slice(media);
}

/// The track, bytes, presentation and decode times, duration, and keyframe flag
/// of a packet.
type Read = (u32, Vec<u8>, i64, i64, u64, bool);

fn packets(demuxer: &mut IsoBmffDemuxer<Cursor<Vec<u8>>>) -> Vec<Read> {
    std::iter::from_fn(|| demuxer.next_packet().expect("packets read"))
        .map(|p| {
            (
                p.track.get(),
                p.data,
                p.pts.expect("a pts"),
                p.dts.expect("a dts"),
                p.duration.expect("a duration"),
                p.is_keyframe,
            )
        })
        .collect()
}

/// The first byte and decode time of every packet.
fn times(bytes: Vec<u8>) -> Vec<(u8, i64)> {
    packets(&mut open(bytes))
        .into_iter()
        .map(|(_, data, _, dts, ..)| (data[0], dts))
        .collect()
}

#[test]
fn fragments_continue_the_sample_tables() {
    // Two video samples in the tables, then two fragments of both tracks.
    let mut video = TestTrack::new(av1(), b"vide", 600);
    video.delta = 100;
    video.offsets = vec![0, 4];
    let audio = empty_track(opus(), b"soun", 48_000);
    let mut bytes = movie(
        &[video, audio],
        mvex(vec![trex(2, 960, 3), trex(1, 100, 2)]),
    );

    // Everything from the track defaults, but for the first sample's flags.
    push_fragment(
        &mut bytes,
        |media| {
            let mut video = traf(1, Some(200), vec![run(Some(media), 2)]);
            video.tfhd.default_sample_flags = Some(NON_SYNC);
            video.trun[0].entries[0].flags = Some(SYNC);
            vec![video, traf(2, Some(0), vec![run(Some(media + 4), 2)])]
        },
        &[10, 10, 11, 11, 20, 20, 20, 21, 21, 21],
    );
    // The fragment overrides the size, and the samples state everything else.
    push_fragment(
        &mut bytes,
        |media| {
            let entry = |duration, flags, cts| TrunEntry {
                duration: Some(duration),
                size: None,
                flags: Some(flags),
                cts: Some(cts),
            };
            let entries = vec![
                entry(50, NON_SYNC, 150),
                // Only the dependency says that this is no sync sample.
                entry(150, 0x0100_0000, -50),
                entry(100, SYNC, 0),
            ];
            let mut video = traf(
                1,
                Some(400),
                vec![Trun {
                    data_offset: Some(media),
                    entries,
                }],
            );
            video.tfhd.default_sample_size = Some(1);
            vec![video]
        },
        &[12, 13, 14],
    );

    let mut demuxer = open(bytes);
    let video = demuxer.tracks()[0].as_video().expect("a video track");
    assert_eq!(video.frame_count, Some(7));
    assert_eq!(video.duration, Some(Duration::from_secs_f64(700.0 / 600.0)));
    let Track::Audio(audio) = &demuxer.tracks()[1] else {
        panic!("an audio track");
    };
    assert_eq!(audio.duration, Some(Duration::from_millis(40)));
    // No total is stated, so the movie lasts as long as its longest track.
    assert_eq!(demuxer.metadata().container.duration, video.duration);

    assert_eq!(
        packets(&mut demuxer),
        [
            (1, vec![0, 1, 2, 3], 0, 0, 100, true),
            (1, vec![4, 5, 6, 7], 100, 100, 100, true),
            (1, vec![10; 2], 200, 200, 100, true),
            (1, vec![11; 2], 300, 300, 100, false),
            (2, vec![20; 3], 0, 0, 960, true),
            (2, vec![21; 3], 960, 960, 960, true),
            (1, vec![12], 550, 400, 50, false),
            (1, vec![13], 400, 450, 150, false),
            (1, vec![14], 600, 600, 100, true),
        ]
    );

    // A seek reaches into the fragments, and moves both tracks.
    let landed = demuxer
        .seek(TrackId::new(1), SeekTo::Timestamp(599), SeekMode::Precise)
        .expect("seeks");
    assert_eq!(landed, 200);
    assert_eq!(demuxer.next_packet().unwrap().unwrap().data, [10; 2]);
}

#[test]
fn a_run_without_an_offset_follows_the_data_before_it() {
    let track = || empty_track(av1(), b"vide", 600);
    let mut bytes = movie(
        &[track(), track()],
        mvex(vec![trex(1, 1, 1), trex(2, 1, 1), trex(9, 1, 1)]),
    );
    let older = |id, runs| {
        let mut traf = traf(id, Some(0), runs);
        traf.tfhd.default_base_is_moof = false;
        traf
    };
    push_fragment(
        &mut bytes,
        |media| {
            // The movie does not list track 9, whose one sample is skipped.
            let mut unlisted = older(9, vec![run(None, 1)]);
            unlisted.tfhd.default_sample_size = Some(2);
            vec![
                older(1, vec![run(Some(media), 1), run(None, 1)]),
                unlisted,
                older(2, vec![run(None, 1), run(Some(1), 1)]),
            ]
        },
        &[1, 2, 3, 4, 5, 6],
    );
    // An offset from the start of the file, into the first mdat.
    push_fragment(
        &mut bytes,
        |_| {
            let mut traf = traf(1, Some(7), vec![run(Some(2), 1)]);
            traf.tfhd.base_data_offset = Some(u64::from(MEDIA_START) + 100);
            vec![traf]
        },
        &[],
    );

    let mut read: Vec<_> = packets(&mut open(bytes))
        .into_iter()
        .map(|(track, data, ..)| (track, data[0]))
        .collect();
    read.sort_unstable();
    assert_eq!(read, [(1, 1), (1, 2), (1, 102), (2, 5), (2, 6)]);
}

#[test]
fn a_track_fragment_without_a_stated_size_does_not_misplace_the_next() {
    let read = |defaults, skipped: Traf| {
        let mut bytes = movie(&[empty_track(av1(), b"vide", 600)], mvex(defaults));
        push_fragment(
            &mut bytes,
            |media| {
                let mut first = skipped.clone();
                first.trun = vec![run(Some(media), 2)];
                let mut follower = traf(1, Some(0), vec![run(None, 1)]);
                follower.tfhd.default_base_is_moof = false;
                follower.tfhd.default_sample_size = Some(1);
                // Its own offset places this one, whatever came before.
                let mut placed = traf(1, Some(5), vec![run(Some(media + 7), 1)]);
                placed.tfhd.default_sample_size = Some(1);
                vec![first, follower, placed]
            },
            &[1, 2, 3, 4, 5, 6, 7, 8],
        );
        times(bytes)
    };

    // The movie does not list track 9, but states its sample size.
    let unlisted = traf(9, Some(0), vec![]);
    assert_eq!(
        read(vec![trex(1, 1, 1), trex(9, 1, 3)], unlisted.clone()),
        [(7, 0), (8, 5)]
    );
    // Nothing states the size, so where the next data starts is not known.
    assert_eq!(read(vec![trex(1, 1, 1)], unlisted), [(8, 5)]);
    // A track the movie does list is no different.
    assert_eq!(read(vec![], traf(1, Some(0), vec![])), [(8, 5)]);
}

#[test]
fn fragments_are_found_wherever_the_ftyp_is() {
    let mut bytes = movie(
        &[empty_track(av1(), b"vide", 600)],
        mvex(vec![trex(1, 10, 1)]),
    );
    let one = |media| vec![traf(1, None, vec![run(Some(media), 1)])];
    push_fragment(&mut bytes, one, &[1]);
    push_fragment(&mut bytes, one, &[2]);

    // Without a `ftyp` before the `moov`, the search for one passes the
    // fragments first.
    let ftyp: Vec<u8> = bytes.drain(..FTYP_BYTES as usize).collect();
    assert_eq!(times(bytes.clone()), [(1, 0), (2, 10)]);
    bytes.extend(ftyp);
    assert_eq!(times(bytes), [(1, 0), (2, 10)]);
}

#[test]
fn fragment_times_come_from_the_fragment_or_continue_the_last_one() {
    let mut track = empty_track(av1(), b"vide", 600);
    // Presentation starts 100 ticks into the media.
    track.edits = vec![ElstEntry {
        segment_duration: 0,
        media_time: Some(100),
        media_rate: 1.into(),
    }];
    let mut bytes = movie(&[track], mvex(vec![trex(1, 10, 1)]));
    let one = |time| move |media| vec![traf(1, time, vec![run(Some(media), 1)])];
    push_fragment(&mut bytes, one(None), &[1]);
    push_fragment(&mut bytes, one(None), &[2]);
    // A gap, as a recording that lost a fragment has.
    push_fragment(&mut bytes, one(Some(5_000)), &[3]);
    push_fragment(&mut bytes, one(None), &[4]);
    // A fragment without samples, which stands for 700 ticks.
    push_fragment(
        &mut bytes,
        |_| {
            let mut empty = traf(1, None, vec![]);
            empty.tfhd.duration_is_empty = true;
            empty.tfhd.default_sample_duration = Some(700);
            vec![empty]
        },
        &[],
    );
    push_fragment(&mut bytes, one(None), &[5]);
    // A time no file reaches must not overflow.
    push_fragment(&mut bytes, one(Some(u64::MAX)), &[6]);
    push_fragment(&mut bytes, one(None), &[7]);

    let times = times(bytes);
    assert_eq!(
        times[..5],
        [(1, -100), (2, -90), (3, 4_900), (4, 4_910), (5, 5_620)]
    );
    assert_eq!(times.len(), 7);
}

#[test]
fn a_track_reports_its_average_frame_rate() {
    let rate = |bytes| {
        let demuxer = open(bytes);
        let video = demuxer.tracks()[0].as_video().expect("a video track");
        video.frame_rate.map(|r| (r.numerator, r.denominator))
    };

    // Three frames in the sample tables. The edit list delays them and changes no rate.
    let track = |timescale| {
        let mut track = TestTrack::new(av1(), b"vide", timescale);
        track.delta = 1_001;
        track.offsets = vec![0, 4, 8];
        track.edits = vec![
            ElstEntry {
                segment_duration: 500,
                media_time: None,
                media_rate: 1.into(),
            },
            ElstEntry {
                segment_duration: 1_000,
                media_time: Some(1_001),
                media_rate: 1.into(),
            },
        ];
        track
    };
    assert_eq!(rate(file(&[track(30_000)])), Some((30_000, 1_001)));
    // The timestamps of such a track count seconds, and so does its rate.
    assert_eq!(rate(file(&[track(0)])), Some((1, 1_001)));
    assert_eq!(rate(file(&[empty_track(av1(), b"vide", 600)])), None);

    // Fragments carry on from the tables. The gap before the second one is no frame, and
    // the last frame is held for longer.
    let mut bytes = movie(&[track(30_000)], mvex(vec![trex(1, 1_001, 1)]));
    let two = |time| move |media| vec![traf(1, Some(time), vec![run(Some(media), 2)])];
    push_fragment(&mut bytes, two(3_003), &[1, 2]);
    push_fragment(
        &mut bytes,
        |media| {
            let mut traf = two(900_000)(media);
            traf[0].trun[0].entries[0].duration = Some(1_001);
            traf[0].trun[0].entries[1].duration = Some(90_000);
            traf
        },
        &[3, 4],
    );
    assert_eq!(rate(bytes.clone()), Some((30_000, 1_001)));

    // Now that frame is not the last, so the rate varies: 8 frames over 97 007 ticks.
    push_fragment(&mut bytes, two(990_000), &[5, 6]);
    let ticks = 7 * 1_001 + 90_000;
    assert_eq!(ticks, 97_007);
    assert_eq!(rate(bytes), Some((8 * 30_000, ticks)));
}

#[test]
fn a_fragmented_file_cut_short_keeps_what_is_complete() {
    let mut whole = movie(
        &[empty_track(av1(), b"vide", 600)],
        mvex(vec![trex(1, 10, 4)]),
    );
    let initialization = whole.len();
    let two = |media| vec![traf(1, None, vec![run(Some(media), 2)])];
    push_fragment(&mut whole, two, &[1; 8]);
    let first = whole.len();
    push_fragment(&mut whole, two, &[2; 8]);

    // A sample counts once all four of its bytes are there.
    let expected = |length| match length {
        _ if length < first - 4 => 0,
        _ if length < first => 1,
        _ if length < whole.len() - 4 => 2,
        _ if length < whole.len() => 3,
        _ => 4,
    };
    for length in initialization..=whole.len() {
        let mut demuxer = open(whole[..length].to_vec());
        let video = demuxer.tracks()[0].as_video().expect("a video track");
        let (count, duration) = (video.frame_count, video.duration);
        let read = packets(&mut demuxer).len() as u64;
        assert_eq!(read, expected(length), "{length} bytes");
        assert_eq!(count, Some(read));
        assert_eq!(
            duration,
            Some(Duration::from_secs_f64(read as f64 * 10.0 / 600.0))
        );
    }
}

#[test]
fn a_stated_fragment_duration_is_the_duration_of_the_movie() {
    let mut mvex = mvex(vec![trex(1, 10, 1)]);
    mvex.as_mut().expect("is some").mehd = Some(Mehd {
        fragment_duration: 2_500,
    });
    let bytes = movie(&[empty_track(av1(), b"vide", 600)], mvex);
    assert_eq!(
        open(bytes).metadata().container.duration,
        Some(Duration::from_millis(2_500))
    );
}

#[test]
fn a_track_fragment_that_cannot_be_read_does_not_misplace_the_others() {
    let mut bytes = movie(
        &[
            empty_track(av1(), b"vide", 600),
            empty_track(av1(), b"vide", 600),
        ],
        mvex(vec![trex(1, 1, 1), trex(2, 1, 1)]),
    );
    let start = bytes.len();
    push_fragment(
        &mut bytes,
        |media| {
            let mut follower = traf(1, Some(50), vec![run(None, 1)]);
            follower.tfhd.default_base_is_moof = false;
            vec![
                traf(2, Some(0), vec![run(Some(media), 1)]),
                // Where its data starts depends on the one before it.
                follower,
                traf(1, Some(60), vec![run(Some(media + 2), 1)]),
                // Before the start of the file.
                traf(1, Some(70), vec![run(Some(i32::MIN), 1)]),
            ]
        },
        &[1, 2, 3],
    );
    // A version of the first `tfhd` that does not exist.
    let tfhd = bytes[start..]
        .windows(4)
        .position(|w| w == b"tfhd")
        .expect("there is a tfhd");
    bytes[start + tfhd + 4] = 9;
    assert_eq!(times(bytes), [(3, 60)]);
}

/// A `moof` for track 1 with the given `trun` bodies, as they are.
fn push_raw_runs(out: &mut Vec<u8>, runs: &[Vec<u8>]) {
    let atom = |kind: &[u8; 4], body: &[u8]| {
        let mut atom = (8 + body.len() as u32).to_be_bytes().to_vec();
        atom.extend_from_slice(kind);
        atom.extend_from_slice(body);
        atom
    };
    let mut traf = Vec::new();
    Tfhd {
        track_id: 1,
        default_base_is_moof: true,
        ..Default::default()
    }
    .encode(&mut traf)
    .expect("tfhd");
    for run in runs {
        traf.extend(atom(b"trun", run));
    }
    out.extend(atom(b"moof", &atom(b"traf", &traf)));
}

/// The body of a `trun` with the given flags and numbers.
fn raw_run(numbers: &[u32]) -> Vec<u8> {
    numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
}

#[test]
fn uncompressed_audio_in_a_fragment_is_grouped() {
    // One run of 10 000 stereo 16-bit frames, which states no value per sample.
    let mut bytes = movie(
        &[empty_track(sowt(), b"soun", 48_000)],
        mvex(vec![trex(1, 1, 4)]),
    );
    let moof = 8 + 8 + 16 + 8 + 12;
    push_raw_runs(&mut bytes, &[raw_run(&[0x1, 10_000, moof + 8])]);
    bytes.extend_from_slice(&(8 + 40_000u32).to_be_bytes());
    bytes.extend_from_slice(b"mdat");
    let media: Vec<u8> = (0..40_000u32).map(|i| (i / 7) as u8).collect();
    bytes.extend_from_slice(&media);

    let read = packets(&mut open(bytes));
    let shape: Vec<_> = read.iter().map(|p| (p.1.len(), p.2, p.4)).collect();
    assert_eq!(
        shape,
        [
            (16_384, 0, 4_096),
            (16_384, 4_096, 4_096),
            (7_232, 8_192, 1_808)
        ]
    );
    assert_eq!(
        read.into_iter().flat_map(|p| p.1).collect::<Vec<_>>(),
        media
    );
}

#[test]
fn a_run_that_claims_more_than_the_file_holds_is_bounded() {
    let small = |size| {
        movie(
            &[empty_track(av1(), b"vide", 600)],
            mvex(vec![trex(1, 1, size)]),
        )
    };
    // Four billion samples from the start of the `moof`, in each of many runs.
    let greedy = raw_run(&[0x1, u32::MAX, 0]);
    for size in [0, 1] {
        let mut bytes = small(size);
        push_raw_runs(&mut bytes, &vec![greedy.clone(); 50]);
        let length = bytes.len() as u64;
        let demuxer = open(bytes);
        let video = demuxer.tracks()[0].as_video().expect("a video track");
        let count = video.frame_count.expect("a count");
        assert!(count > 0 && count <= length, "{count} of {length}");
    }

    // A table that ends before the samples it claims keeps the ones it has.
    let mut bytes = small(1);
    push_raw_runs(&mut bytes, &[raw_run(&[0x101, 3, 0, 5, 6])]);
    assert_eq!(packets(&mut open(bytes)).len(), 2);
}

/// An atom of type `kind` around `parts`.
fn atom(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
    let body = parts.concat();
    let size = u32::try_from(body.len() + 8).expect("a small atom");
    [&size.to_be_bytes()[..], kind, &body].concat()
}

const CREATION_DATE: &str = "com.apple.quicktime.creationdate";

/// The `hdlr`, `keys`, and `ilst` atoms that give each key its value, as text.
fn key_atoms(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut keys = [0u32.to_be_bytes(), (pairs.len() as u32).to_be_bytes()].concat();
    let mut items = Vec::new();
    for ((key, value), number) in pairs.iter().zip(1u32..) {
        keys.extend(atom(b"mdta", &[key.as_bytes()]));
        // UTF-8, in any locale.
        let data = atom(b"data", &[&[0, 0, 0, 1, 0, 0, 0, 0], value.as_bytes()]);
        items.extend(atom(&number.to_be_bytes(), &[&data]));
    }
    [
        atom(b"hdlr", &[&[0; 8], b"mdta", &[0; 13]]),
        atom(b"keys", &[&keys]),
        atom(b"ilst", &[&items]),
    ]
    .concat()
}

/// A `meta` atom as QuickTime has it, without a version.
fn quicktime_meta(pairs: &[(&str, &str)]) -> Vec<u8> {
    atom(b"meta", &[&key_atoms(pairs)])
}

/// A `meta` atom as MP4 has it, with a version and flags.
fn mp4_meta(pairs: &[(&str, &str)]) -> Vec<u8> {
    atom(b"meta", &[&[0; 4], &key_atoms(pairs)])
}

/// A file whose `moov` ends with `in_moov`, and whose only `trak` ends with `in_trak`.
fn file_with(in_moov: &[u8], in_trak: &[u8]) -> Vec<u8> {
    let mut bytes = file(&[TestTrack::new(av1(), b"vide", 600)]);
    // The `trak` is the last atom of the `moov`, and that is the last one of the file.
    for (kind, extra) in [
        (b"trak", in_trak.len()),
        (b"moov", in_trak.len() + in_moov.len()),
    ] {
        let at = bytes.windows(4).position(|w| w == kind).expect("is there") - 4;
        let size = u32::try_from(bytes.len() - at + extra).expect("a small atom");
        bytes[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
    bytes.extend(in_trak);
    bytes.extend(in_moov);
    bytes
}

/// The local creation time and its offset, of a file that has to open with its track.
fn recorded(bytes: Vec<u8>) -> Option<(String, Option<String>)> {
    let demuxer = open(bytes);
    assert_eq!(demuxer.tracks().len(), 1);
    let date = &demuxer.metadata().common.datetime;
    Some((date.datetime_original.clone()?, date.offset_time.clone()))
}

fn date(date_time: &str, offset: &str) -> Option<(String, Option<String>)> {
    Some((date_time.to_owned(), Some(offset.to_owned())))
}

#[test]
fn the_local_creation_time_is_read_with_its_offset() {
    let pairs = [
        ("com.apple.quicktime.make", "Apple"),
        (CREATION_DATE, "2023-07-14T21:03:11+0200"),
        ("com.apple.quicktime.model", "2001-01-01T00:00:00Z"),
    ];
    let expected = date("2023:07:14 21:03:11", "+02:00");
    for meta in [quicktime_meta(&pairs), mp4_meta(&pairs)] {
        assert_eq!(recorded(file_with(&meta, b"")), expected);
        // FFmpeg puts it into the user data, which can end with four zero bytes.
        let udta = atom(b"udta", &[&meta, &[0; 4]]);
        assert_eq!(recorded(file_with(&udta, b"")), expected);
    }

    // It is apart from the time in the movie header.
    let demuxer = open(file_with(&mp4_meta(&pairs), b""));
    let container = &demuxer.metadata().container;
    assert!(!container.creation_time.as_ref().unwrap().contains("2023"));

    let no_offset = mp4_meta(&[(CREATION_DATE, "2023-07-14T21:03:11")]);
    assert_eq!(
        recorded(file_with(&no_offset, b"")),
        Some(("2023:07:14 21:03:11".to_owned(), None))
    );
}

const CONTENT_IDENTIFIER: &str = "com.apple.quicktime.content.identifier";

/// Made up.
const IDENTIFIER: &str = "01234567-89AB-4CDE-8F01-23456789ABCD";

/// The Live Photo identifier of a file that has to open with its track.
fn identifier(bytes: Vec<u8>) -> Option<String> {
    let demuxer = open(bytes);
    assert_eq!(demuxer.tracks().len(), 1);
    demuxer.metadata().common.content_identifier.clone()
}

#[test]
fn the_live_photo_identifier_is_read_beside_the_creation_time() {
    let pairs = [
        (CREATION_DATE, "2023-07-14T21:03:11+0200"),
        (CONTENT_IDENTIFIER, IDENTIFIER),
    ];
    for meta in [quicktime_meta(&pairs), mp4_meta(&pairs)] {
        for in_moov in [meta.clone(), atom(b"udta", &[&meta])] {
            let bytes = file_with(&in_moov, b"");
            assert_eq!(identifier(bytes.clone()).as_deref(), Some(IDENTIFIER));
            assert_eq!(recorded(bytes), date("2023:07:14 21:03:11", "+02:00"));
        }
        // What a track says is about the track.
        assert_eq!(identifier(file_with(b"", &meta)), None);
    }
}

#[test]
fn a_live_photo_identifier_that_is_not_valid_is_no_value_and_no_error() {
    let meta = |value: &str| quicktime_meta(&[(CONTENT_IDENTIFIER, value)]);
    let whole = meta(IDENTIFIER);
    let value_at = whole.len() - IDENTIFIER.len();
    let patched = |at: usize, byte: u8| {
        let mut meta = whole.clone();
        meta[at] = byte;
        meta
    };

    let mut damaged = vec![
        quicktime_meta(&[("com.apple.quicktime.model", IDENTIFIER)]),
        meta(""),
        meta(" "),
        meta(&"x".repeat(129)),
        // Not UTF-8, and a value of another type.
        patched(value_at, 0xff),
        patched(value_at - 5, 2),
    ];
    // Cut short anywhere, with a correct size for the `meta` atom.
    for len in 8..whole.len() {
        damaged.push(atom(b"meta", &[&whole[8..len]]));
    }
    for damaged in &damaged {
        assert_eq!(identifier(file_with(damaged, b"")), None, "{damaged:x?}");
        // A valid one after it counts.
        let both = [&damaged[..], &whole].concat();
        assert_eq!(
            identifier(file_with(&both, b"")).as_deref(),
            Some(IDENTIFIER)
        );
    }
}

#[test]
fn every_entry_of_a_repeated_key_is_tried_in_the_order_of_the_table() {
    const OTHER: &str = "FEDCBA98-7654-4321-8FED-CBA987654321";
    let first = (
        Some(IDENTIFIER.to_owned()),
        date("2023:07:14 21:03:11", "+00:00"),
    );
    let second = (
        Some(OTHER.to_owned()),
        date("2024:07:14 21:03:11", "+00:00"),
    );
    // Each key three times. Its items, in this order, hold no valid value, the first, and the
    // second, and have the numbers of the entries that `places` names. There is no fourth one.
    let read = |places: [u32; 3]| {
        let mut meta = quicktime_meta(&[
            (CONTENT_IDENTIFIER, ""),
            (CREATION_DATE, "0000-00-00T00:00:00Z"),
            (CONTENT_IDENTIFIER, IDENTIFIER),
            (CREATION_DATE, "2023-07-14T21:03:11Z"),
            (CONTENT_IDENTIFIER, OTHER),
            (CREATION_DATE, "2024-07-14T21:03:11Z"),
        ]);
        let items: Vec<_> = (8..meta.len())
            .filter(|&at| meta[at..].starts_with(b"data"))
            .map(|at| at - 8)
            .collect();
        assert_eq!(items.len(), 6);
        for (items, place) in items.chunks(2).zip(places) {
            for (&at, number) in items.iter().zip(place * 2 - 1..) {
                meta[at..at + 4].copy_from_slice(&number.to_be_bytes());
            }
        }
        let bytes = file_with(&meta, b"");
        (identifier(bytes.clone()), recorded(bytes))
    };

    // An entry with a value that is not valid, or without an item, does not hide the next one.
    assert_eq!(read([1, 2, 3]), first);
    assert_eq!(read([4, 2, 3]), first);
    assert_eq!(read([1, 4, 3]), second);
    // The order of the table goes before that of the items, which is for those of one entry.
    assert_eq!(read([1, 3, 2]), second);
    assert_eq!(read([2, 2, 2]), first);
    assert_eq!(read([4, 4, 4]), (None, None));
}

#[test]
fn a_key_repeated_many_times_is_read_in_one_walk() {
    // A walk over the items for each key would take 10 billion steps.
    let mut pairs = vec![(CONTENT_IDENTIFIER, ""); 100_000];
    assert_eq!(identifier(file_with(&quicktime_meta(&pairs), b"")), None);
    pairs.push((CONTENT_IDENTIFIER, IDENTIFIER));
    assert_eq!(
        identifier(file_with(&quicktime_meta(&pairs), b"")).as_deref(),
        Some(IDENTIFIER)
    );
}

/// A source that fails when the bytes in `closed` are read.
struct Guarded {
    inner: Cursor<Vec<u8>>,
    closed: std::ops::Range<u64>,
}

impl std::io::Read for Guarded {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let start = self.inner.position();
        let count = self.inner.read(out)?;
        let end = start + count as u64;
        if start < self.closed.end && self.closed.start < end {
            return Err(std::io::Error::other("the media was read"));
        }
        Ok(count)
    }
}

impl std::io::Seek for Guarded {
    fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
        self.inner.seek(to)
    }
}

#[test]
fn the_local_creation_time_is_read_on_both_sides_of_the_media_without_reading_it() {
    let meta = quicktime_meta(&[(CREATION_DATE, "2023-07-14T21:03:11Z")]);
    let after = file_with(&meta, b"");
    let (ftyp, rest) = after.split_at(FTYP_BYTES as usize);
    let (mdat, moov) = rest.split_at(8 + 256);
    let before = [ftyp, moov, mdat].concat();

    for (bytes, media) in [
        (after.clone(), u64::from(MEDIA_START)),
        (before, after.len() as u64 - 256),
    ] {
        let source = Guarded {
            inner: Cursor::new(bytes),
            closed: media..media + 256,
        };
        let mut demuxer = IsoBmffDemuxer::open(source).expect("the file opens");
        let date = &demuxer.metadata().common.datetime;
        assert_eq!(
            date.datetime_original.as_deref(),
            Some("2023:07:14 21:03:11")
        );
        assert_eq!(date.offset_time.as_deref(), Some("+00:00"));
        // The guard does work.
        if media == u64::from(MEDIA_START) {
            assert!(demuxer.next_packet().is_err());
        }
    }
}

#[test]
fn the_first_valid_creation_time_of_the_movie_counts() {
    let meta = |value| mp4_meta(&[(CREATION_DATE, value)]);
    let (first, second) = (meta("2023-07-14T21:03:11Z"), meta("2024-07-14T21:03:11Z"));
    let (y2023, y2024) = (
        date("2023:07:14 21:03:11", "+00:00"),
        date("2024:07:14 21:03:11", "+00:00"),
    );
    let read = |atoms: &[&[u8]]| recorded(file_with(&atoms.concat(), b""));

    assert_eq!(read(&[&first, &second]), y2023);
    assert_eq!(read(&[&meta("0000-00-00T00:00:00Z"), &second]), y2024);
    assert_eq!(read(&[&mp4_meta(&[("title", "x")]), &second]), y2024);
    // `moov/meta` goes before the user data, whatever their order.
    assert_eq!(read(&[&atom(b"udta", &[&second]), &first]), y2023);

    // What a track says is about the track. It may say it more than once.
    let twice = [&first[..], &first, &atom(b"udta", &[&first])].concat();
    assert_eq!(recorded(file_with(b"", &twice)), None);
    assert_eq!(recorded(file_with(&second, &twice)), y2024);
}

#[test]
fn metadata_that_cannot_be_read_is_no_value_and_no_error() {
    let value = "2023-07-14T21:03:11+0200";
    let whole = quicktime_meta(&[(CREATION_DATE, value)]);
    let find = |what: &[u8]| {
        let at = whole.windows(what.len()).position(|w| w == what);
        at.expect("is there")
    };
    let patched = |at: usize, bytes: &[u8]| {
        let mut meta = whole.clone();
        meta[at..at + bytes.len()].copy_from_slice(bytes);
        meta
    };

    let mut damaged = vec![
        atom(b"meta", &[]),
        atom(b"meta", &[&[0; 4]]),
        atom(b"meta", &[&[0xff; 64]]),
        // Another type of value than UTF-8 text, and another namespace.
        patched(find(b"data") + 4, &2u32.to_be_bytes()),
        patched(find(CREATION_DATE.as_bytes()) - 4, b"udta"),
        // An item without a key, and text that is no text.
        patched(find(b"data") - 8, &2u32.to_be_bytes()),
        patched(find(value.as_bytes()), &[0xff]),
        // No key, by the count.
        patched(find(b"keys") + 8, &0u32.to_be_bytes()),
        // Plain user data, as QuickTime has it: text after its length and language.
        atom(
            b"udta",
            &[&atom(b"\xa9day", &[&[0, 24, 0, 0], value.as_bytes()])],
        ),
    ];
    // Sizes that are too small, or run past the end: of a key, of the lists, and of the value.
    let sizes = [
        find(CREATION_DATE.as_bytes()) - 8,
        find(b"keys") - 4,
        find(b"ilst") - 4,
        find(b"data") - 4,
    ];
    for at in sizes {
        for size in [2, 7, 12, 0x7fff_ffff, u32::MAX] {
            damaged.push(patched(at, &size.to_be_bytes()));
        }
    }
    // Cut short anywhere, with a correct size for the `meta` atom.
    for len in 8..whole.len() {
        damaged.push(atom(b"meta", &[&whole[8..len]]));
    }

    for meta in &damaged {
        assert_eq!(recorded(file_with(meta, b"")), None, "{meta:x?}");
        assert_eq!(recorded(file_with(b"", meta)), None, "{meta:x?}");
        let udta = atom(b"udta", &[meta]);
        assert_eq!(recorded(file_with(&udta, &udta)), None, "{meta:x?}");
    }

    // A count of keys that is too high does no harm.
    let count = patched(find(b"keys") + 8, &u32::MAX.to_be_bytes());
    assert_eq!(
        recorded(file_with(&count, b"")),
        date("2023:07:14 21:03:11", "+02:00")
    );
}

/// A `clap` atom with the eight numbers of its four fractions.
fn clap(numbers: [i32; 8]) -> Vec<u8> {
    atom(b"clap", &[&numbers.map(i32::to_be_bytes).concat()])
}

/// A file with one track in portrait, whose sample entry of type `kind` states `size` and ends
/// with `atoms`. The track header states the size [`VISUAL`].
fn file_with_entry(kind: &[u8; 4], size: (u16, u16), atoms: &[u8]) -> Vec<u8> {
    let entry = Avc1 {
        visual: Visual {
            width: size.0,
            height: size.1,
            ..Default::default()
        },
        avcc: Avcc {
            configuration_version: 1,
            length_size: 4,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut track = TestTrack::new(entry, b"vide", 600);
    (track.matrix.a, track.matrix.b) = (0, 1 << 16);
    (track.matrix.c, track.matrix.d) = (-1 << 16, 0);
    let mut bytes = file(&[track]);

    let mut end = 0;
    for around in [
        b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd", b"avc1",
    ] {
        let at = bytes
            .windows(4)
            .position(|w| w == around)
            .expect("is there")
            - 4;
        let old = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        end = at + old as usize;
        let size = old + u32::try_from(atoms.len()).expect("small atoms");
        bytes[at..at + 4].copy_from_slice(&size.to_be_bytes());
    }
    bytes.splice(end..end, atoms.iter().copied());
    retag(bytes, Avc1::KIND, kind)
}

/// The clean aperture of the track, which has to be there with its size and rotation.
fn aperture(kind: &[u8; 4], size: (u16, u16), atoms: &[u8]) -> Option<(u32, u32, u32, u32)> {
    let demuxer = open(file_with_entry(kind, size, atoms));
    let video = demuxer.tracks()[0].as_video().expect("a video track");
    assert_eq!(video.rotation, Rotation::Clockwise90);
    let stated = video.dimensions.map(|d| (d.width(), d.height()));
    let expected = match kind {
        b"mp4v" => VISUAL,
        _ => size,
    };
    assert_eq!(stated, Some((expected.0.into(), expected.1.into())));
    let rect = video.clean_aperture?;
    let size = (rect.size.width(), rect.size.height());
    Some((rect.origin.x, rect.origin.y, size.0, size.1))
}

#[test]
fn the_clean_aperture_is_a_part_of_the_picture_before_rotation() {
    // The values of `prores4444_with_transparency.mov` from FFmpeg's test suite.
    let full_hd = clap([1888, 1, 1062, 1, 0, 1, 0, 1]);
    for kind in [b"ap4h", b"avc1"] {
        let found = aperture(kind, (1920, 1080), &full_hd);
        assert_eq!(found, Some((16, 9, 1888, 1062)));
    }

    // Off the middle, after pixels that are not square and an atom that rawshift does not know.
    let small = clap([48, 1, 40, 1, -8, 1, 6, 2]);
    let atoms = [
        atom(b"pasp", &[&[0, 0, 0, 4, 0, 0, 0, 3]]),
        atom(b"abcd", &[b"any"]),
        small,
    ]
    .concat();
    assert_eq!(aperture(b"avc1", VISUAL, &atoms), Some((0, 7, 48, 40)));

    // The whole picture is reported like any other part.
    let whole = clap([64, 1, 48, 1, 0, 1, 0, 1]);
    assert_eq!(aperture(b"avc1", VISUAL, &whole), Some((0, 0, 64, 48)));

    // The size of a track of an unread codec is that of its header. The aperture counts only
    // if it is for a picture of that size, even where it fits into both.
    let middle = clap([48, 1, 40, 1, 0, 1, 0, 1]);
    assert_eq!(aperture(b"mp4v", VISUAL, &middle), Some((8, 4, 48, 40)));
    for size in [(60, 44), (60, VISUAL.1), (VISUAL.0, 44)] {
        assert_eq!(aperture(b"mp4v", size, &middle), None, "{size:?}");
    }
}

/// The formats allow one `clap` atom in a sample entry. FFmpeg takes the last of more.
#[test]
fn the_first_clean_aperture_of_a_sample_entry_counts() {
    let first = clap([48, 1, 40, 1, 0, 1, 0, 1]);
    let second = clap([32, 1, 20, 1, 0, 1, 0, 1]);
    let damaged = clap([0; 8]);
    for kind in [b"avc1", b"ap4h"] {
        let read = |atoms: [&[u8]; 2]| aperture(kind, VISUAL, &atoms.concat());
        assert_eq!(read([&first, &second]), Some((8, 4, 48, 40)));
        assert_eq!(read([&second, &first]), Some((16, 14, 32, 20)));
        // Also where only the second is valid.
        assert_eq!(read([&damaged, &second]), None);
    }
}

#[test]
fn a_clean_aperture_that_is_absent_or_not_valid_changes_nothing() {
    for atoms in [
        vec![],
        // Too short, and less than the header of one.
        atom(b"clap", &[&[0; 31]]),
        clap([48, 1, 40, 1, 0, 1, 0, 1])[..4].to_vec(),
        // Only one axis is right.
        clap([48, 1, 49, 1, 0, 1, 0, 1]),
        clap([65, 1, 40, 1, 0, 1, 0, 1]),
        clap([48, 1, 40, 1, 0, 1, 5, 1]),
        clap([48, 1, 40, 1, 9, 1, 0, 1]),
        clap([48, 1, 40, 1, 0, 1, 0, 0]),
        // Empty.
        clap([0, 1, 40, 1, 0, 1, 0, 1]),
        clap([48, 1, 0, 1, 0, 1, 0, 1]),
        clap([0; 8]),
        clap([-1; 8]),
        clap([i32::MIN; 8]),
        clap([i32::MAX; 8]),
        clap([i32::MAX, 1, i32::MAX, 1, i32::MAX, 1, i32::MIN, 1]),
    ] {
        assert_eq!(aperture(b"avc1", VISUAL, &atoms), None, "{atoms:?}");
        assert_eq!(aperture(b"ap4h", VISUAL, &atoms), None, "{atoms:?}");
    }
    // One that does not fit into the entry. The box layer does not get this entry.
    let cut_off = &clap([48, 1, 40, 1, 0, 1, 0, 1])[..39];
    assert_eq!(aperture(b"ap4h", VISUAL, cut_off), None);
}

/// As with everything else of a track, only the first sample entry counts.
#[test]
fn the_clean_aperture_of_a_later_sample_entry_does_not_count() {
    let apertures = [
        clap([48, 1, 40, 1, 0, 1, 0, 1]),
        clap([32, 1, 20, 1, 0, 1, 0, 1]),
    ];
    for (first, expected) in [(&apertures[0][..], Some((8, 4, 48, 40))), (&[], None)] {
        let mut bytes = file_with_entry(b"avc1", VISUAL, first);
        let stsd = bytes.windows(4).position(|w| w == b"stsd").unwrap() - 4;
        let number = |bytes: &[u8], at: usize| {
            u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
        };
        // A second entry, equal but for its aperture.
        let entry = stsd + 16;
        let end = entry + number(&bytes, entry);
        let body = &bytes[entry + 8..end - first.len()];
        let second = atom(b"avc1", &[body, &apertures[1]]);
        bytes[stsd + 12..stsd + 16].copy_from_slice(&2u32.to_be_bytes());
        for around in [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"] {
            let at = bytes.windows(4).position(|w| w == around).unwrap() - 4;
            let size = (number(&bytes, at) + second.len()) as u32;
            bytes[at..at + 4].copy_from_slice(&size.to_be_bytes());
        }
        bytes.splice(end..end, second);

        let demuxer = open(bytes);
        let video = demuxer.tracks()[0].as_video().expect("a video track");
        let found = video.clean_aperture.map(|rect| {
            let size = (rect.size.width(), rect.size.height());
            (rect.origin.x, rect.origin.y, size.0, size.1)
        });
        assert_eq!(found, expected);
    }
}
