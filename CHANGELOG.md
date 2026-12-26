# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0](https://github.com/visualcommons/rawshift/compare/v0.1.1...v0.2.0) - 2026-12-26

### Added

- [**breaking**] decode uncompressed and lossy Sony ARW, and expose its lens-correction arrays ([#107](https://github.com/visualcommons/rawshift/pull/107))
- [**breaking**] finish the container migration to gamut-tiff, gamut-isobmff, and gamut-avif metadata ([#103](https://github.com/visualcommons/rawshift/pull/103))
- [**breaking**] move to the gamut 2026-12-25 release and decode AVIF in software ([#92](https://github.com/visualcommons/rawshift/pull/92))
- *(api)* [**breaking**] finalize the v1 image API surface; consolidated CHANGELOG
- *(hwdec,heic)* [**breaking**] create rawshift-hwdec; rebuild HEIC on gamut-heic; drop libheif-rs
- *(image)* [**breaking**] read the C2PA manifest store, and reserve space for a signer ([#114](https://github.com/visualcommons/rawshift/pull/114))
- *(avif)* [**breaking**] AVIF decode via gamut-avif container + hardware AV1; drop the image crate
- *(avif)* [**breaking**] migrate AVIF encode to gamut-avif; delete libaom and ravif
- *(core)* [**breaking**] replace generic primitives with gamut re-exports, keep sensor types
- *(image)* add libaom as an optional AVIF encoder backend
- [**breaking**] open untrusted RAW, AVIF and HEIC files within a caller's budget ([#98](https://github.com/visualcommons/rawshift/pull/98))
- *(image)* keep the colour space of TIFF and JPEG XL, and declare it on every encode ([#112](https://github.com/visualcommons/rawshift/pull/112))
- *(image)* recompress JPEG to JPEG XL, and encode 10- and 12-bit AVIF ([#106](https://github.com/visualcommons/rawshift/pull/106))
- *(image)* [**breaking**] keep the real colour space through decode, encode, and conversion to sRGB ([#104](https://github.com/visualcommons/rawshift/pull/104))
- *(image)* expose leaf encoder contracts
- *(png)* [**breaking**] migrate PNG decode to gamut-png; drop zune-png
- *(jpeg)* [**breaking**] migrate JPEG to gamut-jpeg; delete jpegli stack and img-parts
- *(hwdec)* VAAPI backend — HEVC Main/Main10 + AV1 still decode over dlopen'd libva
- *(jxl)* [**breaking**] migrate JXL to gamut-jxl; drop jxl-oxide, zune-jpegxl, and the libjxl glue
- *(png)* [**breaking**] migrate PNG encode to gamut-png
- *(dng)* [**breaking**] migrate DNG decode/encode to gamut-dng; delete the binrw TIFF layer
- *(formats)* [**breaking**] migrate ARW/CR2/NEF/CR3 IFD walking to gamut-ifd
- *(metadata)* [**breaking**] migrate metadata stack to gamut-exif/gamut-icc/gamut-xmp
- *(deps)* add gamut as pinned git dependency and raise MSRV to 1.92

### Fixed

- *(core)* make XTransPattern::standard a real X-Trans layout ([#119](https://github.com/visualcommons/rawshift/pull/119))
- *(hwdec)* report a refused decode budget as its own error ([#113](https://github.com/visualcommons/rawshift/pull/113))
- *(image)* detect heix files as HEIC and read the brands of mif1 files ([#152](https://github.com/visualcommons/rawshift/pull/152))
- *(image)* skip examples whose codecs are not compiled in ([#144](https://github.com/visualcommons/rawshift/pull/144))
- *(image)* encode WebP at effort 0 by default and expose the setting ([#134](https://github.com/visualcommons/rawshift/pull/134))
- *(image)* keep the colour of border pixels in AMaZE, LMMSE, and RCD ([#129](https://github.com/visualcommons/rawshift/pull/129))
- *(image)* keep the colour of border pixels in bilinear demosaicing ([#128](https://github.com/visualcommons/rawshift/pull/128))
- *(image)* keep RAW highlights and follow the X-Trans pattern ([#126](https://github.com/visualcommons/rawshift/pull/126))
- *(image)* [**breaking**] pick the demosaicer from the sensor pattern and return its errors ([#123](https://github.com/visualcommons/rawshift/pull/123))
- *(image)* return an error for undefined lossless JPEG differences ([#117](https://github.com/visualcommons/rawshift/pull/117))
- *(image)* [**breaking**] hold ARW, CR2, and NEF decode to the caller's budget ([#115](https://github.com/visualcommons/rawshift/pull/115))
- [**breaking**] follow the documented CR2, CRW, NEF, and RAF file layouts ([#109](https://github.com/visualcommons/rawshift/pull/109))
- *(image)* allow metadata shim in hw-only builds
- *(image)* complete extracted feature boundaries
- *(ljpeg)* keep BitPump at an EOI marker ([#124](https://github.com/visualcommons/rawshift/pull/124))
- *(ljpeg)* pad reads past the end of BitPump with zeros ([#121](https://github.com/visualcommons/rawshift/pull/121))
- *(image)* keep empty leaf builds warning-free
- *(image-webp)* use target-native C char

### Other

- take gamut from git until its next release ([#161](https://github.com/visualcommons/rawshift/pull/161))
- record v0.2.0 benchmarks and match the documentation to the code ([#130](https://github.com/visualcommons/rawshift/pull/130))
- move gates to mise and hk, and publish only when a release PR merges ([#90](https://github.com/visualcommons/rawshift/pull/90))
- merge origin/master into format crate refactor
- *(image)* document format crate boundaries
- Merge branch 'master' of github.com:justin13888/rawshift
- migrate gamut dependencies from git pin to crates.io versions
- *(features,ci)* [**breaking**] consolidate the post-migration feature tree; add compile-boundary CI
- Merge pull request #40 from justin13888/17-add-gamut-pinned-git-dependency
- *(video)* park rawshift-video as an unpublished placeholder for v1
- add v1 design doc, permanent support matrix, and gamut policy
- Revise Scope section and add key priorities
- Update README with project status and scope
- update GitHub org references from justin13888 to visualcommons
- float Rust toolchain on latest stable and test the MSRV for real ([#85](https://github.com/visualcommons/rawshift/pull/85))
- *(image)* gate the integration tests on the features they use ([#143](https://github.com/visualcommons/rawshift/pull/143))
- *(image)* gate the unit tests on the features they use ([#141](https://github.com/visualcommons/rawshift/pull/141))
- *(image)* convert linear sRGB to sRGB with a lookup table ([#139](https://github.com/visualcommons/rawshift/pull/139))
- *(image)* gate the GIF decode tests on gif-decode ([#138](https://github.com/visualcommons/rawshift/pull/138))
- *(image)* describe the AVIF EXIF and XMP paths separately ([#101](https://github.com/visualcommons/rawshift/pull/101))
- *(image)* extract standard decoder crates
- *(image)* extract AVIF and HEIC crates
- *(image)* extract RAW format crates
- *(image-core)* add shared format contracts
- *(tests,bench)* fixtures and benchmark final pass for the gamut migration
- Merge branch 'master' into avif-libaom-encoder

### About v0.2.0

rawshift's generic ground — image primitives, colour, containers, metadata, and
most codecs — now comes from the published
[gamut](https://github.com/visualcommons/gamut) crates, in their 2026-12-25
release. Much of the public API changed, and source compatibility with 0.1 was not
a goal.

**New**

- AVIF decodes in software on every target, at 8, 10, and 12 bits, and encodes at
  the same depths.
- Uncompressed and lossy Sony ARW files decode, and the lens correction arrays of
  an ARW are readable.
- A JPEG can be repacked as JPEG XL without loss, and TIFF can be written.
- Images keep the colour space of their file through decode and encode. Display P3
  and BT.2020 convert to sRGB.
- Untrusted RAW, TIFF, AVIF, and HEIC files can be held to a memory budget.
- C2PA manifest stores can be read, and space can be reserved for a signer.
- Every image format is its own crate, `rawshift-image-*`.

**Changes most callers will meet.** The sections below have the details.

- `Size` is now `Dimensions`, which cannot be zero. `ColorSpace` is now
  `ColorDescription`, and `RgbImage` has accessors instead of public fields.
- `DecodeOptions` and `EncodeOptions` name formats, not libraries.
- A decoded image is no longer always tagged `SRGB`. An encoder no longer always
  embeds an sRGB profile.
- `Demosaic::demosaic` returns a `Result`.
- The `ImageDecoder` options of ARW, CR2, DNG, NEF, and RAF are `DecodeLimits`, and
  those of AVIF and HEIC are config types that hold one. In earlier commits on
  `master` they were `()`.
- `RawError` has the new variants `Gamut`, `HwDecoderUnavailable`,
  `LimitExceeded`, and `FormatMismatch`. A file this build cannot decode is
  `Unsupported`, where several cases used to read as a malformed file.
- 2- and 32-bit and floating-point TIFFs, 4-bit ones other than grey, and YCbCr ones
  that are not JPEG-compressed are `Unsupported`.
- `ImageMetadata`, `ArwMetadata`, `CommonEncodeOptions`, `WebpEncodeConfig`, and
  `DngEncodeConfig` have new public fields. Code that lists every field has to add them.
- HEIC pixels need a hardware HEVC decoder. libheif is gone.

**Speed.** Compared with the commit before the upgrade to the 2026-12-25 gamut
release, on one machine. `docs/BENCHMARKS.md` has the measurements.

- Faster: JPEG decode (about 3 times) and PNG encode (1.3 to 4 times).
- Slower: LZW TIFF decode (about 6 times), 8-bit Deflate and uncompressed TIFF
  decode (about 2 times), lossless WebP encode (about 1.6 times), lossless AVIF
  encode (about 1.5 times), and lossless WebP decode (about 1.3 times).
- Conversion from linear sRGB to sRGB now uses every core, and is about 10 times faster
  on one. The first one in a process takes about 0.8 ms more, to build a lookup table.

**Not verified**

- HEIC pixel decode and every hardware decoder (VAAPI): no GPU was available. The
  containers, metadata, and the code around the decoders are tested.
  VideoToolbox and MediaCodec have no implementation yet.
- CR2, CR3, CRW, NEF, and RAF: tested on synthetic files only
  ([#88](https://github.com/visualcommons/rawshift/issues/88)).
- C2PA stores written by a real signer.

**Known limits**

- Lossy WebP encode can fail on a large, detailed image when
  `WebpEncodeConfig::effort` is raised above its default of 0. Two 26-megapixel
  photographs failed this way; three of 12 to 14 megapixels did not.
- An AVIF or HEIC whose only colour box is an ICC profile does not decode
  ([#93](https://github.com/visualcommons/rawshift/issues/93)).
- A JPEG XL without an ICC profile is tagged `UNSPECIFIED`
  ([#111](https://github.com/visualcommons/rawshift/issues/111)).

### Changed

All entries below are **breaking**, grouped by area.

#### Dependencies

- gamut is temporarily taken from git, at commit `e470288e`, through
  `[patch.crates-io]`. rawshift cannot be released until that is undone. What changes
  for callers:
  - A DNG whose raw image is lossy JPEG (compression 34892) decodes. It was
    `Unsupported`.
  - TIFF decode gains JPEG (compression 7), separate planes, and 4-bit grey.
  - A baseline JPEG preview in a DNG is now decoded, so `DngContainer::decode` counts it
    against `DecodeLimits`. A limit that only just fitted such a file can refuse it.

#### Package boundaries

- Image formats now live in 17 independently publishable
  `rawshift-image-*` leaf crates. `rawshift-image` remains a source-compatible
  feature facade and owns processing, transforms, and camera data.
- `rawshift-image-core` provides the canonical image/error types and open
  format capability traits; metadata, TIFF/IFD helpers, and lossless JPEG are
  isolated in focused support crates.

#### Core types (`rawshift-core`)

- Generic primitives are gamut re-exports; only the sensor domain stays
  rawshift-owned. `Size` → `gamut_core::Dimensions`; the local `pixel` module
  (`Sample`/`FromF32`/`Rgb<S>`/`Rgba<S>`) → gamut-core's sealed
  `Pixel`/`Sample` traits and marker types (`Rgb16`, `Rgba8`, …) plus
  `ImageBuf`/`ImageRef`; local `BitDepth` → `gamut_color::BitDepth`
  (`#[non_exhaustive]`, serde via the `bit_depth_serde` with-module);
  `ColorSpace` → `ColorDescription`, a CICP (H.273) code-point pair with
  consts `SRGB`/`LINEAR_SRGB`/`DISPLAY_P3`/`REC2020`/`UNSPECIFIED`
  (ICC-authoritative spaces map to `UNSPECIFIED`; the preserved ICC profile
  is the authority); `MetadataExtractor` → `ExtractMetadata` (rename, same
  contract).
- `RgbImage` moved from rawshift-core to rawshift-image-core (re-exported by
  rawshift-image) as a validated
  wrapper over `gamut_core::ImageBuf<Rgb16>` carrying `ColorDescription`,
  baseline exposure, and default crop. The public `data` field becomes
  `data()`/`data_mut()`; construction is fallible (`new`/`with_color` enforce
  `len == w*h*3`); the mutate-then-`set_size` two-step is replaced by the
  atomic validated `replace_data`.
- New error surface: `RawError::Gamut { context, source: gamut_core::Error }`
  names the rawshift operation that invoked gamut (the source error carries
  gamut's own context), and `RawError::HwDecoderUnavailable { codec, reason }`
  reports missing hardware decode. Backend-specific error variants
  (`EncodeError::Jpeg`/`Jpegli`/`Jxl`) are gone.

#### Untrusted files (`rawshift-image`)

- `DngContainer::open` reads a DNG's directories without decoding it and reports
  each image's size, samples per pixel, compression, and strip or tile count.
  `DngContainer::decode` takes one `DecodeLimits` for the sum of the images and
  refuses the file before decoding any.
- `DngFile::parse` and `RawFile::open` now hold a DNG's images **together** to
  the default 2^28 pixels, where the raw image and the previews each had that
  much. A larger file needs `DngContainer::decode` with a larger budget. An image
  with no decoder stays compressed and is not counted.
- `RawFile::open_as` opens a file as one named RAW family and refuses any other
  with `RawError::FormatMismatch`.
- `AvifDecodeConfig` and `HeicDecodeConfig` carry `DecodeLimits`, and
  `AvifFile`/`HeicFile` take them through `with_limits`. They are now the
  `ImageDecoder` options of `Avif` and `Heic` instead of `()`, and `DecodeLimits`
  itself is that of `Dng`.
- `ArwFile`, `Cr2File`, and `NefFile` hold a decode to `DecodeLimits`, set through
  `with_limits`, which are now the `ImageDecoder` options of `Arw`, `Cr2`, and `Nef`
  instead of `()`. Without one, `decode_raw` refuses more than 32768 pixels on a side
  or 2^28 in all. An ARW's tiles are held to the same limits as the image.
- `LjpegDecoder::decode` refuses a stream with less than one bit per sample of the
  size it is given, before memory is reserved, and every lossless JPEG with a second
  frame header is refused.
- `RawError::LimitExceeded` reports a refused budget. `RawError::Unsupported`
  now covers what was reported as a malformed file: a DNG compression, or an
  AVIF or HEIC feature, with no decoder, and HEIC, SVG, or APV without a decoder
  compiled in. `RawError::is_unsupported` covers these and
  `HwDecoderUnavailable`.
- A stream outside the VAAPI backend's scope, or one whose size the driver opens
  no session for, is `HwDecodeError::Unavailable` instead of `Decode`: a HEIC
  fails with `HwDecoderUnavailable`, and an AVIF is decoded in software.
- A coded picture the VAAPI backend refuses for its size is
  `HwDecodeError::LimitExceeded` instead of `Decode`: the AVIF or HEIC fails with
  `RawError::LimitExceeded`, not as a malformed file.
- A TIFF-based file with a `DNGVersion` is a DNG even when it carries the CR2
  marker, and is refused as unsupported in a build without `dng-decode`, where a
  Sony or Nikon DNG used to open as an ARW or NEF.
- A DNG `ActiveArea` that reaches past the sensor is cut to it; the area outside
  used to come out black.
- DNG opcode counts and the shared IFD walk no longer reserve memory, or copy a
  value, more often than the file's own bytes allow.

#### Sony ARW

- `ImageMetadata` gains `sony_lens_correction`, and `ArwMetadata` gains
  `lens_correction` and `tone_curve`. Code that lists every field of either struct
  has to add them.
- A lossless ARW with a missing or undecodable tile is an error. Such a tile used to
  come out black.
- An ARW whose storage has no decoder still fails with `RawError::Unsupported`, with
  a message that states the compression, the size of the data, and the dimensions.

#### C2PA

- `ImageMetadata` gains `c2pa`, the C2PA manifest store of a PNG, WebP, TIFF, DNG,
  AVIF, or HEIC as opaque bytes. It is not validated, and no encoder writes it.
- `CommonEncodeOptions`, `DngEncodeConfig`, and `TiffEncodeOptions` gain
  `c2pa_reserve`, which leaves space for the store of an external signer in a PNG,
  WebP, AVIF, TIFF, or DNG. `encode_rgb_image_with_report` returns its byte range.
  Reserving space in a JPEG or JPEG XL is `RawError::Unsupported`.
- Code that lists every field of these structs has to add them.

#### Colour spaces

- A decoded PNG, JPEG, WebP, JXL, TIFF, AVIF, or HEIC is tagged with the colour
  space its container declares, where every image used to be tagged `SRGB`. The
  tag comes from the CICP code points, or from an ICC profile for sRGB, Display P3, or
  BT.2020; a colour space with no CICP expression, such as Adobe RGB, is
  `UNSPECIFIED`. In AVIF and HEIC a profile outranks the code points beside it.
  `ImageProbe::color_space` reports the same. GIF, SVG, and PPM are still tagged
  `SRGB`.
- A lossy (XYB) JXL with an ICC profile decodes to sRGB and is tagged so. A JXL
  without a profile is tagged `UNSPECIFIED`: it names its colour space in a
  structured encoding, which gamut-jxl does not report. Most lossy files are of
  that kind, because libjxl replaces a profile such as sRGB's with one.
- `read_standard_image_metadata` returns the ICC profile of a JXL, where that
  profile describes the decoded samples. It used to return nothing for JXL.
- PNG, JPEG, WebP, AVIF, JXL, and TIFF encode declares the image's own colour
  space, where it always embedded an sRGB profile. A source ICC profile that describes
  the samples is embedded verbatim. Without one, a tag other than sRGB is written
  as code points (PNG `cICP`, AVIF `nclx`) or as an equivalent profile (JPEG,
  WebP, JXL, TIFF). This includes `LINEAR_SRGB`. With `embed_icc` off, PNG,
  AVIF, and JXL still declare such a tag, from the code points alone. Code points
  that no profile expresses, such as HLG, stay undeclared in a JPEG, WebP, or
  TIFF, and so does HLG on primaries other than BT.2020 in a JXL; the encoder
  logs a warning.
- `convert_to_srgb` converts Display P3, BT.2020, and every other pair of known
  primaries with an SDR transfer, and clips what lies outside the sRGB gamut. It
  used to refuse all but linear sRGB. `REC2020`, which leaves its transfer
  unspecified, is decoded with the BT.2020 10-bit curve. PQ and HLG are still
  `RawError::Unsupported`.

#### RAW storage variants

- NEF `Compression` 34713 and 6 are no longer handed to the lossless JPEG decoder.
  Compressed, packed, and small NEFs, CR2 sRaw and mRaw, and compressed, packed,
  two-frame, and Super CCD RAFs are `RawError::Unsupported`.
- A CRW without SensorInfo and a RAF that states no sensor size are refused, where
  both used to report a fixed size.
- A RAF whose sensor data block has a TIFF structure that does not locate the
  samples is refused.
- `is_xtrans_model` and `unpack_raw_16bit` are gone from the RAF decoder: a model
  name does not tell the sensor type.
- `RafFile::with_limits` holds a decode to `DecodeLimits`, which are now the
  `ImageDecoder` options of `Raf` instead of `()`.
- `LjpegDecoder::decode_samples` returns samples in stream order for any component
  count, and `LjpegDecoder::read_frame` reads the frame header alone.

#### Metadata stack

- little_exif → gamut-exif/gamut-icc/gamut-xmp for all EXIF parse/build, ICC
  internals, and XMP validation, plus an `ImageMetadata` ↔
  `gamut_metadata::Metadata` bridge (`to_gamut`/`from_gamut`).
  `ExifParser`'s container-format parameter is now the `ExifContainer` enum;
  EXIF built for embedding widens ISO to LONG instead of truncating past
  u16; malformed XMP packets are left out of an export instead of being
  embedded.
- Codec-side metadata extraction: JPEG (APP1/APP2 via `gamut_jpeg::metadata`),
  PNG (eXIf/iCCP/iTXt via `gamut_png`), AVIF/HEIC (container items) now also
  surface ICC and XMP where the old paths read EXIF alone; the hand-rolled
  JPEG APP1 and PNG eXIf scanners and their `ExifContainer` variants are
  deleted. PNG metadata reads now require the `png-decode`/`png-encode`
  feature (previously the bare `exif` feature sufficed).

#### Per-codec migrations (`rawshift-image`)

- **JPEG** → gamut-jpeg (pure Rust, baseline + progressive both ways).
  Decode replaces `zune-jpeg` (CMYK/YCCK conversion bit-identical); encode
  replaces `jpeg-encoder` **and** the vendored jpegli stack with one
  `EncodeOptions::Jpeg(JpegEncodeConfig)` (quality, subsampling, progressive,
  restart interval, JFIF density). Codec id `jpeg/gamut`. Quality `0` no
  longer remaps to 90; default subsampling is 4:2:0. jpegli perceptual
  parity is tracked upstream (gamut#19).
- **PNG** → gamut-png both directions. Decode: every colour type and bit
  depth incl. Adam7, 16-bit native; `DecodeOptions::PngZune(ZunePngDecodeConfig)`
  → `DecodeOptions::Png(PngDecodeConfig)` exposing gamut's hostile-input
  resource guards; the `confirm_crc`/`strict` knobs are gone (critical-chunk
  CRCs always enforced). Encode: `ZunePngEncodeConfig` → `PngEncodeConfig`
  (compression level, filter strategy, `auto_reduce`); output bytes change
  (properly compressed). Codec id `png/gamut` both ways.
- **WebP** → gamut-webp both directions, replacing the in-repo
  `libwebp-sys` FFI wrapper with pure-Rust VP8/VP8L and RIFF handling.
  `WebpDecodeConfig` and `WebpEncodeConfig` replace the libwebp-named config
  types; encode quality is now `u8` (`0..=100`), and the libwebp-specific
  `method`/`near_lossless` knobs are removed. `EncodeError::WebP` is removed;
  codec id is `webp/gamut`. EXIF/XMP/ICC now
  flow through gamut-webp and the gamut-metadata bridge, replacing the manual
  WebP EXIF scanner.
- **JPEG XL** → gamut-jxl. Decode replaces `jxl-oxide` (pure Rust);
  `decode_jxl_partial` is removed, so rawshift no longer decodes truncated
  streams; animated and premultiplied-alpha streams are now rejected.
  Encode collapses `zune-jpegxl` and the in-repo libjxl glue onto
  gamut-jxl's encode feature (libjxl vendored hermetically by gamut-jxl-sys);
  one `JxlEncodeConfig` (lossless default, distance, effort, container,
  coded bit depth) — the 16-bit default now encodes true 16-bit lossless.
  Codec id `jxl/gamut`.
- **AVIF encode** → gamut-avif (pure Rust, lossless default + lossy).
  `EncodeOptions::AvifRavif`/`AvifLibaom` collapse to `Avif(AvifEncodeConfig)`;
  `BitDepth::Ten` and `Twelve` code 10 and 12 bits; `Eight` and the default
  `Sixteen` code 8. Codec id `avif/gamut`.
- **AVIF decode** → gamut-avif, in software, with rawshift-hwdec hardware AV1
  tried first under `hw`/`hw-*`; it replaces the `image` crate's dav1d-backed
  path and needs no system AV1 library.
  `DecodeOptions::AvifImage` → `Avif(AvifDecodeConfig)` (codec id
  `avif/gamut`); new `AvifFile` API and `avif_hw_decode_available()`.
  8-, 10- and 12-bit images, 4:2:0 and 4:4:4, decode with no `hw` feature,
  except streams that use intra block copy or film grain, which gamut's software
  decoder refuses.
  Hardware is offered AV1 Profile 0; a stream it cannot take decodes in
  software, and one it accepts and then fails on is an error.
- **HEIC** → gamut-heic container + rawshift-hwdec hardware HEVC, replacing
  libheif. `DecodeOptions::HeicLibheif` → `Heic(HeicDecodeConfig)` (codec id
  `heic/gamut`); new `HeicFile` API and `heic_hw_decode_available()`.
  Container/metadata/auxiliary enumeration are backend-less; pixel decode
  needs a hardware HEVC decoder (`hw`/`hw-*`) and reports
  `RawError::HwDecoderUnavailable` without one. 10-bit images are presented
  at 16 bits per sample.
- **DNG** → gamut-dng both directions: uncompressed, Deflate, lossless JPEG,
  and DNG 1.7 JPEG XL (iPhone ProRAW) raw data all decode through gamut;
  export rebuilt on `gamut_dng::DngEncoder`. `DngExportConfig` →
  `DngEncodeConfig`. DNG 1.7 JXL raw data reports decoded bit depth 16
  (full-range, reference-SDK semantics).
- **TIFF** → gamut-tiff both directions, replacing the `tiff` crate.
  - Encode is new: `EncodeOptions::Tiff(TiffEncodeConfig)` and
    `OutputFormat::Tiff` behind `tiff-encode` (on by default), with
    `compression` one of `Deflate` (default), `Lzw`, `PackBits`, and `None`, at
    16 bits (default) or 8. EXIF, XMP, and an ICC profile are embedded.
  - Decode covers 1-, 8-, and 16-bit grey, RGB, palette, and CMYK pages, 4-bit
    grey, separate planes, and JPEG (compression 7). Palette pages are newly
    supported. 2- and 32-bit and floating-point pages, and YCbCr ones that are not
    JPEG-compressed, some of which the `tiff` crate read, are now
    `RawError::Unsupported`.
  - Associated alpha is divided out of the colour before it is dropped. So is the
    fourth sample of an RGB page whose `ExtraSamples` is 0 (unspecified) or
    absent, such as an infrared channel: gamut-tiff, like libtiff, takes it for
    associated alpha, where the `tiff` crate left the colour as stored.
  - 16-bit CMYK is converted from its 8-bit rescaling.
  - `TiffDecodeConfig` gains `limits: DecodeLimits`, and metadata reads add ICC,
    XMP, and IPTC to EXIF. Codec id `tiff/gamut` both ways.
- **AVIF EXIF and XMP** are written by gamut-avif as items. XMP used to be a
  trailing top-level `xml ` box that no reader, rawshift's included, looked at.
- **CR3** boxes are read by gamut-isobmff, from at most the first 16 MiB of the
  file. A CR3 whose `moov` box ends past that is refused; Canon writes it ahead
  of the image data.
- **ARW/CR2/NEF/CR3** IFD walking → gamut-ifd. New numeric `ParseError::MissingTag(u16)`
  replaces the `TiffTag`-typed variant; corrupt top-level value offsets now
  fail at parse instead of on first touch.
- **v1 API finalization** (#37): the option enums are strictly format-keyed —
  `DecodeOptions::WebpLibwebp`/`SvgResvg`/`PpmZune` →
  `WebP`/`Svg`/`Ppm`, and `EncodeOptions::PngGamut`/`WebpLibwebp` →
  `Png`/`WebP`. Backend names survive only in the config struct names of the
  exception backends (`GifDecodeConfig`, `ResvgDecodeConfig`,
  `ZunePpmDecodeConfig`). The never-wired "planned
  backend" config structs (`LibjpegTurboEncodeConfig`, `MozjpegEncodeConfig`,
  `SvtAv1EncodeConfig`) are deleted — alternative encoder backends contradict
  the upstream-first policy; encoder improvements go to gamut.

#### gamut 2026-12-25 release

Every gamut requirement moves to the new majors (gamut-core/color/ifd/isobmff
4.0, exif/icc/xmp/metadata 3.0, avif 3.0, dng 2.0, jpeg/png/webp/jxl 1.0, heic
0.3). What callers see, beyond the AVIF and HEIC entries above:

- `Dimensions` and `Rect` can no longer be zero-sized: their fields are read
  through accessors, `Rect::from_coords` returns an `Option`, and
  `Cr3Metadata`'s sizes are `Option`s. A RAW file that declares a zero sensor
  size is refused on open, and `probe_standard_image` reports a zero or
  deferred image size as an error.
- The re-exported colour-primaries type is now named `ColorPrimaries`.
- Codec decoders apply gamut's default resource limits where rawshift sets
  none: PNG refuses more than 32768 pixels on a side or 16384² pixels in all
  unless `PngDecodeConfig` says otherwise.
- PNG decode no longer has a default byte budget. gamut-png 0.1 refused more
  than 64 MiB of decoded samples; the default now admits up to 16384² pixels,
  which is 2 GiB of 16-bit RGBA. Set `PngDecodeConfig::max_image_bytes` when
  decoding untrusted files.
- Subsampled JPEG, WebP and AVIF chroma is interpolated on decode rather than
  repeated, so decoded samples of 4:2:0 images change slightly.
- Lossy AVIF encodes BT.709 4:2:0 instead of identity 4:4:4, and lossy WebP
  quality follows gamut's new curve: files change size and content at the same
  quality.
- `WebpEncodeConfig` gains `effort`, `0` to `6`. The default is `0` in both modes,
  not gamut-webp's `4`: it is the only effort at which every lossy image encodes, and
  lossless files of photographs are within 1% of their size at `4`. For lossy images
  of up to about 12 megapixels, `4` writes files about 40% smaller in about four times
  the time. A 26-megapixel photograph is 35% larger at quality 75 than with gamut-webp
  0.3.1, and 66% larger at 95: the quality curve changed too.
- AVIF export keeps the `nclx` colour box when it embeds an ICC profile
  (it used to be replaced), so rawshift's own files decode. AVIF and HEIC
  metadata reads find an ICC profile that follows an `nclx` box.
- `IccProfile::append_to_avif` and `IccError` are removed: gamut's AVIF encoder
  writes the profile.
- JXL `coded_bit_depth` accepts 10, 12 or 16 bits with 16-bit samples (the
  default), and 8 with 8-bit samples; anything else is an error.
- DNG files without colour calibration (monochrome ones) now open, with the
  colour fields of their metadata `None`. DNG export stays uncompressed.
- `read_standard_image_metadata` reads PNG metadata without decoding pixels.
- *(hwdec)* `StillDecodeRequest` gains `limits: DecodeLimits`, which a backend
  enforces before it allocates a surface.

#### Features & infrastructure

- MSRV raised to 1.92 (required by the gamut dependency pin).
- The five-tier feature hierarchy is consolidated: gamut-backed direction
  features pull their `gamut-*` dependency directly, deleting the
  per-implementation flags of every migrated format. Deleted feature axes:
  `container-embed`, `tiff-parser` (replaced by `ifd-parser` over gamut-ifd),
  `heic-vendored`, and every `*-vendored` linking flag. Retained tier-4
  aliases: `gif-decode-gif`/`svg-decode-resvg`/`ppm-decode-zune` (permanent
  exceptions). The migrated `tiff-decode-tiff`, `webp-decode-libwebp` and
  `webp-encode-libwebp` aliases are removed.
- `--all-features` is no longer a valid build invocation by design: the
  hardware backend pins (`hw-videotoolbox`/`hw-vaapi`/`hw-mediacodec`) are
  mutually exclusive verified feature flags. Use `--features full`.
- `rawshift-video` is parked as an unpublished placeholder: no `video`
  feature on the facade until video has an implementation.
- `build.rs` shrinks to cfg-alias machinery and feature/target verification
  only (no more bindgen/cc/cmake/pkg-config build-dependency slice).

### Added

- *(hwdec)* New `rawshift-hwdec` crate: the workspace's hardware still-frame
  decode boundary (HEVC + AV1) with a safe public API (`HwCodec`,
  `HwBackend`, `CodecConfig`/`StillDecodeRequest`, validated `DecodedFrame`,
  `HwStillDecoder`, `decoder()`/`backend()`/`available_codecs()`), verified
  feature flags (`hw` portable; `videotoolbox`/`vaapi`/`mediacodec`
  `compile_error!` on foreign targets), and all platform FFI confined to it.
- *(hwdec)* VAAPI hardware decode backend (linux-gnu): HEVC Main/Main10 and
  AV1 Profile 0 still pictures to NV12/P010, libva dlopen'd at runtime —
  absence of libva or a render node degrades to `decoder() == None`, never a
  link failure. NVIDIA is covered via the `nvidia-vaapi-driver` translation
  layer (see `docs/SUPPORT.md`). HEIC and AVIF pixel decode in
  `rawshift-image` work end-to-end on hardware through this backend.
- *(image)* Uncompressed (`Compression` 1) and lossy (`Compression` 32767, ARW 2)
  Sony ARW files decode, to the same sensor values as LibRaw.
- *(image)* `ImageMetadata::sony_lens_correction` holds the vignetting, chromatic
  aberration, and distortion arrays of an ARW, with their counts and the mode tags.
  The coefficients are the file's own integers; rawshift does not scale them.
- *(image)* `RawFile::format()` — the detected `RawFormat` of an opened RAW
  file (#37).
- *(image)* `AvifFile` and `HeicFile` container APIs: open / metadata /
  thumbnail / auxiliary (alpha, depth, gain map) enumeration / decode, plus
  the `avif_hw_decode_available()` / `heic_hw_decode_available()` runtime
  probes and `MetadataNamespace::Avif` container facts.
- *(image)* `formats::export::recompress_jpeg`, behind `jxl-encode`, repacks a
  JPEG as JPEG XL without decoding its pixels, so that libjxl's `djxl` can
  rebuild the original file bit for bit. New example: `recompress_jpeg`.
- *(image)* gamut consumed as versioned crates.io dependencies managed in the
  workspace `Cargo.toml` (see the upstream-first policy in `AGENTS.md` and the
  update procedure in the README).
- *(bench)* First codec benches: JPEG, PNG, WebP, and TIFF encode+decode
  round-trips on the gamut backends, plus gated HEIC/AVIF hardware-decode benches
  that self-generate fixtures via heif-enc/avifenc and skip cleanly without the
  tools or a GPU (`docs/BENCHMARKS.md` records the results).
- *(examples)* `avif_inspect` example; all examples verified against the
  migrated backends with `--features full`.
- *(ci)* Compile-boundary jobs: invalid feature × target combinations must
  fail with the exact `compile_error!` text; `--features full` builds on the
  hosted tier-1 targets.

### Removed

The migration dependency graveyard — all **breaking** where a public API
hung off them:

- *(deps, codecs)* `zune-jpeg`, `zune-png`, `zune-jpegxl`, `jxl-oxide`,
  `jpeg-encoder`, `ravif`, `libaom-sys`, `avif-serialize`, `libheif-rs`,
  `image` (with its dav1d subtree leaving the lockfile), and the direct
  `jpegxl-src` dependency (it remains only as gamut-jxl-sys's own pinned
  build-dependency). `zune-core`/`zune-ppm` stay — PPM is a permanent
  exception, as are `gif` and `resvg`. `tiff` is replaced by gamut-tiff, and
  `libwebp-sys` and the in-repo unsafe WebP wrapper are removed in favor of gamut-webp.
- *(deps, metadata/containers)* `little_exif`, `img-parts`, `binrw` — with
  the whole in-repo binrw TIFF layer: the `tiff/` module and its public
  `TiffParser`/`TiffWriter`/`TiffValue`/`TiffTag` API.
- *(build)* The vendored `google/jpegli` submodule (and `.gitmodules`), the
  in-repo libjxl bindgen glue, and the `bindgen`/`cc`/`cmake`/`pkg-config`
  build-dependencies.
- *(image)* `decode_jxl_partial`; the hand-rolled JPEG
  APP1, PNG eXIf, and WebP RIFF EXIF scanners;
  `ExifContainer::Jpeg`/`Png`/`WebP`/`Avif` read paths;
  the never-implemented "planned backend" encode config structs.

### Fixed

- **CR2** lays components out along the row and puts slices side by side. Files
  with two components decode, a missing `ImageWidth` no longer makes the preview
  the raw image, and the size and bit depth come from the JPEG frame.
- **CRW** files open: the header length was taken for a type field that
  had to be 1. The camera, sensor size, and image area come from the file.
- **RAF** reads the sensor data block instead of the RAF directory, as
  little-endian unless the block says otherwise. The sensor size, black level, and
  X-Trans layout come from the file and not from the preview or the model name.
- `XTransPattern::standard` returns a real X-Trans layout, with 8 red, 20 green, and
  8 blue cells. It returned one that no sensor has, so an image without a pattern
  came out of the X-Trans demosaicers in wrong colours.
- `DemosaicMethod::Auto` uses an X-Trans algorithm for an image with an X-Trans
  pattern, where it always used AMaZE. An X-Trans algorithm refuses an image without
  a pattern with the new `DemosaicError::MissingXTransPattern`; it assumed
  `XTransPattern::standard`.
- `Demosaic::demosaic` returns a `Result` (**breaking**) and no longer panics. RAW
  processing and `CfaTransform::apply` report a failure as `ProcessingError::Demosaic`.
  An active area that reaches past the sensor is such a failure, for every algorithm.
- RAW processing no longer clips highlights with AMaZE, which is the default, LMMSE,
  RCD, or an X-Trans algorithm. They clamped 16-bit samples to the white level of the
  sensor, so a 14-bit image lost everything above a quarter of the range.
- White balance and bad pixel correction on RAW data follow the X-Trans pattern of an
  image that has one. They took the sites of a Bayer sensor, which put the gains on
  the wrong colours and compared sites of different colours.
- Bilinear demosaicing keeps the colour of the outermost pixels of the sensor. It
  darkened the last row and column and tinted the first ones.
- AMaZE, LMMSE, and RCD demosaicing keep the colour of the pixels near the edge of the
  active area. They took sites of another colour for the ones outside it.
- **NEF** unpacked samples use the byte order of the file.
- A lossless JPEG with a truncated header is an error and no longer a panic.
- A lossless JPEG whose Huffman table holds a difference category above 16 is an
  error, and a scan that ends inside a difference reads zeros. Both could panic,
  from an ARW or CR2, in a build with overflow checks. `LjpegDecoder::decode` reads
  category 16 as T.81 defines it, with no further bits.
- `BitPump::peek` and `get_bits` return the bits left, padded with zeros, for a read
  past the end of the data. They could return consumed bits above the ones asked for,
  and a 32-bit read with none left panicked in a build with overflow checks.
- `BitPump` stops at an EOI marker for good. A later read took the marker's second
  byte, and the bytes after it, as data.
- The synthesised sRGB ICC profile's `desc` element was a malformed
  `textDescriptionType`; the gamut-icc-built profile is spec-valid (pinned by
  a test parsing back colorants and TRC).
- Serialising empty/degenerate EXIF metadata no longer panics: gamut-exif
  emits a valid empty-IFD TIFF stream where little_exif panicked on this
  input.
- HEIC files with the major brand `heix` (10-bit or 4:2:2, such as Sony's `.HIF`) or
  `heim` are detected. A file with the major brand `mif1` is HEIC or AVIF according to
  its compatible brands, where it was always taken for AVIF. HEIC is detected in a
  build without `heic-decode` too: it can be probed, and decoding it is
  `RawError::Unsupported`.
- `CFAPattern` is now also accepted from UNDEFINED-typed IFD fields
  (previously BYTE only, silently defaulting to RGGB).

## [0.1.1](https://github.com/visualcommons/rawshift/compare/v0.1.0...v0.1.1) - 2026-05-29

### Added

- *(image)* add libjxl as an optional JPEG XL encoder backend

### Other

- move format and feature docs to per-crate READMEs
- add the per-crate README files

## [0.1.0](https://github.com/visualcommons/rawshift/releases/tag/v0.1.0) - 2026-05-29

Initial release.

### Added

- Cargo workspace layout: the `rawshift` facade crate plus `rawshift-core`
  (shared geometry, pixel, and metadata types), `rawshift-image` (still-image
  decoding, RAW processing, and encoding), and a `rawshift-video` placeholder.
- Still-image decoding with explicit, per-implementation decoder backend
  selection and configuration.
- PPM / Netpbm support via `zune-ppm`.
- HEIC / HEIF decode support via libheif.
- Layered RAW feature flags organized into a decode / encode / tier hierarchy.

### Build

- Workspace MSRV set to 1.90.0.
- Workspace-aware `justfile`, CI matrix, and lefthook pre-commit/pre-push hooks.
