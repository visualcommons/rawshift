//! Canon CRW (CIFF) format decoder.
//!
//! CRW is Canon's older RAW format (before CR2), using the CIFF (Camera Image
//! File Format) container. This module reads the container and the metadata, and
//! decodes the sensor data through [`compressed`].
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

use gamut_core::DecodeLimits;

use rawshift_image_core::image::{
    CfaPattern, Dimensions, Point, RawImage, Rect, white_level_from_bit_depth,
};
use rawshift_image_core::{FormatError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use rawshift_image_ifd::canon::{image_area, masked_area, measure_black};

use crate::compressed;
use crate::levels::{Properties, Words};

// ── CIFF signature ────────────────────────────────────────────────────────────

/// Expected signature at bytes 6..14 of a CRW file.
const CIFF_SIGNATURE: &[u8; 8] = b"HEAPCCDR";

/// Length of the header, and the least a header length field can state.
const CIFF_HEADER_SIZE: usize = 26;

// ── CIFF blocks ───────────────────────────────────────────────────────────────

/// Make and model, two consecutive NUL-terminated strings.
const TAG_MAKE_MODEL: u16 = 0x080A;
/// White balance presets, whose layout depends on the body.
const TAG_COLOR_INFO_1: u16 = 0x0032;
/// ShotInfo, a u16 array of camera settings.
const TAG_SHOT_INFO: u16 = 0x102A;
/// The white balance of the picture on early PowerShots.
const TAG_COLOR_INFO_2: u16 = 0x102C;
/// WhiteSample, a u16 array on a sample of a white area, with the bit depth.
const TAG_WHITE_SAMPLE: u16 = 0x1030;
/// SensorInfo, a u16 array of the sensor size and the borders of the image area and of the
/// masked area for measuring black.
const TAG_SENSOR_INFO: u16 = 0x1031;
/// White balance presets and black levels.
const TAG_COLOR_BALANCE: u16 = 0x10A9;
/// DecoderTable, a u32 array on the compression of the sensor data.
const TAG_DECODER_TABLE: u16 = 0x1835;
/// Sensor data.
const TAG_RAW_DATA: u16 = 0x2005;

/// Size of a directory entry.
const ENTRY_SIZE: usize = 10;
/// Deepest nesting of blocks followed.
const MAX_DEPTH: usize = 8;

pub(crate) fn crw_error(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Crw(message.into()))
}

/// The values of a CIFF file that the decoder uses, borrowed from the file.
#[derive(Default)]
struct CiffValues<'a> {
    make_model: Option<&'a [u8]>,
    sensor_info: Option<Words<'a>>,
    properties: Properties<'a>,
    compression: Option<Compression>,
    /// Offset and size of the sensor data in the file.
    raw_data: Option<(usize, usize)>,
}

/// How the sensor data is compressed, from DecoderTable.
#[derive(Debug, Clone, Copy)]
struct Compression {
    /// The number of the Huffman tables.
    table: u32,
    /// Bytes in front of the compressed stream. The low bits come before them.
    offset: usize,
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
            let words = Words {
                bytes: value,
                little_endian: self.little_endian,
            };
            match tag & 0x3FFF {
                // Data types 0x2800 and 0x3000 are nested blocks.
                nested if matches!(nested & 0x3800, 0x2800 | 0x3000) => {
                    if depth < MAX_DEPTH {
                        // `None` only means that this block is malformed.
                        let _ = self.read_block(offset, value_end, depth + 1);
                    }
                }
                TAG_MAKE_MODEL => self.values.make_model = Some(value),
                TAG_SENSOR_INFO => self.values.sensor_info = Some(words),
                TAG_SHOT_INFO => self.values.properties.shot_info = Some(words),
                TAG_COLOR_INFO_1 => self.values.properties.color_info_1 = Some(words),
                TAG_COLOR_INFO_2 => self.values.properties.color_info_2 = Some(words),
                TAG_COLOR_BALANCE => self.values.properties.color_balance = Some(words),
                TAG_WHITE_SAMPLE => self.values.properties.white_sample = Some(words),
                // Four values, and the second is not known.
                TAG_DECODER_TABLE if size >= 16 => {
                    self.values.compression = Some(Compression {
                        table: self.u32(offset)?.try_into().ok()?,
                        offset: self.u32(offset + 8)?,
                    });
                }
                TAG_RAW_DATA => self.values.raw_data = Some((offset, size)),
                _ => {}
            }
        }
        Some(())
    }
}

/// The sensor size, the image area, and the part of the sensor that is stated for measuring
/// black, from SensorInfo. A short one has no such part.
fn sensor_area(info: Words) -> Option<(Dimensions, Rect, Option<Rect>)> {
    let size = Dimensions::new(info.get(1)?.into(), info.get(2)?.into()).ok()?;
    let values: Vec<u32> = (0..13).map_while(|i| info.get(i)).map(u32::from).collect();
    if values.len() < 9 {
        return None;
    }
    let area = image_area(&values)
        .filter(|area| area.right() <= size.width() && area.bottom() <= size.height())
        .unwrap_or(Rect::new(Point::ORIGIN, size));
    Some((size, area, masked_area(&values)))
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
    /// The picture without the masked borders of the sensor, or the full sensor if the
    /// file states no area that fits it.
    pub active_area: Rect,
    /// Bits per sample: 10 if the file states it, and 12 in all others.
    pub bit_depth: u8,
    /// CFA Bayer pattern. It is RGGB in every file, which does not state it. The PowerShot
    /// Pro90 IS and G1 have complementary colours, which this cannot tell, and their sensor
    /// data does not decode.
    pub cfa_pattern: CfaPattern,
    /// Black level for each position of a 2x2 block. If the file states none, as those of
    /// PowerShots do not, this is 0 until [`CrwFile::decode_raw`] has measured it from the
    /// masked pixels.
    pub black_levels: [u16; 4],
    /// The highest value of `bit_depth`. The file states no white level.
    pub white_level: u16,
    /// The camera's response to neutral light, with green at 1, or `None` if the file does
    /// not state it. The EOS D30 and PowerShots do not for an automatic white balance.
    pub as_shot_neutral: Option<[f64; 3]>,
    /// Byte offset of the raw pixel data within the file.
    pub raw_data_offset: u64,
    /// Byte length of the raw pixel data.
    pub raw_data_size: u64,
}

// ── CrwFile ───────────────────────────────────────────────────────────────────

/// Parsed Canon CRW file.
pub struct CrwFile<R> {
    /// The whole file.
    data: Vec<u8>,
    /// Extracted metadata (populated by [`CrwFile::parse`]).
    metadata: Option<CrwMetadata>,
    /// The part of the sensor that the file states for measuring black.
    masked_area: Option<Rect>,
    compression: Option<Compression>,
    /// Whether the sensor has filters in complementary colours.
    complementary_filters: bool,
    limits: DecodeLimits,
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
    /// the file states no sensor size. A raw dump of CHDK, which may have the same
    /// extension, has no header and is refused like that.
    pub fn parse(mut reader: R) -> RawResult<Self> {
        reader.seek(SeekFrom::Start(0))?;
        let mut data = Vec::new();
        reader.read_to_end(&mut data)?;

        if data.len() < CIFF_HEADER_SIZE || !is_crw(&data) {
            return Err(crw_error(
                "no CIFF signature, so not a file that Canon firmware wrote. Raw dumps of CHDK \
                 share the extension .CRW, and are not supported",
            ));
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

        let (sensor_size, active_area, masked_area) = ciff
            .values
            .sensor_info
            .and_then(sensor_area)
            .ok_or_else(|| crw_error("no valid sensor size (SensorInfo)"))?;
        let (make, model) = ciff
            .values
            .make_model
            .map(split_make_model)
            .unwrap_or_default();
        let (raw_data_offset, raw_data_size) = ciff.values.raw_data.unwrap_or_default();

        let properties = ciff.values.properties;
        let bit_depth = properties.bit_depth();
        let metadata = CrwMetadata {
            make,
            model,
            sensor_size,
            active_area,
            bit_depth,
            cfa_pattern: CfaPattern::Rggb,
            black_levels: properties.black_levels().unwrap_or_default(),
            white_level: white_level_from_bit_depth(bit_depth),
            as_shot_neutral: properties.as_shot_neutral(),
            raw_data_offset: raw_data_offset as u64,
            raw_data_size: raw_data_size as u64,
        };

        let compression = ciff.values.compression;
        let complementary_filters = properties.has_complementary_filters();
        Ok(CrwFile {
            data,
            metadata: Some(metadata),
            masked_area,
            compression,
            complementary_filters,
            limits: DecodeLimits::new(),
            _reader: PhantomData,
        })
    }

    /// Return the extracted metadata, if available.
    pub fn metadata(&self) -> Option<&CrwMetadata> {
        self.metadata.as_ref()
    }

    /// Holds a later [`decode_raw`](Self::decode_raw) to `limits`.
    ///
    /// The byte budget covers all that `decode_raw` holds at once: the samples and the
    /// tables for decoding. It does not cover the file, which is already read.
    /// The default is 32768 pixels per side and 2^28 pixels, with no byte budget.
    #[must_use]
    pub fn with_limits(mut self, limits: DecodeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Extract the embedded JPEG thumbnail.
    ///
    /// CRW thumbnail extraction from CIFF heap is not yet implemented.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Decode the raw image data into a [`RawImage`], masked borders included.
    ///
    /// If the file states no black level, this measures it from the masked pixels, and
    /// [`metadata`](Self::metadata) has it from then on. It stays 0 if no masked region is
    /// large and even enough.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for the complementary colours of the PowerShot Pro90 IS and
    /// G1, [`RawError::LimitExceeded`] for an image past the [limits](Self::with_limits), and
    /// [`RawError::Format`] for data that is cut short or malformed.
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        let metadata = self
            .metadata
            .as_mut()
            .ok_or_else(|| crw_error("metadata not extracted"))?;
        if self.complementary_filters {
            return Err(RawError::Unsupported(
                "CRW with cyan, yellow, magenta, and green filters".to_string(),
            ));
        }
        let compression = self
            .compression
            .ok_or_else(|| crw_error("the file does not state how its data is compressed"))?;
        let size = metadata.sensor_size;
        check_budget(size, self.limits)?;

        let data = ifd::read_range(
            &self.data,
            metadata.raw_data_offset,
            metadata.raw_data_size as usize,
        )?;
        // Two bits of each pixel.
        let low_size = match metadata.bit_depth {
            12 => size.width() as usize * size.height() as usize / 4,
            _ => 0,
        };
        let (low_bits, stream) = data
            .split_at_checked(low_size)
            .and_then(|(low_bits, rest)| Some((low_bits, rest.get(compression.offset..)?)))
            .ok_or_else(|| crw_error("the sensor data is too short for the sensor"))?;
        let low_bits = (low_size > 0).then_some(low_bits);
        let samples = compressed::decode(size, compression.table, stream, low_bits)?;

        // PowerShots write zeros, which stand for nothing.
        if metadata.black_levels == [0; 4]
            && let Some(level) = measure_black(
                &samples,
                size,
                self.masked_area,
                metadata.active_area,
                metadata.white_level,
            )
        {
            metadata.black_levels = [level; 4];
        }

        Ok(RawImage::builder(
            size,
            metadata.active_area,
            metadata.bit_depth,
            metadata.cfa_pattern,
        )
        .black_levels(metadata.black_levels)
        .white_level(metadata.white_level)
        .data(samples)
        .build())
    }
}

/// Holds everything that a decode of a sensor of `size` takes at once to `limits`: the
/// samples and the tables.
fn check_budget(size: Dimensions, limits: DecodeLimits) -> RawResult<()> {
    let (width, height) = (size.width(), size.height());
    ifd::check_budget("CRW decode", width, height, limits)?;
    // The sides come from 16-bit values.
    let bytes = u64::from(width) * u64::from(height) * 2 + compressed::MEMORY as u64;
    if limits.admits_bytes(bytes) {
        return Ok(());
    }
    Err(RawError::LimitExceeded {
        context: "CRW decode",
        reason: format!("{width}x{height} takes {bytes} bytes, past the budget"),
    })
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
            dng_color: DngColorInfo {
                as_shot_neutral: m.and_then(|x| x.as_shot_neutral),
                ..DngColorInfo::default()
            },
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
            ..Default::default()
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
            as_shot_neutral: None,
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

    // ── decode_raw ────────────────────────────────────────────────────────

    /// A CRW of `width` x `height` samples of `bits` and their upper 10 bits, with all low
    /// bits set.
    fn make_picture(
        little_endian: bool,
        width: u16,
        height: u16,
        bits: u16,
    ) -> (Vec<u8>, Vec<u16>) {
        let values = compressed::tests::picture(usize::from(width) * usize::from(height));
        let info = [34, width, height, 1, 1, 8, 2, width - 1, height - 1];
        let white_sample = [118, 8, 8, 0, 0, bits];
        let data = make_sensor(little_endian, &info, &white_sample, &values);
        (data, values)
    }

    /// A CRW with SensorInfo and WhiteSample as given, and with `values` as the upper 10 bits
    /// of the samples. All low bits are set.
    fn make_sensor(
        little_endian: bool,
        info: &[u16],
        white_sample: &[u16],
        values: &[u16],
    ) -> Vec<u8> {
        let block = |values: &[_]| block(little_endian, values);
        let words = |values: &[u16]| -> Vec<u8> {
            let bytes = values.iter().map(|&value| u16_bytes(little_endian, value));
            bytes.flatten().collect()
        };
        let long = |values: [usize; 4]| -> Vec<u8> {
            let bytes = values.iter().map(|&value| u32_bytes(little_endian, value));
            bytes.flatten().collect()
        };
        let low_size = match white_sample[5] {
            12 => values.len() / 4,
            _ => 0,
        };
        let mut raw = vec![0xFF; low_size];
        raw.extend([0; 514]);
        raw.extend(compressed::tests::encode(1, info[1].into(), values));

        let properties = block(&[
            (TAG_SENSOR_INFO, words(info)),
            (TAG_WHITE_SAMPLE, words(white_sample)),
            (TAG_DECODER_TABLE, long([1, 0, 514, raw.len()])),
        ]);
        let mut data = make_crw_magic(little_endian);
        data.extend(block(&[(TAG_RAW_DATA, raw), (0x300B, properties)]));
        data
    }

    /// Decodes a sensor of 64x300 whose samples have `value` as their upper 10 bits, and
    /// returns its black levels. The picture starts at `left` and row 8, SensorInfo ends with
    /// `mask`, the borders of the masked area, and WhiteSample states `black` for 12 `bits`.
    fn black(
        value: impl Fn(usize, usize) -> u16,
        left: u16,
        mask: &[u16],
        bits: u16,
        black: [u16; 4],
    ) -> [u16; 4] {
        let values: Vec<u16> = (0..64 * 300).map(|i| value(i % 64, i / 64)).collect();
        let mut info = vec![34, 64, 300, 1, 1, left, 8, 63, 299];
        info.extend(mask);
        let mut white_sample = vec![0; 59];
        white_sample[5] = bits;
        white_sample[55..].copy_from_slice(&black);
        let mut file = parse(make_sensor(true, &info, &white_sample, &values)).unwrap();

        assert_eq!(file.metadata().unwrap().black_levels, black);
        let image = file.decode_raw().unwrap();
        let samples = values.iter().map(|&value| match bits {
            12 => value << 2 | 3,
            _ => value,
        });
        assert!(samples.eq(image.data.iter().copied()));
        let area = Rect::from_coords(left.into(), 8, 64 - u32::from(left), 292).unwrap();
        assert_eq!(image.active_area(), area);
        // The metadata has the level from then on, and a second decode gives the same.
        let levels = *image.black_levels();
        assert_eq!(file.metadata().unwrap().black_levels, levels);
        assert_eq!(file.decode_raw().unwrap().black_levels(), &levels);
        levels
    }

    /// Noise of up to 2 around `level`.
    fn dark(level: u16, x: usize, y: usize) -> u16 {
        level - 2 + ((x * 31 + y * 17) % 5) as u16
    }

    /// A sensor with masked columns on both sides of a lit one, left of a picture that starts
    /// at column 24.
    fn masked_sensor(x: usize, y: usize) -> u16 {
        match x {
            0..12 => dark(32, x, y),
            16..20 => dark(40, x, y),
            _ => 200 + (x * 5 + y) as u16,
        }
    }

    #[test]
    fn black_that_is_not_stated_is_measured() {
        let mask = [16, 8, 19, 299];
        // Four times the value, and the low bits.
        assert_eq!(black(masked_sensor, 24, &mask, 12, [0; 4]), [163; 4]);
        assert_eq!(black(masked_sensor, 24, &mask, 10, [0; 4]), [40; 4]);
        // Without a stated area that is usable, the outer half of the left border.
        for mask in [&[][..], &[16, 8, 19], &[0; 4], &[16, 8, 19, 300]] {
            let levels = black(masked_sensor, 24, mask, 12, [0; 4]);
            assert_eq!(levels, [131; 4], "{mask:?}");
        }
    }

    #[test]
    fn black_that_is_stated_stays() {
        let stated = [127, 128, 129, 128];
        let mask = [16, 8, 19, 299];
        assert_eq!(black(masked_sensor, 24, &mask, 12, stated), stated);
    }

    #[test]
    fn black_stays_0_without_an_even_mask() {
        let mask = [16, 8, 19, 299];
        let none = [0; 4];
        let lit = |x: usize, y: usize| 200 + (x * 5 + y) as u16;
        assert_eq!(black(lit, 24, &mask, 12, none), none, "lit");
        let uneven = |x: usize, y: usize| dark(32, x, y) + 4 * x as u16;
        assert_eq!(black(uneven, 24, &mask, 12, none), none, "uneven columns");
        let uneven = |x: usize, y: usize| dark(32, x, y) + y as u16 / 16;
        assert_eq!(black(uneven, 24, &mask, 12, none), none, "uneven rows");

        let cap = |x, y| dark(32, x, y);
        assert_eq!(black(cap, 24, &mask, 12, none), [131; 4]);
        // No border, and one of a single usable column.
        for left in [0, 2] {
            assert_eq!(black(cap, left, &[], 12, none), none, "{left} columns");
        }
    }

    #[test]
    fn test_decode_raw() {
        for little_endian in [true, false] {
            for bits in [10, 12] {
                let (data, values) = make_picture(little_endian, 88, 32, bits);
                let image = parse(data).unwrap().decode_raw().unwrap();
                assert_eq!((image.width(), image.height()), (88, 32));
                assert_eq!(
                    image.active_area(),
                    Rect::from_coords(8, 2, 80, 30).unwrap()
                );
                assert_eq!(u16::from(image.bit_depth()), bits);
                assert_eq!(image.white_level(), (1 << bits) - 1);
                assert_eq!(image.black_levels(), &[0; 4]);
                let expected: Vec<u16> = match bits {
                    10 => values,
                    _ => values.iter().map(|value| value << 2 | 3).collect(),
                };
                assert!(image.data == expected, "{bits} bits");
            }
        }
    }

    #[test]
    fn test_decode_raw_without_a_decoder_table_is_an_error() {
        let info = sensor_info([18, 128, 64, 0, 0, 0, 0, 127, 63]);
        let result = parse(make_crw(info)).unwrap().decode_raw();
        assert!(matches!(result, Err(RawError::Format(FormatError::Crw(_)))));
    }

    #[test]
    fn test_decode_raw_refuses_complementary_filters() {
        let (mut data, _) = make_picture(true, 64, 64, 10);
        // Turns WhiteSample into the ColorInfo2 of a PowerShot G1.
        let at = data
            .windows(2)
            .rposition(|tag| tag == TAG_WHITE_SAMPLE.to_le_bytes())
            .unwrap();
        data[at..at + 2].copy_from_slice(&TAG_COLOR_INFO_2.to_le_bytes());
        let at = data
            .windows(4)
            .rposition(|sample| sample == [118, 0, 8, 0])
            .unwrap();
        data[at..at + 2].copy_from_slice(&1028u16.to_le_bytes());
        let error = parse(data).unwrap().decode_raw().unwrap_err();
        assert!(error.is_unsupported(), "{error}");
    }

    #[test]
    fn test_decode_raw_holds_to_the_limits() {
        let (data, _) = make_picture(true, 128, 64, 12);
        let decode = |limits| {
            parse(data.clone())
                .unwrap()
                .with_limits(limits)
                .decode_raw()
        };
        let bytes = 128 * 64 * 2 + compressed::MEMORY;
        assert!(decode(DecodeLimits::new().with_max_image_bytes(bytes)).is_ok());
        for limits in [
            DecodeLimits::new().with_max_image_bytes(bytes - 1),
            DecodeLimits::new().with_max_pixels(128 * 64 - 1),
        ] {
            assert!(matches!(
                decode(limits),
                Err(RawError::LimitExceeded { .. })
            ));
        }
    }

    #[test]
    fn test_decode_raw_of_a_damaged_file_never_panics() {
        let (data, _) = make_picture(true, 64, 16, 12);
        for at in 0..data.len() {
            for bit in 0..8 {
                let mut data = data.clone();
                data[at] ^= 1 << bit;
                if let Ok(mut file) = parse(data) {
                    let _ = file.decode_raw();
                }
            }
        }
    }

    /// A raw dump of CHDK is packed samples from the first byte on.
    #[test]
    fn test_parse_names_chdk() {
        let dump = [0x01, 0x08, 0x84, 0xF0, 0x07, 0x20].repeat(100);
        let error = parse(dump).unwrap_err();
        assert!(error.to_string().contains("CHDK"), "{error}");
    }
}
