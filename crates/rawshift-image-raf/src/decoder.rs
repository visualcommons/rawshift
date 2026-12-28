//! Fujifilm RAF format decoder.
//!
//! This module provides parsing for Fujifilm RAF (Raw Fujifilm) files.
//! RAF is Fujifilm's proprietary RAW format that embeds a JPEG preview
//! and raw sensor data within a custom container.
//!
//! ## Format Structure
//!
//! RAF files start with a 160-byte header that points to:
//! - An embedded JPEG preview containing EXIF metadata
//! - The RAF directory, with the sensor size and layout
//! - The sensor data block. On newer models it starts with a TIFF structure that
//!   describes the samples; on older ones the samples start directly.
//!
//! The header and the RAF directory are **big-endian**. See
//! `references/fujifilm-raf/README.md` for the sources.

use std::io::{Read, Seek};
use std::marker::PhantomData;

use gamut_core::DecodeLimits;
use gamut_ifd::{ByteOrder, IfdReader, Value};
use rawshift_image_core::image::{
    CfaPattern, Dimensions, Point, RawImage, Rect, XTransPattern, white_level_from_bit_depth,
};
use rawshift_image_core::{FormatError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use tracing::instrument;

use crate::compressed;

/// RAF magic bytes at the beginning of every Fujifilm RAF file.
const RAF_MAGIC: &[u8; 16] = b"FUJIFILMCCD-RAW ";

/// Size of the RAF file header in bytes.
pub const RAF_HEADER_SIZE: usize = 160;

/// Offset of the camera model string in the RAF header.
const MODEL_OFFSET: usize = 0x1C;
/// Length of the camera model string field.
const MODEL_LEN: usize = 32;
/// Header field: offset of the JPEG preview.
const JPEG_OFFSET_FIELD: usize = 0x54;
/// Header field: size of the JPEG preview.
const JPEG_SIZE_FIELD: usize = 0x58;
/// Header field: offset of the RAF directory.
const DIRECTORY_OFFSET_FIELD: usize = 0x5C;
/// Header field: offset of the sensor data block.
const SENSOR_OFFSET_FIELD: usize = 0x64;
/// Header field: size of the sensor data block.
const SENSOR_SIZE_FIELD: usize = 0x68;
/// Header field: compression, 2 for lossless and 3 for lossy. Not on old versions.
const COMPRESSION_FIELD: usize = 0x6C;

/// The most entries a RAF directory can have. Other readers stop here too.
const MAX_DIRECTORY_ENTRIES: u32 = 255;

/// Models known to pack samples of 12 bits with the lowest bits first. Others store the
/// highest bits of a 32-bit word first, and no known field tells which.
const LOW_BITS_FIRST: [&str; 1] = ["X-A1"];

/// How the samples are stored.
enum Storage<'a> {
    /// One sample per 16-bit word.
    Unpacked(&'a [u8]),
    /// Two samples in three bytes, the lowest bits first.
    Packed12(&'a [u8]),
    Compressed(&'a [u8]),
}

/// Tags of the TIFF structure in the sensor data block.
mod sensor_tags {
    /// Pointer to the IFD that holds the others.
    pub const RAW_IFD: u16 = 0xF000;
    pub const WIDTH: u16 = 0xF001;
    pub const HEIGHT: u16 = 0xF002;
    pub const BITS_PER_SAMPLE: u16 = 0xF003;
    pub const DATA_OFFSET: u16 = 0xF007;
    pub const DATA_SIZE: u16 = 0xF008;
    pub const BLACK_LEVEL: u16 = 0xF00A;
}

fn raf_error(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Raf(message.into()))
}

/// What the RAF directory says about the sensor.
#[derive(Debug, Default)]
struct RafDirectory {
    size: Option<Dimensions>,
    /// Where the picture starts on the sensor.
    crop_origin: Option<Point>,
    crop_size: Option<Dimensions>,
    /// The colour layout, which only X-Trans sensors have.
    xtrans: Option<XTransPattern>,
    /// Whether this is a Super CCD, whose rows run diagonally.
    diagonal: bool,
    /// Levels in the order green of the red rows, red, green of the blue rows, blue.
    black_levels: Option<[u16; 4]>,
}

impl RafDirectory {
    /// Reads the directory at the start of `data`, up to the first entry that is
    /// out of bounds.
    fn read(data: &[u8]) -> Self {
        let mut directory = Self::default();
        let Some((count, mut rest)) = data.split_first_chunk() else {
            return directory;
        };
        let count = u32::from_be_bytes(*count);
        if count > MAX_DIRECTORY_ENTRIES {
            return directory;
        }
        for _ in 0..count {
            let Some((&[t0, t1, l0, l1], after)) = rest.split_first_chunk() else {
                break;
            };
            let length = usize::from(u16::from_be_bytes([l0, l1]));
            let Some((value, after)) = after.split_at_checked(length) else {
                break;
            };
            directory.set(u16::from_be_bytes([t0, t1]), value);
            rest = after;
        }
        directory
    }

    fn set(&mut self, tag: u16, value: &[u8]) {
        // Sizes and positions have the vertical value first.
        let pair = |&[y0, y1, x0, x1]: &[u8; 4]| {
            let [x, y] = [[x0, x1], [y0, y1]].map(u16::from_be_bytes);
            (u32::from(x), u32::from(y))
        };
        let size = |value| {
            let (width, height) = pair(value);
            Dimensions::new(width, height).ok()
        };
        match (tag, value) {
            (0x0100, value) => self.size = value.first_chunk().and_then(size),
            (0x0110, value) => {
                self.crop_origin = value.first_chunk().map(|value| {
                    let (x, y) = pair(value);
                    Point::new(x, y)
                });
            }
            (0x0111, value) => self.crop_size = value.first_chunk().and_then(size),
            (0x0130, &[_, flags, ..]) => self.diagonal = flags & 8 == 0,
            // The layout from the last cell to the first.
            (0x0131, value) if value.len() == 36 => {
                let mut colors = value.iter().rev().map(|&color| color.min(2));
                self.xtrans = Some(XTransPattern {
                    cells: std::array::from_fn(|_| {
                        std::array::from_fn(|_| colors.next().unwrap_or_default())
                    }),
                });
            }
            // One set of levels, or two to average.
            (0x4000, value) if matches!(value.len(), 8 | 16) => {
                let sets = value.as_chunks::<2>().0.as_chunks::<4>().0;
                self.black_levels = Some(std::array::from_fn(|color| {
                    let level = |set: &[[u8; 2]; 4]| u32::from(u16::from_be_bytes(set[color]));
                    (sets.iter().map(level).sum::<u32>() / sets.len() as u32) as u16
                }));
            }
            _ => {}
        }
    }

    /// The part of the sensor that is the picture, if it lies on a sensor of `size`.
    fn image_area(&self, size: Dimensions) -> Option<Rect> {
        let area = Rect::new(self.crop_origin?, self.crop_size?);
        (area.right() <= size.width() && area.bottom() <= size.height()).then_some(area)
    }

    /// The black level for each position of a 2x2 block of a sensor with `bayer`.
    ///
    /// The colours of an X-Trans sensor have no fixed place in such a block, so
    /// every position gets their average.
    fn black_levels(&self, bayer: CfaPattern) -> Option<[u16; 4]> {
        let [green_r, red, green_b, blue] = self.black_levels?;
        if self.xtrans.is_some() {
            let sum: u32 = [green_r, red, green_b, blue].map(u32::from).iter().sum();
            return Some([(sum / 4) as u16; 4]);
        }
        Some(match bayer {
            CfaPattern::Rggb => [red, green_r, green_b, blue],
            CfaPattern::Bggr => [blue, green_b, green_r, red],
            CfaPattern::Grbg => [green_r, red, blue, green_b],
            CfaPattern::Gbrg => [green_b, blue, red, green_r],
        })
    }
}

/// The samples as the TIFF structure of the sensor data block describes them.
struct SensorIfd {
    order: ByteOrder,
    size: Option<Dimensions>,
    bit_depth: Option<u8>,
    /// Offset and size of the samples, from the start of the block.
    data: (u64, u64),
    /// Level for each position of a 2x2 block.
    black_levels: Option<[u16; 4]>,
}

impl SensorIfd {
    /// Reads the TIFF structure of `block`, or returns `None` if it has none.
    ///
    /// A structure that does not locate the samples is an error: without their
    /// offset, the structure itself would be taken for the first of them.
    fn read(block: &[u8]) -> RawResult<Option<Self>> {
        if !matches!(
            block,
            [b'I', b'I', 42 | 43, 0, ..] | [b'M', b'M', 0, 42 | 43, ..]
        ) {
            return Ok(None);
        }
        Self::read_tiff(block)
            .map(Some)
            .ok_or_else(|| raf_error("RAF sensor data block does not locate its samples"))
    }

    fn read_tiff(block: &[u8]) -> Option<Self> {
        use sensor_tags as tags;

        let mut reader = IfdReader::open(block).ok()?;
        let first = reader.read_ifd(reader.first_ifd_offset()).ok()?;
        let pointer = reader.value(first.entry(tags::RAW_IFD)?).ok()?;
        let offset = *pointer.as_u32_vec()?.first()?;
        let raw = reader.read_ifd(offset.into()).ok()?;
        let raw = reader.decode_ifd(&raw).ok()?;

        let get = |tag| ifd::first_u32(&raw, tag);
        Some(Self {
            order: reader.order(),
            size: get(tags::WIDTH)
                .zip(get(tags::HEIGHT))
                .and_then(|(width, height)| Dimensions::new(width, height).ok()),
            bit_depth: get(tags::BITS_PER_SAMPLE)
                .filter(|depth| (1..=16).contains(depth))
                .map(|depth| depth as u8),
            data: get(tags::DATA_OFFSET)
                .filter(|&offset| offset != 0)
                .map(u64::from)
                .zip(get(tags::DATA_SIZE).map(u64::from))?,
            black_levels: raw
                .get(tags::BLACK_LEVEL)
                .and_then(Value::as_u32_vec)
                .and_then(|levels| black_levels(&levels)),
        })
    }
}

/// Reduces the levels of a 2x2 or a 6x6 block to those of a 2x2 block.
fn black_levels(levels: &[u32]) -> Option<[u16; 4]> {
    let side = match levels.len() {
        4 => 2,
        36 => 6,
        _ => return None,
    };
    let mut sums = [0u64; 4];
    for (i, &level) in levels.iter().enumerate() {
        sums[i / side % 2 * 2 + i % side % 2] += u64::from(level);
    }
    let count = levels.len() as u64 / 4;
    Some(sums.map(|sum| u16::try_from(sum / count).unwrap_or(u16::MAX)))
}

/// The Bayer pattern of `model`, which no known field states.
///
/// The models are those that rawspeed lists with blue first.
fn bayer_pattern(model: &str) -> CfaPattern {
    match model {
        "FinePix F900EXR" | "FinePix HS10 HS11" | "FinePix HS50EXR" | "X10" | "X-S1" | "XF1" => {
            CfaPattern::Bggr
        }
        _ => CfaPattern::Rggb,
    }
}

/// Metadata extracted from a Fujifilm RAF file.
#[derive(Debug, Clone)]
pub struct RafMetadata {
    /// Camera manufacturer ("FUJIFILM")
    pub make: String,
    /// Camera model (e.g., "X-T5")
    pub model: String,
    /// Full sensor dimensions
    pub sensor_size: Dimensions,
    /// The picture without the borders of the sensor, or the full sensor if the file
    /// states no area that fits it
    pub active_area: Rect,
    /// Bits per sample (12, 14, or 16)
    pub bit_depth: u8,
    /// CFA pattern (Bayer arrangement, unused if `xtrans_pattern` is set)
    pub cfa_pattern: CfaPattern,
    /// X-Trans 6×6 CFA pattern, set if the file has one.
    pub xtrans_pattern: Option<XTransPattern>,
    /// Black level values per position of a 2x2 block
    pub black_levels: [u16; 4],
    /// White/saturation level
    pub white_level: u16,
    /// Byte offset to the embedded JPEG preview within the file
    pub jpeg_offset: u64,
    /// Byte size of the embedded JPEG preview
    pub jpeg_size: u64,
    /// Byte offset to the raw CFA data within the file
    pub raw_data_offset: u64,
    /// Byte size of the raw CFA data
    pub raw_data_size: u64,
}

/// Parsed Fujifilm RAF file.
pub struct RafFile<R> {
    /// The whole file, so that no size it states can ask for more memory.
    data: Vec<u8>,
    /// Extracted metadata (set after `parse()` succeeds)
    metadata: Option<RafMetadata>,
    /// The byte order of the samples.
    order: ByteOrder,
    /// Whether the rows of the sensor run diagonally.
    diagonal: bool,
    limits: DecodeLimits,
    /// The reader type this file was parsed from.
    _reader: PhantomData<R>,
}

impl<R> std::fmt::Debug for RafFile<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RafFile")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek> RafFile<R> {
    /// Parse a Fujifilm RAF file.
    ///
    /// Validates the RAF magic, then reads the header, the RAF directory, and the
    /// TIFF structure of the sensor data block, if it has one.
    ///
    /// # Errors
    /// [`RawError::Format`] when the header is malformed, the sensor data block
    /// has a TIFF structure that does not locate the samples, or no structure
    /// states the sensor size.
    #[instrument(skip(reader))]
    pub fn parse(reader: R) -> RawResult<Self> {
        let data = ifd::read_all(reader)?;
        if !is_raf(&data) {
            return Err(raf_error("Invalid RAF magic: not a Fujifilm RAF file"));
        }
        let header: &[u8; RAF_HEADER_SIZE] = data
            .first_chunk()
            .ok_or_else(|| raf_error("RAF header is truncated"))?;

        // Extract camera model string (null-terminated, padded to 32 bytes)
        let model = extract_cstring(&header[MODEL_OFFSET..MODEL_OFFSET + MODEL_LEN]);

        let block_offset = read_be_u32(header, SENSOR_OFFSET_FIELD);
        if block_offset == 0 {
            return Err(raf_error("RAF header has zero raw data offset"));
        }
        let from = |offset: u32| data.get(offset as usize..).unwrap_or_default();
        let directory = RafDirectory::read(from(read_be_u32(header, DIRECTORY_OFFSET_FIELD)));
        let sensor = SensorIfd::read(from(block_offset))?;

        let sensor_size = sensor
            .as_ref()
            .and_then(|sensor| sensor.size)
            .or(directory.size)
            .ok_or_else(|| raf_error("RAF file states no sensor size"))?;
        let bit_depth = sensor
            .as_ref()
            .and_then(|sensor| sensor.bit_depth)
            .unwrap_or(14);
        let cfa_pattern = bayer_pattern(&model);
        let black_levels = sensor
            .as_ref()
            .and_then(|sensor| sensor.black_levels)
            .or_else(|| directory.black_levels(cfa_pattern))
            .unwrap_or_default();
        let (raw_data_offset, raw_data_size) = match sensor.as_ref().map(|s| s.data) {
            Some((offset, size)) => (u64::from(block_offset) + offset, size),
            None => (
                block_offset.into(),
                read_be_u32(header, SENSOR_SIZE_FIELD).into(),
            ),
        };

        let metadata = RafMetadata {
            make: "FUJIFILM".to_string(),
            sensor_size,
            active_area: directory
                .image_area(sensor_size)
                .unwrap_or(Rect::new(Point::ORIGIN, sensor_size)),
            bit_depth,
            cfa_pattern,
            model,
            xtrans_pattern: directory.xtrans,
            black_levels,
            white_level: white_level_from_bit_depth(bit_depth),
            jpeg_offset: read_be_u32(header, JPEG_OFFSET_FIELD).into(),
            jpeg_size: read_be_u32(header, JPEG_SIZE_FIELD).into(),
            raw_data_offset,
            raw_data_size,
        };

        Ok(RafFile {
            metadata: Some(metadata),
            order: sensor.map_or(ByteOrder::LittleEndian, |sensor| sensor.order),
            diagonal: directory.diagonal,
            limits: DecodeLimits::new(),
            data,
            _reader: PhantomData,
        })
    }

    /// Holds a later [`decode_raw`](Self::decode_raw) to `limits`.
    ///
    /// The default is 32768 pixels per side and 2^28 pixels, with no byte budget.
    #[must_use]
    pub fn with_limits(mut self, limits: DecodeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Return a reference to the extracted metadata, if available.
    pub fn metadata(&self) -> Option<&RafMetadata> {
        self.metadata.as_ref()
    }

    /// Extract the embedded JPEG preview from the RAF file.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        let metadata = match self.metadata.as_ref() {
            Some(m) => m,
            None => return Ok(None),
        };
        if metadata.jpeg_size == 0 {
            return Ok(None);
        }
        let jpeg = ifd::read_range(
            &self.data,
            metadata.jpeg_offset,
            metadata.jpeg_size as usize,
        )?;
        Ok(Some(jpeg.to_vec()))
    }

    /// Decode the raw image data into a [`RawImage`].
    ///
    /// Reads samples of 16 bits, packed samples of 12 bits on models whose bit order is
    /// known, and lossless and lossy compressed data of X-Trans sensors at 14 bits.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for other packed samples, compressed data of Bayer
    /// sensors or of 12 or 16 bits, sensor data of two frames, and Super CCD sensors,
    /// and [`RawError::LimitExceeded`] for an image past the
    /// [limits](Self::with_limits).
    #[instrument(skip(self))]
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| raf_error("Metadata not extracted"))?;
        let bytes = ifd::read_range(
            &self.data,
            metadata.raw_data_offset,
            metadata.raw_data_size as usize,
        )?;
        let storage = self.storage(metadata, bytes)?;

        let size = metadata.sensor_size;
        ifd::check_budget("RAF decode", size.width(), size.height(), self.limits)?;

        let pixels = match storage {
            Storage::Unpacked(samples) => {
                let samples = samples.as_chunks().0.iter();
                samples.map(|&bytes| self.order.u16(bytes)).collect()
            }
            Storage::Packed12(samples) => unpack_12(samples),
            Storage::Compressed(data) => compressed::decode(
                data,
                size,
                metadata.bit_depth,
                metadata.xtrans_pattern.as_ref(),
            )?,
        };

        let mut builder = RawImage::builder(
            metadata.sensor_size,
            metadata.active_area,
            metadata.bit_depth,
            metadata.cfa_pattern,
        )
        .black_levels(metadata.black_levels)
        .white_level(metadata.white_level)
        .data(pixels);
        if let Some(xtrans) = metadata.xtrans_pattern {
            builder = builder.xtrans_pattern(xtrans);
        }
        Ok(builder.build())
    }

    /// Finds how `data` stores the samples, and names the variant if nothing here
    /// reads it.
    fn storage<'a>(&self, metadata: &RafMetadata, data: &'a [u8]) -> RawResult<Storage<'a>> {
        let size = metadata.sensor_size;
        let unsupported = |variant| Err(RawError::Unsupported(format!("RAF {variant}")));
        if self.diagonal {
            return unsupported("from a Super CCD sensor");
        }
        let compression = read_be_u32(&self.data, COMPRESSION_FIELD);
        if matches!(compression, 2 | 3) {
            return Ok(Storage::Compressed(data));
        }
        let samples = u64::from(size.width()) * u64::from(size.height());
        let length = data.len() as u64;
        // Nothing states the packing, so it follows from the size.
        let unpacked = samples.saturating_mul(2);
        if length >= unpacked {
            // Allow for padding, by less than a row.
            return if length - unpacked < u64::from(size.width()) * 2 {
                Ok(Storage::Unpacked(&data[..unpacked as usize]))
            } else {
                unsupported("sensor data of more than one frame")
            };
        }
        if data.starts_with(&compressed::SIGNATURE) {
            return Ok(Storage::Compressed(data));
        }
        if metadata.bit_depth == 12
            && samples.is_multiple_of(2)
            && length == samples / 2 * 3
            && self.order == ByteOrder::LittleEndian
            && LOW_BITS_FIRST.contains(&metadata.model.as_str())
        {
            return Ok(Storage::Packed12(data));
        }
        if u128::from(length) * 8 >= u128::from(samples) * 12 {
            return unsupported("packed samples in an unknown order");
        }
        Err(raf_error(format!(
            "{length} bytes of sensor data do not fill {}x{}",
            size.width(),
            size.height()
        )))
    }
}

impl<R: Read + Seek> rawshift_image_core::ExtractMetadata for RafFile<R> {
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

// ── Helper functions ──────────────────────────────────────────────────────────

/// Detect whether raw bytes represent a Fujifilm RAF file.
///
/// Returns `true` if the first 16 bytes match the RAF magic string.
pub fn is_raf(data: &[u8]) -> bool {
    data.len() >= 16 && &data[..16] == RAF_MAGIC
}

fn unpack_12(bytes: &[u8]) -> Vec<u16> {
    let pairs = bytes.as_chunks().0.iter();
    pairs
        .flat_map(|&[a, b, c]: &[u8; 3]| {
            let [a, b, c] = [a, b, c].map(u16::from);
            [(b & 0xF) << 8 | a, c << 4 | b >> 4]
        })
        .collect()
}

/// Read a big-endian u32 from a byte slice at the given offset.
fn read_be_u32(data: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

/// Extract a null-terminated C string from a fixed-length byte slice.
fn extract_cstring(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use gamut_ifd::{Ifd, TiffFile, Variant};

    use rawshift_image_core::ParseError;

    use super::*;

    // ── is_raf detection ──────────────────────────────────────────────────────

    #[test]
    fn test_is_raf_correct_magic() {
        let mut data = vec![0u8; 32];
        data[..16].copy_from_slice(RAF_MAGIC);
        assert!(is_raf(&data), "Correct RAF magic should be detected");
    }

    #[test]
    fn test_is_raf_wrong_magic() {
        let data = vec![0u8; 32];
        assert!(!is_raf(&data), "All-zero bytes should not match RAF magic");
    }

    #[test]
    fn test_is_raf_partial_magic() {
        // Only 8 bytes – too short
        let data = b"FUJIFILM".to_vec();
        assert!(
            !is_raf(&data),
            "Partial magic (8 bytes) should not be detected"
        );
    }

    #[test]
    fn test_is_raf_almost_correct() {
        let mut data = vec![0u8; 32];
        data[..16].copy_from_slice(b"FUJIFILMCCD-RAW!"); // last byte differs
        assert!(!is_raf(&data), "Near-match magic should not be detected");
    }

    // ── RafMetadata struct ────────────────────────────────────────────────────

    #[test]
    fn test_raf_metadata_fields() {
        let meta = RafMetadata {
            make: "FUJIFILM".to_string(),
            model: "X-T5".to_string(),
            sensor_size: Dimensions::new(6240, 4168).unwrap(),
            active_area: Rect::from_coords(0, 0, 6240, 4168).unwrap(),
            bit_depth: 14,
            cfa_pattern: CfaPattern::Rggb,
            xtrans_pattern: Some(XTransPattern::standard()),
            black_levels: [512; 4],
            white_level: 16383,
            jpeg_offset: 160,
            jpeg_size: 1024,
            raw_data_offset: 2048,
            raw_data_size: 52_000_000,
        };

        assert_eq!(meta.make, "FUJIFILM");
        assert_eq!(meta.model, "X-T5");
        assert_eq!(meta.sensor_size.width(), 6240);
        assert_eq!(meta.sensor_size.height(), 4168);
        assert_eq!(meta.bit_depth, 14);
        assert_eq!(meta.cfa_pattern, CfaPattern::Rggb);
        assert!(meta.xtrans_pattern.is_some());
        assert_eq!(meta.black_levels, [512; 4]);
        assert_eq!(meta.white_level, 16383);
        assert_eq!(meta.jpeg_offset, 160);
        assert_eq!(meta.raw_data_offset, 2048);
        assert_eq!(meta.raw_data_size, 52_000_000);
    }

    // ── RAF_HEADER_SIZE constant ──────────────────────────────────────────────

    #[test]
    fn test_header_size_constant() {
        assert_eq!(RAF_HEADER_SIZE, 160, "RAF header must be exactly 160 bytes");
    }

    // ── parse error on bad magic ──────────────────────────────────────────────

    #[test]
    fn test_parse_rejects_non_raf() {
        let data = vec![0u8; 256]; // all zeros, no RAF magic
        let cursor = Cursor::new(data);
        let result = RafFile::parse(cursor);
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Raf(_)))),
            "Non-RAF data should produce RafError"
        );
    }

    #[test]
    fn test_parse_rejects_truncated_header() {
        // Only 8 bytes — cannot even read the magic
        let data = b"FUJIFILM".to_vec();
        let cursor = Cursor::new(data);
        let result = RafFile::parse(cursor);
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Raf(_)))),
            "Truncated header should produce RafError"
        );
    }

    // ── Synthetic files ───────────────────────────────────────────────────────

    /// The layout rawspeed records for the X-T3 and later.
    const XTRANS: [[u8; 6]; 6] = [
        [1, 1, 0, 1, 1, 2],
        [1, 1, 2, 1, 1, 0],
        [2, 0, 1, 0, 2, 1],
        [1, 1, 2, 1, 1, 0],
        [1, 1, 0, 1, 1, 2],
        [0, 2, 1, 2, 0, 1],
    ];

    fn be(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn le(values: &[u16]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// The directory entry that states a sensor of `width` x `height`.
    fn full_size(width: u16, height: u16) -> (u16, Vec<u8>) {
        (0x0100, be(&[height, width]))
    }

    /// The directory entry of an X-Trans layout, stored last cell first.
    fn xtrans_layout() -> (u16, Vec<u8>) {
        (
            0x0131,
            XTRANS.as_flattened().iter().rev().copied().collect(),
        )
    }

    /// A RAF with a four-byte JPEG, a directory of `entries`, and `block`.
    fn build_raf(model: &str, entries: &[(u16, Vec<u8>)], block: &[u8]) -> Vec<u8> {
        let mut data = vec![0u8; RAF_HEADER_SIZE];
        data[..16].copy_from_slice(RAF_MAGIC);
        data[MODEL_OFFSET..MODEL_OFFSET + model.len()].copy_from_slice(model.as_bytes());

        let jpeg = data.len();
        data.extend([0xFF, 0xD8, 0xFF, 0xD9]);
        let directory = data.len();
        data.extend((entries.len() as u32).to_be_bytes());
        for (tag, value) in entries {
            data.extend(be(&[*tag, value.len() as u16]));
            data.extend(value);
        }
        let sensor = data.len();
        data.extend(block);
        for (field, value) in [
            (JPEG_OFFSET_FIELD, jpeg),
            (JPEG_SIZE_FIELD, 4),
            (DIRECTORY_OFFSET_FIELD, directory),
            (DIRECTORY_OFFSET_FIELD + 4, sensor - directory),
            (SENSOR_OFFSET_FIELD, sensor),
            (SENSOR_SIZE_FIELD, block.len()),
        ] {
            data[field..field + 4].copy_from_slice(&(value as u32).to_be_bytes());
        }
        data
    }

    /// A sensor data block that starts with a TIFF structure.
    fn tiff_block(order: ByteOrder, size: (u32, u32), samples: &[u8]) -> Vec<u8> {
        edited_tiff_block(order, size, samples, |_| {})
    }

    /// A [`tiff_block`] whose second IFD `edit` changes.
    fn edited_tiff_block(
        order: ByteOrder,
        (width, height): (u32, u32),
        samples: &[u8],
        edit: impl Fn(&mut Ifd),
    ) -> Vec<u8> {
        use sensor_tags as tags;

        let build = |offset: u32| {
            let mut raw = Ifd::new();
            raw.set(tags::WIDTH, Value::Long(vec![width]));
            raw.set(tags::HEIGHT, Value::Long(vec![height]));
            raw.set(tags::BITS_PER_SAMPLE, Value::Long(vec![12]));
            raw.set(tags::DATA_OFFSET, Value::Long(vec![offset]));
            raw.set(tags::DATA_SIZE, Value::Long(vec![samples.len() as u32]));
            raw.set(tags::BLACK_LEVEL, Value::Long(vec![1, 2, 3, 4]));
            edit(&mut raw);
            let mut first = Ifd::new();
            first.set_sub_ifd(tags::RAW_IFD, vec![raw]);
            gamut_ifd::write(&TiffFile::new(order, Variant::Classic, vec![first])).unwrap()
        };
        let mut block = build(0);
        block = build(block.len() as u32);
        block.extend(samples);
        block
    }

    fn parse(data: Vec<u8>) -> RawResult<RafFile<Cursor<Vec<u8>>>> {
        RafFile::parse(Cursor::new(data))
    }

    #[test]
    fn test_samples_that_start_the_block() {
        let samples: Vec<u16> = (0..24).map(|i| i * 300).collect();
        let entries = [
            full_size(6, 4),
            (0x4000, be(&[100, 102, 104, 106])),
            (0x0130, vec![0x0C, 0x0C]),
        ];
        let mut raf = parse(build_raf("X100", &entries, &le(&samples))).unwrap();
        assert_eq!(raf.thumbnail().unwrap().unwrap(), [0xFF, 0xD8, 0xFF, 0xD9]);
        let raw = raf.decode_raw().unwrap();
        assert_eq!((raw.width(), raw.height()), (6, 4));
        assert_eq!(raw.data, samples);
        assert_eq!(raw.black_levels(), &[102, 100, 104, 106]);
        assert_eq!(raw.bit_depth(), 14);
        assert!(raw.xtrans_pattern().is_none());
    }

    #[test]
    fn test_the_image_area_comes_from_the_directory() {
        let area = |entries: &[(u16, Vec<u8>)]| {
            let entries = [&[full_size(6, 4)], entries].concat();
            let mut raf = parse(build_raf("X100", &entries, &[0; 48])).unwrap();
            let raw = raf.decode_raw().unwrap();
            assert_eq!((raw.width(), raw.height()), (6, 4));
            raw.active_area()
        };
        let origin = |top, left| (0x0110, be(&[top, left]));
        let size = |height, width| (0x0111, be(&[height, width]));
        let sensor = Rect::from_coords(0, 0, 6, 4).unwrap();
        assert_eq!(
            Some(area(&[origin(1, 2), size(3, 4)])),
            Rect::from_coords(2, 1, 4, 3)
        );
        for bad in [
            &[][..],
            &[origin(1, 2)],
            &[size(3, 4)],
            &[origin(1, 2), size(4, 4)],
            &[origin(1, 2), size(3, 5)],
            &[origin(1, 2), size(0, 4)],
            &[(0x0110, vec![0, 1]), size(3, 4)],
        ] {
            assert_eq!(area(bad), sensor, "{bad:?}");
        }
    }

    #[test]
    fn test_samples_after_a_tiff_structure() {
        let samples: Vec<u16> = (0..36).map(|i| i * 100).collect();
        for (order, bytes) in [
            (ByteOrder::LittleEndian, le(&samples)),
            (ByteOrder::BigEndian, be(&samples)),
        ] {
            let block = tiff_block(order, (6, 6), &bytes);
            // The TIFF structure outranks the directory.
            let entries = [full_size(9, 9), xtrans_layout()];
            let mut raf = parse(build_raf("X-T5", &entries, &block)).unwrap();
            let raw = raf.decode_raw().unwrap();
            assert_eq!((raw.width(), raw.height()), (6, 6));
            assert_eq!(raw.data, samples, "{order:?}");
            assert_eq!(raw.black_levels(), &[1, 2, 3, 4]);
            assert_eq!((raw.bit_depth(), raw.white_level()), (12, 4095));
            assert_eq!(raw.xtrans_pattern().unwrap().cells, XTRANS);
        }
    }

    /// Names say nothing about the sensor: the X-T100 and the GFX100S are Bayer,
    /// and the X-M1 is X-Trans.
    #[test]
    fn test_xtrans_follows_the_layout_tag_not_the_model() {
        let xtrans = |model, entries: &[_]| {
            let raf = parse(build_raf(model, entries, &[0; 72])).unwrap();
            raf.metadata().unwrap().xtrans_pattern.is_some()
        };
        for model in ["X-T100", "X-A5", "GFX100S", "X100"] {
            assert!(!xtrans(model, &[full_size(6, 6)]), "{model}");
        }
        assert!(xtrans("X-M1", &[full_size(6, 6), xtrans_layout()]));
    }

    /// A sensor of 600x4 has rows longer than the TIFF structure, so taking the
    /// block for samples would pass the size check.
    #[test]
    fn test_a_tiff_structure_that_does_not_locate_the_samples_is_an_error() {
        use sensor_tags as tags;

        let order = ByteOrder::LittleEndian;
        let block =
            |edit: &dyn Fn(&mut Ifd)| edited_tiff_block(order, (600, 4), &[0; 600 * 4 * 2], edit);
        let whole = block(&|_| {});
        assert!(whole.len() - 600 * 4 * 2 < 600 * 2);
        let open = |block: &[u8]| parse(build_raf("X-T5", &[full_size(600, 4)], block));
        assert!(open(&whole).unwrap().decode_raw().is_ok());

        // The value of 0xf00a does not fit its entry. Point it past the file.
        let mut bad_value = whole.clone();
        let entry = whole
            .windows(4)
            .position(|bytes| bytes == [0x0A, 0xF0, 4, 0])
            .unwrap();
        bad_value[entry + 8..entry + 12].fill(0xFF);
        // Rename the pointer to the second IFD.
        let mut no_pointer = whole.clone();
        let entry = whole
            .windows(2)
            .position(|bytes| bytes == [0x00, 0xF0])
            .unwrap();
        no_pointer[entry] = 0x01;
        let mut bad_first_ifd = whole.clone();
        bad_first_ifd[4..8].fill(0xFF);

        for (name, block) in [
            ("bad value", bad_value),
            ("no 0xf000", no_pointer),
            ("bad first IFD", bad_first_ifd),
            (
                "no 0xf007",
                block(&|raw| drop(raw.remove(tags::DATA_OFFSET))),
            ),
            ("no 0xf008", block(&|raw| drop(raw.remove(tags::DATA_SIZE)))),
            (
                "zero 0xf007",
                block(&|raw| raw.set(tags::DATA_OFFSET, Value::Long(vec![0]))),
            ),
        ] {
            let result = open(&block);
            assert!(
                matches!(result, Err(RawError::Format(FormatError::Raf(_)))),
                "{name}"
            );
        }
    }

    /// Blue comes first on some models, which also moves the levels of `0x4000`.
    #[test]
    fn test_bayer_pattern_and_black_levels_follow_the_model() {
        // The second set of levels is 2 higher, so the averages are 1 higher.
        let levels = (0x4000, be(&[10, 20, 30, 40, 12, 22, 32, 42]));
        for (model, pattern, black) in [
            ("X-S1", CfaPattern::Bggr, [41, 31, 11, 21]),
            ("X10", CfaPattern::Bggr, [41, 31, 11, 21]),
            ("X-S10", CfaPattern::Rggb, [21, 11, 31, 41]),
            ("GFX 50S", CfaPattern::Rggb, [21, 11, 31, 41]),
        ] {
            let entries = [full_size(6, 4), levels.clone()];
            let mut raf = parse(build_raf(model, &entries, &[0; 48])).unwrap();
            assert_eq!(raf.metadata().unwrap().cfa_pattern, pattern, "{model}");
            let raw = raf.decode_raw().unwrap();
            assert_eq!(raw.cfa_pattern(), pattern, "{model}");
            assert_eq!(raw.black_levels(), &black, "{model}");
        }
    }

    #[test]
    fn test_black_levels_of_an_xtrans_sensor_are_averaged() {
        let entries = [
            full_size(6, 6),
            xtrans_layout(),
            (0x4000, be(&[10, 20, 30, 40])),
        ];
        let raf = parse(build_raf("X-T1", &entries, &[0; 72])).unwrap();
        assert_eq!(raf.metadata().unwrap().black_levels, [25; 4]);
    }

    #[test]
    fn test_black_levels_of_a_6x6_block_are_averaged_by_position() {
        let levels: Vec<u32> = (0..36).map(|i| 1000 + (i / 6 % 2) * 20 + i % 2).collect();
        assert_eq!(black_levels(&levels), Some([1000, 1001, 1020, 1021]));
        assert_eq!(black_levels(&[u32::MAX; 4]), Some([u16::MAX; 4]));
        assert_eq!(black_levels(&[1, 2]), None);
    }

    /// The models differ in the order of the bits, which nothing in the file states.
    #[test]
    fn test_packed_12_bit_samples_need_a_known_model() {
        let bytes = [0x23, 0xC1, 0xAB, 0xFF, 0x0F, 0x80];
        let block = tiff_block(ByteOrder::LittleEndian, (4, 1), &bytes);
        let decode = |model| parse(build_raf(model, &[], &block)).unwrap().decode_raw();
        assert_eq!(decode("X-A1").unwrap().data, [0x123, 0xABC, 0xFFF, 0x800]);
        assert!(decode("X-A3").unwrap_err().is_unsupported());
    }

    #[test]
    fn test_compressed_samples_need_a_colour_layout() {
        let data = compressed::tests::build(20, None, &[0xFF; 40_000]);
        let block = |entries: &[_]| {
            let mut data = build_raf("X-T3", entries, &data);
            data[COMPRESSION_FIELD + 3] = 2;
            parse(data).unwrap()
        };
        let mut raf = block(&[full_size(20, 12), xtrans_layout()]);
        let raw = raf.decode_raw().unwrap();
        assert_eq!((raw.width(), raw.height()), (20, 12));
        assert!(raw.data.iter().any(|&sample| sample != 0));

        let error = block(&[full_size(20, 12)]).decode_raw().unwrap_err();
        assert!(matches!(error, RawError::Format(FormatError::Raf(_))));
        let limits = DecodeLimits::new().with_max_pixels(239);
        let raf = block(&[full_size(20, 12), xtrans_layout()]);
        let error = raf.with_limits(limits).decode_raw().unwrap_err();
        assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
    }

    #[test]
    fn test_other_storage_variants_are_unsupported() {
        const SAMPLES: usize = 20 * 6;
        let mut bayer = compressed::tests::build(20, None, &[0; 64]);
        bayer[3] = 0;
        for (name, field, block) in [
            ("compressed Bayer", 2, bayer.clone()),
            ("compressed Bayer, by its signature", 0, bayer),
            ("packed 12 bits", 0, vec![0; SAMPLES * 12 / 8]),
            ("packed 14 bits", 0, vec![0; SAMPLES * 14 / 8]),
            ("two frames", 0, vec![0; SAMPLES * 4]),
        ] {
            let mut data = build_raf("X-T3", &[full_size(20, 6)], &block);
            data[COMPRESSION_FIELD + 3] = field;
            let error = parse(data).unwrap().decode_raw().unwrap_err();
            assert!(error.is_unsupported(), "{name}: {error}");
        }
        let entries = [full_size(20, 6), (0x0130, vec![0x80, 0x00])];
        let data = build_raf("FinePix S5Pro", &entries, &[0; SAMPLES * 2]);
        assert!(
            parse(data)
                .unwrap()
                .decode_raw()
                .unwrap_err()
                .is_unsupported()
        );
    }

    #[test]
    fn test_no_stated_size_is_an_error() {
        let result = parse(build_raf("X-T5", &[], &[0; 64]));
        assert!(matches!(result, Err(RawError::Format(FormatError::Raf(_)))));
    }

    /// Each size a header can state is held to the file before memory is taken.
    #[test]
    fn test_stated_sizes_past_the_file_are_refused() {
        let mut data = build_raf("X-T5", &[full_size(u16::MAX, u16::MAX)], &[0; 64]);
        let error = parse(data.clone()).unwrap().decode_raw().unwrap_err();
        assert!(matches!(error, RawError::Format(FormatError::Raf(_))));

        data[SENSOR_SIZE_FIELD..SENSOR_SIZE_FIELD + 4].fill(0xFF);
        data[JPEG_SIZE_FIELD..JPEG_SIZE_FIELD + 4].fill(0xFF);
        let mut raf = parse(data).unwrap();
        for error in [
            raf.decode_raw().map(drop).unwrap_err(),
            raf.thumbnail().map(drop).unwrap_err(),
        ] {
            assert!(
                matches!(error, RawError::Parse(ParseError::OffsetOutOfBounds { .. })),
                "got: {error}"
            );
        }

        let huge = tiff_block(ByteOrder::LittleEndian, (u32::MAX, u32::MAX), &[0; 64]);
        assert!(
            parse(build_raf("X-T5", &[], &huge))
                .unwrap()
                .decode_raw()
                .is_err()
        );
    }

    #[test]
    fn test_decode_is_held_to_its_limits() {
        let data = build_raf("X-T5", &[full_size(6, 4)], &[0; 48]);
        let decode = |limits| {
            parse(data.clone())
                .unwrap()
                .with_limits(limits)
                .decode_raw()
        };
        let limits = DecodeLimits::new();
        assert!(decode(limits.with_max_pixels(24).with_max_image_bytes(48)).is_ok());
        for limits in [
            limits.with_max_pixels(23),
            limits.with_max_width(5),
            limits.with_max_height(3),
            limits.with_max_image_bytes(47),
        ] {
            let error = decode(limits).unwrap_err();
            assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
        }
    }

    #[test]
    fn test_truncated_files_never_panic() {
        let block = tiff_block(ByteOrder::LittleEndian, (6, 6), &[0; 72]);
        let data = build_raf("X-T5", &[full_size(6, 6), xtrans_layout()], &block);
        for length in 0..data.len() {
            if let Ok(mut raf) = parse(data[..length].to_vec()) {
                assert!(raf.decode_raw().is_err(), "{length} bytes");
            }
        }
    }
}
