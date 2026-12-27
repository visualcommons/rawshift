# rawshift-video-avi

AVI support for [rawshift](https://github.com/visualcommons/rawshift).

Written for rawshift in safe Rust, because no maintained Rust crate reads the
container. It covers:

- `idx1` and OpenDML indexes, so files over 2 GB read to their end.
- Recordings that were cut short. Without a usable index, the chunks are found by
  walking the file.
- Constant and variable bit rate audio.
- The `INFO` list, as `riff.INFO.*` entries, and the recording date.

## Not covered

Display times of codecs that reorder frames, such as H.264 and MPEG-4. AVI has no
field for them, so `Packet::pts` is `None`, and `dts` and seeking count in the
order of storage. Codecs that never reorder, such as Motion JPEG, DV, ProRes, and
VP9, have both.

Start codes. H.264 and HEVC normally have no configuration record in an AVI. Their
packets come out with start codes, as they are stored, and the track has an empty
`CodecConfig`.

Keyframes of a file without a usable index. Only the first frame counts as one
then, unless every frame of the codec stands on its own.

Palette changes in the middle of a stream, and the audio inside a type 1 DV stream,
which is listed as a data track.

## License

Licensed under [MPL-2.0](../../LICENSE).
