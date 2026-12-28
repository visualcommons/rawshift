//! Video decoding and metadata for [rawshift].
//!
//! The video counterpart to `rawshift-image`: a feature facade over the
//! container and decoder crates, plus the entry points that tie them together.
//!
//! ```no_run
//! use rawshift_video::{VideoFile, Track};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut file = VideoFile::open(std::fs::File::open("clip.mp4")?)?;
//!
//! println!("{}, {:?}", file.container(), file.metadata().container.duration);
//! for track in file.video_tracks() {
//!     if let Some(size) = track.dimensions {
//!         println!("{} {}x{}", track.codec, size.width(), size.height());
//!     }
//! }
//!
//! // Decoding needs FFmpeg or a hardware backend; everything above does not.
//! if let Some(frame) = file.thumbnail()? {
//!     println!("{}x{}", frame.width(), frame.height());
//! }
//! # Ok(()) }
//! ```
//!
//! # What works without a decoder
//!
//! Container parsing, track enumeration, the timeline, packet access and
//! metadata work on **every** target in `docs/SUPPORT.md`, including `wasm32`
//! and `musl` where nothing can decode. Only frame decode needs a backend;
//! without one it reports [`VideoError::HwDecoderUnavailable`], which
//! [`decode_available`] lets a caller check up front.
//!
//! # Decoding every frame
//!
//! ```no_run
//! use rawshift_video::prelude::*;
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut file = VideoFile::open(std::fs::File::open("clip.mp4")?)?;
//! let track = file.primary_video_track().ok_or("no video")?.id;
//! let mut decoder = file.decoder(track)?;
//! while let Some(packet) = file.next_packet()? {
//!     if packet.track == track {
//!         decoder.send_packet(&packet)?;
//!         while let Some(frame) = decoder.receive_frame()? {
//!             println!("{:?}: {:?}", frame.pts(), frame.format());
//!         }
//!     }
//! }
//! decoder.flush()?;
//! while let Some(frame) = decoder.receive_frame()? {
//!     println!("{:?}: {:?}", frame.pts(), frame.format());
//! }
//! # Ok(()) }
//! ```
//!
//! Frames come out in display order. One with a negative `pts` is before the
//! start of the presentation, as the file's edit list has it, and is not meant
//! to be shown. To reach a time, [`seek`](VideoFile::seek) to it,
//! [`reset`](VideoDecoder::reset) the decoder, and drop the frames before it.
//!
//! # Features
//!
//! - **Bundles** — `video` (every container and codec), `full` (adds `hw` and
//!   `libav`).
//! - **Containers** — `mp4` (MP4/M4V/QuickTime), `mkv` (Matroska/WebM), `avi`,
//!   `mxf`.
//! - **Codecs** — `h264`, `hevc`, `av1`, `vp9`, `prores`.
//! - **Backends** — `libav` (the FFmpeg installed on a Linux system; the only one
//!   that decodes complete streams, and the only one for `av1`, `vp9`, and
//!   `prores`), `hw`
//!   (portable), `hw-vaapi` / `hw-videotoolbox` / `hw-mediacodec` (pinned; these
//!   fail to compile off-target by design).
//! - **Device aliases** — `xavc-hs`, `xavc-s`.
//!
//! A container feature without a codec feature is a valid
//! metadata-and-timeline build, the same shape as `heic` without `hw` or
//! `libav` on the image side.
//!
//! [rawshift]: https://github.com/visualcommons/rawshift

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decoder;
mod file;

pub mod prelude;

pub use file::{VideoFile, VideoProbe, VideoSource, detect_container};

// The vocabulary is re-exported wholesale: callers work in these types, and
// making them reach for `rawshift-video-core` would be a papercut with no
// benefit.
pub use rawshift_video_core::{
    AudioCodecId, AudioTrack, ChromaSubsampling, CicpColor, CodecConfig, ColorRange, ContainerId,
    ContainerMetadata, DecodeLimits, Demuxer, FourCc, FrameDesc, FramePixelFormat,
    MatrixCoefficients, Packet, Plane, Rotation, SeekMode, SeekTo, Track, TrackId, TrackKind,
    VideoCodecId, VideoDecoder, VideoDecoderFactory, VideoError, VideoFrame, VideoMetadata,
    VideoResult, VideoTrack,
};

use rawshift_core::CodecInfo;
use rawshift_video_core::DecoderRegistry;

/// The decoder backends compiled into this build, in priority order.
///
/// Built once: the set is fixed at compile time, and each factory's
/// `supports()` answers the per-machine question on every call anyway.
fn registry() -> &'static DecoderRegistry {
    use std::sync::OnceLock;
    static REGISTRY: OnceLock<DecoderRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        #[allow(unused_mut)]
        let mut registry = DecoderRegistry::new();
        // `dep:` optional dependencies create no implicit feature, so this
        // keys off the direction features that pull the crate in.
        // FFmpeg goes first: it decodes every frame and is compared with a
        // reference, where the hardware paths decode keyframes only. The
        // H.264 one has not been run on a device.
        #[cfg(feature = "libav")]
        rawshift_video_libav::register(&mut registry);
        #[cfg(any(feature = "h264-decode", feature = "hevc-decode"))]
        rawshift_video_hwdec::register(&mut registry);
        registry
    })
}

/// Every decoder compiled into this build.
///
/// Reports what was *compiled in*, not what this machine can run — ask
/// [`decode_available`] for that. Mirrors `rawshift_image::available_decoders`.
#[must_use]
pub fn available_decoders() -> Vec<CodecInfo> {
    registry()
        .factories()
        .iter()
        .map(|f| CodecInfo {
            id: f.id(),
            // FFmpeg and the platform APIs have versions of their own at run
            // time, which the seam does not surface; the crate version is the honest
            // stand-in and matches how the image registry handles pure-Rust
            // backends.
            version: env!("CARGO_PKG_VERSION").to_string(),
        })
        .collect()
}

/// Whether a decoder for `codec` can actually run on this machine right now.
///
/// False when no decoder was compiled in **and** when one was but no backend
/// is usable — a caller that only needs to know "will decoding work" should
/// ask this rather than inspecting features. Mirrors the image side's
/// `heic_decode_available()`.
///
/// A single track can still be one that no backend takes, for example at a bit
/// depth that none decodes.
#[must_use]
pub fn decode_available(codec: VideoCodecId) -> bool {
    registry().supports(&probe_track(codec))
}

/// Whether a hardware decoder for `codec` can run on this machine right now.
///
/// As [`decode_available`], without FFmpeg. Mirrors the image side's
/// `heic_hw_decode_available()` / `avif_hw_decode_available()`.
#[must_use]
pub fn hw_decode_available(codec: VideoCodecId) -> bool {
    #[allow(unused_mut)]
    let mut hardware = DecoderRegistry::new();
    #[cfg(any(feature = "h264-decode", feature = "hevc-decode"))]
    rawshift_video_hwdec::register(&mut hardware);
    hardware.supports(&probe_track(codec))
}

/// A minimal track used only to ask a factory whether it could decode this
/// codec on this machine.
fn probe_track(codec: VideoCodecId) -> VideoTrack {
    let mut track = VideoTrack::new(
        TrackId::new(0),
        codec,
        rawshift_core::Dimensions::new(1920, 1080).ok(),
        rawshift_core::metadata::URational::new(1, 1000),
    );
    // Factories refuse a track with no configuration record, since no session
    // could be opened for it. A non-empty placeholder asks the question this
    // function actually means: "is there a backend for this codec".
    track.codec_config = CodecConfig::new(vec![0u8; 32]);
    track
}

#[cfg(all(
    test,
    feature = "libav",
    feature = "h264-decode",
    feature = "hevc-decode"
))]
mod tests {
    use super::*;

    /// The registry opens the first factory that supports a track. The hardware must not
    /// come before a decoder that takes every frame.
    #[test]
    fn ffmpeg_is_offered_a_track_before_the_hardware() {
        let decoders = available_decoders();
        let position = |id: &str| {
            decoders
                .iter()
                .position(|decoder| decoder.id.id == id)
                .unwrap_or_else(|| panic!("{id} is compiled in"))
        };
        assert!(position("h264/libav") < position("h264/hwdec"));
        assert!(position("hevc/libav") < position("hevc/hwdec"));
    }
}
