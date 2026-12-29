# rawshift-libav

Software decode for [rawshift](https://github.com/visualcommons/rawshift) through the
FFmpeg that is already installed on a Linux system.

This crate ships no codec and links to none. It opens `libavcodec` and `libavutil` at
run time. Without them, every entry point fails with `LibavError::Unavailable`, which
says what is missing. [`docs/SUPPORT.md`](../../docs/SUPPORT.md) has the reasons for
this design.

`rawshift-image` uses it for HEIC and `rawshift-video` for video, both with their `libav`
feature. Applications normally do not depend on this crate directly.

## What it needs

- 64-bit linux-gnu. On other targets the crate compiles to a stub.
- FFmpeg 7, 8, or 9, that is `libavcodec.so.61`, `.62`, or `.63` with the matching
  `libavutil`. Its structure layouts change between major versions, so any other version
  is refused.
- An FFmpeg built with the codec: its own decoders for HEVC, H.264, VP9, and ProRes, and libdav1d
  for AV1. Some distributions leave HEVC out of their default package. Fedora has it in
  the `ffmpeg` package of RPM Fusion.

`probe(Codec::Hevc)` reports the version that would be used, or the reason there is none.

## What it does

- `Decoder` takes coded packets of HEVC, H.264, AV1, VP9, or ProRes and returns planar frames
  at 8 to 16 bits, monochrome, 4:2:0, 4:2:2, or 4:4:4, in display order. For ProRes with
  alpha, `Frame::alpha` has its samples.
- Every size a stream states is held to the caller's `DecodeLimits` before FFmpeg
  allocates a picture, also when it changes. For HEVC, FFmpeg allocates tables of about a
  quarter of a byte per pixel first. For AV1, only the number of pixels is checked
  before, and the width and height after decoding, where the stream configuration does not
  state them. For ProRes, the crate reads the size from the header of each frame, because
  FFmpeg does not ask about a new one before version 9. After a refusal, the decoder needs a reset.
- A stream FFmpeg finds an error in fails. It is not concealed, as the `ffmpeg` command
  line does. In HEVC, FFmpeg does not notice a missing slice, whose area stays blank, and
  may not notice a slice that is cut short, whose area after the cut has arbitrary
  samples. In VP9 it notices little of the damage. In ProRes it notices a frame that is cut
  short. It does not notice one that is cut between its two fields, nor a slice that lacks
  its alpha, so this crate checks for both and refuses the frame. Changed samples can pass.
- An H.264 stream that does not state how far it reorders its pictures is held back as far as
  its level allows, up to 15 frames, because FFmpeg would otherwise drop the frames that come
  late. It still drops them, without an error, where the level is too low for the stream's size
  or reordering, which the standard forbids. A caller that knows that the stream reorders
  nothing can turn the delay off (`Decoder::output_in_decoding_order`).
- After an H.264 recovery point, a caller that has read the slice headers can let packets
  through that name pictures from before it (`Decoder::allow_unknown_pictures`). FFmpeg then
  does not report every damaged slice header, so the caller has to refuse those itself.
- In H.264, with and without that, FFmpeg may not notice a slice that is cut short, or one
  whose data was changed. The frame is then wrong, without an error.
- Each decoder runs on the calling thread and changes no state of the process, the log
  level of FFmpeg included.

## Safety

All FFmpeg FFI of rawshift is in this crate (`#![deny(unsafe_op_in_unsafe_fn)]`, safe
public items, a documented reason on every unsafe block). The wrapper cannot rule out
memory errors inside FFmpeg's decoders, so keep FFmpeg up to date on a machine that
decodes untrusted files.

## Testing

`tests/ffmpeg_exact.rs` generates streams with the `ffmpeg` command line and libx265, and
compares every sample with what `ffmpeg` decodes. It skips where they are not installed.
`mise run test:libav` sets `RAWSHIFT_REQUIRE_LIBAV`, which makes it fail instead. CI does
so for each supported version. The tests of the other codecs are in
`crates/rawshift-video/tests/ffmpeg_exact.rs` and `h264_conformance.rs`.
