# rawshift-image-raf

Fujifilm RAF decoding for [rawshift](https://github.com/visualcommons/rawshift).

`RafFile` reads the metadata, the embedded thumbnail, and the sensor data of a
RAF. Uncompressed data and compressed data of X-Trans sensors decode. Compressed data
of Bayer sensors and Super CCD do not.
[`docs/SUPPORT.md`](../../docs/SUPPORT.md#camera-raw) lists the exact variants.
`with_limits` holds a decode to a memory budget.

The decoded samples match LibRaw on files from a Fujifilm X-A1, X-T2, and X-T4.

What is known about the format, with sources, is in
[`references/fujifilm-raf`](../../references/fujifilm-raf/README.md). Most
applications should use [`rawshift`](https://crates.io/crates/rawshift) instead of
this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
