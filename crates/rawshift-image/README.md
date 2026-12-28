# rawshift-image

Still-image decoding and RAW processing for
[rawshift](https://github.com/visualcommons/rawshift).

This crate carries the full per-format feature system described below. Most
consumers should depend on the [`rawshift`](https://crates.io/crates/rawshift)
facade (which re-exports this crate behind a coarse `image` feature) rather than
depending on `rawshift-image` directly. Depend on this crate directly only when
you need fine-grained control — individual formats, or an explicit
hardware-decode backend pin (`hw-*`).

Format implementations live in independently publishable `rawshift-image-*`
leaf crates. This crate is the compatibility aggregator: its existing features
and APIs delegate to those leaves, while processing, transforms, camera data,
and the end-to-end RAW development pipeline remain here. Leaf crates share the
types and `FormatSniffer`/`ImageDecoder` contracts from `rawshift-image-core`.

## Format Support

| Format       | Decoding                                                                                 | Notes                                     |
| ------------ | ---------------------------------------------------------------------------------------- | ----------------------------------------- |
| Sony ARW     | [gamut-ifd](https://github.com/visualcommons/gamut) structure + in-repo LJPEG (Stabilizing) | Lossless, uncompressed, and lossy (ARW 2). ARW 1, ARW 6, M/S sizes, and pixel shift are unsupported. |
| Canon CR2    | [gamut-ifd](https://github.com/visualcommons/gamut) structure + in-repo LJPEG (Stabilizing)  | No sRaw or mRaw. See [Camera RAW](../../docs/SUPPORT.md#camera-raw). |
| Canon CR3    | [gamut-isobmff](https://github.com/visualcommons/gamut) boxes + [gamut-ifd](https://github.com/visualcommons/gamut) for embedded TIFF + in-repo CRX codec (Stabilizing) | RAW and C-RAW. No RAW burst. See [Camera RAW](../../docs/SUPPORT.md#camera-raw). |
| Canon CRW    | Custom CIFF parser (Incomplete)                                                          | Metadata only. No pixel decode.           |
| Adobe DNG    | [gamut-dng](https://github.com/visualcommons/gamut) (Stabilizing)                          | Includes Apple ProRAW (DNG 1.7 + JXL).    |
| Nikon NEF    | [gamut-ifd](https://github.com/visualcommons/gamut) structure + in-repo decompressor (Stabilizing)                  | Uncompressed, lossless, and lossy. No sNEF or High Efficiency. See [Camera RAW](../../docs/SUPPORT.md#camera-raw). |
| Fujifilm RAF | Custom RAF parser and decompressor (Stabilizing)                                                           | Uncompressed, and compressed X-Trans. No compressed Bayer and no Super CCD. See [Camera RAW](../../docs/SUPPORT.md#camera-raw). |
| JPEG         | [gamut-jpeg](https://github.com/visualcommons/gamut) (Stable)                             | Pure Rust. Baseline + progressive, grayscale/YCbCr/RGB/CMYK/YCCK; APP1/APP2 EXIF/XMP/ICC. |
| PNG          | [gamut-png](https://github.com/visualcommons/gamut) (Stable)                              | Pure Rust. Every colour type/bit depth incl. Adam7, eXIf/iCCP/XMP extraction, resource guards. |
| WebP         | [gamut-webp](https://github.com/visualcommons/gamut) (Stable)                             | Pure Rust VP8/VP8L; EXIF/XMP/ICC metadata. |
| GIF          | [gif](https://github.com/image-rs/image-gif) (Stable)                                    | Permanent exception to the gamut migration (AGENTS.md). |
| TIFF         | [gamut-tiff](https://github.com/visualcommons/gamut) (Stable)                              | Pure Rust. First page, 1/8/16-bit grey, RGB, palette, and CMYK, and 4-bit grey; uncompressed, PackBits, LZW, Deflate, CCITT, and JPEG. 32-bit and floating-point pages, and YCbCr ones without JPEG compression, are unsupported. EXIF/XMP/ICC metadata. |
| JXL          | [gamut-jxl](https://github.com/visualcommons/gamut) (Stable)                               | Pure Rust (jxl-rs). Reads the ICC profile, but not yet EXIF or XMP. |
| AVIF         | [gamut-avif](https://github.com/visualcommons/gamut), with [rawshift-hwdec](../rawshift-hwdec) hardware AV1 tried first under `hw` (Functional) | Pure Rust, no system AV1 library. 8/10/12-bit, 4:2:0 and 4:4:4, in software on every target; with `hw`/`hw-*`, AV1 Profile 0 goes to the hardware decoder first. The software decoder refuses streams that use intra block copy or film grain. |
| HEIC         | [gamut-heic](https://github.com/visualcommons/gamut) container/pipeline + [rawshift-hwdec](../rawshift-hwdec) hardware HEVC, or the system's FFmpeg through [rawshift-libav](../rawshift-libav) (Functional) | Requires `heic` feature. Container, metadata, and auxiliary enumeration always work; pixel decode needs a hardware HEVC decoder (`hw`/`hw-*`) or, on 64-bit linux-gnu, an installed FFmpeg 7, 8, or 9 (`libav`). It reports `HwDecoderUnavailable` without either, and `heic_decode_available` tells beforehand. |
| SVG          | [resvg/tiny-skia](https://github.com/linebender/resvg) (Functional)                      | Permanent exception to the gamut migration (AGENTS.md). |
| PPM          | [zune-ppm](https://github.com/etemesi254/zune-image/tree/dev/crates/zune-ppm) (Functional) | Netpbm family: P5, P6, P7, PFM. Permanent exception to the gamut migration (AGENTS.md). |

rawshift does not encode. To write an image, hand the decoded samples and the
metadata to an encoder of your choice, such as one of the gamut crates.

Note on implementations: the decoder library named for each compressed
format above is that format's **only implementation** — the one selected by
its decode feature flag (e.g. `jpeg-decode`). gamut is the backend for
every migrated format; the exceptions are the retained tier-4 aliases listed
under [Feature Flags](#feature-flags).

## HDR images

A PQ or HLG image keeps its samples when decoded, and `convert_to_srgb` refuses it.
To show one on an SDR screen, tone map it with `convert_hdr_to_srgb`:

```rust,ignore
use rawshift_image::prelude::*;

// The defaults are content up to 1000 cd/m², and sRGB white at 203 cd/m².
let options = HdrToSrgbOptions { peak_nits: 4000.0, ..Default::default() };
convert_hdr_to_srgb(&mut image, &options)?;
```

The peak is not read from the file, so set `peak_nits` where you know it. HDR gain
maps are not applied.

## Feature Flags

Cargo features are organised in tiers, from high-level bundles down to
infrastructure flags. gamut is the backend: every gamut-backed decode
feature pulls its `gamut-*` crate directly, so the tier-4 implementation
layer has collapsed to three retained aliases — the permanent exceptions
(GIF/SVG/PPM) listed under tier 4 below.

1. **Bundle features** — coarse, ready-made groupings.
   - `default` — `jpeg`, `png`, `webp`, `jxl`, `gif`, `tiff`, `ppm`.
   - `full` — every format, `serde`, all RAW formats, `hw`, and `libav`.
   - `experimental` — all RAW formats (`raw-stabilizing` + `raw-incomplete`).
   - `raw-stabilizing` — RAW formats whose decoded samples are proven on camera files (ARW, CR2, CR3, DNG, NEF, RAF).
   - `raw-incomplete` — RAW formats with metadata but no pixel decode yet (CRW).
2. **Format features** — one per image format.
   - `jpeg`, `png`, `webp`, `jxl`, `avif`, `tiff`, `gif`, `heic`, `svg`, `ppm`
   - `arw`, `cr2`, `cr3`, `crw`, `dng`, `nef`, `raf` — RAW
3. **Decode features** — one per format. rawshift does not encode, so tier 2 selects
   the same thing.
   - gamut-backed formats: `jpeg-decode`, `png-decode`, `webp-decode`, `jxl-decode`,
     `avif-decode`, `tiff-decode`, `heic-decode` — each has a single gamut-backed implementation
     (`gamut-jpeg` / `gamut-png` / `gamut-webp` / `gamut-jxl` / `gamut-avif` / `gamut-tiff` / `gamut-heic`)
     and pulls it directly, with no tier-4 layer below it. (`avif-decode` is pure Rust and needs no `hw` flag; `heic-decode` reads
     containers and metadata on its own, and its pixel decode needs a hardware
     HEVC backend or the system's FFmpeg — see `hw` and `libav` under tier 5.)
   - Exception formats: `gif-decode`, `svg-decode`, `ppm-decode` — each is an alias for its
     retained tier-4 implementation feature (see tier 4).
   - RAW formats: `arw-decode`, `cr2-decode`, `cr3-decode`, `crw-decode`,
     `dng-decode`, `nef-decode`, `raf-decode` — RAW formats have a
     single in-repo implementation, so there is no tier-4 layer below them.
4. **Implementation features** — three retained aliases, named
   `format-decode-impl`. The gamut migrations collapsed this tier for every
   gamut-backed format; these remain:
   - `gif-decode-gif`, `svg-decode-resvg`, `ppm-decode-zune` — permanent
     exceptions to the gamut migration (AGENTS.md upstream-first policy).
5. **Infrastructure / linking features** — cross-cutting, not tied to one format.
   - `ifd-parser` — the gamut-ifd TIFF/IFD structure engine used by the
     TIFF-based RAW decoders and format detection.
   - `serde` — `Serialize`/`Deserialize` for metadata and option types.
   - `zune-runtime` — `zune-core` codec primitives; pulled by zune-backed impls.
   - `exif` — typed EXIF reading via the gamut metadata stack (`gamut-exif`,
     `gamut-metadata`, `gamut-xmp`); pulled by impls that touch EXIF.
   - `hw` — hardware still-frame decode via `rawshift-hwdec`, selecting the
     **native** backend for the compile target (VideoToolbox on Apple, VAAPI on
     linux-gnu, MediaCodec on Android — the permanent matrix in
     `docs/SUPPORT.md`). Valid everywhere; targets with no hardware decode API
     get a build warning and the no-backend stub.
   - `hw-videotoolbox` / `hw-vaapi` / `hw-mediacodec` — pin one explicit
     backend; **`compile_error!` on any other target** (verified feature
     flags). Without any `hw` flag, AVIF decodes in software. Without `libav`
     either, `heic` is a valid container/metadata-only build whose pixel decode
     returns `RawError::HwDecoderUnavailable`.
   - `libav` — HEIC decode without a GPU, through FFmpeg 7, 8, or 9 where it is
     installed on 64-bit linux-gnu. It is opened at run time, and neither linked nor
     bundled. Valid everywhere; other targets get a stub that finds no decoder. With
     `hw` too, the GPU is asked first for 8- and 10-bit 4:2:0 only. See
     [`docs/SUPPORT.md`](../../docs/SUPPORT.md).

   The `zune-runtime` / `exif` features are pulled in automatically by the
   format implementations that need them — they exist so that a minimal
   `rawshift-image` build links no decoder/metadata crate it does not use.

Resolution example: enabling `default` pulls in `ppm` → `ppm-decode` →
`ppm-decode-zune` → the `zune-ppm` crate. Every format currently has
exactly one implementation (gamut for migrated formats, the retained alias's
backend otherwise), selected per call through `DecodeOptions`.

## License

Licensed under [MPL-2.0](../../LICENSE).
