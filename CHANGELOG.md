# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.2.0](https://github.com/visualcommons/rawshift/compare/v0.1.1...v0.2.0) - 2027-01-02

### Added

- show which sample files were tested on which platform ([#280](https://github.com/visualcommons/rawshift/pull/280))
- *(hwdec)* decode H.264 and HEVC inter frames through VAAPI ([#217](https://github.com/visualcommons/rawshift/pull/217))
- *(hwdec)* decode H.264 random access points through VAAPI ([#209](https://github.com/visualcommons/rawshift/pull/209))
- *(video)* decode ProRes through the system's FFmpeg ([#207](https://github.com/visualcommons/rawshift/pull/207))
- *(video)* [**breaking**] decode in software through the system's FFmpeg ([#202](https://github.com/visualcommons/rawshift/pull/202))
- *(image)* [**breaking**] decode CRW sensor data ([#196](https://github.com/visualcommons/rawshift/pull/196))
- *(image)* decode CR3 sensor data ([#194](https://github.com/visualcommons/rawshift/pull/194))
- *(image)* decode HEIC without a GPU through the system's FFmpeg ([#184](https://github.com/visualcommons/rawshift/pull/184))
- *(video)* demux AVI and MXF ([#182](https://github.com/visualcommons/rawshift/pull/182))
- *(image)* [**breaking**] decode CR2, NEF, and RAF camera files, proven against LibRaw ([#175](https://github.com/visualcommons/rawshift/pull/175))
- *(image)* convert PQ and HLG images to sRGB with gamut-tonemap ([#171](https://github.com/visualcommons/rawshift/pull/171))
- [**breaking**] path to a full rawshift-video crate ([#68](https://github.com/visualcommons/rawshift/pull/68))
- *(gallery)* colour-managed decode/encode round-trip GUI, and the library colour fixes it forced ([#67](https://github.com/visualcommons/rawshift/pull/67))
- [**breaking**] decode uncompressed and lossy Sony ARW, and expose its lens-correction arrays ([#107](https://github.com/visualcommons/rawshift/pull/107))
- [**breaking**] finish the container migration to gamut-tiff, gamut-isobmff, and gamut-avif metadata ([#103](https://github.com/visualcommons/rawshift/pull/103))
- [**breaking**] move to the gamut 2026-12-25 release and decode AVIF in software ([#92](https://github.com/visualcommons/rawshift/pull/92))
- *(api)* [**breaking**] finalize the v1 image API surface; consolidated CHANGELOG
- *(hwdec,heic)* [**breaking**] create rawshift-hwdec; rebuild HEIC on gamut-heic; drop libheif-rs
- *(metadata)* read the identifier that pairs the files of a Live Photo ([#242](https://github.com/visualcommons/rawshift/pull/242))
- *(image)* [**breaking**] read the C2PA manifest store, and reserve space for a signer ([#114](https://github.com/visualcommons/rawshift/pull/114))
- *(avif)* [**breaking**] AVIF decode via gamut-avif container + hardware AV1; drop the image crate
- *(avif)* [**breaking**] migrate AVIF encode to gamut-avif; delete libaom and ravif
- *(core)* [**breaking**] replace generic primitives with gamut re-exports, keep sensor types
- *(image)* add libaom as an optional AVIF encoder backend
- *(hwdec)* decode HEVC 4:2:2 10-bit through VAAPI ([#190](https://github.com/visualcommons/rawshift/pull/190))
- *(hwdec)* decode HEVC with scaling lists through VAAPI ([#187](https://github.com/visualcommons/rawshift/pull/187))
- *(hwdec)* VideoToolbox backend — HEVC + AV1 still decode on macOS/iOS ([#65](https://github.com/visualcommons/rawshift/pull/65))
- [**breaking**] open untrusted RAW, AVIF and HEIC files within a caller's budget ([#98](https://github.com/visualcommons/rawshift/pull/98))
- *(crw)* measure the black level that a file does not state ([#263](https://github.com/visualcommons/rawshift/pull/263))
- *(image)* keep the colour space of TIFF and JPEG XL, and declare it on every encode ([#112](https://github.com/visualcommons/rawshift/pull/112))
- *(image)* recompress JPEG to JPEG XL, and encode 10- and 12-bit AVIF ([#106](https://github.com/visualcommons/rawshift/pull/106))
- *(image)* [**breaking**] keep the real colour space through decode, encode, and conversion to sRGB ([#104](https://github.com/visualcommons/rawshift/pull/104))
- *(image)* expose leaf encoder contracts
- *(png)* [**breaking**] migrate PNG decode to gamut-png; drop zune-png
- *(jpeg)* [**breaking**] migrate JPEG to gamut-jpeg; delete jpegli stack and img-parts
- *(hwdec)* VAAPI backend — HEVC Main/Main10 + AV1 still decode over dlopen'd libva
- *(jxl)* [**breaking**] migrate JXL to gamut-jxl; drop jxl-oxide, zune-jpegxl, and the libjxl glue
- *(png)* [**breaking**] migrate PNG encode to gamut-png
- *(dng)* [**breaking**] migrate DNG decode/encode to gamut-dng; delete the binrw TIFF layer
- *(formats)* [**breaking**] migrate ARW/CR2/NEF/CR3 IFD walking to gamut-ifd
- *(metadata)* [**breaking**] migrate metadata stack to gamut-exif/gamut-icc/gamut-xmp
- *(deps)* add gamut as pinned git dependency and raise MSRV to 1.92
- *(video)* report the rotation and colour of Matroska and WebM tracks ([#275](https://github.com/visualcommons/rawshift/pull/275))
- *(video)* report the clean aperture that MP4 and MOV files store ([#260](https://github.com/visualcommons/rawshift/pull/260))
- *(video)* decode H.264 and HEVC from AVI and MXF ([#246](https://github.com/visualcommons/rawshift/pull/246))
- *(video)* keep the CodecID of a Matroska track ([#245](https://github.com/visualcommons/rawshift/pull/245))
- *(video)* report the frame rate of MP4, MOV, Matroska, and WebM tracks ([#231](https://github.com/visualcommons/rawshift/pull/231))
- *(video)* read Apple's local creation time from MOV and MP4 ([#228](https://github.com/visualcommons/rawshift/pull/228))
- *(video)* name the codec of a video track rawshift does not know ([#172](https://github.com/visualcommons/rawshift/pull/172))
- *(video)* report the cropping that Matroska and WebM files store ([#262](https://github.com/visualcommons/rawshift/pull/262))
- *(video)* demux fragmented MP4 ([#173](https://github.com/visualcommons/rawshift/pull/173))

### Fixed

- *(image)* open HEIC photos of the iPhone 17 Pro ([#281](https://github.com/visualcommons/rawshift/pull/281))
- *(core)* make XTransPattern::standard a real X-Trans layout ([#119](https://github.com/visualcommons/rawshift/pull/119))
- *(hwdec)* refuse monochrome HEVC in the VAAPI backend ([#269](https://github.com/visualcommons/rawshift/pull/269))
- *(hwdec)* read the chroma format of H.264 profile 144 ([#224](https://github.com/visualcommons/rawshift/pull/224))
- *(heic)* convert with the matrix the HEVC stream states ([#198](https://github.com/visualcommons/rawshift/pull/198))
- *(hwdec)* report a refused decode budget as its own error ([#113](https://github.com/visualcommons/rawshift/pull/113))
- *(video)* keep early H.264 frames when the stream does not state its reordering ([#251](https://github.com/visualcommons/rawshift/pull/251))
- *(video)* report an H.264 slice header that is cut off ([#208](https://github.com/visualcommons/rawshift/pull/208))
- *(image)* probe the primary item's size in HEIC and AVIF ([#274](https://github.com/visualcommons/rawshift/pull/274))
- *(raw)* find the black level and image area of CR2 and NEF files that do not state them ([#254](https://github.com/visualcommons/rawshift/pull/254))
- *(image)* read CR2 levels, and crop CR2, NEF, and RAF to the image area ([#192](https://github.com/visualcommons/rawshift/pull/192))
- *(image)* gate the codec bench helpers on the formats that use them ([#188](https://github.com/visualcommons/rawshift/pull/188))
- *(image)* tag a JPEG XL without an ICC profile from its structured colour encoding ([#167](https://github.com/visualcommons/rawshift/pull/167))
- *(image)* decode AVIF and HEIC images whose only colour box is an ICC profile ([#163](https://github.com/visualcommons/rawshift/pull/163))
- *(image)* detect heix files as HEIC and read the brands of mif1 files ([#152](https://github.com/visualcommons/rawshift/pull/152))
- *(image)* skip examples whose codecs are not compiled in ([#144](https://github.com/visualcommons/rawshift/pull/144))
- *(image)* encode WebP at effort 0 by default and expose the setting ([#134](https://github.com/visualcommons/rawshift/pull/134))
- *(image)* keep the colour of border pixels in AMaZE, LMMSE, and RCD ([#129](https://github.com/visualcommons/rawshift/pull/129))
- *(image)* keep the colour of border pixels in bilinear demosaicing ([#128](https://github.com/visualcommons/rawshift/pull/128))
- *(image)* keep RAW highlights and follow the X-Trans pattern ([#126](https://github.com/visualcommons/rawshift/pull/126))
- *(image)* [**breaking**] pick the demosaicer from the sensor pattern and return its errors ([#123](https://github.com/visualcommons/rawshift/pull/123))
- *(image)* return an error for undefined lossless JPEG differences ([#117](https://github.com/visualcommons/rawshift/pull/117))
- *(image)* [**breaking**] hold ARW, CR2, and NEF decode to the caller's budget ([#115](https://github.com/visualcommons/rawshift/pull/115))
- [**breaking**] follow the documented CR2, CRW, NEF, and RAF file layouts ([#109](https://github.com/visualcommons/rawshift/pull/109))
- *(image)* allow metadata shim in hw-only builds
- *(image)* complete extracted feature boundaries
- *(ljpeg)* keep BitPump at an EOI marker ([#124](https://github.com/visualcommons/rawshift/pull/124))
- *(ljpeg)* pad reads past the end of BitPump with zeros ([#121](https://github.com/visualcommons/rawshift/pull/121))
- *(cr3)* tell damaged sensor data from a variant without a decoder ([#225](https://github.com/visualcommons/rawshift/pull/225))
- *(image)* keep empty leaf builds warning-free
- *(image-webp)* use target-native C char
- *(video)* decode the base view of an H.264 stream with more views ([#258](https://github.com/visualcommons/rawshift/pull/258))
- *(mxf)* read index entry arrays longer than their 16-bit length ([#250](https://github.com/visualcommons/rawshift/pull/250))
- *(video)* keep damaged MP4 and MOV files from aborting the process ([#235](https://github.com/visualcommons/rawshift/pull/235))
- *(video)* take a Void in the Matroska cue walk only before a segment child ([#244](https://github.com/visualcommons/rawshift/pull/244))
- *(video)* stop the Matroska cue walk where the backend stops ([#240](https://github.com/visualcommons/rawshift/pull/240))
- *(video)* open Matroska files with a damaged size, and keep their seek times right ([#236](https://github.com/visualcommons/rawshift/pull/236))
- *(mxf)* end the last partition at a random index pack with bytes after it ([#261](https://github.com/visualcommons/rawshift/pull/261))
- *(mxf)* report a track that a cut-off file left without a whole frame ([#256](https://github.com/visualcommons/rawshift/pull/256))

### Other

- record the first run of VAAPI video on a GPU ([#268](https://github.com/visualcommons/rawshift/pull/268))
- fix redundant homepage field and format Cargo.toml files
- *(video)* state the H.264 decode exceptions and the seek bounds ([#264](https://github.com/visualcommons/rawshift/pull/264))
- [**breaking**] remove encoding
- take gamut from git until its next release ([#161](https://github.com/visualcommons/rawshift/pull/161))
- record v0.2.0 benchmarks and match the documentation to the code ([#130](https://github.com/visualcommons/rawshift/pull/130))
- move gates to mise and hk, and publish only when a release PR merges ([#90](https://github.com/visualcommons/rawshift/pull/90))
- merge origin/master into format crate refactor
- *(image)* document format crate boundaries
- Merge branch 'master' of github.com:justin13888/rawshift
- migrate gamut dependencies from git pin to crates.io versions
- *(features,ci)* [**breaking**] consolidate the post-migration feature tree; add compile-boundary CI
- Merge pull request #40 from justin13888/17-add-gamut-pinned-git-dependency
- *(video)* park rawshift-video as an unpublished placeholder for v1
- add v1 design doc, permanent support matrix, and gamut policy
- Revise Scope section and add key priorities
- Update README with project status and scope
- update GitHub org references from justin13888 to visualcommons
- compare camera files on a GPU with FFmpeg ([#267](https://github.com/visualcommons/rawshift/pull/267))
- name the VAAPI driver that Fedora needs and both video decode crates ([#266](https://github.com/visualcommons/rawshift/pull/266))
- *(hwdec)* correct the limit on noticing lost pictures and the I slice claim ([#223](https://github.com/visualcommons/rawshift/pull/223))
- remove or explain the remaining dead-code allows ([#170](https://github.com/visualcommons/rawshift/pull/170))
- float Rust toolchain on latest stable and test the MSRV for real ([#85](https://github.com/visualcommons/rawshift/pull/85))
- *(image)* state the real range of lossy ARW samples ([#278](https://github.com/visualcommons/rawshift/pull/278))
- *(image)* encode lossy WebP at effort 4 by default ([#174](https://github.com/visualcommons/rawshift/pull/174))
- *(image)* enforce the repository structure rules ([#166](https://github.com/visualcommons/rawshift/pull/166))
- *(image)* gate the integration tests on the features they use ([#143](https://github.com/visualcommons/rawshift/pull/143))
- *(image)* gate the unit tests on the features they use ([#141](https://github.com/visualcommons/rawshift/pull/141))
- *(image)* convert linear sRGB to sRGB with a lookup table ([#139](https://github.com/visualcommons/rawshift/pull/139))
- *(image)* gate the GIF decode tests on gif-decode ([#138](https://github.com/visualcommons/rawshift/pull/138))
- *(image)* describe the AVIF EXIF and XMP paths separately ([#101](https://github.com/visualcommons/rawshift/pull/101))
- *(image)* extract standard decoder crates
- *(image)* extract AVIF and HEIC crates
- *(image)* extract RAW format crates
- *(image-core)* add shared format contracts
- *(tests,bench)* fixtures and benchmark final pass for the gamut migration
- Merge branch 'master' into avif-libaom-encoder
- *(image)* note that the CR3 byte budget omits the thread pool start ([#200](https://github.com/visualcommons/rawshift/pull/200))
- *(heic)* correct the colr comment in the adapter test ([#212](https://github.com/visualcommons/rawshift/pull/212))
- *(heic)* let the reported matrix decide in the decoder tests ([#206](https://github.com/visualcommons/rawshift/pull/206))
- *(video)* cover the second-choice decoder's reset and codec filter ([#222](https://github.com/visualcommons/rawshift/pull/222))
- *(video)* give each decoder registry test its own counters ([#213](https://github.com/visualcommons/rawshift/pull/213))
- *(video)* name the fraction separators that parse_date reads ([#234](https://github.com/visualcommons/rawshift/pull/234))

### About v0.2.0

rawshift's generic ground — image primitives, colour, containers, metadata, and
most codecs — now comes from the published
[gamut](https://github.com/visualcommons/gamut) crates, in their 2026-12-25
release. Much of the public API changed, and source compatibility with 0.1 was not
a goal.

**New**

- AVIF decodes in software on every target, at 8, 10, and 12 bits.
- Canon CR3 files decode: lossless RAW and lossy C-RAW.
- Canon CRW files decode, except those of the PowerShot Pro90 IS and G1.
- Uncompressed and lossy Sony ARW files decode, and the lens correction arrays of
  an ARW are readable.
- Images keep the colour space of their file through decode. Display P3
  and BT.2020 convert to sRGB, and PQ and HLG do through an explicit tone mapping call.
- Untrusted RAW, TIFF, AVIF, and HEIC files can be held to a memory budget.
- C2PA manifest stores can be read.
- Every image format is its own crate, `rawshift-image-*`.

**Changes most callers will meet.** The sections below have the details.

- **rawshift no longer encodes.** Hand the decoded samples to an encoder of your choice,
  such as one of the gamut crates.
- `Size` is now `Dimensions`, which cannot be zero. `ColorSpace` is now
  `ColorDescription`, and `RgbImage` has accessors instead of public fields.
- `DecodeOptions` names formats, not libraries.
- A decoded image is no longer always tagged `SRGB`.
- `Demosaic::demosaic` returns a `Result`.
- The `ImageDecoder` options of ARW, CR2, CR3, CRW, DNG, NEF, and RAF are `DecodeLimits`,
  and those of AVIF and HEIC are config types that hold one. In earlier commits on
  `master` they were `()`.
- `RawError` has the new variants `Gamut`, `HwDecoderUnavailable`,
  `LimitExceeded`, and `FormatMismatch`. A file this build cannot decode is
  `Unsupported`, where several cases used to read as a malformed file.
- 2- and 32-bit and floating-point TIFFs, 4-bit ones other than grey, and YCbCr ones
  that are not JPEG-compressed are `Unsupported`.
- `ImageMetadata`, `ArwMetadata`, and `CrwMetadata` have new public fields. Code that lists every field has to add them.
- HEIC pixels need a hardware HEVC decoder or, with the `libav` feature on Linux, an
  installed FFmpeg. libheif is gone.

**Speed.** Compared with the commit before the upgrade to the 2026-12-25 gamut
release, on one machine. `docs/BENCHMARKS.md` has the measurements.

- Faster: JPEG decode (about 3 times).
- Slower: lossless WebP decode (about 1.3 times).
- TIFF decode was slower with gamut-tiff 2.0.0: about 20 to 30 times for uncompressed
  files, 6 times for LZW, and 2 times for 8-bit Deflate. With the gamut commit that
  `Cargo.toml` pins, Deflate is as fast as before the upgrade, and LZW and 16-bit
  uncompressed files are faster. An 8-bit uncompressed file takes 0.03 to 0.05 ms more
  per megapixel.
- Conversion from linear sRGB to sRGB now uses every core, and is about 10 times faster
  on one. The first one in a process takes about 0.8 ms more, to build a lookup table.

**Not verified**

- HEIC pixel decode on a GPU, apart from an iPhone 15 Plus photo and single test pictures on an AMD one. The
  containers, metadata, and the code around the decoders are tested. MediaCodec has no
  implementation yet.
- HEVC and H.264 video through VAAPI on Intel and NVIDIA GPUs. On an AMD Radeon RX 7900 XT,
  every sample equals FFmpeg's.
- Video decode through FFmpeg on camera files, and HEIC and video decode through it on `aarch64`. Four
  iPhone HEICs were checked by hand. Otherwise it is tested on
  `x86_64`, on images made with libx265 and videos made with libx264, libx265, libaom,
  SVT-AV1, and libvpx.
- The VideoToolbox decoder in its released form. An earlier revision decoded HEVC and AV1
  on an M3 Pro; the size limits, error kinds, and session handling changed since were not
  run on a Mac.
- The black level of CRW files from PowerShots other than the G5 and G6. It is measured from the
  masked pixels, and no other file that needs it was available.
- The white balance of CRW files from the PowerShot G2, S30, and S40, and of those from other
  PowerShots and the EOS D30 with a preset or a custom setting. No such file was found. With an
  automatic white balance, the D30 and the PowerShots from the G3 on state none.
- C2PA stores written by a real signer.

### Added

#### Video (`rawshift-video`)

`rawshift-video` is no longer a parked placeholder: it ships containers,
tracks, timelines, metadata, and frame decode, and is wired
into the `rawshift` facade behind a new `video` feature. Eight crates make it up
— `rawshift-video-core` (the shared vocabulary), `-isobmff`, `-matroska`, `-avi`,
`-mxf`, `-hwdec`, `-libav`, and the `rawshift-video` facade.

- **Containers** — MP4, M4V and QuickTime on `mp4-atom` with a rawshift-owned
  sample index; Matroska and WebM on `symphonia-format-mkv`. Both read tracks,
  timelines and metadata. Fragmented MP4 is read too, with every fragment in one
  timeline, and a recording cut short keeps the samples that are complete.
  AVI, behind the `avi` feature, and MXF, behind `mxf`, are read by demuxers of our
  own. They cover OpenDML files over 2 GB, OP1a and OP-Atom, and recordings that were
  cut short. Rotation is read from MP4 and QuickTime only, and colour signalling from those and
  MXF.
- **H.264 and HEVC in AVI and MXF** — both decode like those in MP4. The two containers store
  start codes, no configuration record, and often not when a frame is shown. The demuxers now
  give each NAL unit a length, build the `avcC` or `hvcC` record from the first parameter sets,
  and take the display times and the keyframes from the bitstream. HEVC in MXF, which was listed
  as `VideoCodecId::Other`, is recognised. Opening such a file reads its first frames. A track
  without parameter sets, as some AVC-Intra cameras record it, is refused by the decoders, and
  its packets keep their start codes.
- **Lost frames in long OP-Atom files** — earlier commits on `master` lost frames of MXF files
  that store a track in one piece, without an error. It happened with every video codec, where
  the entries of one index segment took more than 65,535 bytes: from 4,369 frames on in files
  from `ffmpeg`. A file of 4,400 frames gave 30, and then looked finished. All frames are now
  read, and seeks reach them. Where the index has fewer entries than it and the track state, or
  is whole and the frames were cut off, reading fails after the last frame whose end is known,
  instead of ending as if nothing was missing. The frame of the last entry of a short index was
  in a packet with all frames after it, and no longer comes out. If the track does not state its
  duration, that packet still comes, and then the error. PCM sound needs no index, and still
  ends where a file was cut off, if a sample is left.
- **MXF files cut off in their first frame** — a picture or sound track of which no whole frame
  is left gave no packet and no error. After the packets of the other tracks, reading now fails
  once. This is also how an OP-Atom file with pictures ends that lost its index with its end. A
  recording with one element per frame that was cut off later still ends without an error, after
  its last whole element.
- **Frame rate** — `VideoTrack::frame_rate` is set for all containers. MP4 and QuickTime give
  the average over the frames of the track, without the last one, so a variable rate has one
  too. Matroska and WebM give the rate of the track's `DefaultDuration`, or `None` without one.
- **Local creation time** — the time that Apple devices write as
  `com.apple.quicktime.creationdate`, with its UTC offset, is read from MOV and MP4 into
  `VideoMetadata::common.datetime`. The UTC time of the movie header stays in
  `container.creation_time`.
- **Live Photos** — the identifier that Apple writes into the video as
  `com.apple.quicktime.content.identifier` is read from MOV and MP4 into
  `VideoMetadata::common.content_identifier`, the field that has the one of the still.
- **Clean aperture** — the part of the picture that an MP4 or MOV file asks to show, from its `clap`
  atom, is in `VideoTrack::clean_aperture`. So is the one of a Matroska or WebM track, from its
  `PixelCrop` elements. Decoded frames keep the whole picture, as before, where the `ffmpeg` command
  line crops them. The other containers report none.
- **Rotation and colour of Matroska and WebM tracks** — `VideoTrack::rotation` and
  `VideoTrack::color` report what the `Projection` and `Colour` elements of the track state, where
  they were always `Rotation::None` and `CicpColor::UNSPECIFIED`. Decoded frames now take their
  range and matrix from there where the stream states none. A mirrored or spherical picture, and a
  roll that is not a quarter turn, report no rotation.
- **Damaged MP4 and MOV files** — a file of a few hundred bytes could make the process abort,
  through atoms that rawshift does not use: a false count in `sgpd`, `iloc`, or `trun`, or atoms
  or `esds` descriptors nested thousands deep. The box layer no longer gets to see such atoms. So
  a file now opens where they are damaged inside or repeated, but their own size is right. That
  includes metadata, the sample entries of audio and text, and all sample entries after the first
  one of a track. MOV files with AC-3 or E-AC-3 from FFmpeg, which failed for a missing `dac3` or
  `dec3` atom, open too.
- **Decode through FFmpeg** — with the `libav` feature, HEVC, H.264, AV1, and VP9
  streams decode completely through FFmpeg 7, 8, or 9, where it is installed on a
  64-bit linux-gnu system: 8 and 10 bits, 4:2:0 and 4:2:2, every frame in display
  order, with the exception in the next entry. FFmpeg goes before the hardware. A packet
  that FFmpeg finds an error in fails, and decoding goes on from the next random access point,
  where the `ffmpeg` command line conceals the damage. An H.264 packet that tells the decoder
  to forget a picture from before the last recovery point is an exception: it decodes with
  FFmpeg's concealment. The damage that FFmpeg finds in a slice is still an error there, but a
  missing reference picture can go unnoticed. In any H.264 packet, so can a slice that is cut
  short or whose data was changed.
- **Early frames of H.264 streams** — earlier commits on `master` lost frames near the start of
  an H.264 stream that reorders its pictures and does not state how far, without an error. All
  frames now come out, unless the stream's level is too low for its size or reordering, which
  the standard forbids: then early frames can still be lost, without an error. A stream that
  does not state its reordering comes out later than before: after as many frames as its level
  has room for, at most 15, after each seek too. That is 4 at 1080p and level 4. Streams that
  state it, as those from x264 do, and streams that cannot reorder, come out as before.
- **Damaged H.264 fields** — where each field of a frame is a packet of its own and the second
  one fails, the half decoded frame no longer comes out beside the error.
- **H.264 streams with more views or layers** — the base view of an MVC stream, as for stereo
  video, and the base layer of an SVC stream now decode. In earlier commits on `master`,
  MVC streams and some SVC streams gave an error and no frame through FFmpeg. The other views
  and layers are not decoded. They stay in the packets from the demuxers. A packet that has
  nothing of the base view is accepted by the decoder, and gives no frame. The new
  `h264::BaseView` in `rawshift-video-core` finds what a decoder gets.
- **ProRes through FFmpeg** — with `libav`, all six profiles from 422 Proxy to 4444 XQ decode
  from MOV, AVI, and MXF, progressive and interlaced, behind the new `prores` feature,
  which `video` includes. 422 comes out at 10 bits and 4444 at 12. `FramePixelFormat` has
  new layouts for that, those with alpha as a fourth plane. Every frame counts as a
  keyframe. The size and the colour of a ProRes track in MOV now come from its sample
  entry, and in MXF such a track has the four-character code of its profile. ProRes RAW is
  listed and refused, and ProRes in MKV is a data track that no decoder opens. The tests use
  files from FFmpeg's own encoders. No file from a camera or an Apple encoder was tested.
- **Decode through hardware** — HEVC and H.264 streams through `rawshift-hwdec`, with VAAPI
  only: I, P, and B pictures, in display order. H.264 decodes at 8 bits and 4:2:0, and field
  pictures do not. A frame whose reference is known to be missing fails. An H.264 or
  HEVC stream that lost pictures does not always show it, and then frames can come out wrong,
  or in the wrong order, without an error. Only one AMD GPU has run it, with every
  sample right, so FFmpeg goes first where it is available. HEIC stills go through the same code, and give the driver other values than
  before in three fields of an I slice: `collocated_from_l0_flag`, `collocated_ref_idx`, and
  `num_ref_idx_l0/l1_active_minus1`. They are now those that FFmpeg gives. HEVC gives them no
  meaning there, but Intel's drivers pass `collocated_from_l0_flag` on to the hardware, as
  with FFmpeg's same value.
- **Limits** — `VideoFile::with_decode_limits` holds pictures to `DecodeLimits`, also
  where a stream changes its size. One past them fails with
  `VideoError::LimitExceeded`.
- **Seeking in H.264 and HEVC** — in H.264, a recovery point that promises exact pictures
  from there on now counts as a keyframe, not only an IDR picture, so that streams with
  open groups of pictures can be entered at each. Other intra pictures and the start of a
  gradual refresh do not count. In HEVC, the reserved NAL unit types 22 and 23 and the
  pictures of layers other than the base layer no longer count. A seek in an MP4 passes over
  sync samples of both codecs that the bitstream does not confirm, and goes back to the last
  keyframe before them.
- **Bounded seeks** — a seek in an MP4 reads at most 4096 of those sync samples, and 256 MiB
  or the length of the file, whichever is less. Past that it lands on the first sample. One in
  AVI or MXF asks at most 4096 H.264 or HEVC frames of a track, and reads 256 MiB of them. One in
  Matroska reads at most about 12 times the length of the file. `VideoFile::thumbnail` fails
  after as many bytes of packets without a keyframe as the file is long.
- **No silent end** — packets that decoding cannot start on make `VideoDecoder::flush` and
  `VideoFile::thumbnail` fail, instead of looking like the end of the file.
- **Tracks of other codecs** — every
  other video track in MP4 and QuickTime is listed too, as `VideoCodecId::Other`
  where rawshift has no name for its codec. `VideoTrack::fourcc` holds the
  file's four-character code, and decoding returns a matchable
  `UnsupportedCodec` that names it.
- **The `CodecID` of Matroska and WebM tracks** — `codec_id` of `VideoTrack`, `AudioTrack`, and
  `OtherTrack`, and `Track::codec_id()`, give the text of the file unchanged, such as `V_VP9`,
  also for codecs that rawshift has no name for.
- **Everything but decode works with no decoder**, on every target
  in `docs/SUPPORT.md` including `wasm32` and `musl`. A missing backend
  surfaces as `VideoError::HwDecoderUnavailable`. `decode_available()` reports
  capability up front, and `hw_decode_available()` that of the hardware alone.

No software H.264 or HEVC decoder ships with rawshift, and FFmpeg/libav is
neither linked nor bundled: `docs/SUPPORT.md` records why. HEIC and video can use an
FFmpeg already installed on the system.

Video is outside gamut's charter — gamut states it "will not grow video
primitives" — so `AGENTS.md` now carves video out of the Upstream-First
Policy: video containers and codecs take third-party dependencies judged by
the `PRINCIPLES.md` maturity rule instead.

### Changed

All entries below are **breaking**, grouped by area.

#### Encoding is removed

rawshift decodes. It no longer writes any format, and needs no C++ toolchain.

- Gone from `rawshift-image`: `encode_rgb_image` and its variants, `formats::export`,
  `EncodeOptions` and every `*EncodeConfig`, `RawFile::export`, `export_dng`,
  `recompress_jpeg`, `available_encoders`, `ExifBuilder`, and every `*-encode` feature.
  `jpeg`, `png`, `webp`, `jxl`, `avif`, `tiff`, and `dng` now select decoding alone.
- Gone from the shared crates: the `ImageEncoder` and `VideoEncoder` traits,
  `RawError::Encode` and `EncodeError`, `CodecDirection`, `CodecInfo::direction`,
  `MetadataEmbedOptions`, and `bit_depth_serde`. `CodecInfo::new` takes an id and a version.
- The `encode` feature is gone from every `rawshift-image-*` crate.

#### Video and hardware decode

- `VideoDecoderFactory::open` and `DecoderRegistry::open` take `DecodeLimits`.
  `VideoError` gains `LimitExceeded`, and `FramePixelFormat` gains the planar 4:2:2
  layouts `I422` and `I210`.
- `HwCodec` gains `H264`. The enum is documented as deliberately exhaustive,
  so this is that decision taken explicitly; matches on it need a new arm.
  H.264 is reachable only through the new sequence seam —
  `decoder(HwCodec::H264)` returns `None` and `available_codecs()` never lists
  it — because no rawshift still format uses H.264.
- `MetadataNamespace` is now `#[non_exhaustive]` and gains `Quicktime` and
  `Matroska`. Matches on it need a `_` arm. Both changes land together while
  the workspace is pre-1.0, after which new namespaces are additive forever.

#### Dependencies

- gamut is temporarily taken from git, at commit `649d1681`, through
  `[patch.crates-io]`. rawshift cannot be released until that is undone. What changes
  for callers:
  - A DNG whose raw image is lossy JPEG (compression 34892) decodes. It was
    `Unsupported`.
  - HEIC photos of the iPhone 17 Pro open. They hold a `uri ` item for Photographic Styles,
    and a file with one was `Unsupported`.
  - An AVIF or HEIC stored as limited-range RGB (matrix coefficients 0) decodes to its full
    range. Black was 16 and white 235.
  - TIFF decode gains JPEG (compression 7), separate planes, and 4-bit grey.
  - A baseline JPEG preview in a DNG is now decoded, so `DngContainer::decode` counts it
    against `DecodeLimits`. A limit that only just fitted such a file can refuse it.

#### Package boundaries

- Image formats now live in 17 independently publishable
  `rawshift-image-*` leaf crates. `rawshift-image` remains a source-compatible
  feature facade and owns processing, transforms, and camera data.
- `rawshift-image-core` provides the canonical image/error types and open
  format capability traits; metadata, TIFF/IFD helpers, and lossless JPEG are
  isolated in focused support crates.

#### Core types (`rawshift-core`)

- Generic primitives are gamut re-exports; only the sensor domain stays
  rawshift-owned. `Size` → `gamut_core::Dimensions`; the local `pixel` module
  (`Sample`/`FromF32`/`Rgb<S>`/`Rgba<S>`) → gamut-core's sealed
  `Pixel`/`Sample` traits and marker types (`Rgb16`, `Rgba8`, …) plus
  `ImageBuf`/`ImageRef`; local `BitDepth` → `gamut_color::BitDepth`
  (`#[non_exhaustive]`);
  `ColorSpace` → `ColorDescription`, a CICP (H.273) code-point pair with
  consts `SRGB`/`LINEAR_SRGB`/`DISPLAY_P3`/`REC2020`/`UNSPECIFIED`
  (ICC-authoritative spaces map to `UNSPECIFIED`; the preserved ICC profile
  is the authority); `MetadataExtractor` → `ExtractMetadata` (rename, same
  contract).
- `RgbImage` moved from rawshift-core to rawshift-image-core (re-exported by
  rawshift-image) as a validated
  wrapper over `gamut_core::ImageBuf<Rgb16>` carrying `ColorDescription`,
  baseline exposure, and default crop. The public `data` field becomes
  `data()`/`data_mut()`; construction is fallible (`new`/`with_color` enforce
  `len == w*h*3`); the mutate-then-`set_size` two-step is replaced by the
  atomic validated `replace_data`.
- New error surface: `RawError::Gamut { context, source: gamut_core::Error }`
  names the rawshift operation that invoked gamut (the source error carries
  gamut's own context), and `RawError::HwDecoderUnavailable { codec, reason }`
  reports missing hardware decode.

#### Untrusted files (`rawshift-image`)

- `DngContainer::open` reads a DNG's directories without decoding it and reports
  each image's size, samples per pixel, compression, and strip or tile count.
  `DngContainer::decode` takes one `DecodeLimits` for the sum of the images and
  refuses the file before decoding any.
- `DngFile::parse` and `RawFile::open` now hold a DNG's images **together** to
  the default 2^28 pixels, where the raw image and the previews each had that
  much. A larger file needs `DngContainer::decode` with a larger budget. An image
  with no decoder stays compressed and is not counted.
- `RawFile::open_as` opens a file as one named RAW family and refuses any other
  with `RawError::FormatMismatch`.
- `AvifDecodeConfig` and `HeicDecodeConfig` carry `DecodeLimits`, and
  `AvifFile`/`HeicFile` take them through `with_limits`. They are now the
  `ImageDecoder` options of `Avif` and `Heic` instead of `()`, and `DecodeLimits`
  itself is that of `Dng`.
- `ArwFile`, `Cr2File`, and `NefFile` hold a decode to `DecodeLimits`, set through
  `with_limits`, which are now the `ImageDecoder` options of `Arw`, `Cr2`, and `Nef`
  instead of `()`. Without one, `decode_raw` refuses more than 32768 pixels on a side
  or 2^28 in all. An ARW's tiles are held to the same limits as the image.
- `LjpegDecoder::decode` refuses a stream with less than one bit per sample of the
  size it is given, before memory is reserved, and every lossless JPEG with a second
  frame header is refused.
- `RawError::LimitExceeded` reports a refused budget. `RawError::Unsupported`
  now covers what was reported as a malformed file: a DNG compression, or an
  AVIF or HEIC feature, with no decoder, and HEIC, SVG, or APV without a decoder
  compiled in. `RawError::is_unsupported` covers these and
  `HwDecoderUnavailable`.
- A stream outside the VAAPI backend's scope, or one whose size the driver opens
  no session for, is `HwDecodeError::Unavailable` instead of `Decode`: a HEIC
  fails with `HwDecoderUnavailable`, and an AVIF is decoded in software.
- A coded picture the VAAPI backend refuses for its size is
  `HwDecodeError::LimitExceeded` instead of `Decode`: the AVIF or HEIC fails with
  `RawError::LimitExceeded`, not as a malformed file.
- A TIFF-based file with a `DNGVersion` is a DNG even when it carries the CR2
  marker, and is refused as unsupported in a build without `dng-decode`, where a
  Sony or Nikon DNG used to open as an ARW or NEF.
- A DNG `ActiveArea` that reaches past the sensor is cut to it; the area outside
  used to come out black.
- DNG opcode counts and the shared IFD walk no longer reserve memory, or copy a
  value, more often than the file's own bytes allow.

#### Sony ARW

- `ImageMetadata` gains `sony_lens_correction`, and `ArwMetadata` gains
  `lens_correction` and `tone_curve`. Code that lists every field of either struct
  has to add them.
- A lossless ARW with a missing or undecodable tile is an error. Such a tile used to
  come out black.
- An ARW whose storage has no decoder still fails with `RawError::Unsupported`, with
  a message that states the compression, the size of the data, and the dimensions.

#### C2PA

- `ImageMetadata` gains `c2pa`, the C2PA manifest store of a PNG, WebP, TIFF, DNG,
  AVIF, or HEIC as opaque bytes. It is not validated.
- Code that lists every field of the struct has to add it.

#### Live Photos

- `ImageMetadata` gains `content_identifier`, which the still and the video of a Live Photo
  share. In a JPEG, HEIC, DNG, or any other image whose EXIF is read, it comes from Apple's
  MakerNote. Files without a valid one have `None`.
- Code that lists every field of the struct has to add it.

#### Colour spaces

- A decoded PNG, JPEG, WebP, JXL, TIFF, AVIF, or HEIC is tagged with the colour
  space its container declares, where every image used to be tagged `SRGB`. The
  tag comes from the CICP code points, or from an ICC profile for sRGB, Display P3, or
  BT.2020; a colour space with no CICP expression, such as Adobe RGB, is
  `UNSPECIFIED`. In AVIF and HEIC a profile outranks the code points beside it.
  `ImageProbe::color_space` reports the same. GIF, SVG, and PPM are still tagged
  `SRGB`.
- A lossy (XYB) JXL with an ICC profile decodes to sRGB and is tagged so. A JXL
  without a profile is tagged with the structured encoding that names its colour
  space, such as Display P3 or PQ. It is `UNSPECIFIED` where code points cannot
  express that space, as with custom primaries, or where `ColorDescription` does
  not model them, as with the DCI-P3 primaries (11) and the DCI transfer (17).
  Most lossy files have a structured encoding, because libjxl replaces a profile
  such as sRGB's with one. `convert_to_srgb` therefore refuses a PQ or HLG JXL,
  where it used to pass the samples through as sRGB.
- `read_standard_image_metadata` returns the ICC profile of a JXL, where that
  profile describes the decoded samples. It used to return nothing for JXL.
- `convert_to_srgb` converts Display P3, BT.2020, and every other pair of known
  primaries with an SDR transfer, and clips what lies outside the sRGB gamut. It
  used to refuse all but linear sRGB. `REC2020`, which leaves its transfer
  unspecified, is decoded with the BT.2020 10-bit curve. PQ and HLG are still
  `RawError::Unsupported`.

#### RAW storage variants

- The `raw-stabilizing` feature now includes `cr2`, `cr3`, `crw`, `nef`, and `raf`, whose
  sensor values match LibRaw on camera files.
- The `raw-incomplete` feature is gone, because no format is left in it. Name the format, such
  as `crw`, or use `raw-stabilizing`. `experimental` still selects every RAW format.
- CRW sensor data decodes, in 12 and 10 bits. The complementary colours of the PowerShot
  Pro90 IS and G1 are `RawError::Unsupported`, which every CRW used to be.
- `CrwMetadata` has the black levels and the bit depth of the file, which were 0 and 12, and
  the new field `as_shot_neutral`, so developed pictures of an EOS D60, 10D, or 300D have the
  white balance of the camera. A white balance that the file does not state is `None`.
- `CrwFile::decode_raw` measures the black level from the masked pixels if the file states
  none, as on PowerShots, whose developed pictures had grey shadows. The metadata has a level
  of 0 until then, and afterwards the measured one. It stays 0 if no masked region is large and
  even enough.
- `CrwFile::with_limits` holds a decode to `DecodeLimits`, which are now the
  `ImageDecoder` options of `Crw` instead of `()`.
- The errors for a file without a known signature name the raw dumps of CHDK.
- CR3 sensor data decodes: lossless RAW and lossy C-RAW, in full-frame and cropped modes, and
  the normal picture of a Dual Pixel RAW. RAW burst, and samples of other than 14 bits, are
  `RawError::Unsupported`. Every CR3 used to fail as a malformed file. Damaged sensor data,
  such as planes out of order, is `RawError::Format`, and a file cut short in its sensor data
  is `RawError::Parse`. `is_unsupported()` is false for both. In earlier commits on `master`,
  some damaged data was `Unsupported`.
- `Cr3Metadata` states the image area, the black and white levels, the bit depth, and the
  colour pattern of the file. They were the full size, 0, the highest value, 14, and mostly
  RGGB. `sensor_size` is now the whole sensor with its masked borders, where it
  was the size of the picture on some bodies, and `raw_data_size` is that of the first frame.
- `Cr3File::with_limits` holds a decode to `DecodeLimits`, which are now the
  `ImageDecoder` options of `Cr3` instead of `()`.
- NEF `Compression` 34713 and 6 are no longer handed to the lossless JPEG decoder.
  Small and High Efficiency NEFs, CR2 sRaw and mRaw, compressed Bayer, two-frame, and
  Super CCD RAFs, and layouts without a sample file are `RawError::Unsupported`.
- NEF black levels come from the MakerNote. A file that states none has a level of 0,
  where it used to be 2% of the sample range.
- CR2 black and white levels come from the MakerNote. Black was 0, and white was the
  highest value of the bit depth, which a file that does not state them still gets. White
  is the end of the linear range (ExifTool's `SpecularWhiteLevel`), so samples above it
  are clipped.
- `Cr2File::decode_raw` measures the black level from the masked pixels if the file states
  none, as on the PowerShot G9. The metadata has a level of 0 until then, and afterwards the
  measured one.
- The `active_area` of CR2, NEF, and RAF files is the image area that the file states, and
  developed pictures have that size. They had the size of the sensor, with its masked
  borders. The samples of `decode_raw` still cover the sensor.
- `NefFile::decode_raw` leaves a masked strip at the right edge out of the `active_area` if
  the file states neither an area nor a black level and the samples clearly show one, as on
  the D300. The metadata has the full sensor until then.
- `ImageInfo::default_crop_origin` and `default_crop_size` are set for RAF files.
- A CRW without SensorInfo and a RAF that states no sensor size are refused, where
  both used to report a fixed size.
- A RAF whose sensor data block has a TIFF structure that does not locate the
  samples is refused.
- `is_xtrans_model` and `unpack_raw_16bit` are gone from the RAF decoder: a model
  name does not tell the sensor type.
- `RafFile::with_limits` holds a decode to `DecodeLimits`, which are now the
  `ImageDecoder` options of `Raf` instead of `()`.
- `LjpegDecoder::decode_samples` returns samples in stream order for any component
  count, and `LjpegDecoder::read_frame` reads the frame header alone.

#### Metadata stack

- little_exif → gamut-exif/gamut-icc/gamut-xmp for EXIF, ICC, and XMP
  reading.
  `ExifParser`'s container-format parameter is now the `ExifContainer` enum.
- Codec-side metadata extraction: JPEG (APP1/APP2 via `gamut_jpeg::metadata`),
  PNG (eXIf/iCCP/iTXt via `gamut_png`), AVIF/HEIC (container items) now also
  surface ICC and XMP where the old paths read EXIF alone; the hand-rolled
  JPEG APP1 and PNG eXIf scanners and their `ExifContainer` variants are
  deleted. PNG metadata reads now require the `png-decode`
  feature (previously the bare `exif` feature sufficed).

#### Per-codec migrations (`rawshift-image`)

- **JPEG** → gamut-jpeg (pure Rust, baseline + progressive), replacing
  `zune-jpeg` (CMYK/YCCK conversion bit-identical). Codec id `jpeg/gamut`.
- **PNG** → gamut-png: every colour type and bit
  depth incl. Adam7, 16-bit native; `DecodeOptions::PngZune(ZunePngDecodeConfig)`
  → `DecodeOptions::Png(PngDecodeConfig)` exposing gamut's hostile-input
  resource guards; the `confirm_crc`/`strict` knobs are gone (critical-chunk
  CRCs always enforced). Codec id `png/gamut`.
- **WebP** → gamut-webp, replacing the in-repo
  `libwebp-sys` FFI wrapper with pure-Rust VP8/VP8L and RIFF handling.
  `WebpDecodeConfig` replaces the libwebp-named config type. Codec id `webp/gamut`. EXIF/XMP/ICC now
  flow through gamut-webp and the gamut-metadata bridge, replacing the manual
  WebP EXIF scanner.
- **JPEG XL** → gamut-jxl. Decode replaces `jxl-oxide` (pure Rust);
  `decode_jxl_partial` is removed, so rawshift no longer decodes truncated
  streams; animated and premultiplied-alpha streams are now rejected.
  Codec id `jxl/gamut`.
- **AVIF decode** → gamut-avif, in software, with rawshift-hwdec hardware AV1
  tried first under `hw`/`hw-*`; it replaces the `image` crate's dav1d-backed
  path and needs no system AV1 library.
  `DecodeOptions::AvifImage` → `Avif(AvifDecodeConfig)` (codec id
  `avif/gamut`); new `AvifFile` API and `avif_hw_decode_available()`.
  8-, 10- and 12-bit images, 4:2:0 and 4:4:4, decode with no `hw` feature,
  except streams that use intra block copy or film grain, which gamut's software
  decoder refuses.
  Hardware is offered AV1 Profile 0; a stream it cannot take decodes in
  software, and one it accepts and then fails on is an error.
- **HEIC** → gamut-heic container + rawshift-hwdec hardware HEVC, replacing
  libheif. `DecodeOptions::HeicLibheif` → `Heic(HeicDecodeConfig)` (codec id
  `heic/gamut`); new `HeicFile` API and `heic_hw_decode_available()`.
  Container/metadata/auxiliary enumeration are backend-less; pixel decode
  needs a hardware HEVC decoder (`hw`/`hw-*`) or the system's FFmpeg (`libav`)
  and reports `RawError::HwDecoderUnavailable` without either. 10-bit images are
  presented at 16 bits per sample.
- **DNG** → gamut-dng: uncompressed, Deflate, lossless JPEG,
  and DNG 1.7 JPEG XL (iPhone ProRAW) raw data all decode through gamut. DNG 1.7 JXL raw data reports decoded bit depth 16
  (full-range, reference-SDK semantics).
- **TIFF** → gamut-tiff, replacing the `tiff` crate.
  - Decode covers 1-, 8-, and 16-bit grey, RGB, palette, and CMYK pages, 4-bit
    grey, separate planes, and JPEG (compression 7). Palette pages are newly
    supported. 2- and 32-bit and floating-point pages, and YCbCr ones that are not
    JPEG-compressed, some of which the `tiff` crate read, are now
    `RawError::Unsupported`.
  - Associated alpha is divided out of the colour before it is dropped. So is the
    fourth sample of an RGB page whose `ExtraSamples` is 0 (unspecified) or
    absent, such as an infrared channel: gamut-tiff, like libtiff, takes it for
    associated alpha, where the `tiff` crate left the colour as stored.
  - 16-bit CMYK is converted from its 8-bit rescaling.
  - `TiffDecodeConfig` gains `limits: DecodeLimits`, and metadata reads add ICC,
    XMP, and IPTC to EXIF. Codec id `tiff/gamut`.
- **CR3** boxes are read by gamut-isobmff, from at most the first 16 MiB of the
  file. A CR3 whose `moov` box ends past that is refused; Canon writes it ahead
  of the image data.
- **ARW/CR2/NEF/CR3** IFD walking → gamut-ifd. New numeric `ParseError::MissingTag(u16)`
  replaces the `TiffTag`-typed variant; corrupt top-level value offsets now
  fail at parse instead of on first touch.
- **v1 API finalization** (#37): the option enums are strictly format-keyed —
  `DecodeOptions::WebpLibwebp`/`SvgResvg`/`PpmZune` →
  `WebP`/`Svg`/`Ppm`. Backend names survive only in the config struct names of the
  exception backends (`GifDecodeConfig`, `ResvgDecodeConfig`,
  `ZunePpmDecodeConfig`).

#### gamut 2026-12-25 release

Every gamut requirement moves to the new majors (gamut-core/color/ifd/isobmff
4.0, exif/icc/xmp/metadata 3.0, avif 3.0, dng 2.0, jpeg/png/webp/jxl 1.0, heic
0.3). What callers see, beyond the AVIF and HEIC entries above:

- `Dimensions` and `Rect` can no longer be zero-sized: their fields are read
  through accessors, `Rect::from_coords` returns an `Option`, and
  `Cr3Metadata`'s sizes are `Option`s. A RAW file that declares a zero sensor
  size is refused on open, and `probe_standard_image` reports a zero or
  deferred image size as an error.
- The re-exported colour-primaries type is now named `ColorPrimaries`.
- Codec decoders apply gamut's default resource limits where rawshift sets
  none: PNG refuses more than 32768 pixels on a side or 16384² pixels in all
  unless `PngDecodeConfig` says otherwise.
- PNG decode no longer has a default byte budget. gamut-png 0.1 refused more
  than 64 MiB of decoded samples; the default now admits up to 16384² pixels,
  which is 2 GiB of 16-bit RGBA. Set `PngDecodeConfig::max_image_bytes` when
  decoding untrusted files.
- Subsampled JPEG, WebP and AVIF chroma is interpolated on decode rather than
  repeated, so decoded samples of 4:2:0 images change slightly.
- AVIF and HEIC metadata reads find an ICC profile that follows an `nclx` box.
- `IccProfile::append_to_avif` and `IccError` are removed.
- DNG files without colour calibration (monochrome ones) now open, with the
  colour fields of their metadata `None`.
- `read_standard_image_metadata` reads PNG metadata without decoding pixels.
- *(hwdec)* `StillDecodeRequest` gains `limits: DecodeLimits`, which a backend
  enforces before it allocates a surface.

#### Features & infrastructure

- MSRV raised to 1.92 (required by the gamut dependency pin).
- The five-tier feature hierarchy is consolidated: gamut-backed decode
  features pull their `gamut-*` dependency directly, deleting the
  per-implementation flags of every migrated format. Deleted feature axes:
  `container-embed`, `tiff-parser` (replaced by `ifd-parser` over gamut-ifd),
  `heic-vendored`, and every `*-vendored` linking flag. Retained tier-4
  aliases: `gif-decode-gif`/`svg-decode-resvg`/`ppm-decode-zune` (permanent
  exceptions). The migrated `tiff-decode-tiff`, `webp-decode-libwebp` and
  `webp-encode-libwebp` aliases are removed.
- `--all-features` is no longer a valid build invocation by design: the
  hardware backend pins (`hw-videotoolbox`/`hw-vaapi`/`hw-mediacodec`) are
  mutually exclusive verified feature flags. Use `--features full`.
- `build.rs` shrinks to cfg-alias machinery and feature/target verification
  only (no more bindgen/cc/cmake/pkg-config build-dependency slice).

### Added

- *(hwdec)* `DecodedFrame::signal`: the range and YCbCr matrix an HEVC picture states,
  which the VAAPI and VideoToolbox backends set. `VideoFrame::signal` returns it.
- *(hwdec)* The VAAPI backend decodes 10-bit 4:2:2 HEVC, the format of Sony's HIF photos
  and of some XAVC HS video, where the driver has the Main 4:2:2 10 profile
  ([#147](https://github.com/visualcommons/rawshift/issues/147)). It was `Unavailable`, and
  still is on other drivers. This has not been run on a GPU, nor on a camera file, so with
  `libav` too, such a HEIC goes to FFmpeg first, as every video does. `PixelFormat`
  and `FramePixelFormat` have the new variant `P210` for these frames, and `chroma_subsampling()`.
  A 4:2:0 picture whose SPS turns on range extensions, which its profile does not have, is now
  `Unavailable`. The extensions used to be ignored.
- *(hwdec)* The VAAPI backend refuses monochrome HEVC as `Unavailable`. The HDR gain maps of
  iPhones are coded so, and often alpha and depth images. No VAAPI profile covers it, and an
  AMD GPU gave wrong samples without an error. With `libav`, FFmpeg decodes these. With `hw`
  alone, a HEIC whose alpha image is monochrome no longer decodes, although the alpha is
  dropped afterwards.
- *(hwdec)* The VAAPI backend decodes HEVC with scaling lists, which the original HEIC
  files of many phones and cameras use
  ([#146](https://github.com/visualcommons/rawshift/issues/146)). They were `Unavailable`.
  On an AMD GPU, the colour pictures of an iPhone's HEIC and an x265 stream with lists of its
  own have every sample of FFmpeg's.
- *(image)* HEIC decodes without a GPU, with the new `libav` feature, through FFmpeg 7, 8,
  or 9 where it is installed on a 64-bit linux-gnu system
  ([#154](https://github.com/visualcommons/rawshift/issues/154)). FFmpeg is opened at run
  time by the new crate `rawshift-libav`, and neither linked nor bundled. The feature is
  off by default and part of `full`. With `hw` too, FFmpeg takes the images that the GPU
  does not, such as 4:2:2 ones. `formats::heic_decode_available()` reports whether either
  is there. The reason in `RawError::HwDecoderUnavailable` says what each of them lacks,
  and its message now begins "no hardware decoder available for HEVC, nor a software one".
- `transforms::convert_hdr_to_srgb` tone maps a PQ or HLG `RgbImage` into sRGB, with
  the BT.2390 EETF from gamut-tonemap. `HdrToSrgbOptions` sets the peak luminance of
  the content (default 1000 cd/m²) and the luminance of sRGB white (default
  203 cd/m²). `convert_to_srgb` still refuses such an image.
- *(hwdec)* New `rawshift-hwdec` crate: the workspace's hardware still-frame
  decode boundary (HEVC + AV1) with a safe public API (`HwCodec`,
  `HwBackend`, `CodecConfig`/`StillDecodeRequest`, validated `DecodedFrame`,
  `HwStillDecoder`, `decoder()`/`backend()`/`available_codecs()`), verified
  feature flags (`hw` portable; `videotoolbox`/`vaapi`/`mediacodec`
  `compile_error!` on foreign targets), and all platform FFI confined to it.
- *(hwdec)* VideoToolbox hardware decode backend (macOS/iOS): HEVC
  Main/Main10 and AV1 Profile 0 still pictures to NV12/P010 through
  `VTDecompressionSession`, over the linked system frameworks. HEVC takes its
  `hvcC` parameter sets with the length-prefixed payload passed through
  unchanged; AV1 takes its `av1C` config atom. Availability is probed per
  codec with `VTIsHardwareDecodeSupported`, so `available_codecs()` omits
  `Av1` on hardware without an AV1 decode block (before M3 / A17 Pro) while
  HEVC keeps working. Sessions are hardware-pinned on macOS and retried once
  without that requirement, because Apple's HEVC block refuses pictures below
  roughly 64x64 and HEIF thumbnails are routinely 32x32; the retry follows any
  failure and may decode in software. HEIC and AVIF pixel
  decode in `rawshift-image` work end-to-end on Apple hardware through this
  backend. A picture outside that scope, or one VideoToolbox opens no session
  for, is `HwDecodeError::Unavailable`, so AVIF falls back to software; one past
  the request's `DecodeLimits` is `HwDecodeError::LimitExceeded`. Bindings are
  the `objc2-*` framework crates
  (`default-features = false`); the rationale for generated bindings here and
  a hand-written `sys.rs` for VAAPI is recorded in the crate README.
- *(hwdec)* VAAPI hardware decode backend (linux-gnu): HEVC Main/Main10 and
  AV1 Profile 0 still pictures to NV12/P010, libva dlopen'd at runtime —
  absence of libva or a render node degrades to `decoder() == None`, never a
  link failure. NVIDIA is covered via the `nvidia-vaapi-driver` translation
  layer (see `docs/SUPPORT.md`). HEIC and AVIF pixel decode in
  `rawshift-image` work end-to-end on hardware through this backend.
- *(image)* Uncompressed (`Compression` 1) and lossy (`Compression` 32767, ARW 2)
  Sony ARW files decode, to the same sensor values as LibRaw. A lossy file is
  reported as 14-bit, but single samples can be above its white level; clamp them
  before packing or scaling.
- *(image)* Nikon NEF files with lossless and lossy compression, and with packed 12- and
  14-bit samples, decode to the same sensor values as LibRaw.
- *(image)* Fujifilm RAF files with lossless and lossy compression from X-Trans sensors,
  at 14 bits, decode to the same sensor values as LibRaw, and so do packed 12-bit files
  of the X-A1.
- *(image)* `BitPump::plain` reads data without JPEG byte stuffing. `HuffmanTable::new`
  and `HuffmanTable::symbol` build and read a table outside a JPEG stream.
- *(image)* `ImageMetadata::sony_lens_correction` holds the vignetting, chromatic
  aberration, and distortion arrays of an ARW, with their counts and the mode tags.
  The coefficients are the file's own integers; rawshift does not scale them.
- *(image)* `RawFile::format()` — the detected `RawFormat` of an opened RAW
  file (#37).
- *(image)* `AvifFile` and `HeicFile` container APIs: open / metadata /
  thumbnail / auxiliary (alpha, depth, gain map) enumeration / decode, plus
  the `avif_hw_decode_available()` / `heic_hw_decode_available()` runtime
  probes and `MetadataNamespace::Avif` container facts.
- *(image)* gamut consumed as versioned crates.io dependencies managed in the
  workspace `Cargo.toml` (see the upstream-first policy in `AGENTS.md` and the
  update procedure in the README).
- *(bench)* First codec benches: JPEG, PNG, WebP, and TIFF decode
  on the gamut backends, plus gated HEIC/AVIF hardware-decode benches
  that self-generate fixtures via heif-enc/avifenc and skip cleanly without the
  tools or a GPU (`docs/BENCHMARKS.md` records the results).
- *(examples)* `avif_inspect` example; all examples verified against the
  migrated backends with `--features full`.
- *(examples)* `examples/gallery`, a cross-platform GUI (iced) that decodes images,
  develops RAW files, and shows how the colour of each was handled. Run it with
  `mise run gallery`, or `mise run gallery:headless` for the same without a window. It is a standalone package outside the workspace and is never published.
- *(ci)* Compile-boundary jobs: invalid feature × target combinations must
  fail with the exact `compile_error!` text; `--features full` builds on the
  hosted tier-1 targets.

### Removed

The migration dependency graveyard — all **breaking** where a public API
hung off them:

- *(deps, codecs)* `zune-jpeg`, `zune-png`, `zune-jpegxl`, `jxl-oxide`,
  `jpeg-encoder`, `ravif`, `libaom-sys`, `avif-serialize`, `libheif-rs`,
  `image` (with its dav1d subtree leaving the lockfile), and
  `jpegxl-src`. `zune-core`/`zune-ppm` stay — PPM is a permanent
  exception, as are `gif` and `resvg`. `tiff` is replaced by gamut-tiff, and
  `libwebp-sys` and the in-repo unsafe WebP wrapper are removed in favor of gamut-webp.
- *(deps, metadata/containers)* `little_exif`, `img-parts`, `binrw` — with
  the whole in-repo binrw TIFF layer: the `tiff/` module and its public
  `TiffParser`/`TiffWriter`/`TiffValue`/`TiffTag` API.
- *(build)* The vendored `google/jpegli` submodule (and `.gitmodules`), the
  in-repo libjxl bindgen glue, and the `bindgen`/`cc`/`cmake`/`pkg-config`
  build-dependencies.
- *(image)* `decode_jxl_partial`; the hand-rolled JPEG
  APP1, PNG eXIf, and WebP RIFF EXIF scanners;
  `ExifContainer::Jpeg`/`Png`/`WebP`/`Avif` read paths.

### Fixed

- **AVIF** and **HEIC** images whose only colour box is an ICC profile decode. They
  were `Unsupported`. The YCbCr matrix and range of an AVIF come from its AV1 stream.
  Those of a HEIC come from its HEVC stream, whether a GPU or FFmpeg decodes it. A stream
  that states no matrix, or a reserved one, is BT.601. One that states a matrix rawshift
  does not convert, such as BT.2020 constant luminance, is `Unsupported`.
- A full-range **HEIC** without an `nclx` box keeps its contrast. Its samples were
  read as limited range.
- **CR2** lays components out along the row and puts slices side by side. Files
  with two components decode, a missing `ImageWidth` no longer makes the preview
  the raw image, and the size and bit depth come from the JPEG frame. The colour
  pattern comes from the file, so an EOS 5D Mark II no longer has wrong colours.
- **CRW** files open: the header length was taken for a type field that
  had to be 1. The camera, sensor size, and image area come from the file.
- **RAF** reads the sensor data block instead of the RAF directory, as
  little-endian unless the block says otherwise. The sensor size, black level, and
  X-Trans layout come from the file and not from the preview or the model name.
- `XTransPattern::standard` returns a real X-Trans layout, with 8 red, 20 green, and
  8 blue cells. It returned one that no sensor has, so an image without a pattern
  came out of the X-Trans demosaicers in wrong colours.
- `DemosaicMethod::Auto` uses an X-Trans algorithm for an image with an X-Trans
  pattern, where it always used AMaZE. An X-Trans algorithm refuses an image without
  a pattern with the new `DemosaicError::MissingXTransPattern`; it assumed
  `XTransPattern::standard`.
- `Demosaic::demosaic` returns a `Result` (**breaking**) and no longer panics. RAW
  processing and `CfaTransform::apply` report a failure as `ProcessingError::Demosaic`.
  An active area that reaches past the sensor is such a failure, for every algorithm.
- RAW processing no longer clips highlights with AMaZE, which is the default, LMMSE,
  RCD, or an X-Trans algorithm. They clamped 16-bit samples to the white level of the
  sensor, so a 14-bit image lost everything above a quarter of the range.
- White balance and bad pixel correction on RAW data follow the X-Trans pattern of an
  image that has one. They took the sites of a Bayer sensor, which put the gains on
  the wrong colours and compared sites of different colours.
- Bilinear demosaicing no longer mixes masked pixels into the edge of a picture whose
  active area is smaller than the sensor.
- Bilinear demosaicing keeps the colour of the outermost pixels of the sensor. It
  darkened the last row and column and tinted the first ones.
- AMaZE, LMMSE, and RCD demosaicing keep the colour of the pixels near the edge of the
  active area. They took sites of another colour for the ones outside it.
- **NEF** unpacked samples use the byte order of the file.
- A lossless JPEG with a truncated header is an error and no longer a panic.
- A lossless JPEG whose Huffman table holds a difference category above 16 is an
  error, and a scan that ends inside a difference reads zeros. Both could panic,
  from an ARW or CR2, in a build with overflow checks. `LjpegDecoder::decode` reads
  category 16 as T.81 defines it, with no further bits.
- `BitPump::peek` and `get_bits` return the bits left, padded with zeros, for a read
  past the end of the data. They could return consumed bits above the ones asked for,
  and a 32-bit read with none left panicked in a build with overflow checks.
- `BitPump` stops at an EOI marker for good. A later read took the marker's second
  byte, and the bytes after it, as data.
- The synthesised sRGB ICC profile's `desc` element was a malformed
  `textDescriptionType`; the gamut-icc-built profile is spec-valid (pinned by
  a test parsing back colorants and TRC).
- Serialising empty/degenerate EXIF metadata no longer panics: gamut-exif
  emits a valid empty-IFD TIFF stream where little_exif panicked on this
  input.
- HEIC files with the major brand `heix` (10-bit or 4:2:2, such as Sony's `.HIF`) or
  `heim` are detected. A file with the major brand `mif1` is HEIC or AVIF according to
  its compatible brands, where it was always taken for AVIF. HEIC is detected in a
  build without `heic-decode` too: it can be probed, and decoding it is
  `RawError::Unsupported`.
- `probe_standard_image` reports the size of the primary image of an **AVIF** or
  **HEIC**. It took the largest `ispe` found anywhere in the file, so picture data or a
  vendor's box that held those four bytes gave a wrong size, and so did an image larger
  than the primary one. The probe now needs the whole file, and a container that
  the decoders refuse as malformed is an error.
- `CFAPattern` is now also accepted from UNDEFINED-typed IFD fields
  (previously BYTE only, silently defaulting to RGGB).

## [0.1.1](https://github.com/visualcommons/rawshift/compare/v0.1.0...v0.1.1) - 2026-05-29

### Added

- *(image)* add libjxl as an optional JPEG XL encoder backend

### Other

- move format and feature docs to per-crate READMEs
- add the per-crate README files

## [0.1.0](https://github.com/visualcommons/rawshift/releases/tag/v0.1.0) - 2026-05-29

Initial release.

### Added

- Cargo workspace layout: the `rawshift` facade crate plus `rawshift-core`
  (shared geometry, pixel, and metadata types), `rawshift-image` (still-image
  decoding, RAW processing, and encoding), and a `rawshift-video` placeholder.
- Still-image decoding with explicit, per-implementation decoder backend
  selection and configuration.
- PPM / Netpbm support via `zune-ppm`.
- HEIC / HEIF decode support via libheif.
- Layered RAW feature flags organized into a decode / encode / tier hierarchy.

### Build

- Workspace MSRV set to 1.90.0.
- Workspace-aware `justfile`, CI matrix, and lefthook pre-commit/pre-push hooks.
