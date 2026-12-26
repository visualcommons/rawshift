# rawshift-image-jpeg

JPEG decoding and encoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-jpeg`](https://github.com/visualcommons/gamut).

It decodes baseline and progressive JPEG to 16-bit RGB, tagged with the colour
space the file declares, and encodes 8-bit JPEG with EXIF, XMP, and an ICC
profile.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder.
- `encode`: the encoder.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
