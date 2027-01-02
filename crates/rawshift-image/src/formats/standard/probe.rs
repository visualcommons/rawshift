//! Reading the format, size, and colour space of a file from its header.

use gamut_isobmff::{IsoBmffImage, PropertyKind};

use super::decode::decoder_resolves_color;
use super::{StandardFormat, detect_standard_format};
use crate::core::Dimensions;
use crate::error::{FormatError, RawError, RawResult};

/// A cheap, header-only summary of a standard image.
///
/// Produced by [`probe_standard_image`] without decoding pixel data — useful
/// when ingest only needs dimensions and format up front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ImageProbe {
    /// The detected image format.
    pub format: StandardFormat,
    /// Pixel dimensions read from the format header.
    #[cfg_attr(
        feature = "serde",
        serde(with = "rawshift_core::image::dimensions_serde")
    )]
    pub size: Dimensions,
    /// Bits per channel, when the header exposes it cheaply (`None` otherwise).
    pub bit_depth: Option<u8>,
    /// Best-effort color description — see
    /// [`decode_standard_image`](super::decode_standard_image) for the caveats.
    pub color_space: crate::core::ColorDescription,
}

fn probe_err(format: &'static str, msg: impl Into<String>) -> RawError {
    RawError::Format(FormatError::ImageDecode {
        format,
        message: format!("probe: {}", msg.into()),
    })
}

/// Read an image's format and dimensions from its header, without decoding.
///
/// Parses only the container/codec header, so it is far cheaper than a full
/// [`decode_standard_image`](super::decode_standard_image). Works for every
/// raster format regardless of which decoder features are compiled in — except
/// JXL, whose header parser needs the `jxl-decode` feature.
///
/// The size is the stored one, before any rotation or cropping the file asks
/// for. For AVIF and HEIC it is that of the primary image, and `data` has to be
/// the whole file: the container is refused when it points past the end.
///
/// # Errors
/// Returns an error when the format is unrecognised, the header is truncated,
/// the AVIF or HEIC container is malformed or incomplete, or (for SVG/APV) the
/// format has no intrinsic raster dimensions.
pub fn probe_standard_image(data: &[u8]) -> RawResult<ImageProbe> {
    let format = detect_standard_format(data)
        .ok_or_else(|| RawError::Unsupported("unrecognized image format".to_string()))?;

    let (size, bit_depth) = match format {
        StandardFormat::Png => probe_png(data)?,
        StandardFormat::Jpeg => probe_jpeg(data)?,
        StandardFormat::Gif => probe_gif(data)?,
        StandardFormat::WebP => probe_webp(data)?,
        StandardFormat::Tiff => probe_tiff(data)?,
        StandardFormat::Avif => probe_isobmff(data, "AVIF")?,
        StandardFormat::Heic => probe_isobmff(data, "HEIC")?,
        StandardFormat::Ppm => probe_ppm(data)?,
        StandardFormat::Jxl => {
            #[cfg(feature = "jxl-decode")]
            {
                probe_jxl(data)?
            }
            #[cfg(not(feature = "jxl-decode"))]
            {
                return Err(RawError::Unsupported(
                    "probing JXL requires the `jxl-decode` feature".to_string(),
                ));
            }
        }
        StandardFormat::Svg | StandardFormat::Apv => {
            return Err(probe_err(
                format.name(),
                "format has no intrinsic raster dimensions",
            ));
        }
    };

    Ok(ImageProbe {
        format,
        size,
        bit_depth,
        color_space: probe_color(data, format),
    })
}

/// The probed size as [`Dimensions`], which are never empty.
fn probe_dims(format: &'static str, width: u32, height: u32) -> RawResult<Dimensions> {
    Dimensions::new(width, height).map_err(|e| probe_err(format, e.to_string()))
}

/// The colour space a file declares, read without decoding pixels.
///
/// Agrees with the tag [`decode_standard_image`](super::decode_standard_image)
/// puts on the decoded image. A format whose decoder is not compiled in reports
/// [`UNSPECIFIED`](crate::core::ColorDescription::UNSPECIFIED).
#[allow(unused_variables)] // `data` without a decoder that resolves colour
fn probe_color(data: &[u8], format: StandardFormat) -> crate::core::ColorDescription {
    use crate::core::ColorDescription;

    match format {
        #[cfg(feature = "jpeg-decode")]
        StandardFormat::Jpeg => rawshift_image_jpeg::probe_color(data),
        #[cfg(feature = "png-decode")]
        StandardFormat::Png => rawshift_image_png::probe_color(data),
        #[cfg(feature = "webp-decode")]
        StandardFormat::WebP => rawshift_image_webp::probe_color(data),
        #[cfg(feature = "jxl-decode")]
        StandardFormat::Jxl => rawshift_image_jxl::probe_color(data),
        #[cfg(feature = "tiff-decode")]
        StandardFormat::Tiff => rawshift_image_tiff::probe_color(data),
        #[cfg(feature = "avif-decode")]
        StandardFormat::Avif => rawshift_image_avif::probe_avif_color(data),
        #[cfg(feature = "heic-decode")]
        StandardFormat::Heic => rawshift_image_heic::probe_heic_color(data),
        format if decoder_resolves_color(format) => ColorDescription::UNSPECIFIED,
        _ => ColorDescription::SRGB,
    }
}

/// PNG: dimensions and bit depth live in the fixed-offset IHDR chunk.
fn probe_png(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 26 || &data[12..16] != b"IHDR" {
        return Err(probe_err("PNG", "missing IHDR chunk"));
    }
    let width = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let height = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    Ok((probe_dims("PNG", width, height)?, Some(data[24])))
}

/// JPEG: read the frame header (gamut-jpeg's header-only `info` — no entropy
/// decoding).
#[cfg(feature = "jpeg-decode")]
fn probe_jpeg(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    let info = gamut_jpeg::JpegDecoder::new()
        .info(data)
        .map_err(|e| probe_err("JPEG", e.to_string()))?;
    // T.81 lets a frame header leave the height to a later DNL marker, which
    // only a decode of the first scan reaches.
    let height = info
        .height
        .ok_or_else(|| probe_err("JPEG", "the frame header defers the height to a DNL marker"))?;
    Ok((
        probe_dims("JPEG", info.width, height)?,
        Some(info.precision),
    ))
}

/// JPEG: scan marker segments for a Start-Of-Frame (SOFn) marker.
///
/// Fallback for builds without gamut-jpeg (no `jpeg-decode`
/// feature): probing works for every raster format regardless of which
/// decoders are compiled in, so a hand-rolled SOF scan is kept for this
/// configuration only.
#[cfg(not(feature = "jpeg-decode"))]
fn probe_jpeg(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    let mut i = 2; // skip the SOI marker
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        // 0xFF padding and 0xFF00 stuffed bytes carry no segment.
        if marker == 0xFF {
            i += 1;
            continue;
        }
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            i += 2;
            continue;
        }
        // SOF0..SOF15, excluding DHT(C4), JPG(C8) and DAC(CC).
        if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
            if i + 9 > data.len() {
                return Err(probe_err("JPEG", "truncated SOF segment"));
            }
            let precision = data[i + 4];
            let height = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let width = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return Ok((probe_dims("JPEG", width, height)?, Some(precision)));
        }
        // Any other marker carries a big-endian u16 length (incl. the 2 length
        // bytes) — skip past it.
        if i + 4 > data.len() {
            break;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        i += 2 + len.max(2);
    }
    Err(probe_err("JPEG", "no SOF marker found"))
}

/// GIF: the Logical Screen Descriptor follows the 6-byte signature.
fn probe_gif(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 10 {
        return Err(probe_err("GIF", "truncated header"));
    }
    let width = u16::from_le_bytes([data[6], data[7]]) as u32;
    let height = u16::from_le_bytes([data[8], data[9]]) as u32;
    Ok((probe_dims("GIF", width, height)?, Some(8)))
}

/// WebP: dimensions live in the first RIFF chunk (`VP8X`, `VP8 ` or `VP8L`).
fn probe_webp(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 30 || &data[8..12] != b"WEBP" {
        return Err(probe_err("WebP", "not a RIFF/WEBP container"));
    }
    // The first chunk's payload starts at offset 20 (12 RIFF + 8 chunk header).
    match &data[12..16] {
        b"VP8X" => {
            let width = 1 + u32::from_le_bytes([data[24], data[25], data[26], 0]);
            let height = 1 + u32::from_le_bytes([data[27], data[28], data[29], 0]);
            Ok((probe_dims("WebP", width, height)?, Some(8)))
        }
        b"VP8 " => {
            // Lossy: 3-byte frame tag, 3-byte start code, then 14-bit w/h.
            let width = u16::from_le_bytes([data[26], data[27]]) as u32 & 0x3FFF;
            let height = u16::from_le_bytes([data[28], data[29]]) as u32 & 0x3FFF;
            Ok((probe_dims("WebP", width, height)?, Some(8)))
        }
        b"VP8L" => {
            // Lossless: 1 signature byte, then 14-bit (w-1) and 14-bit (h-1).
            let bits = u32::from_le_bytes([data[21], data[22], data[23], data[24]]);
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            Ok((probe_dims("WebP", width, height)?, Some(8)))
        }
        _ => Err(probe_err("WebP", "unrecognized WebP chunk")),
    }
}

/// TIFF: read `ImageWidth`/`ImageLength` from the first IFD.
fn probe_tiff(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    if data.len() < 8 {
        return Err(probe_err("TIFF", "truncated header"));
    }
    let le = match &data[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return Err(probe_err("TIFF", "bad byte-order mark")),
    };
    let rd16 = |b: &[u8]| {
        if le {
            u16::from_le_bytes([b[0], b[1]])
        } else {
            u16::from_be_bytes([b[0], b[1]])
        }
    };
    let rd32 = |b: &[u8]| {
        if le {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        }
    };

    let ifd_off = rd32(&data[4..8]) as usize;
    if ifd_off + 2 > data.len() {
        return Err(probe_err("TIFF", "IFD offset out of bounds"));
    }
    let count = rd16(&data[ifd_off..]) as usize;
    let (mut width, mut height) = (None, None);
    for entry in 0..count {
        let base = ifd_off + 2 + entry * 12;
        if base + 12 > data.len() {
            break;
        }
        let tag = rd16(&data[base..]);
        let ty = rd16(&data[base + 2..]);
        let value = &data[base + 8..base + 12];
        let scalar = match ty {
            3 => rd16(value) as u32, // SHORT
            4 => rd32(value),        // LONG
            _ => continue,
        };
        match tag {
            0x0100 => width = Some(scalar),
            0x0101 => height = Some(scalar),
            _ => {}
        }
    }
    match (width, height) {
        (Some(w), Some(h)) => Ok((probe_dims("TIFF", w, h)?, None)),
        _ => Err(probe_err("TIFF", "ImageWidth/ImageLength not found")),
    }
}

/// AVIF / HEIC: the `ispe` (image spatial extents) property of the primary item,
/// which is the stored size, before any rotation, mirroring, or cropping.
fn probe_isobmff(data: &[u8], format: &'static str) -> RawResult<(Dimensions, Option<u8>)> {
    let image = IsoBmffImage::parse(data).map_err(|e| probe_err(format, e.to_string()))?;
    let primary = image
        .items
        .iter()
        .find(|item| item.id == image.primary_item_id)
        .ok_or_else(|| probe_err(format, "the primary item does not exist"))?;
    let (width, height) = primary
        .properties
        .iter()
        .find_map(|property| match *property.kind {
            PropertyKind::ImageSpatialExtents { width, height } => Some((width, height)),
            _ => None,
        })
        .ok_or_else(|| probe_err(format, "the primary item has no `ispe` property"))?;
    Ok((probe_dims(format, width, height)?, None))
}

/// PPM / PGM / PBM (Netpbm): a whitespace-separated ASCII header.
fn probe_ppm(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    // After the 2-byte magic ("P1".."P6"), read ASCII tokens separated by
    // whitespace: width, height, and (except for bitmaps) maxval. A '#' starts
    // a comment that runs to end-of-line.
    let mut tokens: Vec<&[u8]> = Vec::new();
    let mut i = 2;
    while i < data.len() && tokens.len() < 3 {
        match data[i] {
            b'#' => {
                while i < data.len() && data[i] != b'\n' {
                    i += 1;
                }
            }
            b if b.is_ascii_whitespace() => i += 1,
            _ => {
                let start = i;
                while i < data.len() && !data[i].is_ascii_whitespace() && data[i] != b'#' {
                    i += 1;
                }
                tokens.push(&data[start..i]);
            }
        }
    }
    let parse =
        |t: &[u8]| -> Option<u32> { std::str::from_utf8(t).ok().and_then(|s| s.parse().ok()) };
    let width = tokens.first().and_then(|&t| parse(t));
    let height = tokens.get(1).and_then(|&t| parse(t));
    match (width, height) {
        (Some(w), Some(h)) => {
            // A maxval above 255 means 16-bit samples.
            let bits = tokens
                .get(2)
                .and_then(|&t| parse(t))
                .map(|maxval| if maxval > 255 { 16u8 } else { 8 });
            Ok((probe_dims("PPM", w, h)?, bits))
        }
        _ => Err(probe_err("PPM", "could not read width/height")),
    }
}

/// JXL: parse just enough of the stream to read the image header
/// (gamut-jxl's header-only `JxlDecoder::info` — no pixels are decoded).
#[cfg(feature = "jxl-decode")]
fn probe_jxl(data: &[u8]) -> RawResult<(Dimensions, Option<u8>)> {
    let info = gamut_jxl::JxlDecoder::new()
        .info(data)
        .map_err(|e| probe_err("JXL", e.to_string()))?;
    // `bits_per_sample` is the stream's declared integer precision (or a float
    // format's total width); anything over 255 bits cannot occur in practice.
    Ok((info.dimensions, u8::try_from(info.bits_per_sample).ok()))
}

#[cfg(test)]
mod tests {
    use gamut_isobmff::{Item, Property, TopLevelBox, TopLevelPosition};

    use super::*;

    /// The container formats, each with its brand and its coded item type.
    const ISOBMFF: [(StandardFormat, [u8; 4], [u8; 4]); 2] = [
        (StandardFormat::Avif, *b"avif", *b"av01"),
        (StandardFormat::Heic, *b"heic", *b"hvc1"),
    ];

    /// The bytes of an `ispe` box after its size field.
    fn stray_ispe(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"ispe\0\0\0\0".to_vec();
        bytes.extend(width.to_be_bytes());
        bytes.extend(height.to_be_bytes());
        bytes
    }

    fn ispe(width: u32, height: u32) -> Property {
        Property::new(false, PropertyKind::ImageSpatialExtents { width, height })
    }

    fn container(brand: [u8; 4], primary: u32, items: Vec<Item>) -> IsoBmffImage {
        IsoBmffImage::new(brand, vec![brand, *b"mif1"], primary, items)
    }

    fn assert_probes(image: &IsoBmffImage, format: StandardFormat, width: u32, height: u32) {
        let probe = probe_standard_image(&image.to_bytes().unwrap()).unwrap();
        assert_eq!(probe.format, format);
        assert_eq!(probe.size, Dimensions::new(width, height).unwrap());
    }

    #[test]
    fn probe_isobmff_ignores_ispe_in_picture_data() {
        for (format, brand, codec) in ISOBMFF {
            let item = Item::new(1, codec)
                .with_properties(vec![ispe(640, 480)])
                .with_payload(stray_ispe(2_092_295_304, 1_179_315_373));
            assert_probes(&container(brand, 1, vec![item]), format, 640, 480);
        }
    }

    #[test]
    fn probe_isobmff_ignores_ispe_in_unknown_boxes() {
        for (format, brand, codec) in ISOBMFF {
            for position in [TopLevelPosition::AfterFtyp, TopLevelPosition::Trailing] {
                let item = Item::new(1, codec)
                    .with_properties(vec![ispe(640, 480)])
                    .with_payload(vec![0; 8]);
                let vendor =
                    TopLevelBox::uuid([7; 16], stray_ispe(4000, 3000)).with_position(position);
                let image = container(brand, 1, vec![item]).with_top_level_boxes(vec![vendor]);
                assert_probes(&image, format, 640, 480);
            }
        }
    }

    #[test]
    fn probe_isobmff_reads_the_primary_item_not_the_largest() {
        for (format, brand, codec) in ISOBMFF {
            let item = |id, width, height| {
                Item::new(id, codec)
                    .with_properties(vec![ispe(width, height)])
                    .with_payload(vec![0; 8])
            };
            let items = vec![item(1, 4000, 3000), item(2, 640, 480), item(3, 160, 120)];
            assert_probes(&container(brand, 2, items), format, 640, 480);
        }
    }

    #[test]
    fn probe_isobmff_reports_the_size_before_rotation() {
        for (format, brand, codec) in ISOBMFF {
            let rotation = Property::new(true, PropertyKind::Rotation(1));
            let item = Item::new(1, codec)
                .with_properties(vec![ispe(640, 480), rotation])
                .with_payload(vec![0; 8]);
            assert_probes(&container(brand, 1, vec![item]), format, 640, 480);
        }
    }

    #[test]
    fn probe_isobmff_refuses_a_container_without_a_primary_size() {
        for (_, brand, codec) in ISOBMFF {
            let sized = Item::new(1, codec)
                .with_properties(vec![ispe(640, 480)])
                .with_payload(vec![0; 8]);
            let unsized_item = Item::new(2, codec).with_payload(vec![0; 8]);
            let bytes = container(brand, 2, vec![sized, unsized_item])
                .to_bytes()
                .unwrap();
            let err = probe_standard_image(&bytes).unwrap_err();
            assert!(err.to_string().contains("no `ispe`"), "got: {err}");

            // `pitm` names an item that `iinf` does not list.
            let mut dangling = bytes.clone();
            let pitm = dangling.windows(4).position(|w| w == b"pitm").unwrap();
            dangling[pitm + 9] = 9;
            let err = probe_standard_image(&dangling).unwrap_err();
            assert!(err.to_string().contains("does not exist"), "got: {err}");

            let err = probe_standard_image(&bytes[..bytes.len() - 1]).unwrap_err();
            assert!(matches!(err, RawError::Format(_)), "got: {err}");
        }
    }

    #[test]
    fn probe_png_reads_ihdr() {
        // 8-byte signature + IHDR chunk header + 13-byte IHDR data.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        png.extend_from_slice(&[8, 2, 0, 0, 0]); // bit depth 8, color type 2 (RGB)
        let probe = probe_standard_image(&png).expect("probe PNG");
        assert_eq!(probe.format, StandardFormat::Png);
        assert_eq!(probe.size, Dimensions::new(640, 480).unwrap());
        assert_eq!(probe.bit_depth, Some(8));
    }

    #[test]
    fn probe_rejects_an_empty_image() {
        let mut gif = Vec::from(*b"GIF89a");
        gif.extend_from_slice(&[0, 0, 200, 0, 0, 0, 0]); // 0x200
        let err = probe_standard_image(&gif).unwrap_err();
        assert!(matches!(err, RawError::Format(_)), "got: {err}");
    }

    #[test]
    fn probe_gif_reads_screen_descriptor() {
        let mut gif = Vec::from(*b"GIF89a");
        gif.extend_from_slice(&320u16.to_le_bytes());
        gif.extend_from_slice(&200u16.to_le_bytes());
        gif.extend_from_slice(&[0, 0, 0]);
        let probe = probe_standard_image(&gif).expect("probe GIF");
        assert_eq!(probe.size, Dimensions::new(320, 200).unwrap());
    }

    #[test]
    fn probe_rejects_garbage() {
        assert!(probe_standard_image(b"not an image at all").is_err());
    }
}
