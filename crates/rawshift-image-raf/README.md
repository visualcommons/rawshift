# rawshift-image-raf

Fujifilm RAF decoding for [rawshift](https://github.com/visualcommons/rawshift).

`RafFile` reads the metadata, the embedded thumbnail, and the sensor data of a
RAF. Only unpacked data decodes, with one sample per 16 bits, from Bayer and
X-Trans sensors. Super CCD does not. `with_limits` holds a decode to a memory
budget.

The decoder is tested on synthetic files only, not on files from a camera.

What is known about the format, with sources, is in
[`references/fujifilm-raf`](../../references/fujifilm-raf/README.md). Most
applications should use [`rawshift`](https://crates.io/crates/rawshift) instead of
this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
