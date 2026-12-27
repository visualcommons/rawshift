//! Loading a source file: detection, decoding, and RAW development.
//!
//! Pure compute and file IO, with no `iced` types anywhere, so the headless
//! runner and the unit tests drive exactly the same code the window does.
//!
//! An error is a displayable string rather than a typed one: the gallery's job is
//! to show the failure next to the successes, not to react to its variant.

use std::path::{Path, PathBuf};

use rawshift_image::core::RgbImage;
use rawshift_image::core::metadata::ImageMetadata;
use rawshift_image::formats::{
    StandardFormat, decode_standard_image, detect_standard_format, read_standard_image_metadata,
};

/// How a source file was decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    /// A standard delivery format, through `decode_standard_image`.
    Standard(StandardFormat),
    /// A camera RAW file, developed through `RawFile::process`.
    Raw,
}

impl SourceKind {
    pub fn label(self) -> String {
        match self {
            SourceKind::Standard(f) => f.name().to_owned(),
            SourceKind::Raw => "RAW".to_owned(),
        }
    }
}

/// A decoded source image and everything the UI needs to describe it.
#[derive(Debug, Clone)]
pub struct Source {
    pub path: PathBuf,
    pub kind: SourceKind,
    pub image: RgbImage,
    pub metadata: ImageMetadata,
    /// Bytes on disk.
    pub file_bytes: u64,
}

impl Source {
    /// The file's stem, for labelling a row.
    pub fn name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }
}

/// Controls for the RAW development pipeline, used only for RAW sources.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RawSettings {
    pub gamma: f32,
}

impl Default for RawSettings {
    fn default() -> Self {
        // 2.2 matches `ProcessingOptions`' own sRGB default.
        Self { gamma: 2.2 }
    }
}

/// Decode one source file.
///
/// RAW is tried first and deliberately so: DNG, ARW, NEF, and CR2 are all
/// TIFF-based, so `detect_standard_format` reports them as
/// [`StandardFormat::Tiff`] and the standard decoder would return the embedded
/// preview or fail, rather than developing the sensor data.
pub fn load_source(path: &Path, raw: RawSettings) -> Result<Source, String> {
    let file_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    if let Some(source) = try_load_raw(path, raw, file_bytes) {
        return source;
    }

    let bytes = std::fs::read(path).map_err(|e| format!("read failed: {e}"))?;
    let format = detect_standard_format(&bytes)
        .ok_or_else(|| "unrecognised image format (no magic-byte match)".to_owned())?;
    let image = decode_standard_image(&bytes, format)
        .map_err(|e| format!("{format} decode failed: {e}"))?;
    let metadata = read_standard_image_metadata(&bytes, format);
    Ok(Source {
        path: path.to_path_buf(),
        kind: SourceKind::Standard(format),
        image,
        metadata,
        file_bytes,
    })
}

/// Attempt a RAW decode.
///
/// `None` means "not a RAW file, try the standard path"; `Some(Err(..))` means
/// it *was* RAW and parsing or developing it failed, which must surface rather
/// than be retried as a standard image.
fn try_load_raw(path: &Path, raw: RawSettings, file_bytes: u64) -> Option<Result<Source, String>> {
    use rawshift_image::formats::RawFile;
    use rawshift_image::processing::ProcessingOptions;

    let file = std::fs::File::open(path).ok()?;
    let mut raw_file = match RawFile::open(std::io::BufReader::new(file)) {
        Ok(raw_file) => raw_file,
        Err(e) if is_raw(path) => return Some(Err(format!("RAW parsing failed: {e}"))),
        Err(_) => return None,
    };

    let options = ProcessingOptions::new().gamma(raw.gamma);
    let metadata = raw_file.metadata();
    Some(
        raw_file
            .process(&options)
            .map(|image| Source {
                path: path.to_path_buf(),
                kind: SourceKind::Raw,
                image,
                metadata,
                file_bytes,
            })
            .map_err(|e| format!("RAW development failed: {e}")),
    )
}

/// Whether rawshift detects the file as some RAW family, even one it then fails
/// to parse.
///
/// `RawFile::open` does not say which of the two steps failed. `open_as` does
/// for a file of any family but the one it is given: it reports a mismatch
/// before parsing. A file cannot be of both families asked for here, so a
/// detected one mismatches at least once, and an undetected one never does.
fn is_raw(path: &Path) -> bool {
    use rawshift_image::error::RawError;
    use rawshift_image::formats::{RawFile, RawFormat};

    [RawFormat::Dng, RawFormat::Arw].into_iter().any(|family| {
        std::fs::File::open(path).is_ok_and(|file| {
            matches!(
                RawFile::open_as(std::io::BufReader::new(file), family),
                Err(RawError::FormatMismatch { .. })
            )
        })
    })
}

/// A directory of input files for one test, removed when dropped.
#[cfg(test)]
pub struct TestDir(PathBuf);

#[cfg(test)]
impl TestDir {
    /// `name` must be unique among the tests of this process.
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "rawshift-gallery-test-{}-{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp directory is writable");
        Self(dir)
    }

    pub fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().expect("inside the directory"))
            .expect("temp directory is writable");
        std::fs::write(&path, bytes).expect("temp directory is writable");
        path
    }

    /// Writes a 4x4 grey PNG.
    pub fn write_png(&self, name: &str) -> PathBuf {
        self.write(name, &encoded_grey(&gamut_png::PngEncoder::new()))
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A 4x4 grey image, encoded. rawshift only decodes, so gamut writes the inputs.
#[cfg(test)]
fn encoded_grey(encoder: &impl gamut_core::EncodeImage<gamut_core::Rgb8>) -> Vec<u8> {
    let size = gamut_core::Dimensions::new(4, 4).expect("not empty");
    let image = gamut_core::ImageRef::new(&[0x80; 4 * 4 * 3], size).expect("valid buffer");
    encoder.encode_to_vec(image).expect("a grey image encodes")
}

/// A 4x4 grey DNG of already demosaiced samples.
#[cfg(test)]
fn grey_dng() -> Vec<u8> {
    use gamut_dng::{CalibrationIlluminant, CameraProfile, Dimensions, DngEncoder, RawImage};

    let size = Dimensions::new(4, 4).expect("not empty");
    let raw = RawImage::new_linear_raw(size, 16, 3, vec![0x8080; 4 * 4 * 3]).expect("valid buffer");
    let identity = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    let profile = CameraProfile::new("Test", identity, CalibrationIlluminant::D65, [1.0; 3])
        .expect("valid profile");
    let mut data = Vec::new();
    DngEncoder::new()
        .encode(&raw, &profile, &mut data)
        .expect("a grey image encodes");
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_standard_file_loads_from_disk() {
        let dir = TestDir::new("standard");
        let path = dir.write_png("grey.png");
        let source = load_source(&path, RawSettings::default()).expect("a PNG loads");
        assert_eq!(source.kind, SourceKind::Standard(StandardFormat::Png));
        assert_eq!((source.image.width(), source.image.height()), (4, 4));
        assert!(source.image.data().iter().all(|&v| v == 0x8080));
        assert_eq!(source.path, path);
        assert_eq!(
            source.file_bytes,
            std::fs::metadata(&path).expect("exists").len()
        );
    }

    #[test]
    fn unrecognised_and_missing_files_are_errors() {
        let dir = TestDir::new("unrecognised");
        let path = dir.write("notes.txt", b"definitely not an image, but long enough");
        let err = load_source(&path, RawSettings::default()).expect_err("text is no image");
        assert!(err.contains("unrecognised image format"), "got: {err}");

        let missing = path.with_file_name("missing.png");
        let err = load_source(&missing, RawSettings::default()).expect_err("no such file");
        assert!(err.contains("read failed"), "got: {err}");
    }

    /// A DNG is a TIFF as far as `detect_standard_format` can tell, so only
    /// trying RAW first develops it.
    #[test]
    fn a_dng_is_developed_rather_than_read_as_tiff() {
        let dir = TestDir::new("dng");
        let bytes = grey_dng();
        assert_eq!(detect_standard_format(&bytes), Some(StandardFormat::Tiff));
        let path = dir.write("grey.dng", &bytes);
        let source = load_source(&path, RawSettings::default()).expect("a DNG loads");
        assert_eq!(source.kind, SourceKind::Raw);
        assert_eq!((source.image.width(), source.image.height()), (4, 4));
    }

    /// A one-pixel grey TIFF whose first directory also holds `extra`, a tag that
    /// makes rawshift detect it as RAW, but none of the data that RAW needs.
    fn tiff_with(extra: [u8; 12], tail: &[u8]) -> Vec<u8> {
        fn short(tag: u16, value: u16) -> [u8; 12] {
            let mut entry = [0; 12];
            entry[..2].copy_from_slice(&tag.to_le_bytes());
            entry[2..4].copy_from_slice(&3u16.to_le_bytes());
            entry[4..8].copy_from_slice(&1u32.to_le_bytes());
            entry[8..10].copy_from_slice(&value.to_le_bytes());
            entry
        }
        // One grey pixel at offset 8, `tail` at 12, and the directory after it.
        let directory = 12 + tail.len() as u32;
        let mut entries = [
            short(256, 1),
            short(257, 1),
            short(258, 8),
            short(259, 1),
            short(262, 1),
            short(273, 8),
            short(277, 1),
            short(278, 1),
            short(279, 1),
            extra,
        ];
        entries.sort_by_key(|entry| u16::from_le_bytes([entry[0], entry[1]]));

        let mut bytes = b"II\x2a\x00".to_vec();
        bytes.extend(directory.to_le_bytes());
        bytes.extend([0x80, 0, 0, 0]);
        bytes.extend(tail);
        bytes.extend((entries.len() as u16).to_le_bytes());
        bytes.extend(entries.concat());
        bytes.extend([0; 4]);
        bytes
    }

    /// Both files are intact TIFFs, so falling back would show them as a success.
    #[test]
    fn a_raw_file_that_fails_to_parse_is_not_shown_as_tiff() {
        let dir = TestDir::new("broken-raw");
        // DNGVersion 1.4.0.0, stored inline.
        let dng = tiff_with([0x12, 0xC6, 1, 0, 4, 0, 0, 0, 1, 4, 0, 0], &[]);
        // Make "SONY", stored at offset 12.
        let arw = tiff_with([0x0F, 0x01, 2, 0, 5, 0, 0, 0, 12, 0, 0, 0], b"SONY\0\0");
        for (name, bytes) in [("broken.dng", dng), ("broken.arw", arw)] {
            assert_eq!(detect_standard_format(&bytes), Some(StandardFormat::Tiff));
            decode_standard_image(&bytes, StandardFormat::Tiff).expect("an intact TIFF");
            let path = dir.write(name, &bytes);
            let err = load_source(&path, RawSettings::default()).expect_err(name);
            assert!(err.starts_with("RAW "), "{name}: {err}");
        }
    }

    #[test]
    fn a_plain_tiff_is_not_taken_for_raw() {
        let dir = TestDir::new("tiff");
        let path = dir.write("grey.tiff", &encoded_grey(&gamut_tiff::TiffEncoder::new()));
        let source = load_source(&path, RawSettings::default()).expect("a TIFF loads");
        assert_eq!(source.kind, SourceKind::Standard(StandardFormat::Tiff));
    }
}
