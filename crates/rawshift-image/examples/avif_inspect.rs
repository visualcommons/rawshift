//! AVIF inspection example.
//!
//! Enumerates auxiliary images (thumbnails, alpha plane, depth maps) and
//! dumps all extracted metadata, then decodes the primary image and every
//! auxiliary. Pixels decode in software unless the `hw` feature is on and the
//! machine has a hardware AV1 decoder that takes the stream.
//!
//! Usage:
//!   cargo run --example avif_inspect --features avif -- <input.avif>

use rawshift_image::formats::{AvifFile, avif_hw_decode_available};

fn human_bytes(blob: Option<&Vec<u8>>) -> String {
    match blob {
        Some(b) => format!("{} bytes", b.len()),
        None => "none".to_string(),
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .expect("Usage: avif_inspect <input.avif>");
    let data = std::fs::read(&path)?;

    let file = AvifFile::open(data)?;

    // ── Auxiliary images ────────────────────────────────────────────────────
    let aux = file.aux_images();
    println!("Auxiliary images: {}", aux.len());
    for (i, a) in aux.iter().enumerate() {
        print!("  [{i}] {:?}  {}x{}", a.kind, a.width, a.height);
        if let Some(t) = &a.aux_type {
            print!("  type={t}");
        }
        println!();
    }

    // ── Metadata ─────────────────────────────────────────────────────────────
    let md = file.metadata();
    println!("\nMetadata:");
    println!("  camera:        {} {}", md.camera.make, md.camera.model);
    println!("  ISO:           {:?}", md.exif.iso);
    println!("  datetime:      {:?}", md.datetime.datetime_original);
    println!("  orientation:   {:?}", md.image.orientation);
    println!("  bit depth:     {}", md.image.bit_depth);
    println!("  ICC profile:   {}", human_bytes(md.icc_profile.as_ref()));
    println!("  XMP:           {}", human_bytes(md.xmp.as_ref()));
    println!("  EXIF (raw):    {}", human_bytes(md.exif_raw.as_ref()));

    println!("\n  generic tag table ({} entries):", md.extra.len());
    for entry in &md.extra {
        println!(
            "    {:?}:{} = {:?}",
            entry.key.namespace, entry.key.tag, entry.value
        );
    }

    // ── Pixel decode ─────────────────────────────────────────────────────────
    println!(
        "\nHardware AV1 decode available: {}",
        avif_hw_decode_available()
    );
    match file.decode_primary() {
        Ok(primary) => println!("Primary image: {}x{}", primary.width(), primary.height()),
        Err(e) => println!("Primary decode failed: {e}"),
    }
    for (i, a) in aux.iter().enumerate() {
        match file.decode_aux(a) {
            Ok(img) => println!("  aux [{i}] decoded {}x{}", img.width(), img.height()),
            Err(e) => println!("  aux [{i}] decode failed: {e}"),
        }
    }

    Ok(())
}
