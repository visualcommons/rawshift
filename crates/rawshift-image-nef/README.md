# rawshift-image-nef

Nikon NEF decoding for [rawshift](https://github.com/visualcommons/rawshift).

`NefFile` reads the metadata, the embedded thumbnail, and the sensor data of a
NEF. Uncompressed data and lossless and lossy compressed data decode. sNEF and High
Efficiency do not. [`docs/SUPPORT.md`](../../docs/SUPPORT.md#camera-raw) lists the
exact variants. `with_limits` holds a decode to a memory budget.

The image area comes from the MakerNote. A file that states none, such as one of the D300,
keeps the full sensor, masked columns included.

The decoded samples match LibRaw on files from a Nikon D300 and Z 6, and the image area on
those from the Z 6.

What is known about the format, with sources, is in
[`references/nikon-nef`](../../references/nikon-nef/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
