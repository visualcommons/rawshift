//! Prints the tables of `docs/RAW_COMPRESSION.md`: `mise run raw:measure`.

#![forbid(unsafe_code)]

use raw_measure::measure::{measure_file, pinned_files, tables};
use std::error::Error;
use std::path::Path;

fn main() -> Result<(), Box<dyn Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut reports = Vec::new();
    for path in pinned_files(&root)? {
        eprintln!("{}", path.display());
        reports.push(measure_file(&path).map_err(|error| format!("{}: {error}", path.display()))?);
    }
    print!("{}", tables(&reports));
    Ok(())
}
