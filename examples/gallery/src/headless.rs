//! What the gallery decodes, without a window.
//!
//! Exists so the decode logic can run on a machine with no display server, and so
//! a failure can be reproduced from a terminal. It drives [`crate::pipeline`]
//! directly — the window has no logic of its own to diverge from.

use std::path::PathBuf;

use crate::pipeline::{self, RawSettings, Source};

/// Decode every input and print what it is.
///
/// Returns the number of files that did not decode. One that needs a hardware
/// decoder this machine lacks is reported but **not** counted: with no backend
/// that is the honest result, not a regression.
pub fn run(paths: &[PathBuf], raw: RawSettings) -> usize {
    println!("{}", crate::backend_banner());
    println!();

    let mut failures = 0;
    for path in paths {
        println!("── {}", path.display());
        match pipeline::load_source(path, raw) {
            Ok(source) => {
                println!("   {}", summarise(&source));
                let (_, report) = crate::color::to_display_rgba(&source.image, &source.metadata);
                for (key, value) in crate::color::describe(&report) {
                    println!("   {key:>18}: {value}");
                }
            }
            Err(e) => {
                println!("   {e}");
                if is_hardware_absence(&e) {
                    println!("   (needs a hardware decoder; not counted as a failure)");
                } else {
                    failures += 1;
                }
            }
        }
        println!();
    }
    failures
}

/// Whether an error is "this machine has no hardware decoder" rather than a
/// defect.
///
/// Matched on the error text because [`pipeline::load_source`] flattens every
/// error to a string for display. The pattern is `RawError::HwDecoderUnavailable`'s
/// own `Display`: `"no hardware decoder available for {codec}: {reason}"`.
///
/// Deliberately narrow. A decoder that exists but *rejects the bitstream* —
/// VideoToolbox refusing AV1 Profile 1, say — also mentions hardware, and is a
/// real interoperability failure that must be counted rather than excused.
fn is_hardware_absence(message: &str) -> bool {
    message.contains("no hardware decoder available for")
}

/// Byte counts at a glance.
fn human_bytes(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let bytes = bytes as f64;
    if bytes < KIB {
        format!("{bytes:.0} B")
    } else if bytes < KIB * KIB {
        format!("{:.1} KiB", bytes / KIB)
    } else {
        format!("{:.1} MiB", bytes / (KIB * KIB))
    }
}

/// Describe a decoded source in one line, for the UI's file list.
pub fn summarise(source: &Source) -> String {
    format!(
        "{} · {}x{} · {}",
        source.kind.label(),
        source.image.width(),
        source.image.height(),
        human_bytes(source.file_bytes as usize)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::TestDir;

    #[test]
    fn hardware_absence_is_recognised() {
        assert!(is_hardware_absence(
            "HEIC decode failed: no hardware decoder available for HEVC: no hardware HEVC \
             decode backend is compiled in or usable at runtime on this target"
        ));
        assert!(!is_hardware_absence("PNG decode failed: truncated"));
    }

    /// A hardware decoder that exists but rejects the bitstream is a real
    /// failure, not an absent backend.
    #[test]
    fn a_rejected_bitstream_is_not_treated_as_missing_hardware() {
        assert!(!is_hardware_absence(
            "AVIF decode failed: hardware AV1 decode failed: AV1 profile 1 is outside the \
             still-picture scope (VideoToolbox decodes Main / Profile 0)"
        ));
    }

    #[test]
    fn byte_counts_scale() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KiB");
        assert_eq!(human_bytes(3 * 1024 * 1024), "3.0 MiB");
    }

    #[test]
    fn only_files_that_do_not_decode_are_counted() {
        let dir = TestDir::new("headless");
        let good = dir.write_png("good.png");
        let broken = dir.write("broken.png", b"not an image");
        let raw = RawSettings::default();
        assert_eq!(run(std::slice::from_ref(&good), raw), 0);
        assert_eq!(run(&[good, broken], raw), 1);
    }
}
