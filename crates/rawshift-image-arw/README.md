# rawshift-image-arw

Sony ARW decoding for [rawshift](https://github.com/visualcommons/rawshift).

`ArwFile` reads the metadata, the embedded thumbnail, and the sensor data of an
ARW. Lossless, uncompressed, and lossy ARW 2 files decode. ARW 1, ARW 6, the M
and S sizes, and pixel shift do not. `with_limits` holds a decode to a memory
budget.

What is known about the format, with sources, is in
[`references/sony-arw`](../../references/sony-arw/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
