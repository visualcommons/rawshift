# Canon CR2

## Scope

Canon EOS and PowerShot RAW from about 2004 until CR3 replaced it, including
sRaw, mRaw, and Dual Pixel RAW. The reference work is Laurent Clévy's
[CR2 page][cr2-page].

The older 1D and 1Ds `.tif` files and the D2000 use a different arrangement. See
`decodeOldFormat` in [rawspeed]. CRW and CR3 have [their](../canon-crw/README.md)
[own](../canon-cr3/README.md) pages.

## Container

A TIFF file with a Canon signature after the TIFF header [cr2-page]:

| Offset | Size | Content |
| --- | --- | --- |
| `0x00` | 8 | TIFF header, IFD0 usually at `0x10` |
| `0x08` | 2 | `CR` |
| `0x0a` | 2 | Major version 2, minor version 0 |
| `0x0c` | 4 | Offset of the RAW IFD (IFD3) |

| IFD | Content |
| --- | --- |
| 0 | Reduced JPEG, Exif, and MakerNote |
| 1 | JPEG thumbnail |
| 2 | Small RGB image, usually uncompressed |
| 3 | Sensor data |

Tags of IFD3:

| Tag | Meaning |
| --- | --- |
| `0x0103` | Compression, always 6 |
| `0x0111` / `0x0117` | Offset / size of the sensor data |
| `0xc640` | Slices, u16[3], [described below](#slices) |
| `0xc6c5` | Image kind: 1 for RAW, 4 for sRaw on the 40D |
| `0xc5e0` | Colours of the first 2x2 block of the sensor, masked borders included: 1 RGGB, 2 BGGR, 3 GBRG, 4 GRBG ([ExifTool], `Exif.pm`) |
| `0xc5d8` | Unknown, see `CR2-1` |

**IFD3 may have no `ImageWidth` or `ImageLength`.** Clévy's tag list for older
bodies has neither, while his EOS 5D Mark IV dump has both. The published EOS 5D Mark II
file has neither, and the EOS 80D file has both.

**The sensor need not start with red.** The EOS 5D Mark II has 3 in `0xc5e0`, and the
samples agree: its greens are the first and the last pixel of the block. The EOS 80D
has 1.

Where the size is missing, the sources are the lossless JPEG frame header and
MakerNote `0x00e0` (SensorInfo), a u16 array holding the sensor width (index 1) and
height (2), the borders of the image area (5 to 8), and the borders of the masked area
used for black (9 to 12).

The borders are left, top, right, and bottom. The last two are inside the area, so its
width is right - left + 1. The area may start on an odd row: row 19 on the EOS 20D and
350D, 23 on the 400D, 450D, 1000D, and 1100D, and 39 on the 5D. The colour pattern of
`0xc5e0` counts from the corner of the sensor, not of the area. [LibRaw] starts the area
one row later there, so that the area starts with a whole 2x2 block.

White balance, black, and white are in MakerNote `0x4001` (ColorData). Its layout
has many versions, told apart by element count and a version field. [ExifTool]
documents each one, and `Cr2Decoder.cpp` in [rawspeed] maps versions to offsets. It is
u16 values, but the PowerShot and EOS M files with versions -3 and -4 declare it as
undefined bytes.

### Levels

- **Black** is four values. [LibRaw] takes them as red, the green of the red rows, the
  green of the blue rows, and blue. Only LibRaw's [`canon.cpp`][LibRaw-canon] reads them in
  the two oldest layouts, and the masked pixels agree. In the layout of 582 values (EOS 20D
  and 350D) they start at index `0xa6`: 128, 128, 128, and 127 in a 20D file, and 256, 256,
  257, and 257 in a 350D file. The other layout has 653 values (EOS-1D Mark II and 1Ds
  Mark II).
- **The PowerShot G9 has no ColorData.** ExifTool and LibRaw find only white balance in its
  MakerNote, and LibRaw measures its black from the masked pixels. See `CR2-7`.
- **The masked pixels are at the black level**, which gives it where the file states none.
  This was measured on 93 files of [raw.pixls.us][pixls], one for each body name, all CC0. The G9
  states no black, and the other 92 do:
  - The outer half of the columns left of the picture is within 2.3 of the stated black in 90
    files. In the other two, of the EOS-1D Mark III (2037) and the PowerShot G11 (2755), some of
    these columns are far brighter. The inner half is not safe: light reaches the last 16 of the
    64 columns of the G9.
  - 15 files, all but one from PowerShots, state a masked area in SensorInfo. In nine of them it
    is at most 16 rows above the picture. In the G9 and five others it is taller: four columns
    wide, or 42 in an EOS-1D Mark II N. It is within 1 of the stated black in those five.
  - In the G9, the stated area is columns 38 to 41, with a mean of 127.9. LibRaw 0.22.3
    reports 128, from a region of its own table.
- **White** is one or two values after black, `NormalWhiteLevel` and
  `SpecularWhiteLevel` in ExifTool. [rawspeed] scales the picture to the second, and
  LibRaw reports it as the end of the linear range. Sensors go on above it: the EOS 80D
  sample states 11892 and has clipped pixels at 16383. The versions 1 to 3 and the
  layouts before them state no white. In version -3, only `SpecularWhiteLevel` is known.
- **Scale:** the levels are on the scale of 14 bits, also in a 12-bit file. The
  exceptions are black in version -3, in version 1, and in the layouts of 582 and 653
  values, which is on the scale of the samples. The 12-bit files
  [listed below](#rawshift-today) show this: scaled so, black is within 2 of the mean of their masked columns. The
  PowerShot S120 is left out, because its left border holds some light.

## Sensor data

A single standard lossless JPEG (ITU-T T.81), with 2 or 4 components and usually
14 bits. Components are neighbouring pixels in a row, so the sensor width is the
frame width times the component count. Most bodies before the 50D have two
components and most later ones have four, but the EOS-1D X and 6D have two.

On the EOS 5D Mark IV one JPEG line holds two sensor rows. So frame height is not
always sensor height.

### Slices

The decoded sample stream does not run across the whole sensor. The sensor is cut
into vertical slices, and the stream holds all rows of the first slice, then all
rows of the next one.

`0xc640` is `[n, w, last]`: `n` slices of width `w`, then one of width `last`. The
450D has `[2, 1440, 1432]`, three slices totalling 4312. Without the tag, as on the
20D, there is one slice. [rawspeed] also reads `[0, 0, w]` as one slice.

Slice boundaries need not line up with JPEG rows. Reassembly runs on the sample
stream, after prediction.

### sRaw and mRaw

Three components, 15 bits, holding YCbCr with subsampled chroma: 4:2:2 for sRaw
(called sRaw2 on later bodies) and 4:2:0 for mRaw (sRaw1). The data is already
demosaiced. Conversion to RGB varies by body: see `Cr2sRawInterpolator.cpp` in
[rawspeed], and the sRaw section of [cr2-page].

### Dual Pixel RAW

EOS 5D Mark IV files gain a fourth IFD with the same structure as IFD3. IFD3 holds
the sum of both photodiodes and IFD4 holds one of them, so the other is the
difference. Clévy credits this observation to Anton Reiser. Ignoring IFD4 gives
the normal picture.

## rawshift today

As of [rawshift#176], in `crates/rawshift-image-cr2/src/decoder.rs`:

- Decodes files with one, two, or four components, taking them as neighbouring
  pixels of a row, and applies `0xc640`. `[0, 0, w]` counts as one slice.
- Reads the raw data from IFD3 only. The size comes from `ImageWidth` and
  `ImageLength` if they match the number of samples in the JPEG frame, and
  otherwise from the slices or the frame header. The bit depth is the frame's.
- Returns `Unsupported` for sRaw, mRaw, and a compression other than 6, after
  reading their metadata. With another compression, IFD3 must state the size.
- Takes the image area from SensorInfo, exactly as stated. Without it, or if it does not
  fit the sensor, the area is the full sensor.
- Takes black and white from ColorData, with `SpecularWhiteLevel` as white. One that states no
  white has the highest value of its bit depth.
- Measures black while decoding if the file states no known one ([rawshift#191]). It is the
  mean of the masked area of SensorInfo, or else of the outer half of the columns left of the
  picture, for all four colours. A region of less than 2 columns or 256 rows, or one whose
  columns and rows are not at one level, is not used. Without a region, black is 0. Only the
  G9 file listed below needs this.
- Does not apply the aspect ratio set in the camera (MakerNote `0x009a`).
- Takes the colour pattern from `0xc5e0`, or RGGB without it.
- Ignores IFD4 of Dual Pixel files.

The sensor values of an EOS 5D Mark II (four components) and an EOS 80D (two components)
file match [LibRaw] 0.22.3. An sRaw1 file of the EOS 5D Mark II opens and is refused.

The levels and image areas of the EOS 5D Mark II and 80D files are tested against ExifTool
and LibRaw 0.22.3. For 25 more files the values were compared once, and are not tested,
because the files are not published as fixtures. The areas are the borders that ExifTool
reads, and black and white equal its values, scaled as above. It reads no levels for
versions 2 and 3 and the layouts of 582 and 653 values, whose black equals LibRaw's
instead. The files are entries of [raw.pixls.us][pixls], CC0 unless noted:

| Version | Bodies (entry) |
| --- | --- |
| None, 582 values | EOS 20D (1018), 350D (1230) |
| None, 653 values | EOS-1Ds Mark II (135, CC BY-NC-SA) |
| 1 | EOS 5D (1346), 400D (1764), EOS-1D Mark II N (1781) |
| 2, 3 | EOS-1D Mark III (2037), 40D (2101) |
| 5 | EOS 450D (1353), 1000D (1616) |
| 6, 7 | EOS 50D (1792), 500D (911), 7D (131) |
| 9 | EOS 1100D (1744) |
| 10 | EOS M (1224), 600D (1280) |
| 11 | EOS 750D (1982) |
| 14, 15 | EOS 1300D (1555), 200D (2428) |
| -3 | PowerShot G1 X (1588), S120 (1694), S95 (1742), G12 (1767) |
| -4 | EOS M100 (3531) |
| No ColorData | PowerShot G9 (760): area, and black measured as 128 |

Versions 4 and 12 follow the sources alone. The EOS 80D has version 13.

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| CR2-1 | What do `0xc5d8`, `0xc5d9`, and `0xc6dc` mean? | Open | Values are nearly constant and no decoder needs them. `0xc5e0` was in this question and is the colour pattern. `0xc6dc` looks like IFD2 dimensions and borders. |
| CR2-2 | What is `0xc6dd` in Dual Pixel files? | Open | 256 u16 values in IFD4. Not needed for the normal picture. |
| CR2-3 | Is there a rule for the per-body sRaw conversion? | Open | rawspeed selects a variant by model. A metadata field that predicts it is not known. |
| CR2-4 | Do all bodies store the ColorData levels at 14-bit scale? | Resolved | No, see [Levels](#levels). Settled with the masked pixels of 12-bit files. |
| CR2-6 | Do the four black levels follow the colours or the positions of the first 2x2 block? | Open | [LibRaw] assigns them by colour and [rawspeed] by position. It matters only where the sensor does not start with red. The values differ by at most 3 in the files seen of such bodies, and the masked pixels of the EOS 5D Mark II and 7D do not decide it. rawshift follows LibRaw. |
| CR2-7 | Does the MakerNote of the PowerShot G9 state black? | Open | Tag `0x002a`, which neither ExifTool nor LibRaw reads, holds 128 six times from byte `0x1a0` of its value, as 32-bit numbers, in the file [listed above](#rawshift-today), and the mean of its masked columns is 128 to 129. One file does not show that it is the black level. |
| CR2-5 | How is Original Decision Data (`0x0083`) computed? | Out of scope | It authenticates files and does not affect the image. |

## Sources

- [cr2-page]: Laurent Clévy, "Inside the Canon RAW format version 2", version 0.8,
  9 January 2019, CC BY-NC-SA 4.0. His decoder is [libcraw2], at `54caceb`.
- [ExifTool], Phil Harvey and contributors: `Canon.pm` and `Exif.pm`, at
  `e326221`.
- [LibRaw], LibRaw LLC: `src/metadata/canon.cpp`, `src/metadata/identify.cpp`, and
  `src/utils/open.cpp`, at `a8f6488`.
- [rawspeed], the darktable project: `Cr2Decoder.cpp`, `Cr2Decompressor.h`, and
  `Cr2sRawInterpolator.cpp`, at `e45d109`.

[cr2-page]: http://lclevy.free.fr/cr2/
[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/Canon.pm
[libcraw2]: https://github.com/lclevy/libcraw2/tree/54caceb6aa3ec8aff1ae3102a498cb5438a75d74
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/src/librawspeed
[rawshift#176]: https://github.com/visualcommons/rawshift/issues/176
[rawshift#191]: https://github.com/visualcommons/rawshift/issues/191
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[LibRaw-canon]: https://github.com/LibRaw/LibRaw/blob/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src/metadata/canon.cpp#L1148-L1165
[pixls]: https://raw.pixls.us/
