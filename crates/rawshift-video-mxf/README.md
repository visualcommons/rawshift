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
  seeking. In a file with one element per track, the index also says where each frame is.
  Its entries are read whole where there are more than their 16-bit length can state. If it
  has fewer than both it and the track state, or is whole and the frames were cut off, the
  frames whose ends are known come out, and then an error. The last frame with an entry is not
  one of them. If the track does not state its duration, the last packet has all that is left,
  and the error follows it.
- Recordings that were cut off. With one element per frame, all whole elements come out, and
  the end is no error. If a picture or sound track has no whole frame before the cut, the
  packets of the others come out, and then one error. That is also how an OP-Atom file with
  pictures ends that lost its index with its end. A track that states a duration of 0, or that a
  finished file declares and never uses, is no error.
- Picture size, frame rate, bit depth, chroma subsampling, and colour, from the
  descriptors.
- The writing application, as `mxf.*` entries, and the creation and modification
  times. The file does not state their time zone.

- H.264 and HEVC, which are stored with start codes. The packets come out with a length
  before each NAL unit, and the track has the configuration record, `avcC` or `hvcC`, that
  a decoder needs. `NalStream` in `rawshift-video-core` builds both.

Opening a file reads its metadata and index tables. Of the essence it reads only the first
frame of an H.264 or HEVC track, and if that has no parameter sets, the start of up to 511
more.

## Times

Times count from the first frame that is stored. PCM sound counts samples, and every
other track counts frames. The index says in what order frames are shown. Some writers,
`ffmpeg` among them, leave that out, or write no index. For H.264 and HEVC the bitstream
then says it. For another codec that may reorder frames, `Packet::pts` is `None`.

A seek lands on a frame that decoding can start on. The frames of H.264 and HEVC have to
say so themselves, whatever the index marks. A seek asks up to 4096 of the marked frames, and
reads up to 256 MiB of frames for that in all tracks together. If none can be a start, it lands
on the first frame. Sound that is stored between the frames lands
with them. Without an index, the frame is found by counting from the start of the file, and
a codec whose frames depend on each other lands on its first one.

## Not covered

- H.264 without parameter sets, as some AVC-Intra cameras record it. A decoder has to know
  the sets for each class and size, and rawshift does not have them. The track has an empty
  `CodecConfig`, its packets come out as they are stored, and decoders refuse it.
- H.264 or HEVC that is stored in one piece, without an index to say where the frames are.
- Codecs other than H.264, HEVC, and ProRes are listed as `VideoCodecId::Other`. MXF has no
  four-character codes. Only the label of a ProRes track names its profile, and the track
  gets the code of that profile.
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
