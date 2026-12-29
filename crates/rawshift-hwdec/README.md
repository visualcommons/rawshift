# rawshift-hwdec

Hardware still-frame codestream decode for [rawshift](https://github.com/visualcommons/rawshift):
HEVC (HEIC) and AV1 (AVIF) intra pictures through the platform decode APIs
fixed permanently in [`docs/SUPPORT.md`](../../docs/SUPPORT.md) —
VideoToolbox (macOS/iOS), VAAPI (linux-gnu, dlopen'd at runtime), and NDK
MediaCodec (Android).

This is the **only** crate in the workspace where platform FFI may live
(`#![deny(unsafe_op_in_unsafe_fn)]`, safe public items, documented invariants
on every unsafe block). The FFmpeg FFI is apart from it, in
[`rawshift-libav`](../rawshift-libav). The **VideoToolbox and VAAPI backends are
implemented**; MediaCodec lands as a separate issue. On builds/targets with no
backend the crate compiles a no-backend stub: `decoder()` returns `None`,
`backend()` returns `None`, and `available_codecs()` is empty; HEIC decode then
surfaces `HwDecoderUnavailable` unless `rawshift-libav` takes it, while AVIF
decodes in software.

A `StillDecodeRequest` carries the caller's `gamut_core::DecodeLimits`, and a
backend refuses a picture over them with `HwDecodeError::LimitExceeded` before
allocating a surface. A backend that cannot take a stream at all answers
`HwDecodeError::Unavailable`, which tells a caller with a software decoder to
use it.

## VideoToolbox backend (macOS / iOS)

VideoToolbox, CoreMedia and CoreVideo are always-present system frameworks, so
there is nothing to dlopen and no device to find: availability is answered by
`VTIsHardwareDecodeSupported` per codec, cached once per process.

Still-picture scope:

| Codec | Profiles | Output |
| --- | --- | --- |
| HEVC (HEIC) | Main, Main 10 — `hvcC` parameter sets, length-prefixed payload passed through unchanged (no Annex-B conversion) | NV12 (8-bit), P010 (10-bit) |
| AV1 (AVIF) | Profile 0 (Main) — `av1C` config atom, raw OBU temporal unit; **runtime-probed**, since AV1 hardware decode arrived with M3 / A17 Pro | NV12 (8-bit), P010 (10-bit) |

On Apple silicon older than M3 and on Intel, `available_codecs()` honestly
omits `Av1` while HEVC keeps working.

Two behaviours are worth knowing about:

- **Hardware first, not hardware only.** Sessions are first created on macOS
  with `RequireHardwareAcceleratedVideoDecoder`. Apple's hardware HEVC block
  refuses pictures below roughly 64x64, and HEIF thumbnails are routinely
  32x32, so a failed create is retried once without the requirement, and
  VideoToolbox may then decode in software. The retry follows any failure, busy
  hardware included, and the caller is not told which decoder ran.
  Availability is still gated on the hardware probe, so the retry never adds a
  codec.
- **An explicit destination pixel format is requested.** Left to itself, a
  10-bit decode natively emits `'p420'`, which appears in no public CoreVideo
  header and whose plane contents do not match the documented `x420` samples
  for the same bitstream. All four documented 4:2:0 surfaces are offered
  instead, so the decoder stays on interpretable layouts while still choosing
  the one that matches the stream — which is what preserves the video/full
  range distinction.

### Why generated bindings here and a hand-written `sys.rs` for VAAPI

This backend uses the [`objc2`](https://github.com/madsmtm/objc2) framework
crates (`objc2-video-toolbox`, `-core-media`, `-core-video`,
`-core-foundation`). The VAAPI backend hand-writes its FFI, and the difference
is deliberate: libva must be **dlopen'd** so a machine without it degrades to
"no decoder" rather than failing to start, which rules out ordinary generated
bindings. The Apple frameworks are guaranteed present and link normally, so
the maintained bindings win — `CFRetained<T>` gives Create/Get-rule reference
counting as RAII instead of hand-paired `CFRetain`/`CFRelease`, and the
`#[link(kind = "framework")]` attributes live upstream. They are taken with
`default-features = false` and only the per-header features used, so no
Objective-C runtime, Metal, OpenGL or CoreAudio is compiled in; the only
transitive addition is `bitflags`.

## VAAPI backend (linux-gnu)

libva is **dlopen'd at runtime** (`libva.so.2` + `libva-drm.so.2` via
`libloading`) — nothing links against it, so a machine without libva, a
`/dev/dri/renderD*` node, or driver support simply reports "no decoder"
instead of failing to start (headless/CI safe). The probe answers from the
driver's real `vaQueryConfigProfiles`/`vaQueryConfigEntrypoints` lists.

Still-picture scope:

| Codec | Profiles | Output |
| --- | --- | --- |
| HEVC (HEIC) | Main, Main 10 — IRAP intra, 4:2:0, tiles/WPP and scaling lists OK; range/SCC extensions are `Unavailable`, and so is monochrome, which neither profile has and an AMD GPU decoded wrongly | NV12 (8-bit), P010 (10-bit) |
| HEVC (HEIC) | Main 4:2:2 10, where the driver has it — as above, with range extensions; 8-bit 4:2:2 is `Unavailable`. **Not yet run on a device** | P210 (10-bit), split from the driver's packed Y210 |
| AV1 (AVIF) | Profile 0 (Main) — one intra frame, any tiling, film grain OK; profiles 1/2 and large-scale tile are `Unavailable` | NV12 (8-bit), P010 (10-bit) |

Sequence scope, through `video_decoder()`. Frames come out in output order:

| Codec | Streams | Output |
| --- | --- | --- |
| HEVC | I, P, and B pictures, in the profiles above. Run on one AMD GPU, 4:2:0 only | as above |
| H.264 | I, P, and B frames of Baseline, Main, and High at 8-bit 4:2:0, all scaling lists, with or without field macroblocks. Field pictures, slice groups, slices of one picture with different picture parameter sets, arbitrary slice order, switching slices, data partitioning, lossless, and frames that list one that a gap in `frame_num` stands for are `Unavailable`, although a stream may do the last. Run on one AMD GPU | NV12 |

The picture buffer is safe Rust in `src/bitstream/dpb.rs`, without platform types. Its
reference lists, order counts, and output order were compared with FFmpeg's on the public
conformance streams and on streams from x264 and x265. One AMD GPU has decoded inter frames
with them, all exact. [`tests/vaapi_video_device.rs`](tests/vaapi_video_device.rs) names the command
that compares every sample with FFmpeg on a machine that has one.

Decoding starts at a random access point: an IRAP picture in HEVC, and in H.264 an IDR
picture or a recovery point with a count of 0 and an exact match. After a seek, frames that
need pictures from before that point are dropped. Anywhere else, a frame whose reference is
known to be missing fails with `Decode`. If later frames can need the one that failed,
packets are dropped up to the next random access point.

**A lost picture is not always noticed in H.264 and HEVC.** Frames then decode with the
wrong references, and can come out in the wrong order, without an error, up to the next
random access point that is intact:

- In H.264, `frame_num` has as few as 4 bits. After a lost IDR picture, or where two streams
  were joined, the next number can happen to be the one that was due.
- An H.264 stream can allow gaps in `frame_num`. A lost picture is then one more gap, and the
  lists of B slices leave it out, as H.264 says.
- HEVC codes only the low bits of the order count, as few as 4. After a lost IDR picture, the
  count made from them can fit, and older pictures then pass for the references.

Order counts can then go back behind frames that were already output. A check for that would
find only some of these cases, and none is made.

**Some legal H.264 streams are refused.** Where a stream allows gaps, a P frame may list the
frame that stands for one, as long as it does not predict from it. The headers do not say
whether it does, or whether the frame was lost, so the frame is `Unavailable`, and with it
all up to the next random access point if others can need it. The conformance streams `MR3`,
`MR4`, and `MR5_TANDBERG` stop early for that reason. FFmpeg decodes them.

### GPU vendors — including NVIDIA

VAAPI covers **Intel** (media-driver / i965) and **AMD** (Mesa radeonsi)
natively. **NVIDIA GPUs are supported through the maintained
[`nvidia-vaapi-driver`](https://github.com/elFarto/nvidia-vaapi-driver)
translation layer over NVDEC** — install it (and set
`NVD_BACKEND`/`LIBVA_DRIVER_NAME` per its README if needed) and this backend
picks it up through the same dlopen path with no rawshift changes. This is
why rawshift has no separate NVDEC backend; see the permanent matrix and
justification in [`docs/SUPPORT.md`](../../docs/SUPPORT.md).

## Feature flags (verified)

| Feature | Meaning |
| --- | --- |
| `hw` | Portable: select the native backend for the compile target (VideoToolbox on macOS/iOS, VAAPI on linux-gnu; build-script warning + stub on targets with no hardware decode API). |
| `videotoolbox` | Pin VideoToolbox; `compile_error!` on non-Apple targets. |
| `vaapi` | Pin VAAPI; `compile_error!` off linux-gnu. |
| `mediacodec` | Pin MediaCodec; `compile_error!` off Android. |

## Testing

The device tests (`tests/videotoolbox_device.rs`, `tests/vaapi_device.rs`) run
real decodes and skip gracefully when the machine has no decoder for the
codec, so CI stays green without ever exercising hardware. That means CI does
**not** cover decode correctness: run `mise run test:hw` locally, which is the
documented pre-release gate (see "Pre-release hardware verification" in
`DEVELOPMENT.md`).

Of the H.264 path, only an AMD GPU has run it. This command compares it with FFmpeg's software
decoder, sample by sample, and fails where it cannot. It needs a GPU that decodes H.264
and an `ffmpeg` with libx264:

```sh
RAWSHIFT_REQUIRE_VAAPI_H264=1 cargo test -p rawshift-hwdec --features hw \
    --test vaapi_video_device -- --nocapture h264
```

`RAWSHIFT_CAMERA_FILES` names a directory of camera files for two more tests, which
`mise run test:hw` runs. They compare every sample with FFmpeg's software decoder: of each
coded picture of a `.heic`, `.heif`, or `.hif` file, and of each frame of an `.mp4`, `.mov`,
or `.m4v` file. The second needs FFmpeg 7.1 or later. Without the variable, both skip.

```sh
RAWSHIFT_CAMERA_FILES=/path/to/files mise run test:hw
```
