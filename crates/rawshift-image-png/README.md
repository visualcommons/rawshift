# rawshift-image-png

PNG decoding and encoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-png`](https://github.com/visualcommons/gamut).

It decodes every PNG colour type and bit depth to 16-bit RGB, dropping
transparency, and tags the image with the colour space the file declares.
`PngDecodeConfig` limits the size of what it decodes.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder.
- `encode`: the encoder.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
