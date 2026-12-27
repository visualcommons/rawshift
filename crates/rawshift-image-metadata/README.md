# rawshift-image-metadata

Metadata adapters shared by the image format crates of
[rawshift](https://github.com/visualcommons/rawshift).

They convert between the metadata model of
[`rawshift-core`](../rawshift-core/README.md) and the
[gamut](https://github.com/visualcommons/gamut) metadata crates:

- `icc`: ICC profile bytes, and an sRGB profile to convert to.
- `exif`: building and parsing EXIF.
- `xmp`: checking that an XMP packet is well formed.
- `bridge`: conversion to and from the unified model of `gamut-metadata`.

Applications normally use it through
[`rawshift`](https://crates.io/crates/rawshift).

## Feature Flags

- `exif`: the `exif`, `xmp`, and `bridge` modules.
- `ifd-parser`: the `gamut-ifd` dependency.

## License

Licensed under [MPL-2.0](../../LICENSE).
