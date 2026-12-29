# rawshift-video-libav

Software video decoders for [rawshift](https://github.com/visualcommons/rawshift),
through the FFmpeg that is already installed on a Linux system.

It connects [`rawshift-libav`](../rawshift-libav/README.md), which opens FFmpeg at run
time and holds all of its FFI, to the decoder contract of `rawshift-video-core`.
Applications normally use it through `rawshift-video` with its `libav` feature.

## What it decodes

| Codec | Needs |
| --- | --- |
| HEVC, H.264, VP9, ProRes | an FFmpeg built with its own decoder for the codec |
| AV1 | an FFmpeg built with libdav1d |

- 8 and 10 bits, 4:2:0 and 4:2:2, in planar frames. Any other format fails with
  `VideoError::HwDecoderUnavailable`.
- ProRes 422 at 10 bits, and 4444 at 12, progressive and interlaced. A frame with alpha has
  it as a fourth plane.
- Every frame, in display order, with the display time of its packet. H.264 has one exception,
  under [Delay](#delay).
- HEVC and H.264 tracks need a configuration record (`hvcC`, `avcC`). AVI and MXF files have
  none, and their demuxers build it from the parameter sets in the stream.
- An H.264 packet without a display time only starts a stream if it is an IDR picture. After
  another recovery point, pictures can come that are shown before it and cannot be decoded,
  and only the time tells which those are.

## More views or layers

An H.264 stream can have more views than one (MVC, as for stereo video) or more layers (SVC).
The base view or layer decodes, as with the `ffmpeg` command line, and the others do not. FFmpeg
passes over their units, except for their picture parameter sets, which it refuses. So rawshift
leaves those out of what FFmpeg gets. The packets that a demuxer gives still have them.

Which sets those are is told by the number of the sequence parameter set they name. In some
streams the base view and another one use the same number. Then a set that comes before a slice
of the base view goes to FFmpeg. If it is another layer's after all, and has a feature that
FFmpeg does not decode, such as flexible macroblock ordering, the stream is refused.

Some files have the second view in packets of its own. `send_packet` takes such a packet without
an error, and no frame comes out for it.

## Delay

A decoder holds frames back until it is sure that no other goes before them. An H.264 stream
can state how far it reorders its pictures, and most encoders do. Then that is the delay.

Where it is not stated, the decoder holds back as many frames as the level of the stream has
room for, and at most 15. In 1080p that is 4 frames at level 4, and 15 at level 5.1. So the
first frame comes out after that many more packets, also after each seek, and that many frames
are in memory. `flush` gives the rest. A thumbnail takes the keyframe alone and then flushes, so
it needs no further packets. Without this delay, FFmpeg drops the frames that turn out to be
late, and reports nothing.

That still happens where the level is too low for the size of the pictures or for how far they
are reordered. The standard forbids such a stream, but an encoder can be told to write one. The
delay is then too short at first, and FFmpeg only makes it longer once a frame was late.

Streams that cannot reorder pictures have no such delay: those with a picture order count of
type 2, as x264 writes without B-frames, and those of the intra-only profiles. A stream of the
Baseline profile can reorder pictures.

## ProRes

- The container's code gives the bit depth: 12 for `ap4h` and `ap4x`, and 10 for any other, as
  on the `ffmpeg` command line. The chroma format and alpha are in the header of each frame.
- What the frame header states about the colour wins over the container. Both 0 and 2 mean
  "not stated" there, and then the container answers. FFmpeg 7 and 8 do the same, except
  that they report a matrix of 0 as RGB, which ProRes never is. FFmpeg 9 leaves the container
  out. The range is always limited, as FFmpeg reports it.
- Alpha is not affected by that range: 0 is transparent, and the largest value opaque. The
  colours are as they were coded, and nothing says whether they are multiplied with it.
- ProRes RAW is another codec, and is not decoded.

## Seeking

After a seek, reset the decoder. It then drops packets up to the next random access
point, and the frames that are shown before that point, because some of them refer to
pictures that were never decoded. To reach a time between two keyframes, seek to it, and
drop frames until the one shown at that time.

A random access point is a picture from which on every frame is exact: an IDR picture or a
recovery point with a count of 0 and an exact match in H.264, an IRAP picture in HEVC, and
a keyframe that is shown in AV1 and VP9. These are none, and a seek goes back past them:

- an intra picture without a recovery point, as x264 inserts at a scene cut close to the
  last keyframe
- the start of a gradual refresh, in H.264 and HEVC
- a keyframe of AV1 that is shown later, an intra-only frame, and a switch frame

A stream that refreshes gradually often has one random access point, at its start. Every
seek then decodes from there, and after damage nothing more comes out. A stream that has
none, because its start was cut off, does not decode.

If no frame comes out of the packets since the decoder was opened, reset, or last flushed,
and no error either, `flush` fails, so that this does not look like the end of the stream.
A `DecoderRegistry` adds that check to every decoder it opens.

Every ProRes frame is a random access point.

## Damaged streams

A packet that FFmpeg finds an error in fails with `VideoError::Decode`. The `ffmpeg`
command line conceals the damage instead. The frames decoded before it still come out,
with two exceptions in H.264. The failing packet takes along the frame that was due at that
moment, if there was one. And FFmpeg reports some damage, such as a missing slice, only
when it outputs the picture, which also costs the frames that wait behind it. Decoding goes
on from the next random access point, because the pictures before it can refer to the
damaged one.

After an H.264 recovery point, a healthy stream can tell the decoder to forget pictures from
before it. After a seek or a cut there, the decoder never had them, and FFmpeg takes that for
damage. The slice headers count the pictures, so rawshift can tell such a name, which goes back
further than the recovery point, from the name of a picture that is missing after it. Only
for a packet with a name of the first kind, FFmpeg conceals what it can instead of failing.
The damage it finds in a slice is still reported with the picture. In such a packet, usually
one for each group of pictures, more can go unnoticed than in others:

- a reference picture that is missing. Also one lost before the recovery point, if this
  packet would have been the first to name it
- the header of a slice that was changed and can still be read, or, in a picture that is
  coded as two fields, is cut off in its last bits. Where rawshift cannot read a header, FFmpeg
  is as strict as with any other packet

Where files are joined at a recovery point, the pictures stored after it and shown before it
refer to the part that was cut off. They can come out wrong or not at all, as with the `ffmpeg`
command line.

FFmpeg does not notice all damage. In any H.264 packet, a slice that is cut short, or whose
data was changed, can give a wrong frame without an error. `rawshift-libav` lists what FFmpeg
misses in each codec.

## Testing

`crates/rawshift-video/tests/ffmpeg_exact.rs` makes files with the `ffmpeg` command line,
and compares every decoded sample with what the same `ffmpeg` decodes. `h264_conformance.rs`
beside it does so for H.264 streams that do not state their reordering, and for those with a
second view, whose units the test adds. `mise run test:libav` runs both, and fails where FFmpeg
is missing instead of skipping.

`h264_conformance.rs` can also read the public H.264 conformance streams, which are not part of
this repository. Unpack an archive from the
[ITU](https://www.itu.int/wftp3/av-arch/jvt-site/draft_conformance/) into a directory of its own,
with one stream and one `.yuv` file in it, and name the directory above it in
`RAWSHIFT_H264_CONFORMANCE`. Take only streams that FFmpeg decodes: not those of the Extended
profile, with flexible macroblock ordering, or in 4:0:0 or 4:4:4.

## License

Licensed under [MPL-2.0](../../LICENSE).
