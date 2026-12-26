//! The exit status of `--headless`, which scripts read as the verdict.

use std::path::Path;
use std::process::{Command, Output};

use rawshift_image::core::RgbImage;
use rawshift_image::core::metadata::ImageMetadata;
use rawshift_image::formats::encode_rgb_image_to_vec;
use rawshift_image::formats::export::{EncodeOptions, PngEncodeConfig};

fn headless(input: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rawshift-gallery"))
        .arg("--headless")
        .arg(input)
        .output()
        .expect("the gallery starts")
}

#[test]
fn the_exit_status_says_whether_every_round_trip_passed() {
    let dir = std::env::temp_dir().join(format!("rawshift-gallery-exit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp directory is writable");

    let image = RgbImage::new(4, 4, vec![0x8080; 4 * 4 * 3]).expect("valid buffer");
    let png = encode_rgb_image_to_vec(
        &image,
        &ImageMetadata::default(),
        &EncodeOptions::Png(PngEncodeConfig::default()),
    )
    .expect("a grey image encodes");
    std::fs::write(dir.join("good.png"), png).expect("temp directory is writable");
    std::fs::write(dir.join("broken.png"), b"not an image").expect("temp directory is writable");

    let good = headless(&dir.join("good.png"));
    let broken = headless(&dir.join("broken.png"));
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(good.status.code(), Some(0), "{good:?}");
    assert_eq!(broken.status.code(), Some(1), "{broken:?}");
}
