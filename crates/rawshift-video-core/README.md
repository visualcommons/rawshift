# rawshift-video-core

Shared vocabulary for [rawshift](https://github.com/visualcommons/rawshift)'s
video crates — the video counterpart to `rawshift-image-core`.

This crate holds the types every `rawshift-video-*` crate agrees on: errors,
format and codec identity, the track / packet / frame model, container-level
metadata, and the `Demuxer` / `VideoDecoder` contracts.

It also reads as much of H.264 and HEVC streams as several of those crates need: NAL
units, where decoding can start, parameter sets, and the start of slice headers. On top of
that, `NalStream` serves the AVI and MXF demuxers. Those containers store start codes, no
configuration record, and often not when a frame is shown. `NalStream` gives the packets
lengths, builds the record, and finds the order of display.

It exists because the video crates cannot reuse `rawshift-image-core`: the
workspace enforces (in CI) that no `rawshift-image*` crate appears in
`rawshift-video`'s dependency tree, so the two media share only
`rawshift-core`.

`#![forbid(unsafe_code)]`. No I/O, no platform code, no container or codec
dependencies.

## License

Licensed under [MPL-2.0](../../LICENSE).
