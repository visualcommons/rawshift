# rawshift-image-nef

Nikon NEF decoding for [rawshift](https://github.com/visualcommons/rawshift).

`NefFile` reads the metadata, the embedded thumbnail, and the sensor data of a
NEF. Uncompressed data and lossless and lossy compressed data decode. sNEF and High
Efficiency do not. [`docs/SUPPORT.md`](../../docs/SUPPORT.md#camera-raw) lists the
exact variants. `with_limits` holds a decode to a memory budget.

The image area comes from the MakerNote. If a file states neither an area nor a black level,
as on the D300, `decode_raw` looks for a strip of masked columns at the right edge and leaves
it out. Until then, or without clear evidence of one, the area is the full sensor.
In rare cases, a picture with a perfectly even, sharp, upright edge at the right could be cut
there. The samples from `decode_raw` stay whole, and only the area and the crop change.

The decoded samples and the image area match LibRaw on files from a Nikon D300 and Z 6.

What is known about the format, with sources, is in
[`references/nikon-nef`](../../references/nikon-nef/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
