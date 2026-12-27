# rawshift-image-heic

HEIC and HEIF decoding for
[rawshift](https://github.com/visualcommons/rawshift), through
[`gamut-heic`](https://github.com/visualcommons/gamut).

`HeicFile` reads the metadata and lists the auxiliary images of a HEIC on every
target. Pixels need a hardware HEVC decoder and the `hw` feature, or FFmpeg 7, 8,
or 9 installed on 64-bit linux-gnu and the `libav` feature. Without either, decoding
fails with `RawError::HwDecoderUnavailable`. `heic_decode_available` tells beforehand
whether there is a decoder, and `heic_hw_decode_available` whether it is a hardware one.

Most applications should use [`rawshift`](https://crates.io/crates/rawshift)
instead of this crate.

## Feature Flags

- `decode` (default): `HeicFile` and the metadata reader.
- `serde`: `Serialize` and `Deserialize` for the option types.
- `hw`: hardware decode through the backend of the target platform.
- `hw-videotoolbox`, `hw-vaapi`, `hw-mediacodec`: one backend, which fails to
  compile on a platform without it.
- `libav`: software decode through the system's FFmpeg, which is opened at run time.
  It compiles on every target, and finds no decoder on others than 64-bit linux-gnu.

## License

Licensed under [MPL-2.0](../../LICENSE).
