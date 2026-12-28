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
    /// The byte budget covers all that `decode_raw` holds at once: the samples, the
    /// compressed data, and the memory for decoding. It does not cover the metadata, which
    /// is already read. It also leaves out the one-time start of rayon's global thread pool,
    /// which the first decode in a process can cause.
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
            ..Default::default()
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
            // The first of two frames.
            assert_eq!(meta.raw_data_size, 3000);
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
            assert_eq!(meta.raw_data_size, 3000);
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
            Moov::parse(&body[..len]).metadata(None);
        }
        let stsd = full_box(b"stsd", &[1], &make_box(b"CRAW", &[0; 28]));
        let stsz = full_box(b"stsz", &[0, u32::MAX, 1, 2], &[]);
        for len in 0..stsd.len() - 8 {
            let entry = sample_entry(&stsd[8..8 + len]);
            assert_eq!(entry.as_ref().and_then(picture_size), None);
        }
        for len in 0..16 {
            assert_eq!(first_sample_size(&stsz[8..8 + len]), None);
        }
        assert_eq!(first_sample_size(&stsz[8..]), Some(1));
        let same = full_box(b"stsz", &[7, 2], &[]);
        assert_eq!(first_sample_size(&same[8..]), Some(7));
        let none = full_box(b"stsz", &[7, 0], &[]);
        assert_eq!(first_sample_size(&none[8..]), None);
    }

    // -------------------------------------------------------------------------
    // Whole files
    // -------------------------------------------------------------------------

    use crate::crx::Config;
    use crate::crx::test_encoder::{encode, picture};
    use gamut_ifd::{ByteOrder, Ifd, TiffFile, Variant};
    use rawshift_image_ifd::canon::note_tags;

    /// A MakerNote as a TIFF stream of its own.
    fn note(tag: u16, values: Vec<u16>) -> Vec<u8> {
        let mut ifd = Ifd::new();
        ifd.set(tag, Value::Short(values));
        let file = TiffFile::new(ByteOrder::LittleEndian, Variant::Classic, vec![ifd]);
        gamut_ifd::write(&file).unwrap()
    }

    /// ColorData of the EOS R6, with a black level of 512 and a white level of 14008.
    fn color_data() -> Vec<u16> {
        let mut data = vec![0; 3656];
        data[0] = 33;
        data[0x157..0x15B].copy_from_slice(&[512, 513, 514, 515]);
        data[0x32B] = 14008;
        data
    }

    /// Timed metadata: a time, and then two lists, the second of which has a MakerNote with
    /// `values` after another one and a directory of another kind.
    fn timed_metadata(values: Vec<u16>) -> Vec<u8> {
        let record = |header: &[u8], content: &[u8]| {
            let size = 4 + header.len() + content.len();
            [&(size as u32).to_le_bytes(), header, content].concat()
        };
        let entry = |tag: u16, tiff: &[u8]| record(&u32::from(tag).to_le_bytes(), tiff);
        let other = entry(tags::MAKER_NOTE, &note(1, vec![1, 2]));
        let exif = entry(tags::EXIF_IFD_POINTER, &note(2, vec![1]));
        let levels = entry(tags::MAKER_NOTE, &note(note_tags::COLOR_DATA, values));
        [
            record(&[1, 0, 0, 0, 1, 0, 0, 0], &[0; 12]),
            record(&[7, 0, 1, 1, 1, 0, 255, 255], &other),
            record(
                &[8, 0, 1, 1, 1, 0, 255, 255],
                &[other.clone(), exif, levels].concat(),
            ),
        ]
        .concat()
    }

    /// The parts of a file with sensor data, which a test can change.
    struct TestFile {
        config: Config,
        sensor_info: Vec<u16>,
        image_area: [u16; 4],
        color_data: Vec<u16>,
    }

    const SENSOR: (u32, u32) = (96, 64);

    impl TestFile {
        fn new() -> Self {
            Self {
                config: Config::test(0x100, 0, SENSOR.0, SENSOR.1, 48),
                sensor_info: vec![34, 96, 64, 1, 1, 12, 6, 91, 59, 0, 0, 0, 0],
                image_area: [12, 6, 91, 59],
                color_data: color_data(),
            }
        }

        fn build(&self) -> (Vec<u16>, Vec<u8>) {
            let samples = picture(SENSOR.0 as usize, SENSOR.1 as usize);
            let mut config = self.config.clone();
            let frame = encode(&mut config, &samples);
            let small = {
                let mut config = Config::test(0x100, 0, 48, 48, 48);
                let mut data = encode(&mut config, &picture(48, 48));
                // This track has more bytes, but fewer pixels.
                data.resize(frame.len() + 100, 0);
                (config, data)
            };
            let timed = timed_metadata(self.color_data.clone());

            let track = |entry: Vec<u8>, offset: usize, size: usize| {
                let stsd = full_box(b"stsd", &[1], &entry);
                let sizes = full_box(b"stsz", &[size as u32, 1], &[]);
                let offsets = full_box(b"co64", &[1, 0, offset as u32], &[]);
                let stbl = make_box(b"stbl", &[stsd, sizes, offsets].concat());
                make_box(b"trak", &make_box(b"mdia", &make_box(b"minf", &stbl)))
            };
            let craw = |config: &Config| {
                let mut entry = vec![0; SAMPLE_ENTRY_FIELDS];
                // The picture, which is not the size of the sensor.
                entry[24..28].copy_from_slice(&[0, 80, 0, 54]);
                entry.extend(make_box(b"CMP1", &config.cmp1()));
                let mut area = vec![0; 16];
                area.extend(self.image_area.iter().flat_map(|side| side.to_be_bytes()));
                area.resize(48, 0);
                entry.extend(full_box(b"CDI1", &[], &make_box(b"IAD1", &area)));
                make_box(b"CRAW", &entry)
            };
            let mut canon = make_canon_uuid();
            canon.extend(make_box(
                b"CMT3",
                &note(note_tags::SENSOR_INFO, self.sensor_info.clone()),
            ));
            let size = canon.len() as u32;
            canon[..4].copy_from_slice(&size.to_be_bytes());

            let build = |start: usize| {
                let (small_at, frame_at) = (start, start + small.1.len());
                let timed_at = frame_at + frame.len();
                let ctmd = make_box(b"CTMD", &[0; 20]);
                let moov = [
                    canon.clone(),
                    track(craw(&small.0), small_at, small.1.len()),
                    track(craw(&config), frame_at, frame.len()),
                    track(ctmd, timed_at, timed.len()),
                    // The other half of a Dual Pixel RAW, which is not there.
                    track(craw(&config), usize::MAX, frame.len()),
                ];
                let mut data = make_ftyp_box(b"crx ");
                data.extend(make_box(b"moov", &moov.concat()));
                data.extend([0, 0, 0, 0]);
                data.extend(b"mdat");
                data
            };
            let mut data = build(build(0).len());
            data.extend([small.1, frame, timed].concat());
            (samples, data)
        }

        fn decode(&self) -> RawResult<RawImage> {
            Cr3File::parse(Cursor::new(self.build().1))?.decode_raw()
        }
    }

    #[test]
    fn a_file_decodes_with_what_it_states() {
        let mut file = TestFile::new();
        for (version, levels, tile) in [(0x100, 0, 48), (0x100, 3, 48), (0x200, 3, 96)] {
            file.config = Config::test(version, levels, SENSOR.0, SENSOR.1, tile);
            let (samples, data) = file.build();
            let mut cr3 = Cr3File::parse(Cursor::new(data)).unwrap();
            let image = cr3.decode_raw().unwrap();
            assert_eq!((image.width(), image.height()), SENSOR);
            assert_eq!(image.data, samples);
            assert_eq!(Some(image.active_area()), Rect::from_coords(12, 6, 80, 54));
            assert_eq!(image.black_levels(), &[512, 513, 514, 515]);
            assert_eq!(image.white_level(), 14008);
            assert_eq!(image.bit_depth(), 14);

            let metadata = cr3.metadata().unwrap();
            assert_eq!(metadata.active_area, Some(image.active_area()));
            assert_eq!(metadata.sensor_size, Some(image.size()));
        }
    }

    /// `CMT1` states another order than the codec configuration, which comes first.
    #[test]
    fn the_colour_pattern_comes_from_the_codec_configuration() {
        let image = TestFile::new().decode().unwrap();
        assert_eq!(image.cfa_pattern(), CfaPattern::Rggb);
    }

    #[test]
    fn the_image_area_has_to_fit_the_sensor() {
        let area = |sensor_info: [u16; 4], image_area: [u16; 4]| {
            let mut file = TestFile::new();
            file.sensor_info[5..9].copy_from_slice(&sensor_info);
            file.image_area = image_area;
            let image = file.decode().unwrap();
            Some(image.active_area())
        };
        let good = [2, 4, 81, 43];
        let expected = Rect::from_coords(2, 4, 80, 40);
        assert_eq!(area(good, [0, 0, 9, 9]), expected);
        for bad in [
            [2, 4, 96, 43],
            [2, 4, 81, 64],
            [9, 4, 2, 43],
            [0, 0, u16::MAX, 9],
        ] {
            assert_eq!(area(bad, good), expected, "{bad:?}");
            assert_eq!(area(bad, bad), Rect::from_coords(0, 0, 96, 64), "{bad:?}");
        }
    }

    #[test]
    fn a_file_without_known_levels_has_the_full_range() {
        let mut file = TestFile::new();
        file.color_data[0] = 99;
        let image = file.decode().unwrap();
        assert_eq!(image.black_levels(), &[0; 4]);
        assert_eq!(image.white_level(), 16383);
    }

    #[test]
    fn damaged_timed_metadata_states_no_levels() {
        let data = timed_metadata(color_data());
        assert_eq!(timed_maker_note(&data).unwrap().color_data.len(), 3656);
        for length in (0..data.len()).step_by(5) {
            assert!(timed_maker_note(&data[..length]).is_none(), "{length}");
        }
        for at in 0..200 {
            for bits in [0xFF, 0x80, 0x01] {
                let mut damaged = data.clone();
                damaged[at] ^= bits;
                let _ = timed_maker_note(&damaged);
            }
        }
    }

    #[test]
    fn a_file_is_held_to_its_budget() {
        let (_, data) = TestFile::new().build();
        let decode = |bytes| {
            Cr3File::parse(Cursor::new(&data))
                .unwrap()
                .with_limits(DecodeLimits::new().with_max_image_bytes(bytes))
                .decode_raw()
        };
        assert!(decode(1 << 20).is_ok());
        let samples = (SENSOR.0 * SENSOR.1 * 2) as usize;
        assert!(matches!(
            decode(samples),
            Err(RawError::LimitExceeded { .. })
        ));
    }

    /// Cut or changed anywhere, a file is an error or decodes, and does not panic.
    #[test]
    fn a_damaged_file_does_not_panic() {
        let (_, data) = TestFile::new().build();
        let decode = |data: &[u8]| Cr3File::parse(Cursor::new(data))?.decode_raw();
        for length in (0..data.len()).step_by(41) {
            // Only the levels are behind the sensor data.
            if let Ok(image) = decode(&data[..length]) {
                assert_eq!(image.black_levels(), &[0; 4], "{length}");
            }
        }
        for at in 0..2000.min(data.len()) {
            for bits in [0xFF, 0x80, 0x01] {
                let mut damaged = data.clone();
                damaged[at] ^= bits;
                let _ = decode(&damaged);
            }
        }
    }

    /// `data`, with `find` replaced by `replacement` of the same length, in every place.
    fn replaced(mut data: Vec<u8>, find: &[u8], replacement: &[u8]) -> Vec<u8> {
        let places: Vec<usize> = (0..=data.len() - find.len())
            .filter(|at| data[*at..].starts_with(find))
            .collect();
        assert!(!places.is_empty());
        for at in places {
            data[at..at + find.len()].copy_from_slice(replacement);
        }
        data
    }

    /// Where a `CMP1` body has the bit depth, then the planes and the pattern in one byte, and
    /// then the encoding and the levels in another.
    const CODEC: usize = 24;

    #[test]
    fn a_file_without_a_decoder_is_unsupported_and_still_has_metadata() {
        let file = TestFile::new();
        let (_, data) = file.build();
        let body = file.config.cmp1();
        for (at, value) in [
            // An unknown version.
            (4, 0x03),
            // Samples of 12 bits, one plane, and RAW burst.
            (CODEC, 12),
            (CODEC + 1, 0x10),
            (CODEC + 2, 0x30),
        ] {
            let mut edited = body[..28].to_vec();
            edited[at] = value;
            let data = replaced(data.clone(), &body[..28], &edited);
            let mut cr3 = Cr3File::parse(Cursor::new(data)).unwrap();
            let error = cr3.decode_raw().unwrap_err();
            assert!(error.is_unsupported(), "{at}: {error}");
            assert_eq!(cr3.metadata().unwrap().model, "Canon EOS R5");
        }
    }

    #[test]
    fn a_file_cut_in_its_sensor_data_is_not_unsupported() {
        let (_, data) = TestFile::new().build();
        let cr3 = Cr3File::parse(Cursor::new(&data)).unwrap();
        let start = cr3.metadata().unwrap().raw_data_offset as usize;
        let mut cut = Cr3File::parse(Cursor::new(&data[..start + 100])).unwrap();
        let error = cut.decode_raw().unwrap_err();
        assert!(matches!(error, RawError::Parse(_)), "{error}");
        assert!(!error.is_unsupported());
    }

    #[test]
    fn a_file_without_sensor_data_is_an_error() {
        let moov = make_box(b"moov", &make_moov_body(full_box(b"stco", &[1, 512], &[])));
        for moov in [moov, make_box(b"moov", &[])] {
            let mut data = make_ftyp_box(b"crx ");
            data.extend(moov);
            let mut cr3 = Cr3File::parse(Cursor::new(data)).unwrap();
            let error = cr3.decode_raw().unwrap_err();
            assert!(matches!(error, RawError::Format(FormatError::Cr3(_))));
            assert!(!error.is_unsupported());
        }
    }
}
