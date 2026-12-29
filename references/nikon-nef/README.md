# Nikon NEF

## Scope

Nikon RAW (`.nef`): uncompressed, lossless and lossy compressed, small (sNEF), and
High Efficiency. RAW video (`.nev`, N-RAW) is excluded.

## Container

TIFF. The sensor data is in a SubIFD. Settings that decoding depends on are in the
MakerNote [ExifTool]:

| Tag | Content |
| --- | --- |
| `0x003d` | Black level, u16[4] |
| `0x0045` | Image area on the sensor, u16[4]: left, top, width, height |
| `0x008c` / `0x0096` | Linearization table, older / newer location |
| `0x0093` | NEF compression, below |
| `0x0097` | Color balance, encrypted on most bodies |
| `0x00a7` | Shutter count, part of the decryption key |

`0x003d` is on the scale of 14 bits, also in a 12-bit file: [LibRaw] and [rawspeed] both
divide it by 4 there. The D300 has no such tag, and its samples have black at 0.

The Z 6 states an area 8 pixels inside each edge of the sensor data. The D300 states none:
it has no `0x0045`, and its `0x001b` gives the full 4352x2868. The last 32 columns of its
files are not picture. Their mean is about 1019 in a 14-bit file, next to a lit scene.
[LibRaw] leaves them out by a table of sensor sizes.

### Masked columns

Other bodies without `0x0045` have such columns too. This was seen in files of
[raw.pixls.us][pixls], all CC0, whose entries are in brackets:

| Bodies | Columns at the right edge |
| --- | --- |
| D300 (924 to 929), D300S (3049, 3052 to 3056) | 32 masked |
| D90 (1325), D5000 (1341) | 42 masked |
| D3200 (743) | 46 masked |
| D3100 (4229) | 22 masked |
| D5100 (1597), D7000 (958), Coolpix A (2238) | 36 masked, then 8 of zeros |
| D4 (1974), Df (1385) | 42 masked, then 8 of zeros, and 2 masked at the left edge |
| D800 (750), D800E (2552) | 14 masked, 2 near the highest value, then 30 of one value, 0 or 1 |
| D600 (916), D610 (888) | 8 masked, 6 that hold something else, then 32 of one value, 0 or 1 |
| D3 (3520), D3S (5203), D700 (2249) | 2 masked, and 2 more at the left edge |
| D2H (5632) | 8 masked |
| D2Hs (2852) | 8 masked, and 6 more at the left edge |

- **The masked columns are above black.** These bodies state no black and subtract it from the
  picture, so dark parts are near 0. The masked columns stay at about 600 to 1020 on the scale
  of 14 bits, between 1/28 and 1/16 of the range. So they are no measure of black, and in a dark
  frame they are the brighter part.
- **They are even.** In the files above other than those of the D3, D3S, D700, and D2H, the mean
  of every column is within 1.1% of the level of the strip, whatever its colour, and its
  standard deviation is at most 1.5% of the level, or 7% on the D2Hs. The columns of the D2H are
  up to 1.8% off the level.
- [LibRaw]'s table cuts at the first masked column on the right in every file above.

`0x008c` can hold a block of no use next to `0x0096`: the D300 and Z 6 store one of 578
bytes, starting with `4930`, even in uncompressed files.

Color balance is encrypted with a keystream seeded by the serial number and the
shutter count. The algorithm and its two 256-byte tables are in `Decrypt` in
[ExifTool].

### Choosing the storage variant

TIFF `Compression` is 1 or 34713, and **34713 does not prove that the data is
compressed**. The D100 writes it for uncompressed files. The MakerNote value is
more specific:

| `0x0093` | Meaning |
| --- | --- |
| 1 / 4 | Lossy, type 1 / type 2 |
| 2 | Uncompressed |
| 3 | Lossless |
| 5 | Striped, packed 12 bits |
| 6 | Uncompressed, reduced to 12 bits |
| 7 | Unpacked 12 bits |
| 8 | Small (sNEF) |
| 9 / 10 | Packed 12 / 14 bits |
| 13 / 14 | High Efficiency / High Efficiency* |

[LibRaw] and [rawspeed] also test the strip size, because some files are
mislabelled:

| Strip size, in bytes | Storage |
| --- | --- |
| width x height x 2 | One sample per u16 |
| width x height x 3 / 2 | Packed 12 bits |
| width x height x 3 | sNEF |
| (width + 9) / 10 x 16 x height | Packed 12 bits, ten pixels in 16 bytes |
| width x 14 / 8, padded to 16 bytes, x height | Packed 14 bits, on Z bodies and the D6 [LibRaw] |

The bit order of packed samples follows the file. The D300, which writes big-endian files,
puts the highest bits first. The Z 6 writes little-endian files, with the lowest bits of
the first sample in the first byte.

Image data may span several strips.

## Sensor data

### Lossless and lossy compressed

Differences coded with Huffman tables, as in lossless JPEG, but **with no JPEG
markers**. A standard lossless JPEG decoder cannot read it.

- The Huffman table is one of six fixed ones: for 12 and for 14 bits, one lossless
  and two lossy.
- The first two pixels of a row are predicted from the row two above, and others
  from the pixel two to the left, so prediction stays within one colour.
- The four initial predictors are in the linearization table block. A two-byte
  version comes first (`0x44` for lossy, `0x46` for lossless), then on some versions
  a gap, then the predictors, a curve length, and the curve.
- In lossy files the decoded value is an index into that curve. Versions `4420` and
  `4440` store evenly spaced points, to be interpolated linearly, and at offset 562 the
  row at which decoding switches to the second lossy Huffman table, or 0. The last point
  lies one past the end of the curve. The D300 stores 257 points and no switch.
- Lossless files need no curve. The D300 and Z 6 write version `4630`.

See `NikonDecompressor.cpp` in [rawspeed], and `nikon_load_raw` in [LibRaw], from
Dave Coffin's dcraw.

### sNEF

12-bit YCbCr 4:2:2, two pixels in six bytes, with a gamma curve like that of sRGB.
The data is already demosaiced and white-balanced.

### High Efficiency

Two quality levels, "High Efficiency" and "High Efficiency*". The codec is intoPIX
TicoRAW, which intoPIX [announced][tico] for the Z 9 in December 2021. The stream
closely follows JPEG XS (ISO/IEC 21122) but **is not conformant to it**. `nikonhe.cpp` in
[LibRaw], by Alexey Danilchenko and Alex Tutubalin, is the only public
implementation found. It documents these differences:

- The stream starts like JPEG XS, with the SOC (`ff10`) and CAP (`ff50`) markers.
  CAP then holds the text `CONTACT_INTOPIX_` and a set of vendor capability bits.
- The picture header (PIH) is longer, and the extra fields depend on those bits.
  The quantiser type field is wider than in JPEG XS.
- Subbands may use a vendor-specific order within a precinct.
- A Bayer-specific wavelet and colour transform join the four CFA planes.
- A nonlinear curve is applied to the samples, with parameters in the header.

## rawshift today

As of [rawshift#176], in `decoder.rs` and `compressed.rs` of `crates/rawshift-image-nef/src`:

- Decodes one sample per u16, for `Compression` 1 and 34713 alike, when the size
  of the sensor data is width x height x 2. The samples are read in the byte order
  of the TIFF, as [rawspeed] does. LibRaw always takes them as big-endian under
  34713, which gives the same result for a big-endian file.
- Decodes packed 12-bit samples of big-endian files, and packed 14-bit samples of
  little-endian files in rows padded to 16 bytes.
- Decodes compressed data of version `4630` (lossless), and of version `4420` (lossy) if it
  has no switch to the second Huffman table.
- Chooses compressed data by `0x0093`, and tells the other variants apart by size.
- Takes black from `0x003d`, divided by 4 for 12 bits, and otherwise 0.
- Returns `Unsupported` for the rest: other versions, the second Huffman table, other
  packed layouts, sNEF, High Efficiency, and strips that do not follow each other. The
  variants that lack only a sample file are [rawshift#177].
- Takes the image area from `0x0045`. Without it, or if it does not fit the sensor, the
  area is the full sensor.
- Looks for a [masked strip](#masked-columns) at the right edge while decoding, if the file has
  neither `0x0045` nor `0x003d` ([rawshift#191]). It is left out of the area if it is 8 to 128
  columns wide, with the unused columns after it, and at one even level between 1/64 and 1/8 of
  the range over the full height, and if it starts in a step from one column to the next. No
  model table is involved. In doubt, the area stays the full sensor.

The sensor values of six D300 files (12 and 14 bits, each uncompressed, lossless, and
lossy) and two Z 6 files (uncompressed and lossless) match LibRaw 0.22.3. So do their image
areas, and the black level of the Z 6 files.

The search for a strip was compared once with LibRaw on 158 CC0 files of [raw.pixls.us][pixls],
which are not published as fixtures, except the six of the D300. rawshift decodes 131 of them,
and 80 of those state neither an area nor black. In 38 files, of 14 bodies, it found a strip,
and its right edge is LibRaw's in all of them. In 30 files it kept columns that LibRaw leaves
out: the D3, D3S, and D700 (too narrow), the D600 and D610 (more columns after the strip), the
D2H, D2X, D2Xs, D200, and D1X (uneven or no strip), and one of three D5100 files (1598),
whose last row ends in samples of 65535. In the other 12, LibRaw leaves no column out either.

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| NEF-1 | How do High Efficiency and High Efficiency* differ in the bitstream? | Open | One decoder reads both. A difference in bit rate only is likely but not confirmed. |
| NEF-2 | What do the ignored vendor fields in the picture header control? | Open | LibRaw skips several, including one it calls "gains", and rejects interframe coding. |
| NEF-3 | How much of a standard JPEG XS decoder could be reused? | Open | Entropy coding appears close to the standard. Any JPEG XS work belongs in gamut. |
| NEF-4 | Does `0x003d` always use the sample bit depth? | Resolved | No, it is on the scale of 14 bits. [LibRaw] and [rawspeed] divide it by 4 for 12-bit files. No published 12-bit sample has the tag. |
| NEF-6 | Does a D300 file state its image area anywhere? | Open | Not in a field that [ExifTool] names. rawshift finds the [strip on the right](#masked-columns) in the samples. |
| NEF-5 | In which order are the four initial predictors stored? | Open | [LibRaw] takes them row by row, and [rawspeed] column by column. All four are equal in the published samples. rawshift follows LibRaw. |

## Sources

- [ExifTool], Phil Harvey and contributors: `Nikon.pm`, at `e326221`.
- [LibRaw], LibRaw LLC, building on dcraw: `src/metadata/tiff.cpp`, `src/metadata/nikon.cpp`,
  `src/decoders/nikonhe.cpp`, and `src/decoders/decoders_libraw.cpp`, at `a8f6488`.
- [rawspeed], the darktable project: `NefDecoder.cpp` and `NikonDecompressor.cpp`,
  at `e45d109`.
- [intoPIX announcement][tico], December 2021.
- [raw.pixls.us][pixls]: sample files, by entry number, as of December 2026.

[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/Nikon.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/src/librawspeed
[rawshift#176]: https://github.com/visualcommons/rawshift/issues/176
[rawshift#191]: https://github.com/visualcommons/rawshift/issues/191
[rawshift#177]: https://github.com/visualcommons/rawshift/issues/177
[pixls]: https://raw.pixls.us/
[tico]: https://www.intopix.com/blogs/post/TicoRAW-technology-added-with-High-Efficiency-RAW-recording-of-Nikon-Z-9-flagship-mirrorless-camera
