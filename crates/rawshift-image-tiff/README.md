# rawshift-image-tiff

TIFF decoding and encoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-tiff`](https://github.com/visualcommons/gamut).

It decodes the first page of a TIFF to 16-bit RGB and reads its EXIF, XMP, and ICC
profile. It encodes 8 and 16-bit RGB, compressed with Deflate by default.
`TiffDecodeConfig` holds a decode to a memory budget.

RAW formats built on TIFF, such as DNG and ARW, have crates of their own. Most
applications should use [`rawshift`](https://crates.io/crates/rawshift) instead of
this crate.

## Feature Flags

- `decode` (default): the decoder.
- `encode`: the encoder.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
