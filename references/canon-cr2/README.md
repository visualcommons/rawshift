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

White balance, black, and white are in MakerNote `0x4001` (ColorData). Its layout
has many versions, told apart by element count and a version field. [ExifTool]
documents each one, and `Cr2Decoder.cpp` in [rawspeed] maps versions to offsets.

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

As of [rawshift#88], in `crates/rawshift-image-cr2/src/decoder.rs`:

- Decodes files with one, two, or four components, taking them as neighbouring
  pixels of a row, and applies `0xc640`. `[0, 0, w]` counts as one slice.
- Reads the raw data from IFD3 only. The size comes from `ImageWidth` and
  `ImageLength` if they match the number of samples in the JPEG frame, and
  otherwise from the slices or the frame header. The bit depth is the frame's.
- Returns `Unsupported` for sRaw, mRaw, and a compression other than 6, after
  reading their metadata. With another compression, IFD3 must state the size.
- Does not read SensorInfo or ColorData. The picture includes the masked borders,
  and black is 0 without a DNG tag.
- Takes the colour pattern from `0xc5e0`, or RGGB without it.
- Ignores IFD4 of Dual Pixel files.

The sensor values of an EOS 5D Mark II (four components) and an EOS 80D (two components)
file match [LibRaw] 0.22.3. An sRaw1 file of the EOS 5D Mark II opens and is refused.
The levels and the image area are [rawshift#176].

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| CR2-1 | What do `0xc5d8`, `0xc5d9`, and `0xc6dc` mean? | Open | Values are nearly constant and no decoder needs them. `0xc5e0` was in this question and is the colour pattern. `0xc6dc` looks like IFD2 dimensions and borders. |
| CR2-2 | What is `0xc6dd` in Dual Pixel files? | Open | 256 u16 values in IFD4. Not needed for the normal picture. |
| CR2-3 | Is there a rule for the per-body sRaw conversion? | Open | rawspeed selects a variant by model. A metadata field that predicts it is not known. |
| CR2-4 | Do all bodies store the ColorData levels at 14-bit scale? | Open | rawspeed rescales some versions for 12-bit bodies. Compare with masked pixels in 12-bit samples. |
| CR2-5 | How is Original Decision Data (`0x0083`) computed? | Out of scope | It authenticates files and does not affect the image. |

## Sources

- [cr2-page]: Laurent Clévy, "Inside the Canon RAW format version 2", version 0.8,
  9 January 2019, CC BY-NC-SA 4.0. His decoder is [libcraw2], at `54caceb`.
- [ExifTool], Phil Harvey and contributors: `Canon.pm` and `Exif.pm`, at
  `e326221`.
- [rawspeed], the darktable project: `Cr2Decoder.cpp`, `Cr2Decompressor.h`, and
  `Cr2sRawInterpolator.cpp`, at `e45d109`.

[cr2-page]: http://lclevy.free.fr/cr2/
[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/Canon.pm
[libcraw2]: https://github.com/lclevy/libcraw2/tree/54caceb6aa3ec8aff1ae3102a498cb5438a75d74
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/src/librawspeed
[rawshift#88]: https://github.com/visualcommons/rawshift/issues/88
[rawshift#176]: https://github.com/visualcommons/rawshift/issues/176
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/0.22.3
