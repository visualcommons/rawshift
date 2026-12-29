# Canon CRW

## Scope

Canon RAW before CR2: EOS D30, D60, 10D, and 300D, and PowerShot Pro90 IS, G1 to
G6, S30 to S70, and Pro1. The container is CIFF, which Canon once documented. The
sensor bitstream was never published.

## Container

A CIFF file is a header followed by one root block that runs to the end of the
file. All integers are little-endian in known files [canon-raw]:

| Offset | Size | Content |
| --- | --- | --- |
| 0 | 2 | Byte order, `II` |
| 2 | 4 | Header length, `0x1a` (26), which is where the root block starts |
| 6 | 8 | `HEAPCCDR` |
| 14 | 4 | Version, `0x00010002` |
| 18 | 8 | Reserved, zero |

A block is read from its end. Its last four bytes are the offset of its directory,
relative to the block. The directory is a u16 entry count and then 10-byte entries:
tag (u16), size (u32), and offset (u32, relative to the block).

The tag has three parts:

| Bits | Meaning |
| --- | --- |
| 14-15 | Location: 0 for data in the block, 1 (`0x4000`) for up to 8 bytes stored in the entry itself, in place of size and offset |
| 11-13 | Data type; `0x2800` and `0x3000` mark a nested block |
| 0-10 | Tag index |

Tags needed to decode an image:

| Tag | Content |
| --- | --- |
| `0x080a` | Make and model, two consecutive strings |
| `0x1031` | SensorInfo: width at index 1, height at 2, borders (left, top, right, bottom) at 5 to 8, and those of the [masked area](#black-levels) at 9 to 12. All borders are inside their area, as in [CR2](../canon-cr2/README.md#container) |
| `0x1835` | DecoderTable: u32 table number, then the offset and length of the compressed data at 2 and 3 ([ExifTool]). See [Sensor data](#sensor-data) |
| `0x2005` | Sensor data |
| `0x2007` / `0x2008` | JPEG preview / thumbnail |
| `0x10a9`, `0x0032`, `0x102c`, `0x1030` | [White balance](#white-balance), depending on the body |
| `0x102a` | ShotInfo: the white balance setting at index 7 |
| `0x1030` | WhiteSample: bits per sample at index 5, and [black levels](#black-levels) |

Unless noted, the indices count u16 values. The meanings are those of [ExifTool].

### White balance

The tag depends on the body. This is how `ciff.cpp` in [LibRaw] reads it:

| Bodies | Tag | Content |
| --- | --- | --- |
| EOS D60, 10D, 300D | `0x10a9` | The size, then sets of RGGB, then the black levels |
| EOS D30 | `0x0032`, 768 bytes | Sets of RGGB, as levels of neutral light instead of factors. LibRaw takes the one at index 36 for the picture, unless its white balance was automatic |
| PowerShot Pro90 IS, G1 | `0x102c` | As-shot values, for complementary colours. The first value is above 512 |
| PowerShot G2, S30, S40 | `0x102c`, and `0x0032` for the presets | As-shot values, GRBG; the presets are not encrypted |
| PowerShot G3, G5, S45, S50 | `0x0032`, 2048 bytes | Table of presets, GRBG, not encrypted |
| PowerShot G6, S60, S70, Pro1 | `0x0032`, 3072 bytes (Pro1: 2048) | The same, encrypted |
| Bodies without `0x10a9` | `0x1030` (WhiteSample) | 8x8 sample of a white area, encrypted; LibRaw uses it only for some white balance settings |

The encrypted values are u16 words XORed alternately with `0x0410` and `0x45f3`.
In `0x0032`, a first word of `0x0410` marks an encrypted table and zero a plain one.
In `0x1030`, the samples are packed MSB-first into those words, at 10 or 12 bits
each. See `ciff_block_1030` in [LibRaw].

The sets of `0x10a9` are, in this order: automatic, daylight, shade, cloudy, tungsten,
fluorescent, flash, custom, and kelvin ([ExifTool], `ColorBalance` in `Canon.pm`). The D60 has
no set for the last two. The camera setting is that of ShotInfo: 0 automatic, 1 daylight,
2 cloudy, 3 tungsten, 4 fluorescent, 5 flash, 6 custom, 7 black and white, 8 shade, 9 kelvin,
10 to 12 PC set 1 to 3, 14 daylight fluorescent, 15 custom 1, 16 custom 2, 17 underwater,
18 custom 3, 19 custom 4, 20 PC set 4, 21 PC set 5, 23 automatic with priority for ambience
([ExifTool][ExifTool-Canon], `canonWhiteBalance`).

The sets of `0x0032` in PowerShots start at these indices, with custom 1 as set 0 and custom 2 as
set 1:

| First word | Size | Start | Sets, counted from 0 |
| --- | --- | --- | --- |
| 0 | 2048 bytes (G2, S30, S40) | 33 | Daylight 2, cloudy 3, tungsten 4, fluorescent 5, flash 7 |
| 0 | 2048 bytes (G3, G5, S45, S50) | 40 | The same |
| `0x0410` | 2048 bytes (Pro1) | 44 | The same |
| `0x0410` | 3072 bytes | 48 | Daylight 2, cloudy 3, tungsten 4, fluorescent 5, daylight fluorescent 6, underwater 8, flash 10 |

They are from [`wblists.cpp`][LibRaw-wblists] and `ciff.cpp` in [LibRaw]. In the files of the
PowerShot G5 and G6
the presets are in the expected order: red is weakest and blue strongest in tungsten light, and
the other way round in cloudy light and with flash. No file with a preset or a custom setting was
found. LibRaw does
not use the presets of an unencrypted table if the firmware is older than 1.02, and gives no
reason. The G5 file has firmware 1.00 and a plausible table, so rawshift has no such condition.

**Custom 1 and 2** (settings 15 and 16) are the first two sets. With the setting in the G5 and G6
files changed to 15, and the firmware in the G5 file to 1.02, LibRaw 0.22.3 reports set 0: red,
green, and blue of 1192, 824, and 1547 for the G5, and of 1302, 811, and 1484 for the G6
([rawshift#158]). Setting 16 rests on the table of LibRaw alone. When LibRaw develops a picture, it
prefers the WhiteSample for settings 6, 15, and 16 if that has values. In the G5 and G6
files it is all zeros, so whether it agrees with the custom sets is not known.

These settings have no known set, and rawshift reports no white balance for them:

| Bodies | Settings | What is known |
| --- | --- | --- |
| EOS D30, and PowerShots from the G3 on | 0 | See below |
| EOS D60 | 6, 9 | Its table has no such sets. LibRaw reports the automatic one |
| EOS D60, 10D, 300D | 10 and above | The same |
| PowerShots from the G3 on | 6 | LibRaw reports the daylight set, without a reason. The WhiteSample may state it (CRW-7) |
| PowerShots from the G3 on | 7 to 13, and 18 and above | LibRaw names no set |
| PowerShot G3, G5, S45, S50, Pro1 | 14, 17 | LibRaw names no set. Set 6 has plausible values in the G5 file, and may be 14, as in the longer table (CRW-7) |

The PowerShot G2, S30, and S40 state the white balance of the picture for every setting. So does the
D30, except for 0.

**An automatic white balance is not in these tables**, except in `0x10a9` and `0x102c`. [LibRaw]
reports none for the D30, G5, and G6 files, while [rawspeed] takes a fixed set for it. rawshift
compared such sets with the preview in the file ([rawshift#158]): where the preview is grey,
the raw values of green over red and over blue are the factors that the camera used.

| File | From the preview, red and blue | Set in the file |
| --- | --- | --- |
| EOS 10D, entry 3165 | 1.93, 1.13 | 1.98, 1.12 (`0x10a9`) |
| EOS 300D, entry 1983 | 1.90, 1.26 | 1.96, 1.26 (`0x10a9`) |
| EOS D30, entry 1307 | 1.12, 2.27 | 1.58, 1.16 (`0x0032`, index 36) |
| PowerShot G5, entry 1746 | 1.84, 1.25 | 1.66, 2.37 (index 60, which rawspeed reads) |
| PowerShot G6, entry 4226 | 1.97, 1.45 | 1.61, 1.83 (index 48, which rawspeed reads) |

The first two show that the method works. No four neighbouring values of the other three
files fit it at the same place in the G5 and G6.

### Black levels

- **EOS D60, 10D, 300D:** the last four values of `0x10a9`, RGGB. LibRaw and [ExifTool] read
  them there.
- **EOS D30:** four values at index 55 of WhiteSample ([ExifTool], which also names the D60, whose
  file has no WhiteSample). In the D30 file they are 127, 128, 128, and 128, and the mean of
  the masked area that SensorInfo states is 128.3.
- **PowerShots:** zeros at that place in the G5 and G6 files. The level has to be measured from the
  masked pixels.

SensorInfo states a masked area in all four files of the fixtures. The numbers are the first and last
column and row, and the means of the samples there ([rawshift#255]):

| File | Columns | Rows | Mean | Level in the file | LibRaw 0.22.3 |
| --- | --- | --- | --- | --- | --- |
| `EOS_D30.CRW` | 8 to 40 | 220 to 1244 | 128.3 | 127 and 128 | 128 |
| `EOS_10D_table2.CRW` | 24 to 40 | 224 to 1856 | 125.2 | 124 and 125 | 124 and 125 |
| `PowerShot_G5.CRW` | 2640 to 2643, right of the picture | 14 to 1957 | 129.53 | None | 129 |
| `PowerShot_G6.CRW` | 36 to 39 | 24 to 2327 | 129.46 | None | 129 |

The two EOS files show that this area is at the level that the file states. LibRaw does not measure
there. It takes regions on both sides of the picture, which follow from its own table of margins,
and its level is the mean with the fraction cut off. The regions are columns 2 to 9 and 2630 to 2671
in the G5 file, and 2 to 41 and 3158 to 3159 in the G6 file.

Not every column outside of the picture is as good. In the G5 file, columns 0 to 11 rise from 123
to 131, columns 12 to 23 are lit, and the last 15 columns are exactly 130. In the G6 file, columns
44 to 63 are lit.

No tag is known for the white level. LibRaw has a table of models.

## Sensor data

Tag `0x2005` holds, in order:

1. **Low bits**, on most bodies: 2 bits per pixel, four pixels to a byte with the first in
   the lowest bits, for `width x height / 4` bytes.
2. **514 bytes**, which is the offset that DecoderTable states. They are zero in the files of
   EOS bodies and the G1. In those of the PowerShot G5 and G6 they are the
   header of a baseline JPEG: quantisers of 1, a frame of 8 bits with the size of the sensor,
   and the two Huffman tables that the stream uses ([rawshift#158]).
3. **The compressed stream**, giving the upper 10 bits, or all of them on bodies
   without low bits. A PowerShot ends it with the marker `0xffd9`.

**Which files have low bits.** WhiteSample states 10 bits in the G1 file, which has none, and
12 in the D30, G5, and G6 files, which have them. The other files, of the EOS D60, 10D, and 300D,
have no WhiteSample, and have low bits. [rawspeed] lists the G1, G2, S30, and S40 as bodies
without them. [LibRaw] guesses from whether each `0xff` near the start is followed by zero, as it
is in compressed data.

The length in DecoderTable does not tell. It leaves the low bits out in files of EOS bodies,
and includes them in those of the G5 and G6. Two or three bytes follow the stated end
([rawshift#158]).

The compressed stream is close to baseline JPEG entropy coding, but without a DCT
and without markers. Bits are read MSB-first, and a zero byte follows each `0xff`.

- Pixels come in blocks of 64 in reading order. The first value uses one Huffman
  table and the other 63 use another. The table number (0 to 2) picks the pair. The
  tables are in `crw_init_tables` in [LibRaw] and `initHuffTables` in [rawspeed]. Those of
  numbers 0 and 1 were checked against the JPEG header in the G6 and G5 files. The symbols that
  are `0xff` in these decoders are not in it, and no file uses them.
- A symbol holds a zero-run length and a bit count, as in JPEG. Values are
  differences, not frequency coefficients.
- Each value is added to the previous one of the same column parity. Both
  predictors restart at 512 on each row. The first difference of a block also
  accumulates from block to block. Blocks run from one row into the next.

With low bits present, the final 12-bit value is the 10-bit value times 4, plus the
low bits. On sensors 2672 pixels wide (PowerShot G5, S50, and S60), 2 is added to results below
512. Both decoders do that, and neither says why. See `CrwDecompressor.cpp` in [rawspeed]
and `canon_load_raw` in [LibRaw], which derives from Dave Coffin's dcraw.

### CHDK raw dumps

CHDK, a firmware add-on for PowerShots, can write the memory of the sensor to a file with the
extension `.CRW`. It has no header: packed samples of 10 or 12 bits start at the first byte. LibRaw
finds the camera by the size of the file. See the entries marked `chdk hack` in `identify.cpp`
in [LibRaw].

## rawshift today

As of [rawshift#158], in `crates/rawshift-image-crw/src`:

- Walks the root block and those nested in it, and refuses a file without SensorInfo.
- Decodes the sensor data with the three tables, with low bits and without.
- Reports make and model, the sensor size and image area from SensorInfo, the bit depth, and
  the [black levels](#black-levels) that the file states. White is the highest value of the bit
  depth.
- Measures black while decoding if the file states none ([rawshift#255]), in the same way as for
  [CR2](../canon-cr2/README.md#rawshift-today). It is the rounded mean of the masked area of
  SensorInfo, or else of the outer half of the columns left of the picture, for all four colours. A
  region of less than 2 columns or 256 rows, or one whose columns and rows are not at one level, is not
  used. Without a region, black is 0. The G5 file gets 130, and the G6 file 129.
- Reports the [white balance](#white-balance) of the picture where the file states it: always
  on the PowerShot G2, S30, and S40, for the settings that have a set on the EOS D60, 10D, and 300D,
  and for presets and custom settings on the others.
- Assumes RGGB. Refuses the sensor data of the Pro90 IS and G1, whose complementary colours it
  cannot describe.
- Does not read the rotation, the exposure, the embedded JPEGs, or the WhiteSample values.
- Refuses CHDK raw dumps, which have no CIFF signature.

The sensor values of `EOS_D30.CRW`, `EOS_10D_table2.CRW`, `PowerShot_G5.CRW`, and
`PowerShot_G6.CRW` in the fixtures ([rawshift#88]) are tested against [LibRaw] 0.22.3. So are their image
areas, and the levels of the D30 and 10D. The measured levels of the G5 and G6 are tested too, and are
within 1 of LibRaw's.

Seven more files were compared once with LibRaw 0.22.3, and are not tested, because they are not
published as fixtures. All sensor values are equal. So are the black levels and the white balance
of the 10D, 300D, and D60. They are CC0 entries of [raw.pixls.us][pixls]:

| Table | Bodies | Entries |
| --- | --- | --- |
| 0 | EOS D60 | 2010 |
| 0 | EOS 300D, Digital Rebel | 1308, 1983 |
| 0 | EOS 10D | 2027 |
| 1 | PowerShot G1 | 2073, with the refusal turned off for the comparison |
| 2 | EOS 300D | 3162 |
| 2 | EOS 10D | 3165 |

Seven files with the extension `.CRW` that are not CIFF, of CHDK as their pages say, were refused:
entries 1267, 1271, 1981, 2026, 2889, 4729, and 4811. The first four and 4729 are raw dumps, 2889 is
a bzip2 archive, and 4811 is a TIFF file.

Not compared, for want of a CC0 file: PowerShot Pro90 IS, G2, G3, S30, S40, S45, S50, S60, S70,
and Pro1. The [list of raw.pixls.us][pixls-list], as archived on 4 June 2026, has files of all of these
but the Pro90 IS, but under a non-commercial license. Black is therefore measured in no other CIFF file
than those of the G5 and G6. The white balance of the G2, S30, and S40, the presets and custom
settings of all PowerShots and the D30, and files in big-endian order are tested only on values that the tests write themselves.

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| CRW-1 | Which field declares the low bits? | Resolved | The bits per sample in WhiteSample, in the four bodies with that tag and a CC0 file. The three bodies without it have low bits. [See above](#sensor-data). A file of a G2, S30, or S40 would confirm it for those. |
| CRW-2 | What are the 514 bytes before the compressed stream? | Resolved | Zeros, or the header of a JPEG file. [See above](#sensor-data). |
| CRW-3 | What do tag locations 2 and 3 (`0x8000`, `0xc000`) mean? | Open | Not described by the sources, and not needed. |
| CRW-4 | How are the WhiteSample values encrypted? | Resolved | XORed with two alternating 16-bit keys. [See above](#white-balance), from `ciff_block_1030` in [LibRaw]. |
| CRW-5 | Why are values below 512 too low by 2 on sensors 2672 pixels wide? | Open | [LibRaw] and [rawspeed] both correct it. Files of these bodies with a flat dark area may show the reason. |
| CRW-6 | Where is an automatic white balance in files of the EOS D30 and the PowerShots from the G3 on? | Open | Not in the known tables. [See above](#white-balance). Two files of the same body under different light would show which values change. |
| CRW-7 | What states the white balance of a PowerShot from the G3 on for setting 6, and which settings do the unnamed sets belong to? | Open | [See above](#white-balance). A file with setting 6, 14, or 15 would show whether the WhiteSample or a set fits its preview. |
| CRW-8 | Which pixels of a 2x2 block do the four black levels of `0x10a9` belong to? | Open | [ExifTool] and [LibRaw] take them as RGGB. In `EOS_10D_table2.CRW` they are 125, 124, 125, and 124, and the masked pixels have means of 124.7, 125.7, 124.7, and 125.8 in that order ([rawshift#255]), so the higher ones are where the file states the lower. The difference is 1 of 4095, and one file is not enough to tell. |

## Sources

- [canon-raw]: Phil Harvey, "The Canon RAW (CRW) File Format", revised
  21 March 2018. It cites Canon's own CIFF specification.
- [ExifTool], Phil Harvey and contributors: `CanonRaw.pm` and
  [`Canon.pm`][ExifTool-Canon], at `e326221`.
- [LibRaw], building on dcraw: `src/metadata/ciff.cpp`, `src/metadata/identify.cpp`,
  `src/tables/wblists.cpp`, and `src/decoders/decoders_dcraw.cpp`, at `a8f6488`.
- [rawspeed], the darktable project: `CiffParser.cpp`, `CrwDecoder.cpp`,
  `CrwDecompressor.cpp`, and `data/cameras.xml`, at `e45d109`.
- [rawshift#158], Justin Chung: what the files listed under
  [rawshift today](#rawshift-today) hold.
- [rawshift#255], Justin Chung: the levels of the masked pixels in the fixtures.

[canon-raw]: https://exiftool.org/canon_raw.html
[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/CanonRaw.pm
[ExifTool-Canon]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/Canon.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[LibRaw-wblists]: https://github.com/LibRaw/LibRaw/blob/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src/tables/wblists.cpp
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/src/librawspeed
[rawshift#88]: https://github.com/visualcommons/rawshift/issues/88
[rawshift#158]: https://github.com/visualcommons/rawshift/issues/158
[rawshift#255]: https://github.com/visualcommons/rawshift/issues/255
[pixls]: https://raw.pixls.us/
[pixls-list]: https://web.archive.org/web/20260604095431/https://raw.pixls.us/json/getrepository.php?set=all&_=1680899935014
