# rawshift gallery

A cross-platform GUI that demonstrates rawshift's decode and encode paths end
to end, including hardware-accelerated HEIC/AVIF decode.

Pick images from the filesystem. Each one is decoded, re-encoded through every
selected output format with adjustable settings, written to the system temp
directory, and decoded back. Results are shown side by side per source with a
numeric comparison against the original — or, where a stage failed, the error
text inside an empty placeholder.

The settings panel has no control for JPEG density, JPEG XL coded bit depth, or
C2PA. Those keep the library's defaults.

```sh
mise run gallery                          # the window
mise run gallery:headless path/to/*.jpg   # the same matrix, no window
mise run gallery:check                    # fmt + clippy + tests
```

## Why this is not a workspace member

`examples/gallery` sits in the root `Cargo.toml`'s `exclude` list and carries
its own `[workspace]` table.

As a member it would put iced, wgpu, and winit into the workspace's lockfile and
into every `--workspace` build. Cargo has no optional dev-dependencies, so an
`[[example]]` with `required-features` would not have avoided that. Standing
outside, it is built only by the `gallery*` tasks in `mise.toml` and the `gallery`
CI job.

A `[patch.crates-io]` block in the workspace manifest does not reach a package
outside it. While rawshift takes gamut from git, this manifest therefore repeats the
workspace's block, and the two have to change together (see `AGENTS.md`).

## Linux

No system development packages are needed. The crate selects iced's `x11` and
`wayland` features; `wayland` brings `winit/wayland-dlopen`, so libwayland is
loaded at runtime rather than linked. Those two features are not optional
extras — they are the only windowing backends on Linux, and building with
`default-features = false` and neither of them selected fails in `wayland-sys`,
whose build script requires `wayland-client` through pkg-config.

## Layout

| Module | Role |
| --- | --- |
| `pipeline.rs` | decode → encode → temp file → decode → compare. No `iced` types. |
| `color.rs` | container colour resolution and the display transform via gamut-cmm. |
| `settings.rs` | the encode-settings model, holding the library's own config structs. |
| `render.rs` | decoded image to texture, with preview downsampling. |
| `headless.rs` | the same matrix with no window. |
| `app.rs` | the window: state, messages, update, view. |

`pipeline`, `color`, and `settings` are free of `iced` types on purpose: the
headless runner and the unit tests drive exactly the code the window does, so
there is no second implementation to drift.

## What the numbers mean

- **bit-exact** — every sample matched.
- **LOSSLESS VIOLATED** — a lossless configuration (PNG, TIFF, or lossless
  WebP/AVIF/JXL) changed a bit it codes, which is a defect rather than expected
  loss. WebP, and AVIF unless a depth of 10 or 12 bits is chosen, code 8 bits, so a
  source with more shows a small max Δ there without this verdict.
- **PSNR / max Δ** — for lossy configurations, computed on the
  full-resolution buffers (the on-screen previews are downsampled; the numbers
  are not).
- **no hardware decoder** — HEIC only: expected on a machine with no backend, and not
  counted as a failure. A decoder that exists but *rejects* the bitstream is
  counted: that is an interoperability gap, not an absent backend.

## Colour management

Two layers, addressed separately:

- **Container** — what the file declared. rawshift resolves this now:
  `RgbImage::color()` carries the CICP description, and the raw profile is in
  `ImageMetadata::icc_profile`. The panel under each source shows both.
- **Display** — getting the samples into the viewer's space. An
  ICC-authoritative source (one tagged `UNSPECIFIED`, meaning its profile has
  no faithful CICP expression) goes through `gamut-cmm`. Any other tag goes
  through rawshift's `convert_to_srgb`. What neither can convert, such as a
  LUT-based profile, PQ and HLG, or an unknown colour space with no profile, is
  shown as sRGB with a visible warning rather than refused.
