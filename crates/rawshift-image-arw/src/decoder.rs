//! Sony ARW format support.
//!
//! This module provides parsing for Sony Alpha Raw (ARW) files,
//! which are based on the TIFF container format with Sony-specific extensions.
//!
//! IFD structure walking is backed by [`gamut_ifd`]; Sony tag semantics stay
//! here (see [`rawshift_image_ifd::tags`]).

use std::io::{Read, Seek};
use std::marker::PhantomData;

use gamut_core::DecodeLimits;
use gamut_ifd::{ByteOrder, Ifd, IfdReader, Value, Variant};

use rawshift_image_core::image::{
    CfaPattern, Dimensions, Point, RawImage, Rect, white_level_from_bit_depth,
};
use rawshift_image_core::metadata::{SonyCorrectionParams, SonyLensCorrection};
use rawshift_image_core::{FormatError, ParseError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use rawshift_image_ifd::tags;
use rawshift_image_ljpeg::LjpegDecoder;

use crate::lossy;

/// Metadata extracted from a Sony ARW file.
#[derive(Debug, Clone)]
pub struct ArwMetadata {
    /// Camera manufacturer (always "SONY" for ARW)
    pub make: String,
    /// Camera model (e.g., "ILCE-6700")
    pub model: String,
    /// Full sensor dimensions
    pub sensor_size: Dimensions,
    /// Active/crop area
    pub active_area: Rect,
    /// Nominal bits per decoded sample (typically 12 or 14).
    ///
    /// Always 14 for lossy data, whatever `BitsPerSample` says. Single lossy samples
    /// can need more; see [`ArwFile::decode_raw`].
    pub bit_depth: u8,
    /// CFA pattern (Bayer arrangement)
    pub cfa_pattern: CfaPattern,
    /// Compression type used
    pub compression: u16,
    /// Black level values (per CFA channel)
    pub black_levels: [u16; 4],
    /// White/saturation level: the file's `WhiteLevel`, or the highest value of
    /// `bit_depth` if it has none
    pub white_level: u16,
    /// Offset to raw data (for strip-based storage)
    pub raw_data_offset: u64,
    /// Size of raw data in bytes
    pub raw_data_size: u64,
    /// Tile width (0 if strip-based)
    pub tile_width: u32,
    /// Tile height (0 if strip-based)
    pub tile_height: u32,
    /// Tile offsets (empty if strip-based)
    pub tile_offsets: Vec<u64>,
    /// Tile byte counts (empty if strip-based)
    pub tile_byte_counts: Vec<u64>,
    /// As Shot Neutral (converted from WB multipliers if found)
    pub as_shot_neutral: Option<[f64; 3]>,
    /// EXIF exposure/capture settings
    pub exif: rawshift_image_core::metadata::ExifInfo,
    /// Date/time information
    pub datetime: rawshift_image_core::metadata::DateTimeInfo,
    /// GPS location data
    pub gps: rawshift_image_core::metadata::GpsInfo,
    /// Lens make
    pub lens_make: Option<String>,
    /// Lens model
    pub lens_model: Option<String>,
    /// EXIF orientation tag (1-8)
    pub orientation: Option<u16>,
    /// `SonyToneCurve` points, which decode the lossy storage
    pub tone_curve: Option<[u16; 4]>,
    /// Lens correction modes and coefficients
    pub lens_correction: SonyLensCorrection,
}

/// How an ARW stores its sensor data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Storage {
    /// Tiled lossless JPEG, or one lossless JPEG strip.
    LosslessJpeg,
    /// One 16-bit integer per pixel, in the container's byte order.
    Uncompressed,
    /// ARW 2 lossy, one byte per pixel. See [`crate::lossy`].
    Lossy,
}

impl Storage {
    /// Names the storage from `Compression` and the size of the strip, which must
    /// be read together: Sony reuses one compression code for several layouts.
    fn detect(compression: u16, size: Dimensions, strip_bytes: u64) -> Option<Self> {
        let pixels = u64::from(size.width()) * u64::from(size.height());
        match compression {
            7 => Some(Self::LosslessJpeg),
            1 if pixels.checked_mul(2) == Some(strip_bytes) => Some(Self::Uncompressed),
            32767 if pixels == strip_bytes => Some(Self::Lossy),
            _ => None,
        }
    }
}

/// Reads the lens correction tags of the raw SubIFD.
fn lens_correction(raw_ifd: &Ifd) -> SonyLensCorrection {
    let mode = |tag| ifd::first_u32(raw_ifd, tag).and_then(|mode| u16::try_from(mode).ok());
    let params = |tag| match raw_ifd.get(tag)? {
        Value::SShort(values) => {
            let params = SonyCorrectionParams::from_tag_values(values);
            if params.is_none() {
                tracing::warn!("Lens correction tag 0x{tag:04X} has an invalid count");
            }
            params
        }
        _ => None,
    };
    SonyLensCorrection {
        vignetting_mode: mode(tags::SONY_VIGNETTING_CORRECTION),
        vignetting: params(tags::SONY_VIGNETTING_CORR_PARAMS),
        chromatic_aberration_mode: mode(tags::SONY_CHROMATIC_ABERRATION_CORRECTION),
        chromatic_aberration: params(tags::SONY_CHROMATIC_ABERRATION_CORR_PARAMS),
        distortion_mode: mode(tags::SONY_DISTORTION_CORRECTION),
        distortion: params(tags::SONY_DISTORTION_CORR_PARAMS),
    }
}

/// Decodes the lossless JPEG tiles of an image of `size`.
fn decode_tiles(data: &[u8], metadata: &ArwMetadata, limits: DecodeLimits) -> RawResult<Vec<u16>> {
    let width = metadata.sensor_size.width() as usize;
    let height = metadata.sensor_size.height() as usize;
    let tile_w = metadata.tile_width as usize;
    let tile_h = metadata.tile_height as usize;
    let tiles_x = width.div_ceil(tile_w);

    let (offsets, sizes) = (&metadata.tile_offsets, &metadata.tile_byte_counts);
    let expected = tiles_x.saturating_mul(height.div_ceil(tile_h));
    if offsets.len() != expected || sizes.len() != expected {
        return Err(RawError::Format(FormatError::Decompression(format!(
            "{} tile offsets and {} tile sizes for {expected} tiles",
            offsets.len(),
            sizes.len()
        ))));
    }

    // A tile can be larger than the image, and is decoded whole.
    ifd::check_budget(
        "ARW tile decode",
        metadata.tile_width,
        metadata.tile_height,
        limits,
    )?;

    let mut output = vec![0u16; width * height];
    for (index, (&offset, &size)) in offsets.iter().zip(sizes).enumerate() {
        let tile = ifd::read_range(data, offset, size as usize)?;
        // The JPEG frame is half the tile's width and height, with one component
        // for each position in the 2x2 CFA block, so it is given the real size.
        let mut decoder = LjpegDecoder::new();
        decoder.set_dimensions(metadata.tile_width, metadata.tile_height);
        let tile = decoder.decode(tile).inspect_err(|e| {
            tracing::warn!("Failed to decode tile {index}: {e}");
        })?;

        // Tiles in the last column and row reach past the image.
        let (x, y) = (index % tiles_x * tile_w, index / tiles_x * tile_h);
        let visible = tile_w.min(width - x);
        for (row, pixels) in tile.chunks_exact(tile_w).enumerate().take(height - y) {
            let start = (y + row) * width + x;
            output[start..start + visible].copy_from_slice(&pixels[..visible]);
        }
    }
    Ok(output)
}

/// Parsed Sony ARW file.
pub struct ArwFile<R> {
    /// The whole file, read into memory (IFD offsets are absolute).
    data: Vec<u8>,
    /// The container byte order.
    order: ByteOrder,
    /// Classic TIFF or BigTIFF.
    variant: Variant,
    /// The main IFD chain (with SubIFDs/Exif/GPS pointer groups resolved)
    ifds: Vec<Ifd>,
    /// The SubIFD containing the raw image (ifd_index, sub_ifd_index within
    /// the SubIFDs pointer group)
    raw_ifd_index: Option<(usize, usize)>,
    /// Extracted metadata
    metadata: Option<ArwMetadata>,
    limits: DecodeLimits,
    /// The reader type this file was parsed from.
    _reader: PhantomData<R>,
}

impl<R: Read + Seek> ArwFile<R> {
    /// Parse a Sony ARW file.
    pub fn parse(reader: R) -> RawResult<Self> {
        let data = ifd::read_all(reader)?;
        let tree = ifd::parse_tree(&data, "ARW: TIFF structure")?;

        // Find the raw SubIFD
        let raw_ifd_index = Self::find_raw_ifd(&tree.ifds);

        let mut arw = ArwFile {
            data,
            order: tree.order,
            variant: tree.variant,
            ifds: tree.ifds,
            raw_ifd_index,
            metadata: None,
            limits: DecodeLimits::new(),
            _reader: PhantomData,
        };

        // Extract metadata
        arw.extract_metadata()?;

        Ok(arw)
    }

    /// Find the SubIFD containing the raw image data.
    ///
    /// The raw SubIFD typically has:
    /// - PhotometricInterpretation = CFA (32803)
    /// - Largest dimensions
    /// - BitsPerSample = 12 or 14
    fn find_raw_ifd(ifds: &[Ifd]) -> Option<(usize, usize)> {
        let mut best_match: Option<(usize, usize, u64)> = None;

        for (ifd_idx, ifd) in ifds.iter().enumerate() {
            for (sub_idx, sub_ifd) in ifd::sub_ifd_group(ifd, tags::SUB_IFDS).iter().enumerate() {
                // Check for CFA photometric interpretation (CFA is 32803)
                if sub_ifd.get_u32(tags::PHOTOMETRIC_INTERPRETATION) == Some(32803) {
                    // Get dimensions
                    let width = ifd::first_u32(sub_ifd, tags::IMAGE_WIDTH).unwrap_or(0);
                    let height = ifd::first_u32(sub_ifd, tags::IMAGE_LENGTH).unwrap_or(0);

                    let pixel_count = width as u64 * height as u64;

                    // Keep the largest one
                    if best_match.is_none() || best_match.as_ref().unwrap().2 < pixel_count {
                        best_match = Some((ifd_idx, sub_idx, pixel_count));
                    }
                }
            }
        }

        best_match.map(|(ifd_idx, sub_idx, _)| (ifd_idx, sub_idx))
    }

    /// Get the raw SubIFD.
    fn raw_ifd(&self) -> Option<&Ifd> {
        self.raw_ifd_index.map(|(ifd_idx, sub_idx)| {
            &ifd::sub_ifd_group(&self.ifds[ifd_idx], tags::SUB_IFDS)[sub_idx]
        })
    }

    /// Get the main IFD (IFD0).
    fn ifd0(&self) -> Option<&Ifd> {
        self.ifds.first()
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
    pub fn metadata(&self) -> Option<&ArwMetadata> {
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

        // Validate this is a Sony file
        if !make.to_uppercase().contains("SONY") {
            return Err(RawError::Unsupported(format!(
                "Not a Sony file (Make: {})",
                make
            )));
        }

        // Extract Model
        let model = ifd::ascii_tag(ifd0, tags::MODEL).unwrap_or_default();

        // Get the raw SubIFD
        let raw_ifd = self
            .raw_ifd()
            .ok_or_else(|| RawError::Unsupported("Could not find raw SubIFD".to_string()))?;

        // Extract dimensions from raw SubIFD
        let sensor_size = ifd::dimensions(raw_ifd)?;

        // Extract compression
        let compression = ifd::first_u32(raw_ifd, tags::COMPRESSION).unwrap_or(1) as u16;

        // Get raw data location from strips (Sony typically uses a single strip)
        let (raw_data_offset, raw_data_size) = if let (Some(offsets), Some(counts)) = (
            raw_ifd.get(tags::STRIP_OFFSETS),
            raw_ifd.get(tags::STRIP_BYTE_COUNTS),
        ) {
            (offsets.as_u64().unwrap_or(0), counts.as_u64().unwrap_or(0))
        } else {
            (0, 0)
        };

        // Extract bit depth. Some bodies call lossy data 8- or 12-bit, but its tone
        // curve restores the 14-bit scale.
        let bit_depth = match Storage::detect(compression, sensor_size, raw_data_size) {
            Some(Storage::Lossy) => 14,
            _ => raw_ifd
                .get(tags::BITS_PER_SAMPLE)
                .and_then(Value::as_u32)
                .unwrap_or(14) as u8, // Default for modern Sony cameras
        };

        // Extract CFA pattern (Sony typically uses RGGB)
        let cfa_pattern = raw_ifd
            .get(tags::CFA_PATTERN)
            .and_then(Value::as_bytes)
            .filter(|bytes| bytes.len() >= 4)
            .and_then(|bytes| CfaPattern::from_array([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .unwrap_or(CfaPattern::Rggb);

        // Extract crop/active area: the DNG-style default crop, or the full
        // sensor when it is absent, short, or empty.
        let default_crop = match (
            raw_ifd.get_u32_vec(tags::DEFAULT_CROP_ORIGIN).as_deref(),
            raw_ifd.get_u32_vec(tags::DEFAULT_CROP_SIZE).as_deref(),
        ) {
            (Some([x, y, ..]), Some([w, h, ..])) => Rect::from_coords(*x, *y, *w, *h),
            _ => None,
        };
        let active_area = default_crop.unwrap_or(Rect::new(Point::ORIGIN, sensor_size));

        // Extract black levels
        let black_levels = if let Some(entry) = raw_ifd.get(tags::BLACK_LEVEL) {
            if let Some(vec) = entry.as_u32_vec() {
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
            [512, 512, 512, 512] // Sony default
        };

        // Extract white level
        let white_level = raw_ifd
            .get(tags::WHITE_LEVEL)
            .and_then(Value::as_u32)
            .unwrap_or(white_level_from_bit_depth(bit_depth) as u32)
            as u16;

        // Get tile dimensions
        let tile_width = ifd::first_u32(raw_ifd, tags::TILE_WIDTH).unwrap_or(0);
        let tile_height = ifd::first_u32(raw_ifd, tags::TILE_LENGTH).unwrap_or(0);

        // Get tile offsets and byte counts
        let tile_offsets: Vec<u64> = raw_ifd
            .get_u32_vec(tags::TILE_OFFSETS)
            .map(|v| v.into_iter().map(u64::from).collect())
            .unwrap_or_default();

        let tile_byte_counts: Vec<u64> = raw_ifd
            .get_u32_vec(tags::TILE_BYTE_COUNTS)
            .map(|v| v.into_iter().map(u64::from).collect())
            .unwrap_or_default();

        // Extract White Balance from raw SubIFD first (most reliable for newer Sony cameras).
        // Sony ILCE series cameras (e.g., ILCE-6700) store WB_RGGBLevels (0x7313) as
        // SSHORT values directly in the raw SubIFD, not in the MakerNote.
        let mut as_shot_neutral: Option<[f64; 3]> = None;

        if let Some(value) = raw_ifd.get(tags::SONY_WB_RGGB_LEVELS) {
            let vals_opt: Option<(f64, f64, f64, f64)> = match value {
                Value::SShort(vals) if vals.len() >= 4 => Some((
                    vals[0] as f64,
                    vals[1] as f64,
                    vals[2] as f64,
                    vals[3] as f64,
                )),
                Value::Short(vals) if vals.len() >= 4 => Some((
                    vals[0] as f64,
                    vals[1] as f64,
                    vals[2] as f64,
                    vals[3] as f64,
                )),
                _ => None,
            };
            if let Some((r, g1, g2, b)) = vals_opt {
                let g = (g1 + g2) / 2.0;
                if r > 0.0 && g > 0.0 && b > 0.0 {
                    as_shot_neutral = Some([g / r, 1.0, g / b]);
                    tracing::debug!(
                        "Found WB_RGGBLevels in raw SubIFD (0x7313): RGGB=[{},{},{},{}] -> AsShotNeutral={:?}",
                        r,
                        g1,
                        g2,
                        b,
                        as_shot_neutral
                    );
                }
            }
        }

        // Fallback: extract White Balance from MakerNote if not found in raw SubIFD.
        // MakerNote is usually in the EXIF IFD
        let makernote_value = if let Some(exif_ifd) = ifd::exif_ifd(ifd0) {
            tracing::debug!("Found Exif IFD");
            exif_ifd.get(tags::MAKER_NOTE)
        } else {
            // Sometimes directly in IFD0?
            ifd0.get(tags::MAKER_NOTE)
        };

        if as_shot_neutral.is_none()
            && let Some(Value::Undefined(bytes)) = makernote_value
        {
            tracing::debug!("Found Sony MakerNote ({} bytes).", bytes.len());

            use std::io::Cursor;

            let offset = if bytes.starts_with(b"SONY DSC ") || bytes.starts_with(b"SONY CAM ") {
                12
            } else {
                0
            };

            if bytes.len() > offset {
                let mut cursor = Cursor::new(&bytes[offset..]);
                let mut buf2 = [0u8; 2];
                if cursor.read_exact(&mut buf2).is_ok() {
                    let count = u16::from_le_bytes(buf2);
                    tracing::debug!("Scanning {} MakerNote entries...", count);

                    for _ in 0..count {
                        // 12 bytes per entry
                        let mut entry_buf = [0u8; 12];
                        if cursor.read_exact(&mut entry_buf).is_ok() {
                            let tag_id = u16::from_le_bytes([entry_buf[0], entry_buf[1]]);
                            let _type_code = u16::from_le_bytes([entry_buf[2], entry_buf[3]]);
                            let _count = u32::from_le_bytes([
                                entry_buf[4],
                                entry_buf[5],
                                entry_buf[6],
                                entry_buf[7],
                            ]);
                            let value_offset = u32::from_le_bytes([
                                entry_buf[8],
                                entry_buf[9],
                                entry_buf[10],
                                entry_buf[11],
                            ]);

                            tracing::debug!(
                                "MakerNote Tag: 0x{:04X} Offset: {}",
                                tag_id,
                                value_offset
                            );

                            // Extract data from Tag 0x7313 (WB_RGGBLevels)
                            // This is the standard Sony WB tag. Values are Multipliers/Gains.
                            if tag_id == 0x7313 {
                                let mut v1 = 0;
                                let mut v2 = 0;
                                let mut v3 = 0;
                                let mut v4 = 0;

                                // Try Absolute Offset (into the whole file)
                                let mut found_abs = false;
                                let abs = value_offset as usize;
                                if let Some(v) =
                                    abs.checked_add(8).and_then(|end| self.data.get(abs..end))
                                {
                                    v1 = u16::from_le_bytes([v[0], v[1]]);
                                    v2 = u16::from_le_bytes([v[2], v[3]]);
                                    v3 = u16::from_le_bytes([v[4], v[5]]);
                                    v4 = u16::from_le_bytes([v[6], v[7]]);
                                    if v1 > 0 || v2 > 0 {
                                        found_abs = true;
                                    }
                                }

                                if !found_abs {
                                    let off = value_offset as usize;
                                    if off + 8 <= bytes.len() {
                                        let v = &bytes[off..off + 8];
                                        v1 = u16::from_le_bytes([v[0], v[1]]);
                                        v2 = u16::from_le_bytes([v[2], v[3]]);
                                        v3 = u16::from_le_bytes([v[4], v[5]]);
                                        v4 = u16::from_le_bytes([v[6], v[7]]);
                                    }
                                }

                                if v1 > 0 && v2 > 0 && v3 > 0 && v4 > 0 {
                                    // RGGB Layout for this tag: R, G, G, B
                                    // These are GAINS (Multipliers).
                                    // To convert to AsShotNeutral (Scene Levels), we invert them.
                                    // AsShotNeutral = [1/Gain_R, 1/Gain_G, 1/Gain_B]

                                    let r_gain = v1 as f64;
                                    let g_gain = (v2 as f64 + v3 as f64) / 2.0;
                                    let b_gain = v4 as f64;

                                    // Normalize so Green Neutral = 1.0.
                                    // Neutral_R = (1/R_Gain) / (1/G_Gain) = G_Gain / R_Gain.

                                    as_shot_neutral = Some([g_gain / r_gain, 1.0, g_gain / b_gain]);

                                    tracing::debug!(
                                        "Found WB_RGGBLevels (0x7313): Gains=[{}, {}, {}] -> AsShotNeutral={:?}",
                                        r_gain,
                                        g_gain,
                                        b_gain,
                                        as_shot_neutral
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }

        // Check for Sony SR2 SubIFD (Tag 0x02BC) which often contains the WB data
        if as_shot_neutral.is_none()
            && let Some(val) = ifd0.get(tags::SONY_SR2_PRIVATE)
        {
            tracing::debug!("Found Tag 0x02BC (SR2 Offset Candidate): {:?}", val);

            let offset_opt = match val {
                Value::Long(v) | Value::Ifd(v) if !v.is_empty() => Some(v[0]),
                Value::Short(v) if !v.is_empty() => Some(v[0] as u32),
                _ => None,
            };

            if let Some(offset) = offset_opt {
                tracing::debug!("Found Sony SR2 SubIFD at offset {}", offset);
                // The SR2 block is a directory at an absolute file offset; read
                // it lazily so a garbled (encrypted) entry only fails its own
                // value fetch, not the whole directory.
                let mut sr2_reader =
                    IfdReader::with_layout(&self.data[..], self.order, self.variant);
                match sr2_reader.read_ifd(u64::from(offset)) {
                    Ok(sr2_ifd) => {
                        // Check for WB_RGGBLevels (0x7313)
                        if let Some(wb_entry) = sr2_ifd.entry(tags::SONY_WB_RGGB_LEVELS) {
                            match sr2_reader.value(wb_entry) {
                                Ok(Value::Short(vals)) if vals.len() >= 4 => {
                                    let v1 = vals[0];
                                    let v2 = vals[1];
                                    let v3 = vals[2];
                                    let v4 = vals[3];

                                    tracing::debug!("Found WB Levels: {:?}", vals);

                                    if v1 > 0 && v2 > 0 && v3 > 0 && v4 > 0 {
                                        let r_gain = v1 as f64;
                                        let g_gain = (v2 as f64 + v3 as f64) / 2.0;
                                        let b_gain = v4 as f64;

                                        as_shot_neutral =
                                            Some([g_gain / r_gain, 1.0, g_gain / b_gain]);
                                        tracing::debug!(
                                            "Found WB_RGGBLevels in SR2: Gains=[{}, {}, {}] -> AsShotNeutral={:?}",
                                            r_gain,
                                            g_gain,
                                            b_gain,
                                            as_shot_neutral
                                        );
                                    }
                                }
                                Ok(other_val) => tracing::warn!(
                                    "WB_RGGBLevels (0x7313) has unexpected value: {:?}",
                                    other_val
                                ),
                                Err(e) => {
                                    tracing::warn!("Failed to read WB_RGGBLevels (0x7313): {}", e)
                                }
                            }
                        } else {
                            tracing::debug!(
                                "SR2 SubIFD parsed but WB_RGGBLevels (0x7313) not found"
                            );
                        }
                    }
                    Err(e) => {
                        tracing::warn!("Failed to parse SR2 SubIFD at {}: {}", offset, e)
                    }
                }
            } else {
                tracing::warn!(
                    "Tag 0x02BC found but value not a valid offset (found {:?})",
                    val
                );
            }
        }

        // Extract EXIF/GPS/DateTime/orientation from IFD0
        let exif = ifd::extract_exif(ifd0);
        let datetime = ifd::extract_datetime(ifd0);
        let gps = ifd::extract_gps(ifd0);
        let (lens_make, lens_model) = ifd::extract_lens_info(ifd0);
        let orientation = ifd::extract_orientation(ifd0);

        let tone_curve = match raw_ifd.get(tags::SONY_TONE_CURVE) {
            Some(Value::Short(points)) => points.as_slice().try_into().ok(),
            _ => None,
        };
        let lens_correction = lens_correction(raw_ifd);

        self.metadata = Some(ArwMetadata {
            make,
            model,
            sensor_size,
            active_area,
            bit_depth,
            cfa_pattern,
            compression,
            black_levels,
            white_level,
            raw_data_offset,
            raw_data_size,
            tile_width,
            tile_height,
            tile_offsets,
            tile_byte_counts,
            as_shot_neutral,
            exif,
            datetime,
            gps,
            lens_make,
            lens_model,
            orientation,
            tone_curve,
            lens_correction,
        });

        Ok(())
    }

    /// Validate that this is a Sony ARW file.
    pub fn validate(&self) -> RawResult<()> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| RawError::Unsupported("Metadata not extracted".to_string()))?;

        // Check for Sony
        if !metadata.make.to_uppercase().contains("SONY") {
            return Err(RawError::Unsupported(format!(
                "Not a Sony camera: {}",
                metadata.make
            )));
        }

        // Verify Model name (per Sony ARW specs)
        let model = metadata.model.to_uppercase();
        if !model.contains("ILCE")
            && !model.contains("ILCA")
            && !model.contains("NEX")
            && !model.contains("SLT")
            && !model.contains("DSC")
            && !model.contains("ALPHA")
        {
            tracing::warn!(
                "Model '{}' does not contain standard Sony naming (ILCE, ILCA, etc.)",
                metadata.model
            );
        }

        // Check for raw data
        if metadata.raw_data_offset == 0 || metadata.raw_data_size == 0 {
            return Err(RawError::Unsupported("No raw data found".to_string()));
        }

        Ok(())
    }

    /// Read raw data as a byte vector.
    ///
    /// This retrieves the compressed raw data stream from the file.
    pub fn read_raw_data(&mut self) -> RawResult<Vec<u8>> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| RawError::Unsupported("Metadata not extracted".to_string()))?;

        let offset = metadata.raw_data_offset;
        let size = metadata.raw_data_size as usize;

        Ok(ifd::read_range(&self.data, offset, size)?.to_vec())
    }

    /// Extract the embedded JPEG thumbnail from IFD 0, if present.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        let ifd0 = match self.ifd0() {
            Some(ifd) => ifd,
            None => return Ok(None),
        };
        ifd::jpeg_thumbnail(&self.data, ifd0)
    }

    /// Decode the raw image data into a RawImage.
    ///
    /// The samples are the sensor values, before black level subtraction. Lossy data
    /// is mapped back to linear values through the tone curve in the file.
    ///
    /// # Range of lossy samples
    /// A lossy file has a [`bit_depth`](RawImage::bit_depth) of 14, and its
    /// [`white_level`](RawImage::white_level) is the file's own, or 16383 if it states
    /// none. Both describe the sensor's scale and are not an upper bound: near
    /// saturation, the coarse steps of the format can round a sample to above the
    /// white level. Such a sample is a rounding error and not highlight detail, but it
    /// is returned as decoded, as LibRaw does. Clamp the samples to the white level
    /// before you pack them into 14 bits or scale them by either value.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for a storage type with no decoder, such as ARW 1,
    /// ARW 6, and pixel-shift files, and [`RawError::LimitExceeded`] for an image,
    /// or a tile of one, past the [limits](Self::with_limits).
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| RawError::Unsupported("Metadata not extracted".to_string()))?;
        let size = metadata.sensor_size;
        let strip = || {
            ifd::read_range(
                &self.data,
                metadata.raw_data_offset,
                metadata.raw_data_size as usize,
            )
        };

        let storage = Storage::detect(metadata.compression, size, metadata.raw_data_size)
            .ok_or_else(|| {
                RawError::Unsupported(format!(
                    "ARW compression {} with {} bytes for {}x{} pixels",
                    metadata.compression,
                    metadata.raw_data_size,
                    size.width(),
                    size.height()
                ))
            })?;
        ifd::check_budget("ARW decode", size.width(), size.height(), self.limits)?;

        let output = match storage {
            Storage::LosslessJpeg
                if !metadata.tile_offsets.is_empty()
                    && metadata.tile_width > 0
                    && metadata.tile_height > 0 =>
            {
                decode_tiles(&self.data, metadata, self.limits)?
            }
            Storage::LosslessJpeg => {
                let mut decoder = LjpegDecoder::new();
                decoder.set_dimensions(size.width(), size.height());
                decoder.decode(strip()?)?
            }
            Storage::Uncompressed => {
                let read = match self.order {
                    ByteOrder::LittleEndian => u16::from_le_bytes,
                    ByteOrder::BigEndian => u16::from_be_bytes,
                };
                strip()?.as_chunks().0.iter().map(|&b| read(b)).collect()
            }
            Storage::Lossy => {
                if !(size.width() as usize).is_multiple_of(lossy::COLUMNS_PER_PAIR) {
                    return Err(RawError::Format(FormatError::Decompression(format!(
                        "Lossy ARW rows are whole 32-pixel blocks, but the width is {}",
                        size.width()
                    ))));
                }
                let points = metadata
                    .tone_curve
                    .ok_or(ParseError::MissingTag(tags::SONY_TONE_CURVE))?;
                lossy::decode(strip()?, &lossy::ToneCurve::new(points))
            }
        };

        let expected_pixels = size
            .num_pixels()
            .expect("sensor pixel count overflows usize");
        if output.len() != expected_pixels {
            return Err(RawError::Format(FormatError::Decompression(format!(
                "Decoded {} pixels, expected {}",
                output.len(),
                expected_pixels
            ))));
        }

        Ok(RawImage::builder(
            size,
            metadata.active_area,
            metadata.bit_depth,
            metadata.cfa_pattern,
        )
        .black_levels(metadata.black_levels)
        .white_level(metadata.white_level)
        .data(output)
        .build())
    }
}

impl<R: Read + Seek> rawshift_image_core::ExtractMetadata for ArwFile<R> {
    fn extract_metadata(&self) -> rawshift_image_core::ImageMetadata {
        use rawshift_image_core::metadata::*;

        let m = self.metadata.as_ref();
        let as_shot_neutral = m.and_then(|x| x.as_shot_neutral);

        ImageMetadata {
            camera: CameraInfo {
                make: m.map(|x| x.make.clone()).unwrap_or_default(),
                model: m.map(|x| x.model.clone()).unwrap_or_default(),
                unique_camera_model: None, // ARW doesn't have this DNG tag
                lens_make: m.and_then(|x| x.lens_make.clone()),
                lens_model: m.and_then(|x| x.lens_model.clone()),
                lens_info: None,
                serial_number: None,
            },
            exif: m.map(|x| x.exif.clone()).unwrap_or_default(),
            datetime: m.map(|x| x.datetime.clone()).unwrap_or_default(),
            gps: m.map(|x| x.gps.clone()).unwrap_or_default(),
            dng_color: DngColorInfo {
                as_shot_neutral,
                ..DngColorInfo::default()
            },
            dng_calibration: DngCalibrationInfo::default(),
            dng_profile: DngProfileInfo::default(),
            sony_lens_correction: m.map(|x| x.lens_correction.clone()).unwrap_or_default(),
            image: ImageInfo {
                orientation: m.and_then(|x| x.orientation),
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{BufReader, Cursor, Write};
    use std::path::PathBuf;

    /// Opens a camera file that fixtures.json pins, by its path under the
    /// workspace's `test_data/`. A file that was not fetched skips the test, or
    /// fails it when `RAWSHIFT_REQUIRE_FIXTURES` is set, as it is by the `test`
    /// tasks in mise.toml.
    fn open_fixture(filename: &str) -> Option<BufReader<File>> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../test_data")
            .join(filename);
        match File::open(&path) {
            Ok(file) => {
                // Not a print macro: the test harness hides those on success.
                let _ = writeln!(std::io::stderr(), "opened fixture {filename}");
                Some(BufReader::new(file))
            }
            Err(e) if std::env::var_os("RAWSHIFT_REQUIRE_FIXTURES").is_some() => {
                panic!("RAWSHIFT_REQUIRE_FIXTURES is set, but {path:?} cannot be opened: {e}")
            }
            Err(_) => {
                eprintln!("Skipping test: {path:?} not found (mise run fixtures:fetch)");
                None
            }
        }
    }

    /// Builds a `width` x 2 ARW with one strip, plus the raw SubIFD tags `extra`.
    fn build_arw(
        order: ByteOrder,
        compression: u16,
        width: u32,
        strip: &[u8],
        extra: &[(u16, Value)],
    ) -> Vec<u8> {
        let build = |offset: u32| {
            let mut raw = Ifd::new();
            raw.set(tags::IMAGE_WIDTH, Value::Long(vec![width]));
            raw.set(tags::IMAGE_LENGTH, Value::Long(vec![2]));
            raw.set(tags::BITS_PER_SAMPLE, Value::Short(vec![12]));
            raw.set(tags::COMPRESSION, Value::Short(vec![compression]));
            raw.set(tags::PHOTOMETRIC_INTERPRETATION, Value::Short(vec![32803]));
            raw.set(tags::STRIP_OFFSETS, Value::Long(vec![offset]));
            raw.set(
                tags::STRIP_BYTE_COUNTS,
                Value::Long(vec![strip.len() as u32]),
            );
            for (tag, value) in extra {
                raw.set(*tag, value.clone());
            }
            let mut ifd0 = Ifd::new();
            ifd0.set(tags::MAKE, Value::Ascii("SONY".to_owned()));
            ifd0.set_sub_ifd(tags::SUB_IFDS, vec![raw]);
            gamut_ifd::write(&gamut_ifd::TiffFile::new(
                order,
                Variant::Classic,
                vec![ifd0],
            ))
            .unwrap()
        };
        let mut data = build(build(0).len() as u32);
        data.extend_from_slice(strip);
        data
    }

    fn open(data: Vec<u8>) -> ArwFile<Cursor<Vec<u8>>> {
        ArwFile::parse(Cursor::new(data)).unwrap()
    }

    #[test]
    fn uncompressed_samples_use_the_byte_order_of_the_container() {
        let strip = [0x34, 0x12, 1, 0, 2, 0, 3, 0];
        let little = build_arw(ByteOrder::LittleEndian, 1, 2, &strip, &[]);
        let image = open(little).decode_raw().unwrap();
        assert_eq!(image.data, [0x1234, 1, 2, 3]);
        let big = build_arw(ByteOrder::BigEndian, 1, 2, &strip, &[]);
        let image = open(big).decode_raw().unwrap();
        assert_eq!(image.data, [0x3412, 0x100, 0x200, 0x300]);
    }

    #[test]
    fn lossy_data_decodes_through_the_tone_curve() {
        // Flat blocks: maximum and minimum are both 1000, at positions 0 and 1.
        let block = (1000u128 | 1000 << 11 | 1 << 26).to_le_bytes();
        let strip = block.repeat(4);
        let curve = Value::Short(vec![8000, 10400, 12900, 14100]);
        let data = build_arw(
            ByteOrder::LittleEndian,
            32767,
            32,
            &strip,
            &[(tags::SONY_TONE_CURVE, curve)],
        );
        let image = open(data).decode_raw().unwrap();
        assert_eq!(image.data, [2000; 64]);
        // BitsPerSample says 12, but the curve restores the 14-bit scale.
        assert_eq!(image.bit_depth(), 14);
        assert_eq!(image.white_level(), 16383);
    }

    #[test]
    fn lossy_samples_above_the_white_level_are_kept() {
        // A saturated maximum of 2021, a minimum of 509, and offsets of 95 steps of
        // 16, which round up to 2029.
        let offsets = (0..14).fold(0u128, |bits, i| bits | 95 << (30 + 7 * i));
        let block = (2021u128 | 509 << 11 | 1 << 26 | offsets).to_le_bytes();
        let curve = Value::Short(vec![8000, 10400, 12900, 14100]);
        let data = build_arw(
            ByteOrder::LittleEndian,
            32767,
            32,
            &block.repeat(4),
            &[(tags::SONY_TONE_CURVE, curve)],
        );
        let image = open(data).decode_raw().unwrap();
        assert_eq!(image.data[..6], [16372, 16372, 1018, 1018, 16628, 16628]);
        assert_eq!(image.bit_depth(), 14);
        assert_eq!(image.white_level(), 16383);
    }

    #[test]
    fn malformed_lossy_files_are_refused() {
        let order = ByteOrder::LittleEndian;
        let no_curve = build_arw(order, 32767, 32, &[0; 64], &[]);
        assert!(matches!(
            open(no_curve).decode_raw(),
            Err(RawError::Parse(ParseError::MissingTag(
                tags::SONY_TONE_CURVE
            )))
        ));
        let curve = (tags::SONY_TONE_CURVE, Value::Short(vec![0; 4]));
        let narrow = build_arw(order, 32767, 24, &[0; 48], std::slice::from_ref(&curve));
        assert!(matches!(
            open(narrow).decode_raw(),
            Err(RawError::Format(FormatError::Decompression(_)))
        ));
        let mut truncated = build_arw(order, 32767, 32, &[0; 64], &[curve]);
        truncated.pop();
        assert!(matches!(
            open(truncated).decode_raw(),
            Err(RawError::Parse(ParseError::OffsetOutOfBounds { .. }))
        ));
    }

    #[test]
    fn storage_without_a_decoder_is_unsupported() {
        // Pixel shift, packed 12-bit, ARW 1, and ARW 6, for 32 x 2 pixels.
        for (compression, bytes) in [(1, 512), (32767, 96), (32767, 50), (32766, 64), (6, 64)] {
            let strip = vec![0; bytes];
            let data = build_arw(ByteOrder::LittleEndian, compression, 32, &strip, &[]);
            assert!(
                matches!(open(data).decode_raw(), Err(RawError::Unsupported(_))),
                "compression {compression}, {bytes} bytes"
            );
        }
    }

    /// Bad tiles used to come out as black squares.
    #[test]
    fn lossless_tiles_that_are_missing_or_undecodable_are_an_error() {
        let tiled = |offsets: Vec<u32>| {
            let sizes = vec![4; offsets.len()];
            let extra = [
                (tags::TILE_WIDTH, Value::Short(vec![16])),
                (tags::TILE_LENGTH, Value::Short(vec![16])),
                (tags::TILE_OFFSETS, Value::Long(offsets)),
                (tags::TILE_BYTE_COUNTS, Value::Long(sizes)),
            ];
            open(build_arw(ByteOrder::LittleEndian, 7, 32, &[0; 4], &extra)).decode_raw()
        };
        for offsets in [vec![0], vec![0, 0], vec![0, 0, 0]] {
            assert!(matches!(
                tiled(offsets),
                Err(RawError::Format(FormatError::Decompression(_)))
            ));
        }
    }

    #[test]
    fn decode_is_held_to_its_limits() {
        let order = ByteOrder::LittleEndian;
        let curve = (tags::SONY_TONE_CURVE, Value::Short(vec![0; 4]));
        // 32 x 2 pixels, which is 128 bytes of samples.
        let limits = DecodeLimits::new();
        for data in [
            build_arw(order, 1, 32, &[0; 128], &[]),
            build_arw(order, 32767, 32, &[0; 64], &[curve]),
        ] {
            let decode = |limits| open(data.clone()).with_limits(limits).decode_raw();
            assert!(decode(limits.with_max_pixels(64).with_max_image_bytes(128)).is_ok());
            for limits in [
                limits.with_max_pixels(63),
                limits.with_max_width(31),
                limits.with_max_height(1),
                limits.with_max_image_bytes(127),
            ] {
                let error = decode(limits).unwrap_err();
                assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
            }
        }
    }

    #[test]
    fn lens_correction_reaches_the_unified_metadata() {
        use rawshift_image_core::ExtractMetadata;

        let extra = [
            (tags::SONY_VIGNETTING_CORRECTION, Value::Short(vec![257])),
            (
                tags::SONY_VIGNETTING_CORR_PARAMS,
                Value::SShort(vec![2, 0, 256, 0, 0]),
            ),
            // A count past the end of the tag.
            (
                tags::SONY_DISTORTION_CORR_PARAMS,
                Value::SShort(vec![9, 1, 2]),
            ),
        ];
        let data = build_arw(ByteOrder::LittleEndian, 1, 2, &[0; 8], &extra);
        let correction = ExtractMetadata::extract_metadata(&open(data)).sony_lens_correction;
        assert_eq!(correction.vignetting_mode, Some(257));
        assert_eq!(correction.vignetting.unwrap().coefficients(), [0, 256]);
        assert_eq!(correction.distortion, None);
        assert_eq!(correction.chromatic_aberration_mode, None);
    }

    #[test]
    fn test_arw_parse() {
        let Some(reader) = open_fixture("SONY/ILCE-6700/_JIC7790.ARW") else {
            return;
        };

        let arw = ArwFile::parse(reader).unwrap();

        let metadata = arw.metadata().unwrap();

        // Validate Sony camera
        assert!(metadata.make.to_uppercase().contains("SONY"));
        assert!(metadata.model.contains("ILCE"));

        // Validate dimensions from ground truth
        assert_eq!(metadata.sensor_size.width(), 6656);
        assert_eq!(metadata.sensor_size.height(), 4608);

        // Validate bit depth
        assert_eq!(metadata.bit_depth, 14);

        // Validate CFA pattern (Sony uses RGGB)
        assert_eq!(metadata.cfa_pattern, CfaPattern::Rggb);
    }

    #[test]
    fn test_arw_validate() {
        let Some(reader) = open_fixture("SONY/ILCE-6700/_JIC7790.ARW") else {
            return;
        };

        let arw = ArwFile::parse(reader).unwrap();

        assert!(arw.validate().is_ok());
    }

    #[test]
    fn test_arw_read_raw_data() {
        let Some(reader) = open_fixture("SONY/ILCE-6700/_JIC7790.ARW") else {
            return;
        };

        let mut arw = ArwFile::parse(reader).unwrap();

        let raw_data = arw.read_raw_data().unwrap();

        // Verify we got some data
        assert!(!raw_data.is_empty());

        // Verify the size matches metadata
        let metadata = arw.metadata().unwrap();
        assert_eq!(raw_data.len(), metadata.raw_data_size as usize);
    }
}
