# rawshift-video-isobmff

MP4, M4V and QuickTime (MOV) support for
[rawshift](https://github.com/visualcommons/rawshift).

The box layer is [`mp4-atom`](https://crates.io/crates/mp4-atom) (MIT, pure
Rust, no build script). It performs no interpretation, so this crate owns the
parts that give a container meaning: the sample index reconstructed from the
`stbl` tables and the `moof` fragments, the track model, and the demux and seek semantics.

## Why not an off-the-shelf demuxer

This crate first used `symphonia-format-isomp4`, which is audio-first and caps
the `hvcC` configuration record at 1 KB. Real HEVC records are 2–3 KB, so
**every HEVC MP4 and MOV failed to open** — that is XAVC HS and default iPhone
video, the two highest-priority formats on rawshift's roadmap. It also hides
the `tkhd` matrix (and so rotation), the `colr` box (and so all colour
signalling), the sync-sample table, and ProRes-shaped sample entries.

Owning the sample index on a box-level library costs a few hundred lines and
removes all five limitations at once. Matroska keeps its symphonia backend,
which has none of these problems.

## What it reads

`ftyp` brands, the `mvhd` timescale and times, per-track `tkhd` rotation,
`mdhd` timescale and language, the `stsd` sample entry (including `colr`
colour signalling and the `avcC`/`hvcC` record a decoder needs, and for ProRes the coded size), the full
`stbl` sample tables, and the `elst` presentation shift — without which every
timestamp is offset by the encoder's reorder delay and disagrees with every
other tool.

The local time of recording that Apple devices write, with its UTC offset, comes from the
QuickTime metadata key `com.apple.quicktime.creationdate`, in MOV and MP4. It is in
`VideoMetadata::common.datetime`: `datetime_original` as `2023:07:14 21:03:11`, `offset_time`
as `+02:00`, and `subsec_time` as the digits of a fraction of a second. The last two are `None`
where the file does not state them. The time of the `mvhd` atom, which is in UTC, stays in
`VideoMetadata::container.creation_time`. A value that is malformed, zero, or impossible is no
value. Only the metadata of the movie counts, not that of a track.

The identifier that the video of a Live Photo shares with its still comes from the key
`com.apple.quicktime.content.identifier` in the same place. It is in
`VideoMetadata::common.content_identifier`, the field that a still has too. Where a file states
either key more than once, the first valid value counts.

The clean aperture, the part of the picture that a file asks to show, comes from the `clap` atom
of the first sample entry, where MP4 and QuickTime have it in the same form. It is in
`VideoTrack::clean_aperture`, as a rectangle in pixels of the coded picture, before rotation and
before pixels that are not square are stretched. rawshift does not crop decoded frames to it, where
the `ffmpeg` command line does. An edge at an odd position falls inside a sample of subsampled
chroma, so an exact crop needs RGB, or upsampled chroma. An aperture that covers the whole picture
is reported too. One that is damaged, not in whole pixels, or not inside the picture is none, and
so is one for a picture of another size than the track reports. FFmpeg rounds one that is not in
whole pixels. A sample entry has one `clap` atom at most. Of more, the first counts, where FFmpeg
takes the last. The `clef` atom of QuickTime's `tapt`, which states a size only, is not read.

The frame rate is the average over the track, from the durations of its samples in `stts` and in
the fragments. The last sample does not count, because no frame follows it and writers give it
other durations. Samples that last no time do not count either. So 30000/1001 comes out as that,
and a variable rate as its average. Edit lists and gaps between fragments do not change it. A
timescale that cannot express the rate, such as 1000 for 30000/1001, gives an average close to it.
`ffprobe` counts the last sample in its `avg_frame_rate`, so it differs where that one has another
duration.

A seek lands on a sync sample at or before the request. Muxers also mark pictures that
decoding cannot start on, such as the start of a gradual refresh, so for H.264 and HEVC the
coded picture has to confirm the mark. Every ProRes frame counts as one, whatever the file
says. Other codecs take the word of the file.

One seek reads at most 4096 of those samples, and 256 MiB or the length of the file, whichever
is less, for all tracks together. Samples can overlap, so a crafted file could otherwise make it
read any amount. Past the bound, the seek lands on the first sample of the track. Decoding from
there is exact as well, and only takes longer.

Samples are read on demand, so opening a file costs only its headers however
large the media is.

Uncompressed audio, which cameras often record, counts every audio frame as a
sample. Those are indexed and delivered in packets of up to 4096 audio frames.

Fragmented MP4 (`mvex`/`moof`) is read too: recordings written to survive an
interruption, and DASH or CMAF streams whose segments are joined to their
initialization segment in one file. Opening one visits the header of every
fragment. The duration and frame count are those of the fragments found, and a
file cut short yields the samples that are complete.

## Damaged files

`mp4-atom` decodes every atom it knows, at any depth. With some of them, a file of a few hundred
bytes can fill the memory or the stack, which aborts the process. So `mp4-atom` gets only the
atoms of the `moov` that are listed in `src/allow.rs`: those rawshift uses, and `dref`, which
`mp4-atom` requires. Each has to be where the format has it, and a table has to be as long as the
number of its entries demands.

Damage inside any other atom does not keep a file from opening, if the size of that atom itself is
right. That includes metadata, sample entries of audio and text, of which only the type is read,
and every sample entry after the first one of a track. A `moov` with an atom that does not fit into
the one around it, or with a damaged table that rawshift uses, does not open.

## Not covered

A DASH or CMAF media segment on its own does not open, because the `moov` that
describes its tracks is in another file. Encrypted samples are delivered as they
are stored.

## License

Licensed under [MPL-2.0](../../LICENSE).
