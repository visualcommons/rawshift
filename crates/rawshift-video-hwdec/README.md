# rawshift-video-hwdec

H.264 and HEVC video decoders for
[rawshift](https://github.com/visualcommons/rawshift), backed by the platform
hardware decoders in `rawshift-hwdec`.

## Why one crate for two codecs

The image side has a leaf crate per format because each wraps a different
codec library. Here both codecs go through the same seam and the same backend,
and the two implementations differ only in which configuration record they
carry — two crates would be near-identical copies. The `h264` and `hevc`
features give a build the same narrowing a split would, without the
duplication.

## Software decode

There is none here. `docs/SUPPORT.md` rules out shipping software
H.264 or HEVC: both are patent-encumbered independently of any
implementation's own license.
[`rawshift-video-libav`](../rawshift-video-libav/README.md) decodes through an
FFmpeg that is already installed instead. Where no backend exists the
decoders report `VideoError::HwDecoderUnavailable`, and container parsing,
track enumeration and metadata keep working regardless.

## Limits

`DecodeLimits` hold for the size the container states, before a session opens, and for
every decoded picture. `max_image_bytes` counts two bytes for each sample, as it does for
FFmpeg. The hardware layer takes no limits for a sequence, so a picture larger than the
container states is refused only after it is decoded.

## License

Licensed under [MPL-2.0](../../LICENSE).
