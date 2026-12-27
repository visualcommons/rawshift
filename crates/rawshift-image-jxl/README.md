# rawshift-image-jxl

JPEG XL decoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-jxl`](https://github.com/visualcommons/gamut).

It decodes JPEG XL to 16-bit RGB and reads its ICC profile, but not yet its EXIF or
XMP.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder, in pure Rust.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
