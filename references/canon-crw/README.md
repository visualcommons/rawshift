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
| `0x1031` | SensorInfo: width at index 1, height at 2, borders (left, top, right, bottom) at 5 to 8 |
| `0x1835` | Decoder table: u32 table number, then data offset and length at 2 and 3 |
| `0x2005` | Sensor data |
| `0x2007` / `0x2008` | JPEG preview / thumbnail |
| `0x10a9`, `0x0032`, `0x102c`, `0x1030` | [White balance](#white-balance), depending on the body |

### White balance

The tag depends on the body. This is how `ciff.cpp` in [LibRaw] reads it:

| Bodies | Tag | Content |
| --- | --- | --- |
| EOS D60, 10D, 300D | `0x10a9` | Table of presets, RGGB, then the black levels |
| EOS D30 | `0x0032`, 768 bytes | Table of reciprocal values, RGGB |
| PowerShot Pro90 IS, G1 | `0x102c` | As-shot values |
| PowerShot G2, S30, S40 | `0x102c`, and `0x0032` for the presets | As-shot values, GRBG; the presets are not encrypted |
| PowerShot G3, G5, S45, S50 | `0x0032`, 2048 bytes | Table of presets, GRBG, not encrypted |
| PowerShot G6, S60, S70, Pro1 | `0x0032`, 3072 bytes (Pro1: 2048) | The same, encrypted |
| Bodies without `0x10a9` | `0x1030` (WhiteSample) | 8x8 sample of a white area, encrypted; LibRaw uses it only for some white balance settings |

The encrypted values are u16 words XORed alternately with `0x0410` and `0x45f3`.
In `0x0032`, a first word of `0x0410` marks an encrypted table and zero a plain one.
In `0x1030`, the samples are packed MSB-first into those words, at 10 or 12 bits
each. See `ciff_block_1030` in [LibRaw].

## Sensor data

Tag `0x2005` holds, in order:

1. **Low bits**, on most bodies: 2 bits per pixel, four pixels to a byte, for
   `width x height / 4` bytes.
2. **514 bytes** of unknown content.
3. **The compressed stream**, giving the upper 10 bits, or all of them on bodies
   without low bits.

The compressed stream is close to baseline JPEG entropy coding, but without a DCT
and without markers. Bits are read MSB-first, and a zero byte follows each `0xff`.

- Pixels come in blocks of 64 in reading order. The first value uses one Huffman
  table and the other 63 use another. The table number (0 to 2) picks the pair.
- A symbol holds a zero-run length and a bit count, as in JPEG. Values are
  differences, not frequency coefficients.
- Each value is added to the previous one of the same column parity. Both
  predictors restart at 512 on each row. The first difference of a block also
  accumulates from block to block.

With low bits present, the final 12-bit value is the 10-bit value times 4, plus the
low bits. See `CrwDecompressor.cpp` in [rawspeed] and `canon_load_raw` in
[LibRaw], which derives from Dave Coffin's dcraw.

Nothing is known in the file that declares the low bits. LibRaw guesses from
whether each `0xff` near the start is followed by zero, and rawspeed uses a list of
cameras.

## rawshift today

As of [rawshift#95], in `crates/rawshift-image-crw/src/decoder.rs`:

- Reads the header length, then walks the root block and those nested in it.
- Reports make, model, the sensor size and image area from SensorInfo, and where
  the sensor data is. A file without SensorInfo is refused.
- Assumes 12 bits, RGGB, and black 0. Does not read the decoder table, white
  balance, or the embedded JPEGs.
- `decode_raw` always returns `Unsupported`.

Files of the EOS D30 and 10D and the PowerShot G5 and G6 are in the fixtures
([rawshift#88]). Make, model, sensor size, and bit depth are tested on them against
[LibRaw]. Sensor data is [rawshift#158].

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| CRW-1 | Which field declares the low bits? | Open | Both decoders work around it. Compare the metadata of bodies with and without them. |
| CRW-2 | What are the 514 bytes before the compressed stream? | Open | Every decoder skips them. |
| CRW-3 | What do tag locations 2 and 3 (`0x8000`, `0xc000`) mean? | Open | Not described by the sources, and not needed. |
| CRW-4 | How are the WhiteSample values encrypted? | Resolved | XORed with two alternating 16-bit keys. [See above](#white-balance), from `ciff_block_1030` in [LibRaw]. |

## Sources

- [canon-raw]: Phil Harvey, "The Canon RAW (CRW) File Format", revised
  21 March 2018. It cites Canon's own CIFF specification.
- [ExifTool], Phil Harvey and contributors: `CanonRaw.pm`, at `e326221`.
- [LibRaw], building on dcraw: `src/metadata/ciff.cpp` and
  `src/decoders/decoders_dcraw.cpp`, at `a8f6488`.
- [rawspeed], the darktable project: `CiffParser.cpp`, `CrwDecoder.cpp`, and
  `CrwDecompressor.cpp`, at `e45d109`.

[canon-raw]: https://exiftool.org/canon_raw.html
[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/CanonRaw.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6/src/librawspeed
[rawshift#88]: https://github.com/visualcommons/rawshift/issues/88
[rawshift#95]: https://github.com/visualcommons/rawshift/issues/95
[rawshift#158]: https://github.com/visualcommons/rawshift/issues/158
