# rawshift-image-cr3

Canon CR3 support for [rawshift](https://github.com/visualcommons/rawshift).

`Cr3File` reads the metadata of a CR3. It does not decode the sensor data, whose
CRX codec is not implemented: `decode_raw` always returns an error.

The parser is tested on synthetic files only, not on files from a camera.

What is known about the format, with sources, is in
[`references/canon-cr3`](../../references/canon-cr3/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the parser. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
