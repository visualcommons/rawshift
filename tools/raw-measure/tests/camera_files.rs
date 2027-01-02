//! Measures two of the camera files that `fixtures.json` pins. The tests skip when a file was
//! not fetched, unless `RAWSHIFT_REQUIRE_FIXTURES` is set.

use raw_measure::measure::{FileReport, measure_file, pinned_files};
use std::path::Path;

fn measure(name: &str) -> Option<FileReport> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("test_data").join(name);
    if !path.exists() {
        assert!(
            std::env::var_os("RAWSHIFT_REQUIRE_FIXTURES").is_none(),
            "{name} is missing (mise run fixtures:fetch)"
        );
        eprintln!("Skipping test: {name} not found (mise run fixtures:fetch)");
        return None;
    }
    assert!(pinned_files(&root).unwrap().contains(&path));
    Some(measure_file(&path).unwrap())
}

#[test]
fn a_camera_file_measures_the_same_twice() {
    let name = "Canon/Canon_EOS_D30/EOS_D30.CRW";
    let Some(report) = measure(name) else {
        return;
    };
    assert_eq!(report.camera, "Canon EOS D30");
    assert_eq!(report.original_bytes, 2_993_260);
    let samples = report.samples.as_ref().unwrap();
    assert_eq!((samples.width, samples.height), (2224, 1456));
    assert_eq!(samples.bit_depth, 12);
    assert_eq!(samples.packed_bytes, 2224 * 1456 * 12 / 8);
    assert!(samples.packed_zstd_bytes < samples.packed_bytes);
    // The file is a lossless copy of the samples, so they cannot hold more noise than it
    // has bits.
    let noise = samples.noise.unwrap();
    let file_bits = 8.0 * report.original_bytes as f64 / samples.count() as f64;
    assert!(
        noise.bits_per_sample > 0.0 && noise.bits_per_sample < file_bits,
        "{noise:?}, file {file_bits}"
    );
    assert_eq!(measure(name), Some(report));
}

/// sRaw holds YCbCr, which rawshift refuses. The file is still listed.
#[test]
fn a_file_that_is_not_decoded_is_reported() {
    let Some(report) = measure("Canon/Canon_EOS_5D_Mark_II/EOS_5D_Mark_II_sRAW1.CR2") else {
        return;
    };
    assert!(report.samples.unwrap_err().contains("sRaw"));
}
