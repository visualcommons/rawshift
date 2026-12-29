//! MXF support for rawshift.
//!
//! The Material Exchange Format, SMPTE ST 377-1, is what broadcast cameras
//! record and editing systems exchange. No maintained Rust crate reads it, so
//! rawshift owns this reader: the KLV items, the partitions, the header metadata,
//! and the index tables.
//!
//! It reads files with one element per frame, such as the OP1a files that cameras
//! write, and files with one element per track, such as the OP-Atom files of Avid
//! systems. A recording that was never finished is read up to where it ends.
//!
//! # Times
//!
//! Times count from the first frame that is stored. The index table says in what
//! order frames are shown. Where it does not, the bitstream of H.264 and HEVC does.
//! For another stream that may reorder them, `pts` is `None`. PCM sound counts
//! samples, and every other track counts frames.
//!
//! # H.264 and HEVC
//!
//! Both are stored with start codes and without a configuration record.
//! [`NalStream`](rawshift_video_core::NalStream) gives the packets lengths, and
//! builds the record from the first parameter sets. The frames themselves, and not
//! the index, tell which are keyframes.
//!
//! # Not covered
//!
//! - H.264 without parameter sets, as some AVC-Intra cameras record it, has an empty
//!   [`CodecConfig`](rawshift_video_core::CodecConfig). Its packets come out as they
//!   are stored, and decoders refuse the track.
//! - Codecs are named by registered labels and not by a four-character code, so
//!   [`VideoTrack::fourcc`](rawshift_video_core::VideoTrack::fourcc) is `None`,
//!   except that the label of a ProRes track gives the code of its profile.
//! - Edits. The material package can present the essence from another point than
//!   its start, or join essence of several files.
//! - Timecode tracks, which have no packets, and encrypted essence.
//! - Files with bytes before the first partition, which the standard allows.
//! - Several tracks in one essence container that are stored in one piece each.
//!   Opening such a file is an error.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod demux;
mod header;
mod index;
mod klv;
mod labels;
mod partition;
mod sniff;

pub use demux::MxfDemuxer;
pub use sniff::Mxf;
