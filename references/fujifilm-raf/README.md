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
| `0x0110` / `0x0111` | Image area on the full sensor: origin, top first / size, height first |
| `0x0121` | RAW image size |
| `0x0130` | Fuji layout flags. [LibRaw] takes the sensor for a Super CCD, with diagonal rows, if bit 3 of the second byte is clear |
| `0x0131` | X-Trans colour layout, 36 bytes; present only on X-Trans sensors |
| `0x2000` to `0x2ff0` | White balance presets, GRGB |
| `0x4000` | Black level, u16, GRGB. [LibRaw] averages a second set of four if there is one |
| `0xc000` | RAFData, a further block that varies by model |

[LibRaw] reads the 36 layout bytes in reverse order, as colours 0 to 2 for red,
green, and blue, row by row from the corner of the full sensor. The compressed files of
the X-T2 and X-T4 confirm this: the codec stores a value only where that layout has a pixel
of the colour.

The image area need not start where the X-Trans layout does. The X-T4 states column 6
and row 13, and the X-T2 column 16 and row 16 or 21. The layout of `0x0131` counts from the
corner of the sensor, so its phase in the area follows from the origin. [LibRaw]
(`src/utils/open.cpp`) moves the origin on to the next multiple of 6 instead, and loses up
to five rows and columns.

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
model, and [rawspeed] records them as hints in `data/cameras.xml`. It and [LibRaw]
infer the packing from the size of the data, and read samples of 16 bits as
little-endian unless the file is big-endian. The X-A1 packs 12 bits with the lowest bits
first. For the X-A3, X-A5, X-A7, X-A10, X-T100, X-T200, XF10, and some FinePix models,
[rawspeed] takes the highest bits of a little-endian 32-bit word first. Super CCD
sensors are rotated by 45 degrees, and some models store two exposures.

**X-Trans or Bayer** cannot be told from the model prefix. These X-branded
models are Bayer in [rawspeed]'s `data/cameras.xml`: the X-A series, X-T100, X-T200,
X-S1, X10, XF1, XF10, and the original X100, though its successors (X100S onwards)
are X-Trans. The GFX bodies are also Bayer. Use tag `0x0131`, or the type field
below. The Bayer pattern is RGGB on most of them, and BGGR on the X-S1, X10, XF1,
and FinePix F900EXR, HS10, and HS50EXR (`data/cameras.xml`).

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

- Each block is a vertical strip 768 pixels wide, and is independent of the others. The
  last one is coded at the full width too.
- A line covers six sensor rows, for X-Trans and for Bayer.
- Every colour keeps its own line history. Even positions are predicted by
  interpolation and odd positions by neighbours. In some X-Trans positions an even
  pixel is only interpolated and has no coded difference.
- The coded rows come in pairs, with their samples interleaved. In each row the odd
  samples start once five even ones are decoded, because they use both neighbours.
- Differences use adaptive Golomb coding with 41 contexts chosen from local
  gradients, much like JPEG-LS but not compatible with it.
- Lossy mode quantises the differences in steps of 2q + 1, with the quantiser byte q. In
  flat areas it uses the smaller steps of up to three fixed quantisers, for q of 0, 1, and
  2, as far as those are below the q of the line.

## rawshift today

As of [rawshift#176], in `decoder.rs` and `compressed.rs` of `crates/rawshift-image-raf/src`:

- Reads the sensor data block at `0x64` and its size at `0x68`, and the IFD behind
  `0xf000` if the block has a TIFF structure.
- Takes the sensor size from `0xf001` and `0xf002`, or else from directory tag
  `0x0100`. A file with neither is refused.
- Decodes one sample per 16 bits, when the data has that size. The byte order is
  that of the TIFF structure, and little-endian without one, as in [rawspeed].
- Decodes packed 12-bit samples of the X-A1, and lossless and lossy compressed data of
  X-Trans sensors at 14 bits, the depth of every compressed sample file.
- Returns `Unsupported` for compressed data of Bayer sensors and packed samples of other
  models ([rawshift#177]), compressed data of 12 or 16 bits, data of two frames, and
  Super CCD sensors.
- Is X-Trans if tag `0x0131` is present, and uses the layout from that tag.
  Other sensors are RGGB, or BGGR on the models that [rawspeed] lists as such.
- Refuses a file whose block has a TIFF signature but does not give the offset and
  length of the samples.
- Takes black from `0xf00a`, then `0x4000`, and otherwise 0. The bit depth is
  `0xf003`, or else 14.
- Gives each Bayer position its own level from `0x4000`, with the second green in
  the blue rows as in [LibRaw]. X-Trans sensors get the average of the four, because
  black is kept for a 2x2 block.
- Takes the image area from `0x0110` and `0x0111`, exactly as stated. Without them, or if
  the area does not fit the sensor, it is the full sensor.
- Does not read white balance or the second frame.

The sensor values of files from the X-A1 (packed 12 bits), X-T2 (unpacked and lossless),
and X-T4 (lossless and lossy) match LibRaw 0.22.3. So do their image areas, once the origin
is moved on to a multiple of 6 for X-Trans as LibRaw does.

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| RAF-1 | What are the header fields `0x70`, `0x74`, and `0x88` to `0x90`? | Open | Unnamed in ExifTool, and not needed. |
| RAF-2 | What are `0xf004` to `0xf006`, `0xf009`, `0xf013`, and `0xf014`? | Open | Compare across bodies and settings. |
| RAF-3 | How are the parameters in `0xf00b`, `0xf00f`, and `0xf010` scaled? | Open | Names are known, units are not described by the sources. |
| RAF-4 | Does the file declare the packing of uncompressed samples? | Open | Decoders infer it from size and a camera list. |

## Sources

- [ExifTool], Phil Harvey and contributors: `FujiFilm.pm`, at `e326221`.
- [LibRaw], LibRaw LLC: `src/metadata/identify.cpp`, `src/metadata/fuji.cpp`,
  `src/utils/open.cpp`, and
  `src/decoders/fuji_compressed.cpp` (Alexey Danilchenko), at `a8f6488`.
- [rawspeed], the darktable project: `RafDecoder.cpp`, `FujiDecompressor.cpp`, and
  `data/cameras.xml`, at `e45d109`.

[ExifTool]: https://github.com/exiftool/exiftool/blob/e326221318b6a720bc2009e9594a32975968f3da/lib/Image/ExifTool/FujiFilm.pm
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[rawspeed]: https://github.com/darktable-org/rawspeed/tree/e45d1091f5ed56d8a1485a29d49cc5300af1cfe6
[rawshift#176]: https://github.com/visualcommons/rawshift/issues/176
[rawshift#177]: https://github.com/visualcommons/rawshift/issues/177
