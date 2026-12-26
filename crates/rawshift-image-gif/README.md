# rawshift-image-gif

GIF decoding for [rawshift](https://github.com/visualcommons/rawshift), through
the [`gif`](https://crates.io/crates/gif) crate.

It decodes the first frame of a GIF to 16-bit RGB, and drops transparency.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
