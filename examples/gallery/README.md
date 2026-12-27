# rawshift gallery

A cross-platform GUI that demonstrates rawshift's decode paths, including
hardware-accelerated HEIC/AVIF decode.

Pick images from the filesystem. Each one is decoded, RAW files are developed, and
the result is shown with how its colour was handled, or with the error text where it
did not decode.

```sh
mise run gallery                          # the window
mise run gallery:headless path/to/*.jpg   # the same, printed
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
| `pipeline.rs` | detection, decode, and RAW development. No `iced` types. |
| `color.rs` | container colour resolution and the display transform via gamut-cmm. |
| `render.rs` | decoded image to texture, with preview downsampling. |
| `headless.rs` | the same with no window. A file that needs an absent hardware decoder is not counted as a failure. |
| `app.rs` | the window: state, messages, update, view. |

`pipeline` and `color` are free of `iced` types on purpose: the
headless runner and the unit tests drive exactly the code the window does, so
there is no second implementation to drift.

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
