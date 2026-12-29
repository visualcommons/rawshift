# rawshift-image-cr2

Canon CR2 decoding for [rawshift](https://github.com/visualcommons/rawshift).

`Cr2File` reads the metadata, the embedded thumbnail, and the sensor data of a
CR2. Lossless JPEG data of one, two, or four components decodes, with or without
slices. sRaw and mRaw do not. `with_limits` holds a decode to a memory budget.

The black and white levels and the image area come from the MakerNote. If a file states no
known black level, as on the PowerShot G9, `decode_raw` measures it from the masked pixels.
Until then, or if no evenly dark ones are found, the level is 0.

The samples, levels, and image area match LibRaw on files from a Canon EOS 5D Mark II and
80D.

What is known about the format, with sources, is in
[`references/canon-cr2`](../../references/canon-cr2/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
