//! Matroska and WebM support for rawshift.
//!
//! Backed by `symphonia-format-mkv` — MPL-2.0, pure Rust, no build script —
//! which maps `V_MPEG4/ISO/AVC` and `V_MPEGH/ISO/HEVC` tracks and surfaces
//! their `CodecPrivate` as codec extra data. That `CodecPrivate` holds the
//! same `avcC`/`hvcC` records MP4 carries, so decoders take the same input
//! from either container.
//!
//! Random access points are read from the bitstream, for H.264, HEVC, AV1, and
//! VP9, because the backend drops the container's keyframe mark. No symphonia
//! type appears in the public API.
//!
//! A seek lands on the last random access point at or before the request, as in
//! MP4. The backend lands on any packet, so rawshift reads from there or from
//! further back to find it, and a seek costs a read of about the distance to
//! that point, a few times over. A video codec other than those four has no
//! recognisable keyframes, so a seek lands on its last packet in time.
//!
//! The backend gives packets the wrong time after a jump to a cue that names a
//! block inside its cluster, as ffmpeg and mkvmerge write them. Opening a file
//! therefore reads the cues once more and hides the names of those blocks, so
//! that the backend reads the cluster from its start.
//!
//! Display rotation and colour come from `Video/Projection` and `Video/Colour`, which the
//! backend does not surface, so rawshift reads them in the same pass. A track without them
//! reports [`Rotation::None`](rawshift_video_core::Rotation::None) and
//! [`CicpColor::UNSPECIFIED`](rawshift_video_core::CicpColor::UNSPECIFIED).
//!
//! # Not covered
//!
//! Spherical projections, mirrored pictures, and turns that are not a quarter one report no
//! rotation. Mastering display and light level metadata is not read.
//!
//! The backend does not name ProRes, so such a track is listed as a data
//! track. Its [`codec_id`](rawshift_video_core::OtherTrack::codec_id) tells what it is.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod bridge;
mod cues;
mod demux;
mod keyframe;
mod sniff;

pub use demux::MatroskaDemuxer;
pub use sniff::{Matroska, detect};
