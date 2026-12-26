# rawshift-image-ljpeg

Lossless JPEG decoding for the RAW format crates of
[rawshift](https://github.com/visualcommons/rawshift).

`LjpegDecoder` decodes Huffman-coded lossless JPEG (ITU-T T.81 Annex H, SOF3),
which cameras use for sensor data:

- `decode` places the components as Sony ARW does.
- `decode_samples` returns them in stream order, for formats such as Canon CR2.
- `read_frame` reads the frame header alone.

It does not decode ordinary, lossy JPEG files. Applications normally use it through
[`rawshift`](https://crates.io/crates/rawshift).

## License

Licensed under [MPL-2.0](../../LICENSE).
