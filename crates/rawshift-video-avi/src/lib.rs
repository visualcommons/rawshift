//! AVI support for rawshift.
//!
//! The container is small and has no maintained Rust reader, so rawshift owns
//! this one: the RIFF chunks, the stream headers, and both kinds of index. It
//! reads OpenDML files, which go past 2 GB, and recordings that were cut short,
//! whose chunks it finds by walking the file.
//!
//! # Times
//!
//! An AVI has no timestamps. Every chunk of a stream follows the one before it,
//! in the order of storage. That gives each packet its `dts`. For a codec that
//! can store frames in another order than it shows them, such as H.264 or
//! MPEG-4, nothing in the file says when a frame is shown, so its `pts` is `None`.
//! [`Demuxer::seek`](rawshift_video_core::Demuxer::seek) counts in the order of
//! storage as well.
//!
//! # Not covered
//!
//! - H.264 and HEVC are normally stored with start codes and without a
//!   configuration record. The packets come out as they are stored, and the
//!   track has an empty
//!   [`CodecConfig`](rawshift_video_core::CodecConfig).
//! - A file without a usable index does not say which frames are keyframes. For
//!   a codec whose frames depend on each other, only the first frame counts as
//!   one then.
//! - Palette changes in the middle of a stream are skipped, and the audio inside
//!   a type 1 DV stream is not split off. Such a stream is listed as a data track.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod demux;
mod header;
mod index;
mod riff;
mod sniff;

pub use demux::AviDemuxer;
pub use sniff::Avi;
