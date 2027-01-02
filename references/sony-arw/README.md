# Sony ARW

## Scope

Sony Alpha RAW (`.arw`), its pixel-shift variant (`.arq`), and the older `.sr2`
and `.srf`. All are TIFF files. ARW versions 1.0 to 6.0 differ mostly in how the
sensor data is stored.

The file format version is MakerNote tag `0xb000`, four bytes [ExifTool]:

| Bytes | Version | First seen on, or note |
| --- | --- | --- |
| 1.0.0.0 | SR2 | |
| 2.0.0.0 | ARW 1.0 | |
| 3.0.0.0 / 3.1.0.0 | ARW 2.0 / 2.1 | |
| 3.2.0.0 | ARW 2.2 | NEX-5 |
| 3.3.0.0 / 3.3.1.0 | ARW 2.3 / 2.3.1 | |
| 3.3.2.0 | ARW 2.3.2 | Uncompressed 14-bit: DSC-RX1RM2, ILCE-7SM2 |
| 3.3.3.0 / 3.3.5.0 | ARW 2.3.3 / 2.3.5 | ILCE-9 for 2.3.3 |
| 4.0.0.0 / 4.0.1.0 | ARW 4.0 / 4.0.1 | ILCE-7SM3 / ZV-E1 |
| 5.0.0.0 / 5.0.1.0 | ARW 5.0 / 5.0.1 | ILCE-9M3 / ILCE-1 firmware 2.0 |
| 6.0.0.0 | ARW 6.0 | ILCE-7M5 |

The version alone does not select a decoder. Use `Compression` and the strip
size, as below.

## Container

The sensor data is in a SubIFD with photometric interpretation 32803 (CFA).
Private tags in that SubIFD [ExifTool]:

| Tag | Type | Meaning |
| --- | --- | --- |
| `0x7000` | u16 | RAW file type: 0 uncompressed 14-bit, 1 uncompressed 12-bit, 2 compressed (lossy), 3 lossless, 4 lossless type 2 (ILCE-1), 6 "Compressed RAW 2" (ILCE-7M5) |
| `0x7010` | u16[4] | Tone curve points, used by the lossy format |
| `0x7031` / `0x7032` | mode / s16[17] | Vignetting correction |
| `0x7034` / `0x7035` | mode / s16[33] | Chromatic aberration correction |
| `0x7036` / `0x7037` | mode / s16[17] | Distortion correction |
| `0x7038` | u32[2] | True RAW image size, smaller than the tiled area |
| `0x7039` | rational | White-balance correction factors [LibRaw] |
| `0x7310` | u16[4] | Black level |
| `0x7313` | s16[4] | White balance, RGGB |
| `0x74c7` / `0x74c8` | u32[2] | Crop origin / crop size |

### Lens correction arrays

Element 0 of `0x7032`, `0x7035`, and `0x7037` is the number of values that
follow. Ignore everything after them: the padding is not always zero. In an
ILCE-6700 file `0x7037` has count 11 and then repeats its last value, 704, in the
five spare slots, while `0x7032` is padded with zeros. Vignetting and distortion have
one value per knot: 11 on APS-C and 16 on full frame. The body alone does
not decide it: two files from an ILCE-7M4, a full-frame body, in its APS-C crop also
have 11. Chromatic aberration has two values per knot, all red values and then all
blue, and its count covers both. The MakerNote copies (`0x064a`, `0x066a`, `0x06ca`)
omit the count. The count and layout were observed in that same ILCE-6700 file
([rawshift#63]). How to scale the values is `ARW-3`.

The mode tags are u16. [ExifTool] lists 256 off, 257 and 272 automatic, and 511 no
parameters for `0x7031`; 0 off, 1 automatic, and 255 no parameters for `0x7034` and
`0x7036`; and 17, automatic and fixed by the lens, for `0x7036` only.

### Encrypted metadata

- **SR2Private** (`0xc634` in IFD0) points to an encrypted sub-IFD through its
  tags `0x7200` (offset), `0x7201` (length), and `0x7221` (key). The data is
  XORed with a 127-word pad generated from the key. Inside are black level
  (`0x7300`, `0x7310`) and white balance (`0x7303` as GRBG, `0x7313` as RGGB).
  See `Decrypt` in [ExifTool] and `sony_decrypt` in [LibRaw], from dcraw.
- **MakerNote blocks** `0x2010`, `0x900b`, `0x9050`, and `0x94xx` use a byte
  substitution: the stored byte is `b^3 mod 249`. See `Decipher` in [ExifTool].

## Sensor data

How [LibRaw] (`tiff.cpp`) and [rawspeed] (`ArwDecoder.cpp`) pick a decoder:

| `Compression` | Condition | Storage |
| --- | --- | --- |
| 1 | strip = width x height x 2 | Uncompressed, 14 bits in a little-endian u16 |
| 1 | strip = width x height x 8, 4 samples | ARQ, four pixel-shifted samples per pixel |
| 7 | | [Lossless](#lossless-compressed), tiled lossless JPEG |
| 6 | photometric 6, 3 samples | [Lossless M/S](#lossless-m-and-s-sizes) |
| 32767 | strip = width x height | [ARW 2 lossy](#arw-2-lossy) |
| 32767 | strip = width x height x 2 | Unpacked 16-bit [LibRaw] |
| 32767 | strip x 8 = width x height x 12, 12 bits per sample | Packed 12 bits, two pixels in three bytes, lowest bit first |
| 32767 | otherwise | [ARW 1](#arw-1) |
| 32766 | | [Compressed and Compressed HQ](#compressed-and-compressed-hq-arw-6) |

### Lossless compressed

Each tile is an ordinary lossless JPEG with four components. A component holds
one position of the 2x2 CFA block, so the JPEG frame is half the tile's width and
height. Tiles extend past the image, which `0x7038` crops.

### Lossless M and S sizes

Three-component lossless JPEG holding YCbCr, subsampled 4:2:2 or 4:2:0, with
chroma centred on 16383. These files are already demosaiced. LibRaw's
`sonycc.cpp` credits part of this to Daniel Vogelbacher's DNGLab.

### ARW 2 lossy

One byte per pixel. Each row is a sequence of 16-byte blocks, and each block
holds 16 pixels **of the same colour**, so two blocks interleave to cover 32
columns. Read as a little-endian 128-bit value, from the lowest bit:

| Bits | Field |
| --- | --- |
| 11 | Maximum |
| 11 | Minimum |
| 4 | Position of the maximum |
| 4 | Position of the minimum |
| 14 x 7 | Other pixels, as offsets from the minimum |

Offsets are shifted left by the smallest `s` in 0 to 4 for which
`0x80 << s > maximum - minimum`, and the sum is clamped to 11 bits. The result
is doubled and mapped through a piecewise linear curve whose segments have slopes
1, 2, 4, 8, and 16. The segment boundaries are the values of `0x7010` divided by
four. Files with other storage hold four zeros there.

The output is on a 14-bit scale but can go past 16383. In `ILCE-7M4_DSC06681.ARW` the
points are 8000, 10400, 12900, and 14100, so the curve ends at 17204. The file states
a white level of 16383 (`0xc61d`), and no block has a maximum above code 2021, which
maps to 16372: that is saturation. Its largest sample is still 16628, because a
rounded offset can lift a pixel above the maximum of its own block. All samples above
the white level arise this way, so they hold no highlight detail. Observed with
rawshift, whose samples equal LibRaw's ([rawshift#276]).

The loss is therefore twofold: the curve quantises highlights, and a block with
high contrast loses the low bits of its offsets. A comment in rawspeed says one
body, which it calls the "E-550", labels this 8-bit data as 12-bit.

### ARW 1

Huffman-coded differences over the whole image, 12 bits. Columns run right to
left, and within a column all even rows precede all odd rows. The DSLR-A100 uses
an earlier container arrangement for the same data. See `sony_arw_load_raw` in
[LibRaw] and `SonyArw1Decompressor` in [rawspeed].

### Compressed and Compressed HQ (ARW 6)

Introduced with the ILCE-7M5 and also used by the ILCE-7RM6. Jiang Yaogeng
reverse-engineered it, with stated AI assistance, and LibRaw merged the decoder
on 2026-07-18 ([LibRaw#824]). It is the **only public implementation** found, so
everything here rests on it. The codec is called LLVC3 there.

It is a wavelet codec, unrelated to ARW 2 lossy and to lossless JPEG:

1. **Strip.** A little-endian u32 stream count (1 to 16), then 24-byte entries at
   offset 8, each with a stream offset, position, and size. A zero offset means
   `0x200`. The ILCE-7M5 has one stream; full-frame ILCE-7RM6 files have four.
2. **Stream.** Magic `A000` or `0000` and a `0x80`-byte header. The header has the
   coded width and half height as big-endian u16 at `0x08` and `0x0a`, five group
   lengths at `0x10`, and a packet directory at `0x30`. Lengths count 16-byte units.
3. **Groups.** Group 0 is the low band, coded as differences along rows. Groups 1
   to 3 are wavelet levels, each with three subbands for green, red residual, and
   blue residual. Group 4 is the finest green detail.
4. **Coefficients.** Coded in fours that share an adaptive bit width, with runs of
   zero groups. Signs follow magnitudes. Each block has its own quantiser shift.
5. **Reconstruction.** Integer 5/3 inverse wavelet, then a lifting step that
   interleaves the two green sites. Red and blue are the mean of the two greens,
   each clamped first, plus twice the residual.
6. **Output.** A 12-bit code mapped through a fixed 4096-entry curve to a maximum of
   39002. LibRaw hard-codes the curve and a black level of 1024.

An image height that is not a multiple of 16, as in ILCE-7RM6 APS-C files, needs
extra padding rows that are cropped after reconstruction.

The review compared output with Adobe DNG Converter 18.3.1. Most pixels matched,
and the remaining highlight differences were traced to a missing clamp and fixed.
The author reports a match after the fix. rawshift has not repeated the test.

### SR2 and SRF

SR2 (DSC-R1) stores 16-bit big-endian samples. SRF (DSC-F828) encrypts the sensor
data itself, with keys at fixed file offsets. See `sony_load_raw` in [LibRaw].

## rawshift today

Checked with [rawshift#63], in `crates/rawshift-image-arw/src/`:

- Decodes `Compression` 7, uncompressed 14-bit data (1), and ARW 2 lossy data
  (32767 with one byte per pixel). Every sample equals LibRaw 0.22.2's in two
  lossless ILCE-6700 files, and in one uncompressed and one lossy ILCE-7M4 file.
- Everything else returns `Unsupported`: ARQ, unpacked 16-bit and packed 12-bit
  data under 32767, ARW 1, lossless M and S, and ARW 6.
- Exposes the correction modes and arrays uninterpreted, as
  `ImageMetadata::sony_lens_correction`. The MakerNote copies are not read.
- Takes the black level from the DNG tag `0xc61a`, or else assumes 512. It does not
  read `0x7310`.
- Takes the white level from the DNG tag `0xc61d`, or else the highest value of the
  bit depth.
- Reports lossy data as 14-bit and returns samples above the white level unchanged.

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| ARW-1 | How does "Compressed (HQ)" on the ILCE-7M5 work? | Resolved | [See above](#compressed-and-compressed-hq-arw-6), from [LibRaw#824]. What remains is ARW-2, ARW-4, ARW-5, and ARW-6. |
| ARW-2 | How do "Compressed" and "Compressed HQ" differ in the bitstream? | Open | One decoder reads both, which suggests only the quantisation differs. Compare the shifts in a pair of files of one scene. |
| ARW-3 | What are the scale factors of the lens correction arrays? | Open | Sony publishes none. Compare a corrected in-camera JPEG with its RAW. |
| ARW-4 | Are the ARW 6 curve, black level, and white level stored in the file? | Open | LibRaw hard-codes them and says it would prefer metadata. Check `0x7010` and `0x7310` across bodies and ISO values. |
| ARW-5 | What is the field at offset 4 of an ARW 6 stream? | Open | First taken for a version, then for a tile number. Samples in [LibRaw#824] contradict both. Decoding ignores it. |
| ARW-6 | Is entry 32766 of the ARW 6 output curve correct? | Open | It lies between 32679 and 32777, where even steps would give about 32728. It may be Sony's own value or a transcription error. |
| ARW-7 | What do `0x7001`, `0x7011`, and `0x7020` mean? | Open | ExifTool lists them without a name. |
| ARW-8 | What is RAW file type 5 in `0x7000`? | Open | ExifTool lists 0 to 4 and 6. |
| ARW-9 | Does rawshift need SRF decryption? | Open | It is understood and implemented in LibRaw. No sample or request exists. |

## Sources

- [ExifTool], Phil Harvey and contributors: `Sony.pm` and `Exif.pm`, at `e326221`.
- [LibRaw], LibRaw LLC, building on Dave Coffin's dcraw: `src/metadata/tiff.cpp`,
  `src/decoders/sony_arw6.cpp`, `src/decoders/sonycc.cpp`, at `a8f6488`.
- [LibRaw#824], Jiang Yaogeng, with review by the LibRaw maintainers and others.
- [rawspeed], the darktable project: `ArwDecoder.cpp`, `SonyArw1Decompressor.cpp`,
  and `SonyArw2Decompressor.cpp`, at `e45d109`.
- [rawshift#63], for the lens correction array layout.
- [rawshift#276], for the range of lossy samples.

[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/Sony.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[LibRaw#824]: https://github.com/LibRaw/LibRaw/pull/824
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/src/librawspeed
[rawshift#63]: https://github.com/visualcommons/rawshift/issues/63
[rawshift#276]: https://github.com/visualcommons/rawshift/issues/276
