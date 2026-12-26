//! Canon CR3 format decoder.
//!
//! This module provides parsing for Canon CR3 (Canon Raw version 3) files,
//! which use the ISOBMFF (ISO Base Media File Format) container — the same
//! container as MP4/MOV/HEIF files.
//!
//! ## Format Structure
//!
//! CR3 is an ISOBMFF container with the following key boxes:
//! - `ftyp`: File type box with brand `crx ` or `crx2`
//! - `moov`: Movie box containing metadata
//!   - `uuid` (Canon UUID): Canon-specific metadata containing CMT1/CMT2/CMT3/CMT4
//!   - `trak`: Track boxes with raw data location info
//! - `mdat`: Media data box containing the actual CRX-compressed raw pixel data
//!
//! ## CRX Codec
//!
//! The actual raw pixel data uses Canon's proprietary CRX codec (lossless or lossy).
//! This implementation fully extracts metadata but stubs the pixel decode, returning
//! a clear error indicating that CRX decoding is not yet implemented.

use std::io::{Read, Seek, SeekFrom};

use gamut_ifd::{IfdReader, Value};
use gamut_isobmff::{BoxReader, RawBox};
use tracing::instrument;

use rawshift_image_core::image::{
    CfaPattern, Dimensions, Point, RawImage, Rect, white_level_from_bit_depth,
};
use rawshift_image_core::{FormatError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use rawshift_image_ifd::tags;

// ── Canon UUID ────────────────────────────────────────────────────────────────

/// Canon-specific UUID: `{85c0b687-820f-11e0-8111-f4ce462b6a48}`.
/// Stored as raw bytes in the ISOBMFF uuid box.
const CANON_UUID: [u8; 16] = [
    0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48,
];

// ── Metadata ──────────────────────────────────────────────────────────────────

/// Metadata extracted from a Canon CR3 file.
#[derive(Debug, Clone)]
pub struct Cr3Metadata {
    /// Camera manufacturer (typically "Canon")
    pub make: String,
    /// Camera model (e.g., "Canon EOS R5")
    pub model: String,
    /// Full sensor dimensions, when a track declares them
    pub sensor_size: Option<Dimensions>,
    /// Active/crop area (the full sensor), when its size is known
    pub active_area: Option<Rect>,
    /// Bits per sample (typically 14)
    pub bit_depth: u8,
    /// CFA pattern (Bayer arrangement; Canon defaults to RGGB)
    pub cfa_pattern: CfaPattern,
    /// Black level values (per CFA channel)
    pub black_levels: [u16; 4],
    /// White/saturation level
    pub white_level: u16,
    /// Byte offset to the raw CRX data in the file
    pub raw_data_offset: u64,
    /// Size of the raw CRX data in bytes
    pub raw_data_size: u64,
}

/// The most of a file that is read to find its `moov` box.
///
/// Canon writes `moov` right after `ftyp`, ahead of the image data, and it holds
/// well under a megabyte. The cap keeps a file without one from being read whole.
const MAX_HEADER_BYTES: u64 = 16 * 1024 * 1024;

/// How much of a file is read first; doubled until `moov` fits.
const FIRST_READ_BYTES: u64 = 256 * 1024;

// ── CR3 detection ─────────────────────────────────────────────────────────────

/// Return `true` if `data` starts with an ISOBMFF `ftyp` box whose major brand
/// is `crx ` or `crx2`, identifying the file as a Canon CR3.
pub fn is_cr3(data: &[u8]) -> bool {
    if data.len() < 12 {
        return false;
    }
    // Bytes 4-7 must be "ftyp"; bytes 8-11 are the major brand
    &data[4..8] == b"ftyp" && (&data[8..12] == b"crx " || &data[8..12] == b"crx2")
}

// ── CR3 file parser ───────────────────────────────────────────────────────────

/// Parsed Canon CR3 file.
pub struct Cr3File<R> {
    reader: R,
    metadata: Option<Cr3Metadata>,
}

impl<R> std::fmt::Debug for Cr3File<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cr3File")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek> Cr3File<R> {
    /// Parse a Canon CR3 file.
    ///
    /// Reads the ISOBMFF container, validates the CR3 brand, and extracts all
    /// available metadata (Make, Model, dimensions, CFA pattern, raw data location).
    #[instrument(skip(reader), name = "Cr3File::parse")]
    pub fn parse(mut reader: R) -> RawResult<Self> {
        // Read enough bytes for CR3 detection
        let mut magic = [0u8; 12];
        reader.read_exact(&mut magic)?;
        if !is_cr3(&magic) {
            return Err(RawError::Format(FormatError::Cr3(
                "Not a CR3 file: ftyp brand is not crx /crx2".to_string(),
            )));
        }
        reader.seek(SeekFrom::Start(0))?;

        // Determine total file size
        let file_size = reader.seek(SeekFrom::End(0))?;
        reader.seek(SeekFrom::Start(0))?;

        let mut cr3 = Cr3File {
            reader,
            metadata: None,
        };

        cr3.parse_isobmff(file_size)?;
        Ok(cr3)
    }

    /// Get extracted metadata.
    pub fn metadata(&self) -> Option<&Cr3Metadata> {
        self.metadata.as_ref()
    }

    /// Attempt to decode the raw image.
    /// Extract the embedded JPEG thumbnail.
    ///
    /// CR3 thumbnail extraction from ISOBMFF tracks is not yet implemented.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Decode the raw image data.
    ///
    /// CR3 uses Canon's proprietary CRX codec; full decoding is not yet
    /// implemented. This method always returns an informative error.
    #[instrument(skip(self), name = "Cr3File::decode_raw")]
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        Err(RawError::Format(FormatError::Cr3(
            "CRX codec not yet implemented; metadata extraction only".to_string(),
        )))
    }

    /// Read the start of the file up to the end of its `moov` box and extract
    /// the metadata.
    ///
    /// gamut-isobmff walks a slice that holds each box whole, so the read grows
    /// until `moov` fits instead of taking in the image data behind it.
    fn parse_isobmff(&mut self, file_size: u64) -> RawResult<()> {
        let readable = file_size.min(MAX_HEADER_BYTES);
        let mut head = Vec::new();
        let mut target = FIRST_READ_BYTES;
        loop {
            target = target.min(readable);
            self.reader
                .by_ref()
                .take(target - head.len() as u64)
                .read_to_end(&mut head)?;
            let whole_file = target == file_size;

            let mut boxes = BoxReader::new(&head);
            while let Some(Ok(b)) = boxes.next() {
                // A box of size 0 runs to the end of the slice, so one that ends
                // there is only known to be whole once the slice is the file.
                if &b.ty == b"moov" && (whole_file || boxes.remaining() > 0) {
                    self.metadata = Some(parse_moov(b.body));
                    return Ok(());
                }
            }

            if target == readable {
                return Err(RawError::Format(FormatError::Cr3(if whole_file {
                    "No moov box found in CR3 file".to_string()
                } else {
                    format!("No moov box found in the first {MAX_HEADER_BYTES} bytes of CR3 file")
                })));
            }
            target *= 2;
        }
    }
}

// ── Box contents ──────────────────────────────────────────────────────────────

/// The boxes directly inside `data`, ending at the first malformed one.
fn child_boxes(data: &[u8]) -> impl Iterator<Item = RawBox<'_>> {
    BoxReader::new(data).map_while(|b| {
        b.inspect_err(|e| tracing::warn!("CR3: skipping the rest of a box list: {e}"))
            .ok()
    })
}

/// The body of the first `ty` box directly inside `data`.
fn child<'a>(data: &'a [u8], ty: &[u8; 4]) -> Option<&'a [u8]> {
    child_boxes(data).find(|b| &b.ty == ty).map(|b| b.body)
}

/// The big-endian `u32` at `offset`.
fn be_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..)?.first_chunk::<4>()?;
    Some(u32::from_be_bytes(*bytes))
}

/// Extract the metadata a `moov` body holds: the camera from the Canon `uuid`
/// box, and the raw data location from the track boxes.
fn parse_moov(moov: &[u8]) -> Cr3Metadata {
    let camera = child_boxes(moov)
        .find(|b| b.user_type == Some(CANON_UUID))
        .and_then(|b| parse_cmt1(child(b.payload(), b"CMT1")?))
        .unwrap_or_default();

    // CR3 files have several tracks (JPEG preview, raw CRX, …); the raw one is
    // the largest.
    let raw = child_boxes(moov)
        .filter(|b| &b.ty == b"trak")
        .filter_map(|b| parse_trak(b.body))
        .filter(|track| track.size > 0)
        .reduce(|best, track| if track.size > best.size { track } else { best })
        .unwrap_or_default();

    let bit_depth: u8 = 14;
    Cr3Metadata {
        make: camera.make,
        model: camera.model,
        sensor_size: raw.sensor_size,
        active_area: raw.sensor_size.map(|size| Rect::new(Point::ORIGIN, size)),
        bit_depth,
        cfa_pattern: camera.cfa_pattern.unwrap_or(CfaPattern::Rggb),
        black_levels: [0, 0, 0, 0],
        white_level: white_level_from_bit_depth(bit_depth),
        raw_data_offset: raw.offset,
        raw_data_size: raw.size,
    }
}

/// What the `CMT1` box says about the camera.
#[derive(Default)]
struct Camera {
    make: String,
    model: String,
    cfa_pattern: Option<CfaPattern>,
}

/// Parse a `CMT1` body: a standalone TIFF stream whose offsets are relative to
/// its own start.
fn parse_cmt1(tiff: &[u8]) -> Option<Camera> {
    let mut reader = IfdReader::open(tiff).ok()?;
    let ifd0 = reader.read_ifd(reader.first_ifd_offset()).ok()?;
    let mut value = |tag| reader.value(ifd0.entry(tag)?).ok();
    let text = |value: Option<Value>| {
        value
            .and_then(|v| v.as_str().map(ifd::clean_ascii))
            .unwrap_or_default()
    };
    Some(Camera {
        make: text(value(tags::MAKE)),
        model: text(value(tags::MODEL)),
        cfa_pattern: match value(tags::CFA_PATTERN) {
            Some(Value::Byte(bytes)) => bytes
                .first_chunk::<4>()
                .and_then(|pattern| CfaPattern::from_array(*pattern)),
            _ => None,
        },
    })
}

/// Where a track's samples lie in the file.
#[derive(Default)]
struct Track {
    offset: u64,
    size: u64,
    sensor_size: Option<Dimensions>,
}

/// Parse a `trak` body, or `None` when it does not say where its samples are.
fn parse_trak(trak: &[u8]) -> Option<Track> {
    let mdia = child(trak, b"mdia")?;
    let stbl = child(child(mdia, b"minf")?, b"stbl")?;

    // Both chunk-offset boxes are FullBoxes: version and flags, an entry count,
    // then the offsets.
    let (offsets, wide) = match child(stbl, b"co64") {
        Some(co64) => (co64, true),
        None => (child(stbl, b"stco")?, false),
    };
    if be_u32(offsets, 4)? == 0 {
        return None;
    }
    let first = u64::from(be_u32(offsets, 8)?);
    let offset = if wide {
        first << 32 | u64::from(be_u32(offsets, 12)?)
    } else {
        first
    };

    Some(Track {
        offset,
        size: child(stbl, b"stsz").and_then(total_sample_size)?,
        sensor_size: child(stbl, b"stsd").and_then(sample_dimensions),
    })
}

/// The dimensions of the first (visual) sample entry of an `stsd` body.
fn sample_dimensions(stsd: &[u8]) -> Option<Dimensions> {
    // version(1) + flags(3) + entry_count(4), then the entries, which are boxes.
    if be_u32(stsd, 4)? == 0 {
        return None;
    }
    let entry = child_boxes(&stsd[8..]).next()?;
    // reserved(6) + data_reference_index(2) + pre_defined/reserved(16), then
    // width(2) + height(2).
    let packed = be_u32(entry.body, 24)?;
    Dimensions::new(packed >> 16, packed & 0xFFFF).ok()
}

/// The sum of the sample sizes an `stsz` body lists.
fn total_sample_size(stsz: &[u8]) -> Option<u64> {
    // version(1) + flags(3) + sample_size(4) + sample_count(4), then one size
    // per sample when `sample_size` is 0.
    let sample_size = be_u32(stsz, 4)?;
    let sample_count = be_u32(stsz, 8)?;
    if sample_size > 0 {
        return Some(u64::from(sample_size) * u64::from(sample_count));
    }
    let sizes = stsz[12..].as_chunks::<4>().0;
    Some(
        sizes
            .iter()
            .take(sample_count as usize)
            .map(|size| u64::from(u32::from_be_bytes(*size)))
            .sum(),
    )
}

// ── ExtractMetadata trait ─────────────────────────────────────────────────────

impl<R: Read + Seek> rawshift_image_core::ExtractMetadata for Cr3File<R> {
    fn extract_metadata(&self) -> rawshift_image_core::ImageMetadata {
        use rawshift_image_core::metadata::*;

        let m = self.metadata.as_ref();

        ImageMetadata {
            camera: CameraInfo {
                make: m.map(|x| x.make.clone()).unwrap_or_default(),
                model: m.map(|x| x.model.clone()).unwrap_or_default(),
                unique_camera_model: None,
                lens_make: None,
                lens_model: None,
                lens_info: None,
                serial_number: None,
            },
            exif: ExifInfo::default(),
            datetime: DateTimeInfo::default(),
            gps: GpsInfo::default(),
            dng_color: DngColorInfo::default(),
            dng_calibration: DngCalibrationInfo::default(),
            dng_profile: DngProfileInfo::default(),
            sony_lens_correction: SonyLensCorrection::default(),
            image: ImageInfo {
                orientation: None,
                bit_depth: m.map(|x| x.bit_depth).unwrap_or(14),
                black_levels: m
                    .map(|x| x.black_levels.iter().map(|&v| v as u32).collect())
                    .unwrap_or_default(),
                white_level: m.map(|x| x.white_level as u32),
                default_crop_origin: m
                    .and_then(|x| x.active_area)
                    .map(|a| (a.origin.x, a.origin.y)),
                default_crop_size: m
                    .and_then(|x| x.active_area)
                    .map(|a| (a.size.width(), a.size.height())),
            },
            xmp: None,
            icc_profile: None,
            exif_raw: None,
            makernote_raw: None,
            iptc_raw: None,
            c2pa: None,
            extra: Vec::new(),
        }
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // -------------------------------------------------------------------------
    // CR3 detection tests
    // -------------------------------------------------------------------------

    fn make_ftyp_box(brand: &[u8; 4]) -> Vec<u8> {
        // Minimal ftyp box: size(4) + type(4) + major_brand(4) + minor_version(4) + compat(4) = 20 bytes
        let mut data = Vec::with_capacity(20);
        data.extend_from_slice(&20u32.to_be_bytes()); // box size = 20
        data.extend_from_slice(b"ftyp"); // box type
        data.extend_from_slice(brand); // major brand
        data.extend_from_slice(&0u32.to_be_bytes()); // minor version
        data.extend_from_slice(brand); // compatible brand
        data
    }

    #[test]
    fn test_is_cr3_brand_crx_space() {
        let data = make_ftyp_box(b"crx ");
        assert!(is_cr3(&data), "Brand 'crx ' should be detected as CR3");
    }

    #[test]
    fn test_is_cr3_brand_crx2() {
        let data = make_ftyp_box(b"crx2");
        assert!(is_cr3(&data), "Brand 'crx2' should be detected as CR3");
    }

    #[test]
    fn test_is_cr3_non_cr3_brand() {
        let data = make_ftyp_box(b"mp41");
        assert!(!is_cr3(&data), "Brand 'mp41' must not be detected as CR3");
    }

    #[test]
    fn test_is_cr3_not_ftyp_box() {
        // Box type "moov" instead of "ftyp"
        let mut data = make_ftyp_box(b"crx ");
        data[4] = b'm';
        data[5] = b'o';
        data[6] = b'o';
        data[7] = b'v';
        assert!(
            !is_cr3(&data),
            "Non-ftyp box with crx brand must not be CR3"
        );
    }

    #[test]
    fn test_is_cr3_too_short() {
        let data = b"ftyp";
        assert!(
            !is_cr3(data),
            "Too-short buffer must not be detected as CR3"
        );
    }

    #[test]
    fn test_is_cr3_all_zeros() {
        let data = [0u8; 32];
        assert!(!is_cr3(&data), "All-zero bytes must not be CR3");
    }

    #[test]
    fn test_is_cr3_tiff_magic_not_cr3() {
        // A TIFF-style header should not match CR3
        let mut data = vec![0u8; 32];
        data[0] = b'I';
        data[1] = b'I';
        data[2] = 0x2A;
        data[3] = 0x00;
        assert!(!is_cr3(&data), "TIFF header must not be detected as CR3");
    }

    // -------------------------------------------------------------------------
    // Cr3Metadata struct field tests (no real file)
    // -------------------------------------------------------------------------

    #[test]
    fn test_cr3_metadata_fields() {
        let meta = Cr3Metadata {
            make: "Canon".to_string(),
            model: "Canon EOS R5".to_string(),
            sensor_size: Dimensions::new(8192, 5464).ok(),
            active_area: Rect::from_coords(0, 0, 8192, 5464),
            bit_depth: 14,
            cfa_pattern: CfaPattern::Rggb,
            black_levels: [512, 512, 512, 512],
            white_level: 16383,
            raw_data_offset: 2_097_152,
            raw_data_size: 50_000_000,
        };

        assert_eq!(meta.make, "Canon");
        assert_eq!(meta.model, "Canon EOS R5");
        let size = meta.sensor_size.unwrap();
        assert_eq!((size.width(), size.height()), (8192, 5464));
        assert_eq!(meta.bit_depth, 14);
        assert_eq!(meta.cfa_pattern, CfaPattern::Rggb);
        assert_eq!(meta.black_levels, [512, 512, 512, 512]);
        assert_eq!(meta.white_level, 16383);
        assert_eq!(meta.raw_data_offset, 2_097_152);
        assert_eq!(meta.raw_data_size, 50_000_000);
    }

    // -------------------------------------------------------------------------
    // parse() on non-CR3 data must return Cr3Error
    // -------------------------------------------------------------------------

    #[test]
    fn test_parse_non_cr3_returns_error() {
        // A TIFF file (not a CR3) should be rejected by parse()
        let mut data = vec![0u8; 32];
        data[0] = b'I';
        data[1] = b'I';
        data[2] = 0x2A;
        data[3] = 0x00;
        let cursor = Cursor::new(data);
        let result = Cr3File::parse(cursor);
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Cr3(_)))),
            "TIFF data should produce Cr3Error, got: {:?}",
            result.err()
        );
    }

    #[test]
    fn test_parse_empty_returns_error() {
        let cursor = Cursor::new(vec![]);
        let result = Cr3File::parse(cursor);
        assert!(result.is_err(), "Empty data should fail to parse as CR3");
    }

    #[test]
    fn test_parse_ftyp_only_returns_error() {
        // Valid CR3 ftyp box but no moov box — parse should fail with Cr3Error
        let data = make_ftyp_box(b"crx ");
        let cursor = Cursor::new(data);
        let result = Cr3File::parse(cursor);
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Cr3(_)))),
            "CR3 ftyp without moov should produce Cr3Error"
        );
    }

    // -------------------------------------------------------------------------
    // Container walk over synthetic files
    // -------------------------------------------------------------------------

    fn make_box(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut data = (8 + body.len() as u32).to_be_bytes().to_vec();
        data.extend_from_slice(ty);
        data.extend_from_slice(body);
        data
    }

    /// The fields after a FullBox's version and flags.
    fn full_box(ty: &[u8; 4], fields: &[u32], tail: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8; 4];
        body.extend(fields.iter().flat_map(|v| v.to_be_bytes()));
        body.extend_from_slice(tail);
        make_box(ty, &body)
    }

    fn make_trak(offsets: Vec<u8>, sizes: Vec<u8>, width: u16, height: u16) -> Vec<u8> {
        let mut entry = vec![0u8; 24];
        entry.extend_from_slice(&width.to_be_bytes());
        entry.extend_from_slice(&height.to_be_bytes());
        let stsd = full_box(b"stsd", &[1], &make_box(b"CRAW", &entry));
        let stbl = make_box(b"stbl", &[stsd, sizes, offsets].concat());
        make_box(b"trak", &make_box(b"mdia", &make_box(b"minf", &stbl)))
    }

    fn make_canon_uuid() -> Vec<u8> {
        let mut ifd0 = gamut_ifd::Ifd::new();
        ifd0.set(tags::MAKE, Value::Ascii("Canon".into()));
        ifd0.set(tags::MODEL, Value::Ascii("Canon EOS R5".into()));
        ifd0.set(tags::CFA_PATTERN, Value::Byte(vec![1, 0, 2, 1]));
        let cmt1 = gamut_ifd::write(&gamut_ifd::TiffFile::new(
            gamut_ifd::ByteOrder::LittleEndian,
            gamut_ifd::Variant::Classic,
            vec![ifd0],
        ))
        .unwrap();
        let mut body = CANON_UUID.to_vec();
        body.extend(make_box(b"CNCV", b"CanonCR3"));
        body.extend(make_box(b"CMT1", &cmt1));
        make_box(b"uuid", &body)
    }

    /// The Canon `uuid` box, a preview track, and a larger raw track.
    fn make_moov_body(raw_offsets: Vec<u8>) -> Vec<u8> {
        let preview = make_trak(
            full_box(b"stco", &[1, 4096], &[]),
            full_box(b"stsz", &[100, 1], &[]),
            1620,
            1080,
        );
        let raw = make_trak(
            raw_offsets,
            full_box(b"stsz", &[0, 2, 3000, 4000], &[]),
            8192,
            5464,
        );
        [make_canon_uuid(), preview, raw].concat()
    }

    fn parse(boxes: &[Vec<u8>]) -> RawResult<Cr3Metadata> {
        let mut data = make_ftyp_box(b"crx ");
        data.extend(boxes.concat());
        Cr3File::parse(Cursor::new(data)).map(|cr3| cr3.metadata().unwrap().clone())
    }

    #[test]
    fn reads_the_camera_and_the_largest_track() {
        let stco = full_box(b"stco", &[1, 0x0012_3456], &[]);
        let co64 = full_box(b"co64", &[1, 0x2, 0x0012_3456], &[]);
        for (offsets, expected) in [(stco, 0x0012_3456), (co64, 0x2_0012_3456)] {
            let moov = make_box(b"moov", &make_moov_body(offsets));
            let meta = parse(&[moov, make_box(b"mdat", &[0; 64])]).unwrap();

            assert_eq!(meta.make, "Canon");
            assert_eq!(meta.model, "Canon EOS R5");
            assert_eq!(meta.cfa_pattern, CfaPattern::Grbg);
            assert_eq!(meta.sensor_size, Dimensions::new(8192, 5464).ok());
            assert_eq!(meta.active_area, Rect::from_coords(0, 0, 8192, 5464));
            assert_eq!(meta.raw_data_offset, expected);
            assert_eq!(meta.raw_data_size, 7000);
        }
    }

    #[test]
    fn finds_moov_past_the_first_read_and_in_every_size_form() {
        let body = make_moov_body(full_box(b"stco", &[1, 512], &[]));
        let padding = make_box(b"free", &vec![0; FIRST_READ_BYTES as usize]);

        let mut large = 1u32.to_be_bytes().to_vec();
        large.extend_from_slice(b"moov");
        large.extend_from_slice(&(16 + body.len() as u64).to_be_bytes());
        large.extend_from_slice(&body);

        let mut to_end = make_box(b"moov", &body);
        to_end[..4].fill(0);

        for moov in [make_box(b"moov", &body), large, to_end] {
            let meta = parse(&[padding.clone(), moov]).unwrap();
            assert_eq!(meta.model, "Canon EOS R5");
            assert_eq!(meta.raw_data_size, 7000);
        }
    }

    #[test]
    fn a_to_end_moov_is_not_cut_at_the_first_read() {
        let mut body = make_box(b"free", &vec![0; FIRST_READ_BYTES as usize]);
        body.extend(make_moov_body(full_box(b"stco", &[1, 512], &[])));
        let mut moov = make_box(b"moov", &body);
        moov[..4].fill(0);
        assert_eq!(parse(&[moov]).unwrap().model, "Canon EOS R5");
    }

    #[test]
    fn a_moov_past_the_header_cap_is_refused() {
        let mdat = make_box(b"mdat", &vec![0; MAX_HEADER_BYTES as usize]);
        let moov = make_box(b"moov", &make_moov_body(full_box(b"stco", &[1, 512], &[])));
        let err = parse(&[mdat, moov]).unwrap_err().to_string();
        assert!(err.contains("in the first"), "{err}");
    }

    #[test]
    fn a_moov_cut_short_by_the_end_of_the_file_is_an_error() {
        let mut moov = make_box(b"moov", &make_moov_body(full_box(b"stco", &[1, 512], &[])));
        moov.pop();
        assert!(matches!(
            parse(&[moov]),
            Err(RawError::Format(FormatError::Cr3(_)))
        ));
    }

    /// Every truncation of a `moov` body, re-boxed so the walk reaches it, parses
    /// without panicking.
    #[test]
    fn truncated_box_contents_do_not_panic() {
        let body = make_moov_body(full_box(b"co64", &[1, 0, 512], &[]));
        for len in 0..body.len() {
            parse_moov(&body[..len]);
        }
        let stsd = full_box(b"stsd", &[1], &make_box(b"CRAW", &[0; 28]));
        let stsz = full_box(b"stsz", &[0, u32::MAX, 1, 2], &[]);
        for len in 0..stsd.len() - 8 {
            assert_eq!(sample_dimensions(&stsd[8..8 + len]), None);
        }
        for len in 0..stsz.len() - 8 {
            total_sample_size(&stsz[8..8 + len]);
        }
        assert_eq!(total_sample_size(&stsz[8..]), Some(3));
    }

    // -------------------------------------------------------------------------
    // decode_raw must return Cr3Error (CRX not implemented)
    // -------------------------------------------------------------------------

    #[test]
    fn test_decode_raw_returns_not_implemented() {
        // Build a minimal valid CR3 structure: ftyp + moov (with empty trak sub-structure)
        // so parse() succeeds, then decode_raw() should fail with Cr3Error.
        let ftyp = make_ftyp_box(b"crx ");

        // An empty moov holds no Canon uuid and no track, neither of which is
        // required for parse() to succeed.
        let mut file_data = ftyp;
        file_data.extend_from_slice(&make_box(b"moov", &[]));

        let cursor = Cursor::new(file_data);
        let mut cr3 = Cr3File::parse(cursor).expect("Should parse minimal CR3");
        let result = cr3.decode_raw();
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Cr3(_)))),
            "decode_raw must return Cr3Error for unimplemented CRX codec"
        );
    }
}
