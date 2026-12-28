//! Adobe DNG (Digital Negative) format support.
//!
//! Raw-image decoding (uncompressed, Deflate, lossless and lossy JPEG, and
//! DNG 1.7 JPEG XL — the iPhone ProRAW scheme) is backed by [`gamut_dng::DngDecoder`];
//! the EXIF/GPS/thumbnail tree walk reuses the shared [`gamut_ifd`] helpers in
//! [`rawshift_image_ifd`]. DNG tag semantics that gamut-dng does not type yet
//! (NoiseProfile, ProfileToneCurve) are read from the decoder's verbatim
//! `RawTag` extras.
//!
//! [`DngContainer::open`] reads the directories alone, so a caller can see what
//! a file declares before [`DngContainer::decode`] spends memory on it.

use std::collections::BTreeSet;
use std::io::{Read, Seek};
use std::marker::PhantomData;

pub use gamut_dng::DecodeLimits;
use gamut_dng::{DecodedDng, DngDecoder, RawLevels, RawPhotometry, RawTag, tags as dng_tags};
use gamut_ifd::{Ifd, IfdReader, Value};

use rawshift_image_core::RgbImage;
use rawshift_image_core::image::{CfaPattern, Dimensions, Point, RawImage, Rect};
use rawshift_image_core::{ParseError, RawError, RawResult};
use rawshift_image_ifd as ifd;
use rawshift_image_ifd::tags;
use rawshift_image_metadata::exif::content_identifier;

/// Metadata extracted from a DNG file.
#[derive(Debug, Clone)]
pub struct DngMetadata {
    /// Camera manufacturer
    pub make: String,
    /// Camera model
    pub model: String,
    /// Unique camera model identifier
    pub unique_camera_model: String,
    /// Full sensor dimensions
    pub sensor_size: Dimensions,
    /// Active/crop area (if different from sensor size)
    pub active_area: Option<Rect>,
    /// Default crop origin
    pub default_crop_origin: Option<(u32, u32)>,
    /// Default crop size
    pub default_crop_size: Option<(u32, u32)>,
    /// Bits per sample of the *decoded* samples. JPEG XL raw data decodes to
    /// full-range 16-bit (the reference SDK's semantics), so a ProRAW DNG that
    /// stores a 10-bit codestream reports 16 here.
    pub bit_depth: u8,
    /// Samples per pixel (1 for CFA, 3 for LinearRaw RGB)
    pub samples_per_pixel: u8,
    /// Compression type (1 = uncompressed, 7 = lossless JPEG,
    /// 34892 = lossy JPEG, 52546 = JPEG XL)
    pub compression: u16,
    /// Photometric interpretation (32803=CFA, 34892=LinearRaw)
    pub photometric_interpretation: u16,
    /// True if LinearRaw (pre-demosaiced RGB)
    pub is_linear_raw: bool,
    /// Color matrix 1 (XYZ to camera native, illuminant 1)
    pub color_matrix1: Option<[f64; 9]>,
    /// Color matrix 2 (XYZ to camera native, illuminant 2)
    pub color_matrix2: Option<[f64; 9]>,
    /// As-shot neutral white balance
    pub as_shot_neutral: Option<[f64; 3]>,
    /// Analog balance
    pub analog_balance: Option<[f64; 3]>,
    /// Black level pattern values (rounded; `BlackLevelRepeatDim` cells in
    /// row-column-sample order)
    pub black_levels: Vec<u32>,
    /// White level per sample plane
    pub white_levels: Vec<u32>,
    /// DNG version (major, minor, patch, patch2)
    pub dng_version: [u8; 4],
    /// CFA pattern (only valid if not LinearRaw)
    pub cfa_pattern: Option<CfaPattern>,
    /// Linearization table (if present)
    pub linearization_table: Option<Vec<u16>>,
    /// Baseline exposure in EV (positive = brighten, negative = darken)
    pub baseline_exposure: Option<f32>,
    /// Calibration illuminant 1
    pub calibration_illuminant_1: Option<u16>,
    /// Calibration illuminant 2
    pub calibration_illuminant_2: Option<u16>,
    /// Noise profile coefficients
    pub noise_profile: Option<Vec<f64>>,
    /// Profile name
    pub profile_name: Option<String>,
    /// Profile tone curve
    pub profile_tone_curve: Option<Vec<f32>>,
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
    /// Raw bytes of OpcodeList1 (applied to raw CFA data before demosaic)
    pub opcode_list1: Vec<u8>,
    /// Raw bytes of OpcodeList2 (applied to linear/demosaiced data)
    pub opcode_list2: Vec<u8>,
    /// Raw bytes of OpcodeList3 (applied after colour processing)
    pub opcode_list3: Vec<u8>,
}

/// How an image IFD's pixels are split in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DngChunks {
    /// Full-width bands of rows.
    Strips {
        /// How many strips `StripOffsets` lists.
        count: usize,
    },
    /// Tiles, padded past the image's right and bottom edges.
    Tiles {
        /// How many tiles `TileOffsets` lists.
        count: usize,
        /// `TileWidth`, or 0 when the file does not state it.
        width: u32,
        /// `TileLength`, or 0 when the file does not state it.
        height: u32,
    },
}

/// What one image IFD of a DNG declares about itself. None of the fields has
/// been checked against the image data.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DngImageLayout {
    /// `ImageWidth` × `ImageLength`.
    pub dimensions: Dimensions,
    /// `SamplesPerPixel` (1 when absent, the TIFF default).
    pub samples_per_pixel: u32,
    /// The first `BitsPerSample` (1 when absent, the TIFF default).
    pub bits_per_sample: u32,
    /// The `Compression` code (1, uncompressed, when absent).
    pub compression: u32,
    /// The `PhotometricInterpretation` code (32803 = CFA, 34892 = LinearRaw),
    /// if stated.
    pub photometric_interpretation: Option<u32>,
    /// `NewSubFileType` (0, the main image, when absent).
    pub new_subfile_type: u32,
    /// The strips or tiles holding the pixels.
    pub chunks: DngChunks,
    /// See [`Self::is_decodable`].
    decodable: bool,
}

impl DngImageLayout {
    /// The layout `ifd` declares in the file `data`, or `None` when it holds no
    /// image: no strips or tiles, or no usable dimensions.
    fn of(ifd: &Ifd, data: &[u8]) -> Option<Self> {
        let number = |tag| ifd.get_u32(tag);
        let count = |tag| ifd.get(tag).map(|value| value.count() as usize);
        let chunks = match count(tags::TILE_OFFSETS) {
            Some(count) => DngChunks::Tiles {
                count,
                width: number(tags::TILE_WIDTH).unwrap_or(0),
                height: number(tags::TILE_LENGTH).unwrap_or(0),
            },
            None => DngChunks::Strips {
                count: count(tags::STRIP_OFFSETS)?,
            },
        };
        let compression = number(tags::COMPRESSION).unwrap_or(1);
        // The conversion also accepts codes DNG gives no meaning, by their TIFF
        // aliases; only a code that maps back to itself is DNG's own.
        let scheme = u16::try_from(compression).ok().and_then(|code| {
            let scheme = gamut_dng::Compression::try_from(code).ok()?;
            (u16::from(scheme) == code).then_some(scheme)
        });
        let photometric_interpretation = number(tags::PHOTOMETRIC_INTERPRETATION);
        let decodable = match scheme {
            // One code for every JPEG process. gamut decodes only the lossless
            // one in a raw image, and the DCT ones in the usual previews. Any
            // other image counts as decodable, so the budget errs on the high side.
            Some(gamut_dng::Compression::Jpeg) => {
                !matches!(photometric_interpretation, Some(CFA | LINEAR_RAW))
                    || !first_chunk(ifd, data).is_some_and(is_dct_jpeg)
            }
            Some(scheme) => gamut_dng::is_decodable(scheme),
            None => false,
        };
        Some(Self {
            dimensions: Dimensions::new(number(tags::IMAGE_WIDTH)?, number(tags::IMAGE_LENGTH)?)
                .ok()?,
            samples_per_pixel: number(dng_tags::SAMPLES_PER_PIXEL).unwrap_or(1),
            bits_per_sample: ifd::first_u32(ifd, tags::BITS_PER_SAMPLE).unwrap_or(1),
            compression,
            photometric_interpretation,
            new_subfile_type: number(tags::NEW_SUBFILE_TYPE).unwrap_or(0),
            chunks,
            decodable,
        })
    }

    /// Pixels the image declares.
    pub fn pixels(&self) -> u64 {
        u64::from(self.dimensions.width()) * u64::from(self.dimensions.height())
    }

    /// Bytes the image takes once decoded to 16-bit samples, saturating.
    pub fn decoded_bytes(&self) -> u64 {
        self.pixels()
            .saturating_mul(u64::from(self.samples_per_pixel))
            .saturating_mul(2)
    }

    /// Whether [`DngContainer::decode`] has a decoder for the compression. An
    /// image it has none for stays in its compressed form, and a raw image it
    /// has none for fails with [`RawError::Unsupported`].
    ///
    /// Compression 7 covers lossless JPEG, which always has a decoder, and DCT
    /// JPEG, which has one in a preview but not in a raw image. The first strip
    /// or tile's frame header tells them apart; without a readable one this is
    /// `true`.
    pub fn is_decodable(&self) -> bool {
        self.decodable
    }
}

/// The bytes of the first strip or tile `ifd` locates in `data`.
fn first_chunk<'a>(ifd: &Ifd, data: &'a [u8]) -> Option<&'a [u8]> {
    let (offsets, counts) = if ifd.get(tags::TILE_OFFSETS).is_some() {
        (tags::TILE_OFFSETS, tags::TILE_BYTE_COUNTS)
    } else {
        (tags::STRIP_OFFSETS, tags::STRIP_BYTE_COUNTS)
    };
    let first = |tag| usize::try_from(*ifd.get_u64_vec(tag)?.first()?).ok();
    let start = first(offsets)?;
    data.get(start..start.checked_add(first(counts)?)?)
}

/// `PhotometricInterpretation` of the two kinds of raw image (DNG 1.7.1).
const CFA: u32 = 32803;
const LINEAR_RAW: u32 = 34892;

/// The most marker segments [`is_dct_jpeg`] reads, so that directories
/// sharing one long run of segments cost a bounded walk each.
const MAX_JPEG_SEGMENTS: usize = 256;

/// Whether a JPEG's first frame header names a process other than lossless
/// Huffman (SOF3), the only one gamut-dng decodes in a raw image.
///
/// `true` takes a raw image out of the decode budget, so it is returned only for
/// a stream gamut's lossless decoder refuses at that same header. Anything
/// unclear is `false`: no frame header, bytes between segments, or too many
/// segments.
fn is_dct_jpeg(jpeg: &[u8]) -> bool {
    let Some(mut rest) = jpeg.strip_prefix(&[0xFF, 0xD8]) else {
        return false;
    };
    for _ in 0..MAX_JPEG_SEGMENTS {
        let &[0xFF, marker, high, low, ..] = rest else {
            return false;
        };
        match marker {
            // SOF3; DHT and JPG share the SOF range (T.81 Table B.1).
            0xC3 => return false,
            0xC4 | 0xC8 => {}
            0xC0..=0xCF => return true,
            // EOI, SOS: the headers ended. Fill bytes: not worth following.
            0xD9 | 0xDA | 0xFF => return false,
            _ => {}
        }
        let length = usize::from(u16::from_be_bytes([high, low]));
        let Some(next) = rest.get(2 + length..) else {
            return false;
        };
        rest = next;
    }
    false
}

/// An opened DNG whose images have not been decoded.
///
/// ```no_run
/// use rawshift_image_dng::{DecodeLimits, DngContainer};
///
/// let file = std::fs::File::open("photo.dng")?;
/// let container = DngContainer::open(std::io::BufReader::new(file))?;
/// for image in container.images() {
///     println!("{image:?}");
/// }
/// let mut dng = container.decode(DecodeLimits::new().with_max_pixels(100_000_000))?;
/// let raw = dng.decode_raw()?;
/// # Ok::<(), rawshift_image_core::RawError>(())
/// ```
pub struct DngContainer<R> {
    /// The whole file, read into memory.
    data: Vec<u8>,
    /// Every image IFD, in the order gamut-dng walks them.
    images: Vec<DngImageLayout>,
    /// The reader type this file was opened from.
    _reader: PhantomData<R>,
}

impl<R: Read + Seek> DngContainer<R> {
    /// Reads the file and its image directories. No image data is decoded.
    ///
    /// # Errors
    /// [`RawError::Parse`] when IFD 0 has no `DNGVersion`, and
    /// [`RawError::Gamut`] when the TIFF structure is malformed.
    pub fn open(reader: R) -> RawResult<Self> {
        let data = ifd::read_all(reader)?;
        let images = image_layouts(&data)?;
        Ok(Self {
            data,
            images,
            _reader: PhantomData,
        })
    }

    /// Every image the file declares: the raw image, previews, masks, and
    /// depth maps, in file order.
    pub fn images(&self) -> &[DngImageLayout] {
        &self.images
    }

    /// Decodes every image the file holds, within one budget for all of them.
    ///
    /// The result keeps the raw image and the decoded sub-images together, so
    /// `limits` applies to their sum: `max_pixels` to the pixels of every image
    /// that will be decoded, and `max_image_bytes` to their 16-bit samples.
    /// `max_width` and `max_height` hold each image, and each tile must fit the
    /// budget by itself. An image without a decoder for its compression
    /// ([`DngImageLayout::is_decodable`]), such as one DNG does not define, stays
    /// compressed and costs nothing. One that stays compressed for another
    /// reason, such as floating-point samples, is still counted.
    ///
    /// The budget does not cover the file itself, nor the copy of the raw image
    /// [`DngFile::decode_raw`] or [`DngFile::decode_linear_raw`] returns.
    ///
    /// # Errors
    /// [`RawError::LimitExceeded`], before any image is decoded, when the images
    /// need more than `limits`; [`RawError::Unsupported`] when the raw image
    /// uses a compression or layout with no decoder; [`RawError::Gamut`] when
    /// the file is malformed.
    pub fn decode(self, limits: DecodeLimits) -> RawResult<DngFile<R>> {
        check_budget(&self.images, limits)?;
        let decoded = DngDecoder::new()
            .with_limits(limits)
            .decode(&self.data)
            .map_err(|e| RawError::gamut_decode("DNG: decode", e))?;
        let tree = ifd::parse_tree(&self.data, "DNG: TIFF structure")?;

        let mut dng = DngFile {
            data: self.data,
            ifds: tree.ifds,
            decoded,
            metadata: None,
            _reader: PhantomData,
        };
        dng.extract_metadata();
        Ok(dng)
    }
}

/// Bounds the `SubIFDs` nesting, at the depth gamut-dng stops.
const MAX_SUB_IFD_DEPTH: usize = 8;

/// Reads the layout of every image gamut-dng would decode: the main chain and
/// its nested `SubIFDs`, depth first.
///
/// [`check_budget`] is only as good as this list, so the walk follows and skips
/// the directories gamut-dng does: Exif and GPS pointers are left out, a page is
/// never revisited as a child, an unreadable child is skipped, and directories
/// that could not lie side by side in the file are not followed.
fn image_layouts(data: &[u8]) -> RawResult<Vec<DngImageLayout>> {
    let malformed = |e| RawError::gamut("DNG: TIFF structure", e);
    let pages = gamut_ifd::read(data).map_err(malformed)?.ifds;
    if !pages
        .first()
        .is_some_and(|ifd0| ifd0.get(tags::DNG_VERSION).is_some())
    {
        return Err(RawError::Parse(ParseError::MissingTag(tags::DNG_VERSION)));
    }

    let mut reader = IfdReader::open(data).map_err(malformed)?;
    let mut visited: BTreeSet<u64> = reader
        .ifds()
        .map_while(Result::ok)
        .map(|raw| raw.offset)
        .collect();
    let mut occupied: usize = pages.iter().map(directory_bytes).sum();

    let mut images = Vec::new();
    // Directories still to visit, next one last, each with its nesting depth.
    let mut pending: Vec<Pending> = pages
        .into_iter()
        .rev()
        .map(|page| Pending::Page(Box::new(page)))
        .collect();
    while let Some(next) = pending.pop() {
        let (ifd, depth) = match next {
            Pending::Page(ifd) => (*ifd, 1),
            Pending::Child { offset, depth } => {
                if !visited.insert(offset) {
                    continue;
                }
                let child = reader
                    .read_ifd(offset)
                    .and_then(|raw| reader.decode_ifd(&raw));
                let Ok(child) = child else { continue };
                let total = occupied.saturating_add(directory_bytes(&child));
                if total > data.len() {
                    continue;
                }
                occupied = total;
                (child, depth)
            }
        };
        images.extend(DngImageLayout::of(&ifd, data));
        if depth < MAX_SUB_IFD_DEPTH
            && let Some(offsets) = ifd.get_u64_vec(tags::SUB_IFDS)
        {
            pending.extend(offsets.into_iter().rev().map(|offset| Pending::Child {
                offset,
                depth: depth + 1,
            }));
        }
    }
    Ok(images)
}

/// A directory [`image_layouts`] has still to visit.
enum Pending {
    /// A page of the main chain, already read.
    Page(Box<Ifd>),
    /// An entry of a `SubIFDs` array.
    Child { offset: u64, depth: usize },
}

/// The fewest bytes a classic TIFF directory with these fields occupies
/// (TIFF 6.0 p. 14): the entry count, 12 bytes per entry, the next offset.
fn directory_bytes(ifd: &Ifd) -> usize {
    ifd.fields().len().saturating_mul(12).saturating_add(6)
}

/// Refuses `images` when decoding them would take more than `limits`.
fn check_budget(images: &[DngImageLayout], limits: DecodeLimits) -> RawResult<()> {
    let refuse = |reason| {
        Err(RawError::LimitExceeded {
            context: "DNG: decode",
            reason,
        })
    };
    let (mut pixels, mut bytes) = (0u64, 0u64);
    for image in images.iter().filter(|image| image.is_decodable()) {
        let (width, height) = (image.dimensions.width(), image.dimensions.height());
        if !limits.admits_dimensions(width, height) {
            return refuse(format!(
                "a {width}x{height} image exceeds the limit of {}x{} or {} pixels",
                limits.max_width(),
                limits.max_height(),
                limits.max_pixels()
            ));
        }
        pixels = pixels.saturating_add(image.pixels());
        bytes = bytes.saturating_add(image.decoded_bytes());
    }
    if pixels > limits.max_pixels() {
        return refuse(format!(
            "the images hold {pixels} pixels together, past the limit of {}",
            limits.max_pixels()
        ));
    }
    if !limits.admits_bytes(bytes) {
        return refuse(format!(
            "the images decode to {bytes} bytes together, past the limit of {}",
            limits.max_image_bytes()
        ));
    }
    Ok(())
}

/// Parsed Adobe DNG file.
pub struct DngFile<R> {
    /// The whole file, read into memory (needed for thumbnail extraction).
    data: Vec<u8>,
    /// The main IFD chain (with SubIFDs/Exif/GPS pointer groups resolved),
    /// used for the metadata/thumbnail reads gamut-dng does not type.
    ifds: Vec<Ifd>,
    /// The gamut-dng decode: raw image, camera profile, version, and the
    /// verbatim extras.
    decoded: DecodedDng,
    /// Extracted metadata
    metadata: Option<DngMetadata>,
    /// The reader type this file was parsed from.
    _reader: PhantomData<R>,
}

impl<R: Read + Seek> DngFile<R> {
    /// Opens and decodes a DNG file within the default [`DecodeLimits`]: 32768
    /// pixels per side, and 2^28 pixels for all of its images together.
    ///
    /// Use [`DngContainer`] to inspect a file before decoding it, or to set
    /// another budget. [`Self::decode_raw`] / [`Self::decode_linear_raw`] bridge
    /// the decoded samples into rawshift's image types.
    pub fn parse(reader: R) -> RawResult<Self> {
        DngContainer::open(reader)?.decode(DecodeLimits::new())
    }

    /// Get IFD0 (main IFD).
    fn ifd0(&self) -> Option<&Ifd> {
        self.ifds.first()
    }

    /// Get the extracted metadata.
    pub fn metadata(&self) -> Option<&DngMetadata> {
        self.metadata.as_ref()
    }

    /// Extract metadata from the decoded DNG and the parsed IFD tree.
    fn extract_metadata(&mut self) {
        let raw = &self.decoded.raw;
        // Absent for a DNG with no colour calibration (a monochrome camera).
        let profile = self.decoded.profile.as_ref();
        let levels = raw.levels();

        // Container-side metadata (tags gamut-dng consumes without exposing,
        // or that live outside its typed surface).
        let ifd0 = self.ifd0();
        let make = ifd0
            .and_then(|i| ifd::ascii_tag(i, tags::MAKE))
            .unwrap_or_default();
        let model = ifd0
            .and_then(|i| ifd::ascii_tag(i, tags::MODEL))
            .unwrap_or_default();
        let exif = ifd0.map(ifd::extract_exif).unwrap_or_default();
        let datetime = ifd0.map(ifd::extract_datetime).unwrap_or_default();
        let gps = ifd0.map(ifd::extract_gps).unwrap_or_default();
        let (lens_make, lens_model) = ifd0.map(ifd::extract_lens_info).unwrap_or_default();
        let orientation = ifd0.and_then(ifd::extract_orientation);
        let (compression, photometric_interpretation) = raw_container_codes(&self.ifds);

        // Typed camera-profile fields.
        let unique_camera_model = match profile {
            Some(profile) => profile.unique_camera_model().to_string(),
            None => ifd0
                .and_then(|i| ifd::ascii_tag(i, tags::UNIQUE_CAMERA_MODEL))
                .unwrap_or_default(),
        };
        let color_matrix1 = profile.map(|p| *p.color_matrix1());
        let (color_matrix2, calibration_illuminant_2) =
            match profile.and_then(|p| p.second_illuminant()) {
                Some((m, ill)) => (Some(*m), Some(u16::from(*ill))),
                None => (None, None),
            };
        let calibration_illuminant_1 = profile.map(|p| u16::from(p.calibration_illuminant1()));
        let as_shot_neutral = profile.map(|p| *p.as_shot_neutral());
        let analog_balance = profile.and_then(|p| p.analog_balance().copied());
        let baseline_exposure = profile
            .and_then(|p| p.baseline_exposure())
            .map(|v| v as f32);

        let noise_profile = self.decoded.noise_profile.as_ref().map(|noise| {
            noise
                .planes
                .iter()
                .flat_map(|plane| [plane.scale, plane.offset])
                .collect()
        });
        let profile_tone_curve = self
            .decoded
            .color_profile
            .as_ref()
            .and_then(|p| p.tone_curve.as_ref())
            .map(|curve| curve.iter().flat_map(|&(x, y)| [x, y]).collect());
        // A raw IFD's ProfileName wins over IFD 0's, matching the legacy
        // preference; gamut-dng types only the latter.
        let profile_name = extra_value(&self.decoded, tags::PROFILE_NAME)
            .and_then(Value::as_str)
            .map(ifd::clean_ascii)
            .or_else(|| profile.and_then(|p| p.profile_name()).map(str::to_string));

        let photometry = raw.photometry();
        let is_linear_raw = matches!(photometry, RawPhotometry::LinearRaw { .. });
        let cfa_pattern = cfa_pattern_of(photometry);

        self.metadata = Some(DngMetadata {
            make,
            model,
            unique_camera_model,
            sensor_size: raw.dimensions(),
            active_area: raw
                .active_area()
                .and_then(|area| active_area_rect(area, raw.dimensions())),
            default_crop_origin: raw.default_crop().map(|(o, _)| (o[0], o[1])),
            default_crop_size: raw.default_crop().map(|(_, s)| (s[0], s[1])),
            bit_depth: raw.bits_per_sample() as u8,
            samples_per_pixel: raw.samples_per_pixel() as u8,
            compression,
            photometric_interpretation,
            is_linear_raw,
            color_matrix1,
            color_matrix2,
            as_shot_neutral,
            analog_balance,
            black_levels: levels.black().iter().map(|&v| v.round() as u32).collect(),
            white_levels: levels.white().iter().map(|&v| v.round() as u32).collect(),
            dng_version: self.decoded.dng_version,
            cfa_pattern,
            linearization_table: levels.linearization_table().map(<[u16]>::to_vec),
            baseline_exposure,
            calibration_illuminant_1,
            calibration_illuminant_2,
            noise_profile,
            profile_name,
            profile_tone_curve,
            exif,
            datetime,
            gps,
            lens_make,
            lens_model,
            orientation,
            opcode_list1: opcode_bytes(raw.opcode_list1()),
            opcode_list2: opcode_bytes(raw.opcode_list2()),
            opcode_list3: opcode_bytes(raw.opcode_list3()),
        });
    }

    /// Extract the embedded JPEG thumbnail, if present.
    ///
    /// Searches IFDs for a thumbnail (NewSubfileType=1) or falls back to
    /// JPEGInterchangeFormat in IFD 0.
    pub fn thumbnail(&mut self) -> RawResult<Option<Vec<u8>>> {
        let mut all = Vec::new();
        flatten_ifds(&self.ifds, &mut all);
        for ifd in &all {
            if ifd.get(tags::NEW_SUBFILE_TYPE).and_then(Value::as_u32) == Some(1)
                && let Some(thumb) = ifd::jpeg_thumbnail(&self.data, ifd)?
            {
                return Ok(Some(thumb));
            }
        }
        match self.ifd0() {
            Some(ifd0) => ifd::jpeg_thumbnail(&self.data, ifd0),
            None => Ok(None),
        }
    }

    /// Decode the raw image data.
    ///
    /// For LinearRaw (iPhone ProRAW), this returns the already-demosaiced RGB
    /// samples interleaved in [`RawImage::data`]. For CFA (Bayer) data, this
    /// returns a RawImage that needs demosaicing.
    ///
    /// Matching the legacy decoder, the linearization table (if present) is
    /// applied as a lookup; black-level subtraction stays in `transforms/`.
    pub fn decode_raw(&mut self) -> RawResult<RawImage> {
        let raw = &self.decoded.raw;
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| RawError::Unsupported("Metadata not extracted".to_string()))?;

        let mut samples = raw.samples().to_vec();
        if let Some(table) = raw.levels().linearization_table() {
            apply_linearization(&mut samples, table);
        }

        let active_area = metadata
            .active_area
            .unwrap_or(Rect::new(Point::ORIGIN, raw.dimensions()));
        let cfa_pattern = metadata.cfa_pattern.unwrap_or(CfaPattern::Rggb);

        // If a linearization table is applied, the effective bit depth is
        // usually 16-bit (matching the legacy decoder).
        let bit_depth = if raw
            .levels()
            .linearization_table()
            .is_some_and(|t| !t.is_empty())
        {
            16
        } else {
            metadata.bit_depth
        };

        let mut builder =
            RawImage::builder(metadata.sensor_size, active_area, bit_depth, cfa_pattern)
                .black_levels(black_levels_array(raw.levels()))
                .white_level(white_level_u16(raw.levels()))
                .data(samples);
        if let Some(be) = metadata.baseline_exposure {
            builder = builder.baseline_exposure(be);
        }
        if let Some(crop) = raw.default_crop().and_then(default_crop_rect) {
            builder = builder.default_crop(crop);
        }
        Ok(builder.build())
    }

    /// Decode LinearRaw data directly to an RGB image.
    ///
    /// This is the preferred method for iPhone ProRAW files
    /// which are already demosaiced.
    pub fn decode_linear_raw(&mut self) -> RawResult<RgbImage> {
        let raw = &self.decoded.raw;
        let RawPhotometry::LinearRaw { planes } = *raw.photometry() else {
            return Err(RawError::Unsupported(
                "Not a LinearRaw DNG file".to_string(),
            ));
        };
        if planes != 3 {
            return Err(RawError::Unsupported(format!(
                "LinearRaw DNG with {} planes is not supported (expected 3)",
                planes
            )));
        }
        let metadata = self
            .metadata
            .as_ref()
            .ok_or_else(|| RawError::Unsupported("Metadata not extracted".to_string()))?;

        let width = raw.dimensions().width() as usize;
        let height = raw.dimensions().height() as usize;
        let active_area = metadata
            .active_area
            .unwrap_or(Rect::new(Point::ORIGIN, raw.dimensions()));
        let out_width = active_area.size.width() as usize;
        let out_height = active_area.size.height() as usize;
        let offset_x = active_area.origin.x as usize;
        let offset_y = active_area.origin.y as usize;

        // Crop to the active area, applying the linearization lookup (the
        // legacy decoder's per-pixel semantics).
        let table = raw.levels().linearization_table();
        let sensor = raw.samples();
        let mut output = vec![0u16; out_width * out_height * 3];
        for y in 0..out_height {
            let src_y = offset_y + y;
            if src_y >= height {
                break;
            }
            for x in 0..out_width {
                let src_x = offset_x + x;
                if src_x >= width {
                    break;
                }
                let src_idx = (src_y * width + src_x) * 3;
                let dst_idx = (y * out_width + x) * 3;
                for c in 0..3 {
                    let mut val = sensor[src_idx + c];
                    if let Some(table) = table
                        && !table.is_empty()
                    {
                        val = table[(val as usize).min(table.len() - 1)];
                    }
                    output[dst_idx + c] = val;
                }
            }
        }

        let mut image = RgbImage::new(out_width as u32, out_height as u32, output)?;
        image.set_baseline_exposure(metadata.baseline_exposure);
        image.set_default_crop(raw.default_crop().and_then(default_crop_rect));

        // Apply OpcodeList2 — defined as corrections applied to linear raw
        // (post-demosaic) data. This is where GainMap (lens shading
        // correction) lives for iPhone ProRAW.
        if !raw.opcode_list2().is_empty() {
            let opcode_list = crate::opcodes::OpcodeList::parse(&raw.opcode_list2().to_bytes());
            opcode_list.apply_to_rgb(&mut image);
        }

        Ok(image)
    }
}

// ============================================================================
// gamut-dng bridge helpers
// ============================================================================

/// Applies a DNG `LinearizationTable` lookup in place (inputs at or beyond the
/// table length map to the last entry, DNG 1.7.1 p. 99).
fn apply_linearization(samples: &mut [u16], table: &[u16]) {
    if table.is_empty() {
        return;
    }
    for v in samples {
        *v = table[(*v as usize).min(table.len() - 1)];
    }
}

/// Collapses the [`RawLevels`] black pattern to rawshift's `[u16; 4]` per-CFA-
/// channel model (rounded).
///
/// Policy: a full 2×2 single-plane pattern maps cell-for-cell; anything else
/// (uniform values included) fills the four slots by cycling through the
/// pattern cells, which reproduces a uniform level exactly and approximates
/// larger patterns by their leading cells.
fn black_levels_array(levels: &RawLevels) -> [u16; 4] {
    let cells = levels.black();
    let mut out = [0u16; 4];
    if cells.is_empty() {
        return out;
    }
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = cells[i % cells.len()].round().clamp(0.0, 65535.0) as u16;
    }
    out
}

/// The first plane's white level, rounded into rawshift's `u16` model.
fn white_level_u16(levels: &RawLevels) -> u16 {
    levels
        .white()
        .first()
        .map(|&w| w.round().clamp(0.0, 65535.0) as u16)
        .unwrap_or(u16::MAX)
}

/// Maps a DNG `ActiveArea` `[top, left, bottom, right]` to the part of it that
/// lies on the `sensor`, or `None` when that is empty.
///
/// The area sizes the RGB output, so it must not reach past the samples there
/// are.
fn active_area_rect(area: [u32; 4], sensor: Dimensions) -> Option<Rect> {
    let [top, left, bottom, right] = area;
    let (bottom, right) = (bottom.min(sensor.height()), right.min(sensor.width()));
    Rect::from_coords(
        left,
        top,
        right.saturating_sub(left),
        bottom.saturating_sub(top),
    )
}

/// Maps a DNG default crop `(origin, size)` to a [`Rect`], or `None` when it is
/// empty.
fn default_crop_rect(crop: ([u32; 2], [u32; 2])) -> Option<Rect> {
    let (origin, size) = crop;
    Rect::from_coords(origin[0], origin[1], size[0], size[1])
}

/// The rawshift [`CfaPattern`] for a 2×2 CFA photometry, if representable.
fn cfa_pattern_of(photometry: &RawPhotometry) -> Option<CfaPattern> {
    match photometry {
        RawPhotometry::Cfa {
            repeat: (2, 2),
            pattern,
            ..
        } if pattern.len() == 4 => {
            CfaPattern::from_array([pattern[0], pattern[1], pattern[2], pattern[3]])
        }
        _ => None,
    }
}

/// An opcode list's DNG container bytes, or empty when the list is empty
/// (matching the legacy "absent tag" representation).
fn opcode_bytes(list: &gamut_dng::OpcodeList) -> Vec<u8> {
    if list.is_empty() {
        Vec::new()
    } else {
        list.to_bytes()
    }
}

/// Looks up `tag` in the decode's verbatim extras — the raw IFD's first
/// (matching the legacy raw-then-IFD0 read order), then IFD 0's.
fn extra_value(decoded: &DecodedDng, tag: u16) -> Option<&Value> {
    fn find(extras: &[RawTag], tag: u16) -> Option<&Value> {
        extras.iter().find(|t| t.tag == tag).map(|t| &t.value)
    }
    find(&decoded.raw_extra, tag).or_else(|| find(&decoded.ifd0_extra, tag))
}

/// Reads the raw IFD's `Compression` and `PhotometricInterpretation` codes
/// from the parsed container tree (gamut-dng consumes them during decode
/// without exposing them). Uses the legacy heuristic: the raw-photometry IFD
/// with the largest pixel count anywhere in the tree.
fn raw_container_codes(ifds: &[Ifd]) -> (u16, u16) {
    let mut all = Vec::new();
    flatten_ifds(ifds, &mut all);
    let mut best: Option<(&Ifd, u64)> = None;
    for ifd in all {
        let photometric = ifd
            .get(tags::PHOTOMETRIC_INTERPRETATION)
            .and_then(Value::as_u32)
            .unwrap_or(0) as u16;
        if photometric != 32803 && photometric != 34892 {
            continue;
        }
        let width = ifd::first_u32(ifd, tags::IMAGE_WIDTH).unwrap_or(0);
        let height = ifd::first_u32(ifd, tags::IMAGE_LENGTH).unwrap_or(0);
        let pixels = u64::from(width) * u64::from(height);
        if best.map(|(_, p)| p < pixels).unwrap_or(true) {
            best = Some((ifd, pixels));
        }
    }
    match best {
        Some((ifd, _)) => (
            ifd.get(tags::COMPRESSION)
                .and_then(Value::as_u32)
                .unwrap_or(1) as u16,
            ifd.get(tags::PHOTOMETRIC_INTERPRETATION)
                .and_then(Value::as_u32)
                .unwrap_or(32803) as u16,
        ),
        None => (1, 32803),
    }
}

/// Collects every IFD in the resolved tree — the top-level chain plus every
/// sub-IFD group's children, recursively.
fn flatten_ifds<'a>(ifds: &'a [Ifd], out: &mut Vec<&'a Ifd>) {
    for ifd in ifds {
        out.push(ifd);
        for group in ifd.sub_ifds() {
            flatten_ifds(&group.ifds, out);
        }
    }
}

impl<R: Read + Seek> rawshift_image_core::ExtractMetadata for DngFile<R> {
    fn extract_metadata(&self) -> rawshift_image_core::ImageMetadata {
        use rawshift_image_core::metadata::*;

        let m = self.metadata.as_ref();

        ImageMetadata {
            camera: CameraInfo {
                make: m.map(|x| x.make.clone()).unwrap_or_default(),
                model: m.map(|x| x.model.clone()).unwrap_or_default(),
                unique_camera_model: m
                    .map(|x| x.unique_camera_model.clone())
                    .filter(|model| !model.is_empty()),
                lens_make: m.and_then(|x| x.lens_make.clone()),
                lens_model: m.and_then(|x| x.lens_model.clone()),
                lens_info: None,
                serial_number: None,
            },
            exif: m.map(|x| x.exif.clone()).unwrap_or_default(),
            datetime: m.map(|x| x.datetime.clone()).unwrap_or_default(),
            gps: m.map(|x| x.gps.clone()).unwrap_or_default(),
            dng_color: DngColorInfo {
                color_matrix_1: m.and_then(|x| x.color_matrix1),
                color_matrix_2: m.and_then(|x| x.color_matrix2),
                calibration_illuminant_1: m.and_then(|x| x.calibration_illuminant_1),
                calibration_illuminant_2: m.and_then(|x| x.calibration_illuminant_2),
                as_shot_neutral: m.and_then(|x| x.as_shot_neutral),
                analog_balance: m.and_then(|x| x.analog_balance),
                white_balance: None,
                color_temperature: None,
            },
            dng_calibration: DngCalibrationInfo {
                baseline_exposure: m.and_then(|x| x.baseline_exposure.map(|v| v as f64)),
                baseline_noise: None,
                baseline_sharpness: None,
                noise_profile: m.and_then(|x| x.noise_profile.clone()),
                noise_reduction_applied: None,
            },
            dng_profile: DngProfileInfo {
                profile_name: m.and_then(|x| x.profile_name.clone()),
                profile_tone_curve: m.and_then(|x| x.profile_tone_curve.clone()),
            },
            sony_lens_correction: SonyLensCorrection::default(),
            image: ImageInfo {
                orientation: m.and_then(|x| x.orientation),
                bit_depth: m.map(|x| x.bit_depth).unwrap_or(16),
                black_levels: m.map(|x| x.black_levels.clone()).unwrap_or_default(),
                white_level: m.and_then(|x| x.white_levels.first().copied()),
                default_crop_origin: m.and_then(|x| x.default_crop_origin),
                default_crop_size: m.and_then(|x| x.default_crop_size),
            },
            xmp: None,
            icc_profile: None,
            exif_raw: None,
            makernote_raw: None,
            iptc_raw: None,
            c2pa: self.decoded.c2pa.clone(),
            content_identifier: (self.decoded.metadata.exif.as_ref()).and_then(content_identifier),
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

    use gamut_dng::{CalibrationIlluminant, CameraProfile, DngCompression, DngEncoder};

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

    fn test_profile() -> CameraProfile {
        CameraProfile::new(
            "TestCam StripTest",
            [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            CalibrationIlluminant::D65,
            [0.5, 1.0, 0.6],
        )
        .expect("valid profile")
    }

    /// Encode a CFA (RGGB, 16-bit, uncompressed) DNG in memory via gamut-dng.
    fn build_cfa_dng(width: u32, height: u32, pixel_data: &[u16]) -> Vec<u8> {
        let raw = gamut_dng::RawImage::new_cfa(
            gamut_dng::Dimensions::new(width, height).unwrap(),
            16,
            (2, 2),
            vec![0, 1, 1, 2],
            pixel_data.to_vec(),
        )
        .unwrap()
        .with_black_level(128.0)
        .unwrap();
        let mut out = Vec::new();
        DngEncoder::new()
            .with_compression(DngCompression::Uncompressed)
            .encode(&raw, &test_profile(), &mut out)
            .unwrap();
        out
    }

    /// A ProRAW file can be the still of a Live Photo.
    #[test]
    fn the_live_photo_identifier_is_read_from_the_maker_note() {
        use rawshift_image_core::ExtractMetadata;

        // Made up. The note is Apple's, with this one entry.
        let identifier = "01234567-89AB-4CDE-8F01-23456789ABCD";
        let note = [
            b"Apple iOS\0\0\x01MM\0\x01\0\x11\0\x02\0\0\0\x25\0\0\0\x20\0\0\0\0",
            identifier.as_bytes(),
            b"\0",
        ]
        .concat();
        let with_note = |note: Vec<u8>| {
            let mut exif = gamut_dng::Exif::new(gamut_ifd::ByteOrder::LittleEndian);
            exif.set_tag(gamut_dng::ExifTag::MakerNote, Value::Undefined(note));
            let raw = gamut_dng::RawImage::new_cfa(
                gamut_dng::Dimensions::new(8, 6).unwrap(),
                16,
                (2, 2),
                vec![0, 1, 1, 2],
                vec![1000; 48],
            )
            .unwrap();
            let mut out = Vec::new();
            DngEncoder::new()
                .with_dng_metadata(gamut_dng::DngMetadata::new().with_exif(exif))
                .encode(&raw, &test_profile(), &mut out)
                .unwrap();
            let dng = DngFile::parse(Cursor::new(out)).unwrap();
            ExtractMetadata::extract_metadata(&dng).content_identifier
        };
        assert_eq!(with_note(note.clone()).as_deref(), Some(identifier));
        assert_eq!(with_note(note[..40].to_vec()), None);
    }

    #[test]
    fn test_cfa_dng_parse_metadata() {
        let width = 8u32;
        let height = 6u32;
        let pixel_data = vec![1000u16; (width * height) as usize];
        let dng_bytes = build_cfa_dng(width, height, &pixel_data);

        let dng = DngFile::parse(Cursor::new(dng_bytes)).unwrap();
        let meta = dng.metadata().unwrap();

        assert_eq!(meta.sensor_size.width(), width);
        assert_eq!(meta.sensor_size.height(), height);
        assert_eq!(meta.compression, 1);
        assert_eq!(meta.photometric_interpretation, 32803);
        assert!(!meta.is_linear_raw);
        assert_eq!(meta.bit_depth, 16);
        assert_eq!(meta.samples_per_pixel, 1);
        assert_eq!(meta.cfa_pattern, Some(CfaPattern::Rggb));
        assert_eq!(meta.unique_camera_model, "TestCam StripTest");
        assert_eq!(meta.black_levels, vec![128]);
        assert_eq!(meta.white_levels, vec![65535]);
        assert_eq!(meta.calibration_illuminant_1, Some(21)); // D65
        assert_eq!(meta.as_shot_neutral, Some([0.5, 1.0, 0.6]));
    }

    /// Appends the noise model and tone curve gamut-dng's encoder does not
    /// write, by editing IFD 0 of an encoded DNG.
    #[test]
    fn test_typed_noise_profile_and_tone_curve_are_surfaced() {
        let dng_bytes = build_cfa_dng(8, 6, &[1000u16; 48]);
        let mut rewrite = gamut_dng::DngRewrite::open(&dng_bytes).unwrap();
        let ifd0 = &mut rewrite.file_mut().ifds[0];
        ifd0.set(tags::NOISE_PROFILE, Value::Double(vec![2e-5, 4.5e-7]));
        ifd0.set(
            tags::PROFILE_TONE_CURVE,
            Value::Float(vec![0.0, 0.0, 0.5, 0.6, 1.0, 1.0]),
        );
        let dng_bytes = rewrite.write().unwrap().bytes;

        let dng = DngFile::parse(Cursor::new(dng_bytes)).unwrap();
        let meta = dng.metadata().unwrap();
        assert_eq!(meta.noise_profile, Some(vec![2e-5, 4.5e-7]));
        assert_eq!(
            meta.profile_tone_curve,
            Some(vec![0.0, 0.0, 0.5, 0.6, 1.0, 1.0])
        );
    }

    /// A monochrome camera writes no colour calibration; the file still opens.
    #[test]
    fn test_dng_without_colour_calibration_opens() {
        use gamut_dng::tags as dng_tags;

        let pixel_data = [1000u16; 48];
        let dng_bytes = build_cfa_dng(8, 6, &pixel_data);
        let mut rewrite = gamut_dng::DngRewrite::open(&dng_bytes).unwrap();
        let ifd0 = &mut rewrite.file_mut().ifds[0];
        for tag in [
            dng_tags::COLOR_MATRIX1,
            dng_tags::CALIBRATION_ILLUMINANT1,
            dng_tags::AS_SHOT_NEUTRAL,
        ] {
            assert!(ifd0.remove(tag).is_some(), "tag {tag} was present");
        }
        let dng_bytes = rewrite.write().unwrap().bytes;

        let mut dng = DngFile::parse(Cursor::new(dng_bytes)).unwrap();
        let meta = dng.metadata().unwrap();
        assert_eq!(meta.color_matrix1, None);
        assert_eq!(meta.color_matrix2, None);
        assert_eq!(meta.calibration_illuminant_1, None);
        assert_eq!(meta.calibration_illuminant_2, None);
        assert_eq!(meta.as_shot_neutral, None);
        assert_eq!(meta.analog_balance, None);
        // Read from the tag itself when there is no profile to carry it.
        assert_eq!(meta.unique_camera_model, "TestCam StripTest");
        assert_eq!(dng.decode_raw().unwrap().data, pixel_data);
    }

    /// A 32x24 CFA raw, stored in 16x16 tiles, behind an RGB preview in
    /// IFD 0.
    fn build_dng_with_preview() -> Vec<u8> {
        let raw = gamut_dng::RawImage::new_cfa(
            Dimensions::new(32, 24).unwrap(),
            16,
            (2, 2),
            vec![0, 1, 1, 2],
            (0..32 * 24).collect(),
        )
        .unwrap();
        let mut out = Vec::new();
        DngEncoder::new()
            .with_compression(DngCompression::Uncompressed)
            .with_tiling(16, 16)
            .with_preview(gamut_dng::DngPreview::Uncompressed {
                max_dimension: None,
            })
            .encode(&raw, &test_profile(), &mut out)
            .unwrap();
        out
    }

    /// Opens an encoded DNG after editing its directories.
    fn open_edited(data: &[u8], edit: impl FnOnce(&mut Ifd)) -> DngContainer<Cursor<Vec<u8>>> {
        let mut rewrite = gamut_dng::DngRewrite::open(data).unwrap();
        edit(&mut rewrite.file_mut().ifds[0]);
        DngContainer::open(Cursor::new(rewrite.write().unwrap().bytes)).unwrap()
    }

    #[test]
    fn container_reports_every_image_without_decoding() {
        let container = DngContainer::open(Cursor::new(build_dng_with_preview())).unwrap();
        let [preview, raw] = container.images() else {
            panic!("a preview and a raw image, got {:?}", container.images());
        };
        assert_eq!(preview.samples_per_pixel, 3);
        assert_eq!(preview.new_subfile_type, 1);
        assert_eq!(preview.photometric_interpretation, Some(2));
        assert_eq!(preview.chunks, DngChunks::Strips { count: 1 });

        assert_eq!(raw.dimensions, Dimensions::new(32, 24).unwrap());
        assert_eq!(raw.samples_per_pixel, 1);
        assert_eq!(raw.bits_per_sample, 16);
        assert_eq!(raw.compression, 1);
        assert_eq!(raw.new_subfile_type, 0);
        assert_eq!(raw.photometric_interpretation, Some(32803));
        assert_eq!(
            raw.chunks,
            DngChunks::Tiles {
                count: 4,
                width: 16,
                height: 16
            }
        );
        assert!(raw.is_decodable());
    }

    /// The budget is only as good as the walk behind it: it must find every
    /// image gamut-dng keeps, however the directories nest.
    #[test]
    fn container_lists_exactly_the_images_the_decoder_keeps() {
        let container = open_edited(&build_dng_with_preview(), |ifd0| {
            let raw = ifd0.sub_ifds()[0].ifds[0].clone();
            let mut mask = raw.clone();
            mask.set(tags::NEW_SUBFILE_TYPE, Value::Long(vec![4]));
            let mut parent = mask.clone();
            parent.set_sub_ifd(tags::SUB_IFDS, vec![mask.clone(), mask.clone()]);
            ifd0.set_sub_ifd(tags::SUB_IFDS, vec![raw, parent, mask]);
        });
        assert_eq!(container.images().len(), 6);
        let listed: Vec<Dimensions> = container.images().iter().map(|i| i.dimensions).collect();

        let dng = container.decode(DecodeLimits::new()).unwrap();
        let mut kept = vec![dng.decoded.raw.dimensions()];
        kept.extend(dng.decoded.sub_images.iter().map(|sub| sub.dimensions));
        // The decoder keeps the raw image apart; IFD 0's preview comes first.
        kept.swap(0, 1);
        assert_eq!(listed, kept);
    }

    #[test]
    fn container_refuses_a_tiff_that_is_not_a_dng() {
        let mut rewrite = gamut_dng::DngRewrite::open(&build_cfa_dng(8, 6, &[0; 48])).unwrap();
        rewrite.file_mut().ifds[0].remove(tags::DNG_VERSION);
        let file = rewrite.file().clone();
        let bytes = gamut_ifd::write(&file).unwrap();
        assert!(matches!(
            DngContainer::open(Cursor::new(bytes)),
            Err(RawError::Parse(ParseError::MissingTag(tags::DNG_VERSION)))
        ));
    }

    #[test]
    fn budget_covers_the_sum_of_the_images() {
        let data = build_dng_with_preview();
        let open = || DngContainer::open(Cursor::new(data.clone())).unwrap();
        let container = open();
        let largest = container.images().iter().map(DngImageLayout::pixels).max();
        let pixels: u64 = container.images().iter().map(DngImageLayout::pixels).sum();
        let bytes: u64 = container
            .images()
            .iter()
            .map(DngImageLayout::decoded_bytes)
            .sum();
        assert!(largest.unwrap() < pixels);

        let limits = DecodeLimits::new();
        let refused = |limits| match open().decode(limits) {
            Err(RawError::LimitExceeded { reason, .. }) => reason,
            other => panic!("expected LimitExceeded, got {:?}", other.map(|_| ())),
        };
        let reason = refused(limits.with_max_pixels(pixels - 1));
        assert!(reason.contains("together"), "{reason}");
        let reason = refused(limits.with_max_image_bytes(bytes as usize - 1));
        assert!(reason.contains("bytes together"), "{reason}");
        let reason = refused(limits.with_max_width(31));
        assert!(reason.contains("32x24"), "{reason}");

        let exact = limits
            .with_max_pixels(pixels)
            .with_max_image_bytes(bytes as usize);
        let mut dng = open().decode(exact).expect("the exact budget is enough");
        assert_eq!(
            dng.decode_raw().unwrap().data,
            (0..32 * 24).collect::<Vec<u16>>()
        );
    }

    /// A preview stored as baseline JPEG is decoded, so it takes its share of
    /// the budget. The same coding in a raw image has no decoder and takes none.
    #[test]
    fn budget_covers_a_jpeg_preview() {
        let raw = gamut_dng::RawImage::new_cfa(
            Dimensions::new(32, 24).unwrap(),
            16,
            (2, 2),
            vec![0, 1, 1, 2],
            vec![0; 32 * 24],
        )
        .unwrap();
        let mut data = Vec::new();
        DngEncoder::new()
            .with_preview(gamut_dng::DngPreview::Jpeg {
                quality: 90,
                max_dimension: None,
            })
            .encode(&raw, &test_profile(), &mut data)
            .unwrap();

        let container = DngContainer::open(Cursor::new(data.clone())).unwrap();
        let [preview, raw] = container.images() else {
            panic!("a preview and a raw image, got {:?}", container.images());
        };
        assert_eq!(preview.compression, 7);
        assert!(preview.is_decodable());
        let bytes = (preview.decoded_bytes() + raw.decoded_bytes()) as usize;

        let limits = DecodeLimits::new().with_max_image_bytes(bytes);
        let dng = container.decode(limits).unwrap();
        assert_eq!(dng.decoded.sub_images.len(), 1);
        let refused = DngContainer::open(Cursor::new(data.clone()))
            .unwrap()
            .decode(limits.with_max_image_bytes(bytes - 1));
        assert!(matches!(refused, Err(RawError::LimitExceeded { .. })));

        let as_raw = open_edited(&data, |ifd0| {
            ifd0.set(tags::PHOTOMETRIC_INTERPRETATION, Value::Short(vec![34892]));
        });
        assert!(!as_raw.images()[0].is_decodable());
    }

    /// gamut refuses a raw tile past the limits itself; that refusal keeps its
    /// meaning.
    #[test]
    fn tile_past_the_budget_is_a_limit_refusal() {
        let raw = gamut_dng::RawImage::new_cfa(
            Dimensions::new(4, 4).unwrap(),
            16,
            (2, 2),
            vec![0, 1, 1, 2],
            vec![0; 16],
        )
        .unwrap();
        let mut data = Vec::new();
        DngEncoder::new()
            .with_compression(DngCompression::Uncompressed)
            .with_tiling(64, 64)
            .encode(&raw, &test_profile(), &mut data)
            .unwrap();
        for limits in [
            DecodeLimits::new().with_max_width(32),
            DecodeLimits::new().with_max_image_bytes(1000),
        ] {
            let error = DngContainer::open(Cursor::new(data.clone()))
                .unwrap()
                .decode(limits)
                .err()
                .unwrap();
            assert!(matches!(error, RawError::LimitExceeded { .. }), "{error}");
        }
    }

    #[test]
    fn only_a_clear_dct_frame_header_is_dct() {
        let segment = |marker: u8, body: &[u8]| {
            let length = (body.len() as u16 + 2).to_be_bytes();
            [&[0xFF, marker], &length[..], body].concat()
        };
        let jpeg = |segments: &[Vec<u8>]| [&[0xFF, 0xD8], &segments.concat()[..]].concat();
        let (app1, table) = (segment(0xE1, b"Exif\0\0"), segment(0xC4, &[0; 17]));
        let frame = |marker| segment(marker, &[8, 0, 1, 0, 1, 1, 1, 0x11, 0]);

        for process in [0xC0, 0xC1, 0xC2, 0xC9, 0xCF] {
            let data = jpeg(&[app1.clone(), table.clone(), frame(process)]);
            assert!(is_dct_jpeg(&data), "SOF marker {process:#X}");
            assert!(!is_dct_jpeg(&data[1..]), "no SOI");
        }
        // The first frame header decides, and anything unclear stays in the
        // budget.
        assert!(!is_dct_jpeg(&jpeg(&[frame(0xC3), frame(0xC0)])));
        assert!(!is_dct_jpeg(&jpeg(&[vec![0], frame(0xC0)])));
        assert!(!is_dct_jpeg(&jpeg(std::slice::from_ref(&app1))));
        assert!(!is_dct_jpeg(&jpeg(&[vec![0xFF, 0xE1, 0xFF, 0xFF]])));
        assert!(!is_dct_jpeg(&[]));
        let mut long = vec![app1; MAX_JPEG_SEGMENTS];
        long.push(frame(0xC0));
        assert!(!is_dct_jpeg(&jpeg(&long)));
        assert!(is_dct_jpeg(&jpeg(&long[1..])));
    }

    #[test]
    fn unsupported_compression_is_not_reported_as_corruption() {
        // With no preview, IFD 0 is the raw image.
        let raw = gamut_dng::RawImage::new_cfa(
            Dimensions::new(8, 6).unwrap(),
            16,
            (2, 2),
            vec![0, 1, 1, 2],
            vec![0; 48],
        )
        .unwrap();
        let mut data = Vec::new();
        DngEncoder::new()
            .with_preview(gamut_dng::DngPreview::None)
            .encode(&raw, &test_profile(), &mut data)
            .unwrap();
        // LZW, which is TIFF's alone, and a code neither defines.
        for compression in [5, 9] {
            let container = open_edited(&data, |ifd0| {
                ifd0.set(tags::COMPRESSION, Value::Short(vec![compression]));
            });
            assert!(!container.images()[0].is_decodable());
            let error = container.decode(DecodeLimits::new()).err().unwrap();
            assert!(matches!(error, RawError::Unsupported(_)), "{error}");
            assert!(error.is_unsupported());
        }

        let corrupt = open_edited(&data, |ifd0| {
            ifd0.set(tags::IMAGE_LENGTH, Value::Long(vec![600]));
        });
        let error = corrupt.decode(DecodeLimits::new()).err().unwrap();
        assert!(!error.is_unsupported(), "{error}");
        assert!(matches!(error, RawError::Gamut { .. }), "{error}");
    }

    /// The RGB output is sized by the active area, so an area past the sensor
    /// must not size it.
    #[test]
    fn active_area_past_the_sensor_does_not_size_the_output() {
        let samples: Vec<u16> = (0..4 * 4 * 3).collect();
        let raw =
            gamut_dng::RawImage::new_linear_raw(Dimensions::new(4, 4).unwrap(), 16, 3, samples)
                .unwrap()
                .with_active_area([1, 0, 60_000, 60_000]);
        let mut data = Vec::new();
        DngEncoder::new()
            .encode(&raw, &test_profile(), &mut data)
            .unwrap();
        let mut dng = DngFile::parse(Cursor::new(data)).unwrap();
        let rgb = dng.decode_linear_raw().unwrap();
        assert_eq!((rgb.width(), rgb.height()), (4, 3));
        assert_eq!(rgb.data(), (12..48).collect::<Vec<u16>>());
    }

    #[test]
    fn test_cfa_dng_decode_raw_round_trips_pixels() {
        let width = 8u32;
        let height = 6u32;
        // Fill with a known pattern: pixel value = row * width + col + 100
        let mut pixel_data = vec![0u16; (width * height) as usize];
        for y in 0..height as usize {
            for x in 0..width as usize {
                pixel_data[y * width as usize + x] = (y * width as usize + x + 100) as u16;
            }
        }
        let dng_bytes = build_cfa_dng(width, height, &pixel_data);

        let mut dng = DngFile::parse(Cursor::new(dng_bytes)).unwrap();
        let raw_image = dng.decode_raw().unwrap();

        assert_eq!(raw_image.size().width(), width);
        assert_eq!(raw_image.size().height(), height);
        assert_eq!(raw_image.data, pixel_data);
        // The uniform black level replicates across the 4 CFA slots.
        assert_eq!(raw_image.black_levels(), &[128, 128, 128, 128]);
        assert_eq!(raw_image.white_level(), 65535);
    }

    #[test]
    fn test_linear_raw_dng_round_trips_rgb() {
        let width = 4u32;
        let height = 4u32;
        let pixel_data: Vec<u16> = (0..(width * height * 3) as u16)
            .map(|i| i * 7 + 500)
            .collect();
        let raw = gamut_dng::RawImage::new_linear_raw(
            gamut_dng::Dimensions::new(width, height).unwrap(),
            16,
            3,
            pixel_data.clone(),
        )
        .unwrap();
        let mut dng_bytes = Vec::new();
        DngEncoder::new()
            .encode(&raw, &test_profile(), &mut dng_bytes)
            .unwrap();

        let mut dng = DngFile::parse(Cursor::new(dng_bytes)).unwrap();
        let meta = dng.metadata().unwrap();
        assert!(meta.is_linear_raw);
        assert_eq!(meta.samples_per_pixel, 3);
        assert_eq!(meta.photometric_interpretation, 34892);

        let rgb = dng.decode_linear_raw().unwrap();
        assert_eq!(rgb.width(), width);
        assert_eq!(rgb.height(), height);
        assert_eq!(rgb.data(), pixel_data.as_slice());
    }

    #[test]
    fn test_black_levels_array_policies() {
        // Full 2x2 single-plane pattern: cell-for-cell.
        let l = RawLevels::new(1, (2, 2), vec![1.0, 2.0, 3.0, 4.4], vec![4095.0]).unwrap();
        assert_eq!(black_levels_array(&l), [1, 2, 3, 4]);
        // Uniform (1x1): replicated across the 4 slots.
        let l = RawLevels::uniform(1, 64.0, 4095.0).unwrap();
        assert_eq!(black_levels_array(&l), [64, 64, 64, 64]);
        // 3-plane linear: cycles through the plane values.
        let l = RawLevels::new(3, (1, 1), vec![10.0, 20.0, 30.0], vec![65535.0; 3]).unwrap();
        assert_eq!(black_levels_array(&l), [10, 20, 30, 10]);
        assert_eq!(white_level_u16(&l), 65535);
    }

    #[test]
    fn test_geometry_bridges() {
        // ActiveArea is [top, left, bottom, right].
        let sensor = Dimensions::new(300, 150).unwrap();
        let r = active_area_rect([10, 20, 110, 220], sensor).unwrap();
        assert_eq!((r.origin.x, r.origin.y), (20, 10));
        assert_eq!((r.size.width(), r.size.height()), (200, 100));

        // An area past the sensor is cut to it.
        let r = active_area_rect([10, 20, u32::MAX, u32::MAX], sensor).unwrap();
        assert_eq!((r.origin.x, r.origin.y), (20, 10));
        assert_eq!((r.size.width(), r.size.height()), (280, 140));
        assert_eq!(active_area_rect([200, 0, 400, 300], sensor), None);

        let r = default_crop_rect(([4, 8], [100, 50])).unwrap();
        assert_eq!((r.origin.x, r.origin.y), (4, 8));
        assert_eq!((r.size.width(), r.size.height()), (100, 50));

        // Empty rectangles map to nothing rather than to a zero-sized crop.
        assert_eq!(active_area_rect([10, 20, 10, 220], sensor), None);
        assert_eq!(default_crop_rect(([4, 8], [0, 50])), None);
    }

    #[test]
    fn test_apply_linearization_clamps_index() {
        let table = vec![0u16, 10, 20, 30];
        let mut samples = vec![0u16, 2, 3, 100];
        apply_linearization(&mut samples, &table);
        assert_eq!(samples, vec![0, 20, 30, 30]);
    }

    #[test]
    fn test_dng_parse_iphone() {
        let Some(reader) = open_fixture("Apple/iPhone_12_Pro/iPhone_12_Pro.DNG") else {
            return;
        };

        let dng = DngFile::parse(reader).unwrap();

        let metadata = dng.metadata().unwrap();

        // Validate Apple camera
        assert!(
            metadata.make.to_uppercase().contains("APPLE"),
            "Make should be Apple"
        );
        assert!(
            metadata.model.contains("iPhone"),
            "Model should contain iPhone"
        );

        assert_eq!(metadata.dng_version[..2], [1, 4]);

        // Validate dimensions (from exiftool: 4032x3024)
        assert_eq!(metadata.sensor_size.width(), 4032);
        assert_eq!(metadata.sensor_size.height(), 3024);

        // Lossless JPEG
        assert_eq!(metadata.compression, 7);

        // Validate LinearRaw
        assert!(metadata.is_linear_raw, "Should be LinearRaw");
        assert_eq!(
            metadata.samples_per_pixel, 3,
            "Should have 3 samples per pixel"
        );

        // The stored codes are 12-bit; the LinearizationTable widens them.
        assert_eq!(metadata.bit_depth, 12);
    }

    #[test]
    fn test_dng_decode_iphone() {
        let Some(reader) = open_fixture("Apple/iPhone_12_Pro/iPhone_12_Pro.DNG") else {
            return;
        };

        let mut dng = DngFile::parse(reader).unwrap();

        // Decode as LinearRaw
        let rgb_image = dng.decode_linear_raw().unwrap();

        // Validate dimensions
        assert_eq!(rgb_image.width(), 4032);
        assert_eq!(rgb_image.height(), 3024);

        // Validate data size (width * height * 3 channels)
        let expected_size = 4032 * 3024 * 3;
        assert_eq!(rgb_image.data().len(), expected_size);

        // Check that we got some non-zero pixel data
        let non_zero_count = rgb_image.data().iter().filter(|&&v| v > 0).count();
        assert!(non_zero_count > 0, "Should have non-zero pixel values");
    }
}
