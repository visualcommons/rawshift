# rawshift-image-webp

WebP decoding and encoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-webp`](https://github.com/visualcommons/gamut), in pure Rust.

It decodes lossy and lossless WebP to 16-bit RGB, tagged with the colour space the
file declares, and reads and writes EXIF, XMP, and ICC profiles.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder and the metadata reader.
- `encode`: the encoder.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
