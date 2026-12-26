# rawshift-image-svg

SVG rasterization for [rawshift](https://github.com/visualcommons/rawshift),
through [`resvg`](https://crates.io/crates/resvg).

It renders an SVG to 16-bit RGB at the size the file declares.
`ResvgDecodeConfig::dpi` sets the resolution that physical units convert at.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the renderer. Without it, only format detection is compiled.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
