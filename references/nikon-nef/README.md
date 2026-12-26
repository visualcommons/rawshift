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
| `0x008c` / `0x0096` | Linearization table, older / newer location |
| `0x0093` | NEF compression, below |
| `0x0097` | Color balance, encrypted on most bodies |
| `0x00a7` | Shutter count, part of the decryption key |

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
- In lossy files the decoded value is an index into that curve. Some versions store
  only a few points, to be interpolated, and a row at which decoding switches to
  the second lossy Huffman table.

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

As of [rawshift#95], in `crates/rawshift-image-nef/src/decoder.rs`:

- Decodes one sample per u16, for `Compression` 1 and 34713 alike, when the size
  of the sensor data is width x height x 2. The samples are read in the byte order
  of the TIFF, as [rawspeed] does. LibRaw always takes them as big-endian under
  34713, which gives the same result for a big-endian file.
- Returns `Unsupported` for everything else: compressed data, packed 12- and 14-bit
  samples, sNEF, High Efficiency, and strips that do not follow each other.
- Tells these apart by size. It does not read `0x0093`, the linearization table,
  or `0x003d`. Black is assumed to be 2% of the sample range.

Only synthetic files test this. There is no NEF sample in the fixtures
([rawshift#88]).

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| NEF-1 | How do High Efficiency and High Efficiency* differ in the bitstream? | Open | One decoder reads both. A difference in bit rate only is likely but not confirmed. |
| NEF-2 | What do the ignored vendor fields in the picture header control? | Open | LibRaw skips several, including one it calls "gains", and rejects interframe coding. |
| NEF-3 | How much of a standard JPEG XS decoder could be reused? | Open | Entropy coding appears close to the standard. Any JPEG XS work belongs in gamut. |
| NEF-4 | Does `0x003d` always use the sample bit depth? | Open | Some bodies appear to need division by 4. Compare with masked pixels. |

## Sources

- [ExifTool], Phil Harvey and contributors: `Nikon.pm`, at `e326221`.
- [LibRaw], LibRaw LLC, building on dcraw: `src/metadata/tiff.cpp`,
  `src/decoders/nikonhe.cpp`, and `src/decoders/decoders_libraw.cpp`, at `a8f6488`.
- [rawspeed], the darktable project: `NefDecoder.cpp` and `NikonDecompressor.cpp`,
  at `e45d109`.
- [intoPIX announcement][tico], December 2021.

[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/Nikon.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/src/librawspeed
[rawshift#88]: https://github.com/visualcommons/rawshift/issues/88
[rawshift#95]: https://github.com/visualcommons/rawshift/issues/95
[tico]: https://www.intopix.com/blogs/post/TicoRAW-technology-added-with-High-Efficiency-RAW-recording-of-Nikon-Z-9-flagship-mirrorless-camera
