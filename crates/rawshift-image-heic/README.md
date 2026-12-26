# rawshift-image-heic

HEIC and HEIF decoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-heic`](https://github.com/visualcommons/gamut).

`HeicFile` reads the metadata and lists the auxiliary images of a HEIC on every
target. Pixels need a hardware HEVC decoder and the `hw` feature. Without one,
decoding fails with `RawError::HwDecoderUnavailable`, and
`heic_hw_decode_available` tells beforehand.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): `HeicFile` and the metadata reader.
- `serde`: `Serialize` and `Deserialize` for the option types.
- `hw`: hardware decode through the backend of the target platform.
- `hw-videotoolbox`, `hw-vaapi`, `hw-mediacodec`: one backend, which fails to
  compile on a platform without it.

## License

Licensed under [MPL-2.0](../../LICENSE).
