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
//! # Not covered
//!
//! Matroska states display rotation in `Video/Projection` and colour in
//! `Video/Colour`. The backend surfaces neither, so every track reports
//! [`Rotation::None`](rawshift_video_core::Rotation::None) and
//! [`CicpColor::UNSPECIFIED`](rawshift_video_core::CicpColor::UNSPECIFIED),
//! whatever the file says. Decoded HEVC frames take their range and matrix from
//! the bitstream where it states them.
//!
//! Seeking follows the backend, which differs from
//! [`Demuxer::seek`](rawshift_video_core::Demuxer::seek) in two ways. It lands
//! on the packet that covers the requested time, which need not be a random
//! access point, and it fails once the end of the file has been read.
//!
//! The backend does not name ProRes either, so such a track is listed as a data
//! track.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod bridge;
mod demux;
mod keyframe;
mod sniff;

pub use demux::MatroskaDemuxer;
pub use sniff::{Matroska, detect};
