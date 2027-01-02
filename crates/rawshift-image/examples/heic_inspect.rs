//! HEIC inspection example.
//!
//! Lists the items of the file, enumerates auxiliary images (thumbnails, depth maps, HDR gain maps,
//! alpha/auxiliary) and dumps all extracted metadata — all of which works
//! with **no decoder** — then attempts pixel decode, which needs the GPU (`hw`
//! feature + a usable platform decoder) or the FFmpeg installed on a Linux
//! system (`libav` feature) and otherwise reports `HwDecoderUnavailable`.
//!
//! Usage:
//!   cargo run --example heic_inspect --features heic,hw,libav -- <input.heic>

use gamut_isobmff::{IsoBmffImage, PropertyKind};
use rawshift_image::formats::{HeicFile, heic_decode_available, heic_hw_decode_available};

fn human_bytes(blob: Option<&Vec<u8>>) -> String {
    match blob {
        Some(b) => format!("{} bytes", b.len()),
        None => "none".to_string(),
    }
}

/// Lists what the file holds, in groups of equal items: the tiles of a photo are many.
fn print_items(image: &IsoBmffImage) {
    let text = |code: &[u8; 4]| String::from_utf8_lossy(code).into_owned();
    let brands: Vec<String> = image.compatible_brands.iter().map(text).collect();
    println!(
        "Brands: {} ({})",
        text(&image.major_brand),
        brands.join(" ")
    );
    println!("Items: {}", image.items.len());
    let describe = |item: &gamut_isobmff::Item| {
        let mut line = text(&item.item_type);
        for property in &item.properties {
            match &*property.kind {
                PropertyKind::ImageSpatialExtents { width, height } => {
                    line += &format!("  {width}x{height}");
                }
                // ISO/IEC 14496-15 8.3.3.1.2: the chroma format and the luma depth.
                PropertyKind::CodecConfiguration { kind, data }
                    if kind == b"hvcC" && data.len() > 17 =>
                {
                    let chroma = ["4:0:0", "4:2:0", "4:2:2", "4:4:4"][usize::from(data[16] & 3)];
                    line += &format!("  HEVC {chroma} {} bits", (data[17] & 7) + 8);
                }
                PropertyKind::AuxiliaryType { aux_type, .. } => line += &format!("  {aux_type}"),
                _ => {}
            }
        }
        for reference in &item.references {
            let count = reference.to_item_ids.len();
            line += &format!("  {} -> {count}", text(&reference.reference_type));
        }
        line
    };
    let lines: Vec<String> = image.items.iter().map(describe).collect();
    let mut first = 0;
    for same in lines.chunk_by(|a, b| a == b) {
        let id = image.items[first].id;
        let primary = if id == image.primary_item_id {
            "  (primary)"
        } else {
            ""
        };
        println!("  [{id}] {} x {}{primary}", same.len(), same[0]);
        first += same.len();
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args()
        .nth(1)
        .expect("Usage: heic_inspect <input.heic>");
    let data = std::fs::read(&path)?;

    if let Ok(image) = IsoBmffImage::parse(&data) {
        print_items(&image);
    }
    let file = match HeicFile::open(data) {
        Ok(file) => file,
        Err(error) => {
            let fault = match error.is_unsupported() {
                true => "rawshift or gamut lacks something that this file needs",
                false => "the file is damaged, or rawshift misreads it",
            };
            eprintln!("Does not open: {error}\nThat is, {fault}. No decoder was asked yet.");
            std::process::exit(1);
        }
    };

    // ── Auxiliary images (backend-less enumeration) ──────────────────────────
    let aux = file.aux_images();
    println!("\nAuxiliary images: {}", aux.len());
    for (i, a) in aux.iter().enumerate() {
        print!("  [{i}] {:?}  {}x{}", a.kind, a.width, a.height);
        if let Some(t) = &a.aux_type {
            print!("  type={t}");
        }
        println!();
    }

    // ── Metadata (backend-less) ──────────────────────────────────────────────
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

    // ── Pixel decode (needs an HEVC decoder) ─────────────────────────────────
    println!(
        "\nHEVC decode available: {} (hardware: {})",
        heic_decode_available(),
        heic_hw_decode_available()
    );
    match file.decode_primary() {
        Ok(primary) => println!("Primary image: {}x{}", primary.width(), primary.height()),
        Err(e) => println!("Primary image does not decode: {e}"),
    }
    for (i, a) in aux.iter().enumerate() {
        match file.decode_aux(a) {
            Ok(img) => println!("  aux [{i}] decoded {}x{}", img.width(), img.height()),
            Err(e) => println!("  aux [{i}] does not decode: {e}"),
        }
    }

    Ok(())
}
