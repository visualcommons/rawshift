# rawshift-video

Video support for [rawshift](https://github.com/visualcommons/rawshift):
containers, tracks, timelines, metadata, and hardware-backed frame decode.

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

## What works without a hardware decoder

Container parsing, track enumeration, timelines, packet access and metadata
work on **every** target in `docs/SUPPORT.md`, including `wasm32` and `musl`
where no hardware decode API can exist. Only frame decode needs a backend;
without one it reports `VideoError::HwDecoderUnavailable`, and
`hw_decode_available()` lets a caller check before committing.

## Support

| Container | Status | Backing |
| --- | --- | --- |
| MP4 / M4V | ✅ | `mp4-atom` boxes, rawshift sample index |
| QuickTime (MOV) | ✅ | the same |
| Matroska / WebM | ✅ without rotation and colour | `symphonia-format-mkv`, which surfaces neither |
| AVI | ✅ OpenDML and unfinished files included | `rawshift-video-avi`, written for rawshift |
| MXF | ✅ one element per frame (OP1a) or per track (OP-Atom) | `rawshift-video-mxf`, written for rawshift |

AVI has no display times, so a packet of a codec that reorders frames has a `dts`
and no `pts` there. H.264 comes out of AVI and MXF, and HEVC out of AVI, with start
codes and without a configuration record, as they are stored. HEVC in MXF is listed
as `VideoCodecId::Other`. See the READMEs of
[`rawshift-video-avi`](../rawshift-video-avi/README.md) and
[`rawshift-video-mxf`](../rawshift-video-mxf/README.md) for the rest.

| Codec | Decode | Notes |
| --- | --- | --- |
| HEVC / H.265 | ✅ random access points | via `rawshift-hwdec`; see below |
| H.264 / AVC | seam ready, no backend path yet | the API is final; the VAAPI picture-parameter path is a follow-up |
| ProRes | named, not implemented | MP4, MOV, AVI, and MXF list the track; Matroska lists it as a data track |
| AV1, VP9 | named, not implemented | AV1 stills decode through `rawshift-image` |
| Any other | not implemented | MP4, MOV, and AVI list the track as `VideoCodecId::Other`, with its code in `VideoTrack::fourcc`; MXF does so without a code; Matroska does so without a code for a codec its backend names, such as VP8, and lists the rest as data tracks |

**Decode scope.** Every HEVC random access point decodes, which covers keyframe
extraction, poster frames, thumbnails and scrubbing, and decodes an All-Intra
HEVC recording completely. Sony XAVC S-I is H.264, so it does not decode yet. A
frame between keyframes reports `VideoError::HwDecoderUnavailable`, and the
decoder stays usable for the next keyframe. Inter-frame decoding
is a purely internal change behind the same public API — it adds a decoded
picture buffer and reference handling — so it needs no second breaking
release.

**No software decode**, deliberately. `docs/SUPPORT.md` rules out shipping
software H.264 or HEVC: both are patent-encumbered independently of any
implementation's own license. Hardware decoders carry the device OEM's
licence.

## Feature Flags

- **Bundles** — `video` (every container and codec), `full` (adds `hw`).
- **Containers** — `mp4`, `mkv`, `avi`, `mxf`.
- **Codecs** — `h264`, `hevc`.
- **Directions** — `h264-decode`, `hevc-decode`. Encode is a finished trait
  seam with no implementations, so no `-encode` flag gates anything yet.
- **Backends** — `hw` (portable), `hw-vaapi` / `hw-videotoolbox` /
  `hw-mediacodec` (pinned; these fail to compile off-target by design).
- **Device aliases** — `xavc-hs` (HEVC in MP4), `xavc-s` (H.264 in MP4).

A container feature without a codec feature is a valid metadata-and-timeline
build — the same shape as `heic`/`avif` without `hw` on the image side.

## License

Licensed under [MPL-2.0](../../LICENSE).
