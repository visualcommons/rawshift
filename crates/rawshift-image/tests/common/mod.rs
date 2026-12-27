//! Ground truth and fixture access shared by the RAW tests.
//!
//! The structures hold the parts of `expected.json` that a test checks. The files
//! carry more keys, which are ignored; add a field here together with its check.

// Each test binary compiles its own copy of this module and uses a different part
// of it: `dng_check` opens a fixture and reads no ground truth. Remove an item that
// no binary uses, because this hides it.
#![allow(dead_code)]

use serde::Deserialize;
use std::fs::File;
use std::io::{BufReader, Write};

/// Complete ground truth for a RAW file.
#[derive(Debug, Deserialize)]
pub struct GroundTruth {
    pub file_size: u64,
    pub primary_raw_frame: RawFrameInfo,
    #[serde(default)]
    pub camera_info: Option<CameraInfo>,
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

/// Primary raw frame information.
#[derive(Debug, Deserialize)]
pub struct RawFrameInfo {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub compression: u16,
    /// Colours of the first 2x2 block, or `None` for X-Trans and demosaiced data.
    #[serde(default)]
    pub cfa_pattern: Option<Vec<u8>>,
}

/// Camera information.
#[derive(Debug, Deserialize)]
pub struct CameraInfo {
    pub make: String,
    pub model: String,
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
