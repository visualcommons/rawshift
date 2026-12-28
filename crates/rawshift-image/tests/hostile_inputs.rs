//! Crafted files that ask for far more memory or work than they pay for.
//!
//! Each test names the allocation or loop a file controls, builds the smallest
//! file that abuses it, and holds the memory rawshift takes for it to a bound
//! that follows from the file or the caller's budget. A counting allocator
//! measures that, so a check that moves after its allocation fails here.

#![cfg(any(
    feature = "dng-decode",
    feature = "avif-decode",
    feature = "arw-decode",
    feature = "cr2-decode",
    feature = "cr3-decode",
    feature = "crw-decode",
    feature = "nef-decode"
))]

#[cfg(any(feature = "cr3-decode", feature = "crw-decode"))]
mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

#[cfg(any(feature = "cr3-decode", feature = "crw-decode"))]
use rawshift_image::core::image::RawImage;
use rawshift_image::error::RawError;
#[cfg(any(feature = "cr3-decode", feature = "crw-decode"))]
use rawshift_image::error::RawResult;
use rawshift_image::formats::DecodeLimits;

const MIB: usize = 1 << 20;

thread_local! {
    static LIVE: Cell<usize> = const { Cell::new(0) };
    static PEAK: Cell<usize> = const { Cell::new(0) };
}

/// The system allocator, with each thread's live and peak bytes counted.
struct Counting;

fn grow(bytes: usize) {
    let _ = LIVE.try_with(|live| {
        live.set(live.get().saturating_add(bytes));
        let _ = PEAK.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

fn shrink(bytes: usize) {
    let _ = LIVE.try_with(|live| live.set(live.get().saturating_sub(bytes)));
}

// SAFETY: every method forwards its arguments unchanged to `System`, which
// upholds the `GlobalAlloc` contract. The counters are plain thread-local cells
// that neither allocate nor unwind.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: the caller upholds `alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grow(layout.size());
        // SAFETY: the caller upholds `alloc_zeroed`'s contract.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        shrink(layout.size());
        // SAFETY: the caller upholds `dealloc`'s contract.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // The old and new blocks may both be live while the bytes are copied.
        grow(new_size);
        shrink(layout.size());
        // SAFETY: the caller upholds `realloc`'s contract.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Runs `work` and returns its result with the most bytes it held at once, on
/// top of what was live before it.
fn peak_of<T>(work: impl FnOnce() -> T) -> (T, usize) {
    let before = LIVE.get();
    PEAK.set(before);
    let result = work();
    (result, PEAK.get() - before)
}

/// Asserts that `work` held at most `bound` bytes, and returns its result.
#[track_caller]
fn within<T>(bound: usize, work: impl FnOnce() -> T) -> T {
    let (result, peak) = peak_of(work);
    assert!(
        peak <= bound,
        "held {peak} bytes, past the bound of {bound}"
    );
    result
}

/// Decodes the file that `open` gives at the smallest byte budget that is admitted, which the
/// refusal of a smaller one states, and holds the decode to it.
#[cfg(any(feature = "cr3-decode", feature = "crw-decode"))]
#[track_caller]
fn decode_at_the_smallest_budget<F>(
    name: &str,
    open: impl Fn(DecodeLimits) -> F + Sync,
    decode_raw: fn(&mut F) -> RawResult<RawImage>,
) -> RawImage {
    let open = |bytes| open(DecodeLimits::new().with_max_image_bytes(bytes));
    // The refusal by the samples alone does not state what the rest takes.
    let samples = {
        let image = decode_raw(&mut open(usize::MAX)).unwrap();
        size_of_val(&image.data[..])
    };
    let refused = decode_raw(&mut open(samples)).unwrap_err();
    let RawError::LimitExceeded { reason, .. } = &refused else {
        panic!("{name}: {refused}");
    };
    let budget = reason
        .split(' ')
        .find_map(|word| word.parse::<usize>().ok())
        .unwrap();
    assert!(matches!(
        decode_raw(&mut open(budget - 1)),
        Err(RawError::LimitExceeded { .. })
    ));

    // In a pool of one thread, that thread allocates everything, and is counted. A caller
    // outside the pool would also allocate blocks of its queue, 1.5 KB each, and not see
    // that a worker frees them.
    let pool = rayon::ThreadPoolBuilder::new().num_threads(1);
    let (image, peak) = pool.build().unwrap().install(|| {
        let mut file = open(budget);
        peak_of(|| decode_raw(&mut file).unwrap())
    });
    assert!(peak <= budget, "{name}: held {peak} bytes of {budget}");
    // A budget far above the need would refuse images for nothing.
    assert!(budget - peak <= 8 << 10, "{name}: {peak} of {budget}");
    println!("{name}: {peak} bytes of {budget}");
    image
}

#[test]
fn the_allocator_sees_what_a_decode_would_take() {
    let (buffer, peak) = peak_of(|| vec![0u8; MIB]);
    assert!(peak >= buffer.len());
    let (_, peak) = peak_of(|| Vec::<u64>::with_capacity(MIB));
    assert!(peak >= 8 * MIB);
}

#[cfg(feature = "dng-decode")]
mod dng {
    use std::io::Cursor;
    use std::time::{Duration, Instant};

    use gamut_dng::{
        CalibrationIlluminant, CameraProfile, Dimensions, DngEncoder, DngPreview, tags,
    };
    use gamut_ifd::{ByteOrder, Ifd, TiffFile, Value, Variant};
    use rawshift_image::formats::{DngContainer, DngFile, RawFile, RawFormat};

    use super::*;

    const EXIF_MAKER_NOTE: u16 = 0x927C;

    /// The one directory of a small LinearRaw DNG with no preview.
    fn linear_ifd() -> Ifd {
        let raw = gamut_dng::RawImage::new_linear_raw(
            Dimensions::new(8, 8).unwrap(),
            16,
            3,
            vec![7; 8 * 8 * 3],
        )
        .unwrap();
        let profile = CameraProfile::new(
            "Hostile",
            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            CalibrationIlluminant::D65,
            [0.5, 1.0, 0.6],
        )
        .unwrap();
        let mut data = Vec::new();
        DngEncoder::new()
            .with_preview(DngPreview::None)
            .encode(&raw, &profile, &mut data)
            .unwrap();
        gamut_ifd::read(&data).unwrap().ifds.remove(0)
    }

    fn write(ifds: Vec<Ifd>) -> Vec<u8> {
        gamut_ifd::write(&TiffFile::new(
            ByteOrder::LittleEndian,
            Variant::Classic,
            ifds,
        ))
        .unwrap()
    }

    /// Writes `ifd` as a file whose single strip is `strip`.
    fn with_strip(mut ifd: Ifd, strip: &[u8]) -> Vec<u8> {
        let mut place = |offset: usize| {
            ifd.set(tags::STRIP_OFFSETS, Value::Long(vec![offset as u32]));
            ifd.set(
                tags::STRIP_BYTE_COUNTS,
                Value::Long(vec![strip.len() as u32]),
            );
            write(vec![ifd.clone()])
        };
        let offset = place(0).len();
        let mut data = place(offset);
        assert_eq!(data.len(), offset);
        data.extend_from_slice(strip);
        data
    }

    /// A decodable 8x8 LinearRaw file, edited in its directory.
    fn edited(edit: impl FnOnce(&mut Ifd)) -> Vec<u8> {
        let mut ifd = linear_ifd();
        ifd.set(tags::COMPRESSION, Value::Short(vec![1]));
        ifd.set(tags::ROWS_PER_STRIP, Value::Long(vec![8]));
        edit(&mut ifd);
        with_strip(ifd, &[7; 8 * 8 * 3 * 2])
    }

    fn open(data: &[u8]) -> DngContainer<Cursor<&[u8]>> {
        DngContainer::open(Cursor::new(data)).unwrap()
    }

    fn decode(data: &[u8]) -> Result<DngFile<Cursor<&[u8]>>, RawError> {
        DngFile::parse(Cursor::new(data))
    }

    #[test]
    fn the_unedited_file_decodes() {
        let data = edited(|_| {});
        let rgb = decode(&data).unwrap().decode_linear_raw().unwrap();
        assert_eq!((rgb.width(), rgb.height()), (8, 8));
    }

    // ── the raster size a directory declares (#82) ──────────────────────────

    #[test]
    fn samples_per_pixel_does_not_size_the_raster() {
        let data = edited(|ifd| {
            ifd.set(tags::IMAGE_WIDTH, Value::Long(vec![16_000]));
            ifd.set(tags::IMAGE_LENGTH, Value::Long(vec![16_000]));
            ifd.set(tags::SAMPLES_PER_PIXEL, Value::Short(vec![u16::MAX]));
        });
        // The pixel count alone is within the default budget.
        assert_eq!(open(&data).images()[0].pixels(), 256_000_000);
        assert!(within(MIB, || decode(&data)).is_err());

        let limits = DecodeLimits::new().with_max_image_bytes(1 << 30);
        let refused = within(MIB, || open(&data).decode(limits));
        assert!(matches!(refused, Err(RawError::LimitExceeded { .. })));
    }

    #[test]
    fn every_directory_counts_against_one_budget() {
        // Each image is within the budget by itself; together they are not.
        let data = edited(|ifd| {
            let mut mask = ifd.clone();
            mask.set(tags::NEW_SUBFILE_TYPE, Value::Long(vec![4]));
            mask.set(tags::IMAGE_WIDTH, Value::Long(vec![4000]));
            mask.set(tags::IMAGE_LENGTH, Value::Long(vec![4000]));
            ifd.set_sub_ifd(tags::SUB_IFDS, vec![mask; 40]);
        });
        let container = within(MIB, || open(&data));
        assert_eq!(container.images().len(), 41);
        assert!(container.images().iter().all(|i| i.pixels() <= 16_000_000));

        let limits = DecodeLimits::new().with_max_pixels(100_000_000);
        let refused = within(MIB, || container.decode(limits));
        assert!(matches!(refused, Err(RawError::LimitExceeded { .. })));
        // The default budget covers the sum too.
        assert!(matches!(
            within(MIB, || decode(&data)),
            Err(RawError::LimitExceeded { .. })
        ));
    }

    /// Compression 7 is the code of lossless and of DCT JPEG. gamut decodes both
    /// in a preview, but a LinearRaw image only when it is lossless, and keeps
    /// it compressed otherwise.
    #[test]
    fn an_undecoded_jpeg_image_costs_no_budget() {
        // A 20000 x 15000 image, past the default budget, whose strip is a
        // JPEG header with the frame marker `sof`.
        let file = |sof: u8, photometric: u16| {
            let raw_strip = [7u8; 8 * 8 * 3 * 2];
            let jpeg = [
                0xFF, 0xD8, 0xFF, sof, 0, 11, 8, 0x3A, 0x98, 0x4E, 0x20, 1, 1, 0x11, 0, 0xFF, 0xD9,
            ];
            let mut ifd = linear_ifd();
            ifd.set(tags::COMPRESSION, Value::Short(vec![1]));
            ifd.set(tags::ROWS_PER_STRIP, Value::Long(vec![8]));
            let mut place = |offset: usize| {
                let long = |value: usize| Value::Long(vec![value as u32]);
                ifd.set(tags::STRIP_OFFSETS, long(offset));
                ifd.set(tags::STRIP_BYTE_COUNTS, long(raw_strip.len()));
                let mut preview = Ifd::new();
                preview.set(tags::NEW_SUBFILE_TYPE, long(1));
                preview.set(tags::IMAGE_WIDTH, long(20_000));
                preview.set(tags::IMAGE_LENGTH, long(15_000));
                preview.set(tags::BITS_PER_SAMPLE, Value::Short(vec![8]));
                preview.set(
                    tags::PHOTOMETRIC_INTERPRETATION,
                    Value::Short(vec![photometric]),
                );
                preview.set(tags::COMPRESSION, Value::Short(vec![7]));
                preview.set(tags::STRIP_OFFSETS, long(offset + raw_strip.len()));
                preview.set(tags::STRIP_BYTE_COUNTS, long(jpeg.len()));
                let mut ifd0 = ifd.clone();
                ifd0.set_sub_ifd(tags::SUB_IFDS, vec![preview]);
                write(vec![ifd0])
            };
            let offset = place(0).len();
            let mut data = place(offset);
            data.extend(raw_strip);
            data.extend(jpeg);
            data
        };

        let undecoded = file(0xC0, 34892);
        assert!(!open(&undecoded).images()[1].is_decodable());
        within(MIB, || decode(&undecoded)).expect("the image is not decoded");

        // Lossless, or as a grey preview, the same image would be decoded.
        for decoded in [file(0xC3, 34892), file(0xC3, 1), file(0xC0, 1)] {
            assert!(open(&decoded).images()[1].is_decodable());
            assert!(matches!(
                within(MIB, || decode(&decoded)),
                Err(RawError::LimitExceeded { .. })
            ));
        }
    }

    // ── what a compressed strip expands to (#82) ────────────────────────────

    /// A zlib stream of `len` zero bytes, 258 of them to every 13 bits.
    fn zlib_zeros(len: usize) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::with_capacity(len / 16);
        // Huffman codes go most significant bit first, fields least first.
        bits.extend([true, true, false]); // final block, fixed codes
        // One literal at least, for the first run to repeat.
        let runs = (len - 1) / 258;
        for _ in 0..len - runs * 258 {
            bits.extend([false, false, true, true, false, false, false, false]);
        }
        for _ in 0..runs {
            // Length 258 (symbol 285), distance 1 (symbol 0).
            bits.extend([true, true, false, false, false, true, false, true]);
            bits.extend([false; 5]);
        }
        bits.extend([false; 7]); // end of block
        let mut out = vec![0x78, 0x9C];
        out.extend(bits.chunks(8).map(|byte| {
            byte.iter()
                .enumerate()
                .fold(0u8, |acc, (i, &bit)| acc | (u8::from(bit) << i))
        }));
        // Adler-32 of `len` zeros.
        out.extend((((len % 65521) as u32) << 16 | 1).to_be_bytes());
        out
    }

    #[test]
    fn deflate_output_is_held_to_the_strip() {
        let mut ifd = linear_ifd();
        ifd.set(tags::COMPRESSION, Value::Short(vec![8]));
        ifd.set(tags::ROWS_PER_STRIP, Value::Long(vec![8]));

        let exact = with_strip(ifd.clone(), &zlib_zeros(8 * 8 * 3 * 2));
        let mut dng = decode(&exact).expect("a strip of the right size");
        assert_eq!(dng.decode_raw().unwrap().data, [0; 8 * 8 * 3]);

        // About 400 KB that inflates to 64 MiB, for the same 8x8 image.
        // Accepted or refused, the excess is never inflated.
        let bomb = with_strip(ifd, &zlib_zeros(64 * MIB));
        let _ = within(4 * bomb.len() + MIB, || decode(&bomb));
    }

    #[test]
    fn lossless_jpeg_frame_size_does_not_size_the_strip() {
        let segment = |marker: u8, body: &[u8]| {
            let mut out = vec![0xFF, marker];
            out.extend((body.len() as u16 + 2).to_be_bytes());
            out.extend(body);
            out
        };
        let mut jpeg = vec![0xFF, 0xD8];
        // SOF3: 16 bits, 65535 x 65535, one component.
        jpeg.extend(segment(0xC3, &[16, 0xFF, 0xFF, 0xFF, 0xFF, 1, 1, 0x11, 0]));
        // One Huffman table with a single one-bit code for a zero difference.
        let mut table = vec![0u8; 18];
        table[1] = 1;
        jpeg.extend(segment(0xC4, &table));
        jpeg.extend(segment(0xDA, &[1, 1, 0, 1, 0, 0]));
        jpeg.extend([0; 64]);
        jpeg.extend([0xFF, 0xD9]);

        let mut ifd = linear_ifd();
        ifd.set(tags::COMPRESSION, Value::Short(vec![7]));
        ifd.set(tags::ROWS_PER_STRIP, Value::Long(vec![8]));
        let data = with_strip(ifd, &jpeg);
        assert!(within(MIB, || decode(&data)).is_err());
    }

    // ── counts inside tag values (#84) ──────────────────────────────────────

    #[test]
    fn black_level_repeat_does_not_size_the_pattern() {
        let data = edited(|ifd| {
            ifd.set(
                tags::BLACK_LEVEL_REPEAT_DIM,
                Value::Short(vec![u16::MAX, u16::MAX]),
            );
            ifd.remove(tags::BLACK_LEVEL);
        });
        let _ = within(MIB, || decode(&data));
    }

    /// An opcode list of one opcode, whose parameters start with `counts`.
    fn opcode_list(opcodes: u32, id: u32, counts: &[u32]) -> Value {
        let mut words = vec![opcodes, id, 0x0103_0000, 1, counts.len() as u32 * 4];
        words.extend(counts);
        Value::Undefined(words.iter().flat_map(|word| word.to_be_bytes()).collect())
    }

    #[test]
    fn bad_pixel_counts_do_not_size_the_lists() {
        for counts in [[u32::MAX, 0, 0, 0], [0, u32::MAX, 0, 0], [u32::MAX; 4]] {
            let data = edited(|ifd| ifd.set(tags::OPCODE_LIST2, opcode_list(1, 5, &counts)));
            let mut dng = within(MIB, || decode(&data)).expect("the opcode is optional");
            within(MIB, || dng.decode_linear_raw()).unwrap();
        }
    }

    #[test]
    fn active_area_does_not_size_the_output() {
        let data = edited(|ifd| {
            ifd.set(
                tags::ACTIVE_AREA,
                Value::Long(vec![0, 0, 1_000_000, 1_000_000]),
            );
        });
        let _ = within(MIB, || {
            decode(&data).and_then(|mut dng| dng.decode_linear_raw())
        });
    }

    // ── directories that repeat or share (#84) ──────────────────────────────

    /// A TIFF header and one directory of LONG entries, then `tail`.
    fn raw_file(entries: &[(u16, u16, u32, u32)], tail: &[u8]) -> Vec<u8> {
        let mut data = b"II\x2a\0\x08\0\0\0".to_vec();
        data.extend(directory(entries));
        data.extend(tail);
        data
    }

    fn directory(entries: &[(u16, u16, u32, u32)]) -> Vec<u8> {
        let mut out = (entries.len() as u16).to_le_bytes().to_vec();
        for (tag, ty, count, value) in entries {
            out.extend(tag.to_le_bytes());
            out.extend(ty.to_le_bytes());
            out.extend(count.to_le_bytes());
            out.extend(value.to_le_bytes());
        }
        out.extend([0; 4]);
        out
    }

    /// IFD 0 marks: a Sony `Make` for the shared walk, or a `DNGVersion`.
    const SONY: (u16, u16, u32, u32) = (0x010F, 2, 4, u32::from_le_bytes(*b"SONY"));
    const VERSION: (u16, u16, u32, u32) = (0xC612, 1, 4, u32::from_le_bytes([1, 4, 0, 0]));

    /// Looking each offset up in a list took a comparison per earlier offset:
    /// 5 x 10^11 of them here, a minute of work for a 4 MB file.
    #[test]
    fn visited_offsets_are_not_searched_linearly() {
        const OFFSETS: u32 = 1_000_000;
        let array = 8 + 2 + 2 * 12 + 4;
        let past_the_end = 0x4000_0000u32;
        let offsets: Vec<u8> = (0..OFFSETS)
            .flat_map(|i| (past_the_end + i).to_le_bytes())
            .collect();
        let sub_ifds = (tags::SUB_IFDS, 4, OFFSETS, array);

        let started = Instant::now();
        let dng = raw_file(&[sub_ifds, VERSION], &offsets);
        assert!(open(&dng).images().is_empty());
        assert!(decode(&dng).is_err());
        rawshift_image_ifd::parse_tree(&dng, "test").unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed < Duration::from_secs(20), "took {elapsed:?}");
    }

    /// `children` sub-IFDs, each with one value naming the same `blob` bytes.
    fn sharing(mark: (u16, u16, u32, u32), children: u32, blob: u32) -> Vec<u8> {
        let (first, second) = if mark.0 < tags::SUB_IFDS {
            (mark, None)
        } else {
            ((tags::SUB_IFDS, 4, 0, 0), Some(mark))
        };
        let array = 8 + 2 + 2 * 12 + 4;
        let child = 2 + 12 + 4;
        let first_child = array + children * 4;
        let blob_at = first_child + children * child;
        let pointer = (tags::SUB_IFDS, 4, children, array);
        let entries = match second {
            None => [first, pointer],
            Some(mark) => [pointer, mark],
        };
        let mut tail: Vec<u8> = (0..children)
            .flat_map(|i| (first_child + i * child).to_le_bytes())
            .collect();
        for _ in 0..children {
            tail.extend(directory(&[(EXIF_MAKER_NOTE, 7, blob, blob_at)]));
        }
        tail.resize(tail.len() + blob as usize, 0);
        raw_file(&entries, &tail)
    }

    #[test]
    fn a_shared_value_is_not_copied_per_directory() {
        // Copied once per directory, the value would take 500 MiB.
        let dng = sharing(VERSION, 1000, MIB as u32 / 2);
        assert!(within(6 * dng.len(), || decode(&dng)).is_err());
        within(6 * dng.len(), || {
            rawshift_image_ifd::parse_tree(&dng, "test").map(drop)
        })
        .unwrap();

        #[cfg(feature = "arw-decode")]
        {
            let arw = sharing(SONY, 1000, MIB as u32 / 2);
            let opened = within(6 * arw.len(), || {
                RawFile::open_as(Cursor::new(&arw[..]), RawFormat::Arw).map(drop)
            });
            let error = opened.expect_err("there is no raw image in it");
            assert!(error.to_string().contains("SubIFD"), "{error}");
        }
        #[cfg(not(feature = "arw-decode"))]
        let _ = SONY;
    }

    #[test]
    fn a_shared_strip_is_not_copied_per_entry() {
        // 2000 strips of a preview with no decoder, each naming the same bytes.
        const STRIPS: usize = 2000;
        let mut ifd = linear_ifd();
        ifd.set(tags::COMPRESSION, Value::Short(vec![1]));
        ifd.set(tags::ROWS_PER_STRIP, Value::Long(vec![8]));
        let strip = vec![7u8; MIB / 2];
        let mut place = |offset: usize| {
            let at = Value::Long(vec![offset as u32]);
            ifd.set(tags::STRIP_OFFSETS, at);
            ifd.set(tags::STRIP_BYTE_COUNTS, Value::Long(vec![8 * 8 * 3 * 2]));
            let mut preview = Ifd::new();
            preview.set(tags::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
            preview.set(tags::IMAGE_WIDTH, Value::Long(vec![8]));
            preview.set(tags::IMAGE_LENGTH, Value::Long(vec![STRIPS as u32]));
            preview.set(tags::BITS_PER_SAMPLE, Value::Short(vec![8]));
            preview.set(tags::ROWS_PER_STRIP, Value::Long(vec![1]));
            preview.set(tags::PHOTOMETRIC_INTERPRETATION, Value::Short(vec![1]));
            // LZW, which DNG does not define.
            preview.set(tags::COMPRESSION, Value::Short(vec![5]));
            preview.set(
                tags::STRIP_OFFSETS,
                Value::Long(vec![offset as u32; STRIPS]),
            );
            preview.set(
                tags::STRIP_BYTE_COUNTS,
                Value::Long(vec![strip.len() as u32; STRIPS]),
            );
            let mut ifd0 = ifd.clone();
            ifd0.set_sub_ifd(tags::SUB_IFDS, vec![preview]);
            write(vec![ifd0])
        };
        let offset = place(0).len();
        let mut data = place(offset);
        data.extend_from_slice(&strip);

        assert_eq!(open(&data).images().len(), 2);
        // Copied once per strip, the chunks would take 1000 MiB.
        within(8 * data.len(), || decode(&data)).unwrap();
    }

    // ── the family a file is opened as ──────────────────────────────────────

    #[test]
    fn a_raw_opens_only_as_the_family_its_ifd0_states() {
        use rawshift_image_core::FormatId;

        let mut data = edited(|ifd| ifd.set(0x010F, Value::Ascii("SONY".to_owned())));
        let open_as = |data: &[u8], format| {
            RawFile::open_as(Cursor::new(data.to_vec()), format).map(|raw| raw.format())
        };
        assert_eq!(open_as(&data, RawFormat::Dng).unwrap(), RawFormat::Dng);

        #[cfg(feature = "arw-decode")]
        {
            let refused = open_as(&data, RawFormat::Arw).unwrap_err();
            assert!(
                matches!(
                    refused,
                    RawError::FormatMismatch {
                        expected: FormatId::Arw,
                        found: FormatId::Dng
                    }
                ),
                "{refused}"
            );
            // An ARW is not a DNG either.
            let arw = raw_file(&[SONY], &[0; 16]);
            let refused = open_as(&arw, RawFormat::Dng).unwrap_err();
            assert!(
                matches!(
                    refused,
                    RawError::FormatMismatch {
                        found: FormatId::Arw,
                        ..
                    }
                ),
                "{refused}"
            );
        }

        // The CR2 marker sits in bytes no TIFF structure claims, so a DNG can
        // carry it. Its IFD 0 still says what it is.
        #[cfg(feature = "cr2-decode")]
        {
            let mut marked = raw_file(&[VERSION], &[0; 16]);
            let moved: Vec<u8> = marked.split_off(8);
            marked[4..8].copy_from_slice(&16u32.to_le_bytes());
            marked.extend(b"CR\x02\0\0\0\0\0");
            marked.extend(moved);
            let refused = open_as(&marked, RawFormat::Cr2).unwrap_err();
            assert!(
                matches!(
                    refused,
                    RawError::FormatMismatch {
                        expected: FormatId::Cr2,
                        found: FormatId::Dng
                    }
                ),
                "{refused}"
            );
        }

        // Not a RAW family at all.
        data[..4].copy_from_slice(b"\x89PNG");
        assert!(open_as(&data, RawFormat::Dng).unwrap_err().is_unsupported());
    }
}

// ── TIFF-based RAW files that state their own size (#100) ───────────────────

#[cfg(any(feature = "arw-decode", feature = "cr2-decode", feature = "nef-decode"))]
mod tiff_raw {
    use gamut_ifd::{ByteOrder, Ifd, TiffFile, Value, Variant};
    use rawshift_image::core::image::RawImage;
    use rawshift_image_core::ImageDecoder;
    use rawshift_image_ifd::tags;

    use super::*;

    fn long(value: usize) -> Value {
        Value::Long(vec![value as u32])
    }

    /// Writes the directories that `ifds` returns for the offset of `strip`,
    /// which follows them.
    fn write(strip: &[u8], ifds: impl Fn(usize) -> Vec<Ifd>) -> Vec<u8> {
        let build = |offset| {
            let file = TiffFile::new(ByteOrder::LittleEndian, Variant::Classic, ifds(offset));
            gamut_ifd::write(&file).unwrap()
        };
        let mut data = build(build(1).len());
        data.extend(strip);
        data
    }

    /// A file by `make` whose raw sub-IFD states `width` x `height`. `edit` gets
    /// that directory and the offset of `strip`.
    #[cfg(any(feature = "arw-decode", feature = "nef-decode"))]
    fn sub_ifd_raw(
        make: &str,
        (width, height): (usize, usize),
        strip: &[u8],
        edit: impl Fn(&mut Ifd, usize),
    ) -> Vec<u8> {
        write(strip, |offset| {
            let mut raw = Ifd::new();
            raw.set(tags::IMAGE_WIDTH, long(width));
            raw.set(tags::IMAGE_LENGTH, long(height));
            raw.set(tags::BITS_PER_SAMPLE, Value::Short(vec![14]));
            raw.set(tags::PHOTOMETRIC_INTERPRETATION, Value::Short(vec![32803]));
            edit(&mut raw, offset);
            let mut ifd0 = Ifd::new();
            ifd0.set(tags::MAKE, Value::Ascii(make.to_owned()));
            ifd0.set_sub_ifd(tags::SUB_IFDS, vec![raw]);
            vec![ifd0]
        })
    }

    /// A lossless JPEG with one component and a frame header for each of
    /// `frames`. Each bit of its `scan` bytes is a sample equal to the last.
    #[cfg(any(feature = "arw-decode", feature = "cr2-decode"))]
    fn flat_jpeg(frames: &[(u16, u16)], scan: usize) -> Vec<u8> {
        let mut jpeg = vec![0xFF, 0xD8];
        for (width, height) in frames {
            jpeg.extend([0xFF, 0xC3, 0, 11, 14]);
            jpeg.extend(height.to_be_bytes());
            jpeg.extend(width.to_be_bytes());
            jpeg.extend([1, 1, 0x11, 0]);
        }
        // One Huffman table with a single one-bit code, for a zero difference.
        jpeg.extend([0xFF, 0xC4, 0, 20, 0, 1]);
        jpeg.extend([0; 16]);
        jpeg.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 1, 0, 0]);
        jpeg.resize(jpeg.len() + scan, 0);
        jpeg.extend([0xFF, 0xD9]);
        jpeg
    }

    /// Decodes `data`, holding at most `bound` bytes.
    #[track_caller]
    fn decode<D>(bound: usize, data: &[u8], limits: DecodeLimits) -> Result<RawImage, RawError>
    where
        D: ImageDecoder<Options = DecodeLimits, Output = RawImage>,
    {
        within(bound, || D::decode(data, &limits))
    }

    #[track_caller]
    fn assert_past_the_budget(result: Result<RawImage, RawError>) {
        let error = result.expect_err("the image is past the budget");
        assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
    }

    #[cfg(feature = "arw-decode")]
    mod arw {
        use rawshift_image_arw::Arw;

        use super::*;

        /// A lossless ARW of `size` with `tiles` tiles of `tile`, each of them the
        /// same `jpeg`.
        fn tiled(size: (usize, usize), tile: (usize, usize), tiles: usize, jpeg: &[u8]) -> Vec<u8> {
            sub_ifd_raw("SONY", size, jpeg, |raw, offset| {
                raw.set(tags::COMPRESSION, Value::Short(vec![7]));
                raw.set(tags::TILE_WIDTH, long(tile.0));
                raw.set(tags::TILE_LENGTH, long(tile.1));
                raw.set(tags::TILE_OFFSETS, Value::Long(vec![offset as u32; tiles]));
                let sizes = vec![jpeg.len() as u32; tiles];
                raw.set(tags::TILE_BYTE_COUNTS, Value::Long(sizes));
            })
        }

        #[test]
        fn the_image_size_does_not_size_the_output() {
            let limits = DecodeLimits::new().with_max_pixels(1_000_000);
            let jpeg = flat_jpeg(&[(16, 16)], 32);
            // One tile that covers the image, and a grid of tiles within the budget.
            let covering = tiled((4000, 2000), (4000, 2000), 1, &jpeg);
            assert_past_the_budget(decode::<Arw>(MIB, &covering, limits));
            let grid = tiled((4096, 4096), (512, 512), 64, &jpeg);
            assert_past_the_budget(decode::<Arw>(MIB, &grid, limits));

            // The product of these sides overflows once it is doubled.
            let side = u32::MAX as usize;
            let huge = tiled((side, side), (side, side), 1, &jpeg);
            assert_past_the_budget(decode::<Arw>(MIB, &huge, DecodeLimits::new()));
        }

        #[test]
        fn the_tile_size_does_not_size_the_tile() {
            let jpeg = flat_jpeg(&[(16, 16)], 32);
            let small = tiled((16, 16), (16, 16), 1, &jpeg);
            let image = decode::<Arw>(MIB, &small, DecodeLimits::new()).unwrap();
            assert_eq!(image.data, [1 << 13; 16 * 16]);

            for side in [100_000, u32::MAX as usize] {
                let data = tiled((16, 16), (side, side), 1, &jpeg);
                assert_past_the_budget(decode::<Arw>(MIB, &data, DecodeLimits::new()));
            }
            // Within the budget, the tile still needs the data to fill it.
            let data = tiled((16, 16), (16_384, 16_384), 1, &jpeg);
            assert!(matches!(
                decode::<Arw>(MIB, &data, DecodeLimits::new()),
                Err(RawError::Format(_))
            ));
        }

        /// A tile past the grid would leave a negative width to copy.
        #[test]
        fn tiles_past_the_grid_are_refused() {
            let jpeg = flat_jpeg(&[(16, 16)], 32);
            for tiles in [1, 3, 5, 1000] {
                let data = tiled((20, 20), (16, 16), tiles, &jpeg);
                assert!(
                    matches!(
                        decode::<Arw>(MIB, &data, DecodeLimits::new()),
                        Err(RawError::Format(_))
                    ),
                    "{tiles} tiles"
                );
            }
            let data = tiled((20, 20), (16, 16), 4, &jpeg);
            let image = decode::<Arw>(MIB, &data, DecodeLimits::new()).unwrap();
            assert_eq!(image.data, [1 << 13; 20 * 20]);
        }

        #[test]
        fn a_lossless_strip_is_held_to_the_budget_and_to_its_data() {
            let jpeg = flat_jpeg(&[(16, 16)], 32);
            let strip = |size| {
                sub_ifd_raw("SONY", size, &jpeg, |raw, offset| {
                    raw.set(tags::COMPRESSION, Value::Short(vec![7]));
                    raw.set(tags::STRIP_OFFSETS, long(offset));
                    raw.set(tags::STRIP_BYTE_COUNTS, long(jpeg.len()));
                })
            };
            let limits = DecodeLimits::new().with_max_image_bytes(1 << 20);
            assert_past_the_budget(decode::<Arw>(MIB, &strip((4000, 2000)), limits));
            assert!(matches!(
                decode::<Arw>(MIB, &strip((16_384, 16_384)), DecodeLimits::new()),
                Err(RawError::Format(_))
            ));
        }

        /// Each tile fails in the lossless JPEG decoder, which used to panic.
        #[test]
        fn a_damaged_lossless_tile_is_malformed() {
            // Exactly one bit for each sample, so any cut leaves too few.
            let jpeg = flat_jpeg(&[(16, 16)], 32);
            let scan_end = jpeg.len() - 2;
            let whole = tiled((16, 16), (16, 16), 1, &jpeg);
            assert!(decode::<Arw>(MIB, &whole, DecodeLimits::new()).is_ok());

            let mut tiles: Vec<Vec<u8>> = (1..scan_end).map(|n| jpeg[..n].to_vec()).collect();
            tiles.push(vec![0xFF, 0xD8, 0xFF, 0xC4]);
            tiles.push(vec![0xFF, 0xD8, 0xFF, 0xC4, 0xFF, 0xFF]);
            // The table's one symbol becomes a difference of 255 bits.
            let mut category = jpeg.clone();
            let sos = jpeg.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
            category[sos - 1] = 0xFF;
            tiles.push(category);

            for tile in tiles {
                let data = tiled((16, 16), (16, 16), 1, &tile);
                let result = decode::<Arw>(MIB, &data, DecodeLimits::new());
                assert!(
                    matches!(result, Err(RawError::Format(_))),
                    "{} bytes: {result:?}",
                    tile.len()
                );
            }
        }

        /// Uncompressed and lossy data hold every sample they stand for, so the
        /// file pays for them. The caller's budget still applies.
        #[test]
        fn stored_samples_are_held_to_the_budget() {
            for (compression, bytes) in [(1, 4 * MIB), (32767, 2 * MIB)] {
                let samples = vec![0; bytes];
                let data = sub_ifd_raw("SONY", (2048, 1024), &samples, |raw, offset| {
                    raw.set(tags::COMPRESSION, Value::Short(vec![compression]));
                    raw.set(tags::STRIP_OFFSETS, long(offset));
                    raw.set(tags::STRIP_BYTE_COUNTS, long(bytes));
                    raw.set(tags::SONY_TONE_CURVE, Value::Short(vec![0; 4]));
                });
                let parsed = peak_of(|| {
                    rawshift_image_arw::ArwFile::parse(std::io::Cursor::new(&data)).map(drop)
                });
                parsed.0.unwrap();
                let limits = DecodeLimits::new().with_max_pixels(1_000_000);
                assert_past_the_budget(decode::<Arw>(parsed.1 + MIB, &data, limits));
                assert!(Arw::decode(&data, &DecodeLimits::new()).is_ok());
            }
        }
    }

    #[cfg(feature = "nef-decode")]
    mod nef {
        use rawshift_image_nef::{Nef, NefFile};

        use super::*;

        fn unpacked(size: (usize, usize), stated: usize, samples: &[u8]) -> Vec<u8> {
            sub_ifd_raw("NIKON CORPORATION", size, samples, |raw, offset| {
                raw.set(tags::COMPRESSION, Value::Short(vec![1]));
                raw.set(tags::STRIP_OFFSETS, long(offset));
                raw.set(tags::STRIP_BYTE_COUNTS, long(stated));
            })
        }

        #[test]
        fn the_image_size_does_not_size_the_output() {
            // The strip has the size of the image, but only in its byte count.
            let stated = 20_000 * 20_000 * 2;
            let data = unpacked((20_000, 20_000), stated, &[0; 16]);
            assert_past_the_budget(decode::<Nef>(MIB, &data, DecodeLimits::new()));
            // With the budget for it, the missing data is what fails.
            let limits = DecodeLimits::new().with_max_pixels(1 << 30);
            assert!(matches!(
                decode::<Nef>(MIB, &data, limits),
                Err(RawError::Parse(_))
            ));
        }

        #[test]
        fn stored_samples_are_held_to_the_budget() {
            let data = unpacked((2048, 1024), 4 * MIB, &vec![0; 4 * MIB]);
            let parsed = peak_of(|| NefFile::parse(std::io::Cursor::new(&data)).map(drop));
            parsed.0.unwrap();
            let limits = DecodeLimits::new().with_max_pixels(1_000_000);
            assert_past_the_budget(decode::<Nef>(parsed.1 + MIB, &data, limits));
            assert!(Nef::decode(&data, &DecodeLimits::new()).is_ok());
        }
    }

    #[cfg(feature = "cr2-decode")]
    mod cr2 {
        use rawshift_image_cr2::Cr2;

        use super::*;

        fn cr2(jpeg: &[u8]) -> Vec<u8> {
            write(jpeg, |offset| {
                let mut ifd0 = Ifd::new();
                ifd0.set(tags::MAKE, Value::Ascii("Canon".to_owned()));
                let mut raw = Ifd::new();
                raw.set(tags::COMPRESSION, Value::Short(vec![6]));
                raw.set(tags::STRIP_OFFSETS, long(offset));
                raw.set(tags::STRIP_BYTE_COUNTS, long(jpeg.len()));
                let mut other = Ifd::new();
                other.set(tags::COMPRESSION, Value::Short(vec![6]));
                vec![ifd0, other.clone(), other, raw]
            })
        }

        #[test]
        fn the_frame_size_does_not_size_the_output() {
            let data = cr2(&flat_jpeg(&[(u16::MAX, u16::MAX)], 32));
            assert_past_the_budget(decode::<Cr2>(MIB, &data, DecodeLimits::new()));
            // Within the budget, the frame still needs the data to fill it.
            let data = cr2(&flat_jpeg(&[(16_384, 16_384)], 32));
            assert!(matches!(
                decode::<Cr2>(MIB, &data, DecodeLimits::new()),
                Err(RawError::Format(_))
            ));
        }

        /// 256 KiB that do hold 2048 x 1024 samples, which take 4 MiB.
        #[test]
        fn a_stream_that_expands_is_held_to_the_budget() {
            let data = cr2(&flat_jpeg(&[(2048, 1024)], MIB / 4));
            let limits = DecodeLimits::new().with_max_pixels(1_000_000);
            assert_past_the_budget(decode::<Cr2>(MIB, &data, limits));
            let image = Cr2::decode(&data, &DecodeLimits::new()).unwrap();
            assert_eq!((image.width(), image.height()), (2048, 1024));
        }

        /// The budget is checked against the first frame header.
        #[test]
        fn a_second_frame_does_not_replace_the_checked_one() {
            let data = cr2(&flat_jpeg(&[(16, 16), (2048, 1024)], MIB / 4));
            let limits = DecodeLimits::new().with_max_pixels(1_000_000);
            assert!(matches!(
                decode::<Cr2>(MIB, &data, limits),
                Err(RawError::Format(_))
            ));
        }
    }
}

#[cfg(feature = "cr3-decode")]
mod cr3 {
    use std::io::{Cursor, Read};

    use rawshift_image_core::ImageDecoder;
    use rawshift_image_cr3::{Cr3, Cr3File};

    use super::*;

    fn make_box(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let size = (8 + body.len()) as u32;
        [&size.to_be_bytes(), &ty[..], body].concat()
    }

    /// The body of a box that starts with a version and flags of 0.
    fn fields(values: &[u32]) -> Vec<u8> {
        let values = values.iter().flat_map(|value| value.to_be_bytes());
        [0; 4].into_iter().chain(values).collect()
    }

    /// What the `CMP1` box of a crafted file states.
    #[derive(Debug, Clone, Copy)]
    struct Shape {
        size: (u32, u32),
        tile_width: u32,
        version: u16,
        levels: u8,
    }

    impl Shape {
        /// One tile of codec version `0x100`, transformed `levels` times.
        fn new(size: (u32, u32), levels: u8) -> Self {
            Self {
                size,
                tile_width: size.0,
                version: 0x100,
                levels,
            }
        }

        fn tiles(&self) -> usize {
            self.size.0.div_ceil(self.tile_width) as usize
        }

        fn subbands(&self) -> usize {
            3 * usize::from(self.levels) + 1
        }

        fn header_size(&self) -> usize {
            let record = if self.version == 0x200 { 20 } else { 12 };
            self.tiles() * (record + 4 * (12 + record * self.subbands()))
        }

        /// Sensor data with `subband` bytes for each subband. All bits are set, which reads
        /// as runs of 0, and that is the middle of the range. A map reads as quantisers of 0.
        fn flat(&self, subband: usize) -> Vec<u8> {
            let v2 = self.version == 0x200;
            let plane = subband * self.subbands();
            let map = if v2 {
                // One bit for each quantiser.
                let (width, height) = self.size;
                (width.div_ceil(16) * height.div_ceil(4)).div_ceil(8)
            } else {
                0
            };
            let tile = map as usize + 4 * plane;
            let mut data = Vec::new();
            let mut record = |kind: u32, size: usize, fields: &[u32]| {
                let marker = if v2 { 0xFF10 } else { 0xFF00 } | kind;
                let words = [marker << 16 | (4 + 4 * fields.len() as u32), size as u32];
                let words = words.iter().chain(fields);
                data.extend(words.flat_map(|word| word.to_be_bytes()));
            };
            for index in 0..self.tiles() as u32 {
                if v2 {
                    record(1, tile, &[index << 16 | 0x4000, map, 0]);
                } else {
                    record(1, tile, &[index << 16]);
                }
                for index in 0..4 {
                    record(2, plane, &[index << 28 | 1 << 27]);
                    for band in 0..self.subbands() as u32 {
                        if v2 {
                            record(3, subband, &[band << 28, 1, 0]);
                        } else {
                            record(3, subband, &[band << 28]);
                        }
                    }
                }
            }
            assert_eq!(data.len(), self.header_size());
            data.resize(data.len() + self.tiles() * tile, 0xFF);
            data
        }

        /// A CR3 with one track of this shape, which states `size` bytes of data at the end
        /// of the file. That holds `data`.
        fn file(&self, size: u32, data: &[u8]) -> Vec<u8> {
            let (width, height) = self.size;
            let mut cmp1 = vec![0; 4];
            cmp1.extend((u32::from(self.version) << 16).to_be_bytes());
            for side in [width, height, self.tile_width, height] {
                cmp1.extend(side.to_be_bytes());
            }
            // 14 bits, four planes, the levels, and the size of the header.
            cmp1.extend([14, 0x40, self.levels, 0]);
            cmp1.extend((self.header_size() as u32).to_be_bytes());
            let build = |offset: usize| {
                let entry = [vec![0; 82], make_box(b"CMP1", &cmp1)].concat();
                let stsd = [fields(&[1]), make_box(b"CRAW", &entry)].concat();
                let stbl = [
                    make_box(b"stsd", &stsd),
                    make_box(b"stsz", &fields(&[size, 1])),
                    make_box(b"stco", &fields(&[1, offset as u32])),
                ]
                .concat();
                let minf = make_box(b"minf", &make_box(b"stbl", &stbl));
                let trak = make_box(b"trak", &make_box(b"mdia", &minf));
                let ftyp = make_box(b"ftyp", b"crx \0\0\0\x01crx isom");
                [ftyp, make_box(b"moov", &trak)].concat()
            };
            let mut file = build(build(0).len());
            file.extend(data);
            file
        }
    }

    #[track_caller]
    fn decode_at_the_smallest_budget(name: &str, data: &[u8]) -> RawImage {
        let open = |limits| {
            Cr3File::parse(Cursor::new(data))
                .unwrap()
                .with_limits(limits)
        };
        super::decode_at_the_smallest_budget(name, open, Cr3File::decode_raw)
    }

    #[test]
    fn the_image_size_does_not_size_the_output() {
        let limits = DecodeLimits::new();
        let shape = |side| Shape::new((side, side), 0);
        let data = shape(65_534).flat(8);
        let size = data.len() as u32;
        let huge = shape(65_534).file(size, &data);
        let error = within(MIB, || Cr3::decode(&huge, &limits)).unwrap_err();
        assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");

        // Within the budget, the data ends in the first rows. They take a few rows of
        // memory, and the image would take 512 MiB.
        let large = shape(16_384).file(size, &data);
        let error = within(8 * MIB, || Cr3::decode(&large, &limits)).unwrap_err();
        assert!(matches!(error, RawError::Format(_)), "{error}");
    }

    #[test]
    fn a_stated_data_size_does_not_size_a_buffer() {
        let shape = Shape::new((2048, 1024), 0);
        let data = shape.file(u32::MAX, &shape.flat(8));
        let error = within(MIB, || Cr3::decode(&data, &DecodeLimits::new())).unwrap_err();
        assert!(matches!(error, RawError::Parse(_)), "{error}");
    }

    /// A few KiB that do hold 2048 x 1024 samples, which take 4 MiB.
    #[test]
    fn data_that_expands_is_held_to_the_budget() {
        for (levels, subband) in [(0, 8 << 10), (3, 4 << 10)] {
            let shape = Shape::new((2048, 1024), levels);
            let data = shape.flat(subband);
            let file = shape.file(data.len() as u32, &data);
            let decode = |limits| Cr3::decode(&file, &limits);
            for limits in [
                DecodeLimits::new().with_max_pixels(1_000_000),
                DecodeLimits::new().with_max_image_bytes(4 * MIB),
            ] {
                let error = within(MIB, || decode(limits)).unwrap_err();
                assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
            }
        }
    }

    /// The budget holds all that the decoder takes, rows and tables included, whatever the
    /// shape of the image.
    #[test]
    fn a_decode_stays_within_the_smallest_budget_that_admits_it() {
        let v2 = |size| Shape {
            version: 0x200,
            ..Shape::new(size, 3)
        };
        let tiles = |size, tile_width, levels| Shape {
            tile_width,
            ..Shape::new(size, levels)
        };
        for (name, shape, subband) in [
            ("smallest RAW", Shape::new((44, 44), 0), 64),
            ("smallest C-RAW", v2((44, 44)), 64),
            ("wide C-RAW 0x100", Shape::new((16_384, 44), 3), 256),
            ("wide C-RAW 0x200", v2((16_384, 44)), 256),
            ("tall C-RAW 0x100", Shape::new((44, 16_384), 3), 8 << 10),
            ("tall C-RAW 0x200", v2((44, 16_384)), 8 << 10),
            ("two tiles", tiles((6288, 400), 3144, 3), 1 << 10),
            ("372 tiles of RAW", tiles((16_368, 44), 44, 0), 64),
            ("372 tiles of C-RAW", tiles((16_368, 44), 44, 3), 64),
            ("large RAW", Shape::new((8192, 5464), 0), 8 << 10),
            ("large C-RAW", v2((8192, 5464)), 8 << 10),
        ] {
            let data = shape.flat(subband);
            let file = shape.file(data.len() as u32, &data);
            let image = decode_at_the_smallest_budget(name, &file);
            assert_eq!((image.width(), image.height()), shape.size, "{name}");
            assert!(image.data.iter().all(|sample| *sample == 1 << 13), "{name}");
        }
    }

    #[test]
    fn camera_files_stay_within_the_smallest_budget_that_admits_them() {
        for path in [
            "Canon/Canon_EOS_M50/EOS_M50_RAW.CR3",
            "Canon/Canon_EOS_M50/EOS_M50_CRAW.CR3",
            "Canon/Canon_EOS_R6/EOS_R6_RAW.CR3",
            "Canon/Canon_EOS_R6/EOS_R6_CRAW_crop.CR3",
        ] {
            let Some(mut file) = common::open_fixture(path) else {
                return;
            };
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            decode_at_the_smallest_budget(path, &data);
        }
    }
}

#[cfg(feature = "crw-decode")]
mod crw {
    use std::io::{Cursor, Read};

    use rawshift_image::formats::RawFile;
    use rawshift_image_core::ImageDecoder;
    use rawshift_image_crw::{Crw, CrwFile};

    use super::*;

    /// A CIFF block of values by tag.
    fn block(values: &[(u16, &[u8])]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut entries = (values.len() as u16).to_le_bytes().to_vec();
        for (tag, value) in values {
            entries.extend(tag.to_le_bytes());
            entries.extend((value.len() as u32).to_le_bytes());
            entries.extend((data.len() as u32).to_le_bytes());
            data.extend(*value);
        }
        let directory = data.len() as u32;
        data.extend(entries);
        data.extend(directory.to_le_bytes());
        data
    }

    /// A CRW of `size` that states samples of `bits` and holds `raw`.
    fn file(size: (u16, u16), bits: u16, raw: &[u8]) -> Vec<u8> {
        let words = |values: &[u16]| -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect()
        };
        let table: Vec<u8> = [0, 0, 514, raw.len() as u32]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let properties = block(&[
            (0x1030, &words(&[118, 8, 8, 0, 0, bits])),
            (0x1031, &words(&[34, size.0, size.1, 1, 1, 0, 0, 0, 0])),
            (0x1835, &table),
        ]);
        let root = block(&[(0x2005, raw), (0x300B, &properties)]);
        let header = [b"II\x1a\0\0\0HEAPCCDR", &[0; 12][..]].concat();
        [header, root].concat()
    }

    /// Sensor data of the middle value for `pixels`, with the low bits set if it has any.
    fn flat(pixels: usize, bits: u16) -> Vec<u8> {
        // In table 0, the code of a first difference of 0 bits, and the one of a block that
        // has no more values.
        const BLOCK: (u32, u32) = (0b11110_111111011, 14);
        let mut raw = vec![0xFF; if bits == 12 { pixels / 4 } else { 0 }];
        raw.extend([0; 514]);
        let (mut buffer, mut count) = (0, 0);
        for _ in 0..pixels / 64 {
            buffer = buffer << BLOCK.1 | u64::from(BLOCK.0);
            count += BLOCK.1;
            while count >= 8 {
                count -= 8;
                raw.push((buffer >> count) as u8);
                if raw.last() == Some(&0xFF) {
                    raw.push(0);
                }
            }
        }
        raw.push((buffer << (8 - count)) as u8);
        raw
    }

    #[track_caller]
    fn decode_at_the_smallest_budget(name: &str, data: &[u8]) -> RawImage {
        let open = |limits| {
            CrwFile::parse(Cursor::new(data))
                .unwrap()
                .with_limits(limits)
        };
        super::decode_at_the_smallest_budget(name, open, CrwFile::decode_raw)
    }

    #[test]
    fn the_image_size_does_not_size_the_output() {
        let limits = DecodeLimits::new();
        let raw = flat(1 << 16, 10);
        let huge = file((65_472, 65_472), 10, &raw);
        let error = within(MIB, || Crw::decode(&huge, &limits)).unwrap_err();
        assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");

        // Within the budget, but the data cannot hold it. The image would take 512 MiB.
        for bits in [10, 12] {
            let large = file((16_384, 16_384), bits, &raw);
            let error = within(MIB, || Crw::decode(&large, &limits)).unwrap_err();
            assert!(matches!(error, RawError::Format(_)), "{error}");
        }
    }

    #[test]
    fn data_that_expands_is_held_to_the_budget() {
        let data = file((2048, 1024), 10, &flat(2048 * 1024, 10));
        for limits in [
            DecodeLimits::new().with_max_pixels(1_000_000),
            DecodeLimits::new().with_max_image_bytes(4 * MIB),
        ] {
            let error = within(MIB, || Crw::decode(&data, &limits)).unwrap_err();
            assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
        }
    }

    #[test]
    fn a_decode_stays_within_the_smallest_budget_that_admits_it() {
        for size in [(64, 1), (8, 8), (32_768, 2), (2, 32_768), (4096, 3072)] {
            for (bits, value) in [(10, 512), (12, 512 * 4 + 3)] {
                let pixels = usize::from(size.0) * usize::from(size.1);
                let name = format!("{size:?} of {bits} bits");
                let data = file(size, bits, &flat(pixels, bits));
                let image = decode_at_the_smallest_budget(&name, &data);
                assert_eq!(image.data.len(), pixels, "{name}");
                assert!(image.data.iter().all(|sample| *sample == value), "{name}");
            }
        }
    }

    #[test]
    fn camera_files_stay_within_the_smallest_budget_that_admits_them() {
        for path in [
            "Canon/Canon_EOS_D30/EOS_D30.CRW",
            "Canon/Canon_EOS_10D/EOS_10D_table2.CRW",
            "Canon/Canon_PowerShot_G5/PowerShot_G5.CRW",
            "Canon/Canon_PowerShot_G6/PowerShot_G6.CRW",
        ] {
            let Some(mut file) = common::open_fixture(path) else {
                return;
            };
            let mut data = Vec::new();
            file.read_to_end(&mut data).unwrap();
            decode_at_the_smallest_budget(path, &data);
        }
    }

    /// The raw dump of CHDK has samples from the first byte on. These are the first of one
    /// with 10 bits and one with 12.
    #[test]
    fn chdk_dumps_are_refused_by_name() {
        for start in [
            [0x01, 0x08, 0x84, 0xF0, 0x08, 0x1E, 0xE0, 0x01],
            [0x00, 0x08, 0x08, 0x80, 0x80, 0x00, 0x00, 0x08],
        ] {
            let dump = start.repeat(1000);
            let error = CrwFile::parse(Cursor::new(&dump)).unwrap_err();
            assert!(error.to_string().contains("CHDK"), "{error}");
            let Err(error) = RawFile::open(Cursor::new(&dump)) else {
                panic!("opened a file without a signature");
            };
            assert!(error.is_unsupported(), "{error}");
            assert!(error.to_string().contains("CHDK"), "{error}");
        }
    }
}

#[cfg(feature = "avif-decode")]
mod avif {
    use gamut_isobmff::{IsoBmffImage, Item, Property, PropertyKind};
    use rawshift_image::formats::{
        AvifDecodeConfig, DecodeOptions, StandardFormat, decode_standard_image,
        decode_standard_image_with,
    };

    use super::*;

    /// An AVIF whose container declares `declared` and whose AV1 sequence
    /// header declares `coded`.
    fn avif(declared: (u32, u32), coded: (u16, u16)) -> Vec<u8> {
        // reduced_still_picture_header: profile 0, still, reduced, level 0,
        // 16-bit widths, the two sizes less one, then every tool off and 8-bit
        // 4:2:0 colour (AV1 5.5).
        let mut bits = vec![false, false, false, true, true];
        bits.extend([false; 5]);
        bits.extend([true; 8]);
        for side in [coded.0 - 1, coded.1 - 1] {
            bits.extend((0..16).rev().map(|bit| (side >> bit) & 1 == 1));
        }
        bits.extend([false; 6]);
        bits.extend([false; 8]);
        bits.push(true); // trailing bit
        let header: Vec<u8> = bits
            .chunks(8)
            .map(|byte| {
                byte.iter()
                    .enumerate()
                    .fold(0, |acc, (i, &bit)| acc | (u8::from(bit) << (7 - i)))
            })
            .collect();
        let mut payload = vec![0x0A, header.len() as u8];
        payload.extend(header);
        // A frame of one uniform tile, and otherwise zeros.
        payload.extend([0x32, 16, 0x10]);
        payload.extend([0; 15]);

        let item = Item::new(1, *b"av01")
            .with_properties(vec![
                Property::new(
                    true,
                    PropertyKind::CodecConfiguration {
                        kind: *b"av1C",
                        data: vec![0x81, 0x00, 0x0C, 0x00],
                    },
                ),
                Property::new(
                    false,
                    PropertyKind::ImageSpatialExtents {
                        width: declared.0,
                        height: declared.1,
                    },
                ),
            ])
            .with_payload(payload);
        IsoBmffImage::new(*b"avif", vec![*b"avif", *b"mif1", *b"miaf"], 1, vec![item])
            .to_bytes()
            .unwrap()
    }

    fn decode_within(limits: DecodeLimits, data: &[u8]) -> RawError {
        let options = DecodeOptions::Avif(AvifDecodeConfig { limits });
        within(MIB, || decode_standard_image_with(data, &options)).unwrap_err()
    }

    #[test]
    fn declared_size_is_refused_before_it_is_allocated() {
        let limits = DecodeLimits::new().with_max_pixels(1_000_000);
        let error = decode_within(limits, &avif((4000, 2000), (4000, 2000)));
        assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");

        let error = within(MIB, || {
            decode_standard_image(&avif((40_000, 2), (2, 2)), StandardFormat::Avif)
        })
        .unwrap_err();
        assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
    }

    /// A container that declares 2x2 does not hide the size the AV1 stream
    /// declares, which is what the decoder allocates for. A hardware decoder
    /// that takes the stream refuses it as the software one does.
    #[test]
    fn coded_size_is_refused_before_it_is_allocated() {
        let limits = DecodeLimits::new().with_max_pixels(1_000_000);
        let error = decode_within(limits, &avif((2, 2), (4000, 2000)));
        assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
        assert!(error.to_string().contains("AV1"), "{error}");
    }
}
