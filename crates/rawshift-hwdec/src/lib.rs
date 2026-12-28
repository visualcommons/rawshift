//! # rawshift-hwdec
//!
//! Hardware still-frame codestream decode for rawshift: HEVC (HEIC) and AV1
//! (AVIF) intra pictures through the platform decode APIs fixed in
//! [`docs/SUPPORT.md`] — VideoToolbox (macOS/iOS), VAAPI (linux-gnu, dlopen'd
//! at runtime), and NDK MediaCodec (Android).
//!
//! ## Safety boundary
//!
//! Per `PRINCIPLES.md`, **all** platform FFI for hardware decode lives in this
//! crate and nowhere else: `#![deny(unsafe_op_in_unsafe_fn)]`, every public
//! item is safe, and every `unsafe` block documents its invariants inside the
//! platform backend module that owns it. The **VideoToolbox backend**
//! (macOS/iOS, linked system frameworks, hardware first) and the **VAAPI
//! backend** (linux-gnu, dlopen'd libva) are implemented; MediaCodec lands as
//! a separate issue. On targets/builds with no backend every entry point
//! reports "no decoder" — [`decoder`] returns `None`, [`backend`] returns
//! `None`, and [`available_codecs`] is empty.
//!
//! On NVIDIA GPUs the VAAPI backend works through the maintained
//! [`nvidia-vaapi-driver`](https://github.com/elFarto/nvidia-vaapi-driver)
//! translation layer over NVDEC (see `docs/SUPPORT.md`).
//!
//! ## Verified feature flags
//!
//! - `hw` — portable: selects the native backend for the compile target via
//!   the build script; on a target with no hardware decode API
//!   (windows-msvc, linux-musl, wasm — see the SUPPORT.md matrix) it emits a
//!   build warning and compiles this stub. Valid everywhere.
//! - `videotoolbox` / `vaapi` / `mediacodec` — pin one explicit backend;
//!   **`compile_error!` on any other target**. For example, this fails to
//!   compile anywhere but Apple platforms (a compile-fail test matrix in CI
//!   is tracked separately):
//!
//!   ```text
//!   cargo check -p rawshift-hwdec --features videotoolbox   # non-Apple host
//!   error: rawshift-hwdec: the `videotoolbox` feature requires an Apple target ...
//!   ```
//!
//! ## Request/response contract
//!
//! The request is misuse-resistant by construction: the codec is implied by
//! the [`CodecConfig`] variant (an `hvcC` config with an OBU payload, or an
//! `av1C` config claiming to be HEVC, is unrepresentable), and
//! [`DecodedFrame::new`] validates plane geometry against the pixel format so
//! an internally inconsistent frame cannot be constructed.
//!
//! [`docs/SUPPORT.md`]: https://github.com/visualcommons/rawshift/blob/master/docs/SUPPORT.md

#![deny(unsafe_op_in_unsafe_fn)]

mod bitstream;

// The VideoToolbox platform backend: compiled only when build.rs selected it
// (`videotoolbox` explicit flag, or `hw` on a macOS/iOS target).
#[cfg(hwdec_backend = "videotoolbox")]
mod videotoolbox;

// The VAAPI platform backend: compiled only when build.rs selected it
// (`vaapi` explicit flag, or `hw` on a linux-gnu target).
#[cfg(hwdec_backend = "vaapi")]
mod vaapi;

// ── Verified feature boundaries ─────────────────────────────────────────────
// Explicit backend flags are hard errors on targets whose platform API does
// not exist — a mis-pinned build must fail at compile time, not degrade
// silently. The portable `hw` flag never errors; build.rs handles it.

#[cfg(all(
    feature = "videotoolbox",
    not(any(target_os = "macos", target_os = "ios"))
))]
compile_error!(
    "rawshift-hwdec: the `videotoolbox` feature requires an Apple target \
     (macOS or iOS). Use the portable `hw` feature to select the native \
     backend for the compile target, or see docs/SUPPORT.md."
);

#[cfg(all(feature = "vaapi", not(all(target_os = "linux", target_env = "gnu"))))]
compile_error!(
    "rawshift-hwdec: the `vaapi` feature requires a linux-gnu target (VAAPI \
     is dlopen'd; musl has no dlopen deployment story — see docs/SUPPORT.md). \
     Use the portable `hw` feature to select the native backend for the \
     compile target."
);

#[cfg(all(feature = "mediacodec", not(target_os = "android")))]
compile_error!(
    "rawshift-hwdec: the `mediacodec` feature requires an Android target \
     (NDK MediaCodec). Use the portable `hw` feature to select the native \
     backend for the compile target, or see docs/SUPPORT.md."
);

use thiserror::Error;

pub use gamut_color::{ChromaSubsampling, ColorRange};
pub use gamut_core::DecodeLimits;

// ── Codec / backend identity ────────────────────────────────────────────────

/// A codec this crate can decode.
///
/// The set is fixed by `docs/SUPPORT.md` and is deliberately exhaustive — a
/// new codec is a deliberate, breaking decision, not an additive one.
///
/// # Seams
///
/// Not every codec is decodable on both seams, and the set differs by design
/// rather than by omission:
///
/// - [`decoder`] (still frames) answers for [`Hevc`](Self::Hevc) (HEIC) and
///   [`Av1`](Self::Av1) (AVIF).
/// - [`video_decoder`] (coded sequences) answers for [`Hevc`](Self::Hevc) and
///   [`H264`](Self::H264).
///
/// [`H264`](Self::H264) exists only on the sequence seam: no rawshift still
/// format uses H.264, and offering an untested still path for it would
/// misreport what this crate can do. [`Av1`](Self::Av1) is still-only for now;
/// AV1 video sequences are a follow-up over the same backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HwCodec {
    /// HEVC / H.265 — intra stills (HEIC) and coded video sequences.
    Hevc,
    /// AV1 intra (AVIF still images).
    Av1,
    /// H.264 / AVC coded video sequences.
    H264,
}

impl HwCodec {
    /// The conventional display name of the codec.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            HwCodec::Hevc => "HEVC",
            HwCodec::Av1 => "AV1",
            HwCodec::H264 => "H.264",
        }
    }
}

impl std::fmt::Display for HwCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// A platform hardware-decode API — the fixed set from `docs/SUPPORT.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HwBackend {
    /// Apple VideoToolbox (macOS 11+, iOS 14+).
    VideoToolbox,
    /// VAAPI / libva on linux-gnu, dlopen'd at runtime (absence degrades to
    /// "no decoder", never a link failure).
    Vaapi,
    /// Android NDK MediaCodec.
    MediaCodec,
}

impl HwBackend {
    /// The conventional display name of the backend.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            HwBackend::VideoToolbox => "VideoToolbox",
            HwBackend::Vaapi => "VAAPI",
            HwBackend::MediaCodec => "MediaCodec",
        }
    }
}

impl std::fmt::Display for HwBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

// ── Decode request ──────────────────────────────────────────────────────────

/// The codec configuration record of a still-decode request. **The variant is
/// the codec**: an [`Hvcc`](CodecConfig::Hvcc) request is an HEVC request and
/// an [`Av1c`](CodecConfig::Av1c) request is an AV1 request, so a mismatched
/// codec/config pair is unrepresentable.
///
/// The bytes are the raw record **body** as stored in the container property
/// (the `hvcC` HEVCDecoderConfigurationRecord per ISO/IEC 14496-15 §8.3.3.1,
/// or the `av1C` AV1CodecConfigurationRecord), without any box header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecConfig<'a> {
    /// An `hvcC` HEVCDecoderConfigurationRecord body. The matching
    /// [`StillDecodeRequest::payload`] is the length-prefixed NAL stream of
    /// the coded item.
    Hvcc(&'a [u8]),
    /// An `av1C` AV1CodecConfigurationRecord body. The matching
    /// [`StillDecodeRequest::payload`] is the OBU stream of the coded item.
    Av1c(&'a [u8]),
}

impl<'a> CodecConfig<'a> {
    /// The codec this configuration record belongs to — implied by the
    /// variant, never stored separately.
    #[must_use]
    pub fn codec(&self) -> HwCodec {
        match self {
            CodecConfig::Hvcc(_) => HwCodec::Hevc,
            CodecConfig::Av1c(_) => HwCodec::Av1,
        }
    }

    /// The raw configuration-record body bytes.
    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        match self {
            CodecConfig::Hvcc(bytes) | CodecConfig::Av1c(bytes) => bytes,
        }
    }
}

/// One still-frame decode request: the codec configuration (which implies the
/// codec), the coded payload, and the caller's advisory picture description.
///
/// `payload` framing follows the config variant: a length-prefixed NAL stream
/// for [`CodecConfig::Hvcc`] (the prefix width is inside the `hvcC` record),
/// an OBU stream for [`CodecConfig::Av1c`].
///
/// `width`/`height`/`bit_depth`/`chroma` are **advisory**: they describe what
/// the container claims (`ispe`, `hvcC`/`av1C` fields) so a backend can size
/// its output surfaces up front, but the coded bitstream is authoritative and
/// the returned [`DecodedFrame`] carries the real geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StillDecodeRequest<'a> {
    /// The codec configuration record; its variant is the codec.
    pub config: CodecConfig<'a>,
    /// The coded picture payload (length-prefixed NAL units or OBUs — see the
    /// type-level docs).
    pub payload: &'a [u8],
    /// Advisory coded picture width in pixels (0 = unknown).
    pub width: u32,
    /// Advisory coded picture height in pixels (0 = unknown).
    pub height: u32,
    /// Advisory per-sample bit depth (from the configuration record).
    pub bit_depth: u8,
    /// Advisory chroma subsampling (from the configuration record).
    pub chroma: ChromaSubsampling,
    /// The size bounds of the calling decode. The coded bitstream is untrusted
    /// and states its own size, so a backend holds that size to these before
    /// it allocates a surface.
    pub limits: DecodeLimits,
}

impl StillDecodeRequest<'_> {
    /// The codec of this request — implied by the configuration variant.
    #[must_use]
    pub fn codec(&self) -> HwCodec {
        self.config.codec()
    }
}

// ── Decoded frame ───────────────────────────────────────────────────────────

/// The pixel layout of a [`DecodedFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 8-bit 4:2:0, biplanar: full-size Y plane + half-size interleaved CbCr
    /// plane.
    Nv12,
    /// 10..16-bit 4:2:0, biplanar: like [`Nv12`](Self::Nv12) but 16-bit
    /// little-endian words with the sample value in the **most** significant
    /// bits (the VideoToolbox / DXGI `P010` convention).
    P010,
    /// 8-bit 4:2:0, planar: full-size Y plane + half-size Cb and Cr planes.
    I420,
    /// 10..16-bit 4:2:0, planar: like [`I420`](Self::I420) but 16-bit
    /// little-endian words with the sample value in the **least** significant
    /// bits.
    I010,
    /// 10..16-bit 4:2:2, biplanar: like [`P010`](Self::P010), but the
    /// interleaved CbCr plane is half as wide and just as high as the Y plane.
    P210,
}

impl PixelFormat {
    /// How the chroma planes are subsampled.
    #[must_use]
    pub fn chroma_subsampling(self) -> ChromaSubsampling {
        match self {
            PixelFormat::Nv12 | PixelFormat::P010 | PixelFormat::I420 | PixelFormat::I010 => {
                ChromaSubsampling::Cs420
            }
            PixelFormat::P210 => ChromaSubsampling::Cs422,
        }
    }

    /// The number of planes this format carries (2 for biplanar
    /// NV12/P010/P210, 3 for planar I420/I010).
    #[must_use]
    pub fn plane_count(self) -> usize {
        match self {
            PixelFormat::Nv12 | PixelFormat::P010 | PixelFormat::P210 => 2,
            PixelFormat::I420 | PixelFormat::I010 => 3,
        }
    }

    /// The storage size of one sample in bytes (1 for the 8-bit formats, 2
    /// for the 16-bit-word formats).
    #[must_use]
    pub fn bytes_per_sample(self) -> usize {
        match self {
            PixelFormat::Nv12 | PixelFormat::I420 => 1,
            PixelFormat::P010 | PixelFormat::I010 | PixelFormat::P210 => 2,
        }
    }

    /// Whether `bit_depth` is representable in this format: exactly 8 for the
    /// 8-bit formats, `9..=16` for the 16-bit-word formats.
    #[must_use]
    pub fn supports_bit_depth(self, bit_depth: u8) -> bool {
        match self {
            PixelFormat::Nv12 | PixelFormat::I420 => bit_depth == 8,
            PixelFormat::P010 | PixelFormat::I010 | PixelFormat::P210 => {
                (9..=16).contains(&bit_depth)
            }
        }
    }
}

/// One image plane of a [`DecodedFrame`]: raw bytes plus the row stride.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plane {
    /// The raw plane bytes, row-major. Sample encoding follows the frame's
    /// [`PixelFormat`].
    pub data: Vec<u8>,
    /// The distance between the starts of two consecutive rows, in **bytes**
    /// (at least the row's used width; may be larger for aligned surfaces).
    pub stride: usize,
}

/// The validated output of a [`HwStillDecoder`]: a decoded 4:2:0, 4:2:2, or
/// monochrome-in-4:2:0 picture in one of the [`PixelFormat`] layouts.
///
/// Construct with [`DecodedFrame::new`], which checks the plane count and
/// every plane's geometry against `format`/`width`/`height`, and the
/// `bit_depth` against the format's sample width — an internally inconsistent
/// frame is unrepresentable, so consumers can trust the plane sizes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFrame {
    format: PixelFormat,
    width: u32,
    height: u32,
    bit_depth: u8,
    range: ColorRange,
    signal: Option<VideoSignal>,
    planes: Vec<Plane>,
}

impl DecodedFrame {
    /// Builds a frame from its planes, validating internal consistency.
    ///
    /// `width`/`height` are the luma dimensions (post conformance-window
    /// crop). Chroma planes use **ceiling** division on the subsampled axes.
    ///
    /// # Errors
    ///
    /// Returns [`HwDecodeError::InvalidFrame`] if either dimension is zero,
    /// `bit_depth` does not fit `format` (see
    /// [`PixelFormat::supports_bit_depth`]), the plane count is wrong, a
    /// stride is smaller than the row's used width, or a plane buffer is too
    /// short for its rows.
    pub fn new(
        format: PixelFormat,
        width: u32,
        height: u32,
        bit_depth: u8,
        range: ColorRange,
        planes: Vec<Plane>,
    ) -> Result<Self, HwDecodeError> {
        let invalid = |message: &str| HwDecodeError::InvalidFrame {
            message: message.to_string(),
        };
        if width == 0 || height == 0 {
            return Err(invalid("frame dimensions must be non-zero"));
        }
        if !format.supports_bit_depth(bit_depth) {
            return Err(invalid(
                "bit depth is not representable in the pixel format",
            ));
        }
        if planes.len() != format.plane_count() {
            return Err(invalid("plane count does not match the pixel format"));
        }

        let bps = format.bytes_per_sample();
        let (cw, ch) = format.chroma_subsampling().chroma_dimensions(width, height);
        let (cw, ch) = (cw as usize, ch as usize);
        for (index, plane) in planes.iter().enumerate() {
            // Plane geometry: index 0 is luma; for biplanar formats index 1 is
            // the interleaved CbCr plane (two samples per chroma column); for
            // planar formats indexes 1/2 are the Cb/Cr planes.
            let (row_samples, rows) = match (format.plane_count(), index) {
                (_, 0) => (width as usize, height as usize),
                (2, 1) => (cw * 2, ch),
                (3, 1 | 2) => (cw, ch),
                // Unreachable: plane count was validated above.
                _ => unreachable!("plane index out of range for format"),
            };
            let row_bytes = row_samples
                .checked_mul(bps)
                .ok_or_else(|| invalid("plane row size overflows"))?;
            if plane.stride < row_bytes {
                return Err(invalid("plane stride is smaller than the row width"));
            }
            let required = plane
                .stride
                .checked_mul(rows - 1)
                .and_then(|n| n.checked_add(row_bytes))
                .ok_or_else(|| invalid("plane size overflows"))?;
            if plane.data.len() < required {
                return Err(invalid("plane buffer is shorter than its rows"));
            }
        }

        Ok(Self {
            format,
            width,
            height,
            bit_depth,
            range,
            signal: None,
            planes,
        })
    }

    /// The same picture with what its stream states about the samples.
    #[must_use]
    pub fn with_signal(mut self, signal: Option<VideoSignal>) -> Self {
        self.signal = signal;
        self
    }

    /// The pixel layout of the planes.
    #[must_use]
    pub fn format(&self) -> PixelFormat {
        self.format
    }

    /// The luma width in pixels (post conformance-window crop).
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// The luma height in pixels (post conformance-window crop).
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The per-sample bit depth (8 for NV12/I420, 9..=16 for the others).
    #[must_use]
    pub fn bit_depth(&self) -> u8 {
        self.bit_depth
    }

    /// The signal range of the samples (limited/studio vs full swing).
    #[must_use]
    pub fn range(&self) -> ColorRange {
        self.range
    }

    /// What the stream states about the samples, or `None` when it states
    /// nothing or the backend does not report it. The backends report it for
    /// HEVC and H.264 only.
    #[must_use]
    pub fn signal(&self) -> Option<VideoSignal> {
        self.signal
    }

    /// The planes, in format order (Y, then CbCr or Cb/Cr).
    #[must_use]
    pub fn planes(&self) -> &[Plane] {
        &self.planes
    }
}

// ── Decoder seam ────────────────────────────────────────────────────────────

/// A hardware still-frame decoder for one codec, obtained from [`decoder`].
///
/// `&mut self`: platform decoder sessions are stateful (reused contexts,
/// surface pools). `Send`: a decoder may be moved to a worker thread; none of
/// the planned backends hand out thread-affine handles.
pub trait HwStillDecoder: Send {
    /// Decodes one coded still picture to a [`DecodedFrame`].
    ///
    /// # Errors
    ///
    /// Returns [`HwDecodeError`] when the backend rejects the configuration,
    /// the coded picture is past the request's limits, the bitstream is
    /// malformed, or the platform decoder fails.
    fn decode_still(
        &mut self,
        request: &StillDecodeRequest<'_>,
    ) -> Result<DecodedFrame, HwDecodeError>;
}

/// Errors reported by hardware still-frame decode.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum HwDecodeError {
    /// No hardware decoder is available for the stream — none compiled in, the
    /// runtime probe (driver, entry point, codec support) failed, or the
    /// backend or its driver does not decode the stream's profile, coding tools,
    /// or geometry. This says nothing against the stream itself.
    #[error("no hardware decoder available for {codec}: {reason}")]
    Unavailable {
        /// The codec that was requested.
        codec: HwCodec,
        /// Why no decoder is available (which probe failed, or that no
        /// backend is compiled in).
        reason: String,
    },
    /// The coded picture is past [`StillDecodeRequest::limits`], and was refused
    /// before a surface was allocated for it. The stream may be well formed: a
    /// caller that trusts it can retry with a larger budget.
    #[error("hardware {codec} decode refused: {reason}")]
    LimitExceeded {
        /// The codec being decoded.
        codec: HwCodec,
        /// Which size was refused.
        reason: String,
    },
    /// The bitstream is malformed, or the platform decoder accepted the job and
    /// then failed.
    #[error("hardware {codec} decode failed: {message}")]
    Decode {
        /// The codec being decoded.
        codec: HwCodec,
        /// The backend's failure description.
        message: String,
    },
    /// A [`DecodedFrame`] failed validation (backend bug or corrupted
    /// output).
    #[error("invalid decoded frame: {message}")]
    InvalidFrame {
        /// What was inconsistent.
        message: String,
    },
}

// ── Video sequence seam ─────────────────────────────────────────────────────

/// The codec configuration record of a video-sequence decode session.
///
/// **The variant is the codec**, so a mismatched codec/config pair cannot be
/// constructed. Separate from [`CodecConfig`] deliberately: adding an `Avcc`
/// variant there would make "H.264 still image" representable, which is not a
/// rawshift use case and would ship an untested path.
///
/// The bytes are the record **body** as the container stores it, with no box
/// header — an `AVCDecoderConfigurationRecord` (ISO/IEC 14496-15 §5.3.3.1) or
/// an `HEVCDecoderConfigurationRecord` (§8.3.3.1). Both carry the parameter
/// sets and the NAL length-prefix width every [`VideoPacket::data`] of the
/// track uses, so a session cannot be opened without one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoConfig<'a> {
    /// An `avcC` record body; the codec is [`HwCodec::H264`].
    Avcc(&'a [u8]),
    /// An `hvcC` record body; the codec is [`HwCodec::Hevc`].
    Hvcc(&'a [u8]),
}

impl<'a> VideoConfig<'a> {
    /// The codec this configuration selects.
    #[must_use]
    pub fn codec(&self) -> HwCodec {
        match self {
            VideoConfig::Avcc(_) => HwCodec::H264,
            VideoConfig::Hvcc(_) => HwCodec::Hevc,
        }
    }

    /// The configuration record body.
    #[must_use]
    pub fn bytes(&self) -> &'a [u8] {
        match self {
            VideoConfig::Avcc(b) | VideoConfig::Hvcc(b) => b,
        }
    }
}

/// One access unit: the coded picture for a single presentation time.
///
/// `data` is the sample payload exactly as the container stores it — a
/// **length-prefixed** NAL stream, never Annex B — with the prefix width taken
/// from the session's [`VideoConfig`]. Exactly one coded picture per packet,
/// as ISO/IEC 14496-15 requires of a sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoPacket<'a> {
    /// The access unit's length-prefixed NAL units.
    pub data: &'a [u8],
    /// Container presentation timestamp, carried through to the frame this
    /// picture becomes and never used for ordering.
    pub pts: Option<i64>,
    /// Container decode timestamp. Diagnostics only: output order comes from
    /// the bitstream's picture order count, which is authoritative where a
    /// container's timestamps are absent or wrong.
    pub dts: Option<i64>,
    /// Whether the container marks this as a sync sample. Advisory; the
    /// bitstream decides.
    pub is_sync: bool,
}

/// A decoded picture in output (display) order, with the timestamp of the
/// packet it was coded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    frame: DecodedFrame,
    pts: Option<i64>,
    poc: i32,
}

/// What a coded stream itself states about how its samples are to be read.
///
/// Kept apart from [`DecodedFrame::range`], which has to pick a value: here a
/// caller can tell a stream that states studio range from one that states
/// nothing, and use what the container says for the second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoSignal {
    /// Whether samples use the full code range.
    pub full_range: bool,
    /// The CICP matrix coefficients (ITU-T H.273), when stated. 2 means
    /// unspecified.
    pub matrix_coefficients: Option<u8>,
}

impl VideoFrame {
    /// Wrap a decoded picture with its timing.
    #[must_use]
    pub fn new(frame: DecodedFrame, pts: Option<i64>, poc: i32) -> Self {
        Self { frame, pts, poc }
    }

    /// The same picture with what its stream states about the samples.
    #[must_use]
    pub fn with_signal(mut self, signal: Option<VideoSignal>) -> Self {
        self.frame = self.frame.with_signal(signal);
        self
    }

    /// What the stream states about the samples: the
    /// [`signal`](DecodedFrame::signal) of the picture.
    #[must_use]
    pub fn signal(&self) -> Option<VideoSignal> {
        self.frame.signal()
    }

    /// The decoded picture.
    #[must_use]
    pub fn frame(&self) -> &DecodedFrame {
        &self.frame
    }

    /// Take ownership of the decoded picture.
    #[must_use]
    pub fn into_frame(self) -> DecodedFrame {
        self.frame
    }

    /// The `pts` of the packet this picture was coded from.
    #[must_use]
    pub fn pts(&self) -> Option<i64> {
        self.pts
    }

    /// The picture order count derived from the bitstream.
    ///
    /// Strictly increasing across the frames emitted between two random access
    /// points, which makes it the reliable ordering key even for a container
    /// whose timestamps are missing or wrong.
    #[must_use]
    pub fn poc(&self) -> i32 {
        self.poc
    }
}

/// A hardware decoder for one coded video sequence, from [`video_decoder`].
///
/// **Send-packet / receive-frame**, because coded order and output order
/// differ whenever a stream reorders (B pictures, hierarchical GOPs): one
/// [`send_packet`](Self::send_packet) may make zero, one, or several frames
/// available. Drive it as:
///
/// ```text
/// for packet in access_units {
///     decoder.send_packet(&packet)?;
///     while let Some(frame) = decoder.receive_frame()? { sink(frame); }
/// }
/// decoder.flush()?;
/// while let Some(frame) = decoder.receive_frame()? { sink(frame); }
/// ```
///
/// **This decoder owns the picture buffer and emits frames in output order**,
/// because VAAPI is a slice-level API: the caller must hand it fully-formed
/// picture parameters including the reference lists, so the buffer and the
/// ordering cannot live above it. Callers must not reorder the output;
/// [`VideoFrame::poc`] is already monotonic within a coded video sequence.
pub trait HwVideoDecoder: Send {
    /// The codec this session decodes.
    fn codec(&self) -> HwCodec;

    /// Submit one access unit, making zero or more frames available to
    /// [`receive_frame`](Self::receive_frame).
    ///
    /// After [`reset`](Self::reset), packets before the next random access
    /// point reference pictures that no longer exist; they are dropped and
    /// `Ok(())` returned, so seeking into the middle of a group of pictures is
    /// not an error.
    ///
    /// # Errors
    ///
    /// [`HwDecodeError::Decode`] when the access unit is malformed or refers to
    /// a picture that is known to be missing. H.264 and HEVC do not always show
    /// that one is, and frames can then be wrong, or come out in the wrong
    /// order, without an error. [`HwDecodeError::Unavailable`] when the access
    /// unit is intact but outside what the backend decodes. That covers in-band parameter sets that change the
    /// stream to something the driver cannot decode. [`HwDecodeError::LimitExceeded`] when the pictures that the
    /// stream keeps are too large together.
    ///
    /// The session stays usable after each of them. If later pictures can refer
    /// to the one that failed, packets are dropped with `Ok(())` up to the next
    /// random access point, so an error here can stand for more than one frame.
    fn send_packet(&mut self, packet: &VideoPacket<'_>) -> Result<(), HwDecodeError>;

    /// Take the next frame in output order, or `None` when none is ready.
    ///
    /// `None` is the normal state while a reordering stream fills its buffer:
    /// it means "not yet", not "end of stream". Only [`flush`](Self::flush)
    /// establishes the latter.
    ///
    /// # Errors
    ///
    /// [`HwDecodeError::Decode`] when reading a decoded surface back fails,
    /// or [`HwDecodeError::InvalidFrame`] when the readback is inconsistent.
    fn receive_frame(&mut self) -> Result<Option<VideoFrame>, HwDecodeError>;

    /// Signal end of stream: every picture still held for output becomes
    /// available to [`receive_frame`](Self::receive_frame).
    ///
    /// Without this the last frames of every reordering stream are never
    /// emitted. The session stays usable — a later
    /// [`send_packet`](Self::send_packet) starts a new coded video sequence
    /// and must begin at a random access point.
    ///
    /// # Errors
    ///
    /// As [`send_packet`](Self::send_packet).
    fn flush(&mut self) -> Result<(), HwDecodeError>;

    /// Discard all decoder state **without** emitting pending frames — the
    /// seek path.
    ///
    /// Reference pictures and queued output are dropped; the parameter sets
    /// from the session's [`VideoConfig`] are retained.
    fn reset(&mut self);
}

// ── Backend discovery ───────────────────────────────────────────────────────

/// Returns a decoder for `codec`, or `None` when no compiled-in backend can
/// decode it at runtime.
///
/// With the VideoToolbox backend compiled in (`videotoolbox`, or `hw` on
/// macOS/iOS), this answers from `VTIsHardwareDecodeSupported` — so AV1 is
/// reported only on hardware that actually has an AV1 decode block (M3 /
/// A17 Pro and later), while HEVC keeps working on older machines.
///
/// With the VAAPI backend compiled in (`vaapi`, or `hw` on linux-gnu), this
/// dlopens libva on first use and answers from the driver's actual
/// profile/entrypoint list; missing libraries, render nodes, or driver
/// support all degrade to `None` (never a link or startup failure).
///
/// MediaCodec lands as a separate issue; without a backend this returns
/// `None` everywhere.
#[must_use]
pub fn decoder(codec: HwCodec) -> Option<Box<dyn HwStillDecoder>> {
    #[cfg(hwdec_backend = "videotoolbox")]
    {
        videotoolbox::decoder(codec)
    }
    #[cfg(hwdec_backend = "vaapi")]
    {
        vaapi::decoder(codec)
    }
    #[cfg(not(any(hwdec_backend = "videotoolbox", hwdec_backend = "vaapi")))]
    {
        let _ = codec;
        None
    }
}

/// Opens a video-sequence decoder for `config`.
///
/// The configuration record is parsed and validated up front — parameter sets,
/// profile, bit depth, chroma format — and the driver is probed for the
/// matching profile, so an unsupported stream fails here rather than on the
/// first packet.
///
/// Unlike [`decoder`] this returns a `Result`: the caller supplied a real
/// configuration record, so there is a specific, reportable reason for
/// failure, and a consumer needs it for its own error surface.
///
/// # Errors
///
/// [`HwDecodeError::Unavailable`] when no backend with a sequence path is
/// compiled in (only VAAPI has one so far), or when the driver or the backend
/// does not decode the stream, and [`HwDecodeError::Decode`] when the
/// configuration record is malformed.
pub fn video_decoder(config: VideoConfig<'_>) -> Result<Box<dyn HwVideoDecoder>, HwDecodeError> {
    #[cfg(hwdec_backend = "vaapi")]
    {
        vaapi::video_decoder(config)
    }
    #[cfg(not(hwdec_backend = "vaapi"))]
    {
        Err(HwDecodeError::Unavailable {
            codec: config.codec(),
            reason: "this build has no hardware backend that decodes video sequences".to_string(),
        })
    }
}

/// The codecs [`video_decoder`] can open a session for on this machine.
///
/// Empty when no backend with a sequence path is compiled in (only VAAPI has
/// one so far), or when the runtime probe finds no usable driver — never a link or startup failure.
#[must_use]
pub fn available_video_codecs() -> &'static [HwCodec] {
    #[cfg(hwdec_backend = "vaapi")]
    {
        vaapi::available_video_codecs()
    }
    #[cfg(not(hwdec_backend = "vaapi"))]
    {
        &[]
    }
}

/// The platform backend compiled into this build and usable at runtime, or
/// `None`.
///
/// Reports `Some` only when the runtime probe succeeds (e.g. VideoToolbox
/// reporting hardware decode for at least one codec, or VAAPI's dlopen
/// finding a driver with at least one supported codec at the VLD entry
/// point).
#[must_use]
pub fn backend() -> Option<HwBackend> {
    #[cfg(hwdec_backend = "videotoolbox")]
    {
        videotoolbox::backend()
    }
    #[cfg(hwdec_backend = "vaapi")]
    {
        vaapi::backend()
    }
    #[cfg(not(any(hwdec_backend = "videotoolbox", hwdec_backend = "vaapi")))]
    {
        None
    }
}

/// The codecs [`decoder`] can currently return a decoder for, per the
/// runtime probe (`VTIsHardwareDecodeSupported` for VideoToolbox,
/// `vaQueryConfigProfiles` for VAAPI).
///
/// Empty when no backend is compiled in or usable.
#[must_use]
pub fn available_codecs() -> &'static [HwCodec] {
    #[cfg(hwdec_backend = "videotoolbox")]
    {
        videotoolbox::available_codecs()
    }
    #[cfg(hwdec_backend = "vaapi")]
    {
        vaapi::available_codecs()
    }
    #[cfg(not(any(hwdec_backend = "videotoolbox", hwdec_backend = "vaapi")))]
    {
        &[]
    }
}

/// Whether HEVC `nal_units` hold a sequence parameter set that enables scaling
/// lists.
///
/// The VAAPI backend decodes such a stream, but that has not been checked on a
/// device. A caller with a software decoder can use this to ask that one first.
///
/// Each unit is a whole NAL unit, without a start code or length prefix. One that
/// cannot be read does not count: a backend refuses it anyway.
#[must_use]
pub fn hevc_uses_scaling_lists<'a>(nal_units: impl IntoIterator<Item = &'a [u8]>) -> bool {
    use bitstream::hevc;

    nal_units.into_iter().any(|nal| {
        hevc::nal_type(nal) == Ok(hevc::NAL_SPS)
            && hevc::parse_sps(nal).is_ok_and(|sps| sps.scaling_lists.is_some())
    })
}

/// What the parameter sets of an HEVC picture state about its samples, for a
/// backend whose platform parses them itself. `record` is the `hvcC` body and
/// `payload` the coded picture.
///
/// The last sequence parameter set counts, so one in the payload wins over the
/// record, as in the VAAPI backend. What cannot be read states nothing: refusing
/// the stream is left to the platform.
#[cfg(any(test, hwdec_backend = "videotoolbox"))]
fn hevc_video_signal(record: &[u8], payload: &[u8]) -> Option<VideoSignal> {
    use bitstream::hevc;

    let record = hevc::parse_hvcc(record).ok()?;
    let coded = hevc::split_length_prefixed(payload, record.nal_length_size).ok()?;
    let configured = record.nal_units.iter().map(Vec::as_slice);
    let sps = configured
        .chain(coded)
        .rfind(|nal| hevc::nal_type(nal) == Ok(hevc::NAL_SPS))?;
    hevc::parse_sps(sps).ok()?.video_signal
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── stub behaviour (builds with no selected backend) ────────────────────

    #[cfg(not(any(hwdec_backend = "videotoolbox", hwdec_backend = "vaapi")))]
    #[test]
    fn stub_has_no_decoder_for_any_codec() {
        assert!(decoder(HwCodec::Hevc).is_none());
        assert!(decoder(HwCodec::Av1).is_none());
    }

    #[cfg(not(any(hwdec_backend = "videotoolbox", hwdec_backend = "vaapi")))]
    #[test]
    fn stub_reports_no_backend_and_no_codecs() {
        assert_eq!(backend(), None);
        assert!(available_codecs().is_empty());
    }

    // ── backend discovery consistency (any build) ───────────────────────────

    /// `decoder()`, `backend()`, and `available_codecs()` must agree with
    /// each other whether or not a platform backend/driver is present.
    #[test]
    fn discovery_entry_points_are_consistent() {
        let codecs = available_codecs();
        assert_eq!(
            backend().is_some(),
            !(codecs.is_empty() && available_video_codecs().is_empty())
        );
        for codec in [HwCodec::Hevc, HwCodec::Av1, HwCodec::H264] {
            assert_eq!(
                decoder(codec).is_some(),
                codecs.contains(&codec),
                "decoder({codec}) must match available_codecs()"
            );
        }
    }

    /// VideoToolbox decodes stills but has no sequence path yet, so the
    /// sequence seam must refuse on it exactly as on a build with no backend.
    #[cfg(not(hwdec_backend = "vaapi"))]
    #[test]
    fn sequence_seam_is_unavailable_without_a_sequence_backend() {
        assert!(available_video_codecs().is_empty());
        for config in [VideoConfig::Hvcc(&[]), VideoConfig::Avcc(&[])] {
            assert!(matches!(
                video_decoder(config),
                Err(HwDecodeError::Unavailable { codec, .. }) if codec == config.codec()
            ));
        }
    }

    // ── request construction ────────────────────────────────────────────────

    #[test]
    fn codec_is_implied_by_the_config_variant() {
        let hvcc = [0x01u8, 0x02];
        let av1c = [0x81u8];
        assert_eq!(CodecConfig::Hvcc(&hvcc).codec(), HwCodec::Hevc);
        assert_eq!(CodecConfig::Av1c(&av1c).codec(), HwCodec::Av1);
        assert_eq!(CodecConfig::Hvcc(&hvcc).bytes(), &hvcc);

        let request = StillDecodeRequest {
            config: CodecConfig::Hvcc(&hvcc),
            payload: &[0, 0, 0, 1, 0x26],
            width: 64,
            height: 48,
            bit_depth: 8,
            chroma: ChromaSubsampling::Cs420,
            limits: DecodeLimits::new(),
        };
        assert_eq!(request.codec(), HwCodec::Hevc);
    }

    // ── frame validation ────────────────────────────────────────────────────

    fn plane(len: usize, stride: usize) -> Plane {
        Plane {
            data: vec![0u8; len],
            stride,
        }
    }

    #[test]
    fn i420_frame_validates() {
        // 5x3 luma → 3x2 chroma (ceiling division).
        let frame = DecodedFrame::new(
            PixelFormat::I420,
            5,
            3,
            8,
            ColorRange::Limited,
            vec![plane(15, 5), plane(6, 3), plane(6, 3)],
        )
        .expect("valid I420 frame");
        assert_eq!(frame.format(), PixelFormat::I420);
        assert_eq!((frame.width(), frame.height()), (5, 3));
        assert_eq!(frame.planes().len(), 3);
    }

    #[test]
    fn nv12_frame_validates_with_padded_stride() {
        // 4x4 luma with a 8-byte stride; interleaved CbCr plane is 2x2 pairs.
        let frame = DecodedFrame::new(
            PixelFormat::Nv12,
            4,
            4,
            8,
            ColorRange::Full,
            vec![plane(8 * 3 + 4, 8), plane(4 * 2, 4)],
        )
        .expect("valid NV12 frame");
        assert_eq!(frame.range(), ColorRange::Full);
        assert_eq!(frame.planes()[0].stride, 8);
    }

    // ── what the stream states ──────────────────────────────────────────────

    // 64x64 pictures by x265, with `colormatrix=bt709` in 8 bits and
    // `colormatrix=bt2020nc` in 10 bits.
    const SPS_BT709: &[u8] = &[
        0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9f, 0xa8, 0x00, 0x00, 0x03, 0x00,
        0x00, 0x1e, 0xa0, 0x20, 0x81, 0x05, 0x96, 0xea, 0x49, 0x32, 0xbc, 0x05, 0xa8, 0x08, 0x08,
        0x08, 0x20, 0x00, 0x00, 0x03, 0x00, 0x20, 0x00, 0x00, 0x03, 0x00, 0x21,
    ];
    const SPS_BT2020: &[u8] = &[
        0x42, 0x01, 0x01, 0x04, 0x08, 0x00, 0x00, 0x03, 0x00, 0x9d, 0xa8, 0x00, 0x00, 0x03, 0x00,
        0x00, 0x1e, 0xa0, 0x20, 0x81, 0x04, 0xd9, 0x6e, 0xa4, 0x93, 0x2b, 0xc0, 0x5a, 0x84, 0x87,
        0x04, 0x82, 0x00, 0x00, 0x03, 0x00, 0x02, 0x00, 0x00, 0x03, 0x00, 0x02, 0x10,
    ];

    /// An `hvcC` record with 4-byte prefixes that holds `sets`.
    fn hvcc(sets: &[&[u8]]) -> Vec<u8> {
        let mut record = vec![0u8; 23];
        record[0] = 1;
        record[21] = 3;
        record[22] = sets.len() as u8;
        for set in sets {
            record.extend_from_slice(&[set[0] >> 1, 0, 1]);
            record.extend_from_slice(&(set.len() as u16).to_be_bytes());
            record.extend_from_slice(set);
        }
        record
    }

    fn length_prefixed(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter()
            .flat_map(|nal| [&(nal.len() as u32).to_be_bytes()[..], nal].concat())
            .collect()
    }

    #[test]
    fn the_signal_of_a_picture_comes_from_its_last_sequence_parameter_set() {
        const SLICE: &[u8] = &[19 << 1, 1, 0];
        let signal =
            |sets: &[&[u8]], nals: &[&[u8]]| hevc_video_signal(&hvcc(sets), &length_prefixed(nals));
        let states = |matrix_coefficients| {
            Some(VideoSignal {
                full_range: false,
                matrix_coefficients: Some(matrix_coefficients),
            })
        };
        assert_eq!(signal(&[SPS_BT709], &[SLICE]), states(1));
        assert_eq!(signal(&[SPS_BT2020], &[SLICE]), states(9));
        assert_eq!(signal(&[], &[SPS_BT2020, SLICE]), states(9));
        assert_eq!(signal(&[SPS_BT709], &[SPS_BT2020, SLICE]), states(9));
        assert_eq!(signal(&[SPS_BT709, SPS_BT2020], &[SLICE]), states(9));

        assert_eq!(signal(&[], &[SLICE]), None);
        assert_eq!(signal(&[&SPS_BT709[..20]], &[SLICE]), None, "cut short");
        assert_eq!(hevc_video_signal(&[], &[]), None);
    }

    #[test]
    fn a_video_frame_reports_the_signal_of_its_picture() {
        let signal = Some(VideoSignal {
            full_range: true,
            matrix_coefficients: Some(9),
        });
        let planes = vec![plane(4, 2), plane(2, 2)];
        let still = DecodedFrame::new(PixelFormat::Nv12, 2, 2, 8, ColorRange::Full, planes)
            .expect("valid NV12 frame");
        assert_eq!(still.signal(), None);

        let still = still.with_signal(signal);
        assert_eq!(still.signal(), signal);
        let video = VideoFrame::new(still, None, 0);
        assert_eq!(video.signal(), signal);
        let video = video.with_signal(None);
        assert_eq!((video.signal(), video.into_frame().signal()), (None, None));
    }

    #[test]
    fn p010_requires_high_bit_depth_and_i420_requires_8() {
        // P010 with bit depth 8 is inconsistent.
        let err = DecodedFrame::new(
            PixelFormat::P010,
            2,
            2,
            8,
            ColorRange::Limited,
            vec![plane(8, 4), plane(4, 4)],
        )
        .unwrap_err();
        assert!(matches!(err, HwDecodeError::InvalidFrame { .. }));

        // I420 with bit depth 10 is inconsistent.
        assert!(
            DecodedFrame::new(
                PixelFormat::I420,
                2,
                2,
                10,
                ColorRange::Limited,
                vec![plane(4, 2), plane(1, 1), plane(1, 1)],
            )
            .is_err()
        );

        // P010 at 10 bits with correctly sized 16-bit planes is fine.
        assert!(
            DecodedFrame::new(
                PixelFormat::P010,
                2,
                2,
                10,
                ColorRange::Limited,
                vec![plane(8, 4), plane(4, 4)],
            )
            .is_ok()
        );
    }

    #[test]
    fn p210_chroma_is_half_as_wide_and_just_as_high() {
        assert_eq!(
            PixelFormat::P210.chroma_subsampling(),
            ChromaSubsampling::Cs422
        );
        // 5x3 luma, and 3x3 pairs of chroma, in 16-bit words.
        let frame = |chroma_rows: usize, bit_depth| {
            DecodedFrame::new(
                PixelFormat::P210,
                5,
                3,
                bit_depth,
                ColorRange::Limited,
                vec![plane(30, 10), plane(12 * chroma_rows, 12)],
            )
        };
        assert!(frame(3, 10).is_ok());
        assert!(frame(2, 10).is_err(), "the height of 4:2:0 chroma");
        assert!(frame(3, 8).is_err());
    }

    #[test]
    fn frame_rejects_wrong_plane_count_and_short_planes() {
        // I420 with two planes.
        assert!(
            DecodedFrame::new(
                PixelFormat::I420,
                2,
                2,
                8,
                ColorRange::Limited,
                vec![plane(4, 2), plane(1, 1)],
            )
            .is_err()
        );
        // Luma plane one byte short.
        assert!(
            DecodedFrame::new(
                PixelFormat::I420,
                2,
                2,
                8,
                ColorRange::Limited,
                vec![plane(3, 2), plane(1, 1), plane(1, 1)],
            )
            .is_err()
        );
        // Stride smaller than the row width.
        assert!(
            DecodedFrame::new(
                PixelFormat::I420,
                4,
                2,
                8,
                ColorRange::Limited,
                vec![plane(8, 3), plane(2, 2), plane(2, 2)],
            )
            .is_err()
        );
        // Zero dimensions.
        assert!(
            DecodedFrame::new(
                PixelFormat::I420,
                0,
                2,
                8,
                ColorRange::Limited,
                vec![plane(0, 0), plane(0, 0), plane(0, 0)],
            )
            .is_err()
        );
    }

    // ── error surface ───────────────────────────────────────────────────────

    #[test]
    fn errors_name_the_codec() {
        let err = HwDecodeError::Unavailable {
            codec: HwCodec::Hevc,
            reason: "no backend compiled in".to_string(),
        };
        let text = err.to_string();
        assert!(text.contains("HEVC"), "{text}");
        assert!(text.contains("no backend compiled in"), "{text}");

        assert_eq!(HwCodec::Av1.to_string(), "AV1");
        assert_eq!(HwBackend::Vaapi.to_string(), "VAAPI");
    }
}
