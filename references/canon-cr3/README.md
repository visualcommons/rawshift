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
- **`IAD1`**, sensor geometry: the crop and the masked border areas. Coordinates
  are inclusive.

## Sensor data

The image is split into tiles, each tile into four planes (one per CFA position),
and each plane into subbands. A header at the start of the track data lists all of
them as nested marker records, each with its size:

| Level | Version `0x100` | Version `0x200` |
| --- | --- | --- |
| Tile | `ff01` | `ff11` |
| Plane | `ff02` | `ff12` |
| Subband | `ff03` | `ff13` |

Version `0x200` also carries quantiser data per tile.

| Mode | Encoding type | Wavelet levels | Subbands per plane |
| --- | --- | --- | --- |
| RAW (lossless) | 0 | 0 | 1 |
| C-RAW (lossy) | 0 | 3 | 10 |
| RAW burst | 3 | see `CMP1` | see `CMP1` |

- **Entropy coding** is adaptive Golomb-Rice with a run mode and median prediction.
  It resembles JPEG-LS but is not compatible with it.
- **C-RAW** applies a LeGall 5/3 wavelet and quantises the subbands.
- **Encoding type 3** stores a luma-like plane and difference planes in place of
  CFA planes. They are converted back to RGGB after decoding.

`crx.cpp` in [LibRaw], written by Alexey Danilchenko in 2018 and 2019, is the
original open decoder. [canon_cr3] describes the same stream in prose, and relates
it to Canon's patent application US 2016/0323602 A1.

## rawshift today

As of [rawshift#88], in `crates/rawshift-image-cr3/src/decoder.rs`:

- Reads make and model from `CMT1` and dimensions from the largest track.
- Assumes 14 bits, RGGB, and black 0. It does not read `CMP1` or `IAD1`.
- `decode_raw` returns an error: the CRX codec is not implemented.

Files of the EOS M50 and EOS R6 are in the fixtures, as RAW and C-RAW. Detection and
metadata are tested on them, and sensor data is [rawshift#157]. For the EOS R6 the track
states the picture, 5472 x 3648, where [LibRaw] finds a sensor of 5568 x 3708 in `CMP1`.
For the EOS M50 both are 6288 x 4056. So the reported sensor size can leave out the
borders.

## Open questions

| ID | Question | Status | Notes |
| --- | --- | --- | --- |
| CR3-1 | What do the unnamed fields of the extended `CMP1` header mean? | Open | Known decoders do without most of them. |
| CR3-2 | When is encoding type 1 used? | Open | LibRaw accepts it, but no camera mode is documented for it. |
| CR3-3 | Why is `IAD1` wrong in 1.6x crop mode? | Open | Noted in [canon_cr3]. Compare with MakerNote SensorInfo. |
| CR3-4 | How is the Dual Pixel track combined with the main image? | Open | CR2 stores a sum and one half. Whether CR3 does the same is not confirmed. |
| CR3-5 | What are `CNOP`, `CTBO` record 4, and `CTMD` record type 3? | Open | Not needed for decoding. |

## Sources

- [canon_cr3]: Laurent Clévy and contributors, at `151c1a9`.
- [LibRaw], LibRaw LLC: `src/decoders/crx.cpp` (Alexey Danilchenko) and
  `src/metadata/cr3_parser.cpp`, at `a8f6488`.

[canon_cr3]: https://github.com/lclevy/canon_cr3/tree/151c1a965775ef409ace17714c24ed491cfcf9c4
[LibRaw]: https://github.com/LibRaw/LibRaw/tree/a8f6488f4403ea3bd8d7ec6b16e904b2e82b89b3/src
[rawshift#157]: https://github.com/visualcommons/rawshift/issues/157
[rawshift#88]: https://github.com/visualcommons/rawshift/issues/88
