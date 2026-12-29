# rawshift-video

Video support for [rawshift](https://github.com/visualcommons/rawshift):
containers, tracks, timelines, metadata, and frame decode through an installed FFmpeg
or a hardware decoder.

The video counterpart to `rawshift-image` — a feature facade over the
container and decoder crates, plus the entry points that tie them together.

```rust,no_run
use rawshift_video::prelude::*;

let mut video = VideoFile::open(std::fs::File::open("clip.mp4")?)?;
println!("{} {:?}", video.container(), video.metadata().container.duration);

for track in video.video_tracks() {
    if let Some(size) = track.dimensions {
        println!("{} {}x{} rotation {}", track.codec, size.width(),
                 size.height(), track.rotation);
    }
}

if let Some(frame) = video.thumbnail()? {
    println!("{}x{}", frame.width(), frame.height());
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

## What works without a decoder

Container parsing, track enumeration, timelines, packet access and metadata
work on **every** target in `docs/SUPPORT.md`, including `wasm32` and `musl`
where nothing can decode. Only frame decode needs a backend;
without one it reports `VideoError::HwDecoderUnavailable`, and
`decode_available()` lets a caller check before committing.

## Support

| Container | Status | Backing |
| --- | --- | --- |
| MP4 / M4V | ✅ | `mp4-atom` boxes, rawshift sample index |
| QuickTime (MOV) | ✅ | the same |
| Matroska / WebM | ✅ without rotation and colour | `symphonia-format-mkv`, which surfaces neither |
| AVI | ✅ OpenDML and unfinished files included | `rawshift-video-avi`, written for rawshift |
| MXF | ✅ one element per frame (OP1a) or per track (OP-Atom) | `rawshift-video-mxf`, written for rawshift |

AVI and MXF store H.264 and HEVC with start codes, without a configuration record, and
often without display times. rawshift reads all of that from the bitstream, so the packets
and tracks look like those of MP4. Another codec that reorders frames, such as MPEG-4, has
a `dts` and no `pts` in AVI. See the READMEs of
[`rawshift-video-avi`](../rawshift-video-avi/README.md) and
[`rawshift-video-mxf`](../rawshift-video-mxf/README.md) for the rest.

| Codec | With `libav` (FFmpeg 7, 8, or 9 installed) | With `hw` | Notes |
| --- | --- | --- | --- |
| HEVC / H.265 | ✅ every frame | every frame, VAAPI only | with `hw`, only keyframes have been run on a device |
| H.264 / AVC | ✅ every frame, unless the [level is too low](../rawshift-video-libav/README.md#delay) | every frame of 8-bit 4:2:0 without field pictures, VAAPI only | the VAAPI path has not been run on a device |
| AV1 | ✅ every frame, where FFmpeg has libdav1d | no | AV1 stills decode through `rawshift-image` |
| VP9 | ✅ every frame | no | |
| ProRes 422 and 4444 | ✅ every frame, with alpha | no | in MOV, AVI, and MXF; Matroska lists it as a data track |
| ProRes RAW | no | no | another codec, listed like any other below |
| Any other | no | no | MP4, MOV, and AVI list the track as `VideoCodecId::Other`, with its code in `VideoTrack::fourcc`; MXF does so without a code; Matroska does so for a codec its backend names, such as VP8, and lists the rest as data tracks, both with the file's `CodecID` in `codec_id` |

**Through FFmpeg**, streams of 8 and 10 bits, 4:2:0 and 4:2:2, decode completely, in
display order. So does ProRes at 10 and 12 bits, 4:2:2 and 4:4:4. The exception is an H.264
stream whose level is too low for its size or reordering, which the standard forbids. It can
lose early frames [without an error](../rawshift-video-libav/README.md#delay). H.264 and HEVC
decode from AVI and MXF as from the other containers, unless the file has no parameter sets,
as with some AVC-Intra cameras. The tests compare every sample with the `ffmpeg` command line, on files
from libx264, libx265, libaom, SVT-AV1, libvpx, and FFmpeg's own ProRes encoders. No
camera file was tested, and no ProRes file from an Apple encoder. FFmpeg goes before the
hardware. [`rawshift-video-libav`](../rawshift-video-libav/README.md) describes seeking
and damaged streams.

**Through hardware**, HEVC and H.264 streams decode in display order, H.264 at 8 bits and
4:2:0. No device has decoded an inter frame of either codec, or any H.264 frame, through
this path yet, so a wrong picture without an error is possible there. That is why FFmpeg
goes first. What the hardware path does not take, such as H.264 field pictures, reports
`VideoError::HwDecoderUnavailable`. A frame whose reference is known to be missing fails, and
decoding goes on from the next keyframe. An H.264 or HEVC stream that lost pictures does
not always show it, and frames can then be wrong, or come out in the wrong order,
[without an error](../rawshift-hwdec/README.md#vaapi-backend-linux-gnu).

**No software decoder ships with rawshift**, deliberately. `docs/SUPPORT.md` rules out
H.264 and HEVC: both are patent-encumbered independently of any
implementation's own license. FFmpeg is opened at run time where the user has it, and is
neither linked nor bundled.

**Limits.** `VideoFile::with_decode_limits` refuses pictures past a size or a memory
budget, also where a stream changes its size.

## Feature Flags

- **Bundles** — `video` (every container and codec), `full` (adds `hw` and `libav`).
- **Containers** — `mp4`, `mkv`, `avi`, `mxf`.
- **Codecs** — `h264`, `hevc`, `av1`, `vp9`, `prores`. The last three decode only with `libav`.
- **Decode** — `h264-decode`, `hevc-decode`, `av1-decode`, `vp9-decode`,
  `prores-decode`. rawshift encodes nothing.
- **Backends** — `libav` (the FFmpeg installed on a 64-bit linux-gnu system; a stub
  elsewhere), `hw` (portable), `hw-vaapi` / `hw-videotoolbox` /
  `hw-mediacodec` (pinned; these fail to compile off-target by design).
- **Device aliases** — `xavc-hs` (HEVC in MP4), `xavc-s` (H.264 in MP4).

A container feature without a codec feature is a valid metadata-and-timeline
build — the same shape as `heic` without `hw` or `libav` on the image side.

## License

Licensed under [MPL-2.0](../../LICENSE).
