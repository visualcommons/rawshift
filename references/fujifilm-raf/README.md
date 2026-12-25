# Fujifilm RAF

## Scope

Fujifilm RAW (`.raf`) from FinePix, X, and GFX cameras, with Bayer, X-Trans, and
Super CCD sensors.

## Container

A custom big-endian header that points to a JPEG, a metadata directory, and the
sensor data. Sources: `FujiFilm.pm` in [ExifTool], and `identify.cpp` in [LibRaw].

| Offset | Size | Content |
| --- | --- | --- |
| `0x00` | 16 | `FUJIFILMCCD-RAW ` |
| `0x10` | 12 | Format version and camera ID |
| `0x1c` | 32 | Camera model |
| `0x3c` | 4 | Firmware or format version |
| `0x54` / `0x58` | 4 / 4 | JPEG offset / length |
| `0x5c` / `0x60` | 4 / 4 | **RAF directory** offset / length |
| `0x64` / `0x68` | 4 / 4 | **Sensor data block** offset / length |
| `0x6c` | 4 | Compression: 0 none, 2 lossless, 3 lossy; not on old versions |
| `0x78` / `0x7c` | 4 / 4 | Second RAF directory, for two-frame files |
| `0x80` / `0x84` | 4 / 4 | Second sensor data block |

The embedded JPEG holds the Exif data and MakerNote.

### RAF directory

A big-endian u32 entry count. Each entry is a u16 tag, a u16 length, and that many
bytes of data.

| Tag | Content |
| --- | --- |
| `0x0100` | Full sensor size, height first |
| `0x0110` / `0x0111` | Crop origin / size |
| `0x0121` | RAW image size |
| `0x0130` | Fuji layout flags, for Super CCD |
| `0x0131` | X-Trans colour layout, 36 bytes; present only on X-Trans sensors |
| `0x2000` to `0x2ff0` | White balance presets, GRGB |
| `0x4000` | Black level |
| `0xc000` | RAFData, a further block that varies by model |

LibRaw stores the 36 layout bytes in reverse order. Check orientation against a
real image before using them.

### Sensor data block

On newer models the block starts with a TIFF structure. Its IFD points through
`0xf000` to a second IFD:

| Tag | Content |
| --- | --- |
| `0xf001` / `0xf002` | Width / height |
| `0xf003` | Bits per sample |
| `0xf007` / `0xf008` | Sensor data offset / length |
| `0xf00a` | Black level, 4 values for Bayer or 36 for X-Trans |
| `0xf00b`, `0xf00f`, `0xf010` | Distortion, chromatic aberration, and vignetting parameters |
| `0xf00c` to `0xf00e` | White balance |

On older models the samples start directly.

## Sensor data

**Uncompressed** samples take 12, 14, or 16 bits. Packing and byte order vary by
model, and [rawspeed] records them as hints in `data/cameras.xml`. Super CCD
sensors are rotated by 45 degrees, and some models store two exposures.

**X-Trans or Bayer** cannot be told from the model prefix. These X-branded
models are Bayer in [rawspeed]'s `data/cameras.xml`: the X-A series, X-T100, X-T200,
X-S1, X10, XF1, XF10, and the original X100, though its successors (X100S onwards)
are X-Trans. The GFX bodies are also Bayer. Use tag `0x0131`, or the type field
below.

### Compressed

Lossless and lossy compression share one codec. Alexey Danilchenko
reverse-engineered it in 2016. See `fuji_compressed.cpp` in [LibRaw] and
`FujiDecompressor.cpp` in [rawspeed].

A 16-byte big-endian header, in order:

| Size | Content |
| --- | --- |
| 2 | Signature `0x4953` |
| 1 | 1 for lossless, 0 for lossy [LibRaw]; rawspeed calls it a version and accepts only 1 |
| 1 | Sensor: 16 for X-Trans, 0 for Bayer |
| 1 | Bits: 12, 14, or 16 |
| 2 | Height |
| 2 | Width, rounded up to whole blocks |
| 2 | Width |
| 2 | Block width, 768 |
| 1 | Blocks per row |
| 2 | Line count, height / 6 |

A big-endian u32 size per block follows. For lossy files there is then one
quantiser byte per block and line, stored block by block. The padding differs
[LibRaw]:

- The size table is padded to 16 bytes as a whole.
- In the quantiser table, **each block's run** of line bytes is padded to 16, so the
  table takes `blocks x align16(lines)` bytes. The compressed data follows it.

The codec:

- Each block is a vertical strip 768 pixels wide, and is independent of the others.
- A line covers six sensor rows, for X-Trans and for Bayer.
- Every colour keeps its own line history. Even positions are predicted by
  interpolation and odd positions by neighbours. In some X-Trans positions an even
  pixel is only interpolated and has no coded difference.
- Differences use adaptive Golomb coding with 41 contexts chosen from local
  gradients, much like JPEG-LS but not compatible with it.
- Lossy mode quantises the differences and switches between several sets of
  gradient tables, using the quantiser byte.

## rawshift today

Checked at `cf33081`, in `crates/rawshift-image-raf/src/decoder.rs`:

- Takes `0x5c` as the sensor data offset and `0x64` as its size. By the layout
  above, these are the **directory offset** and the **sensor data offset**.
- Skips 32 bytes, then reads big-endian u16 samples. Packed and compressed data
  are not handled.
- Takes the size from the JPEG preview, or else assumes 6240 x 4168.
- Decides X-Trans by model name (`is_xtrans_model`), which is wrong in both
  directions. The X-A series, X-T100, X-T200, X-S1, original X100, GFX100S,
  GFX100S II, GFX100 II, and GFX100RF are Bayer but count as X-Trans. The GFX names
  match because they contain `X100`; `GFX 100`, with a space, does not match. The
  X-M1, X-M5, X20, X30, X70, XQ1, and XQ2 are X-Trans but count as Bayer.
- Assumes black 512.

These come from reading the code. There is no RAF sample in the fixtures
([rawshift#88]).

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| RAF-1 | What are the header fields `0x70`, `0x74`, and `0x88` to `0x90`? | Open | Unnamed in ExifTool, and not needed. |
| RAF-2 | What are `0xf004` to `0xf006`, `0xf009`, `0xf013`, and `0xf014`? | Open | Compare across bodies and settings. |
| RAF-3 | How are the parameters in `0xf00b`, `0xf00f`, and `0xf010` scaled? | Open | Names are known, units are not described by the sources. |
| RAF-4 | Does the file declare the packing of uncompressed samples? | Open | Decoders infer it from size and a camera list. |

## Sources

- [ExifTool], Phil Harvey and contributors: `FujiFilm.pm`, at `e326221`.
- [LibRaw], LibRaw LLC: `src/metadata/identify.cpp`, `src/metadata/fuji.cpp`, and
  `src/decoders/fuji_compressed.cpp` (Alexey Danilchenko), at `a8f6488`.
- [rawspeed], the darktable project: `RafDecoder.cpp`, `FujiDecompressor.cpp`, and
  `data/cameras.xml`, at `e45d109`.

[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/FujiFilm.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6
[rawshift#88]: https://github.com/visualcommons/rawshift/issues/88
