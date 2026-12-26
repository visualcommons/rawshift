# rawshift-video-matroska

Matroska and WebM support for
[rawshift](https://github.com/visualcommons/rawshift).

Backed by [`symphonia-format-mkv`](https://crates.io/crates/symphonia-format-mkv)
(MPL-2.0, pure Rust, no build script), which maps `V_MPEG4/ISO/AVC` and
`V_MPEGH/ISO/HEVC` tracks and surfaces their `CodecPrivate` — the same `avcC`
and `hvcC` records MP4 carries — as codec extra data.

Random access points are read from the bitstream, for H.264, HEVC, AV1, and VP9,
because the backend drops the container's keyframe mark. No symphonia type
appears in the public API.

## Not covered

Display rotation and colour. Matroska can state both, but the backend surfaces
neither, so every track reports no rotation and unspecified colour. Decoded HEVC
frames take their range and matrix from the bitstream where it states them.

Seeking lands on the packet that covers the requested time, which need not be a
random access point, and it fails once the end of the file has been read.

## License

Licensed under [MPL-2.0](../../LICENSE).
