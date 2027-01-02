# rawshift

> Project status: Alpha as of May 31, 2026. APIs are actively being stabilized.

Raw image processing library focused on compatibility, correctness, and interoperability.

## Why rawshift?

Image processing is messy and no single library could do it all (e.g., accurate colour, complete metadata, consistent format support). Rawshift seeks to stand out in at least some of the following ways:

- Compatibility: A single library processes all forms of image formats including all popular compressed and RAW image formats used by both consumers and creative professionals.
- Correctness: While decoding implementations should remain flexible (e.g. to slightly non-conformant image), it should strictly conform to open standards and retain maximum metadata across formats.
- Interoperability: This library compiles and is optimized for several standard desktop and mobile platforms. This is possible because the majority of the library is written in pure Rust and non-Rust dependencies are encapsulated with best practices.

## Scope and Priorities

rawshift is both a wrapper for image and video decoding needs, as well as implementations for various (often proprietary) RAW formats validated against specific camera bodies.

The key priorities in order are:
- **Porting and stabilizing capabilities into Rust:** Most codecs, AV1 still images included, are now pure Rust through [gamut](https://github.com/visualcommons/gamut). HEVC (HEIC) pixels are decoded only by platform hardware decoders or, on Linux, by the FFmpeg installed on the system. It is unreasonable to port everything in the short term and it is equally important to actively avoid implementations that are vibe-coded or that have dubious code licensing. The goal is to eventually support portable Rust equivalents that have the same features and performance characteristics of the benchmark implementations.
- **Output Quality:** Porting to Rust expands our test coverage and allows us to contribute to dependent libraries for feature parity. We validate these improvements by testing decoding against our camera database.
- **Performance:** Given mature and feature-complete libraries, we optimize the cost of common operations for various tasks end-to-end (e.g. thumbnailing, RAW development, metadata reading)

rawshift does not encode. Hand the decoded samples to an encoder of your choice, such as one of the gamut crates.

<!-- TODO: Add in-repo benchmark comparing our current outputs to other libraries -->

## Getting Started

> This library is still in active development. See `master` branch for latest improvements (noting potential instability). Alpha packages may be published to crates.io occasionally.

<!-- TODO: Add docs on the specific features, etc. on the docs.rs page -->

### Seeing it work

`crates/rawshift-image/examples/` holds small CLI examples (develop a RAW, dump
metadata, inspect an AVIF/HEIC container).

For an end-to-end view there is a GUI, [`examples/gallery`](examples/gallery):
pick images and each is decoded, or developed if it is a RAW, and shown with how its
colour was handled. It also reports which hardware decode backend is active.

```sh
mise run gallery                          # the window
mise run gallery:headless path/to/*.jpg   # the same, printed
```

It is a standalone package outside the workspace and is never published. Its
README explains why.

## Format Support

Rawshift targets both still image and video formats. Image decoding is the
current focus; video support covers less so far (see [Video](#video)).

> Features and performance are constantly improving. Most functionality is
> implemented from scratch to meet project goals, so expect progressive
> format-support improvements over time. We aim to be liberal in what we accept.

### Images

Decode support spans the common compressed formats (JPEG, PNG, WebP, JXL, AVIF,
HEIC, GIF, TIFF, SVG, PPM) plus a growing set of RAW formats, prioritised as:

- Sony ARW (lossless, uncompressed, and lossy; not ARW 1, ARW 6, M/S sizes, or pixel shift)
- Adobe DNG (up to v1.7, including what is necessary for Apple ProRAW)
- Standard TIFF
- Canon CR3 (RAW and C-RAW; not RAW burst)
- Canon CR2
- Canon CRW (not the PowerShot Pro90 IS or G1)

The full per-format support table, with backend libraries and maturity status, is in
the
[`rawshift-image` README](./crates/rawshift-image/README.md#format-support).

HDR images (PQ and HLG) keep their samples when decoded. Converting one to sRGB for
an SDR screen is an explicit call; see
[HDR images](./crates/rawshift-image/README.md#hdr-images).

### Video

With the `video` feature, rawshift reads the tracks, timeline, and metadata of
MP4, M4V, QuickTime, Matroska, WebM, AVI, and MXF files on every target. With `libav`
too, HEVC, H.264, AV1, VP9, and ProRes streams decode completely where FFmpeg is installed
on a Linux system, except for [H.264 streams whose level is too low](./crates/rawshift-video-libav/README.md#delay),
which can lose early frames. With `hw` alone, HEVC and 8-bit H.264 decode through VAAPI, which
has been run on one AMD GPU. The full support table is in the [`rawshift-video` README](./crates/rawshift-video/README.md#support).

## Crates

rawshift is a Cargo workspace:

| Crate            | Purpose                                                                                                          |
| ---------------- | ---------------------------------------------------------------------------------------------------------------- |
| [`rawshift`](./crates/rawshift)                       | Facade. Re-exports `rawshift-image` and `rawshift-video` behind the coarse `image` and `video` features. Most consumers depend on this. |
| [`rawshift-image`](./crates/rawshift-image/README.md) | Still-image decoding and RAW processing. Carries the full per-format feature system.                  |
| `rawshift-image-*` format crates                     | Independently usable format leaves (`jpeg`, `png`, `dng`, `arw`, and others) behind shared `rawshift-image-core` contracts. |
| `rawshift-image-{metadata,ifd,ljpeg}`                 | Focused support crates shared by format leaves; applications normally use them transitively.                    |
| [`rawshift-video`](./crates/rawshift-video/README.md) | Video containers, tracks, timelines, metadata, and frame decode (see [Video](#video)).                           |
| `rawshift-video-{core,isobmff,matroska,avi,mxf,hwdec,libav}` | Focused crates behind `rawshift-video`; applications normally use them transitively.                    |
| [`rawshift-libav`](./crates/rawshift-libav/README.md) | Decode through the FFmpeg installed on a Linux system. HEIC and video use it with `libav`.                       |
| [`rawshift-core`](./crates/rawshift-core/README.md)   | Shared types — geometry, codec descriptors, the metadata model. Charter is documented on the crate.              |

## Feature Flags

### Facade — `rawshift`

The `rawshift` facade deliberately exposes only coarse features:

- `image` *(default)* — still-image support (`rawshift-image` with its own default formats).
- `video` — video support (`rawshift-video` with every container and codec).
- `serde` — `Serialize`/`Deserialize` for metadata and option types.
- `hw`, `hw-videotoolbox`, `hw-vaapi`, `hw-mediacodec` — hardware decode
  (required for video and HEIC without `libav`; tried before software for AVIF) via
  `rawshift-hwdec`; `hw` picks the
  native backend for the compile target, the `hw-*` flags pin one explicitly
  and fail the compile elsewhere (see [docs/SUPPORT.md](./docs/SUPPORT.md)).
- `libav` — HEIC and video decode without a GPU, through FFmpeg 7, 8, or 9 where it is installed on
  a 64-bit linux-gnu system. FFmpeg is opened at run time, and neither linked nor bundled
  (see [docs/SUPPORT.md](./docs/SUPPORT.md#ffmpeg-installed-on-the-system)).
- `full` — every image format, `video`, `serde`, `hw`, and `libav`.

The facade does **not** re-export per-format flags. Cargo cannot forward a child
crate's features, so re-listing them would be duplicated, rot-prone state — and
a build that wants only video should never have to reason about image flags. For
fine-grained control over individual formats, depend on `rawshift-image` or
`rawshift-video` directly.

### Per-crate feature systems

The image and video libraries each carry their own feature systems — restating
them here would duplicate state that drifts. See each crate's README:

- [`rawshift-image` feature flags](./crates/rawshift-image/README.md#feature-flags)
  — a tiered per-format system (bundles → formats → decode →
  infrastructure; gamut is the backend, plus three retained implementation
  aliases for the permanent exceptions).
- [`rawshift-video` feature flags](./crates/rawshift-video/README.md#feature-flags)
  — mirrors the image tiers: bundles, containers, codecs, decode, and
  hardware backends.

## Official supported device list

*A device is officially supported if we have thoroughly tested compatibility for it.*

> Compatibility is verified against the decoder named for each format in the [`rawshift-image` support table](./crates/rawshift-image/README.md#format-support).

> The list holds phones and Sony cameras. Canon, Nikon, and Fujifilm are in [docs/SUPPORT.md](./docs/SUPPORT.md#camera-raw), with every supported variant and the camera file that proves it. The [compatibility page](https://visualcommons.github.io/rawshift/) shows which file was tested on which platform.

> HEIC needs a GPU or FFmpeg: see [iPhone HEIC](./docs/SUPPORT.md#iphone-heic).

> The **Image Formats** column lists formats with verified decode support. The **Video Formats** column lists formats produced by the device — none is verified on a file from the device, and only part of them decodes (see [Video](#video)).

| Device                 | Image Formats   | Video Formats         | Notes |
| ---------------------- | --------------- | --------------------- | ----- |
| Sony A7IV (ILCE-7M4)   | ARW             | XAVC HS, XAVC S       |       |
| Sony a6700 (ILCE-6700) | ARW             | XAVC HS, XAVC S       |       |
| iPhone 11 Pro Max      | HEIC            | HEVC, H.264           | HEIC checked by hand through FFmpeg |
| iPhone 12 Pro          | DNG             | HEVC, H.264, ProRes   |       |
| iPhone 13 Pro Max      | HEIC            | HEVC, H.264, ProRes   | HEIC checked by hand through FFmpeg |
| iPhone 17 Pro Max      | HEIC            | HEVC, H.264, ProRes   | HEIC checked by hand through FFmpeg |
| Samsung SM-S901E       | DNG             | HEVC, H.264           |       |

## MSRV

The minimum supported Rust version (MSRV) tracks the minimum required by our upstream dependencies (currently **1.92.0**, set by [gamut](https://github.com/visualcommons/gamut)) and will remain as low as the upstream dependencies require — it is never raised independently.

## Upstream dependency: gamut

rawshift consumes the published [gamut](https://github.com/visualcommons/gamut) crates for image primitives, color, metadata, container parsing, and codecs. Their versions are managed centrally in the workspace `Cargo.toml`; git dependencies are not permitted because they prevent publishing rawshift. See [AGENTS.md](AGENTS.md) for the upstream-first policy that governs when rawshift may change in response to a gamut gap.

> [!NOTE]
> **Temporarily, gamut comes from git.** The `[patch.crates-io]` block in `Cargo.toml` replaces the published crates with one pinned gamut commit, so that rawshift can use gamut changes before they are published. rawshift cannot be released while it is there. To undo it, wait until gamut has published what rawshift uses, raise the version requirements to those releases, delete the block here and in `examples/gallery/Cargo.toml`, and run `cargo update` in both. In `mise.toml`, `check:publish` then builds each package again on its own.

### Updating gamut dependencies

The workspace dependency table is the single point where upstream behaviour enters rawshift. Updating it is a deliberate, reviewed change, not a drive-by edit.

1. **One commit, one concern.** The commit updates only the gamut requirements in `[workspace.dependencies]` (plus `Cargo.lock`). No code changes ride along — migrations that *depend* on the update land in follow-up commits or a separate PR.
2. **Confirm the gate shipped.** Every gamut issue that blocked rawshift work must be closed and merged to gamut `master`, and the affected crates must be published to crates.io.
3. **Full test run.** `cargo test --workspace` and
   `cargo test -p rawshift-image --features full` must pass, including
   fixture-driven tests. Do not use workspace-wide `--all-features`: it
   deliberately enables mutually exclusive platform hardware backends.
4. **Full benchmark run.** Run the criterion benches (`decode`, `demosaic`, `pipeline`) before and after the update on one idle machine, as [docs/BENCHMARKS.md](docs/BENCHMARKS.md) describes. Unexplained regressions block the update.
5. **CHANGELOG note.** Any behavioural change — decoder output bytes, error variants, metadata fidelity — gets a `CHANGELOG.md` entry. A pure no-op update is recorded as such.

Crates are added to `[workspace.dependencies]` **lazily**, as each migration issue starts consuming one, so the dependency list stays an accurate record of what rawshift actually uses.

## Development

It is important that development velocity is maintained regardless of project complexity. Unit tests for all contributions are expected, especially for platform-specific behaviours!

### Setup

Install [mise](https://mise.jdx.dev), then the pinned tools and the git hooks:

```sh
mise trust && mise install
mise run setup
```

The pre-commit hook formats the staged code. The pre-push hook checks formatting
and runs Clippy on default features. Neither runs the tests.

### Testing

```sh
# before a pull request: Clippy and tests with all image formats
mise run verify

# whole workspace, default features
mise run test:default
```

Both fetch the real fixtures and generate the synthetic ones first. `mise tasks`
lists every task, and [DEVELOPMENT.md](DEVELOPMENT.md) describes the gate tiers,
system dependencies, and releases.

## Sovereignty

It is my intention (as developer and maintainer) to ensure rawshift remains open permissively to all.

## License

While many open-source implementations historically used LGPL or similar licenses, rawshift prefers a more permissive license (MPL-2.0; see [LICENSE](./LICENSE)). You are free to link to any software although we welcome contributions in any way.
