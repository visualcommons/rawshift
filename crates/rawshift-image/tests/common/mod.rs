//! Ground truth structures for test validation.
//!
//! These structures match the JSON annotation schema defined for test files.
//! Some fields are reserved for future use.

#![allow(dead_code)]

use serde::Deserialize;
use std::fs::File;
use std::io::{BufReader, Write};

/// Complete ground truth for a RAW file.
#[derive(Debug, Deserialize)]
pub struct GroundTruth {
    pub file_name: String,
    pub file_size: u64,
    pub structure: StructureInfo,
    pub primary_raw_frame: RawFrameInfo,
    #[serde(default)]
    pub strip_data: Option<StripData>,
    #[serde(default)]
    pub tile_data: Option<TileData>,
    #[serde(default)]
    pub camera_info: Option<CameraInfo>,
    #[serde(default)]
    pub crop_info: Option<CropInfo>,
    #[serde(default)]
    pub levels: Option<LevelsInfo>,
    #[serde(default)]
    pub decoded: Option<DecodedInfo>,
}

/// An independent decoder's unprocessed sensor array.
#[derive(Debug, Deserialize)]
pub struct DecodedInfo {
    pub decoder: String,
    pub width: u32,
    pub height: u32,
    /// Hash of the samples as row-major little-endian `u16`.
    pub sha256_u16le: String,
}

/// TIFF structure information.
#[derive(Debug, Deserialize)]
pub struct StructureInfo {
    pub byte_order: String,
    pub is_big_tiff: bool,
    pub ifd_count: usize,
}

/// Primary raw frame information.
#[derive(Debug, Deserialize)]
pub struct RawFrameInfo {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub compression: u16,
    pub photometric_interp: u16,
    #[serde(default)]
    pub cfa_pattern: Option<Vec<u8>>,
    #[serde(default)]
    pub cfa_pattern_dim: Option<Vec<u8>>,
}

/// Strip-based data information.
#[derive(Debug, Deserialize)]
pub struct StripData {
    pub strip_offsets: Vec<u64>,
    pub strip_byte_counts: Vec<u64>,
}

/// Tile-based data information.
#[derive(Debug, Deserialize)]
pub struct TileData {
    pub tile_width: u32,
    pub tile_length: u32,
}

/// Camera information.
#[derive(Debug, Deserialize)]
pub struct CameraInfo {
    pub make: String,
    pub model: String,
    #[serde(default)]
    pub raw_file_type: Option<String>,
}

/// Crop information.
#[derive(Debug, Deserialize)]
pub struct CropInfo {
    pub default_crop_origin: Vec<u32>,
    pub default_crop_size: Vec<u32>,
}

/// Black/white level information.
#[derive(Debug, Deserialize)]
pub struct LevelsInfo {
    pub black_level: Vec<u16>,
    pub white_level: u16,
}

/// Load a ground truth JSON file.
pub fn load_ground_truth(
    path: &std::path::Path,
) -> Result<GroundTruth, Box<dyn std::error::Error>> {
    let contents = std::fs::read_to_string(path)?;
    let gt: GroundTruth = serde_json::from_str(&contents)?;
    Ok(gt)
}

/// Environment variable that turns a missing pinned fixture into a failure.
/// The `test` tasks in mise.toml set it after they fetch the fixtures.
const REQUIRE_FIXTURES: &str = "RAWSHIFT_REQUIRE_FIXTURES";

/// Opens a camera file that fixtures.json pins, by its path under `test_data/`.
///
/// Returns `None` when the file has not been fetched, so that a plain
/// `cargo test` passes without the fixtures. Panics instead when
/// `RAWSHIFT_REQUIRE_FIXTURES` is set.
pub fn open_fixture(filename: &str) -> Option<BufReader<File>> {
    let path = test_data_path(filename);
    match File::open(&path) {
        Ok(file) => {
            // Written to the stream itself, because the test harness hides what
            // the print macros write for a test that passes.
            let _ = writeln!(std::io::stderr(), "opened fixture {filename}");
            Some(BufReader::new(file))
        }
        Err(e) if std::env::var_os(REQUIRE_FIXTURES).is_some() => {
            panic!("{REQUIRE_FIXTURES} is set, but {path:?} cannot be opened: {e}")
        }
        Err(_) => {
            eprintln!("Skipping test: {path:?} not found (mise run fixtures:fetch)");
            None
        }
    }
}

/// Get the path to a test data file.
pub fn test_data_path(filename: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test_data")
        .join(filename)
}

/// Get the path to a test fixture file.
pub fn test_fixture_path(filename: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("test_fixtures")
        .join(filename)
}
