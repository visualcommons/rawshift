# rawshift-image-dng

Adobe DNG decoding and encoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-dng`](https://github.com/visualcommons/gamut).

- `DngFile` reads the metadata, the embedded thumbnail, and the raw image of a
  DNG up to version 1.7, including Apple ProRAW.
- `DngContainer` lists every image a file declares without decoding it, and holds
  the decode of all of them to one budget.
- `opcodes` reads DNG opcode lists and applies gain maps.
- `export_dng` writes a DNG.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder.
- `encode`: the encoder.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
