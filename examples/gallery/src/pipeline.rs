//! The decode → encode → temp file → decode → compare round trip.
//!
//! Pure compute and file IO, with no `iced` types anywhere, so the headless
//! runner and the unit tests drive exactly the same code the window does.
//!
//! Every stage returns a `Result` whose error is a displayable string rather
//! than a typed error: the gallery's job is to *render* the failure next to
//! the successes, not to react to its variant. A missing hardware decoder, a
//! truncated file, and an encoder that refuses a bit depth all reach the grid
//! the same way.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use rawshift_image::core::RgbImage;
use rawshift_image::core::metadata::ImageMetadata;
use rawshift_image::formats::export::OutputFormat;
use rawshift_image::formats::{
    StandardFormat, decode_standard_image, detect_standard_format, encode_rgb_image_to_vec,
    read_standard_image_metadata,
};

use crate::settings::FormatConfig;
#[cfg(test)]
use rawshift_image::formats::export::EncodeOptions;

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
    /// Bytes on disk, for the compression ratios in the results grid.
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

/// How a round-tripped image compares to its source.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Comparison {
    /// Peak signal-to-noise ratio in dB over all three channels, or `None`
    /// when the images are identical (PSNR is infinite there, and printing
    /// `inf` reads as a bug rather than as success).
    pub psnr_db: Option<f64>,
    /// The largest absolute per-channel difference, in 16-bit sample units.
    pub max_delta: u16,
    /// Whether every sample matched exactly.
    pub bit_exact: bool,
}

/// The result of encoding and re-decoding one source through one format.
#[derive(Debug, Clone)]
pub struct VariantOk {
    pub encoded_bytes: usize,
    pub temp_path: PathBuf,
    pub encode_ms: f64,
    pub decode_ms: f64,
    pub image: RgbImage,
    /// `None` when the re-decoded image has different dimensions from the
    /// source, which makes a per-sample comparison meaningless.
    pub comparison: Option<Comparison>,
    /// Set when the round trip claimed to be lossless but was not — the one
    /// outcome that is a real defect rather than expected loss.
    pub lossless_violated: bool,
}

/// One cell of the results grid.
#[derive(Debug, Clone)]
pub struct Variant {
    pub format: OutputFormat,
    /// The settings actually used, for the cell caption.
    pub summary: String,
    pub lossless: bool,
    pub outcome: Result<VariantOk, String>,
}

/// The directory this process writes its intermediate files to.
///
/// `std::env::temp_dir()` rather than a hardcoded `/tmp`: on macOS it is a
/// per-user directory and on Windows there is no `/tmp` at all. The PID keeps
/// concurrent runs from overwriting each other.
pub fn scratch_dir() -> PathBuf {
    std::env::temp_dir().join(format!("rawshift-gallery-{}", std::process::id()))
}

/// Encode one source through one format, write it out, and decode it back.
///
/// The intermediate really does go through the filesystem rather than staying
/// in a buffer: reading it back is what exercises the decoder's own sniffing
/// and container parsing on bytes it did not produce in-process.
pub fn round_trip(source: &Source, config: &FormatConfig) -> Variant {
    let format = config.format();
    let variant = Variant {
        format,
        summary: config.summary(),
        lossless: config.is_lossless(),
        outcome: Err(String::new()),
    };
    Variant {
        outcome: run_round_trip(source, config),
        ..variant
    }
}

fn run_round_trip(source: &Source, config: &FormatConfig) -> Result<VariantOk, String> {
    let format = config.format();
    let options = config.to_encode_options();

    let started = Instant::now();
    let encoded = encode_rgb_image_to_vec(&source.image, &source.metadata, &options)
        .map_err(|e| format!("encode failed: {e}"))?;
    let encode_ms = started.elapsed().as_secs_f64() * 1000.0;

    let dir = scratch_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let stem = source
        .path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".to_owned());
    // Two sources can share a stem, so a number keeps each file its own.
    static NEXT_FILE: AtomicU64 = AtomicU64::new(1);
    let number = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    let temp_path = dir.join(format!("{stem}-{number}.{}", format.extension()));
    std::fs::write(&temp_path, &encoded)
        .map_err(|e| format!("cannot write {}: {e}", temp_path.display()))?;

    let read_back = std::fs::read(&temp_path)
        .map_err(|e| format!("cannot read back {}: {e}", temp_path.display()))?;

    let started = Instant::now();
    let image = decode_encoded(&read_back, format)?;
    let decode_ms = started.elapsed().as_secs_f64() * 1000.0;

    let (comparison, lossless_violated) = judge(config, &source.image, &image);

    Ok(VariantOk {
        encoded_bytes: encoded.len(),
        temp_path,
        encode_ms,
        decode_ms,
        image,
        comparison,
        lossless_violated,
    })
}

/// Decode bytes the gallery just wrote.
///
/// The format is known, but detection runs anyway and must agree: a decoder
/// that cannot recognise its own encoder's output is a defect this
/// demonstration should surface, not paper over.
fn decode_encoded(bytes: &[u8], format: OutputFormat) -> Result<RgbImage, String> {
    let standard = match format {
        OutputFormat::Png => StandardFormat::Png,
        OutputFormat::Jpeg => StandardFormat::Jpeg,
        OutputFormat::WebP => StandardFormat::WebP,
        OutputFormat::Avif => StandardFormat::Avif,
        OutputFormat::Jxl => StandardFormat::Jxl,
        OutputFormat::Tiff => StandardFormat::Tiff,
        OutputFormat::Dng => {
            return Err("DNG re-decode goes through the RAW pipeline, not implemented here".into());
        }
    };
    match detect_standard_format(bytes) {
        Some(detected) if detected == standard => {}
        Some(detected) => {
            return Err(format!(
                "sniffed as {detected} but {} was encoded",
                standard.name()
            ));
        }
        None => return Err(format!("{} output was not recognised", standard.name())),
    }
    decode_standard_image(bytes, standard).map_err(|e| format!("decode failed: {e}"))
}

/// Compare a round-tripped image against its source, and say whether it broke
/// the configuration's lossless promise.
///
/// A lossless configuration that changed a bit it codes is the one result worth
/// flagging as a defect rather than as expected loss.
fn judge(
    config: &FormatConfig,
    source: &RgbImage,
    actual: &RgbImage,
) -> (Option<Comparison>, bool) {
    let comparison = compare(source, actual);
    let lossless_violated = config.is_lossless()
        && comparison.is_some()
        && !exact_at_depth(source, actual, config.coded_bits());
    (comparison, lossless_violated)
}

/// Compare a round-tripped image against its source.
///
/// `None` when the dimensions differ, which makes a per-sample comparison
/// meaningless — better to say so than to report a delta computed over
/// mismatched pixels.
pub fn compare(source: &RgbImage, actual: &RgbImage) -> Option<Comparison> {
    if source.width() != actual.width() || source.height() != actual.height() {
        return None;
    }
    let (a, b) = (source.data(), actual.data());
    if a.len() != b.len() {
        return None;
    }

    let mut max_delta = 0u16;
    let mut sum_squared = 0f64;
    for (&x, &y) in a.iter().zip(b) {
        let delta = x.abs_diff(y);
        max_delta = max_delta.max(delta);
        sum_squared += f64::from(delta) * f64::from(delta);
    }

    let bit_exact = max_delta == 0;
    let psnr_db = (!bit_exact).then(|| {
        let mse = sum_squared / a.len() as f64;
        let peak = f64::from(u16::MAX);
        20.0 * peak.log10() - 10.0 * mse.log10()
    });

    Some(Comparison {
        psnr_db,
        max_delta,
        bit_exact,
    })
}

/// Whether two images of the same size agree in the top `bits` bits of every
/// sample, which is all an encoder working at that depth was given.
fn exact_at_depth(source: &RgbImage, actual: &RgbImage, bits: u32) -> bool {
    let dropped = u16::BITS - bits;
    source
        .data()
        .iter()
        .zip(actual.data())
        .all(|(&x, &y)| x >> dropped == y >> dropped)
}

/// Remove this process's scratch directory.
///
/// Best-effort: a leftover directory in the system temp area is not worth
/// failing a run over, and the OS reclaims it.
pub fn clean_scratch() {
    let _ = std::fs::remove_dir_all(scratch_dir());
}

/// Held by every test that writes to or clears the scratch directory, which all
/// tests of one process share.
#[cfg(test)]
pub fn lock_scratch() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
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
        self.write(name, &encoded_grey(&EncodeOptions::Png(Default::default())))
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A 4x4 grey image, encoded.
#[cfg(test)]
fn encoded_grey(options: &EncodeOptions) -> Vec<u8> {
    let image = RgbImage::new(4, 4, vec![0x8080; 4 * 4 * 3]).expect("valid buffer");
    encode_rgb_image_to_vec(&image, &ImageMetadata::default(), options)
        .expect("a grey image encodes")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32, fill: u16) -> RgbImage {
        RgbImage::new(width, height, vec![fill; (width * height * 3) as usize])
            .expect("valid buffer")
    }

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
        let bytes = encoded_grey(&EncodeOptions::Dng(Default::default()));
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
        let path = dir.write(
            "grey.tiff",
            &encoded_grey(&EncodeOptions::Tiff(Default::default())),
        );
        let source = load_source(&path, RawSettings::default()).expect("a TIFF loads");
        assert_eq!(source.kind, SourceKind::Standard(StandardFormat::Tiff));
    }

    /// `a.jpg` beside `a.png`, or one name in two folders.
    #[test]
    fn sources_with_one_stem_keep_separate_intermediates() {
        let _scratch = lock_scratch();
        let config = FormatConfig::Png(Default::default());
        let written = |path: &str, fill| {
            let source = Source {
                path: PathBuf::from(path),
                kind: SourceKind::Standard(StandardFormat::Png),
                image: image(2, 2, fill),
                metadata: ImageMetadata::default(),
                file_bytes: 0,
            };
            let ok = round_trip(&source, &config).outcome.expect("PNG encodes");
            (ok.temp_path, source.image)
        };
        let files = [
            written("one/a.jpg", 1000),
            written("one/a.png", 2000),
            written("two/a.png", 3000),
        ];
        for (path, expected) in &files {
            let bytes = std::fs::read(path).expect("still there");
            let actual = decode_encoded(&bytes, OutputFormat::Png).expect("decodes");
            assert_eq!(actual.data(), expected.data(), "{}", path.display());
        }
        clean_scratch();
    }

    /// Every configuration here is lossless except the last, and the change is
    /// in a bit that all of them code.
    #[test]
    fn a_changed_bit_breaks_only_a_lossless_promise() {
        use rawshift_image::formats::export::{JpegEncodeConfig, WebpEncodeConfig};

        let (source, changed) = (image(2, 2, 0x1000), image(2, 2, 0x1100));
        for config in [
            FormatConfig::Png(Default::default()),
            FormatConfig::WebP(WebpEncodeConfig::lossless()),
            FormatConfig::Avif(Default::default()),
        ] {
            assert!(judge(&config, &source, &changed).1, "{config:?}");
            assert!(!judge(&config, &source, &source).1, "{config:?}");
        }
        let lossy = FormatConfig::Jpeg(JpegEncodeConfig::default());
        assert!(!judge(&lossy, &source, &changed).1);
    }

    #[test]
    fn identical_images_are_bit_exact_with_no_psnr() {
        let comparison = compare(&image(4, 4, 30000), &image(4, 4, 30000)).expect("same size");
        assert!(comparison.bit_exact);
        assert_eq!(comparison.max_delta, 0);
        assert_eq!(
            comparison.psnr_db, None,
            "an exact match has infinite PSNR; reporting a number would be misleading"
        );
    }

    #[test]
    fn differing_images_report_delta_and_finite_psnr() {
        let comparison = compare(&image(4, 4, 30000), &image(4, 4, 30100)).expect("same size");
        assert!(!comparison.bit_exact);
        assert_eq!(comparison.max_delta, 100);
        let psnr = comparison.psnr_db.expect("finite PSNR");
        assert!(psnr.is_finite() && psnr > 0.0, "got {psnr}");
    }

    #[test]
    fn psnr_falls_as_error_grows() {
        let near = compare(&image(4, 4, 30000), &image(4, 4, 30010))
            .and_then(|c| c.psnr_db)
            .expect("finite");
        let far = compare(&image(4, 4, 30000), &image(4, 4, 40000))
            .and_then(|c| c.psnr_db)
            .expect("finite");
        assert!(near > far, "near={near} should beat far={far}");
    }

    #[test]
    fn mismatched_dimensions_have_no_comparison() {
        assert!(compare(&image(4, 4, 0), &image(8, 8, 0)).is_none());
    }

    #[test]
    fn scratch_dir_is_process_scoped() {
        let dir = scratch_dir();
        assert!(
            dir.to_string_lossy()
                .contains(&std::process::id().to_string()),
            "concurrent runs must not share a scratch directory: {}",
            dir.display()
        );
        assert!(dir.starts_with(std::env::temp_dir()));
    }

    #[test]
    fn unrecognised_bytes_report_an_error_rather_than_panicking() {
        let err = decode_encoded(b"definitely not an image", OutputFormat::Png)
            .expect_err("garbage must not decode");
        assert!(err.contains("not recognised"), "got: {err}");
    }

    /// The round trip must go through a real file, and a lossless PNG must
    /// come back bit-exact.
    #[test]
    fn png_round_trip_is_bit_exact_through_the_filesystem() {
        let _scratch = lock_scratch();
        use rawshift_image::formats::export::PngEncodeConfig;

        let source = Source {
            path: PathBuf::from("synthetic.png"),
            kind: SourceKind::Standard(StandardFormat::Png),
            image: image(8, 8, 4096),
            metadata: ImageMetadata::default(),
            file_bytes: 0,
        };
        let config = FormatConfig::Png(PngEncodeConfig::default());
        let variant = round_trip(&source, &config);

        let ok = variant.outcome.expect("PNG round trip succeeds");
        assert!(ok.temp_path.exists(), "the intermediate must reach disk");
        assert!(ok.encoded_bytes > 0);
        let comparison = ok.comparison.expect("same dimensions");
        assert!(comparison.bit_exact, "max delta {}", comparison.max_delta);
        assert!(!ok.lossless_violated);
        clean_scratch();
    }

    #[test]
    fn exactness_is_judged_at_the_coded_depth() {
        assert!(exact_at_depth(
            &image(2, 2, 0x1234),
            &image(2, 2, 0x1212),
            8
        ));
        assert!(!exact_at_depth(
            &image(2, 2, 0x1234),
            &image(2, 2, 0x1212),
            16
        ));
        assert!(!exact_at_depth(
            &image(2, 2, 0x1234),
            &image(2, 2, 0x1334),
            8
        ));
    }

    /// Every format decodes its own output, with no hardware decoder. The source
    /// has detail below 8 bits, which an 8-bit lossless format may drop without
    /// breaking its promise.
    #[test]
    fn every_format_round_trips() {
        let _scratch = lock_scratch();
        let samples = (0..16 * 16 * 3).map(|i: u32| (i * 83) as u16).collect();
        let source = Source {
            path: PathBuf::from("every-format.png"),
            kind: SourceKind::Standard(StandardFormat::Png),
            image: RgbImage::new(16, 16, samples).expect("valid buffer"),
            metadata: ImageMetadata::default(),
            file_bytes: 0,
        };
        let mut settings = crate::settings::EncodeSettings::default();
        for format in &mut settings.formats {
            format.enabled = true;
        }
        for config in settings.selected() {
            let variant = round_trip(&source, &config);
            let ok = variant
                .outcome
                .unwrap_or_else(|e| panic!("{}: {e}", variant.format.name()));
            assert!(ok.comparison.is_some(), "{}", variant.format.name());
            assert!(!ok.lossless_violated, "{}", variant.format.name());
        }
        clean_scratch();
    }

    /// `coded_bits` against the real encoders: a lossless encode keeps exactly
    /// that many bits, no fewer and no more, or is refused.
    #[test]
    fn coded_bits_match_what_each_encoder_keeps() {
        use rawshift_image::formats::export::{BitDepth, WebpEncodeConfig};

        let _scratch = lock_scratch();
        // Neighbouring samples differ below 12 bits, so any depth loses detail.
        let samples = (0..16 * 16 * 3).map(|i: u32| (i * 83) as u16).collect();
        let source = Source {
            path: PathBuf::from("depths.png"),
            kind: SourceKind::Standard(StandardFormat::Png),
            image: RgbImage::new(16, 16, samples).expect("valid buffer"),
            metadata: ImageMetadata::default(),
            file_bytes: 0,
        };
        let mut encoded = Vec::new();
        for mut config in [
            FormatConfig::Png(Default::default()),
            FormatConfig::WebP(WebpEncodeConfig::lossless()),
            FormatConfig::Avif(Default::default()),
            FormatConfig::Jxl(Default::default()),
            FormatConfig::Tiff(Default::default()),
        ] {
            for depth in [
                BitDepth::Eight,
                BitDepth::Ten,
                BitDepth::Twelve,
                BitDepth::Sixteen,
            ] {
                config.common_mut().bit_depth = depth;
                let name = config.format().name();
                let bits = config.coded_bits();
                match round_trip(&source, &config).outcome {
                    Ok(ok) => {
                        assert!(!ok.lossless_violated, "{name} at {depth:?}");
                        assert!(
                            bits == 16 || !exact_at_depth(&source.image, &ok.image, bits + 1),
                            "{name} at {depth:?} keeps more than {bits} bits"
                        );
                        encoded.push((name, bits));
                    }
                    Err(e) => assert!(e.starts_with("encode failed"), "{name}: {e}"),
                }
            }
        }
        // Which depths are refused is part of the claim: a refusal checks nothing.
        assert_eq!(
            encoded,
            [
                ("PNG", 8),
                ("PNG", 16),
                ("WebP", 8),
                ("WebP", 8),
                ("AVIF", 8),
                ("AVIF", 10),
                ("AVIF", 12),
                ("AVIF", 8),
                ("JPEG XL", 8),
                ("JPEG XL", 16),
                ("TIFF", 8),
                ("TIFF", 16),
            ]
        );
        clean_scratch();
    }

    /// A lossy configuration must not be reported as a lossless violation.
    #[test]
    fn lossy_jpeg_is_not_flagged_as_a_lossless_violation() {
        let _scratch = lock_scratch();
        use rawshift_image::formats::export::JpegEncodeConfig;

        let source = Source {
            path: PathBuf::from("synthetic.jpg"),
            kind: SourceKind::Standard(StandardFormat::Jpeg),
            image: image(16, 16, 20000),
            metadata: ImageMetadata::default(),
            file_bytes: 0,
        };
        let variant = round_trip(&source, &FormatConfig::Jpeg(JpegEncodeConfig::default()));
        let ok = variant.outcome.expect("JPEG round trip succeeds");
        assert!(!ok.lossless_violated);
        clean_scratch();
    }
}
