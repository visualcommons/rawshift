# rawshift-image-avif

AVIF decoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-avif`](https://github.com/visualcommons/gamut).

`AvifFile` reads the metadata, the auxiliary images, and the pixels of an AVIF.
8, 10, and 12-bit images decode in software on every target, except those that use
intra block copy or film grain. With `hw`, a hardware AV1 decoder is tried first.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): the decoder.
- `serde`: `Serialize` and `Deserialize` for the option types.
- `hw`: hardware decode through the backend of the target platform.
- `hw-videotoolbox`, `hw-vaapi`, `hw-mediacodec`: one backend, which fails to
  compile on a platform without it.

## License

Licensed under [MPL-2.0](../../LICENSE).
