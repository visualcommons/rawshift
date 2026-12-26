//! Format detection from the first bytes of a file.

use super::StandardFormat;

/// Detect a standard image format from the first bytes of image data.
///
/// Note: TIFF-based RAW formats (DNG, ARW, NEF, CR2) share the TIFF magic
/// bytes and will be detected as `StandardFormat::Tiff`. Use `RawFile::open()`
/// (available with any RAW format feature) to distinguish RAW formats first.
///
/// AVIF and HEIC share a container. A file whose major brand is the generic `mif1`
/// is told apart by its compatible brands, so `data` should hold the whole `ftyp`
/// box. Such a file is AVIF if they name neither codec.
///
/// Returns `None` if the format is not recognised or if `data` is too short.
pub fn detect_standard_format(data: &[u8]) -> Option<StandardFormat> {
    use rawshift_image_core::FormatSniffer;

    if data.len() < 8 {
        return None;
    }
    match data {
        // GIF87a / GIF89a
        d if d.len() >= 6 && (&d[0..6] == b"GIF87a" || &d[0..6] == b"GIF89a") => {
            Some(StandardFormat::Gif)
        }
        // JPEG: FF D8 FF
        d if d[0] == 0xFF && d[1] == 0xD8 && d[2] == 0xFF => Some(StandardFormat::Jpeg),
        // PNG: 89 50 4E 47 0D 0A 1A 0A
        d if &d[0..8] == b"\x89PNG\r\n\x1a\n" => Some(StandardFormat::Png),
        // WebP: RIFF????WEBP
        d if d.len() >= 12 && &d[0..4] == b"RIFF" && &d[8..12] == b"WEBP" => {
            Some(StandardFormat::WebP)
        }
        // JXL bare codestream: FF 0A
        d if d[0] == 0xFF && d[1] == 0x0A => Some(StandardFormat::Jxl),
        // JXL ISO BMFF container: box size (4 bytes) + "JXL " (4 bytes)
        d if d.len() >= 12 && &d[4..8] == b"JXL " => Some(StandardFormat::Jxl),
        // TIFF little-endian (II) or big-endian (MM)
        d if (d[0] == 0x49 && d[1] == 0x49 && d[2] == 0x2A && d[3] == 0x00)
            || (d[0] == 0x4D && d[1] == 0x4D && d[2] == 0x00 && d[3] == 0x2A) =>
        {
            Some(StandardFormat::Tiff)
        }
        // AVIF and HEIC: ftyp box, told apart by its brands
        d if rawshift_image_avif::Avif::matches(d) => Some(StandardFormat::Avif),
        d if rawshift_image_heic::Heic::matches(d) => Some(StandardFormat::Heic),
        // APV: ftyp box with apv1/apvx brand
        d if d.len() >= 12
            && &d[4..8] == b"ftyp"
            && (&d[8..12] == b"apv1" || &d[8..12] == b"apvx") =>
        {
            Some(StandardFormat::Apv)
        }
        // PPM / Netpbm: 'P' + version (5/6/7 binary, or F/f for PFM) + whitespace.
        // P1-P4 (ASCII bitmaps / binary PBM) are intentionally excluded — the
        // zune-ppm backend does not decode them.
        d if d[0] == b'P'
            && matches!(d[1], b'5' | b'6' | b'7' | b'F' | b'f')
            && d[2].is_ascii_whitespace() =>
        {
            Some(StandardFormat::Ppm)
        }
        // SVG: XML starting with <?xml, <svg, or <!-- with <svg present in file
        d if d.len() >= 4
            && (&d[0..4] == b"<?xm" || &d[0..4] == b"<svg" || &d[0..4] == b"<!--") =>
        {
            if d.windows(4).any(|w| w == b"<svg") {
                Some(StandardFormat::Svg)
            } else {
                None
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── detect_standard_format ────────────────────────────────────────────

    #[test]
    fn detect_gif89a() {
        let magic = *b"GIF89a\x01\x00";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Gif));
    }

    #[test]
    fn detect_gif87a() {
        let magic = *b"GIF87a\x01\x00";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Gif));
    }

    #[test]
    fn detect_gif_non_gif_returns_none() {
        let magic = *b"GIF99z\x01\x00";
        assert_ne!(detect_standard_format(&magic), Some(StandardFormat::Gif));
    }

    #[test]
    fn detect_jpeg() {
        let magic = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Jpeg));
    }

    #[test]
    fn detect_png() {
        let magic = *b"\x89PNG\r\n\x1a\n";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Png));
    }

    #[test]
    fn detect_webp() {
        let mut magic = [0u8; 12];
        magic[0..4].copy_from_slice(b"RIFF");
        magic[8..12].copy_from_slice(b"WEBP");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::WebP));
    }

    #[test]
    fn detect_jxl_bare() {
        let magic = [0xFF, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Jxl));
    }

    #[test]
    fn detect_jxl_container() {
        let mut magic = [0u8; 12];
        // bytes 4..8 must be "JXL "
        magic[4..8].copy_from_slice(b"JXL ");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Jxl));
    }

    #[test]
    fn detect_tiff_le() {
        let magic = [0x49, 0x49, 0x2A, 0x00, 0x00, 0x00, 0x00, 0x00];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Tiff));
    }

    #[test]
    fn detect_tiff_be() {
        let magic = [0x4D, 0x4D, 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08];
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Tiff));
    }

    #[test]
    fn detect_avif() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"avif");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Avif));
    }

    #[test]
    fn detect_avif_avis() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"avis");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Avif));
    }

    #[test]
    fn detect_unknown_returns_none() {
        let magic = [0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07];
        assert_eq!(detect_standard_format(&magic), None);
    }

    #[test]
    fn detect_too_short_returns_none() {
        assert_eq!(detect_standard_format(&[0xFF, 0xD8]), None);
    }

    // ── PPM detect + decode ───────────────────────────────────────────────

    #[test]
    fn detect_ppm_p6() {
        let magic = *b"P6\n2 2\n255\n";
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Ppm));
    }

    #[test]
    fn detect_ppm_rejects_ascii_pbm() {
        // P1-P4 are not handled by the zune-ppm backend, so must not be detected.
        let magic = *b"P1\n2 2\n0 0\n";
        assert_eq!(detect_standard_format(&magic), None);
    }

    // ── HEIC detection and decode ─────────────────────────────────────────

    /// The facade and both sniffers agree, wherever the codec brand stands.
    #[test]
    fn detect_heif_by_brands() {
        use rawshift_image_avif::Avif;
        use rawshift_image_core::FormatSniffer;
        use rawshift_image_heic::Heic;

        const HEVC: [&[u8; 4]; 6] = [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx"];
        const AV1: [&[u8; 4]; 2] = [b"avif", b"avis"];
        let check = |brands: &[&[u8; 4]], expected| {
            let mut data = (12 + 4 * brands.len() as u32).to_be_bytes().to_vec();
            data.extend_from_slice(b"ftyp");
            data.extend_from_slice(brands[0]);
            data.extend_from_slice(&[0; 4]);
            data.extend(brands[1..].iter().copied().flatten());
            assert_eq!(detect_standard_format(&data), Some(expected), "{brands:?}");
            assert_eq!(Avif::matches(&data), expected == StandardFormat::Avif);
            assert_eq!(Heic::matches(&data), expected == StandardFormat::Heic);
        };
        for (codec, format) in [
            (&HEVC[..], StandardFormat::Heic),
            (&AV1[..], StandardFormat::Avif),
        ] {
            for brand in codec {
                check(&[brand], format);
                check(&[brand, b"mif1", b"miaf"], format);
                check(&[b"mif1", brand, b"miaf"], format);
                check(&[b"mif1", b"miaf", brand], format);
            }
        }
        check(&[b"mif1"], StandardFormat::Avif);
        check(&[b"mif1", b"miaf"], StandardFormat::Avif);
        check(&[b"mif1", b"heic", b"avif"], StandardFormat::Avif);
        check(&[b"mif1", b"avif", b"heic"], StandardFormat::Avif);
    }

    #[test]
    fn detect_non_heic_ftyp_cr3_returns_none_for_heic() {
        // CR3 uses ftyp with 'crx ' brand — must NOT be detected as HEIC
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"crx ");
        assert_ne!(detect_standard_format(&magic), Some(StandardFormat::Heic));
    }

    // ── APV detection and decode ──────────────────────────────────────────

    #[test]
    fn detect_apv_apv1_brand() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"apv1");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Apv));
    }

    #[test]
    fn detect_apv_apvx_brand() {
        let mut magic = [0u8; 12];
        magic[4..8].copy_from_slice(b"ftyp");
        magic[8..12].copy_from_slice(b"apvx");
        assert_eq!(detect_standard_format(&magic), Some(StandardFormat::Apv));
    }

    // ── SVG detection ─────────────────────────────────────────────────────

    #[test]
    fn detect_svg_xml_prefix() {
        let data = b"<?xml version=\"1.0\"?><svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(detect_standard_format(data), Some(StandardFormat::Svg));
    }

    #[test]
    fn detect_svg_bare_svg_tag() {
        let data = b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
        assert_eq!(detect_standard_format(data), Some(StandardFormat::Svg));
    }

    #[test]
    fn detect_svg_xml_without_svg_tag_returns_none() {
        // XML that contains no <svg element
        let data = b"<?xml version=\"1.0\"?><root></root>";
        assert_eq!(detect_standard_format(data), None);
    }
}
