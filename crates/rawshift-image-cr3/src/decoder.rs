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
//!   - `trak`: Track boxes, each with the location of its data. The sample entry of a track
//!     of sensor data holds the codec configuration (`CMP1`) and the image area (`IAD1`)
//! - `mdat`: Media data box containing the sensor data, and timed metadata (`CTMD`) with
//!   the black and white levels
//!
//! The sensor data uses Canon's CRX codec, in [`crate::crx`]. See
//! `references/canon-cr3/README.md` for the sources.

use std::io::{Read, Seek, SeekFrom};

use gamut_core::DecodeLimits;
use gamut_ifd::{IfdReader, Value};
use gamut_isobmff::{BoxReader, RawBox};
use tracing::instrument;

use rawshift_image_core::image::{CfaPattern, Dimensions, Point, RawImage, Rect};
use rawshift_image_core::{FormatError, ParseError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use rawshift_image_ifd::canon::MakerNote;
use rawshift_image_ifd::tags;

use crate::crx;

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
    /// Full sensor dimensions with the masked borders, when a track declares them
    pub sensor_size: Option<Dimensions>,
    /// The picture without the masked borders, or the full sensor if the file states no
    /// area that fits it
    pub active_area: Option<Rect>,
    /// Bits per sample (typically 14)
    pub bit_depth: u8,
    /// CFA pattern (Bayer arrangement; Canon defaults to RGGB)
    pub cfa_pattern: CfaPattern,
    /// Black level for each position of a 2x2 block, or 0 if the file states none
    pub black_levels: [u16; 4],
    /// The highest level at which the sensor is linear, or the highest value of
    /// `bit_depth` if the file states none
    pub white_level: u16,
    /// Byte offset to the raw CRX data in the file. In a file of several frames, the first.
    pub raw_data_offset: u64,
    /// Size of the raw CRX data in bytes, of that frame
    pub raw_data_size: u64,
}

/// The most timed metadata that is read. Known files hold up to 130 KB.
const MAX_TIMED_METADATA_BYTES: u64 = 4 * 1024 * 1024;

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
    /// The codec configuration of the sensor data.
    config: Option<crx::Config>,
    limits: DecodeLimits,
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
    /// available metadata (Make, Model, dimensions, image area, levels, CFA pattern, raw
    /// data location).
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
            config: None,
            limits: DecodeLimits::new(),
        };

        cr3.parse_isobmff(file_size)?;
        Ok(cr3)
    }

    /// Get extracted metadata.
    pub fn metadata(&self) -> Option<&Cr3Metadata> {
        self.metadata.as_ref()
    }

    /// Holds a later [`decode_raw`](Self::decode_raw) to `limits`.
    ///
    /// The byte budget covers the samples, the compressed data, and the memory for decoding.
    /// The default is 32768 pixels per side and 2^28 pixels, with no byte budget.
    #[must_use]
    pub fn with_limits(mut self, limits: DecodeLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Extract the embedded JPEG thumbnail.
    ///
    /// CR3 thumbnail extraction from ISOBMFF tracks is not yet implemented.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Decode the raw image data into a [`RawImage`].
    ///
    /// Reads lossless RAW and lossy C-RAW, in full-frame and cropped modes. Of a Dual Pixel
    /// RAW, this is the picture that both halves of the pixels make together.
    ///
    /// # Errors
    /// [`RawError::Unsupported`] for RAW burst and other kinds of data that no sample file
    /// confirms, and [`RawError::LimitExceeded`] for an image past the
    /// [limits](Self::with_limits).
    #[instrument(skip(self), name = "Cr3File::decode_raw")]
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        let (Some(metadata), Some(config)) = (&self.metadata, &self.config) else {
            return Err(cr3_error("No track of sensor data found in CR3 file"));
        };
        let (Some(size), Some(active_area)) = (metadata.sensor_size, metadata.active_area) else {
            return Err(cr3_error("CR3 file states no sensor size"));
        };
        crx::check_budget(config, metadata.raw_data_size, self.limits)?;
        let data = read_at(
            &mut self.reader,
            metadata.raw_data_offset,
            metadata.raw_data_size,
        )?;
        let samples = crx::decode(config, &data)?;
        Ok(
            RawImage::builder(size, active_area, metadata.bit_depth, metadata.cfa_pattern)
                .black_levels(metadata.black_levels)
                .white_level(metadata.white_level)
                .data(samples)
                .build(),
        )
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
                    let moov = Moov::parse(b.body);
                    let levels = moov.timed_metadata.and_then(|(offset, size)| {
                        let size = size.min(MAX_TIMED_METADATA_BYTES);
                        timed_maker_note(&read_at(&mut self.reader, offset, size).ok()?)
                    });
                    self.metadata = Some(moov.metadata(levels.as_ref()));
                    self.config = moov.track.config;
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

fn cr3_error(message: impl Into<String>) -> RawError {
    RawError::Format(FormatError::Cr3(message.into()))
}

/// Reads `size` bytes at `offset`. The memory it takes follows what the file holds, and not
/// `size`.
fn read_at<R: Read + Seek>(reader: &mut R, offset: u64, size: u64) -> RawResult<Vec<u8>> {
    let file_size = reader.seek(SeekFrom::End(0))?;
    if offset.checked_add(size).is_none_or(|end| end > file_size) {
        return Err(RawError::Parse(ParseError::OffsetOutOfBounds {
            offset,
            size,
            file_size,
        }));
    }
    reader.seek(SeekFrom::Start(offset))?;
    let mut data = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
    reader.by_ref().take(size).read_to_end(&mut data)?;
    if data.len() as u64 != size {
        return Err(cr3_error("CR3 file ends in its data"));
    }
    Ok(data)
}

/// What a `moov` body holds.
struct Moov {
    camera: Camera,
    note: MakerNote,
    /// The sensor data.
    track: Track,
    /// Where the timed metadata is, and its size.
    timed_metadata: Option<(u64, u64)>,
}

impl Moov {
    /// Reads the camera and the MakerNote from the Canon `uuid` box, and the location of the
    /// sensor data and of the timed metadata from the track boxes.
    fn parse(moov: &[u8]) -> Self {
        let canon = child_boxes(moov).find(|b| b.user_type == Some(CANON_UUID));
        let canon_child = |ty| child(canon.as_ref()?.payload(), ty);

        // CR3 files have several tracks. The sensor data is the CRX image with the most
        // pixels, and the first one of them: a Dual Pixel RAW has another. Without the
        // codec configuration, the largest track stands in for it.
        let mut track = Track::default();
        let mut timed_metadata = None;
        for candidate in child_boxes(moov)
            .filter(|b| &b.ty == b"trak")
            .filter_map(|b| parse_trak(b.body))
            .filter(|track| track.size > 0)
        {
            if candidate.is_timed_metadata {
                timed_metadata = Some((candidate.offset, candidate.size));
            } else if candidate.rank() > track.rank() {
                track = candidate;
            }
        }
        Self {
            camera: canon_child(b"CMT1")
                .and_then(parse_cmt1)
                .unwrap_or_default(),
            note: canon_child(b"CMT3")
                .and_then(maker_note)
                .unwrap_or_default(),
            track,
            timed_metadata,
        }
    }

    /// The metadata, with the levels from `levels` or else from the MakerNote in `moov`.
    fn metadata(&self, levels: Option<&MakerNote>) -> Cr3Metadata {
        let config = self.track.config.as_ref();
        let sensor_size = config.map_or(self.track.picture_size, crx::Config::size);
        let bit_depth = config.map_or(14, crx::Config::bit_depth);
        let cfa_pattern = config
            .and_then(crx::Config::cfa_pattern)
            .or(self.camera.cfa_pattern)
            .unwrap_or(CfaPattern::Rggb);
        let (black_levels, white_level) =
            levels.unwrap_or(&self.note).levels(bit_depth, cfa_pattern);
        let active_area = sensor_size.map(|size| {
            [self.note.image_area, self.track.image_area]
                .into_iter()
                .flatten()
                .find(|area| area.right() <= size.width() && area.bottom() <= size.height())
                .unwrap_or(Rect::new(Point::ORIGIN, size))
        });
        Cr3Metadata {
            make: self.camera.make.clone(),
            model: self.camera.model.clone(),
            sensor_size,
            active_area,
            bit_depth,
            cfa_pattern,
            black_levels,
            white_level,
            raw_data_offset: self.track.offset,
            raw_data_size: self.track.size,
        }
    }
}

/// Reads a MakerNote that is a TIFF stream of its own.
fn maker_note(tiff: &[u8]) -> Option<MakerNote> {
    let mut reader = IfdReader::open(tiff).ok()?;
    let offset = reader.first_ifd_offset();
    Some(MakerNote::read(&mut reader, offset))
}

/// Finds the MakerNote with ColorData in the timed metadata, `data`.
///
/// It is a list of records: a size of 4 bytes, a type of 2 bytes, 6 more bytes, and the
/// content. In some types, that is another list: a size of 4 bytes, a tag of 4 bytes, and a
/// TIFF stream. All of it is little-endian, and the sizes include these fields.
fn timed_maker_note(mut data: &[u8]) -> Option<MakerNote> {
    const EXIF_TYPES: std::ops::RangeInclusive<u16> = 7..=9;
    while let Some((record, rest)) = sized_record(data, 12) {
        data = rest;
        if !EXIF_TYPES.contains(&u16::from_le_bytes([record[4], record[5]])) {
            continue;
        }
        let mut entries = &record[12..];
        while let Some((entry, rest)) = sized_record(entries, 8) {
            entries = rest;
            if le_u32(entry, 4)? == u32::from(tags::MAKER_NOTE)
                && let Some(note) = maker_note(&entry[8..])
                && !note.color_data.is_empty()
            {
                return Some(note);
            }
        }
    }
    None
}

/// Splits the first record off `data`: it starts with its size, which is at least `header`.
fn sized_record(data: &[u8], header: usize) -> Option<(&[u8], &[u8])> {
    let size = le_u32(data, 0)? as usize;
    (size >= header).then(|| data.split_at_checked(size))?
}

/// The little-endian `u32` at `offset`.
fn le_u32(data: &[u8], offset: usize) -> Option<u32> {
    let bytes = data.get(offset..)?.first_chunk::<4>()?;
    Some(u32::from_le_bytes(*bytes))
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

/// What a track says about its first sample, which is an image or timed metadata.
#[derive(Default)]
struct Track {
    offset: u64,
    size: u64,
    /// The size of the picture, without the borders of a sensor.
    picture_size: Option<Dimensions>,
    config: Option<crx::Config>,
    /// The part of the sensor that is the picture, in the `IAD1` box.
    image_area: Option<Rect>,
    is_timed_metadata: bool,
}

impl Track {
    /// Orders the tracks by how likely they are the sensor data.
    fn rank(&self) -> (bool, u64) {
        match &self.config {
            Some(config) => (true, config.pixels()),
            None => (false, self.size),
        }
    }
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

    let entry = child(stbl, b"stsd").and_then(sample_entry);
    let boxes = entry
        .as_ref()
        .and_then(|entry| entry.body.get(SAMPLE_ENTRY_FIELDS..))
        .unwrap_or_default();
    Some(Track {
        offset,
        size: child(stbl, b"stsz").and_then(first_sample_size)?,
        picture_size: entry.as_ref().and_then(picture_size),
        config: child(boxes, b"CMP1").and_then(crx::Config::read),
        image_area: child(boxes, b"CDI1").and_then(image_area),
        is_timed_metadata: entry.is_some_and(|entry| &entry.ty == b"CTMD"),
    })
}

/// The fields of a `CRAW` sample entry, before the boxes in it.
const SAMPLE_ENTRY_FIELDS: usize = 82;

/// The first sample entry of an `stsd` body.
fn sample_entry(stsd: &[u8]) -> Option<RawBox<'_>> {
    // version(1) + flags(3) + entry_count(4), then the entries, which are boxes.
    if be_u32(stsd, 4)? == 0 {
        return None;
    }
    child_boxes(&stsd[8..]).next()
}

/// The dimensions of a visual sample entry.
fn picture_size(entry: &RawBox<'_>) -> Option<Dimensions> {
    // reserved(6) + data_reference_index(2) + pre_defined/reserved(16), then
    // width(2) + height(2).
    let packed = be_u32(entry.body, 24)?;
    Dimensions::new(packed >> 16, packed & 0xFFFF).ok()
}

/// The picture in the `IAD1` box of a `CDI1` body, which is a FullBox.
fn image_area(cdi1: &[u8]) -> Option<Rect> {
    let iad1 = child(cdi1.get(4..)?, b"IAD1")?;
    // Eight values, the sensor size among them, and then the first and the last column and
    // row of the picture.
    let corner = |offset| be_u32(iad1, offset).map(|packed| (packed >> 16, packed & 0xFFFF));
    let ((left, top), (right, bottom)) = (corner(16)?, corner(20)?);
    let width = right.checked_sub(left)? + 1;
    let height = bottom.checked_sub(top)? + 1;
    Rect::from_coords(left, top, width, height)
}

/// The size of the first sample an `stsz` body lists.
fn first_sample_size(stsz: &[u8]) -> Option<u64> {
    // version(1) + flags(3) + sample_size(4) + sample_count(4), then one size
    // per sample when `sample_size` is 0.
    let sample_size = be_u32(stsz, 4)?;
    if be_u32(stsz, 8)? == 0 {
        return None;
    }
    match sample_size {
        0 => be_u32(stsz, 12).map(u64::from),
        size => Some(size.into()),
    }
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
