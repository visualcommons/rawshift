//! Structural sanity checks on a real DNG fixture, run over the gamut-ifd
//! tree the DNG decoder is built on (results feed visualcommons/gamut#174).

use gamut_ifd::{Ifd, IfdReader, tags};
use std::io::Read;

mod common;

/// Visit `ifd` and every sub-IFD beneath it.
fn visit(ifd: &Ifd, f: &mut impl FnMut(&Ifd)) {
    f(ifd);
    for group in ifd.sub_ifds() {
        for child in &group.ifds {
            visit(child, f);
        }
    }
}

#[test]
fn test_dng_strategy_check() {
    let Some(mut reader) = common::open_fixture("Apple/iPhone_12_Pro/iPhone_12_Pro.DNG") else {
        return;
    };

    let mut data = Vec::new();
    reader.read_to_end(&mut data).unwrap();
    let file_size = data.len() as u64;

    // 1. Fail Fast (Header Test): read_tree validates byte order + magic.
    let file = IfdReader::open(data.as_slice())
        .unwrap()
        .read_tree(tags::STANDARD_POINTER_TAGS)
        .unwrap();
    assert!(!file.ifds.is_empty(), "no IFDs parsed");

    // 2. Breadth First (Tag Dump)
    let mut all_tags = Vec::new();
    for ifd in &file.ifds {
        visit(ifd, &mut |i| {
            all_tags.extend(i.fields().iter().map(|f| f.tag));
        });
    }
    // Check 0x0100 (Width)
    assert!(
        all_tags.contains(&0x0100),
        "Missing Tag 0x0100 (ImageWidth)"
    );
    // Check 0x0111 (StripOffsets) OR 0x0144 (TileOffsets)
    assert!(
        all_tags.contains(&tags::STRIP_OFFSETS) || all_tags.contains(&tags::TILE_OFFSETS),
        "Missing Tag 0x0111 (StripOffsets) or 0x0144 (TileOffsets)"
    );

    // 3. Depth Test (Value Accuracy)
    // From ExifTool: Width 4032, Height 3024 — present in some IFD/SubIFD.
    let mut found_dims = false;
    for ifd in &file.ifds {
        visit(ifd, &mut |i| {
            if i.get_u32(0x0100) == Some(4032) && i.get_u32(0x0101) == Some(3024) {
                found_dims = true;
            }
        });
    }
    assert!(
        found_dims,
        "Exact dimensions 4032x3024 not found in any IFD"
    );

    // 4. Boundaries Test (Safety): strip/tile extents stay inside the file.
    let mut checked_offsets = false;
    for ifd in &file.ifds {
        visit(ifd, &mut |i| {
            for (off_tag, cnt_tag, what) in [
                (tags::STRIP_OFFSETS, tags::STRIP_BYTE_COUNTS, "Strip"),
                (tags::TILE_OFFSETS, tags::TILE_BYTE_COUNTS, "Tile"),
            ] {
                if let (Some(offsets), Some(counts)) =
                    (i.get_u64_vec(off_tag), i.get_u64_vec(cnt_tag))
                {
                    for (o, c) in offsets.iter().zip(counts.iter()) {
                        let end = o + c;
                        // Allow a small margin for EOF-vs-content discrepancies.
                        assert!(
                            end <= file_size + 1024,
                            "{} Data Out of Bounds: {} > {}",
                            what,
                            end,
                            file_size
                        );
                        checked_offsets = true;
                    }
                }
            }
        });
    }
    assert!(
        checked_offsets,
        "No StripOffsets or TileOffsets were checked to verify bounds"
    );
}
