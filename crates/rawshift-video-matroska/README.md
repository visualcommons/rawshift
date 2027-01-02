# rawshift-video-matroska

Matroska and WebM support for
[rawshift](https://github.com/visualcommons/rawshift).

Backed by [`symphonia-format-mkv`](https://crates.io/crates/symphonia-format-mkv)
(MPL-2.0, pure Rust, no build script), which maps `V_MPEG4/ISO/AVC` and
`V_MPEGH/ISO/HEVC` tracks and surfaces their `CodecPrivate` — the same `avcC`
and `hvcC` records MP4 carries — as codec extra data.

Random access points are read from the bitstream, for H.264, HEVC, AV1, and VP9,
because the backend drops the container's keyframe mark. No symphonia type
appears in the public API.

The frame rate of a track comes from its `DefaultDuration`, which counts whole nanoseconds. One
less than a nanosecond off a whole rate, or off 1000/1001 of one, is read as that rate, so
33366667 is 30000/1001. A track that states none, as is common with a variable rate, reports none.

Every track has its `CodecID` in `codec_id`, as the file has it, such as `V_VP9`. That includes
the tracks of codecs that the backend does not name, which are listed as data tracks. A
terminating NUL and what follows it are left out. One that is empty, not UTF-8, or in more than 128
bytes is reported as none.

The clean aperture, the part of the picture that a file asks to show, comes from the four
`PixelCrop` elements of a video track. It is in `VideoTrack::clean_aperture`, as a rectangle in
pixels of the coded picture, before `DisplayWidth` and `DisplayHeight` stretch it. rawshift does
not crop decoded frames to it, where the `ffmpeg` command line does. An edge at an odd position
falls inside a sample of subsampled chroma, so an exact crop needs RGB, or upsampled chroma. It is
none for a track that crops nothing, and for one that leaves nothing of the picture. Where the
`Video` element is damaged or has no stated size, it is none too, and the rest of the track is read
as before.

The display rotation comes from the roll of the track's `Projection` element, which counts
counter-clockwise, where `VideoTrack::rotation` counts clockwise. A roll more than 0.1 degrees off a
quarter turn reports no rotation, and so does a picture that is spherical, mirrored, or turned out
of its plane.

The colour in `VideoTrack::color` is that of the `Colour` element: primaries, transfer, matrix, and
range. What the element does not state is unspecified, and only a range stated as full is full.
Decoded frames take their range and matrix from the bitstream where it states them, and from here
where it does not. Damage inside the `Colour` or the `Projection` element loses that element alone.
One without a stated size loses all that is read of the `Video` element, as above.

A seek lands on the last random access point at or before the request. The file
index does not name it reliably, so rawshift reads the packets before the request
to find it, a few times over when keyframes are far apart. After nine such steps, 36 hours
back, it starts at the first packet. So one seek reads at most about 12 times the length of the
file.

## Not covered

Spherical projections, and mastering display and light level metadata.

Keyframes of other video codecs, such as VP8. A seek on such a track lands on the
last packet at or before the request, which need not be a keyframe.

## Known limits

In a damaged file, one or more bytes of a packet can change from 0xf0 to 0xec without an error.
rawshift hides the positions of blocks in the cues from the backend, which misreads them, and
damage in front of the clusters can make packet data look like such positions. This is very rare.
A simpler rule that rules it out would stop damaged files that play now from playing.

## License

Licensed under [MPL-2.0](../../LICENSE).
