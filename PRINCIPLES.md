# Library Design Principles

- Stateless: The library should assume nothing about the state to support portability and parallelization.
- Separation of IO and CPU: Writing good IO-heavy and CPU-heavy code can be tough in different ways so we separate it where possible to simplify benching.
- Reinvent the wheel only when necessary: We should aim to use existing mature libraries for functionality; but often there are libraries that are either: lacking low-level features, non-performant for specific use cases, or insufficiently mature. For image primitives, codecs, containers, and metadata, the mature library is [gamut](https://github.com/visualcommons/gamut) — improve it upstream rather than reimplementing here (see the Upstream-First Policy in AGENTS.md). Accepted exceptions: GIF (`gif`), SVG (`resvg`), PPM (`zune-ppm`). For **video** containers and codecs there is no upstream to improve — gamut's charter excludes video (see "Video is outside gamut's charter" in AGENTS.md) — so this principle applies directly: `mp4-atom` backs MP4 and MOV demuxing, `symphonia` backs Matroska and WebM demuxing, rawshift owns AVI and MXF demuxing because no maintained crate reads either, and the FFmpeg installed on a Linux system and platform hardware decoders back frame decode.

## Safety Boundaries

- `crates/rawshift-core`: `#![forbid(unsafe_code)]`.
- `crates/rawshift-image-*`: Safe Rust is strictly required.
- `crates/rawshift-image/src/data`: Safe Rust is strictly required.
- `crates/rawshift-image/src/metadata`: Safe Rust is strictly required.
- `crates/rawshift-image/src/processing`: Unsafe Rust is acceptable as long as it is constrained to hot paths.
- `crates/rawshift-image/src/transforms`: Unsafe Rust is acceptable as long as it is constrained to hot paths.
- `crates/rawshift-hwdec`: Unsafe platform FFI is permitted — `#![deny(unsafe_op_in_unsafe_fn)]`, every public item is a safe wrapper, every unsafe block documents its invariants.
  - `crates/rawshift-hwdec/src/bitstream`: Safe Rust is strictly required. The parsers are pure functions over bytes; they carry no platform types and must stay testable on every target, so they live outside the backend `cfg` and outside the FFI. The functions that fill a platform's parameter structs from the parsed headers (`build_*` in `hevc.rs`, `h264.rs`, and `av1.rs`) sit next to them, under that backend's `cfg`; they may name its plain data types but make no FFI calls.
- `crates/rawshift-libav`: Unsafe FFmpeg FFI is permitted, and all of it lives here — `#![deny(unsafe_op_in_unsafe_fn)]`, every public item is a safe wrapper, every unsafe block documents its invariants. FFmpeg is opened at run time, never linked, and a major version whose structure layouts are not written down and tested here is refused.
- `crates/rawshift-video-core`: `#![forbid(unsafe_code)]`.
- `crates/rawshift-video-*`: Safe Rust is strictly required.
- `crates/rawshift-video`: Safe Rust is strictly required. All FFI for video decode lives in `rawshift-hwdec` (platform APIs) and `rawshift-libav` (FFmpeg), never here.
- `**/**`: TBD

## Testing Strategy

- Integration tests (`tests/`): Ensure common workflows are functional.
- Unit tests: All major functions should be rigorously tested. Please place them in the same module file when possible.
