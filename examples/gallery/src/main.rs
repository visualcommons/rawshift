//! # rawshift gallery
//!
//! A cross-platform GUI that demonstrates rawshift's decode paths, including
//! hardware-accelerated HEIC/AVIF decode.
//!
//! Pick images from the filesystem; each one is decoded, RAW files are developed,
//! and the result is shown with how its colour was handled, or with the error text
//! where it did not decode.
//!
//! Usage:
//!
//! ```text
//! cargo run --release                       # the window
//! cargo run --release -- --headless a.jpg   # the same, printed
//! ```
//!
//! Run from `examples/gallery`: this is a standalone package, outside the
//! rawshift workspace. See its `Cargo.toml` for why.
//!
//! ## Layout
//!
//! - [`pipeline`] — detection, decode, RAW development. No `iced` types.
//! - [`color`] — container colour resolution and the display transform.
//! - [`render`] — decoded image to texture.
//! - [`headless`] — the same with no window.
//! - [`app`] — the window.

mod app;
mod color;
mod headless;
mod pipeline;
mod render;

use std::path::PathBuf;

use clap::Parser;

#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// Images to load at startup. Required with `--headless`.
    inputs: Vec<PathBuf>,

    /// Print what each input decodes to instead of opening a window. Exits
    /// non-zero if one did not decode.
    #[arg(long)]
    headless: bool,
}

/// One line describing what this build can decode on this machine.
///
/// Shown in the window header and at the top of the headless report, because
/// "this HEIC does not decode" means something entirely different depending on
/// whether a hardware decoder exists.
pub fn backend_banner() -> String {
    let backend = rawshift_hwdec::backend()
        .map_or_else(|| "none".to_owned(), |backend| backend.name().to_owned());
    let codecs = rawshift_hwdec::available_codecs();
    let codecs = if codecs.is_empty() {
        "no codecs".to_owned()
    } else {
        codecs
            .iter()
            .map(|c| c.name())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let decoders = rawshift_image::formats::available_decoders().len();
    format!("hardware backend: {backend} ({codecs})  ·  {decoders} decoders compiled in")
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    use tracing_subscriber::prelude::*;
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(tracing_subscriber::EnvFilter::from_default_env())
        .init();

    let args = Args::parse();

    if args.headless {
        if args.inputs.is_empty() {
            eprintln!("--headless needs at least one input path");
            std::process::exit(2);
        }
        let failures = headless::run(&args.inputs, pipeline::RawSettings::default());
        if failures > 0 {
            eprintln!("{failures} file(s) did not decode");
            std::process::exit(1);
        }
        return Ok(());
    }

    app::run(args.inputs)?;
    Ok(())
}
