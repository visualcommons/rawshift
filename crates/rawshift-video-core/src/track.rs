//! The track model: what a file contains, before any of it is decoded.
//!
//! Every field here comes from the container's headers, so a full track list
//! is available on any target with no decoder at all — see the "Behavior
//! without a hardware decoder" section of `docs/SUPPORT.md`.

use std::fmt;
use std::time::Duration;

use gamut_color::{
    ChromaSubsampling, ColorPrimaries, ColorRange, MatrixCoefficients, TransferCharacteristics,
};
use rawshift_core::metadata::URational;
use rawshift_core::{BitDepth, ColorDescription, Dimensions, Rect};

use crate::id::{AudioCodecId, FourCc, TrackId, TrackKind, VideoCodecId};

/// The codec configuration record a track carries out of band.
///
/// For ISOBMFF this is the `avcC` or `hvcC` box *body* from the sample entry;
/// for Matroska it is `CodecPrivate`, which holds the same records. It carries
/// the parameter sets (SPS/PPS, and VPS for HEVC) and the NAL length-prefix
/// width every packet of the track uses, so a decoder cannot be opened without
/// it.
///
/// Deliberately opaque: the bytes are a codec-defined structure, and rawshift
/// exposes them rather than a parsed form so that the parsed form stays an
/// implementation detail of whichever decoder consumes it.
#[derive(Clone, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CodecConfig(Vec<u8>);

impl CodecConfig {
    /// Wrap a configuration record body.
    #[must_use]
    pub const fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// The record body.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// The bit depth and chroma subsampling the record states for `codec`.
    ///
    /// Read from fixed fields of the `hvcC`, `avcC`, and `av1C` records; no
    /// parameter set is parsed. `None` when the record is short, states a
    /// depth rawshift does not name, belongs to another codec, or is an
    /// `avcC` of a High profile without the extension that carries these
    /// fields.
    #[must_use]
    pub fn sample_format(&self, codec: VideoCodecId) -> Option<(BitDepth, ChromaSubsampling)> {
        // `chroma_format_idc`, as both H.264 and HEVC number it.
        let chroma = |idc: u8| match idc & 0b11 {
            0 => ChromaSubsampling::Cs400,
            1 => ChromaSubsampling::Cs420,
            2 => ChromaSubsampling::Cs422,
            _ => ChromaSubsampling::Cs444,
        };
        let depth = |minus8: u8| BitDepth::from_bits(u32::from(minus8 & 0b111) + 8);
        let record = &self.0;

        match codec {
            // ISO/IEC 14496-15 §8.3.3.1.2.
            VideoCodecId::Hevc => Some((depth(*record.get(17)?)?, chroma(*record.get(16)?))),
            // ISO/IEC 14496-15 §5.3.3.1.2.
            VideoCodecId::H264 => {
                // Baseline, Main, and Extended allow only this format, and
                // their records state none.
                if matches!(record.get(1)?, 66 | 77 | 88) {
                    return Some((BitDepth::Eight, ChromaSubsampling::Cs420));
                }
                // The extension follows the SPS and PPS lists.
                let mut at = 5;
                for count_mask in [0x1f, 0xff] {
                    let count = record.get(at)? & count_mask;
                    at += 1;
                    for _ in 0..count {
                        let length = record.get(at..at + 2)?;
                        at += 2 + usize::from(u16::from_be_bytes([length[0], length[1]]));
                    }
                }
                Some((depth(*record.get(at + 1)?)?, chroma(*record.get(at)?)))
            }
            // AV1 Codec ISO Media File Format Binding §2.3.3.
            VideoCodecId::Av1 => {
                let flags = *record.get(2)?;
                let set = |bit: u8| flags & bit != 0;
                let depth = match (set(0x40), set(0x20)) {
                    (false, _) => BitDepth::Eight,
                    (true, false) => BitDepth::Ten,
                    (true, true) => BitDepth::Twelve,
                };
                let chroma = match (set(0x10), set(0x08), set(0x04)) {
                    (true, ..) => ChromaSubsampling::Cs400,
                    (_, true, true) => ChromaSubsampling::Cs420,
                    (_, true, false) => ChromaSubsampling::Cs422,
                    (_, false, _) => ChromaSubsampling::Cs444,
                };
                Some((depth, chroma))
            }
            _ => None,
        }
    }

    /// Whether the track carried no configuration record.
    ///
    /// Legal in some containers and for some codecs, but H.264 and HEVC
    /// tracks without one cannot be decoded: there are no parameter sets and
    /// no length-prefix width.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for CodecConfig {
    /// Prints the length rather than the bytes — a configuration record is
    /// tens to hundreds of opaque bytes and dumping it buries every other
    /// field of a `{:?}`-printed track.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CodecConfig({} bytes)", self.0.len())
    }
}

/// Display rotation the container asks for, in degrees clockwise.
///
/// Phones record in the sensor's native orientation and store the correction
/// in the container rather than rotating pixels, so honouring this is not
/// optional: ignoring it shows most phone video sideways. Decoded frames are
/// **not** rotated by rawshift — this is the instruction, applied by whoever
/// presents the frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Rotation {
    /// No rotation.
    #[default]
    None,
    /// 90° clockwise.
    Clockwise90,
    /// 180°.
    Clockwise180,
    /// 270° clockwise (90° counter-clockwise).
    Clockwise270,
}

impl Rotation {
    /// Degrees clockwise: 0, 90, 180, or 270.
    #[must_use]
    pub const fn degrees(self) -> u16 {
        match self {
            Self::None => 0,
            Self::Clockwise90 => 90,
            Self::Clockwise180 => 180,
            Self::Clockwise270 => 270,
        }
    }

    /// Whether applying this rotation swaps width and height.
    #[must_use]
    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Clockwise90 | Self::Clockwise270)
    }

    /// Nearest quarter turn to `degrees` clockwise, normalising any multiple
    /// of 360 and any negative value.
    ///
    /// Containers store rotation as a transform matrix rather than an angle,
    /// so a demuxer recovers an angle that may be slightly off or expressed
    /// as a negative; snapping to the nearest quarter turn is the standard
    /// reading and keeps a 89.98°-from-matrix value from becoming `None`.
    #[must_use]
    pub fn from_degrees(degrees: f64) -> Self {
        if !degrees.is_finite() {
            return Self::None;
        }
        // rem_euclid keeps the result non-negative, so -90 becomes 270.
        let normalised = degrees.rem_euclid(360.0);
        match ((normalised / 90.0).round() as i64) % 4 {
            1 => Self::Clockwise90,
            2 => Self::Clockwise180,
            3 => Self::Clockwise270,
            _ => Self::None,
        }
    }

    /// Recover the rotation from an ISOBMFF `tkhd` display matrix.
    ///
    /// The matrix is stored as nine fixed-point values `[a, b, u, c, d, v, x,
    /// y, w]`; only `a`, `b`, `c`, `d` carry rotation. They are 16.16 fixed
    /// point, so callers pass them already converted to `f64`.
    #[must_use]
    pub fn from_display_matrix(a: f64, b: f64, c: f64, d: f64) -> Self {
        // atan2(b, a) is the angle the matrix rotates by, counter-clockwise in
        // the mathematical convention; the container's convention is clockwise.
        // `c` and `d` are accepted so a caller passes the whole rotation
        // sub-matrix, and are used only to reject a degenerate matrix.
        if a == 0.0 && b == 0.0 && c == 0.0 && d == 0.0 {
            return Self::None;
        }
        Self::from_degrees(b.atan2(a).to_degrees())
    }
}

impl fmt::Display for Rotation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}°", self.degrees())
    }
}

/// A video track's header-derived description.
/// # Serialization
///
/// Not `Serialize`/`Deserialize` even under the `serde` feature. The track
/// types embed upstream geometry and colour vocabulary (`Dimensions`,
/// `BitDepth`, `ChromaSubsampling`) that gamut does not implement serde for,
/// and skipping those fields would serialize a track that silently lost its
/// resolution and pixel format — worse than not serializing at all. The leaf
/// types here ([`CicpColor`], [`Rotation`], [`CodecConfig`], and everything in
/// [`crate::id`]) do support serde, so a caller can build and serialize its
/// own projection.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct VideoTrack {
    /// Container-assigned identifier.
    pub id: TrackId,
    /// The codec the samples are coded with.
    pub codec: VideoCodecId,
    /// The four-character code the container gives the codec.
    ///
    /// For MP4 and QuickTime this is the type of the sample entry, such as
    /// `hvc1` or `mp4v`, and it is what identifies a
    /// [`VideoCodecId::Other`] track. `None` for Matroska and WebM, which name
    /// codecs in [`codec_id`](Self::codec_id), and for MXF, except that the label of a
    /// ProRes track names its profile, which becomes the code of that profile.
    pub fourcc: Option<FourCc>,
    /// The `CodecID` of a Matroska or WebM track, as the file has it, such as `V_VP9`.
    ///
    /// Also there for a codec that rawshift has no name for. Some values only say where the
    /// name is, such as `V_MS/VFW/FOURCC`. `None` for the other containers, and where a
    /// damaged file has no readable text there.
    pub codec_id: Option<String>,
    /// Coded picture size, before [`rotation`](Self::rotation) is applied.
    ///
    /// `None` when the container states no size, or a zero one.
    pub dimensions: Option<Dimensions>,
    /// The clean aperture: the part of the picture that the file asks to show.
    ///
    /// rawshift does not crop. Decoded frames have the whole picture, where the `ffmpeg`
    /// command line cuts it down to this. An edge can be at an odd position, which falls
    /// inside a sample of subsampled chroma. For an exact crop, convert to RGB or upsample
    /// the chroma first.
    ///
    /// The rectangle is in pixels of a picture of the size [`dimensions`](Self::dimensions),
    /// from its top left corner, before [`rotation`](Self::rotation) is applied and before
    /// pixels that are not square are stretched. It is always inside the picture, and can be
    /// all of it.
    ///
    /// From the `clap` atom of MP4 and QuickTime, and the `PixelCrop` elements of Matroska and
    /// WebM. `None` for the other containers, and where the file has none, or one that is
    /// damaged, not in whole pixels, or not inside the picture. A Matroska or WebM track that
    /// crops nothing has none either. Also `None` where `dimensions` is not the size that the
    /// sample entry of an MP4 or QuickTime file states, as with some
    /// [`VideoCodecId::Other`] tracks.
    pub clean_aperture: Option<Rect>,
    /// The track's colour signalling.
    pub color: CicpColor,
    /// Bits per luma sample, when the container states it.
    ///
    /// See [`CodecConfig::sample_format`] for where it comes from.
    pub bit_depth: Option<BitDepth>,
    /// Chroma subsampling, when the container states it.
    pub chroma: Option<ChromaSubsampling>,
    /// Average number of frames per second, as far as the headers of the file tell.
    ///
    /// A constant frame rate is exact, such as 30000/1001. A variable one is not marked as
    /// such, so take the time of a frame from its packet, never from this.
    ///
    /// - MP4 and QuickTime state how long each frame lasts, and this is the average over the
    ///   track. It leaves out the last frame, whose duration is often another one, unless it
    ///   is the only frame, and frames that last no time. Edit lists and gaps between
    ///   fragments change nothing. Where the unit of the durations is too coarse for the
    ///   rate, the average is close to it and not equal.
    /// - Matroska, WebM, AVI, and MXF state one rate or frame duration for the track, and this
    ///   is that rate. In a file with a variable rate it is the one the writer chose. An AVI
    ///   or MXF track that states none has 25, which its timestamps count by as well.
    ///
    /// A track that stores each field of an interlaced picture as a frame of its own, as HEVC
    /// does, counts those: 25 interlaced pictures per second are 50/1 here.
    ///
    /// `None` when the file does not tell, as in many Matroska and WebM files with a variable
    /// rate. Finding it out would mean reading every frame.
    pub frame_rate: Option<URational>,
    /// The unit of this track's timestamps, in seconds.
    ///
    /// Every `pts`/`dts` on a [`Packet`](crate::packet::Packet) of this track
    /// is a count of these.
    pub time_base: URational,
    /// Track duration, when the container states one.
    pub duration: Option<Duration>,
    /// Number of coded pictures, when the container states one.
    pub frame_count: Option<u64>,
    /// Display rotation the container asks for.
    pub rotation: Rotation,
    /// The out-of-band codec configuration record.
    pub codec_config: CodecConfig,
}

impl VideoTrack {
    /// A video track with `codec`, `dimensions` and `time_base` set and every
    /// other field at its neutral default.
    ///
    /// These types are `#[non_exhaustive]`, so demuxers in other crates build
    /// one through this and then assign the fields their container supplied.
    /// A new field therefore arrives with a default rather than breaking every
    /// demuxer.
    #[must_use]
    pub fn new(
        id: TrackId,
        codec: VideoCodecId,
        dimensions: Option<Dimensions>,
        time_base: URational,
    ) -> Self {
        Self {
            id,
            codec,
            fourcc: None,
            codec_id: None,
            dimensions,
            clean_aperture: None,
            color: CicpColor::UNSPECIFIED,
            bit_depth: None,
            chroma: None,
            frame_rate: None,
            time_base,
            duration: None,
            frame_count: None,
            rotation: Rotation::None,
            codec_config: CodecConfig::default(),
        }
    }

    /// The same track with its configuration record, and with the
    /// [`bit_depth`](Self::bit_depth) and [`chroma`](Self::chroma) that record
    /// states.
    #[must_use]
    pub fn with_codec_config(mut self, config: CodecConfig) -> Self {
        (self.bit_depth, self.chroma) = config.sample_format(self.codec).unzip();
        self.codec_config = config;
        self
    }
}

/// A track's colour signalling, as the container states it.
///
/// Stored as raw CICP (ITU-T H.273) code points rather than as typed enums,
/// for two reasons: it is exactly what the container carries, and a code point
/// no library names yet survives round-tripping instead of collapsing to
/// "unspecified". The accessors below type them where a type exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CicpColor {
    /// CICP colour primaries code point. 2 means unspecified.
    pub primaries: u16,
    /// CICP transfer characteristics code point. 2 means unspecified.
    pub transfer: u16,
    /// CICP matrix coefficients code point. 2 means unspecified.
    ///
    /// Its own axis, separate from the primaries: this is what maps YCbCr to
    /// RGB, and getting it wrong tints the entire picture.
    pub matrix: u16,
    /// Whether samples occupy the full code range or the studio subset.
    pub full_range: bool,
}

impl CicpColor {
    /// The code points meaning "unspecified" on every axis, studio range —
    /// what an untagged camera file effectively asserts.
    pub const UNSPECIFIED: Self = Self {
        primaries: 2,
        transfer: 2,
        matrix: 2,
        full_range: false,
    };

    /// The typed colour primaries, when the code point is one gamut names.
    #[must_use]
    pub fn primaries(self) -> Option<ColorPrimaries> {
        ColorPrimaries::from_code_point(self.primaries)
    }

    /// The typed transfer characteristics, when the code point is one gamut
    /// names.
    #[must_use]
    pub fn transfer(self) -> Option<TransferCharacteristics> {
        TransferCharacteristics::from_code_point(self.transfer)
    }

    /// The typed matrix coefficients, when the code point is one gamut names.
    #[must_use]
    pub fn matrix(self) -> Option<MatrixCoefficients> {
        MatrixCoefficients::from_code_point(self.matrix)
    }

    /// Whether samples occupy the full code range or the studio subset.
    #[must_use]
    pub fn range(self) -> ColorRange {
        if self.full_range {
            ColorRange::Full
        } else {
            ColorRange::Limited
        }
    }

    /// The primaries-and-transfer pair as rawshift's [`ColorDescription`],
    /// falling back to its `UNSPECIFIED` value for code points gamut does not
    /// name.
    #[must_use]
    pub fn description(self) -> ColorDescription {
        match (self.primaries(), self.transfer()) {
            (Some(primaries), Some(transfer)) => ColorDescription {
                primaries,
                transfer,
            },
            _ => ColorDescription::UNSPECIFIED,
        }
    }

    /// The matrix to actually decode with, resolving "unspecified" against the
    /// coded picture height.
    ///
    /// Containers frequently omit the matrix, and decoders in the field all
    /// fall back the same way: standard definition means BT.601, anything
    /// larger means BT.709. Defaulting to BT.2020 is never right — files that
    /// use it say so, because HDR is unusable if mistagged.
    #[must_use]
    pub fn resolved_matrix(self, coded_height: u32) -> MatrixCoefficients {
        match self.matrix() {
            Some(MatrixCoefficients::Unspecified) | None => {
                if coded_height <= 576 {
                    MatrixCoefficients::Bt601
                } else {
                    MatrixCoefficients::Bt709
                }
            }
            Some(explicit) => explicit,
        }
    }
}

/// An audio track's header-derived description.
///
/// rawshift enumerates audio and yields its packets; it never decodes audio.
/// # Serialization
///
/// Not `Serialize`/`Deserialize` even under the `serde` feature. The track
/// types embed upstream geometry and colour vocabulary (`Dimensions`,
/// `BitDepth`, `ChromaSubsampling`) that gamut does not implement serde for,
/// and skipping those fields would serialize a track that silently lost its
/// resolution and pixel format — worse than not serializing at all. The leaf
/// types here ([`CicpColor`], [`Rotation`], [`CodecConfig`], and everything in
/// [`crate::id`]) do support serde, so a caller can build and serialize its
/// own projection.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct AudioTrack {
    /// Container-assigned identifier.
    pub id: TrackId,
    /// The codec the samples are coded with.
    pub codec: AudioCodecId,
    /// The `CodecID` of a Matroska or WebM track, such as `A_OPUS`. See
    /// [`VideoTrack::codec_id`].
    pub codec_id: Option<String>,
    /// Sampling rate in Hz, when stated.
    pub sample_rate: Option<u32>,
    /// Channel count, when stated.
    pub channels: Option<u16>,
    /// The unit of this track's timestamps, in seconds.
    pub time_base: URational,
    /// Track duration, when the container states one.
    pub duration: Option<Duration>,
    /// The out-of-band codec configuration record, when the track has one.
    pub codec_config: CodecConfig,
    /// BCP 47 / ISO 639 language tag, when the container states one.
    pub language: Option<String>,
}

impl AudioTrack {
    /// An audio track with `codec` and `time_base` set and every other field
    /// at its neutral default. See [`VideoTrack::new`].
    #[must_use]
    pub fn new(id: TrackId, codec: AudioCodecId, time_base: URational) -> Self {
        Self {
            id,
            codec,
            codec_id: None,
            sample_rate: None,
            channels: None,
            time_base,
            duration: None,
            codec_config: CodecConfig::default(),
            language: None,
        }
    }
}

/// A track rawshift enumerates but models no further.
/// # Serialization
///
/// Not `Serialize`/`Deserialize` even under the `serde` feature. The track
/// types embed upstream geometry and colour vocabulary (`Dimensions`,
/// `BitDepth`, `ChromaSubsampling`) that gamut does not implement serde for,
/// and skipping those fields would serialize a track that silently lost its
/// resolution and pixel format — worse than not serializing at all. The leaf
/// types here ([`CicpColor`], [`Rotation`], [`CodecConfig`], and everything in
/// [`crate::id`]) do support serde, so a caller can build and serialize its
/// own projection.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct OtherTrack {
    /// Container-assigned identifier.
    pub id: TrackId,
    /// What the track carries.
    pub kind: TrackKind,
    /// The `CodecID` of a Matroska or WebM track, such as `S_TEXT/UTF8`. See
    /// [`VideoTrack::codec_id`].
    pub codec_id: Option<String>,
    /// The unit of this track's timestamps, in seconds.
    pub time_base: URational,
    /// Track duration, when the container states one.
    pub duration: Option<Duration>,
    /// BCP 47 / ISO 639 language tag, when the container states one.
    pub language: Option<String>,
}

impl OtherTrack {
    /// A track of `kind` with `time_base` set and every other field at its
    /// neutral default. See [`VideoTrack::new`].
    #[must_use]
    pub fn new(id: TrackId, kind: TrackKind, time_base: URational) -> Self {
        Self {
            id,
            kind,
            codec_id: None,
            time_base,
            duration: None,
            language: None,
        }
    }
}

/// One track of any kind.
/// # Serialization
///
/// Not `Serialize`/`Deserialize` even under the `serde` feature. The track
/// types embed upstream geometry and colour vocabulary (`Dimensions`,
/// `BitDepth`, `ChromaSubsampling`) that gamut does not implement serde for,
/// and skipping those fields would serialize a track that silently lost its
/// resolution and pixel format — worse than not serializing at all. The leaf
/// types here ([`CicpColor`], [`Rotation`], [`CodecConfig`], and everything in
/// [`crate::id`]) do support serde, so a caller can build and serialize its
/// own projection.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Track {
    /// A video track.
    Video(VideoTrack),
    /// An audio track.
    Audio(AudioTrack),
    /// A subtitle, timecode, or data track.
    Other(OtherTrack),
}

impl Track {
    /// The track's container-assigned identifier.
    #[must_use]
    pub fn id(&self) -> TrackId {
        match self {
            Self::Video(t) => t.id,
            Self::Audio(t) => t.id,
            Self::Other(t) => t.id,
        }
    }

    /// What the track carries.
    #[must_use]
    pub fn kind(&self) -> TrackKind {
        match self {
            Self::Video(_) => TrackKind::Video,
            Self::Audio(_) => TrackKind::Audio,
            Self::Other(t) => t.kind,
        }
    }

    /// The `CodecID` of a Matroska or WebM track, whatever its kind. See
    /// [`VideoTrack::codec_id`].
    #[must_use]
    pub fn codec_id(&self) -> Option<&str> {
        match self {
            Self::Video(t) => t.codec_id.as_deref(),
            Self::Audio(t) => t.codec_id.as_deref(),
            Self::Other(t) => t.codec_id.as_deref(),
        }
    }

    /// The video track, if this is one.
    #[must_use]
    pub fn as_video(&self) -> Option<&VideoTrack> {
        match self {
            Self::Video(t) => Some(t),
            _ => None,
        }
    }

    /// The audio track, if this is one.
    #[must_use]
    pub fn as_audio(&self) -> Option<&AudioTrack> {
        match self {
            Self::Audio(t) => Some(t),
            _ => None,
        }
    }

    /// The unit of this track's timestamps, in seconds.
    #[must_use]
    pub fn time_base(&self) -> URational {
        match self {
            Self::Video(t) => t.time_base,
            Self::Audio(t) => t.time_base,
            Self::Other(t) => t.time_base,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_degrees_round_trip() {
        for r in [
            Rotation::None,
            Rotation::Clockwise90,
            Rotation::Clockwise180,
            Rotation::Clockwise270,
        ] {
            assert_eq!(Rotation::from_degrees(f64::from(r.degrees())), r);
        }
    }

    #[test]
    fn rotation_normalises_negative_and_wrapped_angles() {
        assert_eq!(Rotation::from_degrees(-90.0), Rotation::Clockwise270);
        assert_eq!(Rotation::from_degrees(450.0), Rotation::Clockwise90);
        assert_eq!(Rotation::from_degrees(720.0), Rotation::None);
        assert_eq!(Rotation::from_degrees(-360.0), Rotation::None);
    }

    #[test]
    fn rotation_snaps_near_misses_from_fixed_point_matrices() {
        // A 16.16 matrix cannot represent 90° exactly; the recovered angle is
        // a hair off and must not collapse to None.
        assert_eq!(Rotation::from_degrees(89.98), Rotation::Clockwise90);
        assert_eq!(Rotation::from_degrees(270.03), Rotation::Clockwise270);
    }

    #[test]
    fn rotation_rejects_non_finite_angles() {
        assert_eq!(Rotation::from_degrees(f64::NAN), Rotation::None);
        assert_eq!(Rotation::from_degrees(f64::INFINITY), Rotation::None);
    }

    #[test]
    fn display_matrix_recovers_the_quarter_turns_phones_write() {
        // Identity: no rotation.
        assert_eq!(
            Rotation::from_display_matrix(1.0, 0.0, 0.0, 1.0),
            Rotation::None
        );
        // The matrix iOS writes for a portrait capture: 90° clockwise.
        assert_eq!(
            Rotation::from_display_matrix(0.0, 1.0, -1.0, 0.0),
            Rotation::Clockwise90
        );
        // Upside-down landscape.
        assert_eq!(
            Rotation::from_display_matrix(-1.0, 0.0, 0.0, -1.0),
            Rotation::Clockwise180
        );
        // 270°.
        assert_eq!(
            Rotation::from_display_matrix(0.0, -1.0, 1.0, 0.0),
            Rotation::Clockwise270
        );
    }

    #[test]
    fn degenerate_display_matrix_is_not_a_rotation() {
        assert_eq!(
            Rotation::from_display_matrix(0.0, 0.0, 0.0, 0.0),
            Rotation::None
        );
    }

    #[test]
    fn only_quarter_turns_swap_axes() {
        assert!(Rotation::Clockwise90.swaps_axes());
        assert!(Rotation::Clockwise270.swaps_axes());
        assert!(!Rotation::None.swaps_axes());
        assert!(!Rotation::Clockwise180.swaps_axes());
    }

    #[test]
    fn unspecified_matrix_resolves_by_height() {
        let c = CicpColor::UNSPECIFIED;
        // SD heights take BT.601 ...
        assert_eq!(c.resolved_matrix(480), MatrixCoefficients::Bt601);
        assert_eq!(c.resolved_matrix(576), MatrixCoefficients::Bt601);
        // ... anything larger takes BT.709.
        assert_eq!(c.resolved_matrix(720), MatrixCoefficients::Bt709);
        assert_eq!(c.resolved_matrix(2160), MatrixCoefficients::Bt709);
    }

    #[test]
    fn an_unnamed_matrix_code_point_still_resolves_rather_than_panicking() {
        // Code point 7 (SMPTE 240M) is real but not modelled by gamut. It must
        // fall back like "unspecified" rather than being lost or fatal.
        let exotic = CicpColor {
            matrix: 7,
            ..CicpColor::UNSPECIFIED
        };
        assert_eq!(exotic.matrix(), None);
        assert_eq!(exotic.resolved_matrix(1080), MatrixCoefficients::Bt709);
        // ... and the raw code point survives for a caller that does know it.
        assert_eq!(exotic.matrix, 7);
    }

    #[test]
    fn resolving_never_overrides_an_explicit_matrix() {
        // A 4K BT.601 file stays BT.601, and an SD BT.2020 file stays BT.2020.
        let bt601 = CicpColor {
            matrix: MatrixCoefficients::Bt601.code_point(),
            ..CicpColor::UNSPECIFIED
        };
        assert_eq!(bt601.resolved_matrix(2160), MatrixCoefficients::Bt601);

        let bt2020 = CicpColor {
            matrix: MatrixCoefficients::Bt2020Ncl.code_point(),
            ..CicpColor::UNSPECIFIED
        };
        assert_eq!(bt2020.resolved_matrix(480), MatrixCoefficients::Bt2020Ncl);
    }

    #[test]
    fn range_defaults_to_studio_which_is_what_cameras_write() {
        assert_eq!(CicpColor::UNSPECIFIED.range(), ColorRange::Limited);
        assert_eq!(CicpColor::default().range(), ColorRange::Limited);
        let full = CicpColor {
            full_range: true,
            ..CicpColor::UNSPECIFIED
        };
        assert_eq!(full.range(), ColorRange::Full);
    }

    #[test]
    fn typed_accessors_round_trip_named_code_points() {
        let rec709 = CicpColor {
            primaries: ColorPrimaries::Bt709.code_point(),
            transfer: TransferCharacteristics::Bt709.code_point(),
            matrix: MatrixCoefficients::Bt709.code_point(),
            full_range: false,
        };
        assert_eq!(rec709.primaries(), Some(ColorPrimaries::Bt709));
        assert_eq!(rec709.matrix(), Some(MatrixCoefficients::Bt709));
        assert_eq!(rec709.description().primaries, ColorPrimaries::Bt709);
    }

    #[test]
    fn a_track_takes_its_sample_format_from_its_configuration_record() {
        let format = |codec, record: &[u8]| {
            let track = VideoTrack::new(TrackId::new(1), codec, None, URational::new(1, 1))
                .with_codec_config(CodecConfig::new(record.to_vec()));
            assert_eq!(track.codec_config.as_bytes(), record);
            (track.bit_depth.map(BitDepth::bits), track.chroma)
        };

        // HEVC 4:2:2 10-bit, with the reserved bits set as real records do.
        let mut hvcc = [0u8; 23];
        hvcc[16..19].copy_from_slice(&[0xfc | 2, 0xf8 | 2, 0xf8 | 2]);
        assert_eq!(
            format(VideoCodecId::Hevc, &hvcc),
            (Some(10), Some(ChromaSubsampling::Cs422))
        );
        assert_eq!(format(VideoCodecId::Hevc, &hvcc[..17]), (None, None));
        // The same bytes on a codec with no such record say nothing.
        assert_eq!(format(VideoCodecId::ProRes, &hvcc), (None, None));

        // H.264: one 2-byte SPS and one 1-byte PPS, then the extension.
        let high422 = [
            1, 122, 0, 40, 0xff, 0xe1, 0, 2, 9, 9, 1, 0, 1, 9, 0xfe, 0xfa, 0xfa, 0,
        ];
        assert_eq!(
            format(VideoCodecId::H264, &high422),
            (Some(10), Some(ChromaSubsampling::Cs422))
        );
        // A High record whose writer left the extension out.
        assert_eq!(format(VideoCodecId::H264, &high422[..14]), (None, None));
        assert_eq!(
            format(VideoCodecId::H264, &[1, 77, 0, 40, 0xff]),
            (Some(8), Some(ChromaSubsampling::Cs420))
        );

        // AV1: 10-bit 4:2:0, 12-bit 4:4:4, and 8-bit monochrome.
        for (flags, bits, chroma) in [
            (0x4c, 10, ChromaSubsampling::Cs420),
            (0x60, 12, ChromaSubsampling::Cs444),
            (0x1c, 8, ChromaSubsampling::Cs400),
        ] {
            assert_eq!(
                format(VideoCodecId::Av1, &[0x81, 0, flags, 0]),
                (Some(bits), Some(chroma))
            );
        }
    }

    #[test]
    fn codec_config_debug_reports_length_not_bytes() {
        let cfg = CodecConfig::new(vec![0xde, 0xad, 0xbe, 0xef]);
        assert_eq!(format!("{cfg:?}"), "CodecConfig(4 bytes)");
        assert_eq!(cfg.as_bytes(), &[0xde, 0xad, 0xbe, 0xef]);
        assert!(!cfg.is_empty());
        assert!(CodecConfig::default().is_empty());
    }
}
