# rawshift-video-avi

AVI support for [rawshift](https://github.com/visualcommons/rawshift).

Written for rawshift in safe Rust, because no maintained Rust crate reads the
container. It covers:

- `idx1` and OpenDML indexes, so files over 2 GB read to their end.
- Recordings that were cut short. Without a usable index, the chunks are found by
  walking the file.
- Constant and variable bit rate audio.
- The `INFO` list, as `riff.INFO.*` entries, and the recording date.
- H.264 and HEVC, which are normally stored with start codes. The packets come out with
  a length before each NAL unit, and the track has the configuration record, `avcC` or
  `hvcC`, that a decoder needs. `NalStream` in `rawshift-video-core` builds both.

Opening a file reads its headers and an index, and the first frame of an H.264 or HEVC
track. If that has no parameter sets, it reads the start of up to 511 more.

## Times

AVI has no field for the time at which a frame is shown. Each frame has the time of its
place in the file as its `dts`. For H.264 and HEVC, the bitstream says in what order the
frames are shown. The first one shown gets the time of the first one stored, and so on, so
the `pts` starts at 0, and a `dts` can be later than the `pts`. The `ffmpeg` command line
reports most files with the same times, all later by the number of frames that its decoder
holds back. In some files of both codecs the difference is not constant: it gives two or more
frames the same time, where the times here stay regular.

Where the bitstream does not say, the `pts` is `None`. That is so for the rare H.264
streams with a picture order count of type 1, for damaged frames, and for other codecs that
reorder frames, such as MPEG-4. Their seeks count in the order of storage. Codecs that never
reorder, such as Motion JPEG, DV, ProRes, and VP9, have both times.

## Keyframes

The frames of H.264 and HEVC tell themselves whether decoding can start on them, also in a
file without an index. A seek starts from the marks of the index, or from every frame where
there are none, and asks each frame, going back from the requested time. It asks up to 4096
frames of a track, and reads up to 256 MiB of frames for that in all tracks together. If none
can be a start, it lands on the first frame.

For other codecs the index tells. Without a usable one only the first frame counts as a
keyframe, unless every frame of the codec stands on its own.

## Not covered

H.264 and HEVC streams without parameter sets in their first 512 frames or in the header.
The track has an empty `CodecConfig` then, the packets come out as they are stored, and
decoders refuse the track.

H.264 and HEVC chunks with two access units. Each chunk becomes one packet, and FFmpeg refuses
such a packet with an error.

Palette changes in the middle of a stream, and the audio inside a type 1 DV stream,
which is listed as a data track.

## License

Licensed under [MPL-2.0](../../LICENSE).
