# rawshift-libav

Software decode for [rawshift](https://github.com/visualcommons/rawshift) through the
FFmpeg that is already installed on a Linux system.

This crate ships no codec and links to none. It opens `libavcodec` and `libavutil` at
run time. Without them, every entry point fails with `LibavError::Unavailable`, which
says what is missing. [`docs/SUPPORT.md`](../../docs/SUPPORT.md) has the reasons for
this design.

`rawshift-image` uses it for HEIC with its `libav` feature. Applications normally do not
depend on this crate directly.

## What it needs

- 64-bit linux-gnu. On other targets the crate compiles to a stub.
- FFmpeg 7, 8, or 9, that is `libavcodec.so.61`, `.62`, or `.63` with the matching
  `libavutil`. Its structure layouts change between major versions, so any other version
  is refused.
- An FFmpeg built with the codec. Some distributions leave HEVC out of their default
  package. Fedora has it in the `ffmpeg` package of RPM Fusion.

`probe(Codec::Hevc)` reports the version that would be used, or the reason there is none.

## What it does

- `Decoder` takes coded packets and returns planar frames at 8 to 16 bits, monochrome,
  4:2:0, 4:2:2, or 4:4:4. The interface does not depend on the codec. HEVC is the only one
  offered so far.
- The size the stream configuration states is held to the caller's `DecodeLimits` before
  FFmpeg allocates a picture.
- A stream FFmpeg finds an error in fails. It is not concealed, as the `ffmpeg` command
  line does. FFmpeg does not notice a missing slice, whose area stays blank, and may not
  notice a slice that is cut short, whose area after the cut has arbitrary samples.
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
so for each supported version.
