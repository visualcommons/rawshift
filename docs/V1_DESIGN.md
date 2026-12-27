# rawshift v1 Design

The finalized shape of rawshift v1: full dependence on
[gamut](https://github.com/visualcommons/gamut) wherever it covers the ground,
upstream-first for every gap (see the policy in [AGENTS.md](../AGENTS.md)),
hardware codestream decode for HEVC/AV1, and video outside gamut's charter.
**v1 is the clean final state: 0.x source compatibility is a non-goal.**

gamut is consumed as versioned crates.io dependencies managed in the workspace
`Cargo.toml` (see README "Updating gamut dependencies" for the procedure). For now a
`[patch.crates-io]` block replaces them with one pinned git commit.

## Workspace layout

```
rawshift/                      facade — features: image (default), video, serde, hw, hw-*, libav, full
├── crates/rawshift-core       #![forbid(unsafe_code)]; deps: gamut-core, gamut-color, serde(opt)
├── crates/rawshift-image-core shared image/error/capability contracts
├── crates/rawshift-image      compatibility aggregator plus processing, transforms, and camera data
├── crates/rawshift-image-*    one publishable leaf per format (ARW through WebP)
├── crates/rawshift-image-{metadata,ifd,ljpeg}
│                              focused support shared by the format leaves
├── crates/rawshift-hwdec      all platform FFI; hardware decode of HEVC + AV1 stills and of
│                              HEVC sequences (VideoToolbox / libva / NDK MediaCodec)
├── crates/rawshift-libav      all FFmpeg FFI; software decode through the system's FFmpeg
├── crates/rawshift-video      video aggregator: open, tracks, metadata, frames
└── crates/rawshift-video-{core,isobmff,matroska,avi,mxf,hwdec}
                               shared video types, one leaf per container family, and the
                               rawshift-hwdec adapter
```

## rawshift-core

Charter: only types needed by both image and video.
Modules: `image` (geometry and sensor types), `color`, `codec`, `metadata`.

| Type | v1 disposition |
| --- | --- |
| `Size` | deleted → re-export `gamut_core::Dimensions` |
| `Point`, `Rect` | kept (`Rect { origin: Point, size: Dimensions }`) |
| `RawImage`(+Builder), `CfaPattern`, `XTransPattern`, `white_level_from_bit_depth` | kept unchanged (sensor domain); bridge to `gamut_dng` types lives in rawshift-image |
| `RgbImage` | deleted from rawshift-core → rawshift-image-core wrapper over `ImageBuf<Rgb16>` |
| `pixel.rs` (`Sample`/`FromF32`/`Rgb<S>`/`Rgba<S>`) | deleted → re-export gamut-core `Sample`/`Pixel` markers; f32 stays transform-internal scratch |
| `ColorSpace` | deleted → new `ColorDescription` (CICP primaries+transfer pair; consts `SRGB`, `LINEAR_SRGB` (pipeline working space), `DISPLAY_P3`, `REC2020`, `UNSPECIFIED`; ICC-authoritative spaces such as Adobe RGB map to `UNSPECIFIED` with the preserved ICC profile as the authority); manual serde via CICP code points, because gamut's own derives write variant names |
| `BitDepth` | deleted → re-export `gamut_color::BitDepth` |
| `CodecId`/`CodecInfo`/`CodecDirection`, `MetadataEmbedOptions` | kept (no gamut equivalent; video-shared / policy layer) |
| `ImageMetadata` + typed structs + `extra` table, `MetadataValue/Key/Namespace/Entry`, `URational`/`SRational` | kept — camera color science is rawshift's domain; gamut-metadata is the carrier; bridge `to_gamut`/`from_gamut` in rawshift-image |
| `MetadataExtractor` | kept, renamed `ExtractMetadata` (collision with gamut trait) |
| `IccProfile` | deleted → gamut-icc profile type (full ICC.1:2022) |

Root re-exports: gamut-core (`Dimensions, ImageBuf, ImageRef, Sample, Pixel,
ColorModel`, pixel markers) and gamut-color (`ColorPrimaries,
TransferCharacteristics, BitDepth`).

## High-level image API

```rust
pub struct RgbImage { buf: ImageBuf<Rgb16>, color: ColorDescription,
                      baseline_exposure: Option<f32>, default_crop: Option<Rect> }
// new / with_color / from_buf / size / width / height / color /
// baseline_exposure / default_crop / as_buf() -> &ImageBuf<Rgb16> /
// into_buf() / into_data() / data() / data_mut() / replace_data() /
// set_color / set_baseline_exposure / set_default_crop
```

- Detection/probe: `detect_standard_format`, `probe_standard_image`,
  `read_standard_image_metadata` (shapes kept; `Dimensions`/`ColorDescription`).
- Decode: `decode_standard_image(_with)`; everything normalizes to `Rgb16`
  (u8×257, gray expanded, alpha dropped) and keeps the file's colour space: the
  image is tagged from its CICP code points or ICC profile, `UNSPECIFIED` where
  CICP cannot express it or `ColorDescription` does not model its code points,
  with the ICC preserved in metadata. A JXL without a profile is tagged from its
  structured colour encoding. GIF, SVG, and PPM are tagged sRGB.
  `decode_jxl_partial` is gone: gamut-jxl 1.0 decodes truncated streams
  (`JxlDecoder::decode_partial`), but rawshift has no API for it yet.
- Colour conversion: `convert_to_srgb` takes SDR spaces and refuses PQ and HLG.
  `convert_hdr_to_srgb(image, &HdrToSrgbOptions { peak_nits, target_nits })` tone maps
  those two through gamut-tonemap. Decoding never tone maps.
- Encode: `encode_rgb_image{,_to_vec,_to_writer}(image, metadata, …, options)`.
- RAW: `RawFile<R>::{open, open_as, format, metadata, thumbnail, decode_raw,
  process, export, is_linear_raw_dng}`; `ProcessingOptions` unchanged.
- Working format: u16 interleaved end-to-end; f32 transform-internal only.
- Errors: `RawError` gains `Gamut { context, source: gamut_core::Error }`,
  `HwDecoderUnavailable { codec, reason }`, `LimitExceeded { context, reason }`,
  and `FormatMismatch { expected, found }`; backend-specific variants deleted.
- Registry: `available_decoders/encoders()` report the compiled backends with
  hand-maintained pinned versions. The HEIC entry reports the
  container/pipeline decoder (always compiled with the feature); whether the
  codestream can be decoded on this machine is runtime-conditional — probe
  with `heic_decode_available()`. AVIF always decodes in software;
  `avif_hw_decode_available()` reports whether hardware is tried first.

Options are **format-keyed** (the backend-selection axis is gone — gamut is
the backend). Every variant is format-named; where a non-gamut backend
remains (the permanent exceptions) the *config struct* names it honestly
(`GifDecodeConfig`, `ResvgDecodeConfig`, `ZunePpmDecodeConfig`). Config structs are
rawshift-owned mirrors of committed gamut knobs; see the tables below.

### DecodeOptions

| Variant | Fields (defaults) |
| --- | --- |
| `Png` | `max_width`, `max_height`, `max_image_bytes`, `max_metadata_bytes` (all None = gamut defaults; hostile-input resource guards) |
| `Svg` | `dpi: f32` (96.0) |
| `Avif`, `Heic`, `Tiff` | `limits: DecodeLimits` (gamut defaults: 32768 pixels per side, 2^28 pixels, no byte budget) |
| `Jpeg`, `WebP`, `Jxl`, `Gif`, `Ppm` | — (empty config types reserved for future knobs. JPEG, WebP, and JXL decode under gamut's default limits; rawshift does not expose their `with_limits` yet) |

### EncodeOptions

| Variant | Fields (defaults) |
| --- | --- |
| `Png` | `common`, `compression` (Default), `filter` (MinSumAbs), `auto_reduce` (false) |
| `Jpeg` | `common`, `quality: u8` (90), `subsampling` (4:2:0), `progressive` (false), `restart_interval: u16` (0), `density` (1:1 aspect ratio) |
| `WebP` | `common`, `mode` (Lossy), `quality: u8` (75, lossy only), `effort: u8` (4 lossy, 0 lossless) |
| `Avif` | `common`, `lossless: bool` (true), `quality: u8` (80, lossy only); `common.bit_depth` of `Ten` or `Twelve` codes that depth, `Eight` and `Sixteen` code 8 bits |
| `Jxl` | `common`, `lossless: bool` (true), `distance: f32` (1.0), `effort: u8` (7), `use_container` (false), `coded_bit_depth` (None) |
| `Tiff` | `common`, `compression` (Deflate; or `Lzw`, `PackBits`, `None`) |
| `Dng` | `software`, `embed_exif`, `embed_gps`, `c2pa_reserve` (own config shape; LinearRaw 16-bit uncompressed). `software` and `embed_gps` have no effect yet |

`CommonEncodeOptions { metadata: MetadataEmbedOptions (all true), bit_depth:
BitDepth (Sixteen where supported), c2pa_reserve: Option<usize> (None) }`.

## Format capability matrix

| Format | Decode | Encode | Backend |
| --- | --- | --- | --- |
| JPEG | ✅ | ✅ | gamut-jpeg |
| PNG | ✅ | ✅ | gamut-png |
| WebP | ✅ | ✅ | gamut-webp (pure Rust VP8/VP8L) |
| JXL | ✅ (pure Rust) | ✅ (libjxl via gamut-jxl-sys) | gamut-jxl |
| TIFF | ✅ (1/8/16-bit, 4-bit grey, JPEG) | ✅ (8/16-bit RGB) | gamut-tiff |
| AVIF | ✅ software, hardware first under `hw` | ✅ (8/10/12-bit RGB, lossless or lossy) | gamut-avif, plus rawshift-hwdec AV1 under `hw` |
| HEIC | ✅ hardware under `hw`, the system's FFmpeg under `libav` | — | gamut-heic container + rawshift-hwdec or rawshift-libav HEVC |
| DNG | ✅ | ✅ | gamut-dng |
| GIF / SVG / PPM | ✅ | — | `gif` / `resvg` / `zune-ppm` (permanent exceptions) |
| APV | detect-only | — | magic bytes |
| ARW / CR2 / NEF / RAF | ✅ (in-repo; the storage variants in [SUPPORT.md](./SUPPORT.md#camera-raw)) | — | gamut-ifd engine + rawshift tag catalogue |
| CR3 / CRW | metadata only | — | gamut-isobmff + gamut-ifd (CR3); in-repo CIFF reader (CRW) |

## Feature flags & compile boundaries

Defaults: `jpeg, png, webp, jxl-decode, gif, tiff, ppm` — `jxl-encode` is
excluded from defaults because it wraps the reference libjxl (cmake + C++
toolchain via gamut-jxl-sys); it is part of `jxl` and `full`. Formats compose
`<format>-decode`/`<format>-encode`. Bundles: `raw-stabilizing` (arw,
cr2, dng, nef, raf), `raw-incomplete` (cr3, crw), `experimental`, `serde`, and
`full` = all formats + serde + experimental + `hw` + `libav`.

Hardware backends are **verified feature flags**:

- `hw` — the native backend for the compile target (VideoToolbox on Apple,
  VAAPI on linux-gnu, MediaCodec on Android). Valid everywhere; on targets
  with no hardware API in [SUPPORT.md](./SUPPORT.md) it emits a build-script
  warning and compiles the stub.
- `hw-videotoolbox` / `hw-vaapi` / `hw-mediacodec` — pin one explicit
  backend; **`compile_error!` on any other target.**
- `heic` without any hw feature or `libav` = container/metadata-only build
  (valid; pixel decode returns `HwDecoderUnavailable`). `avif` without one
  decodes in software.

`libav` opens the system's FFmpeg at run time. It is off by default, works on
64-bit linux-gnu, and compiles a stub on every other target.

CI compiles the invalid combinations expecting failure and `full` on every
tier-1 target expecting success. Deleted feature axes: the per-implementation
flags of every gamut-backed format, `container-embed`, `tiff-parser`
(replaced by `ifd-parser` over gamut-ifd), `heic-vendored`, every
`*-vendored` linking flag. Retained (delivered reality, post-#34 audit):
three implementation aliases — `gif-decode-gif` / `svg-decode-resvg` /
`ppm-decode-zune` (permanent exceptions per AGENTS.md) —
plus the `zune-runtime` and `exif` infrastructure flags they and the
gamut metadata stack hang off.

## Hardware decode (rawshift-hwdec)

```rust
pub enum HwCodec  { Hevc, Av1, H264 /* sequences only */ }
pub enum HwBackend { VideoToolbox, Vaapi, MediaCodec }
pub enum CodecConfig<'a> { Hvcc(&'a [u8]), Av1c(&'a [u8]) } // variant implies the codec
pub struct StillDecodeRequest<'a> { config: CodecConfig<'a>,
    payload /* NAL units | OBUs */, width, height, bit_depth, chroma /* advisory */,
    limits: DecodeLimits }
pub struct DecodedFrame { /* validated: format (Nv12|P010|I420|I010), width,
    height, bit_depth, range, planes — constructed via DecodedFrame::new only */ }
pub trait HwStillDecoder: Send { fn decode_still(&mut self, req: &StillDecodeRequest<'_>) -> Result<DecodedFrame, HwDecodeError>; }
pub fn decoder(codec: HwCodec) -> Option<Box<dyn HwStillDecoder>>;
pub fn backend() -> Option<HwBackend>;
pub fn available_codecs() -> &'static [HwCodec];

// Coded video sequences, for rawshift-video.
pub enum VideoConfig<'a> { Avcc(&'a [u8]), Hvcc(&'a [u8]) } // variant implies the codec
pub trait HwVideoDecoder: Send { /* send_packet / receive_frame / flush / reset */ }
pub fn video_decoder(config: VideoConfig<'_>) -> Result<Box<dyn HwVideoDecoder>, HwDecodeError>;
pub fn available_video_codecs() -> &'static [HwCodec];
```

- HEIC: gamut-heic parses the container → hwdec or
  [rawshift-libav](#software-decode-through-ffmpeg-rawshift-libav)
  decodes items → tile stitch + irot/imir/clap in safe Rust → YCbCr→RGB via
  gamut-color CICP → `RgbImage`.
- AVIF: same pipeline: gamut-avif parses the
  container → hwdec decodes items via av1C + OBU payload, or gamut's software
  AV1 decoder where no hardware takes them → grid stitch + alpha merge +
  irot/imir/clap in gamut-avif → `RgbImage`.
- Safety: all platform unsafe lives in this crate;
  `#![deny(unsafe_op_in_unsafe_fn)]`; safe public items; VAAPI is dlopen'd.
- Platform/API commitments and exclusion justifications: [SUPPORT.md](./SUPPORT.md).

## Software decode through FFmpeg (rawshift-libav)

```rust
#[non_exhaustive] pub enum Codec { Hevc }
pub fn probe(codec: Codec) -> Result<LibavVersion, LibavError>;
impl Decoder {
    pub fn open(codec: Codec, extradata: &[u8], limits: DecodeLimits) -> Result<Self, LibavError>;
    /* send_packet(data, pts) / receive_frame / flush / reset */
}
pub struct Frame { /* width, height, bit_depth, chroma, colour (Cicp), pts, planes: [Vec<u16>; 3] */ }
```

- The interface does not depend on the codec and handles sequences, so that video
  can use it later.
- FFmpeg has no stable structure layout across major versions. The crate declares the
  leading fields it reads for each version it knows, tests their offsets, and refuses
  every other version.
- `extradata` has to state the picture size, which is held to the limits before FFmpeg
  gets a packet.
- gamut-heic asks a backend once whether it takes a stream, before the backend sees the
  picture. rawshift-image-heic therefore gives it one backend, which tries the GPU and
  FFmpeg itself, in the order that [SUPPORT.md](./SUPPORT.md#ffmpeg-installed-on-the-system)
  gives.
- Safety: all FFmpeg unsafe lives in this crate; `#![deny(unsafe_op_in_unsafe_fn)]`;
  safe public items; both libraries are dlopen'd and stay open.

## TIFF parser

The binrw `tiff/` module (public `TiffParser`/`TiffWriter`/`TiffValue`) is
deleted along with the `binrw` dependency. ARW/CR2/NEF (+ RAF metadata) are
built on `gamut_ifd`; CR3 box walking is gamut-isobmff's; CRW keeps its
CIFF reader; DNG moves wholesale to gamut-dng. rawshift keeps a private
vendor tag catalogue (Sony SR2, Nikon maker, DNG tags). The swap waited for
gamut to parse camera files and to be hardened against hostile ones (gamut#262
and gamut#264, both closed).

## Dependencies deleted

zune-jpeg, zune-png, zune-jpegxl, jpeg-encoder, vendored jpegli
(+submodule/cc/cmake/bindgen), jxl-oxide, direct libjxl glue,
ravif, avif-serialize, libaom-sys, image, libheif-rs, little_exif,
img-parts, binrw, tiff. `build.rs` shrinks to cfg aliases + feature/target
verification.

Permanent exceptions that stay: `gif`, `resvg`, `zune-ppm` (+ its `zune-core` runtime).

## Release

All gamut dependencies are published on crates.io, so the rawshift workspace
can be packaged and published in dependency order by release-plz. This is on hold while
`[patch.crates-io]` takes gamut from git.
