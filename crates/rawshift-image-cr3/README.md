# rawshift-image-cr3

Canon CR3 support for [rawshift](https://github.com/visualcommons/rawshift).

`Cr3File` reads the metadata of a CR3 and decodes its sensor data: lossless RAW and lossy
C-RAW, in full-frame and cropped modes, and the normal picture of a Dual Pixel RAW. The
size, image area, and levels come from the file. RAW burst returns
`RawError::Unsupported`, because no sample file was found. `with_limits` holds a decode to
a memory budget.

The sensor values equal LibRaw's on files from a Canon EOS M50 and R6.
[`docs/SUPPORT.md`](../../docs/SUPPORT.md#camera-raw) lists them.

What is known about the format, with sources, is in
[`references/canon-cr3`](../../references/canon-cr3/README.md). Most applications
should use [`rawshift`](https://crates.io/crates/rawshift) instead of this crate.

## Feature Flags

- `decode` (default): the parser. Without it, only format detection is compiled.

## License

Licensed under [MPL-2.0](../../LICENSE).
