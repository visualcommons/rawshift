# rawshift-image-core

Shared contracts and image types for the image format crates of
[rawshift](https://github.com/visualcommons/rawshift).

- **Traits**: the contracts of a format crate, which are `FormatSniffer`,
  `FormatProber`, `MetadataReader`, `ImageDecoder`, and `ImageEncoder`.
- **Errors**: `RawError` and the kinds it wraps.
- **Images**: `RgbImage`, 16-bit RGB with its colour description.
- **Colour**: `resolve_color` finds the colour space a file declares, and
  `declare_color` finds what an encoder should write for one.

It re-exports [`rawshift-core`](../rawshift-core/README.md), and decodes no format
itself. Most applications should use
[`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `serde`: `Serialize` and `Deserialize` for the shared types.
- `cr2-decode`, `cr3-decode`, `crw-decode`, `nef-decode`, `raf-decode`: the error
  variants of these formats.
- `hw-planes`: helpers that read the planes of a hardware decoder. Internal.

## License

Licensed under [MPL-2.0](../../LICENSE).
