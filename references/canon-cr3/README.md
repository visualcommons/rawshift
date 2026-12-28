# Canon CR3

## Scope

Canon RAW since the EOS M50 (2018): lossless RAW, lossy C-RAW, RAW burst, and Dual
Pixel RAW. The sensor codec is called CRX. The reference work is Laurent Clévy's
[canon_cr3], with contributions by Phil Harvey, Alexey Danilchenko, Daniel
Vogelbacher, Mark Reid, and others.

Canon's RAW video (`.crm`) shares the codec and is excluded. HDR PQ files keep
their picture in HEVC, a standard codec that belongs to gamut.

## Container

ISOBMFF with major brand `crx `. Canon's additions sit in `uuid` boxes:

| Location | UUID prefix | Content |
| --- | --- | --- |
| `moov` | `85c0b687` | Canon metadata, below |
| Top level | `be7acfcb` | XMP |
| Top level | `eaf42b5e` | `PRVW`, a JPEG preview, usually 1620 x 1080 |

Boxes within the `85c0b687` box:

| Box | Content |
| --- | --- |
| `CNCV` | Compressor version string, such as `CanonCR3_001` |
| `CTBO` | Offsets and sizes of the top-level boxes |
| `CMT1` to `CMT4` | Complete TIFF files: IFD0, Exif, MakerNote, GPS |
| `THMB` | JPEG thumbnail |

Tracks, in a typical file:

| Track | Content |
| --- | --- |
| 1 | Full-size JPEG |
| 2 | Reduced CRX image |
| 3 | Full-size CRX image |
| 4 | `CTMD`, timed metadata; its records are little-endian |
| 5 | Dual Pixel data, where present |

The sample entry of a CRX track is `CRAW`, and it contains:

- **`CMP1`**, the codec configuration: version (`0x100` or `0x200`), image size, tile
  size, bit depth, plane count, CFA order (0 RGGB, 1 GRBG, 2 GBRG, 3 BGGR), encoding
  type, wavelet level count, and the size of the header at the start of the data.
- **`CDI1`**, which holds **`IAD1`**, the sensor geometry: the crop and the masked border
  areas. Coordinates are inclusive. The crop is four 16-bit values from byte 16: left,
  top, right, and bottom. [canon_cr3] lists the other fields.

The size in the sample entry itself is that of the picture, and not of the sensor: 5472 x
3648 for the EOS R6, whose sensor has 5568 x 3708 samples in `CMP1`.

### Image area

MakerNote SensorInfo (tag `0x00e0`, in `CMT3`) states the picture as in a
[CR2](../canon-cr2/README.md). In all 86 files [listed below](#rawshift-today) it equals
the crop in `IAD1`, also in the 20 of them in 1.6x crop mode, and it fits the sensor.

`IAD1` also has an active area, from byte 40, which is a little larger. [canon_cr3] warns that
it can reach past the sensor in crop mode. It does in the files of the EOS R5: the last row is
3513, and the sensor has 3510 rows. rawshift does not read it.

### Levels

ColorData, MakerNote tag `0x4001`, is not in `CMT3`. It is in the `CTMD` track, which
[canon_cr3] describes: a list of little-endian records, each with its size (4 bytes), its
type (2 bytes), 6 more bytes, and the content. The content of types 7, 8, and 9 is a list
of its own: a size (4 bytes), a tag (4 bytes), and a TIFF stream. Under the tag `0x927c`,
IFD0 of the stream is a MakerNote, and the one in type 8 holds ColorData.

The values have the meaning they have in a [CR2](../canon-cr2/README.md#levels), on the
scale of 14 bits. The indices are those of 16-bit values:

| Version | Black | White (`SpecularWhiteLevel`) | Known from |
| --- | --- | --- | --- |
| 16 to 19 | `0x149` | `0x31d` | [ExifTool], and files of each version |
| 32, 33 | `0x157` | `0x32b` | [ExifTool], and files of each version |
| 34, 48 | `0x16b` | `0x281` | [ExifTool], and files of each version |
| 64 to 66 | `0x17f` | `0x295` | [ExifTool], and files of each version |
| 67 | `0x17f` | `0x295` | [ExifTool] alone, for the EOS R8 Mark II |

[LibRaw] reads the black of a second copy further on, which has the same values in the files
seen. LibRaw 0.22.3 misreads versions 65 and 66: it reports a black of 0, 33, 71, and 107 and
a white of 153 for an EOS R50 V file, where ExifTool 13.68 and rawshift find 512 and 11708.

## Sensor data

The image is split into tiles, each tile into four planes (one per CFA position),
and each plane into subbands. A header at the start of the track data lists all of
them as nested marker records, each with its size:

| Level | Version `0x100` | Version `0x200` |
| --- | --- | --- |
| Tile | `ff01` | `ff11` |
| Plane | `ff02` | `ff12` |
| Subband | `ff03` | `ff13` |

A record is the marker, the length of its body (2 bytes), and the body. The body starts
with the size of the data (4 bytes), and the data of all subbands follow the header in the
same order. The rest of the body, big-endian, from [LibRaw] and the files:

| Record | Rest of the body |
| --- | --- |
| `ff01`, 8 bytes | Tile index (16 bits), 0 |
| `ff11`, 16 bytes | Tile index (16 bits), `0x4000`, size of the quantiser map (32 bits), padding after it (16 bits), 0 |
| `ff02`, `ff12`, 8 bytes | From the top: plane index (4 bits), whether the lowest subband is predicted (1 bit), number of bits dropped (2 bits), 0 |
| `ff03`, 8 bytes | From the top: subband index (4 bits), whether each row has a quantiser (1 bit), quantiser (8 bits), unused bytes at the end (19 bits) |
| `ff13`, 16 bytes | Subband index (4 bits) and 12 bits of 0, factor (16 bits), base (32 bits), unused bytes at the end (16 bits), 0 |

In every file seen the lowest subband is predicted, no bits are dropped, no row has its own
quantiser, and there is one row of tiles. [LibRaw] refuses a tile of fewer than 22 columns or
rows in a plane, the last one included, which is 44 in the image. rawshift does the same.
Files of bodies up to DIGIC 8 have two tiles, or one in the crop mode of the EOS RP. Files of
later bodies have one.

| Mode | Encoding type | Wavelet levels | Subbands per plane |
| --- | --- | --- | --- |
| RAW (lossless) | 0 | 0 | 1 |
| C-RAW (lossy) | 0 | 3 | 10 |
| RAW burst | 3 | see `CMP1` | see `CMP1` |

RAW has version `0x100`. C-RAW has it up to DIGIC 8, and `0x200` on later bodies.

A sample is the decoded value plus half of the range, clamped to the range. The planes are
red, the green of the red rows, the green of the blue rows, and blue.

### Entropy coding

Each subband is one stream of bits, MSB-first, without stuffing. The coder is adaptive
Golomb-Rice with a run mode and median prediction. It resembles JPEG-LS (ITU-T T.87) but
is not compatible with it. From [LibRaw], and written here as rawshift implements it:

- **Codes.** A code is a number of zeros, a one, and the lowest `k` bits. After 41 zeros
  or more, the value follows in 21 bits instead. Its lowest bit is the sign: 0, -1, 1, -2.
- **Parameter.** `k` starts at 0 and is at most 15. It changes after each code: down by one
  if the code is below half of 2^k, up by one if the code divided by 2^k is above 2, and up
  by one more if that is above 5.
- **Prediction** in the lowest subband, and in RAW, is the median edge predictor of T.87.
  The neighbours before the first column repeat the value above it, and all are 0 above the
  first row. From the second row on, and except in the last column, `k` follows the mean of the
  code and twice the difference between the value above and the one on its right.
- **Runs** start where the values on the left, above, and above on the right are equal, but
  not in the last column. Their lengths are coded as in T.87 A.7.1, with its table J, and
  one run state serves the subband. The value after a run is predicted from above.
- **The other subbands** have no prediction, and only zeros start a run. The value after a
  run is not zero, so its code is one less. After each code, `k` goes up by one more if it is
  lower by more than one than it was after the next column in the row above.

### Wavelet

The transform is the reversible 5/3 filter of JPEG 2000 (ITU-T T.800, Annex F), and the
subbands go from the coarsest level to the finest. Within a level, the one with high
horizontal frequencies comes before the one with high vertical frequencies, and the one with
both is last.

A tile decodes by itself, because its subbands reach over the border to the next tile:

- With a tile on the left, the subbands of high horizontal frequencies start one column
  earlier, with the coefficient before the border.
- With a tile on the right, a level that makes `n` columns has `n / 2 + 1` of each kind,
  rounded down. Except on the coarsest level, an even number of low ones grows by one, since
  the level below makes an odd number of columns.

This rule is an inference that yields the same sizes as the table in [LibRaw] for every
remainder of the width, and files with two tiles confirm it for the widths they have.

### Quantisation

A quantiser `q` has the step `s[q mod 6] * 2^(q div 6) / 64`, rounded down, with `s` = 40,
45, 51, 57, 64, 72. HEVC scales its coefficients with the same six numbers (ITU-T H.265,
8.6.4.2).

The rest is from `crx.cpp` in [LibRaw]. The C-RAW files in the fixtures decode with it, but
whether they reach the codes of 8 bits or the limit of `0x168000` was not checked:

- **Version `0x100`:** a coefficient is multiplied by the step of its subband, or by 1 if
  that is 0.
- **Version `0x200`:** each tile starts with a map that has one quantiser for 8 columns and 2
  rows of a plane, less an offset of 4. It is coded like the lowest subband, but without
  runs, with `k` up to 7, and with 8 bits after 23 zeros. The finest level uses each row of
  the map, and the two coarser ones the mean of two and of four. A coefficient is multiplied
  by `base + step * factor / 8`, from 1 to `0x168000`.

### Dual Pixel RAW

A Dual Pixel file has two CRX tracks of the size of the sensor. The first is the normal
picture, and [LibRaw] and rawshift decode it. In the middle of six such files (EOS R, R5,
R7, R6 Mark II, and R8), at least 99.99% of the samples of the second are no higher than those
of the first, with the same black level. So the second appears to hold one of the two
photodiodes, and the first their sum, as in a [CR2](../canon-cr2/README.md#dual-pixel-raw).

### RAW burst

**Encoding type 3** stores a luma-like plane and difference planes in place of CFA planes.
[LibRaw] converts them back to RGGB after decoding. The files hold several frames, as
several samples of one track. No published sample was found.

`crx.cpp` in [LibRaw], written by Alexey Danilchenko in 2018 and 2019, is the
original open decoder. [canon_cr3] describes the same stream in prose, and relates
it to Canon's patent application US 2016/0323602 A1.

## rawshift today

As of [rawshift#157], in `crates/rawshift-image-cr3/src/decoder.rs` and `src/crx/`:

- Decodes RAW and C-RAW of both versions, in full-frame and crop modes, and the first of
  the two pictures of a Dual Pixel file. Of a track with several frames it takes the first.
- Takes the size of the sensor, bit depth, and colour pattern from `CMP1`, and the picture from
  SensorInfo, or else from `IAD1`, or else the full sensor.
- Takes black and white from ColorData. A file without a known one has black 0 and the
  highest value of its bit depth.
- Returns `Unsupported` for what no file has confirmed: encoding types other than 0, which
  include RAW burst; other versions; samples of other than 14 bits; one plane;
  other numbers of wavelet levels; several rows of tiles; several tiles in version `0x200`;
  dropped bits; a quantiser for each row; and other values in the fields of a record that
  are the same in every file. A record with the wrong marker, length, or index is malformed.
- Does not apply the aspect ratio set in the camera.
- Has no thumbnail.

The sensor values of the four files in the fixtures (EOS M50 RAW and C-RAW, EOS R6 RAW, and
C-RAW in crop mode) are tested against [LibRaw] 0.22.3.

86 more files were compared once with LibRaw 0.22.3, and are not tested, because the
files are not published as fixtures. Two of them are also fixtures. All sensor values are
equal. So are the levels, except for the six files of versions 65 and 66, whose levels equal
those of ExifTool 13.68 instead. So are the areas, except for four files with another aspect
ratio, which only LibRaw applies. The files are entries of [raw.pixls.us][pixls]:

| ColorData | Bodies | RAW | C-RAW |
| --- | --- | --- | --- |
| 16 | EOS M50, Kiss M | 3332 | 2663, 4656 |
| 17 | EOS R | 4515; Dual Pixel 4643; crop 4668; both 4667 | 4543; Dual Pixel 4611; crop 4664; both 4663 |
| 18 | PowerShot SX70 HS | 3276, 3278, 3279 | 3280, 3282 |
| 18 | EOS 250D, 200D II, Rebel SL3 | 3387, 5869 | 3383, 3738 |
| 18 | EOS RP | 4674; crop 4673 | 4672; crop 4671 |
| 19 | PowerShot G5 X Mark II, G7 X Mark III | 3510, 6053 | 3506, 6054 |
| 19 | EOS M6 Mark II, 90D | 3713, 4649 | 3714, 4650 |
| 19 | EOS M50 Mark II, 850D | 4430, 4867, 4868 | |
| 19 | EOS M200, R100 | 8469, 7896 | 8470, 7897 |
| 32 | EOS-1D X Mark III | 4655 | 4654 |
| 33 | EOS R5 | 4694; Dual Pixel 4693; crop 4692; both 4691 | 4698; Dual Pixel 4697; crop 4696; both 4695 |
| 33 | EOS R6 | crop 4661 | 4660; crop 4659 |
| 34 | EOS R3 | 5051 | |
| 48 | EOS R7 | 5633; Dual Pixel 5636 | 5634; Dual Pixel 5635 |
| 48 | EOS R10, R50 | 5871, 5873, 5907, 8185, 6647 | 6645, 6646 |
| 48 | EOS R6 Mark II | 6402; Dual Pixel 6405; crop 6403; both 6404 | 6409; Dual Pixel 6406; crop 6408; both 6407 |
| 48 | EOS R8 | 6585; Dual Pixel 6588 | 6587; Dual Pixel 6589 |
| 64 | EOS R5 Mark II | 7881; crop 7883 | 7882; crop 7884 |
| 65 | EOS R50 V, PowerShot V1 | 8403 | 8500 |
| 66 | EOS R6 Mark III | 8961; crop 8963 | 8962; crop 8964 |

All of them have 14 bits and start with red. Synthetic files test the other colour patterns.

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| CR3-1 | What do the unnamed fields of the extended `CMP1` header mean? | Open | Known decoders do without most of them. |
| CR3-2 | When is encoding type 1 used? | Open | LibRaw accepts it, but no camera mode is documented for it. |
| CR3-3 | Why is `IAD1` wrong in 1.6x crop mode? | Resolved | Only its active area is, as [canon_cr3] says. The crop is right in every file [listed above](#image-area). Why the camera states such an active area is not known, and no decoder needs it. |
| CR3-4 | How is the Dual Pixel track combined with the main image? | Open | The [values](#dual-pixel-raw) fit a sum and one half, as in CR2. Which half it is, and whether the sum is exact, needs a picture out of focus. The normal picture does not need it. |
| CR3-5 | What are `CNOP`, `CTBO` record 4, and `CTMD` record type 3? | Open | Not needed for decoding. |
| CR3-6 | How are the frames of a RAW burst stored? | Open | [LibRaw] converts encoding type 3. No published sample was found, so rawshift refuses it. A sample file and its LibRaw hash would settle it. |
| CR3-7 | Which cameras write dropped bits, a quantiser for each row, or several tiles in version `0x200`? | Open | [LibRaw] reads all three. None of the files seen has one. |
| CR3-8 | Which cameras write samples of 9 to 13 bits, and on what scale are their levels? | Open | [LibRaw] accepts up to 14 bits, except 8, and codes them alike. All files seen have 14. ColorData of a 12-bit [CR2](../canon-cr2/README.md#levels) has levels on both scales, so a wrong guess would make a wrong picture. rawshift refuses them until a sample file settles it. |

## Sources

- [canon_cr3]: Laurent Clévy and contributors, at `151c1a9`.
- [LibRaw], LibRaw LLC: `src/decoders/crx.cpp` (Alexey Danilchenko) and
  `src/metadata/cr3_parser.cpp`, at `a8f6488`.
- [ExifTool], Phil Harvey and contributors: `Canon.pm`, at `e326221`.

[canon_cr3]: https://github.com/lclevy/canon_cr3/tree/151c1a965775ef409ace17714c24ed491cfcf9c4
[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/Canon.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[rawshift#157]: https://github.com/visualcommons/rawshift/issues/157
[pixls]: https://raw.pixls.us/
