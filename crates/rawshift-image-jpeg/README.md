# rawshift-image-jpeg

JPEG decoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-jpeg`](https://github.com/visualcommons/gamut).

It decodes baseline and progressive JPEG to 16-bit RGB, tagged with the colour
space the file declares.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
