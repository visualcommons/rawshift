//! Repacks a JPEG as JPEG XL losslessly, without decoding its pixels.
//!
//! Run with: `cargo run -p rawshift-image --features jxl-encode --example
//! recompress_jpeg -- photo.jpg photo.jxl`
//!
//! libjxl's `djxl photo.jxl rebuilt.jpg` then gives back the original file.

use rawshift_image::formats::export::{JpegRecompressConfig, recompress_jpeg};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let (Some(input), Some(output), None) = (args.next(), args.next(), args.next()) else {
        return Err("usage: recompress_jpeg <input.jpg> <output.jxl>".into());
    };

    let jpeg = std::fs::read(input)?;
    let jxl = recompress_jpeg(&jpeg, &JpegRecompressConfig::default())?;
    std::fs::write(output, &jxl)?;

    println!(
        "JPEG {} bytes -> JPEG XL {} bytes ({:.1}%)",
        jpeg.len(),
        jxl.len(),
        100.0 * jxl.len() as f64 / jpeg.len() as f64
    );
    Ok(())
}
