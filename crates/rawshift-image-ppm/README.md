# rawshift-image-ppm

PPM and Netpbm decoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`zune-ppm`](https://crates.io/crates/zune-ppm).

It decodes binary PGM (P5), PPM (P6), PAM (P7), and PFM files to 16-bit RGB. The
text variants and bitmaps (P1 to P4) are not supported.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder. Without it, only format detection is compiled.
- `serde`: `Serialize` and `Deserialize` for the option types.

## License

Licensed under [MPL-2.0](../../LICENSE).
