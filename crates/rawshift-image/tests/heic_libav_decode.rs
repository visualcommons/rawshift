//! HEIC pixels decoded by the FFmpeg installed on the system, without a GPU.
//!
//! Every file is built here, around a stream that the `ffmpeg` command line encodes with
//! libx265. The expected pixels come from the planes `ffmpeg` decodes that stream to.
//! `crates/rawshift-libav/tests/ffmpeg_exact.rs` compares the planes themselves.
//!
//! The tests skip without a supported FFmpeg, an `ffmpeg` program, or libx265.
//! `RAWSHIFT_REQUIRE_LIBAV` makes them fail instead, which is how CI runs them.

#![cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]

use std::io::Write;
use std::process::{Command, Stdio};

use gamut_color::{BitDepth, ColorRange, MatrixCoefficients, YcbcrMatrix, bt601_ycbcr_to_rgb};
use gamut_isobmff::{IsoBmffImage, Item, ItemReference, Property, PropertyKind};
use rawshift_image::core::RgbImage;
use rawshift_image::error::RawError;
use rawshift_image::formats::{
    DecodeLimits, DecodeOptions, HeicAuxKind, HeicDecodeConfig, HeicFile, StandardFormat,
    decode_standard_image, decode_standard_image_with, heic_decode_available,
    heic_hw_decode_available,
};

/// Whether to run: `false` skips.
fn available() -> bool {
    let encoder = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("libx265"));
    // With a GPU the pictures might not come from FFmpeg.
    let available = encoder && heic_decode_available() && !heic_hw_decode_available();
    assert!(
        available || std::env::var_os("RAWSHIFT_REQUIRE_LIBAV").is_none(),
        "RAWSHIFT_REQUIRE_LIBAV is set, but FFmpeg cannot be tested here"
    );
    if !available {
        eprintln!("Skipping HEIC decode through FFmpeg: it cannot be tested here");
    }
    available
}

/// Runs `ffmpeg` with `input` on its standard input and returns its standard output.
fn ffmpeg(args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new("ffmpeg")
        .args(["-hide_banner", "-loglevel", "error"])
        .args(args)
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("run ffmpeg");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let input = input.to_vec();
    // From another thread, because ffmpeg writes before it has read everything.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let out = child.wait_with_output().expect("wait for ffmpeg");
    writer.join().expect("feed ffmpeg");
    assert!(out.status.success(), "ffmpeg {args:?} failed");
    out.stdout
}

/// The chroma format and depth of a coded picture.
#[derive(Debug, Clone, Copy)]
struct Kind {
    pix_fmt: &'static str,
    chroma_format_idc: u8,
    bit_depth: u8,
}

const KINDS: [Kind; 5] = [
    Kind {
        pix_fmt: "yuv420p",
        chroma_format_idc: 1,
        bit_depth: 8,
    },
    Kind {
        pix_fmt: "yuv420p10le",
        chroma_format_idc: 1,
        bit_depth: 10,
    },
    Kind {
        pix_fmt: "yuv422p",
        chroma_format_idc: 2,
        bit_depth: 8,
    },
    Kind {
        pix_fmt: "yuv422p10le",
        chroma_format_idc: 2,
        bit_depth: 10,
    },
    Kind {
        pix_fmt: "gray",
        chroma_format_idc: 0,
        bit_depth: 8,
    },
];

/// Coded pictures of `WIDTH` x `HEIGHT` pixels, which is not a whole number of blocks.
const WIDTH: usize = 130;
const HEIGHT: usize = 98;

/// Intra pictures that share their parameter sets, with what `ffmpeg` decodes them to.
struct Coded {
    kind: Kind,
    parameter_sets: Vec<Vec<u8>>,
    /// The slices of each picture.
    pictures: Vec<Vec<Vec<u8>>>,
    /// The raw planes of each picture.
    planes: Vec<Vec<u8>>,
}

fn encode(kind: Kind, count: usize, x265: &str) -> Coded {
    let source = format!("testsrc2=size={WIDTH}x{HEIGHT}:rate=1,noise=alls=20:all_seed=7");
    let params = format!("log-level=error:keyint=1:{x265}");
    #[rustfmt::skip]
    let stream = ffmpeg(&[
        "-f", "lavfi", "-i", &source, "-frames:v", &count.to_string(),
        "-pix_fmt", kind.pix_fmt, "-c:v", "libx265", "-preset", "ultrafast",
        "-x265-params", &params, "-f", "hevc",
    ], &[]);
    #[rustfmt::skip]
    let raw = ffmpeg(&[
        "-f", "hevc", "-i", "pipe:0", "-fps_mode", "passthrough",
        "-pix_fmt", kind.pix_fmt, "-f", "rawvideo",
    ], &stream);
    let planes: Vec<Vec<u8>> = raw
        .chunks_exact(raw.len() / count)
        .map(<[u8]>::to_vec)
        .collect();

    let (mut parameter_sets, mut pictures) = (Vec::new(), Vec::<Vec<Vec<u8>>>::new());
    for nal in nal_units(&stream) {
        match nal[0] >> 1 & 0x3f {
            32..=34 if !parameter_sets.contains(&nal) => parameter_sets.push(nal),
            // The first bit after the header of a slice says that it starts a picture.
            0..=31 if nal[2] & 0x80 != 0 => pictures.push(vec![nal]),
            0..=31 => pictures.last_mut().expect("a first slice").push(nal),
            _ => {}
        }
    }
    assert_eq!((pictures.len(), planes.len()), (count, count));
    Coded {
        kind,
        parameter_sets,
        pictures,
        planes,
    }
}

/// Splits a stream with start codes into its NAL units, start codes left out.
fn nal_units(stream: &[u8]) -> Vec<Vec<u8>> {
    let starts: Vec<usize> = (0..stream.len().saturating_sub(2))
        .filter(|&i| stream[i..i + 3] == [0, 0, 1])
        .collect();
    let ends = starts.iter().skip(1).copied().chain([stream.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| {
            let mut nal = &stream[start + 3..end];
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            nal.to_vec()
        })
        .collect()
}

/// NAL units as a HEIC item stores them, each behind its length.
fn length_prefixed(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter()
        .flat_map(|nal| [&(nal.len() as u32).to_be_bytes()[..], nal].concat())
        .collect()
}

/// An `hvcC` record of `kind` with `parameter_sets`.
fn hvcc(kind: Kind, parameter_sets: &[Vec<u8>]) -> Vec<u8> {
    let mut record = vec![0; 23];
    record[0] = 1;
    record[16] = kind.chroma_format_idc;
    record[17] = kind.bit_depth - 8;
    record[18] = kind.bit_depth - 8;
    record[21] = 3; // 4-byte lengths
    record[22] = parameter_sets.len() as u8;
    for nal in parameter_sets {
        record.push(0x80 | nal[0] >> 1 & 0x3f);
        record.extend_from_slice(&[0, 1]);
        record.extend_from_slice(&(nal.len() as u16).to_be_bytes());
        record.extend_from_slice(nal);
    }
    record
}

fn size(width: usize, height: usize) -> Property {
    let (width, height) = (width as u32, height as u32);
    Property::new(false, PropertyKind::ImageSpatialExtents { width, height })
}

fn coded_item(id: u32, item_type: &[u8; 4], hvcc: Vec<u8>, payload: Vec<u8>) -> Item {
    let config = PropertyKind::CodecConfiguration {
        kind: *b"hvcC",
        data: hvcc,
    };
    Item::new(id, *item_type)
        .with_properties(vec![Property::new(true, config), size(WIDTH, HEIGHT)])
        .with_payload(payload)
}

fn heic(items: Vec<Item>) -> Vec<u8> {
    IsoBmffImage::new(*b"heic", vec![*b"heic", *b"mif1"], 1, items)
        .to_bytes()
        .expect("write HEIC")
}

fn single(coded: &Coded) -> Vec<u8> {
    let record = hvcc(coded.kind, &coded.parameter_sets);
    let payload = length_prefixed(&coded.pictures[0]);
    heic(vec![coded_item(1, b"hvc1", record, payload)])
}

/// The RGB pixel of `planes` at each position, converted as a HEIC without a colour box
/// is: the nearest chroma sample, and the matrix and range the stream states.
fn rgb16(
    coded: &Coded,
    picture: usize,
    matrix: MatrixCoefficients,
    range: ColorRange,
) -> Vec<[u16; 3]> {
    let kind = coded.kind;
    let samples: Vec<u16> = if kind.bit_depth == 8 {
        coded.planes[picture].iter().map(|&s| s.into()).collect()
    } else {
        let pairs = coded.planes[picture].as_chunks::<2>().0;
        pairs.iter().map(|&s| u16::from_le_bytes(s)).collect()
    };
    let depth = match kind.bit_depth {
        8 => BitDepth::Eight,
        _ => BitDepth::Ten,
    };
    let max = (1u32 << kind.bit_depth) - 1;
    let scale = |sample: u16| ((u32::from(sample) * 65535 + max / 2) / max) as u16;
    let (luma, chroma) = samples.split_at(WIDTH * HEIGHT);
    let (cb, cr) = chroma.split_at(chroma.len() / 2);
    let vertical = if kind.chroma_format_idc == 1 { 2 } else { 1 };
    // gamut converts 8-bit BT.601 in integers of its own, which round differently.
    let rounded_bt601 = kind.bit_depth == 8 && matrix == MatrixCoefficients::Bt601;
    let matrix = if kind.chroma_format_idc == 0 {
        YcbcrMatrix::monochrome(range, depth)
    } else {
        YcbcrMatrix::new(matrix, range, depth).unwrap()
    };
    (0..WIDTH * HEIGHT)
        .map(|at| {
            let y = luma[at];
            let (r, g, b) = if chroma.is_empty() {
                let grey = matrix.expand_gray(y);
                (grey, grey, grey)
            } else {
                let at = at / WIDTH / vertical * WIDTH.div_ceil(2) + at % WIDTH / 2;
                match rounded_bt601 {
                    true => {
                        let [y, cb, cr] = [y, cb[at], cr[at]].map(|s| s as u8);
                        let (r, g, b) = bt601_ycbcr_to_rgb(y, cb, cr, range);
                        (r.into(), g.into(), b.into())
                    }
                    false => matrix.to_rgb(y, cb[at], cr[at]),
                }
            };
            [scale(r), scale(g), scale(b)]
        })
        .collect()
}

/// As [`rgb16`], with what the encoder states when it is not told anything.
fn default_rgb16(coded: &Coded, picture: usize) -> Vec<[u16; 3]> {
    // ffmpeg encodes grey in full range, and says so in the stream.
    let range = match coded.kind.chroma_format_idc {
        0 => ColorRange::Full,
        _ => ColorRange::Limited,
    };
    rgb16(coded, picture, MatrixCoefficients::Bt601, range)
}

fn pixels(image: &RgbImage) -> &[[u16; 3]] {
    image.data().as_chunks::<3>().0
}

const SCALING_LISTS: [&str; 2] = ["scaling-list=off", "scaling-list=default"];

#[test]
fn single_images_match_the_command_line() {
    if !available() {
        return;
    }
    for kind in KINDS {
        for x265 in SCALING_LISTS {
            let coded = encode(kind, 1, x265);
            let image = decode_standard_image(&single(&coded), StandardFormat::Heic)
                .unwrap_or_else(|error| panic!("{kind:?} {x265}: {error}"));
            assert_eq!(
                (image.width() as usize, image.height() as usize),
                (WIDTH, HEIGHT)
            );
            assert!(
                pixels(&image) == default_rgb16(&coded, 0),
                "{kind:?} {x265}: pixels differ"
            );
        }
    }
}

#[test]
fn grids_match_the_command_line() {
    if !available() {
        return;
    }
    // Two columns and two rows, less the last 10 columns and 6 rows.
    let (width, height) = (2 * WIDTH - 10, 2 * HEIGHT - 6);
    for kind in KINDS {
        for x265 in SCALING_LISTS {
            let coded = encode(kind, 4, x265);
            let record = hvcc(kind, &coded.parameter_sets);
            let mut layout = vec![0, 0, 1, 1]; // version, flags, rows - 1, columns - 1
            layout.extend_from_slice(&(width as u16).to_be_bytes());
            layout.extend_from_slice(&(height as u16).to_be_bytes());
            let grid = Item::new(1, *b"grid")
                .with_properties(vec![size(width, height)])
                .with_references(vec![ItemReference::new(*b"dimg", vec![2, 3, 4, 5])])
                .with_payload(layout);
            let tiles = coded.pictures.iter().zip(2..).map(|(picture, id)| {
                coded_item(id, b"hvc1", record.clone(), length_prefixed(picture))
            });
            let file = HeicFile::open(heic([grid].into_iter().chain(tiles).collect())).unwrap();
            let image = file
                .decode_primary()
                .unwrap_or_else(|error| panic!("{kind:?} {x265}: {error}"));
            assert_eq!(
                (image.width() as usize, image.height() as usize),
                (width, height)
            );

            let tiles: Vec<_> = (0..4).map(|tile| default_rgb16(&coded, tile)).collect();
            for (at, pixel) in pixels(&image).iter().enumerate() {
                let (x, y) = (at % width, at / width);
                let tile = &tiles[y / HEIGHT * 2 + x / WIDTH];
                let expected = tile[y % HEIGHT * WIDTH + x % WIDTH];
                assert_eq!(*pixel, expected, "{kind:?} {x265} at {x}, {y}");
            }
        }
    }
}

/// The layout of an iPhone 17 Pro photo: a turned grid, its thumbnail, a monochrome gain map,
/// the `tmap` item that joins the two, and a `uri ` item with Apple's Photographic Styles.
/// gamut once refused the whole file because of that last one.
#[test]
fn a_file_laid_out_like_an_iphone_17_photo_decodes() {
    if !available() {
        return;
    }
    let tiles = encode(KINDS[0], 2, "scaling-list=default");
    let gain = encode(KINDS[4], 1, "scaling-list=default");
    let (width, height) = (2 * WIDTH - 10, HEIGHT - 6);
    let mut layout = vec![0, 0, 0, 1]; // version, flags, rows - 1, columns - 1
    layout.extend_from_slice(&(width as u16).to_be_bytes());
    layout.extend_from_slice(&(height as u16).to_be_bytes());
    let turned = || Property::new(true, PropertyKind::Rotation(3));
    let refers = |kind: &[u8; 4], to: Vec<u32>| vec![ItemReference::new(*kind, to)];

    let tile = |id: u32, picture: usize| {
        let record = hvcc(tiles.kind, &tiles.parameter_sets);
        coded_item(
            id,
            b"hvc1",
            record,
            length_prefixed(&tiles.pictures[picture]),
        )
    };
    let mut gain_map = coded_item(
        5,
        b"hvc1",
        hvcc(gain.kind, &gain.parameter_sets),
        length_prefixed(&gain.pictures[0]),
    )
    .with_references(refers(b"auxl", vec![1, 6]));
    gain_map.properties.push(Property::new(
        true,
        PropertyKind::AuxiliaryType {
            aux_type: "urn:com:apple:photo:2020:aux:hdrgainmap".into(),
            aux_subtype: Vec::new(),
        },
    ));
    let file = heic(vec![
        Item::new(1, *b"grid")
            .with_properties(vec![size(width, height), turned()])
            .with_references(refers(b"dimg", vec![2, 3]))
            .with_payload(layout),
        tile(2, 0),
        tile(3, 1),
        tile(4, 0).with_references(refers(b"thmb", vec![1])),
        gain_map,
        Item::new(6, *b"tmap")
            .with_properties(vec![size(width, height), turned()])
            .with_references(refers(b"dimg", vec![1, 5]))
            .with_payload(vec![0; 62]),
        Item::new(7, *b"uri ")
            .with_name("metadata")
            .with_uri_type("tag:apple.com,2023:photo:metadata:styles")
            .with_references(refers(b"cdsc", vec![1, 6]))
            .with_payload(b"bplist00".to_vec()),
    ]);

    let file = HeicFile::open(file).expect("opens");
    let kinds: Vec<HeicAuxKind> = file.aux_images().iter().map(|aux| aux.kind).collect();
    assert_eq!(kinds, [HeicAuxKind::Thumbnail, HeicAuxKind::GainMap]);
    let gain_map = file.decode_aux(&file.aux_images()[1]).expect("a gain map");
    assert!(pixels(&gain_map) == default_rgb16(&gain, 0));

    let image = file.decode_primary().expect("decodes");
    assert_eq!(
        (image.width() as usize, image.height() as usize),
        (height, width)
    );
    let tiles = [default_rgb16(&tiles, 0), default_rgb16(&tiles, 1)];
    for (at, pixel) in pixels(&image).iter().enumerate() {
        // Three quarter turns anticlockwise put the bottom row on the left.
        let (x, y) = (at / height, height - 1 - at % height);
        let expected = tiles[x / WIDTH][y * WIDTH + x % WIDTH];
        assert_eq!(*pixel, expected, "at {x}, {y} of the grid");
    }
}

/// An `hev1` item may keep its parameter sets among its pictures.
#[test]
fn parameter_sets_in_the_item_are_used() {
    if !available() {
        return;
    }
    let coded = encode(KINDS[1], 1, "scaling-list=default");
    let payload = [&coded.parameter_sets[..], &coded.pictures[0]].concat();
    let file = heic(vec![coded_item(
        1,
        b"hev1",
        hvcc(coded.kind, &[]),
        length_prefixed(&payload),
    )]);
    let image = decode_standard_image(&file, StandardFormat::Heic).unwrap();
    assert!(pixels(&image) == default_rgb16(&coded, 0));
}

#[test]
fn an_image_without_a_colour_box_uses_the_colour_of_the_stream() {
    if !available() {
        return;
    }
    let coded = encode(KINDS[0], 1, "range=full:colormatrix=bt709");
    let image = decode_standard_image(&single(&coded), StandardFormat::Heic).unwrap();
    let expected = rgb16(&coded, 0, MatrixCoefficients::Bt709, ColorRange::Full);
    assert!(pixels(&image) == expected);
}

/// FFmpeg 7 reports the reserved matrix 3 as it is, and FFmpeg 8 as unspecified. The
/// picture is BT.601 either way.
#[test]
fn a_reserved_matrix_is_bt601_whatever_the_ffmpeg() {
    if !available() {
        return;
    }
    let mut coded = encode(KINDS[0], 1, "colormatrix=bt709");
    // x265 cannot state it, and the command line of FFmpeg 7 does not decode it to raw
    // planes. The planes are those of the stream before the change.
    let stream: Vec<u8> = (coded.parameter_sets.iter().chain(&coded.pictures[0]))
        .flat_map(|nal| [&[0, 0, 0, 1], &nal[..]].concat())
        .collect();
    #[rustfmt::skip]
    let reserved = ffmpeg(&[
        "-f", "hevc", "-i", "pipe:0", "-c", "copy",
        "-bsf:v", "hevc_metadata=matrix_coefficients=3", "-f", "hevc",
    ], &stream);
    let mut sets = nal_units(&reserved);
    sets.retain(|nal| matches!(nal[0] >> 1 & 0x3f, 32..=34));
    assert_ne!(sets, coded.parameter_sets);
    coded.parameter_sets = sets;

    let image = decode_standard_image(&single(&coded), StandardFormat::Heic).unwrap();
    assert!(pixels(&image) == default_rgb16(&coded, 0));
}

#[test]
fn limits_hold_against_the_size_the_stream_states() {
    if !available() {
        return;
    }
    let coded = encode(KINDS[0], 1, "scaling-list=off");
    let mut item = coded_item(
        1,
        b"hvc1",
        hvcc(coded.kind, &coded.parameter_sets),
        length_prefixed(&coded.pictures[0]),
    );
    // The container claims a tiny picture.
    item.properties[1] = size(2, 2);
    let decode = |max_pixels| {
        let limits = DecodeLimits::new().with_max_pixels(max_pixels);
        let options = DecodeOptions::Heic(HeicDecodeConfig { limits });
        decode_standard_image_with(&heic(vec![item.clone()]), &options)
    };
    let error = decode((WIDTH * HEIGHT - 1) as u64).unwrap_err();
    assert!(
        matches!(&error, RawError::LimitExceeded { reason, .. } if reason.contains("130x98")),
        "{error}"
    );
}

/// A damaged file is reported as one, not as a missing decoder.
#[test]
fn malformed_pictures_are_format_errors() {
    if !available() {
        return;
    }
    // x265 starts its rows of blocks at entry points only when it has a thread pool. By
    // default it has none in a container that blocks the NUMA system calls, as CI's do.
    let coded = encode(KINDS[0], 1, "ctu=16:slices=2:pools=4");
    let record = || hvcc(coded.kind, &coded.parameter_sets);
    let slices = &coded.pictures[0];
    assert_eq!(slices.len(), 2);
    let truncated = vec![slices[0][..slices[0].len() / 2].to_vec()];
    // FFmpeg decodes these two, because it splits them at the start codes inside. What
    // they hide could be a picture past the limits.
    let joined = |units: &[Vec<u8>]| vec![units.join(&[0, 0, 1][..])];
    let hidden_sets = hvcc(coded.kind, &joined(&coded.parameter_sets));
    for (what, item) in [
        ("no picture", coded_item(1, b"hvc1", record(), vec![])),
        (
            "the last slice alone",
            coded_item(1, b"hvc1", record(), length_prefixed(&slices[1..])),
        ),
        (
            "a slice hidden in another",
            coded_item(1, b"hvc1", record(), length_prefixed(&joined(slices))),
        ),
        (
            "parameter sets hidden in another",
            coded_item(1, b"hvc1", hidden_sets, length_prefixed(slices)),
        ),
        (
            "half a picture",
            coded_item(1, b"hvc1", record(), length_prefixed(&truncated)),
        ),
        (
            "no parameter sets",
            coded_item(
                1,
                b"hvc1",
                hvcc(coded.kind, &[]),
                length_prefixed(&coded.pictures[0]),
            ),
        ),
    ] {
        let result = decode_standard_image(&heic(vec![item]), StandardFormat::Heic);
        assert!(
            matches!(&result, Err(RawError::Format(_))),
            "{what}: {:?}",
            result.map(|image| image.size())
        );
    }

    // FFmpeg does not notice that the last slice is missing. Its area has to be blank, and
    // not show what was in memory before.
    let first = coded_item(1, b"hvc1", record(), length_prefixed(&slices[..1]));
    let image = decode_standard_image(&heic(vec![first]), StandardFormat::Heic).unwrap();
    let expected = default_rgb16(&coded, 0);
    assert_eq!(pixels(&image)[..WIDTH], expected[..WIDTH]);
    let (r, g, b) = bt601_ycbcr_to_rgb(0, 0, 0, ColorRange::Limited);
    let blank = [r, g, b].map(|sample| u16::from(sample) * 257);
    let last_row = &pixels(&image)[WIDTH * (HEIGHT - 1)..];
    assert!(last_row.iter().all(|&pixel| pixel == blank));
}

/// FFmpeg notices that a slice is cut short only at the entry point of a later row of
/// blocks. Without those it decodes on past the end, and does not say so.
#[test]
fn a_slice_cut_short_without_entry_points_decodes_down_to_the_cut() {
    if !available() {
        return;
    }
    let coded = encode(KINDS[0], 1, "ctu=16:slices=1:pools=none");
    let slice = &coded.pictures[0][0];
    let half = [slice[..slice.len() / 2].to_vec()];
    let record = hvcc(coded.kind, &coded.parameter_sets);
    let item = coded_item(1, b"hvc1", record, length_prefixed(&half));
    let image = decode_standard_image(&heic(vec![item]), StandardFormat::Heic).unwrap();
    let expected = default_rgb16(&coded, 0);
    assert_eq!(pixels(&image)[..WIDTH], expected[..WIDTH]);
    let last_row = WIDTH * (HEIGHT - 1)..;
    assert_ne!(pixels(&image)[last_row.clone()], expected[last_row]);

    // A file cut short is refused whatever its stream is like, because its item then ends
    // past the end of the file.
    let file = single(&coded);
    let result = decode_standard_image(&file[..file.len() - 1], StandardFormat::Heic);
    assert!(matches!(result, Err(RawError::Format(_))));
}
