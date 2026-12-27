//! Canon CR2 format decoder.
//!
//! This module provides parsing for Canon CR2 (Canon Raw version 2) files,
//! which are based on the TIFF container format with LJPEG-compressed raw data.
//!
//! ## Format Structure
//!
//! CR2 is a TIFF-based format with 4 IFDs:
//! - IFD 0: Reduced JPEG, Make, Model, Exif, and MakerNote
//! - IFD 1: JPEG thumbnail
//! - IFD 2: Small RGB image
//! - IFD 3: Sensor data (LJPEG-compressed CFA data)
//!
//! The raw data IFD (index 3) contains:
//! - `Compression = 6` (JPEG/LJPEG)
//! - `StripOffsets` / `StripByteCounts` pointing to the LJPEG data
//! - Canon-specific `CR2Slice` tag (0xC640) for slice reconstruction
//!
//! It may have no dimensions. The components of the LJPEG data are neighbouring
//! pixels of a row, and its samples run down the sensor slice by slice. See
//! `references/canon-cr2/README.md` for the sources.
//!
//! IFD structure walking is backed by [`gamut_ifd`].

use std::io::{Read, Seek};
use std::marker::PhantomData;

use gamut_core::DecodeLimits;
use gamut_ifd::{Ifd, Value};

use rawshift_image_core::image::{
    CfaPattern, Dimensions, Point, RawImage, Rect, white_level_from_bit_depth,
};
use rawshift_image_core::{FormatError, ParseError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use rawshift_image_ifd::tags;
use rawshift_image_ljpeg::{FrameInfo, LjpegDecoder};

/// Magic marker bytes: byte offset 8-10 in a CR2 file.
/// Bytes 8-9 = "CR", byte 10 = 0x02 (CR2 version).
const CR2_MAGIC_OFFSET: usize = 8;
const CR2_MAGIC: [u8; 3] = [b'C', b'R', 0x02];

/// Compression type value for JPEG (used in IFD 3).
const COMPRESSION_JPEG: u32 = 6;

/// Index of the IFD that holds the sensor data.
const RAW_IFD: usize = 3;

/// Tag ID for Canon CR2Slice: `[n, w, last]`, for `n` slices of width `w`
/// followed by one of width `last`.
const TAG_CR2_SLICE: u16 = 0xC640;

/// Tag ID for the colours of the first 2x2 block of the sensor, as a number.
const TAG_CR2_CFA_PATTERN: u16 = 0xC5E0;

fn cr2_error(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Cr2(message.into()))
}

/// The vertical slices of the sensor. The sample stream holds every row of the
/// first slice, then every row of the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Slices {
    /// Number of slices before the last one.
    count: usize,
    /// Width of each of those.
    width: usize,
    /// Width of the last slice.
    last: usize,
}

impl Slices {
    /// Reads the slices of `ifd`, or `None` when the sensor is one slice.
    fn from_ifd(ifd: &Ifd) -> RawResult<Option<Self>> {
        let Some(value) = ifd.get(TAG_CR2_SLICE) else {
            return Ok(None);
        };
        match value.as_u32_vec().as_deref() {
            Some(&[0, 0, last]) if last != 0 => Ok(None),
            Some(&[count @ 0..=0xFFFF, width @ 1..=0xFFFF, last @ 1..=0xFFFF]) => Ok(Some(Self {
                count: count as usize,
                width: width as usize,
                last: last as usize,
            })),
            _ => Err(cr2_error(format!("Invalid slices: {value:?}"))),
        }
    }

    fn total_width(self) -> u64 {
        self.count as u64 * self.width as u64 + self.last as u64
    }

    /// Lays `stream` out as rows of [`total_width`](Self::total_width) samples.
    /// Its length must be a multiple of that.
    fn assemble(self, stream: &[u16]) -> Vec<u16> {
        let row = self.total_width() as usize;
        let height = stream.len() / row;
        let mut output = vec![0; stream.len()];
        let mut rest = stream;
        let mut x = 0;
        for slice in 0..=self.count {
            let width = if slice < self.count {
                self.width
            } else {
                self.last
            };
            let (samples, after) = rest.split_at(width * height);
            for (from, to) in samples
                .chunks_exact(width)
                .zip(output.chunks_exact_mut(row))
            {
                to[x..x + width].copy_from_slice(from);
            }
            rest = after;
            x += width;
        }
        output
    }
}

/// Refuses an `ifd` that states another compression than JPEG.
fn check_compression(ifd: &Ifd) -> RawResult<()> {
    match ifd::first_u32(ifd, tags::COMPRESSION) {
        None | Some(COMPRESSION_JPEG) => Ok(()),
        Some(other) => Err(RawError::Unsupported(format!("CR2 compression {other}"))),
    }
}

/// Finds the sensor size, which IFD 3 may leave out.
///
/// The JPEG frame states the number of samples but not always the shape: one of
/// its lines can hold two sensor rows. The dimensions of the IFD come first if
/// they agree with that number, then the width of the slices, then the frame.
fn sensor_size(ifd: &Ifd, frame: &FrameInfo, slices: Option<Slices>) -> RawResult<Dimensions> {
    let stated = ifd::dimensions(ifd);
    let (width, height) = (u64::from(frame.width), u64::from(frame.height));
    // Three components are subsampled YCbCr, whose frame is the picture size.
    if frame.components.len() == 3 {
        return stated.or_else(|_| dimensions(width, height));
    }
    let line = width * frame.components.len() as u64;
    let samples = line * height;
    if let Ok(size) = stated
        && u64::from(size.width()) * u64::from(size.height()) == samples
    {
        return Ok(size);
    }
    let width = slices.map_or(line, Slices::total_width);
    if width == 0 || !samples.is_multiple_of(width) {
        return Err(cr2_error(format!(
            "{samples} samples do not fill rows of {width}"
        )));
    }
    dimensions(width, samples / width)
}

fn dimensions(width: u64, height: u64) -> RawResult<Dimensions> {
    u32::try_from(width)
        .ok()
        .zip(u32::try_from(height).ok())
        .and_then(|(width, height)| Dimensions::new(width, height).ok())
        .ok_or_else(|| cr2_error(format!("Invalid sensor size: {width}x{height}")))
}

/// Metadata extracted from a Canon CR2 file.
#[derive(Debug, Clone)]
pub struct Cr2Metadata {
    /// Camera manufacturer (typically "Canon")
    pub make: String,
    /// Camera model (e.g., "Canon EOS 5D Mark III")
    pub model: String,
    /// Full sensor dimensions
    pub sensor_size: Dimensions,
    /// Active/crop area (full sensor size if no ActiveArea tag)
    pub active_area: Rect,
    /// Bits per sample (typically 14)
    pub bit_depth: u8,
    /// CFA pattern (Bayer arrangement)
    pub cfa_pattern: CfaPattern,
    /// Black level values (per CFA channel)
    pub black_levels: [u16; 4],
    /// White/saturation level
    pub white_level: u16,
    /// Offset to raw LJPEG data in the file
    pub raw_data_offset: u64,
    /// Size of raw LJPEG data in bytes
    pub raw_data_size: u64,
}

/// Parsed Canon CR2 file.
pub struct Cr2File<R> {
    /// The whole file, read into memory (IFD offsets are absolute).
    data: Vec<u8>,
    /// The main IFD chain (IFD 0 through IFD 3)
    ifds: Vec<Ifd>,
    /// Extracted metadata
    metadata: Option<Cr2Metadata>,
    limits: DecodeLimits,
    /// The reader type this file was parsed from.
    _reader: PhantomData<R>,
}

impl<R> std::fmt::Debug for Cr2File<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cr2File")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek> Cr2File<R> {
    /// Parse a Canon CR2 file.
    ///
    /// This opens the file, validates it as a CR2, walks the IFD chain,
    /// and extracts all available metadata.
    pub fn parse(reader: R) -> RawResult<Self> {
        let data = ifd::read_all(reader)?;
        let tree = ifd::parse_tree(&data, "CR2: TIFF structure")?;

        if tree.ifds.is_empty() {
            return Err(RawError::Format(FormatError::Cr2(
                "No IFDs found in file".to_string(),
            )));
        }

        let mut cr2 = Cr2File {
            data,
            ifds: tree.ifds,
            metadata: None,
            limits: DecodeLimits::new(),
            _reader: PhantomData,
        };

        cr2.extract_metadata()?;

        Ok(cr2)
    }

    /// Get the main IFD (IFD 0).
    fn ifd0(&self) -> Option<&Ifd> {
        self.ifds.first()
    }

    /// Get the raw data IFD (IFD 3).
    ///
    /// No other IFD stands in for it: the largest JPEG of the rest is the preview.
    fn raw_ifd(&self) -> RawResult<&Ifd> {
        self.ifds
            .get(RAW_IFD)
            .ok_or_else(|| cr2_error("Could not find raw data IFD (IFD 3)"))
    }

    /// Holds a later [`decode_raw`](Self::decode_raw) to `limits`.
    ///
    /// The default is 32768 pixels per side and 2^28 pixels, with no byte budget.
    #[must_use]
    pub fn with_limits(mut self, limits: DecodeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Get the extracted metadata.
    pub fn metadata(&self) -> Option<&Cr2Metadata> {
        self.metadata.as_ref()
    }

    /// Extract metadata from the parsed IFDs.
    fn extract_metadata(&mut self) -> RawResult<()> {
        let ifd0 = self.ifd0().ok_or_else(|| {
            RawError::Parse(ParseError::InvalidIfd {
                offset: 0,
                reason: "No IFD0 found".to_string(),
            })
        })?;

        // Extract Make
        let make = ifd::ascii_tag(ifd0, tags::MAKE).unwrap_or_default();

        // Validate that this is a Canon file
        if !make.to_uppercase().contains("CANON") {
            return Err(RawError::Format(FormatError::Cr2(format!(
                "Not a Canon file (Make: {})",
                make
            ))));
        }

        // Extract Model
        let model = ifd::ascii_tag(ifd0, tags::MODEL).unwrap_or_default();

        // Get the raw IFD (IFD 3)
        let raw_ifd = self.raw_ifd()?;

        // Get raw data location from StripOffsets / StripByteCounts
        // (CR2 uses a single strip for the raw data)
        let location = |tag| raw_ifd.get(tag).and_then(Value::as_u64).unwrap_or(0);
        let raw_data_offset = location(tags::STRIP_OFFSETS);
        let raw_data_size = location(tags::STRIP_BYTE_COUNTS);
        if raw_data_offset == 0 || raw_data_size == 0 {
            return Err(cr2_error(
                "No raw data strip found in IFD 3 (missing StripOffsets/StripByteCounts)",
            ));
        }

        // The JPEG frame header states the size and depth, which the IFD may not.
        // A file cut short, or of another compression, still opens for its metadata
        // if the IFD has them.
        let strip = usize::try_from(raw_data_offset)
            .ok()
            .and_then(|start| self.data.get(start..))
            .unwrap_or_default();
        let stated_depth = ifd::first_u32(raw_ifd, tags::BITS_PER_SAMPLE);
        let (sensor_size, bit_depth) = match LjpegDecoder::read_frame(strip) {
            Ok(frame) => (
                sensor_size(raw_ifd, &frame, Slices::from_ifd(raw_ifd)?)?,
                frame.precision,
            ),
            Err(error) => (
                ifd::dimensions(raw_ifd)
                    .map_err(|_| check_compression(raw_ifd).err().unwrap_or(error))?,
                stated_depth.unwrap_or(14) as u8, // Canon CR2 default is 14-bit
            ),
        };

        // The masked border can have an odd number of rows, so not every body starts
        // with red. Without the tag, assume that it does.
        let cfa_pattern = match ifd::first_u32(raw_ifd, TAG_CR2_CFA_PATTERN) {
            Some(2) => CfaPattern::Bggr,
            Some(3) => CfaPattern::Gbrg,
            Some(4) => CfaPattern::Grbg,
            _ => CfaPattern::Rggb,
        };

        // Use full sensor size as active area (CR2 doesn't typically have an ActiveArea tag)
        let active_area = Rect::new(Point::ORIGIN, sensor_size);

        // Extract black level (try DNG-style BlackLevel tag 0xC61A, synthesize if absent)
        let black_levels = if let Some(value) = raw_ifd.get(tags::BLACK_LEVEL) {
            if let Some(vec) = value.as_u32_vec() {
                if vec.len() >= 4 {
                    [vec[0] as u16, vec[1] as u16, vec[2] as u16, vec[3] as u16]
                } else if vec.len() == 1 {
                    let v = vec[0] as u16;
                    [v, v, v, v]
                } else {
                    [0, 0, 0, 0]
                }
            } else {
                [0, 0, 0, 0]
            }
        } else {
            // No black level found; use 0 as a conservative default
            [0, 0, 0, 0]
        };

        // Synthesize white level from bit depth
        let white_level = white_level_from_bit_depth(bit_depth);

        self.metadata = Some(Cr2Metadata {
            make,
            model,
            sensor_size,
            active_area,
            bit_depth,
            cfa_pattern,
            black_levels,
            white_level,
            raw_data_offset,
            raw_data_size,
        });

        Ok(())
    }

    /// Extract the embedded JPEG thumbnail from IFD 0, if present.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        let ifd0 = match self.ifd0() {
            Some(ifd) => ifd,
            None => return Ok(None),
        };
        ifd::jpeg_thumbnail(&self.data, ifd0)
    }

    /// Decode the raw image data into a [`RawImage`].
    ///
    /// Reads the LJPEG-compressed data from `raw_data_offset`, decodes it, and
    /// puts its slices side by side.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for sRaw and mRaw, which hold YCbCr, and for a
    /// compression other than JPEG, and [`RawError::LimitExceeded`] for an image
    /// past the [limits](Self::with_limits).
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        let metadata = self.metadata.as_ref().cloned().ok_or_else(|| {
            RawError::Format(FormatError::Cr2("Metadata not extracted".to_string()))
        })?;

        let raw_ifd = self.raw_ifd()?;
        check_compression(raw_ifd)?;

        // Read the LJPEG-compressed data
        let data = ifd::read_range(
            &self.data,
            metadata.raw_data_offset,
            metadata.raw_data_size as usize,
        )?;

        if LjpegDecoder::read_frame(data)?.components.len() == 3 {
            return Err(RawError::Unsupported("CR2 sRaw or mRaw (YCbCr)".into()));
        }
        // The JPEG frame has as many samples as the image.
        let size = metadata.sensor_size;
        ifd::check_budget("CR2 decode", size.width(), size.height(), self.limits)?;
        let slices = Slices::from_ifd(raw_ifd)?;
        let mut pixels = LjpegDecoder::new().decode_samples(data)?;

        let width = slices.map_or(u64::from(size.width()), Slices::total_width);
        if width != u64::from(size.width())
            || pixels.len() as u64 != width * u64::from(size.height())
        {
            return Err(cr2_error(format!(
                "{} samples in slices of {width} in total do not fill {}x{}",
                pixels.len(),
                size.width(),
                size.height(),
            )));
        }
        if let Some(slices) = slices {
            pixels = slices.assemble(&pixels);
        }

        Ok(RawImage::builder(
            metadata.sensor_size,
            metadata.active_area,
            metadata.bit_depth,
            metadata.cfa_pattern,
        )
        .black_levels(metadata.black_levels)
        .white_level(metadata.white_level)
        .data(pixels)
        .build())
    }
}

/// Detect whether raw bytes represent a CR2 file.
///
/// CR2 files start with a TIFF header (`II` or `MM` + `0x002A`) and have
/// the bytes `CR` + `0x02` at offset 8.
pub fn is_cr2(data: &[u8]) -> bool {
    if data.len() < 11 {
        return false;
    }

    // TIFF header byte-order marker
    let is_le = data[0] == b'I' && data[1] == b'I' && data[2] == 0x2A && data[3] == 0x00;
    let is_be = data[0] == b'M' && data[1] == b'M' && data[2] == 0x00 && data[3] == 0x2A;

    if !is_le && !is_be {
        return false;
    }

    // CR2 magic at offset 8: "CR" + 0x02
    data[CR2_MAGIC_OFFSET] == CR2_MAGIC[0]
        && data[CR2_MAGIC_OFFSET + 1] == CR2_MAGIC[1]
        && data[CR2_MAGIC_OFFSET + 2] == CR2_MAGIC[2]
}

impl<R: Read + Seek> rawshift_image_core::ExtractMetadata for Cr2File<R> {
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
            extra: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    // -------------------------------------------------------------------------
    // CR2 detection tests
    // -------------------------------------------------------------------------

    fn make_cr2_header(little_endian: bool) -> Vec<u8> {
        let mut data = vec![0u8; 32];
        if little_endian {
            data[0] = b'I';
            data[1] = b'I';
            data[2] = 0x2A;
            data[3] = 0x00;
        } else {
            data[0] = b'M';
            data[1] = b'M';
            data[2] = 0x00;
            data[3] = 0x2A;
        }
        // IFD offset at 4..8 (point past end so parser won't succeed)
        data[4] = 0x08;
        // CR2 magic at offset 8
        data[8] = b'C';
        data[9] = b'R';
        data[10] = 0x02;
        data
    }

    #[test]
    fn test_is_cr2_little_endian() {
        let data = make_cr2_header(true);
        assert!(is_cr2(&data), "LE CR2 header should be detected");
    }

    #[test]
    fn test_is_cr2_big_endian() {
        let data = make_cr2_header(false);
        assert!(is_cr2(&data), "BE CR2 header should be detected");
    }

    #[test]
    fn test_is_cr2_wrong_magic() {
        let mut data = make_cr2_header(true);
        // Change CR2 magic to something else
        data[8] = b'X';
        assert!(!is_cr2(&data), "Non-CR2 should not be detected as CR2");
    }

    #[test]
    fn test_is_cr2_not_tiff() {
        let data = vec![0u8; 32];
        assert!(
            !is_cr2(&data),
            "All-zero bytes should not be detected as CR2"
        );
    }

    #[test]
    fn test_is_cr2_too_short() {
        let data = vec![b'I', b'I', 0x2A, 0x00, 0x08, 0x00, 0x00, 0x00, b'C', b'R'];
        assert!(!is_cr2(&data), "10-byte buffer is too short to be CR2");
    }

    #[test]
    fn test_is_cr2_dng_not_cr2() {
        // Valid TIFF header but no CR2 magic
        let mut data = vec![0u8; 32];
        data[0] = b'I';
        data[1] = b'I';
        data[2] = 0x2A;
        data[3] = 0x00;
        data[4] = 0x08;
        // bytes 8-10 are 0, not "CR\x02"
        assert!(!is_cr2(&data), "Generic TIFF (not CR2) should not match");
    }

    // -------------------------------------------------------------------------
    // Metadata struct tests (no real file required)
    // -------------------------------------------------------------------------

    #[test]
    fn test_cr2_metadata_fields() {
        let meta = Cr2Metadata {
            make: "Canon".to_string(),
            model: "Canon EOS 5D Mark III".to_string(),
            sensor_size: Dimensions::new(5760, 3840).unwrap(),
            active_area: Rect::from_coords(0, 0, 5760, 3840).unwrap(),
            bit_depth: 14,
            cfa_pattern: CfaPattern::Rggb,
            black_levels: [2048, 2048, 2048, 2048],
            white_level: 16383,
            raw_data_offset: 1024,
            raw_data_size: 12345678,
        };

        assert_eq!(meta.make, "Canon");
        assert_eq!(meta.model, "Canon EOS 5D Mark III");
        assert_eq!(meta.sensor_size.width(), 5760);
        assert_eq!(meta.sensor_size.height(), 3840);
        assert_eq!(meta.bit_depth, 14);
        assert_eq!(meta.cfa_pattern, CfaPattern::Rggb);
        assert_eq!(meta.black_levels, [2048, 2048, 2048, 2048]);
        assert_eq!(meta.white_level, 16383);
        assert_eq!(meta.raw_data_offset, 1024);
        assert_eq!(meta.raw_data_size, 12345678);
    }

    #[test]
    fn test_cr2_metadata_white_level_calculation() {
        // 14-bit: max = (1 << 14) - 1 = 16383
        assert_eq!(white_level_from_bit_depth(14), 16383);

        // 12-bit: max = (1 << 12) - 1 = 4095
        assert_eq!(white_level_from_bit_depth(12), 4095);

        // 16-bit: should clamp to u16::MAX
        assert_eq!(white_level_from_bit_depth(16), u16::MAX);
    }

    // -------------------------------------------------------------------------
    // CFA pattern parsing tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_cfa_pattern_rggb() {
        let arr: [u8; 4] = [0, 1, 1, 2]; // R, G, G, B
        assert_eq!(CfaPattern::from_array(arr), Some(CfaPattern::Rggb));
    }

    #[test]
    fn test_cfa_pattern_grbg() {
        let arr: [u8; 4] = [1, 0, 2, 1]; // G, R, B, G
        assert_eq!(CfaPattern::from_array(arr), Some(CfaPattern::Grbg));
    }

    #[test]
    fn test_cfa_pattern_bggr() {
        let arr: [u8; 4] = [2, 1, 1, 0]; // B, G, G, R
        assert_eq!(CfaPattern::from_array(arr), Some(CfaPattern::Bggr));
    }

    #[test]
    fn test_cfa_pattern_unknown_defaults() {
        // An unknown pattern should return None
        let arr: [u8; 4] = [3, 3, 3, 3];
        assert_eq!(CfaPattern::from_array(arr), None);
        // Default fallback used in CR2 parser is Rggb
        let fallback = CfaPattern::from_array(arr).unwrap_or(CfaPattern::Rggb);
        assert_eq!(fallback, CfaPattern::Rggb);
    }

    // -------------------------------------------------------------------------
    // Error on non-Canon TIFF
    // -------------------------------------------------------------------------

    fn make_tiff_with_make(make: &str) -> Vec<u8> {
        // Build a minimal LE TIFF with Make + Model tags pointing to strings in the data section.
        let make_bytes = {
            let mut v = make.as_bytes().to_vec();
            v.push(0); // null terminator
            v
        };
        let make_len = make_bytes.len() as u32;

        // We'll have 2 entries (Make, Model), then no-next-ifd.
        // IFD at offset 8.
        // Entry format: tag(2) type(2) count(4) value_offset(4) = 12 bytes each
        // After the 2-byte entry count (1), entries (24), next-ifd (4) = 30 bytes → data at 8+30 = 38
        let ifd_offset: u32 = 8;
        let data_section_offset: u32 = ifd_offset + 2 + (2 * 12) + 4; // 2 entries

        let make_offset = data_section_offset;
        let model_offset = make_offset + make_len;

        let model = "TestModel\0";
        let model_bytes = model.as_bytes();
        let model_len = model_bytes.len() as u32;

        let mut data = Vec::new();
        // TIFF header (LE)
        data.extend_from_slice(b"II");
        data.extend_from_slice(&42u16.to_le_bytes());
        data.extend_from_slice(&ifd_offset.to_le_bytes());

        // IFD: 2 entries
        data.extend_from_slice(&2u16.to_le_bytes());

        // Entry 1: Make (0x010F), ASCII
        data.extend_from_slice(&0x010Fu16.to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes()); // ASCII
        data.extend_from_slice(&make_len.to_le_bytes());
        data.extend_from_slice(&make_offset.to_le_bytes());

        // Entry 2: Model (0x0110), ASCII
        data.extend_from_slice(&0x0110u16.to_le_bytes());
        data.extend_from_slice(&2u16.to_le_bytes()); // ASCII
        data.extend_from_slice(&model_len.to_le_bytes());
        data.extend_from_slice(&model_offset.to_le_bytes());

        // Next IFD = 0
        data.extend_from_slice(&0u32.to_le_bytes());

        // Data section: make string
        data.extend_from_slice(&make_bytes);
        // model string
        data.extend_from_slice(model_bytes);

        data
    }

    #[test]
    fn test_parse_non_canon_returns_cr2_error() {
        let tiff_data = make_tiff_with_make("SONY");
        let cursor = Cursor::new(tiff_data);
        let result = Cr2File::parse(cursor);
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Cr2(_)))),
            "Non-Canon Make should produce Cr2Error"
        );
    }

    #[test]
    fn test_parse_canon_make_no_ifd3_returns_cr2_error() {
        // Canon Make, but only 1 IFD (no IFD 3 with raw data)
        let tiff_data = make_tiff_with_make("Canon");
        let cursor = Cursor::new(tiff_data);
        let result = Cr2File::parse(cursor);
        assert!(
            matches!(result, Err(RawError::Format(FormatError::Cr2(_)))),
            "Canon Make with no raw IFD should produce Cr2Error"
        );
    }

    // -------------------------------------------------------------------------
    // Sensor data layout
    // -------------------------------------------------------------------------

    /// A 14-bit lossless JPEG with predictor 1, whose `samples` fill lines of
    /// `line` samples. Every category has the 5-bit code of its own number.
    fn encode_ljpeg(components: usize, line: usize, samples: &[u16]) -> Vec<u8> {
        let n = components as u8;
        let mut out = vec![0xFF, 0xD8, 0xFF, 0xC4, 0, 19 + 16, 0];
        out.extend((1..=16).map(|length| if length == 5 { 16 } else { 0 }));
        out.extend(0..16u8);
        out.extend([0xFF, 0xC3, 0, 8 + 3 * n, 14]);
        out.extend(((samples.len() / line) as u16).to_be_bytes());
        out.extend(((line / components) as u16).to_be_bytes());
        out.push(n);
        out.extend((1..=n).flat_map(|id| [id, 0x11, 0]));
        out.extend([0xFF, 0xDA, 0, 6 + 2 * n, n]);
        out.extend((1..=n).flat_map(|id| [id, 0]));
        out.extend([1, 0, 0]);

        let mut bits = Vec::new();
        let mut put = |value: u32, length: u32| {
            bits.extend((0..length).rev().map(|i| (value >> i & 1) as u8));
        };
        for (i, &sample) in samples.iter().enumerate() {
            let predicted = match (i % line >= components, i >= line) {
                (true, _) => samples[i - components].into(),
                (false, true) => samples[i - line].into(),
                (false, false) => 1 << 13,
            };
            let diff = i32::from(sample) - predicted;
            let category = 32 - diff.unsigned_abs().leading_zeros();
            put(category, 5);
            put((diff - i32::from(diff < 0)) as u32, category);
        }
        bits.resize(bits.len().next_multiple_of(8), 1);
        for byte in bits.chunks(8) {
            let byte = byte.iter().fold(0, |byte, bit| byte << 1 | bit);
            out.push(byte);
            if byte == 0xFF {
                out.push(0);
            }
        }
        out.extend([0xFF, 0xD9]);
        out
    }

    /// A CR2 with `jpeg` as its sensor data, and a larger JPEG preview in IFD 0.
    /// `edit` changes IFD 3.
    fn build_cr2(jpeg: &[u8], edit: impl Fn(&mut Ifd)) -> Vec<u8> {
        use gamut_ifd::{ByteOrder, TiffFile, Variant, write};

        let build = |offset: u32| {
            let mut ifd0 = Ifd::new();
            ifd0.set(tags::MAKE, Value::Ascii("Canon".into()));
            ifd0.set(tags::MODEL, Value::Ascii("Canon EOS 450D".into()));
            ifd0.set(tags::IMAGE_WIDTH, Value::Short(vec![4272]));
            ifd0.set(tags::IMAGE_LENGTH, Value::Short(vec![2848]));
            ifd0.set(tags::COMPRESSION, Value::Short(vec![6]));
            let mut raw = Ifd::new();
            raw.set(tags::COMPRESSION, Value::Short(vec![6]));
            raw.set(tags::STRIP_OFFSETS, Value::Long(vec![offset]));
            raw.set(
                tags::STRIP_BYTE_COUNTS,
                Value::Long(vec![jpeg.len() as u32]),
            );
            edit(&mut raw);
            let mut thumbnail = Ifd::new();
            thumbnail.set(tags::COMPRESSION, Value::Short(vec![6]));
            let ifds = vec![ifd0, thumbnail.clone(), thumbnail, raw];
            write(&TiffFile::new(
                ByteOrder::LittleEndian,
                Variant::Classic,
                ifds,
            ))
            .unwrap()
        };
        let mut data = build(1);
        data = build(data.len() as u32);
        data.extend(jpeg);
        data
    }

    fn slices(value: [u16; 3]) -> impl Fn(&mut Ifd) {
        move |raw| raw.set(TAG_CR2_SLICE, Value::Short(value.to_vec()))
    }

    fn open(data: Vec<u8>) -> RawResult<Cr2File<Cursor<Vec<u8>>>> {
        Cr2File::parse(Cursor::new(data))
    }

    /// The stream order of `image`, `width` samples to a row, cut at `widths`.
    fn slice(image: &[u16], width: usize, widths: &[usize]) -> Vec<u16> {
        let mut stream = Vec::new();
        let mut x = 0;
        for &w in widths {
            for row in image.chunks(width) {
                stream.extend(&row[x..x + w]);
            }
            x += w;
        }
        stream
    }

    fn image(samples: u16) -> Vec<u16> {
        (0..samples).map(|i| i * 97 % 16384).collect()
    }

    #[test]
    fn slices_are_put_side_by_side() {
        // Slices of 6, 6, and 4 against JPEG lines of 16: no boundary lines up.
        let image = image(16 * 6);
        let stream = slice(&image, 16, &[6, 6, 4]);
        for components in [1, 2, 4] {
            let jpeg = encode_ljpeg(components, 16, &stream);
            let mut file = open(build_cr2(&jpeg, slices([2, 6, 4]))).unwrap();
            let raw = file.decode_raw().unwrap();
            assert_eq!((raw.width(), raw.height()), (16, 6));
            assert_eq!(raw.data, image, "{components} components");
        }
    }

    #[test]
    fn without_slices_components_are_neighbours_in_a_row() {
        let image = image(8 * 4);
        for components in [1, 2, 4] {
            let jpeg = encode_ljpeg(components, 8, &image);
            for data in [
                build_cr2(&jpeg, |_| {}),
                build_cr2(&jpeg, slices([0, 0, 8])),
            ] {
                let raw = open(data).unwrap().decode_raw().unwrap();
                assert_eq!((raw.width(), raw.height()), (8, 4));
                assert_eq!(raw.data, image);
            }
        }
    }

    #[test]
    fn the_colour_pattern_comes_from_the_raw_ifd() {
        let samples = image(32);
        let pattern = |number: Option<u32>| {
            let data = build_cr2(&encode_ljpeg(2, 4, &samples), |raw| {
                if let Some(number) = number {
                    raw.set(TAG_CR2_CFA_PATTERN, Value::Long(vec![number]));
                }
            });
            open(data).unwrap().decode_raw().unwrap().cfa_pattern()
        };
        assert_eq!(pattern(None), CfaPattern::Rggb);
        assert_eq!(pattern(Some(1)), CfaPattern::Rggb);
        assert_eq!(pattern(Some(2)), CfaPattern::Bggr);
        assert_eq!(pattern(Some(3)), CfaPattern::Gbrg);
        assert_eq!(pattern(Some(4)), CfaPattern::Grbg);
    }

    /// The EOS 5D Mark IV arrangement: a JPEG line is two sensor rows.
    #[test]
    fn a_jpeg_line_can_hold_two_sensor_rows() {
        let image = image(8 * 4);
        let jpeg = encode_ljpeg(4, 16, &image);
        let stated = |raw: &mut Ifd| {
            raw.set(tags::IMAGE_WIDTH, Value::Short(vec![8]));
            raw.set(tags::IMAGE_LENGTH, Value::Short(vec![4]));
        };
        let raw = open(build_cr2(&jpeg, stated)).unwrap().decode_raw();
        assert_eq!(raw.unwrap().data, image);

        let sliced = encode_ljpeg(4, 16, &slice(&image, 8, &[4, 4]));
        let raw = open(build_cr2(&sliced, slices([1, 4, 4])))
            .unwrap()
            .decode_raw()
            .unwrap();
        assert_eq!((raw.width(), raw.height()), (8, 4));
        assert_eq!(raw.data, image);
    }

    #[test]
    fn size_and_depth_come_from_the_frame_not_the_preview() {
        let mut jpeg = encode_ljpeg(2, 8, &image(8 * 4));
        let sof = jpeg.windows(2).position(|w| w == [0xFF, 0xC3]).unwrap();
        jpeg[sof + 4] = 12;
        let file = open(build_cr2(&jpeg, |_| {})).unwrap();
        let metadata = file.metadata().unwrap();
        assert_eq!(metadata.sensor_size, Dimensions::new(8, 4).unwrap());
        assert_eq!((metadata.bit_depth, metadata.white_level), (12, 4095));
    }

    #[test]
    fn a_preview_never_stands_in_for_the_raw_ifd() {
        let with_preview = |raw: &mut Ifd| {
            raw.remove(tags::STRIP_OFFSETS);
        };
        let result = open(build_cr2(&encode_ljpeg(2, 8, &image(32)), with_preview));
        assert!(matches!(result, Err(RawError::Format(FormatError::Cr2(_)))));
    }

    #[test]
    fn sraw_is_unsupported_but_opens() {
        let jpeg = encode_ljpeg(3, 12, &image(12 * 2));
        let mut file = open(build_cr2(&jpeg, |_| {})).unwrap();
        assert_eq!(
            file.metadata().unwrap().sensor_size,
            Dimensions::new(4, 2).unwrap()
        );
        assert!(file.decode_raw().unwrap_err().is_unsupported());
    }

    #[test]
    fn another_compression_is_unsupported_but_opens_if_the_ifd_states_a_size() {
        let uncompressed = |raw: &mut Ifd| raw.set(tags::COMPRESSION, Value::Short(vec![1]));
        let result = open(build_cr2(&[0; 64], uncompressed));
        assert!(result.unwrap_err().is_unsupported());

        let mut file = open(build_cr2(&[0; 64], |raw| {
            uncompressed(raw);
            raw.set(tags::IMAGE_WIDTH, Value::Short(vec![8]));
            raw.set(tags::IMAGE_LENGTH, Value::Short(vec![4]));
        }))
        .unwrap();
        let metadata = file.metadata().unwrap();
        assert_eq!(metadata.model, "Canon EOS 450D");
        assert_eq!(metadata.sensor_size, Dimensions::new(8, 4).unwrap());
        assert!(file.decode_raw().unwrap_err().is_unsupported());
    }

    #[test]
    fn slices_that_do_not_fit_the_sensor_are_refused() {
        let jpeg = encode_ljpeg(2, 8, &image(8 * 4));
        for value in [[2, 3, 3], [1, 0, 8], [1, 4, 0]] {
            let result = open(build_cr2(&jpeg, slices(value)));
            assert!(
                matches!(result, Err(RawError::Format(FormatError::Cr2(_)))),
                "{value:?}"
            );
        }
        // The stated size fits the frame, but the slices are narrower.
        let narrow = |raw: &mut Ifd| {
            raw.set(tags::IMAGE_WIDTH, Value::Short(vec![8]));
            raw.set(tags::IMAGE_LENGTH, Value::Short(vec![4]));
            raw.set(TAG_CR2_SLICE, Value::Short(vec![1, 2, 2]));
        };
        let result = open(build_cr2(&jpeg, narrow)).unwrap().decode_raw();
        assert!(matches!(result, Err(RawError::Format(FormatError::Cr2(_)))));
    }

    #[test]
    fn decode_is_held_to_its_limits() {
        let data = build_cr2(&encode_ljpeg(2, 8, &image(8 * 4)), |_| {});
        let decode = |limits| {
            let cr2 = open(data.clone()).unwrap();
            cr2.with_limits(limits).decode_raw()
        };
        let limits = DecodeLimits::new();
        assert!(decode(limits.with_max_pixels(32).with_max_image_bytes(64)).is_ok());
        for limits in [
            limits.with_max_pixels(31),
            limits.with_max_width(7),
            limits.with_max_height(3),
            limits.with_max_image_bytes(63),
        ] {
            let error = decode(limits).unwrap_err();
            assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
        }
    }

    #[test]
    fn a_file_cut_short_still_opens_when_the_ifd_states_its_size() {
        let jpeg = encode_ljpeg(2, 8, &image(8 * 4));
        let mut data = build_cr2(&jpeg, |raw| {
            raw.set(tags::IMAGE_WIDTH, Value::Short(vec![8]));
            raw.set(tags::IMAGE_LENGTH, Value::Short(vec![4]));
        });
        data.truncate(data.len() - jpeg.len());
        let mut file = open(data).unwrap();
        assert_eq!(file.metadata().unwrap().sensor_size.width(), 8);
        assert!(file.decode_raw().is_err());
    }
}
