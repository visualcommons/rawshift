//! End-to-end RAW development pipeline example.
//!
//! Develops a RAW file and writes the result as a 16-bit binary PPM, which most
//! image tools open. rawshift has no encoder: to write another format, hand the
//! samples to one of your own.
//!
//! Usage: cargo run --features experimental --example develop_image -- <input.arw> <output.ppm>

use clap::Parser;
use rawshift_image::core::RgbImage;
use rawshift_image::formats::RawFile;
use rawshift_image::processing::{BayerAlgorithm, DemosaicMethod, ProcessingOptions};
use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::PathBuf;

#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about = "Develop a RAW image through the full pipeline and save the result"
)]
struct Args {
    /// Input RAW file (ARW, CR2, DNG, NEF, RAF)
    input: PathBuf,

    /// Output PPM path
    output: PathBuf,

    /// Gamma of the output, instead of the filmic tone curve
    #[arg(long)]
    gamma: Option<f32>,
}

fn write_ppm(image: &RgbImage, mut writer: impl Write) -> std::io::Result<()> {
    write!(writer, "P6\n{} {}\n65535\n", image.width(), image.height())?;
    for sample in image.data() {
        writer.write_all(&sample.to_be_bytes())?;
    }
    writer.flush()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();

    println!("Opening {:?}", args.input);
    let mut raw_file = RawFile::open(BufReader::new(File::open(&args.input)?))?;
    println!(
        "Detected {}, {} bits",
        raw_file.format(),
        raw_file.metadata().image.bit_depth
    );

    // White balance and colour matrix come from the file, or the camera database.
    let mut options =
        ProcessingOptions::new().demosaic(DemosaicMethod::Bayer(BayerAlgorithm::Bilinear));
    if let Some(gamma) = args.gamma {
        options = options.gamma(gamma);
    }
    let image = raw_file.process(&options)?;

    println!("Writing {:?}", args.output);
    write_ppm(&image, BufWriter::new(File::create(&args.output)?))?;
    Ok(())
}
