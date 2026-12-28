# rawshift-video-mxf

MXF support for [rawshift](https://github.com/visualcommons/rawshift).

MXF, SMPTE ST 377-1, is what broadcast cameras record and editing systems exchange.
This reader is written for rawshift in safe Rust, because the only `mxf` crate dates
from 2017. It covers:

- Files with one element per frame, such as the OP1a files of cameras, and with one
  element per track, such as the OP-Atom files of Avid systems.
- Partitioned files, found by the random index pack, by the footer, or by reading
  through a recording that was never finished.
- Index tables, for the order in which frames are shown, for keyframes, and for
  seeking.
- Picture size, frame rate, bit depth, chroma subsampling, and colour, from the
  descriptors.
- The writing application, as `mxf.*` entries, and the creation and modification
  times. The file does not state their time zone.

Opening a file reads its metadata and index tables, and not the essence.

## Times

Times count from the first frame that is stored. PCM sound counts samples, and every
other track counts frames. Where frames may be reordered and no index says how,
`Packet::pts` is `None`.

A seek lands on a frame that decoding can start on. Sound that is stored between the
frames lands with them. Without an index, the frame is found by counting from the
start of the file, and a codec whose frames depend on each other lands on its first
one.

## Not covered

- Start codes. H.264 has no configuration record in an MXF. Its packets come out with
  start codes, as they are stored, and the track has an empty `CodecConfig`.
- Codecs other than H.264 and ProRes, HEVC included, are listed as
  `VideoCodecId::Other`, without a four-character code, because MXF has none. The label of
  a ProRes track names its profile, and the track gets the code of that profile.
- Edits. The material package can present the essence from another point than its
  start, or join essence of several files.
- Timecode tracks, which have no packets, and encrypted essence.
- The samples of D-10 sound, which are packed with flags. Its packets are passed on
  as they are, and the codec is `AudioCodecId::Other`.
- Files with bytes before the first partition, which the standard allows.
- Several tracks in one essence container that are stored in one piece each. Opening
  such a file is an error.

## License

Licensed under [MPL-2.0](../../LICENSE).
