//! The exit status of `--headless`, which scripts read as the verdict.

use std::path::Path;
use std::process::{Command, Output};

use gamut_core::{Dimensions, EncodeImage, ImageRef, Rgb8};

fn headless(input: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rawshift-gallery"))
        .arg("--headless")
        .arg(input)
        .output()
        .expect("the gallery starts")
}

#[test]
fn the_exit_status_says_whether_every_file_decoded() {
    let dir = std::env::temp_dir().join(format!("rawshift-gallery-exit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp directory is writable");

    let size = Dimensions::new(4, 4).expect("not empty");
    let image = ImageRef::<Rgb8>::new(&[0x80; 4 * 4 * 3], size).expect("valid buffer");
    let png = gamut_png::PngEncoder::new()
        .encode_to_vec(image)
        .expect("a grey image encodes");
    std::fs::write(dir.join("good.png"), png).expect("temp directory is writable");
    std::fs::write(dir.join("broken.png"), b"not an image").expect("temp directory is writable");

    let good = headless(&dir.join("good.png"));
    let broken = headless(&dir.join("broken.png"));
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(good.status.code(), Some(0), "{good:?}");
    assert_eq!(broken.status.code(), Some(1), "{broken:?}");
}
