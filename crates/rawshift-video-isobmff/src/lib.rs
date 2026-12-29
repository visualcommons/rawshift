//! MP4, M4V and QuickTime (MOV) support for rawshift.
//!
//! The box layer is `mp4-atom` — MIT, pure Rust, no build script, so it
//! compiles on every target in `docs/SUPPORT.md`. It performs no
//! interpretation, so rawshift owns the parts that give a container meaning:
//! the sample index reconstructed from the `stbl` tables and the `moof`
//! fragments, the track model, and the demux and seek semantics.
//!
//! gamut's charter excludes video, so this is a direct dependency rather than
//! an upstream ask; see "Video is outside gamut's charter" in `AGENTS.md`.
//!
//! # Why not an off-the-shelf demuxer
//!
//! This crate first used `symphonia-format-isomp4`, which is audio-first and
//! caps the `hvcC` configuration record at 1 KB. Real HEVC records are 2–3 KB,
//! so **every HEVC MP4 and MOV failed to open** — that is XAVC HS and default
//! iPhone video, the two highest-priority formats on rawshift's roadmap. It
//! also hides the `tkhd` matrix (and so rotation), the `colr` box (and so all
//! colour signalling), the sync-sample table, and ProRes-shaped sample
//! entries. Owning the sample index on a box-level library costs a few hundred
//! lines and removes all five limitations at once.
//!
//! # Fragmented files
//!
//! Fragmented MP4 is read like any other: the samples of its `moof` atoms follow
//! those of the `stbl` tables. That covers recordings written to survive an
//! interruption, and DASH or CMAF streams whose segments are joined to their
//! initialization segment in one file. A file cut short yields the fragments
//! that are complete. A media segment on its own has no `moov`, and so does not
//! open.
//!
//! # Damaged files
//!
//! `mp4-atom` decodes every atom it knows, at any depth, and some of them let a
//! small file fill the memory or the stack, which aborts the process. So it is
//! given only the atoms of the `moov` that rawshift uses, each where the format
//! has it, and with no more entries than it has bytes for.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod allow;
mod aperture;
mod demux;
mod index;
mod movie;
mod quicktime;
mod sniff;

pub use demux::IsoBmffDemuxer;
pub use sniff::{IsoBmff, detect};
