//! Nikon NEF format support.
//!
//! This module provides parsing for Nikon Electronic Format (NEF) files,
//! which are based on the TIFF container format with Nikon-specific extensions.
//!
//! Which storage a file uses follows from its MakerNote and the size of its sensor
//! data, because `Compression` 34713 covers uncompressed files too. See
//! `references/nikon-nef/README.md`.
//!
//! IFD structure walking is backed by [`gamut_ifd`].

use std::io::{Read, Seek};
use std::marker::PhantomData;

use gamut_core::DecodeLimits;
use gamut_ifd::{ByteOrder, Ifd, IfdReader, Value};

use crate::compressed;
use rawshift_image_core::image::{
    CfaPattern, Dimensions, Point, RawImage, Rect, white_level_from_bit_depth,
};
use rawshift_image_core::{FormatError, ParseError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use rawshift_image_ifd::tags;

/// Compression value of uncompressed data.
const COMPRESSION_NONE: u16 = 1;
/// Nikon's compression value, which some bodies also write for uncompressed data.
const COMPRESSION_NIKON: u16 = 34713;

/// MakerNote tags.
mod maker_tags {
    /// Black levels on the scale of 14 bits.
    pub const BLACK_LEVEL: u16 = 0x003D;
    /// The part of the sensor that is the picture: left, top, width, and height.
    pub const CROP_AREA: u16 = 0x0045;
    /// Linearization block of older bodies.
    pub const LINEARIZATION_OLD: u16 = 0x008C;
    pub const COMPRESSION: u16 = 0x0093;
    /// Linearization block of newer bodies, which keep one under the old tag too.
    pub const LINEARIZATION: u16 = 0x0096;
}

/// What the MakerNote says about the sensor data.
#[derive(Debug, Default)]
struct MakerNote {
    /// Red, green of the red rows, green of the blue rows, and blue.
    black_levels: Option<[u16; 4]>,
    /// The part of the sensor that is the picture, which older bodies do not state.
    image_area: Option<Rect>,
    compression: Option<u32>,
    /// The parameters of compressed data, and their byte order.
    linearization: Option<(Vec<u8>, ByteOrder)>,
}

impl MakerNote {
    /// Reads the MakerNote behind `ifd0`. One that is missing, malformed, or of the
    /// oldest bodies, which have no TIFF structure in it, states nothing.
    fn read(ifd0: &Ifd) -> Self {
        Self::try_read(ifd0).unwrap_or_default()
    }

    /// Whether the masked borders of the sensor have to be found in the samples.
    fn states_nothing_about_borders(&self) -> bool {
        self.image_area.is_none() && self.black_levels.is_none()
    }

    fn try_read(ifd0: &Ifd) -> Option<Self> {
        use maker_tags as tag;

        let note = ifd::exif_ifd(ifd0)?.get(tags::MAKER_NOTE)?.as_bytes()?;
        // The name, a zero byte, and four bytes of version come before the TIFF header
        // that its offsets start from.
        let tiff = note.strip_prefix(b"Nikon\0")?.get(4..)?;
        let mut reader = IfdReader::open(tiff).ok()?;
        let directory = reader.read_ifd(reader.first_ifd_offset()).ok()?;
        let mut value = |tag| reader.value(directory.entry(tag)?).ok();
        let black_levels = value(tag::BLACK_LEVEL)
            .and_then(|levels| <[u32; 4]>::try_from(levels.as_u32_vec()?).ok())
            .map(|levels| levels.map(|level| level.min(u16::MAX.into()) as u16));
        let image_area = value(tag::CROP_AREA)
            .and_then(|area| <[u32; 4]>::try_from(area.as_u32_vec()?).ok())
            .and_then(|[left, top, width, height]| Rect::from_coords(left, top, width, height));
        let compression = value(tag::COMPRESSION).and_then(|value| value.as_u32());
        let linearization = value(tag::LINEARIZATION)
            .or_else(|| value(tag::LINEARIZATION_OLD))
            .and_then(|value| value.as_bytes().map(<[u8]>::to_vec));
        let order = reader.order();
        Some(Self {
            black_levels,
            image_area,
            compression,
            linearization: linearization.map(|block| (block, order)),
        })
    }
}

/// How the samples are stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Storage {
    /// One sample per 16-bit word, in the byte order of the file.
    Unpacked,
    /// Two samples in three bytes, the highest bits first.
    Packed12,
    /// Four samples in seven bytes, the lowest bits first, in rows padded to 16 bytes.
    Packed14,
    /// Nikon's own compression.
    Compressed,
}

/// Metadata extracted from a Nikon NEF file.
#[derive(Debug, Clone)]
pub struct NefMetadata {
    /// Camera manufacturer (typically "NIKON CORPORATION")
    pub make: String,
    /// Camera model (e.g., "NIKON Z8")
    pub model: String,
    /// Full sensor dimensions
    pub sensor_size: Dimensions,
    /// The picture without the borders of the sensor, or the full sensor if the file
    /// states no area that fits it. If it states neither an area nor a black level,
    /// [`NefFile::decode_raw`] leaves out the masked columns at the right edge that it finds.
    pub active_area: Rect,
    /// Bits per sample (typically 12 or 14)
    pub bit_depth: u8,
    /// CFA pattern (Bayer arrangement)
    pub cfa_pattern: CfaPattern,
    /// Black level values (per CFA channel)
    pub black_levels: [u16; 4],
    /// White/saturation level
    pub white_level: u16,
    /// Offset to raw data, or 0 if it is not one contiguous range
    pub raw_data_offset: u64,
    /// Size of raw data in bytes, or 0 if it is not one contiguous range
    pub raw_data_size: u64,
    /// Compression type used
    pub compression: u16,
}

/// Parsed Nikon NEF file.
pub struct NefFile<R> {
    /// The whole file, read into memory (IFD offsets are absolute).
    data: Vec<u8>,
    /// The byte order of the file, unpacked samples included.
    order: ByteOrder,
    /// The main IFD chain (with SubIFDs/Exif/GPS pointer groups resolved)
    ifds: Vec<Ifd>,
    /// Index into the IFD list (main IFD index, sub IFD index within the
    /// SubIFDs pointer group)
    raw_ifd_index: Option<(usize, usize)>,
    /// Extracted metadata
    metadata: Option<NefMetadata>,
    maker: MakerNote,
    limits: DecodeLimits,
    /// The reader type this file was parsed from.
    _reader: PhantomData<R>,
}

impl<R: Read + Seek> NefFile<R> {
    /// Parse a Nikon NEF file.
    pub fn parse(reader: R) -> RawResult<Self> {
        let data = ifd::read_all(reader)?;
        let tree = ifd::parse_tree(&data, "NEF: TIFF structure")?;

        // Find the raw SubIFD
        let raw_ifd_index = Self::find_raw_ifd(&tree.ifds);
        let maker = tree.ifds.first().map(MakerNote::read).unwrap_or_default();

        let mut nef = NefFile {
            data,
            order: tree.order,
            ifds: tree.ifds,
            raw_ifd_index,
            metadata: None,
            maker,
            limits: DecodeLimits::new(),
            _reader: PhantomData,
        };

        // Extract metadata
        nef.extract_metadata()?;

        Ok(nef)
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
                // Check for CFA photometric interpretation (CFA is 32803);
                // also treat as potential CFA if it has a CFAPattern tag.
                let is_cfa = match sub_ifd.get_u32(tags::PHOTOMETRIC_INTERPRETATION) {
                    Some(photometric) => photometric == 32803,
                    None => sub_ifd.get(tags::CFA_PATTERN).is_some(),
                };

                if is_cfa {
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
    pub fn metadata(&self) -> Option<&NefMetadata> {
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

        // Validate this is a Nikon file
        let make_upper = make.to_uppercase();
        if !make_upper.contains("NIKON") {
            return Err(RawError::Format(FormatError::Nef(format!(
                "Not a Nikon file (Make: {})",
                make
            ))));
        }

        // Extract Model
        let model = ifd::ascii_tag(ifd0, tags::MODEL).unwrap_or_default();

        // Get the raw SubIFD
        let raw_ifd = self
            .raw_ifd()
            .ok_or_else(|| RawError::Unsupported("Could not find raw SubIFD".to_string()))?;

        // Extract dimensions from raw SubIFD
        let sensor_size = ifd::dimensions(raw_ifd)?;

        // Extract bit depth (first element; NEF stores one value per sample)
        let bit_depth = ifd::first_u32(raw_ifd, tags::BITS_PER_SAMPLE).unwrap_or(14) as u8;

        // Extract compression
        let compression = ifd::first_u32(raw_ifd, tags::COMPRESSION).unwrap_or(1) as u16;

        // Extract CFA pattern (Nikon typically uses RGGB)
        let cfa_pattern = raw_ifd
            .get(tags::CFA_PATTERN)
            .and_then(Value::as_bytes)
            .filter(|bytes| bytes.len() >= 4)
            .and_then(|bytes| CfaPattern::from_array([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .unwrap_or(CfaPattern::Rggb);

        let active_area = self
            .maker
            .image_area
            .filter(|area| {
                area.right() <= sensor_size.width() && area.bottom() <= sensor_size.height()
            })
            .unwrap_or(Rect::new(Point::ORIGIN, sensor_size));

        // Bodies that do not state a black level subtract it themselves.
        let black_levels = self
            .maker
            .black_levels
            .map(|levels| levels.map(|level| level >> 14u8.saturating_sub(bit_depth)))
            .map(|levels| levels_by_position(levels, cfa_pattern))
            .unwrap_or_default();

        // Extract white level: (1 << bit_depth) - 1
        let white_level = white_level_from_bit_depth(bit_depth);

        // The sensor data may span several strips. They are read if they follow
        // each other without a gap.
        let strips = |tag| raw_ifd.get(tag).and_then(Value::as_u64_vec);
        let (raw_data_offset, raw_data_size) = strips(tags::STRIP_OFFSETS)
            .zip(strips(tags::STRIP_BYTE_COUNTS))
            .and_then(|(offsets, counts)| contiguous(&offsets, &counts))
            .unwrap_or((0, 0));

        self.metadata = Some(NefMetadata {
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
            compression,
        });

        Ok(())
    }

    /// Validate that this is a Nikon NEF file.
    pub fn validate(&self) -> RawResult<()> {
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| RawError::Unsupported("Metadata not extracted".to_string()))?;

        // Check for Nikon
        if !metadata.make.to_uppercase().contains("NIKON") {
            return Err(RawError::Format(FormatError::Nef(format!(
                "Not a Nikon camera: {}",
                metadata.make
            ))));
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
    /// Reads samples of 16 bits, packed samples of 12 and 14 bits, and lossless and
    /// lossy compressed data. If the file states neither a picture area nor a black level,
    /// this looks for masked columns at the right edge, and [`metadata`](Self::metadata) has
    /// the area without them from then on.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for every other storage variant, such as sNEF and High
    /// Efficiency, and for the versions of the compression that no sample file proves.
    /// [`RawError::LimitExceeded`] for an image past the
    /// [limits](Self::with_limits).
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        let metadata = self.metadata.as_ref().ok_or_else(|| {
            RawError::Format(FormatError::Nef("Metadata not available".to_string()))
        })?;
        let storage = storage(metadata, self.maker.compression, self.order)?;
        let size = metadata.sensor_size;
        ifd::check_budget("NEF decode", size.width(), size.height(), self.limits)?;

        let bytes = ifd::read_range(
            &self.data,
            metadata.raw_data_offset,
            metadata.raw_data_size as usize,
        )?;
        let pixels = match storage {
            Storage::Unpacked => {
                let order = self.order;
                let samples = bytes.as_chunks().0.iter();
                samples.map(|&bytes| order.u16(bytes)).collect()
            }
            Storage::Packed12 => unpack_12(bytes),
            Storage::Packed14 => unpack_14(bytes, size),
            Storage::Compressed => {
                let (block, order) = self.maker.linearization.as_ref().ok_or_else(|| {
                    RawError::Unsupported("NEF compression without a linearization table".into())
                })?;
                compressed::decode(bytes, block, *order, size, metadata.bit_depth)?
            }
        };

        let mut active_area = metadata.active_area;
        if self.maker.states_nothing_about_borders()
            && let Some(width) = width_without_masked_strip(&pixels, size, metadata.white_level)
            && let Some(area) = Rect::from_coords(0, 0, width, size.height())
        {
            active_area = area;
        }

        let image = RawImage::builder(
            metadata.sensor_size,
            active_area,
            metadata.bit_depth,
            metadata.cfa_pattern,
        )
        .black_levels(metadata.black_levels)
        .white_level(metadata.white_level)
        .data(pixels)
        .build();
        if let Some(metadata) = &mut self.metadata {
            metadata.active_area = active_area;
        }
        Ok(image)
    }
}

/// Finds the masked columns at the right edge of a sensor whose file states no picture area
/// and no black level, and returns the width that is left of them.
///
/// Such a body subtracts black from the picture, which is then near 0 where it is dark, but
/// leaves the masked columns at a level far above that. This asks for a strip of columns at one level,
/// the same for every colour and over the full height, that starts between two neighbouring
/// columns. A picture is very unlikely to have all of that, because optics blur an edge in the
/// scene, and the colours of a sensor respond differently to light. When in doubt, this is
/// `None`.
///
/// It is not impossible: an even, dark grey area at the right, behind an edge that is almost
/// perfectly sharp and upright, is taken for a strip. The picture area and the crop then end at
/// that edge, but the samples stay whole.
fn width_without_masked_strip(
    samples: &[u16],
    sensor: Dimensions,
    white_level: u16,
) -> Option<u32> {
    /// The widest strip looked for, with the unused columns next to it.
    const MAX_STRIP: usize = 128;
    const MIN_STRIP: usize = 8;
    /// The columns of the picture that the strip is compared with.
    const PICTURE: usize = 4;
    const EDGE: usize = MAX_STRIP + PICTURE;
    /// Bands of rows, each of which has to show the strip.
    const BANDS: usize = 16;

    let (width, height) = (sensor.width() as usize, sensor.height() as usize);
    // An even width, so that blocks of the colour pattern start at even columns of the edge.
    if width < 4 * EDGE || !width.is_multiple_of(2) || height < 16 * BANDS {
        return None;
    }
    let edges = || samples.chunks_exact(width).map(|row| &row[width - EDGE..]);

    let first = edges().next()?;
    let mut sums = [0u64; EDGE];
    let mut varies = [false; EDGE];
    for row in edges() {
        for (((sum, varies), &sample), &first) in
            sums.iter_mut().zip(&mut varies).zip(row).zip(first)
        {
            *sum += u64::from(sample);
            *varies |= sample != first;
        }
    }
    let means = sums.map(|sum| sum as f32 / height as f32);

    // Some sensors have unused columns after the strip, each of a single value.
    let end = varies.iter().rposition(|&varies| varies)? + 1;
    let last = means[..end].last_chunk::<MIN_STRIP>()?;
    let level = last.iter().sum::<f32>() / MIN_STRIP as f32;
    let range = f32::from(white_level);
    if !(range / 64.0..=range / 8.0).contains(&level) {
        return None;
    }
    let near = |value: f32, part: f32| (value - level).abs() <= level / part;
    let start = means[..end]
        .iter()
        .rposition(|&mean| !near(mean, 64.0))
        .map_or(0, |column| column + 1)
        // A single colour of the picture can have the same mean by chance. The strip starts
        // with a whole block of the colour pattern, so the check below then refuses it.
        .next_multiple_of(2);
    if start < PICTURE || end < start + MIN_STRIP {
        return None;
    }

    // How far the samples of the last columns of the picture are from the level, by band.
    let mut steps = [[0f32; PICTURE]; BANDS];
    // The sums of the strip, by band.
    let mut bands = [(0u64, 0u32); BANDS];
    let mut outliers = 0;
    for (y, row) in edges().enumerate() {
        let band = y * BANDS / height;
        for (step, &sample) in steps[band].iter_mut().zip(&row[start - PICTURE..start]) {
            *step += (f32::from(sample) - level).abs();
        }
        let (sum, count) = &mut bands[band];
        for &sample in &row[start..end] {
            *sum += u64::from(sample);
            outliers += usize::from(!near(f32::from(sample), 4.0));
        }
        *count += (end - start) as u32;
    }

    // Low noise, but for a few hot pixels.
    let quiet = outliers * 1000 <= (end - start) * height;
    let even = bands
        .iter()
        .all(|&(sum, count)| near(sum as f32 / count as f32, 64.0));
    // In every band, one of the last two columns, which have all the colours, is off the level.
    let full_height = steps.iter().zip(&bands).all(|(step, &(_, count))| {
        let rows = count as f32 / (end - start) as f32;
        step[2].max(step[3]) > rows * level / 8.0
    });
    // The picture does not come nearer to the level in its last two columns.
    let total = |column: usize| steps.iter().map(|step| step[column]).sum::<f32>();
    let sharp = (0..2).all(|column| total(column + 2) >= 0.75 * total(column));
    (quiet && even && full_height && sharp).then_some((width - EDGE + start) as u32)
}

/// The one range that strips lying back to back cover.
fn contiguous(offsets: &[u64], counts: &[u64]) -> Option<(u64, u64)> {
    if offsets.len() != counts.len() {
        return None;
    }
    let start = *offsets.first()?;
    let mut end = start;
    for (&offset, &count) in offsets.iter().zip(counts) {
        if offset != end {
            return None;
        }
        end = end.checked_add(count)?;
    }
    Some((start, end - start))
}

/// Orders the levels of red, the two greens, and blue by position in a 2x2 block of
/// `pattern`.
fn levels_by_position([red, green_r, green_b, blue]: [u16; 4], pattern: CfaPattern) -> [u16; 4] {
    match pattern {
        CfaPattern::Rggb => [red, green_r, green_b, blue],
        CfaPattern::Bggr => [blue, green_b, green_r, red],
        CfaPattern::Grbg => [green_r, red, blue, green_b],
        CfaPattern::Gbrg => [green_b, blue, red, green_r],
    }
}

fn unpack_12(bytes: &[u8]) -> Vec<u16> {
    let pairs = bytes.as_chunks().0.iter();
    pairs
        .flat_map(|&[a, b, c]: &[u8; 3]| {
            let [a, b, c] = [a, b, c].map(u16::from);
            [a << 4 | b >> 4, (b & 0xF) << 8 | c]
        })
        .collect()
}

/// `size` must be the one that [`storage`] found `bytes` to hold.
fn unpack_14(bytes: &[u8], size: Dimensions) -> Vec<u16> {
    let width = size.width() as usize;
    let mut output = Vec::with_capacity(width * size.height() as usize);
    for row in bytes.chunks_exact(packed_14_row(width as u64) as usize) {
        let groups = row.chunks(7).flat_map(|group| {
            let mut word = [0; 8];
            word[..group.len()].copy_from_slice(group);
            let word = u64::from_le_bytes(word);
            [0, 14, 28, 42].map(|shift| (word >> shift) as u16 & 0x3FFF)
        });
        output.extend(groups.take(width));
    }
    output
}

/// Bytes of a row of `width` packed samples of 14 bits.
fn packed_14_row(width: u64) -> u64 {
    (width * 14).div_ceil(8).next_multiple_of(16)
}

/// Finds how the samples are stored, and names the variant if nothing here reads it.
/// `stated` is the compression in the MakerNote.
fn storage(metadata: &NefMetadata, stated: Option<u32>, order: ByteOrder) -> RawResult<Storage> {
    let unsupported = |variant: &str| Err(RawError::Unsupported(format!("NEF {variant}")));
    let compression = metadata.compression;
    if !matches!(compression, COMPRESSION_NONE | COMPRESSION_NIKON) {
        return unsupported(&format!("compression {compression}"));
    }
    let size = u128::from(metadata.raw_data_size);
    if size == 0 {
        return unsupported("sensor data in separate strips, or none");
    }
    if compression == COMPRESSION_NIKON {
        match stated {
            Some(1 | 3 | 4) => return Ok(Storage::Compressed),
            Some(13 | 14) => return unsupported("High Efficiency compression"),
            _ => {}
        }
    }
    let width = u128::from(metadata.sensor_size.width());
    let height = u128::from(metadata.sensor_size.height());
    // Packed rows may be padded, by less than 16 bytes.
    let packed = |bits: u128| {
        let row = (width * bits).div_ceil(8);
        size % height == 0 && (row..row + 16).contains(&(size / height))
    };
    if size == width * height * 2 {
        return Ok(Storage::Unpacked);
    }
    if size == width * height * 3 {
        return unsupported("small RAW (sNEF)");
    }
    // The bit order of packed samples is known for these two, from sample files.
    let row_14 = packed_14_row(metadata.sensor_size.width().into());
    match (metadata.bit_depth, order) {
        (12, ByteOrder::BigEndian) if width % 2 == 0 && size * 2 == width * height * 3 => {
            return Ok(Storage::Packed12);
        }
        (14, ByteOrder::LittleEndian) if size == u128::from(row_14) * height => {
            return Ok(Storage::Packed14);
        }
        _ => {}
    }
    if packed(12) || packed(14) || size == width.div_ceil(10) * 16 * height {
        unsupported("packed samples of this layout")
    } else if compression == COMPRESSION_NIKON {
        Ok(Storage::Compressed)
    } else {
        Err(RawError::Format(FormatError::Nef(format!(
            "{size} bytes of uncompressed data do not fit {width}x{height}"
        ))))
    }
}

impl<R: Read + Seek> rawshift_image_core::ExtractMetadata for NefFile<R> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// Build a minimal valid TIFF with a given Make tag and optional SubIFD.
    fn build_nikon_tiff(make: &str) -> Vec<u8> {
        // Layout:
        //   0..8   : TIFF header (LE, magic=42, ifd0 at offset 8)
        //  8..N    : IFD0 with Make tag (ASCII pointing to make_offset)
        //  N..     : string data for Make

        let make_offset = 64u32; // Where we'll put the string
        let make_bytes: Vec<u8> = {
            let mut b = make.as_bytes().to_vec();
            b.push(0); // null terminator
            b
        };
        let make_count = make_bytes.len() as u32;

        let mut data = vec![0u8; 128];

        // TIFF header (LE)
        data[0..2].copy_from_slice(b"II");
        data[2..4].copy_from_slice(&42u16.to_le_bytes());
        data[4..8].copy_from_slice(&8u32.to_le_bytes()); // IFD at offset 8

        // IFD0 with 1 entry (Make)
        let entry_count: u16 = 1;
        data[8..10].copy_from_slice(&entry_count.to_le_bytes());

        // Entry: Make (0x010F), Type ASCII (2), Count, Offset
        data[10..12].copy_from_slice(&0x010Fu16.to_le_bytes()); // tag
        data[12..14].copy_from_slice(&2u16.to_le_bytes()); // type ASCII
        data[14..18].copy_from_slice(&make_count.to_le_bytes()); // count
        data[18..22].copy_from_slice(&make_offset.to_le_bytes()); // offset to string

        // Next IFD pointer
        data[22..26].copy_from_slice(&0u32.to_le_bytes());

        // String data at offset 64
        let end = make_offset as usize + make_bytes.len();
        if end <= data.len() {
            data[make_offset as usize..end].copy_from_slice(&make_bytes);
        }

        data
    }

    #[test]
    fn test_nef_metadata_construction() {
        let meta = NefMetadata {
            make: "NIKON CORPORATION".to_string(),
            model: "NIKON Z8".to_string(),
            sensor_size: Dimensions::new(8256, 5504).unwrap(),
            active_area: Rect::from_coords(0, 0, 8256, 5504).unwrap(),
            bit_depth: 14,
            cfa_pattern: CfaPattern::Rggb,
            black_levels: [300, 300, 300, 300],
            white_level: 16383,
            raw_data_offset: 4096,
            raw_data_size: 90_000_000,
            compression: 34713,
        };

        assert_eq!(meta.make, "NIKON CORPORATION");
        assert_eq!(meta.model, "NIKON Z8");
        assert_eq!(meta.bit_depth, 14);
        assert_eq!(meta.cfa_pattern, CfaPattern::Rggb);
        assert_eq!(meta.compression, 34713);
        assert_eq!(meta.sensor_size.width(), 8256);
        assert_eq!(meta.sensor_size.height(), 5504);
    }

    #[test]
    fn test_cfa_pattern_parsing_from_bytes() {
        // RGGB = [0, 1, 1, 2]
        let bytes = [0u8, 1, 1, 2];
        let pattern = CfaPattern::from_array([bytes[0], bytes[1], bytes[2], bytes[3]])
            .unwrap_or(CfaPattern::Rggb);
        assert_eq!(pattern, CfaPattern::Rggb);

        // BGGR = [2, 1, 1, 0]
        let bytes_bggr = [2u8, 1, 1, 0];
        let pattern_bggr =
            CfaPattern::from_array([bytes_bggr[0], bytes_bggr[1], bytes_bggr[2], bytes_bggr[3]])
                .unwrap_or(CfaPattern::Rggb);
        assert_eq!(pattern_bggr, CfaPattern::Bggr);
    }

    /// A NEF whose raw SubIFD states `width` x `height` and `compression`, with
    /// `strips` stored back to back after `gap` bytes each.
    fn build_nef(
        order: ByteOrder,
        (width, height): (u32, u32),
        compression: u16,
        strips: &[&[u8]],
        gap: u32,
    ) -> Vec<u8> {
        build_file(order, (width, height), 14, compression, strips, gap, &[])
    }

    /// A [`build_nef`] file of `bit_depth`, whose MakerNote holds `fields`.
    fn build_file(
        order: ByteOrder,
        (width, height): (u32, u32),
        bit_depth: u16,
        compression: u16,
        strips: &[&[u8]],
        gap: u32,
        fields: &[(u16, Value)],
    ) -> Vec<u8> {
        use gamut_ifd::{TiffFile, Variant, write};

        let file = |ifd| write(&TiffFile::new(order, Variant::Classic, vec![ifd])).unwrap();
        let mut directory = Ifd::new();
        for (tag, value) in fields {
            directory.set(*tag, value.clone());
        }
        let mut note = b"Nikon\0\x02\x10\0\0".to_vec();
        note.extend(file(directory));
        let build = |start: u32| {
            let mut offset = start;
            let mut offsets = Vec::new();
            for strip in strips {
                offset += gap;
                offsets.push(offset);
                offset += strip.len() as u32;
            }
            let counts = strips.iter().map(|strip| strip.len() as u32).collect();
            let mut raw = Ifd::new();
            raw.set(tags::IMAGE_WIDTH, Value::Long(vec![width]));
            raw.set(tags::IMAGE_LENGTH, Value::Long(vec![height]));
            raw.set(tags::BITS_PER_SAMPLE, Value::Short(vec![bit_depth]));
            raw.set(tags::COMPRESSION, Value::Short(vec![compression]));
            raw.set(tags::PHOTOMETRIC_INTERPRETATION, Value::Short(vec![32803]));
            raw.set(tags::STRIP_OFFSETS, Value::Long(offsets));
            raw.set(tags::STRIP_BYTE_COUNTS, Value::Long(counts));
            let mut ifd0 = Ifd::new();
            ifd0.set(tags::MAKE, Value::Ascii("NIKON CORPORATION".into()));
            ifd0.set_sub_ifd(tags::SUB_IFDS, vec![raw]);
            if !fields.is_empty() {
                let mut exif = Ifd::new();
                exif.set(tags::MAKER_NOTE, undefined(note.clone()));
                ifd0.set_sub_ifd(tags::EXIF_IFD_POINTER, vec![exif]);
            }
            file(ifd0)
        };
        let mut data = build(0);
        data = build(data.len() as u32);
        for strip in strips {
            data.resize(data.len() + gap as usize, 0);
            data.extend(*strip);
        }
        data
    }

    fn decode(data: Vec<u8>) -> RawResult<RawImage> {
        NefFile::parse(Cursor::new(data)).unwrap().decode_raw()
    }

    #[test]
    fn unpacked_samples_use_the_byte_order_of_the_file() {
        let samples: Vec<u16> = (0..8).map(|i| 0x0102 * i).collect();
        for compression in [COMPRESSION_NONE, COMPRESSION_NIKON] {
            let le: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
            let be: Vec<u8> = samples.iter().flat_map(|s| s.to_be_bytes()).collect();
            for (order, bytes) in [(ByteOrder::LittleEndian, le), (ByteOrder::BigEndian, be)] {
                let (top, bottom) = bytes.split_at(8);
                for strips in [&[&bytes[..]][..], &[top, bottom]] {
                    let data = build_nef(order, (4, 2), compression, strips, 0);
                    assert_eq!(decode(data).unwrap().data, samples, "{order:?}");
                }
            }
        }
    }

    fn undefined(bytes: Vec<u8>) -> Value {
        Value::Undefined(bytes)
    }

    #[test]
    fn packed_12_bit_samples_are_big_endian() {
        let bytes = [0x12, 0x3A, 0xBC, 0xFF, 0xF0, 0x01];
        let order = ByteOrder::BigEndian;
        let data = build_file(order, (2, 2), 12, 1, &[&bytes], 0, &[]);
        let image = decode(data).unwrap();
        assert_eq!(image.data, [0x123, 0xABC, 0xFFF, 0x001]);
        assert_eq!((image.bit_depth(), image.white_level()), (12, 4095));
    }

    /// Two rows of 10 samples, each padded from 18 bytes to 32.
    #[test]
    fn packed_14_bit_samples_are_little_endian_in_padded_rows() {
        let samples: Vec<u16> = (0..20).map(|i| 0x3FFF - i * 701).collect();
        let bytes: Vec<u8> = samples
            .chunks(10)
            .flat_map(|row| {
                let bits: Vec<u8> = row
                    .iter()
                    .flat_map(|&sample| (0..14).map(move |i| (sample >> i) as u8 & 1))
                    .collect();
                let mut row: Vec<u8> = bits
                    .chunks(8)
                    .map(|byte| byte.iter().rev().fold(0, |all, bit| all << 1 | bit))
                    .collect();
                row.resize(32, 0xFF);
                row
            })
            .collect();
        let order = ByteOrder::LittleEndian;
        let data = build_file(order, (10, 2), 14, COMPRESSION_NIKON, &[&bytes], 0, &[]);
        assert_eq!(decode(data).unwrap().data, samples);
    }

    /// The size of the strip is that of unpacked samples, so only the MakerNote tells
    /// that it is compressed.
    #[test]
    fn the_maker_note_names_the_compression() {
        use compressed::tests::{encode_lossless_14, lossless_block};

        let order = ByteOrder::BigEndian;
        let mut strip = encode_lossless_14(&[1, 2, 3, 4, 5, 6, 7, 8]);
        strip.resize(16, 0);
        let block = |predictor| undefined(lossless_block(order, predictor));
        let build = |fields: &[_]| build_file(order, (4, 2), 14, 34713, &[&strip], 0, fields);
        let lossless = (maker_tags::COMPRESSION, Value::Short(vec![3]));
        let image = decode(build(&[
            lossless.clone(),
            // The newer location comes first.
            (maker_tags::LINEARIZATION_OLD, block(900)),
            (maker_tags::LINEARIZATION, block(100)),
        ]))
        .unwrap();
        assert_eq!(image.data, [101, 102, 104, 106, 105, 106, 112, 114]);
        let old = decode(build(&[
            lossless.clone(),
            (maker_tags::LINEARIZATION_OLD, block(100)),
        ]));
        assert_eq!(old.unwrap().data, image.data);

        assert!(decode(build(&[lossless])).unwrap_err().is_unsupported());
        let high_efficiency = (maker_tags::COMPRESSION, Value::Short(vec![13]));
        let error = decode(build(&[high_efficiency])).unwrap_err();
        assert!(error.is_unsupported(), "{error}");
    }

    /// The MakerNote states them on the scale of 14 bits.
    #[test]
    fn black_levels_come_from_the_maker_note() {
        let order = ByteOrder::LittleEndian;
        let levels = |bit_depth, fields: &[_]| {
            let data = build_file(order, (4, 2), bit_depth, 1, &[&[0; 16]], 0, fields);
            decode(data).unwrap().black_levels()[..].to_vec()
        };
        let stated = [(
            maker_tags::BLACK_LEVEL,
            Value::Short(vec![1008, 1012, 1016, 1020]),
        )];
        assert_eq!(levels(14, &stated), [1008, 1012, 1016, 1020]);
        assert_eq!(levels(12, &stated), [252, 253, 254, 255]);
        assert_eq!(levels(14, &[]), [0; 4]);
        assert_eq!(
            levels_by_position([1, 2, 3, 4], CfaPattern::Gbrg),
            [3, 4, 1, 2]
        );
    }

    #[test]
    fn the_image_area_comes_from_the_maker_note() {
        let area = |crop: Option<&[u16]>| {
            let crop = crop.map(|crop| (maker_tags::CROP_AREA, Value::Short(crop.to_vec())));
            let fields: Vec<_> = crop.into_iter().collect();
            let order = ByteOrder::LittleEndian;
            let data = build_file(order, (6, 4), 14, 1, &[&[0; 48]], 0, &fields);
            let image = decode(data).unwrap();
            assert_eq!((image.width(), image.height()), (6, 4));
            image.active_area()
        };
        let sensor = Rect::from_coords(0, 0, 6, 4).unwrap();
        assert_eq!(
            Some(area(Some(&[2, 1, 4, 3]))),
            Rect::from_coords(2, 1, 4, 3)
        );
        assert_eq!(area(None), sensor);
        for bad in [&[2, 1, 5, 3][..], &[2, 1, 4, 4], &[2, 1, 0, 3], &[2, 1, 4]] {
            assert_eq!(area(Some(bad)), sensor, "{bad:?}");
        }
    }

    /// The size of the made pictures, and the first masked column in those that have some.
    const MADE: (usize, usize) = (640, 320);
    const MASKED: usize = 608;
    /// The sample at a column and a row.
    type Sample<'a> = &'a dyn Fn(usize, usize) -> f32;

    /// Noise around 0 of standard deviation `deviation`, the same for the same position.
    fn noise(x: usize, y: usize, deviation: f32) -> f32 {
        let mut state = (y * 65537 + x + 1) as u64;
        let sum: f32 = (0..12)
            .map(|_| {
                state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut z = state;
                z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
            })
            .sum();
        (sum - 6.0) * deviation
    }

    /// A lit scene, whose colours differ, with the noise of light.
    fn scene(x: usize, y: usize) -> f32 {
        let light = 3000.0 + 2000.0 * ((x as f32 / 90.0).sin() * (y as f32 / 70.0).cos());
        let light = light * [[0.5, 1.0], [1.0, 0.6]][y % 2][x % 2];
        light + noise(x, y, light.sqrt() / 1.4)
    }

    /// The masked columns of a D300.
    fn masked(x: usize, y: usize) -> f32 {
        1019.0 + (x % 2) as f32 + noise(x, y, 4.7)
    }

    /// Decodes an uncompressed NEF of `sample` at every position, whose MakerNote holds
    /// `fields`, and returns the width of its picture area.
    fn picture_width(sample: impl Fn(usize, usize) -> f32, fields: &[(u16, Value)]) -> u32 {
        let (width, height) = MADE;
        let samples: Vec<u16> = (0..width * height)
            .map(|i| sample(i % width, i / width).round().clamp(0.0, 16383.0) as u16)
            .collect();
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let size = (width as u32, height as u32);
        let order = ByteOrder::LittleEndian;
        let data = build_file(order, size, 14, COMPRESSION_NONE, &[&bytes], 0, fields);
        let mut nef = NefFile::parse(Cursor::new(data)).unwrap();
        assert_eq!(nef.metadata().unwrap().active_area.size, nef.sensor());
        let image = nef.decode_raw().unwrap();
        assert_eq!(image.data, samples, "the strip stays in the samples");
        let area = image.active_area();
        assert_eq!(nef.metadata().unwrap().active_area, area);
        assert_eq!((area.origin, area.size.height()), (Point::ORIGIN, size.1));
        area.size.width()
    }

    impl<R: Read + Seek> NefFile<R> {
        fn sensor(&self) -> Dimensions {
            self.metadata().unwrap().sensor_size
        }
    }

    #[test]
    fn a_masked_strip_is_not_part_of_the_picture() {
        let width = |picture: Sample, strip: Sample| {
            picture_width(
                |x, y| {
                    if x < MASKED {
                        picture(x, y)
                    } else {
                        strip(x, y)
                    }
                },
                &[],
            )
        };
        let found = MASKED as u32;
        assert_eq!(width(&scene, &masked), found);
        // Unused columns at the edge: zeros on the D4, Df, and D5100, and two values on the
        // D800.
        for (first, rest) in [(0.0, 0.0), (16382.0, 1.0)] {
            let unused = |x, y| match x {
                0..630 => masked(x, y),
                630..632 => first,
                _ => rest,
            };
            assert_eq!(width(&scene, &unused), found);
        }
        // High sensitivity, and a hot pixel, which weighs nine times less on a real sensor.
        let noisy = |x: usize, y: usize| {
            if (x, y) == (620, 7) {
                4000.0
            } else {
                1019.0 + noise(x, y, 60.0)
            }
        };
        assert_eq!(width(&scene, &noisy), found);
        // Black is subtracted from the picture and not from the strip, so the strip is the
        // brighter part of a dark frame, whose picture stays whole.
        for deviation in [0.0, 3.0, 40.0] {
            let dark = |x, y| noise(x, y, deviation);
            assert_eq!(width(&dark, &masked), found, "{deviation}");
        }
    }

    #[test]
    fn dark_pictures_stay_whole() {
        let whole = MADE.0 as u32;
        let dark = |x, y| noise(x, y, 3.0);
        // The scene, which turns into `level` around column 608 over `blur` pixels.
        let edge = |blur: f32, level: f32| {
            move |x: usize, y: usize| {
                let part = 1.0 / (1.0 + ((x as f32 - 607.5) / blur).exp());
                part * scene(x, y) + (1.0 - part) * (level + noise(x, y, 4.7))
            }
        };
        let cases: &[(&str, Sample)] = &[
            ("a lit scene", &scene),
            ("a lens cap", &dark),
            ("a lens cap, black not subtracted", &|x, y| masked(x, y)),
            ("nothing but zeros", &|_, _| 0.0),
            ("a night sky", &|x, y| {
                let star = (x * 7 + y * 13) % 997 == 0;
                if star { 9000.0 } else { 40.0 + dark(x, y) }
            }),
            ("an underexposed scene", &|x, y| {
                scene(x, y) / 100.0 + dark(x, y)
            }),
            ("a black border", &|x, y| {
                if x < MASKED { scene(x, y) } else { dark(x, y) }
            }),
            ("a border of zeros", &|x, y| {
                if x < MASKED { scene(x, y) } else { 0.0 }
            }),
            ("a border just above black", &|x, y| {
                if x < MASKED {
                    scene(x, y)
                } else {
                    [100.0, 101.0][y % 2]
                }
            }),
            ("a border of one value", &|x, y| {
                if x < MASKED { scene(x, y) } else { 1019.0 }
            }),
            ("a dark right edge", &edge(12.0, 60.0)),
            ("an edge as dark as a strip", &edge(0.7, 1019.0)),
            ("the same, less sharp", &edge(3.0, 1019.0)),
            ("an edge over two columns", &|x, y| match x {
                0..606 => scene(x, y),
                606..MASKED => 0.6 * scene(x, y) + 0.4 * masked(x, y),
                _ => masked(x, y),
            }),
            ("an even dark wall", &|x, y| {
                if x < MASKED {
                    scene(x, y)
                } else {
                    1019.0 * [[0.5, 1.0], [1.0, 0.6]][y % 2][x % 2] + noise(x, y, 4.7)
                }
            }),
            ("a noisy wall", &|x, y| {
                if x < MASKED {
                    scene(x, y)
                } else {
                    1019.0 + noise(x, y, 200.0)
                }
            }),
            ("a striped wall", &|x, y| {
                if x < MASKED {
                    scene(x, y)
                } else {
                    [719.0, 1319.0][y % 2]
                }
            }),
            ("a wall with a gradient", &|x, y| {
                if x < MASKED {
                    scene(x, y)
                } else {
                    masked(x, y) + (y as f32 - 160.0) / 4.0
                }
            }),
            ("a dark object of half the height", &|x, y| {
                if x < MASKED || y < 160 {
                    scene(x, y)
                } else {
                    masked(x, y)
                }
            }),
            ("a step in half the rows", &|x, y| {
                if x < MASKED && y < 160 {
                    scene(x, y)
                } else {
                    masked(x, y)
                }
            }),
            ("a narrow strip", &|x, y| {
                if x < 634 { scene(x, y) } else { masked(x, y) }
            }),
            ("a wide strip", &|x, y| {
                if x < 500 { scene(x, y) } else { masked(x, y) }
            }),
            ("one column more at the same level", &|x, y| {
                if x < 607 { scene(x, y) } else { masked(x, y) }
            }),
            ("a bright border", &|x, y| {
                if x < MASKED {
                    scene(x, y)
                } else {
                    9000.0 + noise(x, y, 9.0)
                }
            }),
            ("a clipped border", &|x, y| {
                if x < MASKED { scene(x, y) } else { 16383.0 }
            }),
        ];
        for (name, sample) in cases {
            assert_eq!(picture_width(sample, &[]), whole, "{name}");
        }
    }

    /// The strip would be real picture if the file states where the picture is, or that its
    /// black is above 0.
    #[test]
    fn a_file_that_states_its_borders_or_black_is_not_searched() {
        let sample = |x, y| {
            if x < MASKED {
                scene(x, y)
            } else {
                masked(x, y)
            }
        };
        let whole = MADE.0 as u32;
        let black = Value::Short(vec![1008; 4]);
        let area = Value::Short(vec![0, 0, 640, 320]);
        assert_eq!(
            picture_width(sample, &[(maker_tags::BLACK_LEVEL, black)]),
            whole
        );
        assert_eq!(
            picture_width(sample, &[(maker_tags::CROP_AREA, area)]),
            whole
        );
    }

    #[test]
    fn other_storage_variants_are_unsupported() {
        let nikon = COMPRESSION_NIKON;
        for (name, compression, size) in [
            ("compressed", nikon, 1234),
            ("packed 12 bits", nikon, 20 * 4 * 3 / 2),
            (
                "packed 12 bits, uncompressed",
                COMPRESSION_NONE,
                20 * 4 * 3 / 2,
            ),
            ("packed 12 bits, rows of 32 bytes", COMPRESSION_NONE, 32 * 4),
            ("packed 14 bits, big-endian", nikon, 48 * 4),
            (
                "packed 14 bits, no padding",
                COMPRESSION_NONE,
                20 * 4 * 14 / 8,
            ),
            ("sNEF", nikon, 20 * 4 * 3),
            ("lossless JPEG", 6, 20 * 4 * 2),
            ("no data", nikon, 0),
        ] {
            let strip = vec![0; size];
            let data = build_nef(ByteOrder::BigEndian, (20, 4), compression, &[&strip], 0);
            let error = decode(data).unwrap_err();
            assert!(error.is_unsupported(), "{name}: {error}");
        }
        let separate = [&[0; 80][..], &[0; 80]];
        let data = build_nef(ByteOrder::BigEndian, (20, 4), nikon, &separate, 6);
        assert!(decode(data).unwrap_err().is_unsupported());
    }

    /// The stated size asks for 2^64 samples, or the strip lies past the file.
    #[test]
    fn data_that_does_not_fit_is_malformed() {
        let le = ByteOrder::LittleEndian;
        let huge = build_nef(le, (u32::MAX, u32::MAX), COMPRESSION_NONE, &[&[0; 16]], 0);
        assert!(matches!(
            decode(huge),
            Err(RawError::Format(FormatError::Nef(_)))
        ));
        let mut short = build_nef(le, (4, 2), COMPRESSION_NONE, &[&[0; 16]], 0);
        short.truncate(short.len() - 1);
        assert!(matches!(
            decode(short),
            Err(RawError::Parse(ParseError::OffsetOutOfBounds { .. }))
        ));
    }

    #[test]
    fn decode_is_held_to_its_limits() {
        let data = build_nef(
            ByteOrder::BigEndian,
            (4, 2),
            COMPRESSION_NONE,
            &[&[0; 16]],
            0,
        );
        let decode = |limits| {
            let nef = NefFile::parse(Cursor::new(data.clone())).unwrap();
            nef.with_limits(limits).decode_raw()
        };
        let limits = DecodeLimits::new();
        assert!(decode(limits.with_max_pixels(8).with_max_image_bytes(16)).is_ok());
        for limits in [
            limits.with_max_pixels(7),
            limits.with_max_width(3),
            limits.with_max_height(1),
            limits.with_max_image_bytes(15),
        ] {
            let error = decode(limits).unwrap_err();
            assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
        }
    }

    #[test]
    fn test_nikon_make_detection() {
        // "NIKON CORPORATION" should be recognized
        assert!("NIKON CORPORATION".to_uppercase().contains("NIKON"));
        // "NIKON" alone should also work
        assert!("NIKON".to_uppercase().contains("NIKON"));
        // Other manufacturers should not match
        assert!(!"SONY".to_uppercase().contains("NIKON"));
        assert!(!"Canon".to_uppercase().contains("NIKON"));
    }

    #[test]
    fn test_parse_nikon_tiff_make_detection() {
        // Build a minimal TIFF with Make="NIKON CORPORATION"
        let data = build_nikon_tiff("NIKON CORPORATION");
        let cursor = Cursor::new(data);

        // Parsing should fail because there's no raw SubIFD, but that's expected.
        // The error should NOT be a "Not a Nikon file" error.
        let result = NefFile::parse(cursor);
        match result {
            Err(RawError::Format(FormatError::Nef(msg))) => {
                // Should not say "Not a Nikon file"
                assert!(
                    !msg.contains("Not a Nikon file"),
                    "Should not fail with Nikon detection error, got: {}",
                    msg
                );
            }
            Err(RawError::Unsupported(msg)) => {
                // This is expected - no raw SubIFD found
                assert!(
                    msg.contains("raw SubIFD"),
                    "Expected 'raw SubIFD' error, got: {}",
                    msg
                );
            }
            Err(_) => {
                // Other errors are also acceptable (e.g., truncated IFD data)
            }
            Ok(_) => {
                // Should not succeed without raw SubIFD
                panic!("Should not succeed without raw SubIFD");
            }
        }
    }

    #[test]
    fn test_parse_non_nikon_tiff_rejected() {
        // Build a minimal TIFF with Make="SONY"
        let data = build_nikon_tiff("SONY");
        let cursor = Cursor::new(data);

        let result = NefFile::parse(cursor);
        match result {
            Err(RawError::Format(FormatError::Nef(msg))) => {
                assert!(
                    msg.contains("Not a Nikon file"),
                    "Expected 'Not a Nikon file' error, got: {}",
                    msg
                );
            }
            Err(_) => {
                // Other errors might occur before Make is read - acceptable
            }
            Ok(_) => {
                panic!("Should not accept a non-Nikon file as NEF");
            }
        }
    }

    #[test]
    fn test_malformed_tiff_invalid_magic() {
        // Invalid magic bytes
        let data = vec![0u8; 32];
        let cursor = Cursor::new(data);
        let result = NefFile::parse(cursor);
        assert!(result.is_err(), "Should fail on invalid magic bytes");
    }

    #[test]
    fn test_truncated_tiff_fails_gracefully() {
        // Only 4 bytes - too short for a valid TIFF header
        let data = vec![b'I', b'I', 42, 0];
        let cursor = Cursor::new(data);
        let result = NefFile::parse(cursor);
        assert!(result.is_err(), "Should fail on truncated TIFF");
    }

    #[test]
    fn test_white_level_calculation() {
        // White level is (1 << bit_depth) - 1
        assert_eq!(white_level_from_bit_depth(12), 4095);
        assert_eq!(white_level_from_bit_depth(14), 16383);

        // Edge cases: should not panic
        assert_eq!(white_level_from_bit_depth(0), 0);
        assert_eq!(white_level_from_bit_depth(16), u16::MAX);
        assert_eq!(white_level_from_bit_depth(32), u16::MAX);
        assert_eq!(white_level_from_bit_depth(255), u16::MAX);
    }
}
