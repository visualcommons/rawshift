//! C2PA manifest stores: read as opaque bytes, given space on encode, and never
//! carried from a source file into a new one.

use rawshift_image::core::ImageMetadata;
use rawshift_image::core::RgbImage;
use rawshift_image::formats::export::{EncodeOptions, OutputFormat};
use rawshift_image::formats::{
    EncodedImage, encode_rgb_image_to_vec, encode_rgb_image_with_report,
};

/// The smallest thing shaped like a store: one JUMBF box holding its own length.
const STORE: &[u8; 26] = b"\x00\x00\x00\x1ajumbopaque to rawshift";

fn image() -> RgbImage {
    let samples = (0..16 * 16 * 3).map(|v: u32| (v * 85) as u16).collect();
    RgbImage::new(16, 16, samples).unwrap()
}

/// Options for every compiled-in encoder that can reserve space, asking for `len`
/// bytes.
#[allow(unused_mut, unused_variables, clippy::vec_init_then_push)]
fn reserving(len: Option<usize>) -> Vec<EncodeOptions> {
    let mut all = Vec::new();
    #[cfg(feature = "png-encode")]
    all.push(EncodeOptions::png());
    #[cfg(feature = "webp-encode")]
    all.extend([EncodeOptions::webp_lossy(), EncodeOptions::webp_lossless()]);
    #[cfg(feature = "avif-encode")]
    all.push(EncodeOptions::avif());
    #[cfg(feature = "tiff-encode")]
    all.push(EncodeOptions::tiff());
    #[cfg(feature = "dng-encode")]
    all.push(EncodeOptions::dng());
    for options in &mut all {
        reserve(options, len);
    }
    all
}

/// Options for every compiled-in encoder of a format without C2PA support.
#[allow(unused_mut, clippy::vec_init_then_push)]
fn without_c2pa() -> Vec<EncodeOptions> {
    let mut all = Vec::new();
    #[cfg(feature = "jpeg-encode")]
    all.push(EncodeOptions::jpeg());
    #[cfg(feature = "jxl-encode")]
    all.push(EncodeOptions::jxl());
    all
}

#[allow(unused_variables)]
fn reserve(options: &mut EncodeOptions, len: Option<usize>) {
    match options {
        #[cfg(feature = "png-encode")]
        EncodeOptions::Png(c) => c.common.c2pa_reserve = len,
        #[cfg(feature = "jpeg-encode")]
        EncodeOptions::Jpeg(c) => c.common.c2pa_reserve = len,
        #[cfg(feature = "webp-encode")]
        EncodeOptions::WebP(c) => c.common.c2pa_reserve = len,
        #[cfg(feature = "avif-encode")]
        EncodeOptions::Avif(c) => c.common.c2pa_reserve = len,
        #[cfg(feature = "jxl-encode")]
        EncodeOptions::Jxl(c) => c.common.c2pa_reserve = len,
        #[cfg(feature = "tiff-encode")]
        EncodeOptions::Tiff(c) => c.common.c2pa_reserve = len,
        #[cfg(feature = "dng-encode")]
        EncodeOptions::Dng(c) => c.c2pa_reserve = len,
        _ => unreachable!("no other encoder"),
    }
}

/// The metadata of an encoded file, or `None` where its reader is not compiled in.
#[allow(unused_variables)]
fn read(format: OutputFormat, data: &[u8]) -> Option<ImageMetadata> {
    use rawshift_image::formats::{StandardFormat, read_standard_image_metadata};
    let standard = match format {
        OutputFormat::Png => StandardFormat::Png,
        OutputFormat::Jpeg => StandardFormat::Jpeg,
        OutputFormat::WebP => StandardFormat::WebP,
        OutputFormat::Jxl => StandardFormat::Jxl,
        OutputFormat::Tiff => StandardFormat::Tiff,
        OutputFormat::Avif if cfg!(feature = "avif-decode") => StandardFormat::Avif,
        OutputFormat::Avif => return None,
        OutputFormat::Dng => {
            #[cfg(feature = "dng-decode")]
            {
                use rawshift_image::formats::RawFile;
                let file = RawFile::open(std::io::Cursor::new(data.to_vec())).unwrap();
                return Some(file.metadata());
            }
            #[cfg(not(feature = "dng-decode"))]
            return None;
        }
    };
    Some(read_standard_image_metadata(data, standard))
}

fn bytes<'a>(data: &'a [u8], range: &std::ops::Range<u64>) -> &'a [u8] {
    &data[range.start as usize..range.end as usize]
}

/// Do a signer's last step: write [`STORE`] into the reserved range.
fn fill(format: OutputFormat, encoded: &mut EncodedImage) {
    let slot = encoded.c2pa.as_ref().unwrap();
    #[cfg(feature = "png-encode")]
    if format == OutputFormat::Png {
        let span = gamut_png::deconstruct(&encoded.data)
            .unwrap()
            .c2pa()
            .unwrap();
        assert_eq!(span.payload, slot.store);
        return gamut_png::fill_c2pa(&mut encoded.data, &span, STORE).unwrap();
    }
    let _ = format;
    encoded.data[slot.store.start as usize..slot.store.end as usize].copy_from_slice(STORE);
}

/// A signed file of each format, as far as rawshift can tell.
fn signed_files() -> Vec<(OutputFormat, Vec<u8>)> {
    reserving(Some(STORE.len()))
        .iter()
        .map(|options| {
            let mut encoded =
                encode_rgb_image_with_report(&image(), &ImageMetadata::default(), options).unwrap();
            fill(options.format(), &mut encoded);
            (options.format(), encoded.data)
        })
        .collect()
}

#[test]
fn a_reservation_is_zero_bytes_at_the_reported_range() {
    let len = 1000;
    for options in reserving(Some(len)) {
        let format = options.format();
        let EncodedImage { data, c2pa, .. } =
            encode_rgb_image_with_report(&image(), &ImageMetadata::default(), &options).unwrap();
        let slot = c2pa.unwrap();
        assert_eq!(bytes(&data, &slot.store), vec![0; len], "{format:?}");

        // Each range left out of the hash is the structure it is documented as.
        let excluded: Vec<&[u8]> = slot
            .hash_exclusions
            .iter()
            .map(|range| bytes(&data, range))
            .collect();
        let (store, count) = (&slot.store, len as u32);
        match (format, excluded.as_slice()) {
            (OutputFormat::Png, [chunk]) => {
                assert_eq!(chunk.len(), len + 12);
                assert_eq!(chunk[..4], count.to_be_bytes());
                assert_eq!(chunk[4..8], *b"caBX");
                assert_eq!(slot.hash_exclusions[0].start + 8, store.start);
            }
            (OutputFormat::WebP, [chunk]) => {
                assert_eq!(chunk.len(), len + 8);
                assert_eq!(chunk[..4], *b"C2PA");
                assert_eq!(chunk[4..8], count.to_le_bytes());
                assert_eq!(slot.hash_exclusions[0].end, store.end);
            }
            (OutputFormat::Tiff | OutputFormat::Dng, [count_field, _]) => {
                assert_eq!(*count_field, count.to_le_bytes());
                assert_eq!(slot.hash_exclusions[1], *store);
                assert_eq!(store.end, data.len() as u64);
            }
            (OutputFormat::Avif, []) => {}
            _ => panic!("{format:?}: {:?}", slot.hash_exclusions),
        }

        if let Some(metadata) = read(format, &data) {
            let unfilled = (format != OutputFormat::Avif).then(|| vec![0; len]);
            assert_eq!(metadata.c2pa, unfilled, "{format:?}");
        }
    }
}

#[test]
fn nothing_is_reserved_unless_asked_for() {
    for options in reserving(None) {
        let encoded =
            encode_rgb_image_with_report(&image(), &ImageMetadata::default(), &options).unwrap();
        assert_eq!(encoded.c2pa, None);
        if let Some(metadata) = read(options.format(), &encoded.data) {
            assert_eq!(metadata.c2pa, None, "{:?}", options.format());
        }
    }
}

#[test]
fn a_store_is_read_back_verbatim() {
    for (format, data) in signed_files() {
        if let Some(metadata) = read(format, &data) {
            assert_eq!(metadata.c2pa.as_deref(), Some(&STORE[..]), "{format:?}");
        }
    }
}

/// A signer may need less than it reserved: the AVIF slot is then longer than the
/// store, whose own header gives its length.
#[cfg(feature = "avif")]
#[test]
fn padding_after_an_avif_store_is_not_part_of_it() {
    let mut options = EncodeOptions::avif();
    reserve(&mut options, Some(STORE.len() + 100));
    let EncodedImage { mut data, c2pa, .. } =
        encode_rgb_image_with_report(&image(), &ImageMetadata::default(), &options).unwrap();
    let start = c2pa.unwrap().store.start as usize;
    data[start..start + STORE.len()].copy_from_slice(STORE);

    let metadata = read(OutputFormat::Avif, &data).unwrap();
    assert_eq!(metadata.c2pa.as_deref(), Some(&STORE[..]));
    let file = rawshift_image::formats::AvifFile::open(data).unwrap();
    assert_eq!(file.metadata().c2pa.as_deref(), Some(&STORE[..]));
}

#[test]
fn a_re_encode_drops_the_source_store() {
    let targets = [reserving(None), without_c2pa()].concat();

    for (from, source) in signed_files() {
        let Some(metadata) = read(from, &source) else {
            continue;
        };
        assert!(metadata.c2pa.is_some(), "{from:?}");
        for options in &targets {
            let to = options.format();
            let data = encode_rgb_image_to_vec(&image(), &metadata, options).unwrap();
            let copied = data.windows(STORE.len()).any(|window| window == STORE);
            assert!(!copied, "{from:?} to {to:?} copied the store");
            if let Some(written) = read(to, &data) {
                assert_eq!(written.c2pa, None, "{from:?} to {to:?}");
            }
        }
        // Reserving space for a new store does not bring the old one back.
        for options in reserving(Some(STORE.len())) {
            let encoded = encode_rgb_image_with_report(&image(), &metadata, &options).unwrap();
            let slot = encoded.c2pa.unwrap();
            assert_eq!(bytes(&encoded.data, &slot.store), [0; STORE.len()]);
        }
    }
}

#[test]
fn jpeg_and_jpeg_xl_refuse_a_reservation() {
    use rawshift_image::error::RawError;
    for mut options in without_c2pa() {
        reserve(&mut options, Some(1000));
        let error = encode_rgb_image_to_vec(&image(), &ImageMetadata::default(), &options)
            .expect_err("no C2PA support");
        assert!(matches!(error, RawError::Unsupported(_)), "{error}");
    }
}

#[test]
fn a_reservation_no_store_fits_is_refused() {
    use rawshift_image::error::{EncodeError, RawError};
    for options in reserving(Some(7)) {
        let error = encode_rgb_image_with_report(&image(), &ImageMetadata::default(), &options)
            .expect_err("7 bytes are too few");
        let RawError::Encode(EncodeError::Encoding { message, .. }) = &error else {
            panic!("{error}");
        };
        assert!(message.contains("at least 8 bytes"), "{message}");
    }
    for options in reserving(Some(8)) {
        encode_rgb_image_with_report(&image(), &ImageMetadata::default(), &options).unwrap();
    }
}
