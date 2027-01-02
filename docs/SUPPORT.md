# Support Matrix (Permanent)

This document fixes rawshift's supported compilation targets and hardware
decode APIs. It was decided once, at v1, and is **not** expected to change:
do not add or remove targets or APIs. Every exclusion carries its
justification.

## MSRV

The minimum supported Rust version tracks the minimum required by upstream
dependencies (currently **1.92.0**, set by [gamut]) and stays as low as the
upstream dependencies require — it is never raised independently.

[gamut]: https://github.com/visualcommons/gamut

## Compilation targets

| Target | Tier | Hardware decode | Notes |
| --- | --- | --- | --- |
| `x86_64-unknown-linux-gnu` | 1 (CI build + test) | VAAPI (runtime dlopen) | primary development target; HEIC and video also decode through the system's FFmpeg with `libav` |
| `aarch64-unknown-linux-gnu` | 1 (CI build + test) | VAAPI (runtime dlopen) | `libav` as above, but CI runs it on `x86_64` only |
| `aarch64-apple-darwin` | 1 (CI build + test) | VideoToolbox | |
| `aarch64-apple-ios` | 1 (CI build) | VideoToolbox | device tests are manual |
| `aarch64-linux-android` | 1 (CI build) | MediaCodec | minimum API level fixed when the backend lands |
| `x86_64-pc-windows-msvc` | 1 (CI build + test) | none (justified below) | AVIF decodes in software; HEIC pixel decode unavailable |
| `x86_64-unknown-linux-musl` | 2 (CI build) | none | static deploys; no dlopen |
| `wasm32-unknown-unknown` | 2 (CI build) | none | in-memory API only; no hardware decode, threads, or file IO |

Anything not listed is unsupported: it may work, but carries no commitment.
The list is intentionally minimal.

## Hardware decode APIs

rawshift decodes codestreams through platform hardware decoders in the
`rawshift-hwdec` crate, on two seams: **still frames** (HEVC for HEIC, AV1 for
AVIF) and **coded video sequences** (HEVC and H.264, for `rawshift-video`).
The API set is fixed:

| API | Status | Platforms | HEVC | AV1 | H.264 | Linking |
| --- | --- | --- | --- | --- | --- | --- |
| VideoToolbox | ✅ in | macOS 11+, iOS 14+ | ✅ | ✅ runtime-probed (M3+ / A17 Pro+ hardware) | still: n/a · sequence: pending | system framework |
| VAAPI (libva) | ✅ in | Linux (gnu) | ✅ Main / Main10, and Main 4:2:2 10 where the driver has it (**not yet run on a device**) | ✅ AV1 Main (driver-dependent) | still: n/a · sequence: ✅ Baseline, Main, and High at 8-bit 4:2:0 (driver-dependent; run on [one AMD GPU](#what-v020-was-tested-on)) | dlopen at runtime — absence degrades to "no decoder", never a link failure |
| MediaCodec (NDK) | ✅ in | Android | ✅ | ✅ (device codec; mandated on newer API levels) | still: n/a · sequence: pending | NDK |

**Seam scope.** H.264 exists only on the sequence seam: `decoder(HwCodec::H264)`
returns `None` and `available_codecs()` never lists it, because no rawshift
still-image format uses H.264 and shipping an untested path would be dishonest.
Conversely AV1 exists only on the still seam today; hardware decode of AV1 video
sequences is a post-v1 follow-up over the same backend.

Only VAAPI implements the sequence seam so far. It decodes I, P, and B pictures of HEVC
and H.264. **Only [one AMD GPU](#what-v020-was-tested-on) has run that**, and none of Intel or
NVIDIA. `rawshift-video` therefore takes FFmpeg first where it is available. In
H.264, frames decode with or without field macroblocks (MBAFF). Field pictures, slice
groups, slices of one picture with different picture parameter sets, arbitrary slice order,
switching slices, data partitioning, lossless, more than 8 bits, chroma formats other than
4:2:0, and frames that list one that a gap in `frame_num` stands for are `Unavailable`. The
last are legal if they do not predict from it, which the headers do not say. A frame whose
reference is known to be missing fails, but H.264 and HEVC do not always show that a
picture was lost, and frames can then come out wrong, or in the wrong order, without an error. The
[README of `rawshift-hwdec`](../crates/rawshift-hwdec/README.md#vaapi-backend-linux-gnu)
says when. Decoding starts at an IRAP picture in HEVC. In H.264 it starts at an IDR
picture, or at a recovery point that promises exact pictures from there on. On VideoToolbox and MediaCodec builds, `video_decoder()` returns
`Unavailable` for both codecs, and `available_video_codecs()` is empty.

VAAPI covers Intel and AMD natively, **and NVIDIA via the maintained
[`nvidia-vaapi-driver`](https://github.com/elFarto/nvidia-vaapi-driver)
translation layer over NVDEC**.

### Excluded APIs, with justification

- **Windows Media Foundation** — deliberate scope decision: HEVC decode
  depends on the paid "HEVC Video Extensions" store codec pack, and the
  COM/MFT integration surface is disproportionate for a single target.
  Windows decodes AVIF through gamut's pure-Rust AV1 decoder.
- **NVDEC (NVIDIA Video Codec SDK)** — (1) on Linux, NVDEC is already
  reachable through our VAAPI entry point via `nvidia-vaapi-driver`, so a
  native backend duplicates coverage; (2) on Windows the SDK would be the
  only path (MF is excluded) and its proprietary EULA sits poorly with
  MPL-2.0 redistribution, while adding CUDA/driver FFI for one vendor;
  (3) still-image decode is single-frame — vendor-specific throughput gains
  do not materialize. Net new coverage would be NVIDIA-on-Windows only,
  where AVIF decodes in software.
- **D3D12 / Vulkan Video** — pre-1.0 API churn (Vulkan Video), the largest
  implementation surface of all options, and no coverage gain over the three
  chosen APIs on any tier-1 target.
- **FFmpeg / libav, linked or bundled** — excluded as a linked, bundled, or
  build-time dependency, including as an optional feature. Opening a copy
  already installed on the system at run time has neither of the first two costs
  below, and is [supported](#ffmpeg-installed-on-the-system). (1) **License:**
  FFmpeg is LGPL-2.1+ (GPL once `x264`/`x265`
  are enabled). rawshift is MPL-2.0, and static linking an LGPL library into an
  iOS application binary leaves the end user no relinking path — the same
  redistribution concern that excluded NVDEC above. (2) **Portability:** it
  needs autotools plus `nasm`/`yasm` at build time, which cannot be satisfied on
  `wasm32-unknown-unknown` at all and would require cross C toolchains in the
  `aarch64-apple-ios` and `aarch64-linux-android` build lanes, breaking the
  "builds anywhere `cargo` does" property the target list above depends on.
  (3) **Coverage:** the codecs rawshift's device list actually produces
  (H.264, HEVC, ProRes) are served by platform hardware decoders that the OS
  already licenses. Demuxing is served by `mp4-atom` (MIT) and `symphonia`
  (MPL-2.0), which are pure Rust. A `ffmpeg-sidecar`-style subprocess is
  likewise out of scope: it moves the license and distribution problem onto the
  consuming application rather than solving it.

### Software decode

- **HEVC: never shipped.** No acceptable pure-Rust implementation exists, and the
  patent posture rules out shipping one. This covers video sequences as well as
  still frames. For both, rawshift can use the decoder of an
  [FFmpeg installed on the system](#ffmpeg-installed-on-the-system).
- **H.264: never shipped**, for the same reason, and with the same way out for video.
  H.264 is patent-encumbered
  independently of any implementation's own license, and the Cisco OpenH264
  royalty grant covers Cisco's *prebuilt binary*, not a from-source build and
  not a clean-slate reimplementation. The pure-Rust `rusty_h264` and `rust_h265`
  crates were evaluated in August 2026 and rejected on this ground and on
  maturity (both are months old and pre-1.0).
- **ProRes: none of our own.** The bitstream is publicly specified (SMPTE RDD 36)
  and intra-only, so a safe-Rust decoder is possible, but it would be one more codec
  to maintain. rawshift uses the decoder of an
  [FFmpeg installed on the system](#ffmpeg-installed-on-the-system) instead. This was
  decided in [#73](https://github.com/visualcommons/rawshift/issues/73).
- **AV1: on every target.** gamut's pure-Rust AV1 still decoder decodes each
  AVIF item that no hardware decoder takes: 8, 10 and 12 bits, 4:2:0 and
  4:4:4, with no system AV1 library. A hardware decoder, where compiled in and
  usable, is offered the item first. The software decoder refuses a stream that
  uses intra block copy or film grain, so such a file needs a hardware decoder.

### FFmpeg installed on the system

The `libav` feature decodes HEIC and video with the FFmpeg that the user or the
distribution has installed. `rawshift-libav` opens `libavcodec` and `libavutil` at
run time. The feature is off by default and part of `full`.

This was decided in [#148](https://github.com/visualcommons/rawshift/issues/148) for
HEIC and in [#159](https://github.com/visualcommons/rawshift/issues/159) for video,
for these reasons:

- **Need.** Without it, a HEIC does not decode on a machine without a GPU, nor
  where the GPU does not take the stream. Many GPUs do not take 4:2:2, which the
  `.HIF` files of Sony cameras use. For video, the hardware path decoded HEVC
  keyframes only at the time. It decodes complete streams now, but only one GPU has
  run that.
- **License and patents.** rawshift neither links nor distributes FFmpeg or any
  HEVC or H.264 decoder. Whoever installs FFmpeg chooses the build and its terms.
- **Portability.** Nothing is needed at build time. A machine without FFmpeg gets
  an error that says so, as with libva.

What it covers:

| | |
| --- | --- |
| Targets | 64-bit linux-gnu. On others the feature compiles and reports that no decoder is available |
| FFmpeg versions | 7, 8, and 9 (`libavcodec` 61, 62, and 63). The layout of FFmpeg's structures changes between major versions, so any other is refused. With several installed, the newest that has the codec is used |
| Codecs | HEVC, for HEIC. HEVC, H.264, AV1, VP9, and ProRes, for video. AV1 needs an FFmpeg built with libdav1d |
| HEIC | 8 to 16 bits, monochrome, 4:2:0, 4:2:2, and 4:4:4, as far as the installed FFmpeg decodes them. An image with two different sequence parameter sets is refused |
| Video | ProRes: see below. Other codecs: 8 and 10 bits, 4:2:0 and 4:2:2. HEVC and H.264 from every container. In AVI and MXF, the file has to have parameter sets, which some AVC-Intra cameras leave out. An H.264 stream that does not state how far it reorders its pictures comes out later, by as many frames as its level has room for, up to 15. Where that level is too low for its size or reordering, which the standard forbids, early frames can be missing without an error. Of an H.264 stream with more views (MVC) or layers (SVC), only the base view or layer decodes |

- **ProRes.** The six profiles, from 422 Proxy to 4444 XQ, progressive and interlaced,
  in MOV, AVI, and MXF. 422 comes out at 10 bits and 4444 at 12, with its alpha where it
  has any, as from the `ffmpeg` command line. The `FramePixelFormat` layouts with alpha
  have four planes. An interlaced frame comes out whole, with the lines of both fields.
  The colour is the one that the frame header states, because the samples were coded with
  it, and that of the container where the header states none. The range is always limited.
  Every frame stands on its own, so a seek lands on the frame asked for, and a damaged
  frame costs only itself. ProRes RAW (`aprn` and `aprh`) is a different codec: the track
  is listed as `VideoCodecId::Other`, and opening a decoder for it fails with
  `VideoError::UnsupportedCodec`.
- **Order for video.** FFmpeg goes first for every stream, because it decodes every
  frame, except for early ones of an H.264 stream whose level is too low, as above, and
  because the hardware path has run on one AMD GPU only. The
  hardware is offered a track only where FFmpeg cannot open it.
- **Order for HEIC.** With `hw` too, the GPU is offered 8- and 10-bit 4:2:0 pictures
  first, and FFmpeg gets those that the GPU does not take or fails on. Every other kind
  goes to FFmpeg first, because no GPU has decoded one correctly for rawshift. That
  includes monochrome gain maps, alpha, and depth, which VAAPI has no profile for.
- **Damaged files.** A picture FFmpeg finds an error in is refused. The `ffmpeg`
  command line conceals errors instead. A HEIC that ends before its picture data
  does is always refused. In HEVC, two kinds of damage inside a complete file can go
  unnoticed by FFmpeg. A picture with a whole slice missing decodes with that
  area blank. One with a slice cut short can decode with wrong pixels after the
  cut, unless the encoder wrote entry points for the rows of blocks (wavefront
  parallel processing). In a video, decoding goes on from the next random access
  point after an error, and the pictures between are lost. In VP9, FFmpeg notices
  little of the damage. In H.264, a slice that is cut short, or whose data was changed, can
  give a wrong frame without an error. There is one exception to the refusal: an H.264 packet
  that tells the decoder to forget a picture from before the last recovery point decodes with
  FFmpeg's concealment, because a healthy stream can do that too. The damage that FFmpeg finds
  in a slice is still an error there, but a missing reference picture can go unnoticed. The
  [README of `rawshift-video-libav`](../crates/rawshift-video-libav/README.md#damaged-streams)
  has the details.
- **Untrusted files.** The size is held to `DecodeLimits` before FFmpeg allocates the
  picture, also where a video changes its size. There are two exceptions. For HEVC,
  FFmpeg allocates tables of about a quarter of a byte per pixel first. For AV1, only
  the number of pixels is checked before, and the width and height after decoding,
  where the configuration record does not state them. For ProRes, rawshift reads the size
  from each frame header itself. A decoder can hold about 16
  pictures at once, and the limits are for one. All that does not rule out a memory
  error inside FFmpeg, whose decoders are written in C and assembly, so keep it up to
  date.
- **Distributions.** Some leave HEVC out of their FFmpeg package. On Fedora, the
  `ffmpeg` package of RPM Fusion has it.

### Behavior without a hardware decoder

Container parsing, metadata, and auxiliary-image enumeration always work on
every target, and AVIF pixels decode in software, except streams that use intra
block copy or film grain, which fail with `RawError::Unsupported`. HEIC pixels
decode through the system's FFmpeg with `libav`. Where neither it nor a GPU takes
the image, decode fails with the matchable `RawError::HwDecoderUnavailable`, whose
reason says what each of them lacks. `heic_decode_available()` reports whether
either is there, and `heic_hw_decode_available()` / `avif_hw_decode_available()`
report hardware alone.

For video, container parsing, track enumeration, timeline, and metadata always
work on every target, including `wasm32` and `musl` where nothing can decode. Only
frame decode requires FFmpeg or a hardware decoder. Their absence surfaces as the
matchable `VideoError::HwDecoderUnavailable`, whose reason says what each of them
lacks. `rawshift_video::decode_available()` reports whether either is there, and
`hw_decode_available()` reports hardware alone.

Fragmented MP4 and QuickTime files, where each `moof` atom indexes a part of the
media, demux like any other. That includes a DASH or CMAF stream joined with its
initialization segment into one file. A media segment on its own does not open,
because the `moov` that describes its tracks is in another file.

MP4 and QuickTime files that hold Apple's `com.apple.quicktime.creationdate` give the local
time of recording and its UTC offset in `VideoMetadata::common.datetime`. The tests use
files built in memory and written by `ffmpeg`. One MOV file from an iPhone 15 Plus was checked
by hand, the one under [Live Photos](#live-photos).

MP4, QuickTime, Matroska, and WebM files can state a clean aperture, the part of the picture that
is meant to be shown. `VideoTrack::clean_aperture` reports it. rawshift does not crop, so a decoded
frame can be larger than the one that other players and the `ffmpeg` command line show. For an exact
crop at an odd position, convert to RGB or upsample the chroma first. The rectangle was compared with
that of `ffprobe` on a ProRes file from FFmpeg's test suite and on files written by `ffmpeg`, and for
Matroska and WebM also by `mkvmerge` and `mkvpropedit`. No file from an iPhone or a Mac was tested.
The other containers report none.

MP4, QuickTime, Matroska, and WebM files can state how a video track is turned for display, and its
colour. `VideoTrack::rotation` and `VideoTrack::color` report them. rawshift does not turn decoded
frames. In Matroska and WebM, only a quarter turn of a flat picture counts: one that is also
mirrored, a spherical one, and any other angle report no rotation. Mastering display and light level
metadata is not read. For Matroska and WebM, both were compared with `ffprobe` on files written by
`ffmpeg`, and no file from another writer was tested.

MP4 and QuickTime files list a video track even where rawshift has no decoder for
its codec. `VideoTrack::fourcc` holds the four-character code of its sample entry,
such as `mp4v` or `s263`, and opening a decoder for the track fails with
`VideoError::UnsupportedCodec`, which names that code. The size of such a track is the
one its track header states, which is the size it is shown at.

Matroska and WebM files do so only for a codec that `symphonia-format-mkv` names,
such as VP8, and without a four-character code. A video track of any other codec,
such as ProRes, is listed as a data track, and opening a decoder for it fails with
`VideoError::NoSuchTrack`. `Track::codec_id()` gives the `CodecID` of the file for both.

AVI files list every video track with the code of its format, like MP4. OpenDML files
over 2 GB read to their end, and a recording that was cut short reads up to its last
whole chunk. AVI has no display times. H.264 and HEVC get theirs from the bitstream. A
packet of another codec that can reorder frames, such as MPEG-4, has a decode time and no
presentation time.

MXF files with one element per frame, such as the OP1a files of cameras, and with one
element per track, such as the OP-Atom files of Avid systems, read on every target. A
video track has no four-character code there, except for ProRes, whose label names the
profile. Not read are encrypted essence, edits in
the material package, files with bytes before their first partition, and files that
store several tracks of one essence container in one piece each.

AVI and MXF normally store H.264 and HEVC with start codes and without a configuration
record. rawshift converts the packets to those of MP4, with a length before each NAL unit,
and builds the record from the parameter sets of the first frames. The bitstream also tells
which frames are keyframes and, where the file does not, in what order they are shown. The
times start at 0. Those the `ffmpeg` command line reports for AVI are later by the number of
frames that its decoder holds back, and in some files by a number that changes. An AVI chunk
with two access units is not supported. Neither are chunks or MXF frames that hold only the
second view of an H.264 stream: the frames decode, but their times can be wrong. A
track without parameter sets, as some AVC-Intra cameras record it, is listed, and opening a
decoder for it fails with an error that says so.

### Limits and refusals

AVIF and HEIC decode hold each picture to the caller's `DecodeLimits`, against
the size its container declares and again against the size its codestream
declares. A picture past them fails with `RawError::LimitExceeded`, whether a
software or a hardware decoder refuses it.

`RawError::is_unsupported()` is true for a file this build or machine has no
decoder for: `RawError::HwDecoderUnavailable`, which includes a HEIC whose
stream the hardware does not take (4:4:4, over 10 bits, 8-bit 4:2:2, or 10-bit 4:2:2
where the driver has no Main 4:2:2 10 profile)
on a machine without FFmpeg, and `RawError::Unsupported` for a codec, compression, or coding tool nothing
here decodes, such as LZW in a DNG. It is false for a malformed file and
for a refused budget.

`ArwFile`, `Cr2File`, `Cr3File`, `CrwFile`, `NefFile`, and `RafFile` hold `decode_raw` to a
`DecodeLimits` budget, set through `with_limits`.

A seek in a video reads packets to find one that decoding can start on. How much one seek reads
for that is bounded, for all tracks together unless stated:

| Container | Bound | Past it |
| --- | --- | --- |
| MP4, QuickTime | 4096 H.264 or HEVC samples that the file marks as sync samples, and 256 MiB or the length of the file, whichever is less | the seek lands on the first sample |
| AVI, MXF | 4096 H.264 or HEVC frames of each track, and about 256 MiB | the seek lands on the first frame |
| Matroska, WebM | about 12 times the length of the file | not reached: the last attempt starts at the first packet |

`VideoFile::thumbnail` reads on from the current position to the next keyframe. It fails with
`VideoError::Decode` once the packets it read, of all tracks, have more bytes than the file.

## Camera RAW

A storage variant is supported when `decode_raw`, or `decode_linear_raw` for a
demosaiced DNG, gives the same values as an independent decoder, masked borders
included, on a CC0 camera file that CI decodes. The files are in
[rawshift-test-fixtures], and `fixtures.json` pins them. The independent decoder is
LibRaw 0.22.3 unless the table names another one.

| Format | Supported variant | Proven by |
| --- | --- | --- |
| ARW | Lossless compressed | Sony ILCE-6700 `_JIC7790.ARW`, `_JIC7792.ARW` |
| ARW | Uncompressed | Sony ILCE-7M4 `ILCE-7M4_DSC06678.ARW` |
| ARW | ARW 2 lossy | Sony ILCE-7M4 `ILCE-7M4_DSC06681.ARW` |
| CR2 | Lossless JPEG of two components, in slices | Canon EOS 80D `EOS_80D_RAW.CR2` |
| CR2 | Lossless JPEG of four components, in slices | Canon EOS 5D Mark II `EOS_5D_Mark_II_RAW.CR2` |
| CR3 | RAW (lossless), in one tile or two | Canon EOS R6 `EOS_R6_RAW.CR3`; Canon EOS M50 `EOS_M50_RAW.CR3` |
| CR3 | C-RAW (lossy), codec version `0x100` | Canon EOS M50 `EOS_M50_CRAW.CR3` |
| CR3 | C-RAW (lossy), codec version `0x200`, in 1.6x crop mode | Canon EOS R6 `EOS_R6_CRAW_crop.CR3` |
| CRW | 12 bits, with the decoder tables 0, 1, and 2 | Canon PowerShot G6 `PowerShot_G6.CRW` (0); Canon EOS D30 `EOS_D30.CRW` and PowerShot G5 `PowerShot_G5.CRW` (1); Canon EOS 10D `EOS_10D_table2.CRW` (2) |
| DNG | Demosaiced (LinearRaw), lossless JPEG | Apple iPhone 12 Pro `iPhone_12_Pro.DNG` (ProRAW) |
| DNG | Demosaiced (LinearRaw), JPEG XL | Samsung SM-S901E `SM-S901E_JXL.DNG`, compared with libjxl's `djxl` 0.11.2 |
| NEF | Unpacked, one sample per 16 bits | Nikon D300 `D300_14bit_uncompressed.NEF` |
| NEF | Packed 12 bits, big-endian file | Nikon D300 `D300_12bit_uncompressed.NEF` |
| NEF | Packed 14 bits, little-endian file | Nikon Z 6 `Z_6_14bit_uncompressed.NEF` |
| NEF | Lossless compressed, 12 and 14 bits | Nikon D300 `D300_12bit_lossless.NEF`, `D300_14bit_lossless.NEF`; Nikon Z 6 `Z_6_14bit_lossless.NEF` |
| NEF | Lossy compressed, 12 and 14 bits, with one Huffman table | Nikon D300 `D300_12bit_lossy.NEF`, `D300_14bit_lossy.NEF` |
| RAF | Unpacked, one sample per 16 bits | Fujifilm X-T2 `X-T2_uncompressed.RAF` (X-Trans) |
| RAF | Packed 12 bits, on the X-A1 | Fujifilm X-A1 `X-A1_12bit_uncompressed.RAF` (Bayer) |
| RAF | Lossless compressed, X-Trans, 14 bits | Fujifilm X-T2 `X-T2_lossless.RAF`; Fujifilm X-T4 `X-T4_lossless.RAF` |
| RAF | Lossy compressed, X-Trans, 14 bits | Fujifilm X-T4 `X-T4_lossy.RAF` |

These variants decode, but no camera file compares them with another decoder, so they
are not claimed as supported:

- CR2 of one component, or without slices. NEF unpacked in a little-endian file. RAF
  unpacked from a Bayer sensor or in a big-endian file. Synthetic files test them.
- The first picture of a Dual Pixel CR3, which is the normal one. The second is not
  readable. This and other bodies were [compared once](../references/canon-cr3/README.md#rawshift-today)
  with LibRaw, on 86 files that CI does not have.
- CR3 that starts with green or blue, and the first frame of a CR3 track with several. No
  such file was found. Synthetic files test the colour patterns.
- CRW of 10 bits, from the PowerShot G2, S30, and S40, for which no CC0 file was found, and
  CRW from the EOS D60 and 300D. The latter were
  [compared once](../references/canon-crw/README.md#rawshift-today) with LibRaw.
- DNG with a CFA mosaic, and DNG with uncompressed, Deflate, or lossy JPEG data. gamut
  decodes them.

Everything else is refused, and the metadata stays readable:

- **CRW:** the PowerShot Pro90 IS and G1, whose filters are cyan, yellow, magenta, and green.
  A raw dump of CHDK, which shares the extension and nothing else, is not a CRW and has no
  metadata either.
- **CR3:** RAW burst and samples of other than 14 bits, for which no sample file was found, and
  [variants of the codec](../references/canon-cr3/README.md#rawshift-today) that no file uses.
- **CR2:** sRaw and mRaw, which hold YCbCr. `EOS_5D_Mark_II_sRAW1.CR2` proves that such a
  file opens and is refused.
- **NEF:** sNEF, High Efficiency, lossy files that switch to a second Huffman table,
  other versions of the compression, and other packed layouts ([#177]).
- **RAF:** compressed data of Bayer sensors, packed samples on models other than the X-A1
  ([#177]), compressed data of 12 or 16 bits, sensor data of two frames, and Super CCD
  sensors.

The error is `RawError::Unsupported`. A CR2 of another compression whose IFD3 states no size fails to open with
`RawError::Unsupported`.

The picture is the image area that the file states, and black and white are the levels it
states. No model table fills in for a file that states none:

| Format | Image area | Black | White |
| --- | --- | --- | --- |
| CR2 | Stated | Stated, or measured (PowerShot G9) | Stated, or the highest value of the bit depth (EOS 40D, PowerShot G9, and older) |
| CR3 | Stated | Stated | Stated |
| CRW | Stated | Stated by the EOS bodies, or measured (PowerShots) | Highest value of the bit depth |
| NEF | Stated by the Z 6, or the full sensor without a masked strip on the right (D300) | Stated by the Z 6, or 0 | Highest value of the bit depth |
| RAF | Stated | Stated | Highest value of the bit depth |

`raw_decode_fixtures` compares the areas, and the CR2, CR3, and CRW levels, with ExifTool and LibRaw
0.22.3 on CR2, CR3, CRW, NEF, and RAF files above. For X-Trans, LibRaw starts the area at the next
multiple of 6, and rawshift keeps the stated start. The black that LibRaw measures in the CRW files of
the PowerShot G5 and G6 is 129. rawshift measures other columns and rounds, and has 130 and 129.

Two values are found while the sensor data decodes, so the metadata has them only after that:

- **CR2 and CRW black** is the mean of the masked pixels, if the file states no known level: those
  in the area that the file names for it, or else the outer half of the columns left of the picture.
  It stays 0 if no masked region is large and even enough. Of the CR2 files, only that of the
  PowerShot G9 needed it. That file is not in `fixtures.json`, so the CR2 tests use made samples.
  The CRW tests use the G5 and G6 files too. No other PowerShot was tested.
- **The masked strip of a NEF** is left out of the area only if the file states neither an area
  nor a black level, and the samples at the right edge show one clearly: columns at one low,
  even level for every colour and over the full height, next to a step from one column to the
  next. In doubt, the picture keeps the full sensor. That can happen with a very noisy strip,
  and it did with every file seen of the D3, D3S, D700, D600, D610, and D2H. A few masked
  columns on the left, as on the D4, Df, and D2Hs, stay too. The search can also be wrong the
  other way, though that is very unlikely: a picture that is evenly dark grey at the right,
  behind a perfectly even, sharp, upright edge, could be cut there. Only the area and the crop
  would change. The samples from `decode_raw` stay whole.
  [`references/nikon-nef`](../references/nikon-nef/README.md#masked-columns) has the details.

`DngColorInfo::as_shot_neutral` is set for a CRW whose white balance is known. The EOS D60, 10D,
and 300D state it. The EOS D30 and the PowerShots from the G3 on state only presets and custom
settings, so a picture taken with an automatic white balance has none, as in the D30, G5, and G6
files above. No camera file with a preset or a custom setting was available, so those are tested
only on values that the tests write. A few settings have no known values in the file, among them the
setting "Custom" without a number on those PowerShots, and are reported as absent:
[the list](../references/canon-crw/README.md#white-balance).

[rawshift-test-fixtures]: https://github.com/visualcommons/rawshift-test-fixtures
[#177]: https://github.com/visualcommons/rawshift/issues/177

## iPhone HEIC

HEIC needs the `heic` feature, which is not a default one, and an HEVC decoder: a GPU with `hw`,
or an installed FFmpeg with `libav` (Linux only). On Windows and Android, no HEIC decodes.

These original files were checked. None is among the fixtures, because their licenses do not
allow it. [compat/samples.json](../compat/samples.json) has their hashes and sources.

| Camera | Picture | FFmpeg 9, x86_64 Linux | VAAPI |
| --- | --- | --- | --- |
| iPhone 17 Pro Max, two files | 24 MP, 45 tiles, gain map, Photographic Styles | **Refused**: [gamut#1527](https://github.com/visualcommons/gamut/issues/1527) | The same |
| iPhone 15 Plus | 45 tiles, gain map | Not run | The tiles and the thumbnail are exact, on an AMD GPU. It refuses the gain map |
| iPhone 13 Pro Max | 12 MP, gain map, turned | Exact | Not run |
| iPhone 11 Pro Max | 8.5 MP | Exact | Not run |

"Exact" means that no 8-bit sample differs from libheif's by more than 1. Not tested: 48 MP files,
burst and Live Photo stills from an iPhone 14 or 16, and any iPhone file through VideoToolbox.

### Whose fault is a HEIC that does not open?

Run the file through rawshift alone, on the same machine and with the features the app uses:

```sh
cargo run --example heic_inspect -p rawshift-image --features heic,libav -- photo.heic
```

| Result | Cause |
| --- | --- |
| It decodes | The app: its rawshift version, its features, its sandbox, or how it handles the picture |
| `HwDecoderUnavailable`, "built without" | The app did not turn on `hw` or `libav` |
| `HwDecoderUnavailable`, another reason | The system has no HEVC decoder that takes the file. Fedora's own FFmpeg has none, and RPM Fusion's has. A Flatpak may not see the FFmpeg of the host |
| `Unsupported` | rawshift or gamut. The message names what is missing |
| `Format` | A damaged file, or a bug in rawshift or gamut |

`HeicFile::metadata`, `read_heic_metadata`, and `probe_heic_color` report no error. For a file that
does not open, the last two return empty or unspecified values.

## What v0.2.0 was tested on

| Area | Evidence |
| --- | --- |
| ARW, CR2, CR3, CRW, DNG, NEF, RAF | Camera files, compared with an independent decoder. [Camera RAW](#camera-raw) lists each one |
| JPEG, PNG, WebP, TIFF, AVIF, JPEG XL | Files the tests write themselves, mostly with gamut's encoders. No corpus from other encoders |
| HEIC | Container, metadata, and auxiliary images, on synthetic files. Pixels through FFmpeg 7, 8, and 9, equal to what its command line decodes: single images and grids, 8 and 10 bits, 4:2:0 and 4:2:2, with and without scaling lists, all encoded by libx265. Camera files by hand only: see [iPhone HEIC](#iphone-heic). The row "VAAPI stills" has what ran on a GPU |
| VAAPI stills | Unit tests, and a stand-in decoder behind AVIF and HEIC. On an AMD Radeon RX 7900 XT with Mesa 26.2.3, one 64x64 picture each of HEVC Main, HEVC Main 10, and AV1 decodes to a picture that is not blank. Of an iPhone 15 Plus HEIC, all 45 tiles and the thumbnail have every sample of FFmpeg's. Its monochrome gain map did not, so VAAPI refuses monochrome HEVC. That GPU has no HEVC Main 4:2:2 10 and reports it as unavailable. **4:2:2 was not run on a device**, nor any still on Intel or NVIDIA |
| Video containers | MP4, MOV, MKV, WebM, AVI, and MXF files that the tests build in memory. Further MP4 and MOV tests, fragmented files among them, and one of the rotation and colour of MKV and WebM, generate their files with `ffmpeg`, and skip where it is not installed. No camera file |
| Video decode through FFmpeg 7, 8, and 9 | Every sample and display time, compared with its command line. HEVC and H.264 at 8 and 10 bits, 4:2:0 and 4:2:2: intra only, and closed and open groups of pictures with B-frames, and interlaced H.264. The same in AVI, and H.264 in MXF, with AVC-Intra 100. `ffmpeg` cannot write HEVC into MXF, so the test puts such a stream behind the header of an H.264 file, and compares it with the same stream in Matroska. AV1 and VP9 likewise, with one structure. Seeking to every frame, also with the default settings of x264 and x265, past scene cuts, gradual refreshes, and AV1 intra-only and switch frames, a stream that changes its colour, edit lists, files cut and joined at H.264 recovery points, changing sizes, and damaged packets, at 8-bit 4:2:0. H.264 streams that do not state their reordering, with seeks and damage, and the base view of H.264 streams with the units of a second view added. ProRes in all six profiles, progressive and in both field orders, with and without alpha, at odd sizes, with cut and changed frames, and slices without their alpha. Encoded by libx264, libx265, libaom, SVT-AV1, libvpx, and FFmpeg's `prores_ks` and `prores_aw`. No camera file, and no ProRes file from an Apple encoder |
| Video decode on a GPU | An AMD Radeon RX 7900 XT with Mesa 26.2.3 (radeonsi), in December 2026. Every sample equals that of FFmpeg's software decoder, for 22 kinds of H.264 streams from libx264 and 14 of HEVC from libx265, whole, after a seek, and with a packet missing, and for one short clip of each codec from a camera and a phone. **No Intel or NVIDIA GPU was tried, nor a long recording.** No CI run covers it, because it needs a GPU. The parameter buffers, reference lists, and output order were compared with those of FFmpeg, which gave the same streams to a stand-in driver that decodes nothing: the public conformance streams of both codecs that are within scope, and streams from libx264 and libx265. HEIC stills go through the same code. Since then, `collocated_from_l0_flag`, `collocated_ref_idx`, and `num_ref_idx_l0/l1_active_minus1` of their I slices are those that FFmpeg gives. HEVC gives them no meaning there, but Intel's drivers pass `collocated_from_l0_flag` on to the hardware, as with FFmpeg's same value. **That was not run on an Intel GPU** |
| VideoToolbox | An earlier revision decoded HEVC and AV1 on an M3 Pro. The size limits, error kinds, and session handling changed since were **not run on a device** |
| MediaCodec | Not implemented yet ([#30](https://github.com/visualcommons/rawshift/issues/30)): `decoder()` returns `None` |
| C2PA | Placeholder stores. No store from a real signer |

## C2PA manifest stores

rawshift carries a C2PA manifest store (Content Credentials) as opaque bytes. It
does not parse, validate, hash, or sign one, so finding a store says nothing about
whether the image is authentic. Use a C2PA implementation such as
[c2pa-rs](https://github.com/contentauth/c2pa-rs) for that.

| Format | Read the store |
| --- | --- |
| PNG, WebP, TIFF, DNG, AVIF, HEIC | Yes |
| JPEG, JPEG XL | No: gamut does not locate one |
| Others, including ARW, CR2, CR3, CRW, NEF, and RAF | No |

The store is `ImageMetadata::c2pa`, from `read_standard_image_metadata`,
`RawFile::metadata`, `AvifFile::metadata`, or `HeicFile::metadata`. A file with several
stores gives the first. A reserved range that nobody filled reads as zero bytes, except
in AVIF and HEIC, where it reads as no store.

## Live Photos

The still and the video of an Apple Live Photo have the same
`ImageMetadata::content_identifier`. For a video it is in `VideoMetadata::common`.

| File | Where the identifier is |
| --- | --- |
| JPEG, HEIC, DNG, PNG, WebP, TIFF, AVIF | Apple's MakerNote in the EXIF data, tag `0x0011` |
| MOV, MP4 | The metadata of the movie, key `com.apple.quicktime.content.identifier` |
| JPEG XL, MKV, WebM, and the other RAW formats | Not read |

Apple documents neither the MakerNote nor the form of the value. The tag is known from
ExifTool, by Phil Harvey, which calls it `ContentIdentifier` in its
[table of Apple's tags](https://github.com/exiftool/exiftool/blob/2200871d9cef988051d2a99d67df3bda6cbb30a8/lib/Image/ExifTool/Apple.pm#L112).
A note is taken for Apple's by its signature, also in a file without `Make`. Apple writes a
UUID, but any text of up to 128 bytes without control characters counts, unchanged. Anything
else is no value.

Two Live Photos were checked by hand: a HEIC with a MOV, and a JPEG with a MOV. The two files
of each gave the same identifier, which is also the one that ExifTool prints. They are personal
photos, so they are neither linked here nor test fixtures. The tests build their files, with a
made-up identifier. **No DNG of a Live Photo was found**, so that one was tested only on such a
file.
