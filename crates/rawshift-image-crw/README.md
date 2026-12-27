# rawshift-image-crw

Canon CRW (CIFF) support for
[rawshift](https://github.com/visualcommons/rawshift).

`CrwFile` reads the metadata of a CRW. It does not decode the sensor data:
`decode_raw` returns `RawError::Unsupported`.

The parser is tested on files from a Canon EOS D30 and 10D, and a PowerShot G5 and G6.

What is known about the format, with sources, is in
[`references/canon-crw`](../../references/canon-crw/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the parser. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
