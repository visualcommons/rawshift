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
//! in the order of storage. That gives each packet its `dts`. The bitstream of
//! H.264 and HEVC says in what order the frames are shown, which gives the `pts`.
//! It starts at 0, so a `dts` can be later than the `pts`. For another codec that
//! can store frames in another order than it shows them, such as MPEG-4, the `pts`
//! is `None`, and [`Demuxer::seek`](rawshift_video_core::Demuxer::seek) counts in
//! the order of storage.
//!
//! # H.264 and HEVC
//!
//! Both are normally stored with start codes and without a configuration record.
//! [`NalStream`](rawshift_video_core::NalStream) gives the packets lengths, and
//! builds the record from the first parameter sets. The frames themselves, and not
//! the index, tell which are keyframes.
//!
//! # Not covered
//!
//! - H.264 and HEVC streams without parameter sets have an empty
//!   [`CodecConfig`](rawshift_video_core::CodecConfig). Their packets come out as
//!   they are stored, and decoders refuse the track.
//! - A file without a usable index does not say which frames are keyframes. For
//!   another codec whose frames depend on each other, only the first frame counts
//!   as one then.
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
