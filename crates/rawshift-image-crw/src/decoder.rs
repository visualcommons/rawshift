//! Canon CRW (CIFF) format decoder.
//!
//! CRW is Canon's older RAW format (before CR2), using the CIFF (Camera Image
//! File Format) container. This module provides detection and metadata
//! extraction. The sensor data is located but not decoded.
//!
//! ## CIFF Structure
//!
//! ```text
//! Header (26 bytes):
//!   [0..2]   byte order marker: "II" (LE) or "MM" (BE)
//!   [2..6]   header length, where the root block starts (26)
//!   [6..14]  "HEAPCCDR" signature
//!   [14..18] version
//!   [18..26] reserved
//! ```
//!
//! The root block runs to the end of the file. A block ends with the offset of
//! its directory, whose entries point back into the block. See
//! `references/canon-crw/README.md` for the sources.

use std::io::{Read, Seek, SeekFrom};
use std::marker::PhantomData;

use rawshift_image_core::image::{
    CfaPattern, Dimensions, Point, RawImage, Rect, white_level_from_bit_depth,
};
use rawshift_image_core::{FormatError, RawError, RawResult};

// ── CIFF signature ────────────────────────────────────────────────────────────

/// Expected signature at bytes 6..14 of a CRW file.
const CIFF_SIGNATURE: &[u8; 8] = b"HEAPCCDR";

/// Length of the header, and the least a header length field can state.
const CIFF_HEADER_SIZE: usize = 26;

// ── CIFF blocks ───────────────────────────────────────────────────────────────

/// Make and model, two consecutive NUL-terminated strings.
const TAG_MAKE_MODEL: u16 = 0x080A;
/// SensorInfo, a u16 array of the sensor size and the borders of the image area.
const TAG_SENSOR_INFO: u16 = 0x1031;
/// Sensor data.
const TAG_RAW_DATA: u16 = 0x2005;

/// Size of a directory entry.
const ENTRY_SIZE: usize = 10;
/// Deepest nesting of blocks followed.
const MAX_DEPTH: usize = 8;

fn crw_error(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Crw(message.into()))
}

/// The values of a CIFF file that the decoder uses, borrowed from the file.
#[derive(Default)]
struct CiffValues<'a> {
    make_model: Option<&'a [u8]>,
    sensor_info: Option<&'a [u8]>,
    /// Offset and size of the sensor data in the file.
    raw_data: Option<(usize, usize)>,
}

/// Walks the blocks of a CIFF file.
struct CiffReader<'a> {
    data: &'a [u8],
    little_endian: bool,
    /// Directory entries left to visit. Blocks may overlap, so without a bound a
    /// small file could nest its way to any amount of work.
    entries_left: usize,
    values: CiffValues<'a>,
}

impl<'a> CiffReader<'a> {
    fn u16(&self, at: usize) -> Option<u16> {
        let bytes = *self.data.get(at..)?.first_chunk()?;
        Some(if self.little_endian {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }

    fn u32(&self, at: usize) -> Option<usize> {
        let bytes = *self.data.get(at..)?.first_chunk()?;
        let value = if self.little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        };
        usize::try_from(value).ok()
    }

    /// Reads the block at `start..end` of the file and those nested in it, or
    /// returns `None` if its directory is out of bounds.
    ///
    /// A nested block or a value that is out of bounds is skipped.
    fn read_block(&mut self, start: usize, end: usize, depth: usize) -> Option<()> {
        let trailer = end.checked_sub(4).filter(|&trailer| trailer >= start)?;
        let directory = start.checked_add(self.u32(trailer)?)?;
        let first = directory.checked_add(2).filter(|&first| first <= trailer)?;
        let count = usize::from(self.u16(directory)?);
        if count * ENTRY_SIZE > trailer - first {
            return None;
        }
        for entry in (0..count).map(|i| first + i * ENTRY_SIZE) {
            self.entries_left = self.entries_left.checked_sub(1)?;
            let tag = self.u16(entry)?;
            // Bits 14 and 15 say where the value is.
            let (offset, size) = match tag >> 14 {
                0 => (
                    start.checked_add(self.u32(entry + 6)?)?,
                    self.u32(entry + 2)?,
                ),
                1 => (entry + 2, 8),
                _ => continue,
            };
            let Some(value_end) = offset.checked_add(size).filter(|&e| e <= trailer) else {
                continue;
            };
            let value = &self.data[offset..value_end];
            match tag & 0x3FFF {
                // Data types 0x2800 and 0x3000 are nested blocks.
                nested if matches!(nested & 0x3800, 0x2800 | 0x3000) => {
                    if depth < MAX_DEPTH {
                        // `None` only means that this block is malformed.
                        let _ = self.read_block(offset, value_end, depth + 1);
                    }
                }
                TAG_MAKE_MODEL => self.values.make_model = Some(value),
                TAG_SENSOR_INFO => self.values.sensor_info = Some(value),
                TAG_RAW_DATA => self.values.raw_data = Some((offset, size)),
                _ => {}
            }
        }
        Some(())
    }

    /// The sensor size and the image area from SensorInfo.
    fn sensor_area(&self, info: &[u8]) -> Option<(Dimensions, Rect)> {
        let value = |index: usize| {
            let bytes = *info.get(index * 2..)?.first_chunk()?;
            Some(u32::from(if self.little_endian {
                u16::from_le_bytes(bytes)
            } else {
                u16::from_be_bytes(bytes)
            }))
        };
        let size = Dimensions::new(value(1)?, value(2)?).ok()?;
        // The borders name the first and last column and row of the image.
        let area = || {
            let (left, top, right, bottom) = (value(5)?, value(6)?, value(7)?, value(8)?);
            if right >= size.width() || bottom >= size.height() {
                return None;
            }
            let width = right.checked_sub(left)? + 1;
            let height = bottom.checked_sub(top)? + 1;
            Rect::from_coords(left, top, width, height)
        };
        Some((size, area().unwrap_or(Rect::new(Point::ORIGIN, size))))
    }
}

/// Splits the make and model strings of tag `0x080a`.
fn split_make_model(value: &[u8]) -> (String, String) {
    let mut strings = value
        .split(|&byte| byte == 0)
        .map(|string| String::from_utf8_lossy(string).trim().to_string());
    let mut next = || strings.next().unwrap_or_default();
    (next(), next())
}

// ── Metadata ──────────────────────────────────────────────────────────────────

/// Metadata extracted from a Canon CRW / CIFF file.
#[derive(Debug, Clone)]
pub struct CrwMetadata {
    /// Camera make ("Canon").
    pub make: String,
    /// Camera model string (e.g. "Canon PowerShot G2").
    pub model: String,
    /// Full sensor dimensions.
    pub sensor_size: Dimensions,
    /// Active / crop area.
    pub active_area: Rect,
    /// Bits per sample. Assumed to be 12, which the file does not state.
    pub bit_depth: u8,
    /// CFA Bayer pattern (Canon cameras are typically RGGB).
    pub cfa_pattern: CfaPattern,
    /// Black-level values per CFA channel.
    pub black_levels: [u16; 4],
    /// White / saturation level.
    pub white_level: u16,
    /// Byte offset of the raw pixel data within the file.
    pub raw_data_offset: u64,
    /// Byte length of the raw pixel data.
    pub raw_data_size: u64,
}

// ── CrwFile ───────────────────────────────────────────────────────────────────

/// Parsed Canon CRW file.
pub struct CrwFile<R> {
    /// Extracted metadata (populated by [`CrwFile::parse`]).
    metadata: Option<CrwMetadata>,
    /// The reader type this file was parsed from.
    _reader: PhantomData<R>,
}

impl<R> std::fmt::Debug for CrwFile<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrwFile")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek> CrwFile<R> {
    /// Parse a Canon CRW file.
    ///
    /// Reads the file, validates the CIFF header, and walks its blocks for the
    /// camera, the sensor size, and the location of the sensor data.
    ///
    /// # Errors
    /// [`RawError::Format`] when the header or the root block is malformed, or
    /// the file states no sensor size.
    pub fn parse(mut reader: R) -> RawResult<Self> {
        reader.seek(SeekFrom::Start(0))?;
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;

        if data.len() < CIFF_HEADER_SIZE || !is_crw(&data) {
            return Err(crw_error("not a CRW file (CIFF signature mismatch)"));
        }
        let mut ciff = CiffReader {
            data: &data,
            little_endian: data[0] == b'I',
            entries_left: data.len() / ENTRY_SIZE,
            values: CiffValues::default(),
        };
        ciff.u32(2)
            .filter(|&start| start >= CIFF_HEADER_SIZE)
            .and_then(|start| ciff.read_block(start, data.len(), 0))
            .ok_or_else(|| crw_error("malformed root block"))?;

        let (sensor_size, active_area) = ciff
            .values
            .sensor_info
            .and_then(|info| ciff.sensor_area(info))
            .ok_or_else(|| crw_error("no valid sensor size (SensorInfo)"))?;
        let (make, model) = ciff
            .values
            .make_model
            .map(split_make_model)
            .unwrap_or_default();
        let (raw_data_offset, raw_data_size) = ciff.values.raw_data.unwrap_or_default();

        // The file does not state the depth; most bodies store 12 bits.
        let bit_depth: u8 = 12;
        let metadata = CrwMetadata {
            make,
            model,
            sensor_size,
            active_area,
            bit_depth,
            cfa_pattern: CfaPattern::Rggb,
            black_levels: [0u16; 4],
            white_level: white_level_from_bit_depth(bit_depth),
            raw_data_offset: raw_data_offset as u64,
            raw_data_size: raw_data_size as u64,
        };

        Ok(CrwFile {
            metadata: Some(metadata),
            _reader: PhantomData,
        })
    }

    /// Return the extracted metadata, if available.
    pub fn metadata(&self) -> Option<&CrwMetadata> {
        self.metadata.as_ref()
    }

    /// Extract the embedded JPEG thumbnail.
    ///
    /// CRW thumbnail extraction from CIFF heap is not yet implemented.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Decode the raw image data.
    ///
    /// The sensor data needs a Canon-specific decompressor, which is not
    /// implemented. This method returns [`RawError::Unsupported`] until it is.
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        Err(RawError::Unsupported(
            "CRW pixel decode is not yet implemented".to_string(),
        ))
    }
}

// ── Detection ─────────────────────────────────────────────────────────────────

/// Detect whether raw bytes represent a Canon CRW (CIFF) file.
///
/// A CRW file begins with a two-byte endianness marker (`II` or `MM`),
/// followed by the header length, and the string `HEAPCCDR` at bytes 6–13.
pub fn is_crw(data: &[u8]) -> bool {
    matches!(data.get(..2), Some(b"II" | b"MM")) && data.get(6..14) == Some(CIFF_SIGNATURE)
}

// ── ExtractMetadata impl ──────────────────────────────────────────────────────

impl<R: Read + Seek> rawshift_image_core::ExtractMetadata for CrwFile<R> {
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
                bit_depth: m.map(|x| x.bit_depth).unwrap_or(12),
                black_levels: m
                    .map(|x| x.black_levels.iter().map(|&v| v as u32).collect())
                    .unwrap_or_default(),
                white_level: m.map(|x| x.white_level as u32),
                default_crop_origin: m.map(|x| (x.active_area.origin.x, x.active_area.origin.y)),
                default_crop_size: m
                    .map(|x| (x.active_area.size.width(), x.active_area.size.height())),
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

    // ── is_crw ────────────────────────────────────────────────────────────

    fn make_crw_magic(little_endian: bool) -> Vec<u8> {
        let mut data = Vec::new();
        if little_endian {
            data.extend(b"II");
            data.extend(26u32.to_le_bytes());
        } else {
            data.extend(b"MM");
            data.extend(26u32.to_be_bytes());
        }
        data.extend(CIFF_SIGNATURE);
        data.resize(CIFF_HEADER_SIZE, 0);
        data
    }

    fn u16_bytes(little_endian: bool, value: u16) -> [u8; 2] {
        if little_endian {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    }

    fn u32_bytes(little_endian: bool, value: usize) -> [u8; 4] {
        let value = value as u32;
        if little_endian {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    }

    /// Builds one CIFF block from its tags and values.
    fn block(little_endian: bool, values: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let mut heap = Vec::new();
        let mut entries = Vec::new();
        for (tag, value) in values {
            entries.extend(u16_bytes(little_endian, *tag));
            if tag & 0x4000 != 0 {
                entries.extend(value);
            } else {
                entries.extend(u32_bytes(little_endian, value.len()));
                entries.extend(u32_bytes(little_endian, heap.len()));
                heap.extend(value);
            }
        }
        let directory = heap.len();
        heap.extend(u16_bytes(little_endian, values.len() as u16));
        heap.extend(entries);
        heap.extend(u32_bytes(little_endian, directory));
        heap
    }

    fn sensor_info(values: [u16; 9]) -> Vec<u8> {
        sensor_info_in(true, values)
    }

    fn sensor_info_in(little_endian: bool, values: [u16; 9]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|&v| u16_bytes(little_endian, v))
            .collect()
    }

    /// A CRW laid out like a camera's: SensorInfo and the model in nested blocks.
    fn make_crw(info: Vec<u8>) -> Vec<u8> {
        make_crw_in(true, info)
    }

    fn make_crw_in(little_endian: bool, info: Vec<u8>) -> Vec<u8> {
        let block = |values: &[_]| block(little_endian, values);
        let camera = block(&[(TAG_MAKE_MODEL, b"Canon\0Canon EOS D60\0".to_vec())]);
        let properties = block(&[(0x2807, camera), (0x300B, block(&[(0x1031, info)]))]);
        let mut data = make_crw_magic(little_endian);
        data.extend(block(&[
            (TAG_RAW_DATA, vec![0xAA; 40]),
            (0x300A, properties),
            (0x5834, vec![0; 8]),
        ]));
        data
    }

    fn parse(data: Vec<u8>) -> RawResult<CrwFile<Cursor<Vec<u8>>>> {
        CrwFile::parse(Cursor::new(data))
    }

    #[test]
    fn test_is_crw_little_endian() {
        let data = make_crw_magic(true);
        assert!(is_crw(&data), "LE CRW magic should be detected");
    }

    #[test]
    fn test_is_crw_big_endian() {
        let data = make_crw_magic(false);
        assert!(is_crw(&data), "BE CRW magic should be detected");
    }

    #[test]
    fn test_is_crw_wrong_signature() {
        let mut data = make_crw_magic(true);
        // Corrupt the HEAPCCDR signature
        data[6] = b'X';
        assert!(!is_crw(&data), "corrupted signature should not be detected");
    }

    #[test]
    fn test_is_crw_wrong_byte_order_marker() {
        let mut data = make_crw_magic(true);
        data[0] = 0x00;
        data[1] = 0x00;
        assert!(
            !is_crw(&data),
            "bad byte-order marker should not be detected"
        );
    }

    #[test]
    fn test_is_crw_too_short() {
        let data = vec![0x49u8, 0x49, 0x01, 0x00, 0x00, 0x00, b'H', b'E'];
        assert!(!is_crw(&data), "8-byte buffer is too short to be CRW");
    }

    #[test]
    fn test_is_crw_accepts_any_header_length() {
        let mut data = make_crw_magic(true);
        data[2..6].copy_from_slice(&32u32.to_le_bytes());
        assert!(is_crw(&data), "the header length is not a type field");
    }

    #[test]
    fn test_is_crw_all_zeros() {
        let data = vec![0u8; 26];
        assert!(!is_crw(&data));
    }

    // ── CrwMetadata construction ──────────────────────────────────────────

    #[test]
    fn test_crw_metadata_fields() {
        let meta = CrwMetadata {
            make: "Canon".to_string(),
            model: "Canon PowerShot G2".to_string(),
            sensor_size: Dimensions::new(2272, 1704).unwrap(),
            active_area: Rect::from_coords(0, 0, 2272, 1704).unwrap(),
            bit_depth: 12,
            cfa_pattern: CfaPattern::Rggb,
            black_levels: [0; 4],
            white_level: 4095,
            raw_data_offset: 0,
            raw_data_size: 0,
        };

        assert_eq!(meta.make, "Canon");
        assert_eq!(meta.model, "Canon PowerShot G2");
        assert_eq!(meta.sensor_size.width(), 2272);
        assert_eq!(meta.bit_depth, 12);
        assert_eq!(meta.cfa_pattern, CfaPattern::Rggb);
        assert_eq!(meta.white_level, 4095);
    }

    // ── CrwFile::parse on non-CRW data ────────────────────────────────────

    #[test]
    fn test_parse_non_crw_returns_error() {
        let data = vec![0u8; 64];
        let cursor = Cursor::new(data);
        let result = CrwFile::parse(cursor);
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Crw(_)))),
            "non-CRW data should produce CrwError"
        );
    }

    #[test]
    fn test_parse_jpeg_magic_returns_error() {
        // JPEG magic (FF D8 FF) should be rejected
        let mut data = vec![0u8; 64];
        data[0] = 0xFF;
        data[1] = 0xD8;
        data[2] = 0xFF;
        let cursor = Cursor::new(data);
        let result = CrwFile::parse(cursor);
        assert!(matches!(result, Err(RawError::Format(FormatError::Crw(_)))));
    }

    // ── CrwFile::parse on a CIFF file ─────────────────────────────────────

    #[test]
    fn test_parse_reads_nested_blocks() {
        for little_endian in [true, false] {
            let info = sensor_info_in(little_endian, [18, 3152, 2068, 0, 0, 72, 16, 3143, 2063]);
            let data = make_crw_in(little_endian, info);
            let file = parse(data.clone()).unwrap();
            let meta = file.metadata().unwrap();
            assert_eq!(
                (meta.make.as_str(), meta.model.as_str()),
                ("Canon", "Canon EOS D60")
            );
            assert_eq!(meta.sensor_size, Dimensions::new(3152, 2068).unwrap());
            assert_eq!(
                meta.active_area,
                Rect::from_coords(72, 16, 3072, 2048).unwrap()
            );
            let start = meta.raw_data_offset as usize;
            assert_eq!(meta.raw_data_size, 40);
            assert_eq!(data[start..start + 40], [0xAA; 40]);
        }
    }

    #[test]
    fn test_parse_ignores_borders_outside_the_sensor() {
        for borders in [[0, 0, 100, 49], [60, 0, 50, 49], [0, 0, 99, 50]] {
            let [left, top, right, bottom] = borders;
            let info = sensor_info([18, 100, 50, 0, 0, left, top, right, bottom]);
            let file = parse(make_crw(info)).unwrap();
            let area = file.metadata().unwrap().active_area;
            assert_eq!(area, Rect::from_coords(0, 0, 100, 50).unwrap());
        }
    }

    #[test]
    fn test_parse_without_sensor_size_is_an_error() {
        for info in [vec![], sensor_info([18, 0, 2068, 0, 0, 0, 0, 0, 0])] {
            let result = parse(make_crw(info));
            assert!(matches!(result, Err(RawError::Format(FormatError::Crw(_)))));
        }
    }

    #[test]
    fn test_parse_truncated_file_never_panics() {
        let data = make_crw(sensor_info([18, 100, 50, 0, 0, 0, 0, 99, 49]));
        assert!(parse(data.clone()).is_ok());
        for length in 0..data.len() {
            assert!(parse(data[..length].to_vec()).is_err(), "{length} bytes");
        }
    }

    /// Every entry of the root block names all of it but a few trailing bytes, so
    /// each level reads the same thousand entries again. Unbounded, this would
    /// not finish.
    #[test]
    fn test_parse_bounds_blocks_that_contain_themselves() {
        const ENTRIES: u16 = 1000;
        let directory = 2 + u32::from(ENTRIES) * 10;
        let mut data = make_crw_magic(true);
        data.extend(ENTRIES.to_le_bytes());
        for i in 0..u32::from(ENTRIES) {
            data.extend(0x300Au16.to_le_bytes());
            // Any four of the trailing zeros put the directory at offset zero.
            data.extend((directory + 4 * (1 + i % 8)).to_le_bytes());
            data.extend(0u32.to_le_bytes());
        }
        data.extend([0; 4 * 9]);
        assert!(parse(data).is_err());
    }

    // ── decode_raw stub ───────────────────────────────────────────────────

    #[test]
    fn test_decode_raw_is_unsupported() {
        let info = sensor_info([18, 100, 50, 0, 0, 0, 0, 99, 49]);
        let result = parse(make_crw(info)).unwrap().decode_raw();
        assert!(matches!(result, Err(RawError::Unsupported(_))));
    }
}
