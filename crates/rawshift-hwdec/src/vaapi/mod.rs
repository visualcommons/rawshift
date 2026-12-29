//! VAAPI (libva) still-frame decode backend for linux-gnu.
//!
//! ## Runtime model
//!
//! libva is **dlopen'd at runtime** (`libva.so.2` + `libva-drm.so.2` via
//! [`sys::runtime`]); nothing links against it. When the libraries, a usable
//! `/dev/dri/renderD*` node, or the VLD entry points are missing, the crate
//! degrades to [`decoder`]`() == None` — never a link or startup failure, so
//! headless/CI machines are safe.
//!
//! ## Codec scope (see `hevc`/`h264`/`av1` module docs for the precise contract)
//!
//! - **HEVC** Main / Main 10 still pictures (HEIC): IRAP intra frame(s),
//!   4:2:0, 8/10-bit → NV12 / P010. Monochrome is in neither profile.
//! - **HEVC** Main 4:2:2 10 still pictures → P210. The driver gives a packed
//!   Y210 surface, which is split on readback. Not yet run on a device.
//! - **HEVC** sequences of the same profiles, with P and B pictures.
//!   Run on an AMD GPU only, at 4:2:0.
//! - **H.264** Baseline, Main, and High, 8-bit 4:2:0, on the sequence seam only:
//!   I, P, and B frames, with or without MBAFF → NV12. Run on an AMD GPU only.
//! - **AV1** Profile 0 (Main) still pictures (AVIF): one intra frame, any
//!   tiling, optional film grain, 8/10-bit 4:2:0 or monochrome → NV12 /
//!   P010.
//!
//! Streams outside this scope, and geometries the driver opens no session for,
//! fail with a descriptive [`HwDecodeError::Unavailable`]. A picture past the
//! request's limits is [`HwDecodeError::LimitExceeded`]. Malformed streams and
//! failures of an accepted job are [`HwDecodeError::Decode`]. Driver rejections
//! surface the libva status string.
//!
//! ## GPU vendor coverage
//!
//! VAAPI covers Intel (media-driver/i965) and AMD (Mesa radeonsi) natively.
//! **NVIDIA GPUs are supported through the maintained
//! [`nvidia-vaapi-driver`](https://github.com/elFarto/nvidia-vaapi-driver)
//! translation layer over NVDEC** — install it and this backend picks it up
//! through the same dlopen path; no rawshift changes needed (see
//! `docs/SUPPORT.md`, "NVDEC" justification).
//!
//! ## Safety boundary
//!
//! All `unsafe` in this backend is FFI: the dlopen/symbol resolution in
//! [`sys`] and the libva call sites in this file, each with a documented
//! invariant. The bitstream parsers ([`bits`], [`hevc`], [`h264`], [`av1`]) are safe
//! Rust.

pub(crate) mod sys;
mod video;

use std::ffi::c_int;
use std::fs::File;
use std::os::fd::AsRawFd;
use std::sync::OnceLock;

use crate::bitstream::dpb::{H264Plan, HevcPlan};
use crate::bitstream::{
    av1, bits, check_limits, check_surfaces, decode_err, h264, header_err, hevc, unavailable,
};
use crate::{
    CodecConfig, ColorRange, DecodeLimits, DecodedFrame, HwBackend, HwCodec, HwDecodeError,
    HwStillDecoder, PixelFormat, Plane, StillDecodeRequest,
};

// ── Public backend surface (called from lib.rs) ─────────────────────────────

/// Backend hook for [`crate::decoder`].
pub fn decoder(codec: HwCodec) -> Option<Box<dyn HwStillDecoder>> {
    let caps = probe();
    let supported = match codec {
        HwCodec::Hevc => caps.hevc_any(),
        HwCodec::Av1 => caps.av1_profile0,
        // H.264 exists only on the sequence seam: no rawshift still format
        // uses it, so offering a still decoder would advertise an untested
        // path. See `HwCodec`'s "Seams" documentation.
        HwCodec::H264 => false,
    };
    if !supported {
        return None;
    }
    Some(Box::new(VaapiStillDecoder::open(codec).ok()?))
}

/// Backend hook for [`crate::backend`].
pub fn backend() -> Option<HwBackend> {
    let caps = probe();
    (caps.hevc_any() || caps.av1_profile0 || caps.h264_any()).then_some(HwBackend::Vaapi)
}

/// Backend hook for [`crate::available_codecs`].
pub fn available_codecs() -> &'static [HwCodec] {
    const NONE: &[HwCodec] = &[];
    const HEVC_ONLY: &[HwCodec] = &[HwCodec::Hevc];
    const AV1_ONLY: &[HwCodec] = &[HwCodec::Av1];
    const BOTH: &[HwCodec] = &[HwCodec::Hevc, HwCodec::Av1];
    let caps = probe();
    match (caps.hevc_any(), caps.av1_profile0) {
        (true, true) => BOTH,
        (true, false) => HEVC_ONLY,
        (false, true) => AV1_ONLY,
        (false, false) => NONE,
    }
}

/// Backend hook for [`crate::video_decoder`].
pub fn video_decoder(
    config: crate::VideoConfig<'_>,
) -> Result<Box<dyn crate::HwVideoDecoder>, HwDecodeError> {
    video::open(config)
}

/// Backend hook for [`crate::available_video_codecs`].
///
/// Reports only what [`video_decoder`] can actually open.
pub fn available_video_codecs() -> &'static [HwCodec] {
    let caps = probe();
    match (caps.hevc_any(), caps.h264_any()) {
        (true, true) => &[HwCodec::Hevc, HwCodec::H264],
        (true, false) => &[HwCodec::Hevc],
        (false, true) => &[HwCodec::H264],
        (false, false) => &[],
    }
}

// ── Runtime probe ───────────────────────────────────────────────────────────

/// What the driver actually decodes, per `vaQueryConfigProfiles` +
/// `vaQueryConfigEntrypoints` (VLD).
#[derive(Debug, Clone, Copy, Default)]
struct Caps {
    hevc_main: bool,
    hevc_main10: bool,
    hevc_main422_10: bool,
    av1_profile0: bool,
    h264_constrained_baseline: bool,
    h264_main: bool,
    h264_high: bool,
}

impl Caps {
    /// Whether the driver decodes HEVC at any profile rawshift accepts.
    fn hevc_any(&self) -> bool {
        self.hevc_main || self.hevc_main10 || self.hevc_main422_10
    }

    /// Refuses an HEVC `profile` that the driver does not decode.
    fn require_hevc(&self, profile: sys::VAProfile) -> Result<(), HwDecodeError> {
        let (supported, name) = match profile {
            sys::VA_PROFILE_HEVC_MAIN => (self.hevc_main, "Main"),
            sys::VA_PROFILE_HEVC_MAIN10 => (self.hevc_main10, "Main 10"),
            sys::VA_PROFILE_HEVC_MAIN422_10 => (self.hevc_main422_10, "Main 4:2:2 10"),
            _ => (false, "requested"),
        };
        if supported {
            return Ok(());
        }
        Err(unavailable(
            HwCodec::Hevc,
            format!("the driver lacks the HEVC {name} profile at VLD"),
        ))
    }

    /// Whether the driver decodes H.264 at any profile rawshift accepts.
    fn h264_any(&self) -> bool {
        self.h264_constrained_baseline || self.h264_main || self.h264_high
    }

    /// The profile to decode an H.264 stream of `sps` with: its own, or one that the driver
    /// has and that includes it.
    fn h264_profile(&self, sps: &h264::Sps) -> Result<sys::VAProfile, HwDecodeError> {
        sps.require_in_scope()
            .map_err(|e| header_err(HwCodec::H264, e))?;
        let profiles = [
            (
                self.h264_constrained_baseline,
                sys::VA_PROFILE_H264_CONSTRAINED_BASELINE,
            ),
            (self.h264_main, sys::VA_PROFILE_H264_MAIN),
            (self.h264_high, sys::VA_PROFILE_H264_HIGH),
        ];
        let own = match sps.profile_idc {
            66 => 0,
            77 | 88 => 1,
            _ => 2,
        };
        profiles[own..]
            .iter()
            .find(|(supported, _)| *supported)
            .map(|&(_, profile)| profile)
            .ok_or_else(|| {
                unavailable(
                    HwCodec::H264,
                    format!(
                        "the driver lacks an H.264 profile at VLD for profile_idc {}",
                        sps.profile_idc
                    ),
                )
            })
    }
}

/// Probe once per process: dlopen, open a render node, init a display,
/// query profiles/entrypoints, terminate. Hardware does not change at
/// runtime, so the result is cached.
fn probe() -> Caps {
    static CAPS: OnceLock<Caps> = OnceLock::new();
    *CAPS.get_or_init(|| probe_uncached().unwrap_or_default())
}

fn probe_uncached() -> Option<Caps> {
    let display = VaDisplay::open().ok()?;
    let rt = display.rt;
    let dpy = display.dpy;

    // SAFETY: `dpy` is a valid, initialised display owned by `display`;
    // vaMaxNumProfiles only reads driver metadata.
    let max_profiles = unsafe { (rt.vaMaxNumProfiles)(dpy) };
    if max_profiles <= 0 {
        return None;
    }
    let mut profiles = vec![0 as sys::VAProfile; max_profiles as usize];
    let mut num_profiles: c_int = 0;
    // SAFETY: `profiles` has room for vaMaxNumProfiles entries as the API
    // requires; both out-pointers reference live stack/heap storage.
    let status =
        unsafe { (rt.vaQueryConfigProfiles)(dpy, profiles.as_mut_ptr(), &raw mut num_profiles) };
    if status != sys::VA_STATUS_SUCCESS {
        return None;
    }
    profiles.truncate(num_profiles.max(0) as usize);

    let mut caps = Caps::default();
    for &profile in &profiles {
        let interesting = matches!(
            profile,
            sys::VA_PROFILE_HEVC_MAIN
                | sys::VA_PROFILE_HEVC_MAIN10
                | sys::VA_PROFILE_HEVC_MAIN422_10
                | sys::VA_PROFILE_AV1_PROFILE0
                | sys::VA_PROFILE_H264_CONSTRAINED_BASELINE
                | sys::VA_PROFILE_H264_MAIN
                | sys::VA_PROFILE_H264_HIGH
        );
        if !interesting {
            continue;
        }
        if !display.has_vld_entrypoint(profile) {
            continue;
        }
        match profile {
            sys::VA_PROFILE_HEVC_MAIN => caps.hevc_main = true,
            sys::VA_PROFILE_HEVC_MAIN10 => caps.hevc_main10 = true,
            sys::VA_PROFILE_HEVC_MAIN422_10 => caps.hevc_main422_10 = true,
            sys::VA_PROFILE_AV1_PROFILE0 => caps.av1_profile0 = true,
            sys::VA_PROFILE_H264_CONSTRAINED_BASELINE => caps.h264_constrained_baseline = true,
            sys::VA_PROFILE_H264_MAIN => caps.h264_main = true,
            sys::VA_PROFILE_H264_HIGH => caps.h264_high = true,
            _ => {}
        }
    }
    Some(caps)
}

// ── Display session ─────────────────────────────────────────────────────────

/// An initialised VA display over an open DRM render node. Terminated on
/// drop; the `File` (and thus the fd libva borrowed) outlives the display
/// because `Drop::drop` runs before the fields are dropped.
struct VaDisplay {
    rt: &'static sys::Runtime,
    dpy: sys::VADisplay,
    _node: File,
}

impl VaDisplay {
    /// dlopen libva, open the first usable DRM render node, and initialise
    /// a display on it.
    fn open() -> Result<Self, String> {
        let rt = sys::runtime().ok_or("libva.so.2 / libva-drm.so.2 not loadable")?;
        let mut last_err = String::from("no /dev/dri render node found");
        for minor in 128..136 {
            let path = format!("/dev/dri/renderD{minor}");
            let node = match File::options().read(true).write(true).open(&path) {
                Ok(file) => file,
                Err(e) => {
                    if std::path::Path::new(&path).exists() {
                        last_err = format!("{path}: {e}");
                    }
                    continue;
                }
            };
            // SAFETY: `node` is an open DRM fd that stays open for the
            // whole life of the returned display (owned by `VaDisplay`).
            // vaGetDisplayDRM only wraps the fd; it does not take ownership.
            let dpy = unsafe { (rt.vaGetDisplayDRM)(node.as_raw_fd()) };
            if dpy.is_null() {
                last_err = format!("{path}: vaGetDisplayDRM returned null");
                continue;
            }
            let (mut major, mut minor_ver): (c_int, c_int) = (0, 0);
            // SAFETY: `dpy` is a fresh display from vaGetDisplayDRM; the two
            // out-pointers reference live stack variables.
            let status = unsafe { (rt.vaInitialize)(dpy, &raw mut major, &raw mut minor_ver) };
            if status != sys::VA_STATUS_SUCCESS {
                last_err = format!("{path}: vaInitialize: {}", rt.error_str(status));
                continue;
            }
            return Ok(VaDisplay {
                rt,
                dpy,
                _node: node,
            });
        }
        Err(last_err)
    }

    /// Whether `profile` has the VLD (decode) entry point.
    fn has_vld_entrypoint(&self, profile: sys::VAProfile) -> bool {
        // SAFETY: valid display; reads driver metadata only.
        let max = unsafe { (self.rt.vaMaxNumEntrypoints)(self.dpy) };
        if max <= 0 {
            return false;
        }
        let mut entrypoints = vec![0 as sys::VAEntrypoint; max as usize];
        let mut num: c_int = 0;
        // SAFETY: `entrypoints` has room for vaMaxNumEntrypoints entries as
        // the API requires; out-pointers reference live storage.
        let status = unsafe {
            (self.rt.vaQueryConfigEntrypoints)(
                self.dpy,
                profile,
                entrypoints.as_mut_ptr(),
                &raw mut num,
            )
        };
        status == sys::VA_STATUS_SUCCESS
            && entrypoints[..num.max(0) as usize].contains(&sys::VA_ENTRYPOINT_VLD)
    }
}

impl Drop for VaDisplay {
    fn drop(&mut self) {
        // SAFETY: `dpy` was successfully initialised and is terminated
        // exactly once here; the DRM fd is still open (`_node` drops after
        // this function returns).
        unsafe { (self.rt.vaTerminate)(self.dpy) };
    }
}

// ── Decoder ─────────────────────────────────────────────────────────────────

/// Key of a reusable decode session (config + context + surfaces).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionKey {
    profile: sys::VAProfile,
    width: u32,
    height: u32,
    rt_format: u32,
    fourcc: u32,
    num_surfaces: u32,
}

impl SessionKey {
    /// For an HEVC picture whose sequence needs `surfaces`. Refuses one that a driver with
    /// `caps` lacks the profile for, or that does not fit `limits`.
    fn of_hevc(
        caps: &Caps,
        picture: &hevc::Picture<'_>,
        surfaces: usize,
        limits: &DecodeLimits,
    ) -> Result<Self, HwDecodeError> {
        let codec = HwCodec::Hevc;
        let (sps, pps) = (&picture.sps, &picture.pps);
        let (profile, rt_format, fourcc) =
            hevc_surface(sps, pps).map_err(|e| header_err(codec, e))?;
        caps.require_hevc(profile)?;
        let (width, height) = (
            sps.pic_width_in_luma_samples,
            sps.pic_height_in_luma_samples,
        );
        check_limits(codec, limits, width, height)?;
        Ok(Self {
            profile,
            width,
            height,
            rt_format,
            fourcc,
            num_surfaces: check_surfaces(codec, limits, width, height, surfaces)?,
        })
    }

    /// The same for an H.264 picture.
    fn of_h264(
        caps: &Caps,
        picture: &h264::Picture<'_>,
        surfaces: usize,
        limits: &DecodeLimits,
    ) -> Result<Self, HwDecodeError> {
        let codec = HwCodec::H264;
        let (width, height) = picture.sps.coded_size();
        check_limits(codec, limits, width, height)?;
        Ok(Self {
            profile: caps.h264_profile(&picture.sps)?,
            width,
            height,
            rt_format: sys::VA_RT_FORMAT_YUV420,
            fourcc: sys::VA_FOURCC_NV12,
            num_surfaces: check_surfaces(codec, limits, width, height, surfaces)?,
        })
    }
}

/// A live VA config/context/surface set for one picture geometry. Grid HEICs
/// decode hundreds of identically-sized tiles, so reusing the session across
/// [`decode_still`](HwStillDecoder::decode_still) calls is a large win.
struct Session {
    key: SessionKey,
    config: sys::VAConfigID,
    context: sys::VAContextID,
    surfaces: Vec<sys::VASurfaceID>,
}

/// The VAAPI [`HwStillDecoder`]: one display per decoder (moved freely
/// across threads; all calls take `&mut self`, so the display is never used
/// concurrently).
struct VaapiStillDecoder {
    codec: HwCodec,
    display: VaDisplay,
    session: Option<Session>,
}

// SAFETY: the decoder owns its display/context exclusively (`&mut self` on
// the only entry point) and libva objects are not thread-affine — they may
// be used from any thread as long as calls are externally synchronised,
// which exclusive ownership guarantees. `Send` is required by the
// `HwStillDecoder` contract.
unsafe impl Send for VaapiStillDecoder {}

impl Drop for VaapiStillDecoder {
    fn drop(&mut self) {
        self.destroy_session();
    }
}

impl HwStillDecoder for VaapiStillDecoder {
    fn decode_still(
        &mut self,
        request: &StillDecodeRequest<'_>,
    ) -> Result<DecodedFrame, HwDecodeError> {
        if request.codec() != self.codec {
            return Err(HwDecodeError::Decode {
                codec: request.codec(),
                message: format!("decoder was opened for {}", self.codec),
            });
        }
        match request.config {
            CodecConfig::Hvcc(hvcc) => self.decode_hevc(hvcc, request),
            CodecConfig::Av1c(av1c) => self.decode_av1(av1c, request),
        }
    }
}

impl video::PictureDecoder for VaapiStillDecoder {
    fn decode_hevc(
        &mut self,
        picture: &hevc::Picture<'_>,
        plan: &HevcPlan,
        limits: &DecodeLimits,
    ) -> Result<DecodedFrame, HwDecodeError> {
        self.decode_hevc_picture(picture, plan, limits, false)
    }

    fn decode_h264(
        &mut self,
        picture: &h264::Picture<'_>,
        plan: &H264Plan,
        limits: &DecodeLimits,
    ) -> Result<DecodedFrame, HwDecodeError> {
        self.decode_h264_picture(picture, plan, limits)
    }
}

/// The VA profile, surface format, and fourcc that decode a picture of `sps` and
/// `pps`.
fn hevc_surface(sps: &hevc::Sps, pps: &hevc::Pps) -> bits::PResult<(sys::VAProfile, u32, u32)> {
    if sps.is_422_10() {
        hevc::require_range_extensions_in_profile(sps, pps)?;
        return Ok((
            sys::VA_PROFILE_HEVC_MAIN422_10,
            sys::VA_RT_FORMAT_YUV422_10,
            sys::VA_FOURCC_Y210,
        ));
    }
    sps.require_main10()?;
    // Main and Main 10 are 4:2:0 only (H.265 A.3.2 and A.3.3), and libva has no profile
    // for less. Mesa's radeonsi takes the picture all the same, and gives wrong samples.
    if sps.chroma_format_idc == 0 {
        return Err(bits::OutOfScope(
            "monochrome HEVC is outside the Main and Main 10 profiles of VAAPI",
        ));
    }
    hevc::require_range_extensions_in_profile(sps, pps)?;
    Ok(match sps.bit_depth_luma.max(sps.bit_depth_chroma) {
        8 => (
            sys::VA_PROFILE_HEVC_MAIN,
            sys::VA_RT_FORMAT_YUV420,
            sys::VA_FOURCC_NV12,
        ),
        _ => (
            sys::VA_PROFILE_HEVC_MAIN10,
            sys::VA_RT_FORMAT_YUV420_10,
            sys::VA_FOURCC_P010,
        ),
    })
}

impl VaapiStillDecoder {
    /// A decoder for `codec` on a display of its own.
    fn open(codec: HwCodec) -> Result<Self, String> {
        Ok(Self {
            codec,
            display: VaDisplay::open()?,
            session: None,
        })
    }

    // ── session management ──────────────────────────────────────────────────

    fn destroy_session(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        let rt = self.display.rt;
        let dpy = self.display.dpy;
        // SAFETY: the context/config/surfaces were created on `dpy` and are
        // destroyed exactly once, context before the surfaces it renders to,
        // as libva requires. Errors on teardown are unrecoverable and
        // ignored.
        unsafe {
            (rt.vaDestroyContext)(dpy, session.context);
            let mut surfaces = session.surfaces;
            (rt.vaDestroySurfaces)(dpy, surfaces.as_mut_ptr(), surfaces.len() as c_int);
            (rt.vaDestroyConfig)(dpy, session.config);
        }
    }

    /// Get or (re)create the session for `key`.
    fn session(&mut self, key: SessionKey) -> Result<&Session, String> {
        if self.session.as_ref().is_some_and(|s| s.key == key) {
            return Ok(self.session.as_ref().unwrap());
        }
        self.destroy_session();

        let rt = self.display.rt;
        let dpy = self.display.dpy;

        let mut attrib = sys::VAConfigAttrib {
            type_: sys::VA_CONFIG_ATTRIB_RT_FORMAT,
            value: key.rt_format,
        };
        let mut config: sys::VAConfigID = sys::VA_INVALID_ID;
        // SAFETY: valid display; `attrib` and `config` reference live stack
        // storage; profile/entrypoint values come from the probe.
        let status = unsafe {
            (rt.vaCreateConfig)(
                dpy,
                key.profile,
                sys::VA_ENTRYPOINT_VLD,
                &raw mut attrib,
                1,
                &raw mut config,
            )
        };
        if status != sys::VA_STATUS_SUCCESS {
            return Err(format!("vaCreateConfig: {}", rt.error_str(status)));
        }
        // From here on, clean up on failure.
        let destroy_config = |config| {
            // SAFETY: `config` was created above on `dpy`; destroyed once.
            unsafe { (rt.vaDestroyConfig)(dpy, config) };
        };

        let mut surfaces = vec![sys::VA_INVALID_SURFACE; key.num_surfaces as usize];
        let mut pixel_format_attrib = sys::VASurfaceAttrib {
            type_: sys::VA_SURFACE_ATTRIB_PIXEL_FORMAT,
            flags: sys::VA_SURFACE_ATTRIB_SETTABLE,
            value: sys::VAGenericValue {
                type_: sys::VA_GENERIC_VALUE_TYPE_INTEGER,
                value: sys::VAGenericValueUnion {
                    i: key.fourcc as i32,
                },
            },
        };
        // SAFETY: valid display; `surfaces` has exactly `num_surfaces`
        // slots; the attribute array holds one initialised element.
        let status = unsafe {
            (rt.vaCreateSurfaces)(
                dpy,
                key.rt_format,
                key.width,
                key.height,
                surfaces.as_mut_ptr(),
                key.num_surfaces,
                &raw mut pixel_format_attrib,
                1,
            )
        };
        if status != sys::VA_STATUS_SUCCESS {
            destroy_config(config);
            return Err(format!("vaCreateSurfaces: {}", rt.error_str(status)));
        }

        let mut context: sys::VAContextID = sys::VA_INVALID_ID;
        // SAFETY: valid display/config; `surfaces` are the render targets
        // just created; `context` references live stack storage.
        let status = unsafe {
            (rt.vaCreateContext)(
                dpy,
                config,
                key.width as c_int,
                key.height as c_int,
                0x1, // VA_PROGRESSIVE
                surfaces.as_mut_ptr(),
                surfaces.len() as c_int,
                &raw mut context,
            )
        };
        if status != sys::VA_STATUS_SUCCESS {
            // SAFETY: surfaces were created above on `dpy`; destroyed once.
            unsafe { (rt.vaDestroySurfaces)(dpy, surfaces.as_mut_ptr(), surfaces.len() as c_int) };
            destroy_config(config);
            return Err(format!("vaCreateContext: {}", rt.error_str(status)));
        }

        self.session = Some(Session {
            key,
            config,
            context,
            surfaces,
        });
        Ok(self.session.as_ref().unwrap())
    }

    /// Create one parameter/data buffer of `type_` from `bytes`.
    fn create_buffer(
        &self,
        context: sys::VAContextID,
        type_: sys::VABufferType,
        bytes: &[u8],
    ) -> Result<sys::VABufferID, String> {
        let rt = self.display.rt;
        let mut buf: sys::VABufferID = sys::VA_INVALID_ID;
        // SAFETY: valid display/context; `bytes` is a live, initialised
        // slice of exactly `size` bytes which libva copies before returning
        // (data is passed non-null, so no later aliasing); `buf` references
        // live stack storage.
        let status = unsafe {
            (rt.vaCreateBuffer)(
                self.display.dpy,
                context,
                type_,
                bytes.len() as u32,
                1,
                bytes.as_ptr() as *mut std::ffi::c_void,
                &raw mut buf,
            )
        };
        if status != sys::VA_STATUS_SUCCESS {
            return Err(format!("vaCreateBuffer: {}", rt.error_str(status)));
        }
        Ok(buf)
    }

    /// Run one begin/render/end/sync cycle over `buffers` targeting
    /// `surface`, destroying the buffers afterwards.
    fn submit(
        &self,
        context: sys::VAContextID,
        surface: sys::VASurfaceID,
        buffers: &mut Vec<sys::VABufferID>,
    ) -> Result<(), String> {
        let rt = self.display.rt;
        let dpy = self.display.dpy;
        // SAFETY: valid display/context; `surface` is one of the context's
        // render targets.
        let status = unsafe { (rt.vaBeginPicture)(dpy, context, surface) };
        if status != sys::VA_STATUS_SUCCESS {
            self.destroy_buffers(buffers);
            return Err(format!("vaBeginPicture: {}", rt.error_str(status)));
        }
        // SAFETY: `buffers` holds ids created on this context; the slice
        // pointer/length pair is valid for the call.
        let status = unsafe {
            (rt.vaRenderPicture)(dpy, context, buffers.as_mut_ptr(), buffers.len() as c_int)
        };
        if status != sys::VA_STATUS_SUCCESS {
            self.destroy_buffers(buffers);
            return Err(format!("vaRenderPicture: {}", rt.error_str(status)));
        }
        // SAFETY: begin/render succeeded on this context; vaEndPicture
        // consumes the queued picture.
        let status = unsafe { (rt.vaEndPicture)(dpy, context) };
        self.destroy_buffers(buffers);
        if status != sys::VA_STATUS_SUCCESS {
            return Err(format!("vaEndPicture: {}", rt.error_str(status)));
        }
        // SAFETY: valid display; `surface` has a pending decode to wait on.
        let status = unsafe { (rt.vaSyncSurface)(dpy, surface) };
        if status != sys::VA_STATUS_SUCCESS {
            return Err(format!("vaSyncSurface: {}", rt.error_str(status)));
        }
        Ok(())
    }

    /// Decode into `surface` what `contents`, buffers by their type, describe.
    fn render(
        &self,
        context: sys::VAContextID,
        surface: sys::VASurfaceID,
        contents: &[(sys::VABufferType, &[u8])],
    ) -> Result<(), String> {
        let mut buffers = Vec::with_capacity(contents.len());
        for &(type_, bytes) in contents {
            match self.create_buffer(context, type_, bytes) {
                Ok(id) => buffers.push(id),
                Err(message) => {
                    self.destroy_buffers(&mut buffers);
                    return Err(message);
                }
            }
        }
        self.submit(context, surface, &mut buffers)
    }

    fn destroy_buffers(&self, buffers: &mut Vec<sys::VABufferID>) {
        for buffer in buffers.drain(..) {
            // SAFETY: each id was created on this display by create_buffer, and is
            // destroyed exactly once, as it leaves the list here.
            unsafe { (self.display.rt.vaDestroyBuffer)(self.display.dpy, buffer) };
        }
    }

    // ── surface readback ────────────────────────────────────────────────────

    /// Read `surface` back to an owned [`DecodedFrame`], cropping to
    /// `crop = (x0, y0, width, height)` in luma samples.
    #[allow(clippy::too_many_arguments)]
    fn read_surface(
        &self,
        surface: sys::VASurfaceID,
        surface_size: (u32, u32),
        crop: (u32, u32, u32, u32),
        expect_fourcc: u32,
        bit_depth: u8,
        range: ColorRange,
    ) -> Result<DecodedFrame, HwDecodeError> {
        let codec = self.codec;
        let rt = self.display.rt;
        let dpy = self.display.dpy;

        let mut image = sys::VAImage::zeroed();
        // SAFETY: valid display; `surface` is synced; `image` is a live
        // out-struct the driver fills on success.
        let mut status = unsafe { (rt.vaDeriveImage)(dpy, surface, &raw mut image) };
        let mut derived = status == sys::VA_STATUS_SUCCESS;
        if derived && image.format.fourcc != expect_fourcc {
            // Unexpected derived layout — fall back to vaGetImage below.
            // SAFETY: `image` was successfully derived and is destroyed once.
            unsafe { (rt.vaDestroyImage)(dpy, image.image_id) };
            derived = false;
        }
        if !derived {
            let mut format = sys::VAImageFormat {
                fourcc: expect_fourcc,
                byte_order: 1, // VA_LSB_FIRST
                bits_per_pixel: match expect_fourcc {
                    sys::VA_FOURCC_NV12 => 12,
                    sys::VA_FOURCC_P010 => 24,
                    _ => 32,
                },
                ..Default::default()
            };
            image = sys::VAImage::zeroed();
            // SAFETY: valid display; `format`/`image` are live structs; on
            // success the library allocates the image buffer it describes.
            status = unsafe {
                (rt.vaCreateImage)(
                    dpy,
                    &raw mut format,
                    surface_size.0 as c_int,
                    surface_size.1 as c_int,
                    &raw mut image,
                )
            };
            if status != sys::VA_STATUS_SUCCESS {
                return Err(decode_err(
                    codec,
                    format!("vaCreateImage: {}", rt.error_str(status)),
                ));
            }
            // SAFETY: valid display/surface/image; the region is within the
            // surface bounds by construction.
            status = unsafe {
                (rt.vaGetImage)(
                    dpy,
                    surface,
                    0,
                    0,
                    surface_size.0,
                    surface_size.1,
                    image.image_id,
                )
            };
            if status != sys::VA_STATUS_SUCCESS {
                // SAFETY: image was created above; destroyed once.
                unsafe { (rt.vaDestroyImage)(dpy, image.image_id) };
                return Err(decode_err(
                    codec,
                    format!("vaGetImage: {}", rt.error_str(status)),
                ));
            }
        }

        let result = self.copy_image_planes(&image, crop, bit_depth, range);

        // SAFETY: `image.buf` was mapped only inside copy_image_planes
        // (which unmaps before returning); the image itself is destroyed
        // exactly once here.
        unsafe { (rt.vaDestroyImage)(dpy, image.image_id) };
        result
    }

    /// Map the image buffer and copy out its planes, cropped: NV12 and P010 as
    /// they are, and packed Y210 as P210.
    fn copy_image_planes(
        &self,
        image: &sys::VAImage,
        crop: (u32, u32, u32, u32),
        bit_depth: u8,
        range: ColorRange,
    ) -> Result<DecodedFrame, HwDecodeError> {
        let codec = self.codec;
        let rt = self.display.rt;
        let dpy = self.display.dpy;
        let (x0, y0, out_w, out_h) = crop;

        let (format, stored_planes) = match image.format.fourcc {
            sys::VA_FOURCC_NV12 => (PixelFormat::Nv12, 2),
            sys::VA_FOURCC_P010 => (PixelFormat::P010, 2),
            sys::VA_FOURCC_Y210 => (PixelFormat::P210, 1),
            other => {
                return Err(decode_err(
                    codec,
                    format!("driver image has unsupported fourcc {other:#010x}"),
                ));
            }
        };
        if image.num_planes < stored_planes {
            return Err(decode_err(
                codec,
                format!("driver image has fewer than {stored_planes} planes"),
            ));
        }

        let mut mapped: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: `image.buf` is the image's data buffer created by the
        // library; on success `mapped` points at `data_size` readable bytes
        // which stay valid until vaUnmapBuffer below.
        let status = unsafe { (rt.vaMapBuffer)(dpy, image.buf, &raw mut mapped) };
        if status != sys::VA_STATUS_SUCCESS || mapped.is_null() {
            return Err(decode_err(
                codec,
                format!("vaMapBuffer: {}", rt.error_str(status)),
            ));
        }
        // SAFETY: `mapped` points at `image.data_size` initialised bytes
        // per the vaMapBuffer contract; the slice lives only until the
        // unmap below and is not aliased by other Rust references.
        let data =
            unsafe { std::slice::from_raw_parts(mapped as *const u8, image.data_size as usize) };

        let bps = format.bytes_per_sample();
        let frame = (|| -> Result<DecodedFrame, HwDecodeError> {
            if format == PixelFormat::P210 {
                // Four bytes per column, in groups of two columns. The crop starts
                // at an even one, as its offset counts chroma samples.
                let packed = copy_plane(
                    data,
                    image.offsets[0] as usize,
                    image.pitches[0] as usize,
                    x0 as usize * 4,
                    y0 as usize,
                    out_w.div_ceil(2) as usize * 8,
                    out_h as usize,
                )
                .ok_or_else(|| decode_err(codec, "driver image plane is too small"))?;
                let planes = split_y210(&packed, out_w as usize);
                return DecodedFrame::new(format, out_w, out_h, bit_depth, range, planes);
            }
            // Luma plane, cropped.
            let luma = copy_plane(
                data,
                image.offsets[0] as usize,
                image.pitches[0] as usize,
                x0 as usize * bps,
                y0 as usize,
                out_w as usize * bps,
                out_h as usize,
            )
            .ok_or_else(|| decode_err(codec, "driver image luma plane is too small"))?;
            // Interleaved CbCr plane: chroma rows are half height; the byte
            // offset of luma column x is x*bps for the CbCr pair.
            let (cw, ch) = (out_w.div_ceil(2) as usize, out_h.div_ceil(2) as usize);
            let chroma = copy_plane(
                data,
                image.offsets[1] as usize,
                image.pitches[1] as usize,
                x0 as usize * bps,
                y0 as usize / 2,
                cw * 2 * bps,
                ch,
            )
            .ok_or_else(|| decode_err(codec, "driver image chroma plane is too small"))?;
            DecodedFrame::new(format, out_w, out_h, bit_depth, range, vec![luma, chroma])
        })();

        // SAFETY: the buffer was mapped above and is unmapped exactly once;
        // the `data` slice is dead after this call (not returned).
        unsafe { (rt.vaUnmapBuffer)(dpy, image.buf) };
        frame
    }

    // ── HEVC ────────────────────────────────────────────────────────────────

    fn decode_hevc(
        &mut self,
        hvcc_bytes: &[u8],
        request: &StillDecodeRequest<'_>,
    ) -> Result<DecodedFrame, HwDecodeError> {
        let codec = HwCodec::Hevc;
        let err = |e| header_err(codec, e);

        let hvcc = hevc::parse_hvcc(hvcc_bytes).map_err(err)?;
        let payload_nals =
            hevc::split_length_prefixed(request.payload, hvcc.nal_length_size).map_err(err)?;

        // Parameter sets may sit in the hvcC arrays, the payload, or both;
        // later ones win (in-band overrides, as in a conforming stream).
        let mut sets = hevc::ParameterSets::default();
        for nal in hvcc
            .nal_units
            .iter()
            .map(Vec::as_slice)
            .chain(payload_nals.iter().copied())
        {
            sets.store(nal).map_err(err)?;
        }
        let picture = sets.picture(&payload_nals).map_err(err)?;
        if !hevc::is_irap(picture.nal_type) {
            return Err(unavailable(
                codec,
                "HEVC non-IRAP coded slice is outside the still-picture scope",
            ));
        }
        let plan = HevcPlan::still(picture.slices.len());
        self.decode_hevc_picture(&picture, &plan, &request.limits, true)
    }

    fn decode_hevc_picture(
        &mut self,
        picture: &hevc::Picture<'_>,
        plan: &HevcPlan,
        limits: &DecodeLimits,
        is_still: bool,
    ) -> Result<DecodedFrame, HwDecodeError> {
        let codec = HwCodec::Hevc;
        let err = |e| header_err(codec, e);
        let (sps, pps) = (&picture.sps, &picture.pps);

        let key = SessionKey::of_hevc(&probe(), picture, plan.surfaces, limits)?;
        // A profile of the range extensions takes larger parameter buffers.
        let extended = key.profile == sys::VA_PROFILE_HEVC_MAIN422_10;

        // Filled before the driver is asked for anything, as this can fail.
        let last = picture.slices.len() - 1;
        let slice_params = (picture.slices.iter().zip(&plan.lists).enumerate())
            .map(|(i, (slice, lists))| hevc::build_slice_param(slice, lists, i == last))
            .collect::<bits::PResult<Vec<_>>>()
            .map_err(err)?;

        // A driver that opens no session for this geometry has not taken
        // the stream.
        let session = self.session(key).map_err(|m| unavailable(codec, m))?;
        let context = session.context;
        let pic_param =
            hevc::build_pic_param(picture, plan, &session.surfaces, is_still).map_err(err)?;
        let surface = pic_param.CurrPic.picture_id;
        let iq_matrix = hevc::build_iq_matrix(sps, pps);

        let extended_pic_param;
        let extended_slice_params: Vec<_>;
        let mut contents = Vec::with_capacity(2 + 2 * picture.slices.len());
        let pic_param_type = sys::VA_PICTURE_PARAMETER_BUFFER_TYPE;
        let slice_param_bytes: Vec<&[u8]> = if extended {
            extended_pic_param = hevc::extend_pic_param(pic_param, sps, pps);
            contents.push((pic_param_type, as_bytes(&extended_pic_param)));
            let slices = slice_params.iter().zip(&picture.slices);
            extended_slice_params = slices
                .map(|(param, slice)| hevc::extend_slice_param(*param, &slice.header))
                .collect();
            extended_slice_params.iter().map(as_bytes).collect()
        } else {
            contents.push((pic_param_type, as_bytes(&pic_param)));
            slice_params.iter().map(as_bytes).collect()
        };
        if let Some(iq_matrix) = &iq_matrix {
            contents.push((sys::VA_IQ_MATRIX_BUFFER_TYPE, as_bytes(iq_matrix)));
        }
        for (slice, param) in picture.slices.iter().zip(slice_param_bytes) {
            contents.push((sys::VA_SLICE_PARAMETER_BUFFER_TYPE, param));
            contents.push((sys::VA_SLICE_DATA_BUFFER_TYPE, slice.nal));
        }
        self.render(context, surface, &contents)
            .map_err(|m| decode_err(codec, m))?;

        let (out_w, out_h) = sps.cropped_size();
        if out_w == 0 || out_h == 0 {
            return Err(decode_err(codec, "conformance window crops away the frame"));
        }
        let range = if sps.video_signal.is_some_and(|signal| signal.full_range) {
            ColorRange::Full
        } else {
            ColorRange::Limited
        };
        let frame = self.read_surface(
            surface,
            (key.width, key.height),
            (sps.crop_left, sps.crop_top, out_w, out_h),
            key.fourcc,
            sps.bit_depth_luma.max(sps.bit_depth_chroma),
            range,
        )?;
        Ok(frame.with_signal(sps.video_signal))
    }

    // ── H.264 ───────────────────────────────────────────────────────────────

    fn decode_h264_picture(
        &mut self,
        picture: &h264::Picture<'_>,
        plan: &H264Plan,
        limits: &DecodeLimits,
    ) -> Result<DecodedFrame, HwDecodeError> {
        let codec = HwCodec::H264;
        let err = |e| header_err(codec, e);
        let sps = &picture.sps;

        let key = SessionKey::of_h264(&probe(), picture, plan.surfaces, limits)?;
        let session = self.session(key).map_err(|m| unavailable(codec, m))?;
        let (context, surfaces) = (session.context, &session.surfaces);
        let pic_param = h264::build_pic_param(picture, plan, surfaces).map_err(err)?;
        let surface = pic_param.CurrPic.picture_id;
        let iq_matrix = h264::build_iq_matrix(&picture.pps);
        let slice_params = (picture.slices.iter().zip(&plan.lists))
            .map(|(slice, lists)| h264::build_slice_param(slice, plan, lists, surfaces))
            .collect::<bits::PResult<Vec<_>>>()
            .map_err(err)?;

        let mut contents = vec![
            (sys::VA_PICTURE_PARAMETER_BUFFER_TYPE, as_bytes(&pic_param)),
            (sys::VA_IQ_MATRIX_BUFFER_TYPE, as_bytes(&iq_matrix)),
        ];
        for (slice, param) in picture.slices.iter().zip(&slice_params) {
            contents.push((sys::VA_SLICE_PARAMETER_BUFFER_TYPE, as_bytes(param)));
            contents.push((sys::VA_SLICE_DATA_BUFFER_TYPE, slice.nal));
        }
        self.render(context, surface, &contents)
            .map_err(|m| decode_err(codec, m))?;

        let (out_width, out_height) = sps.cropped_size();
        let [left, _, top, _] = sps.crop;
        let range = if sps.video_signal.is_some_and(|signal| signal.full_range) {
            ColorRange::Full
        } else {
            ColorRange::Limited
        };
        let frame = self.read_surface(
            surface,
            (key.width, key.height),
            (left, top, out_width, out_height),
            key.fourcc,
            8,
            range,
        )?;
        Ok(frame.with_signal(sps.video_signal))
    }

    // ── AV1 ─────────────────────────────────────────────────────────────────

    fn decode_av1(
        &mut self,
        av1c_bytes: &[u8],
        request: &StillDecodeRequest<'_>,
    ) -> Result<DecodedFrame, HwDecodeError> {
        let codec = HwCodec::Av1;
        let err = |e| header_err(codec, e);

        let av1c = av1::parse_av1c(av1c_bytes).map_err(err)?;
        if av1c.seq_profile != 0 {
            return Err(unavailable(
                codec,
                "AV1 profile 1/2 (av1C) is outside the VAAPI backend scope (Profile 0 only)",
            ));
        }
        let pic = av1::parse_still_picture(av1c.config_obus, request.payload).map_err(err)?;

        let (rt_format, fourcc) = match pic.seq.bit_depth {
            8 => (sys::VA_RT_FORMAT_YUV420, sys::VA_FOURCC_NV12),
            10 => (sys::VA_RT_FORMAT_YUV420_10, sys::VA_FOURCC_P010),
            _ => return Err(unavailable(codec, "AV1 bit depth outside 8/10")),
        };
        if !probe().av1_profile0 {
            return Err(unavailable(codec, "the driver lacks AV1 Profile 0 at VLD"));
        }

        let width = pic.fh.upscaled_width;
        let height = pic.fh.frame_height;
        let apply_grain = pic.fh.film_grain.apply_grain;
        let key = SessionKey {
            profile: sys::VA_PROFILE_AV1_PROFILE0,
            width,
            height,
            rt_format,
            fourcc,
            // Film grain decodes into one surface and composites the grained
            // picture into a second display surface.
            num_surfaces: if apply_grain { 2 } else { 1 },
        };
        check_limits(codec, &request.limits, width, height)?;
        let (context, decode_surface, display_surface) = {
            // A driver that opens no session for this geometry has not taken
            // the stream: callers may hand it to a software decoder.
            let session = self.session(key).map_err(|m| unavailable(codec, m))?;
            let decode = session.surfaces[0];
            let display = if apply_grain {
                session.surfaces[1]
            } else {
                sys::VA_INVALID_SURFACE
            };
            (session.context, decode, display)
        };

        let pic_param = av1::build_pic_param(&pic, decode_surface, display_surface).map_err(err)?;
        let mut buffers = Vec::with_capacity(1 + pic.tiles.len() * 2);
        let mut push = |this: &Self, type_, bytes: &[u8]| -> Result<(), HwDecodeError> {
            match this.create_buffer(context, type_, bytes) {
                Ok(id) => {
                    buffers.push(id);
                    Ok(())
                }
                Err(m) => Err(decode_err(codec, m)),
            }
        };
        push(
            self,
            sys::VA_PICTURE_PARAMETER_BUFFER_TYPE,
            as_bytes(&pic_param),
        )?;
        for tile in &pic.tiles {
            let tile_param = av1::build_tile_param(tile);
            push(
                self,
                sys::VA_SLICE_PARAMETER_BUFFER_TYPE,
                as_bytes(&tile_param),
            )?;
            push(self, sys::VA_SLICE_DATA_BUFFER_TYPE, &tile.data)?;
        }

        self.submit(context, decode_surface, &mut buffers)
            .map_err(|m| decode_err(codec, m))?;

        let read_from = if apply_grain {
            display_surface
        } else {
            decode_surface
        };
        let range = if pic.seq.color_range_full {
            ColorRange::Full
        } else {
            ColorRange::Limited
        };
        self.read_surface(
            read_from,
            (width, height),
            (0, 0, width, height),
            fourcc,
            pic.seq.bit_depth,
            range,
        )
    }
}

// ── Small safe helpers ──────────────────────────────────────────────────────

/// View a `#[repr(C)]` parameter struct as its raw bytes for vaCreateBuffer.
fn as_bytes<T>(value: &T) -> &[u8] {
    // SAFETY: `T` is one of the `#[repr(C)]` VA parameter structs (plain
    // integers/arrays, fully initialised); reading `size_of::<T>()` bytes at
    // its address is valid, and the borrow keeps the value alive for the
    // returned slice's lifetime.
    unsafe { std::slice::from_raw_parts((value as *const T).cast::<u8>(), size_of::<T>()) }
}

/// Copy a cropped window of one plane out of a mapped VAImage into a tight
/// owned [`Plane`]. Returns `None` when the source is too small.
fn copy_plane(
    data: &[u8],
    plane_offset: usize,
    pitch: usize,
    x_bytes: usize,
    y_rows: usize,
    row_bytes: usize,
    rows: usize,
) -> Option<Plane> {
    let mut out = Vec::with_capacity(row_bytes * rows);
    for row in 0..rows {
        let start = plane_offset
            .checked_add(pitch.checked_mul(y_rows + row)?)?
            .checked_add(x_bytes)?;
        out.extend_from_slice(data.get(start..start + row_bytes)?);
    }
    Some(Plane {
        data: out,
        stride: row_bytes,
    })
}

/// Split tightly packed Y210 rows, `width` columns wide, into the Y plane and the
/// interleaved CbCr plane of [`PixelFormat::P210`]. Both formats keep the sample in
/// the most significant bits, so the words move as they are.
fn split_y210(packed: &Plane, width: usize) -> Vec<Plane> {
    let rows = packed.data.len() / packed.stride;
    let chroma_stride = packed.stride / 2;
    let mut luma = Vec::with_capacity(chroma_stride * rows);
    let mut chroma = Vec::with_capacity(chroma_stride * rows);
    for row in packed.data.chunks_exact(packed.stride) {
        for &[y0, y1, cb0, cb1, y2, y3, cr0, cr1] in row.as_chunks::<8>().0 {
            luma.extend_from_slice(&[y0, y1, y2, y3]);
            chroma.extend_from_slice(&[cb0, cb1, cr0, cr1]);
        }
        // An odd width leaves half of the last group unused.
        luma.truncate(luma.len() - (chroma_stride - width * 2));
    }
    vec![
        Plane {
            data: luma,
            stride: width * 2,
        },
        Plane {
            data: chroma,
            stride: chroma_stride,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn y210_splits_into_the_planes_of_p210() {
        let words = |words: &[u16]| words.iter().flat_map(|w| w.to_le_bytes()).collect();
        for width in [3, 4] {
            // Two rows of two groups: Y, Cb, Y, Cr.
            let packed = Plane {
                data: words(&[
                    0x1000, 0xA000, 0x1100, 0xB000, 0x1200, 0xA100, 0x1300, 0xB100, //
                    0x2000, 0xC000, 0x2100, 0xD000, 0x2200, 0xC100, 0x2300, 0xD100,
                ]),
                stride: 16,
            };
            let rows = [
                [0x1000, 0x1100, 0x1200, 0x1300],
                [0x2000, 0x2100, 0x2200, 0x2300],
            ];
            let planes = split_y210(&packed, width);
            assert_eq!(
                planes[0].data,
                words(&[&rows[0][..width], &rows[1][..width]].concat())
            );
            assert_eq!(
                planes[1].data,
                words(&[
                    0xA000, 0xB000, 0xA100, 0xB100, //
                    0xC000, 0xD000, 0xC100, 0xD100,
                ])
            );
            let range = ColorRange::Limited;
            let frame = DecodedFrame::new(PixelFormat::P210, width as u32, 2, 10, range, planes);
            assert!(frame.is_ok());
        }
    }

    /// A driver without the profile passes the stream on, which is no fault of the
    /// file.
    #[test]
    fn a_profile_the_driver_lacks_is_unavailable() {
        let older = Caps {
            hevc_main: true,
            hevc_main10: true,
            ..Caps::default()
        };
        assert!(older.require_hevc(sys::VA_PROFILE_HEVC_MAIN10).is_ok());
        let error = older
            .require_hevc(sys::VA_PROFILE_HEVC_MAIN422_10)
            .unwrap_err();
        assert!(
            matches!(&error, HwDecodeError::Unavailable { reason, .. } if reason.contains("4:2:2")),
            "{error}"
        );

        let only_422 = Caps {
            hevc_main422_10: true,
            ..Caps::default()
        };
        assert!(only_422.hevc_any());
        assert!(
            only_422
                .require_hevc(sys::VA_PROFILE_HEVC_MAIN422_10)
                .is_ok()
        );
        assert!(only_422.require_hevc(sys::VA_PROFILE_HEVC_MAIN).is_err());
    }

    /// The two ways to a session refuse surfaces that do not fit the limits together, though
    /// one picture does.
    #[test]
    fn the_surfaces_of_a_sequence_fit_the_limits_together() {
        let caps = Caps {
            hevc_main: true,
            h264_high: true,
            ..Caps::default()
        };
        let limits = DecodeLimits::new().with_max_pixels(3 * 64 * 64);
        let hevc = hevc::Picture {
            sps: hevc::parse_sps(hevc::SPS_64X64_X265).expect("reads"),
            pps: hevc::Pps::default(),
            slices: Vec::new(),
            nal_type: hevc::NAL_IDR_W_RADL,
            temporal_id: 0,
        };
        let sps = h264::Sps {
            width_in_mbs: 4,
            height_in_mbs: 4,
            ..h264::parse_sps(h264::tests::SPS_GOP).expect("reads")
        };
        let h264 = h264::Picture {
            pps: h264::parse_pps(h264::tests::PPS_PLAIN, &sps).expect("reads"),
            sps,
            slices: Vec::new(),
            is_reference: true,
            is_random_access_point: true,
        };
        type Key<'a> = &'a dyn Fn(usize) -> Result<SessionKey, HwDecodeError>;
        let keys: [Key<'_>; 2] = [
            &|surfaces| SessionKey::of_hevc(&caps, &hevc, surfaces, &limits),
            &|surfaces| SessionKey::of_h264(&caps, &h264, surfaces, &limits),
        ];
        for key in keys {
            for surfaces in [1, 3] {
                let key = key(surfaces).expect("fits");
                assert_eq!((key.width, key.height), (64, 64));
                assert_eq!(key.num_surfaces, surfaces as u32);
            }
            let error = key(4).unwrap_err();
            assert!(
                matches!(error, HwDecodeError::LimitExceeded { .. }),
                "{error}"
            );
        }
    }

    #[test]
    fn copy_plane_crops_with_pitch() {
        // 4x2 plane with pitch 6, offset 1; crop the 2x2 window at (1, 0).
        let data = [
            0xEE, 0x10, 0x11, 0x12, 0x13, 0xAA, //
            0xEE, 0x20, 0x21, 0x22, 0x23, 0xAA,
        ];
        let plane = copy_plane(&data, 1, 6, 1, 0, 2, 2).expect("in bounds");
        assert_eq!(plane.data, vec![0x11, 0x12, 0x21, 0x22]);
        assert_eq!(plane.stride, 2);
        assert!(copy_plane(&data, 1, 6, 1, 1, 2, 2).is_none(), "row overrun");
    }

    /// The profile, surface format, and fourcc chosen for a picture without range
    /// extensions.
    fn surface_of(
        chroma_format_idc: u32,
        bit_depth_luma: u8,
        bit_depth_chroma: u8,
    ) -> Result<(sys::VAProfile, u32, u32), HwDecodeError> {
        let sps = hevc::Sps {
            chroma_format_idc,
            bit_depth_luma,
            bit_depth_chroma,
            ..Default::default()
        };
        hevc_surface(&sps, &hevc::Pps::default()).map_err(|e| header_err(HwCodec::Hevc, e))
    }

    /// A valid HEVC stream of another profile has no decoder here; that must
    /// not read as a malformed file.
    #[test]
    fn streams_out_of_scope_are_unavailable_not_failed() {
        assert_eq!(
            surface_of(1, 8, 8).unwrap(),
            (
                sys::VA_PROFILE_HEVC_MAIN,
                sys::VA_RT_FORMAT_YUV420,
                sys::VA_FOURCC_NV12
            )
        );
        assert_eq!(
            surface_of(1, 10, 8).unwrap(),
            (
                sys::VA_PROFILE_HEVC_MAIN10,
                sys::VA_RT_FORMAT_YUV420_10,
                sys::VA_FOURCC_P010
            )
        );
        assert_eq!(
            surface_of(2, 10, 10).unwrap(),
            (
                sys::VA_PROFILE_HEVC_MAIN422_10,
                sys::VA_RT_FORMAT_YUV422_10,
                sys::VA_FOURCC_Y210
            )
        );
        for (chroma, luma_depth, chroma_depth) in [
            (0, 8, 8),
            (0, 10, 10),
            (2, 8, 8),
            (2, 10, 8),
            (2, 12, 12),
            (3, 8, 8),
            (3, 10, 10),
            (1, 12, 12),
        ] {
            let err = surface_of(chroma, luma_depth, chroma_depth).unwrap_err();
            assert!(
                matches!(err, HwDecodeError::Unavailable { .. }),
                "got: {err}"
            );
        }

        let err = header_err(HwCodec::Hevc, bits::ParseError("truncated"));
        assert!(matches!(err, HwDecodeError::Decode { .. }), "got: {err}");
    }

    #[test]
    fn h264_takes_a_profile_that_the_driver_has() {
        use crate::bitstream::h264::tests::{SPS_GOP, SPS_TEN};
        let caps = |[h264_constrained_baseline, h264_main, h264_high]: [bool; 3]| Caps {
            h264_constrained_baseline,
            h264_main,
            h264_high,
            ..Default::default()
        };
        let high = h264::parse_sps(SPS_GOP).expect("reads");
        let (cb, main) = (
            sys::VA_PROFILE_H264_CONSTRAINED_BASELINE,
            sys::VA_PROFILE_H264_MAIN,
        );
        for (profile_idc, driver, expected) in [
            (66, [true; 3], Some(cb)),
            // Higher profiles decode it too, and lower ones do not.
            (66, [false, true, true], Some(main)),
            (77, [true; 3], Some(main)),
            (77, [true, false, true], Some(sys::VA_PROFILE_H264_HIGH)),
            (77, [true, false, false], None),
            (100, [true; 3], Some(sys::VA_PROFILE_H264_HIGH)),
            (100, [true, true, false], None),
        ] {
            let sps = h264::Sps {
                profile_idc,
                ..high.clone()
            };
            let profile = caps(driver).h264_profile(&sps);
            assert!(
                matches!(profile, Ok(_) | Err(HwDecodeError::Unavailable { .. })),
                "{profile:?}"
            );
            assert_eq!(profile.ok(), expected, "{profile_idc} on {driver:?}");
        }
        let ten_bits = h264::parse_sps(SPS_TEN).expect("reads");
        assert!(matches!(
            caps([true; 3]).h264_profile(&ten_bits),
            Err(HwDecodeError::Unavailable { .. })
        ));
    }

    #[test]
    fn as_bytes_matches_struct_size() {
        let attrib = sys::VAConfigAttrib { type_: 0, value: 7 };
        let bytes = as_bytes(&attrib);
        assert_eq!(bytes.len(), 8);
        assert_eq!(&bytes[4..8], &7u32.to_ne_bytes());
    }

    /// The probe must never panic — on machines without libva or a render
    /// node it reports empty capabilities.
    #[test]
    fn probe_is_infallible() {
        let caps = probe();
        let listed = available_codecs();
        assert_eq!(listed.contains(&HwCodec::Hevc), caps.hevc_any());
        assert_eq!(listed.contains(&HwCodec::Av1), caps.av1_profile0);
        let sequences = available_video_codecs();
        assert_eq!(sequences.contains(&HwCodec::Hevc), caps.hevc_any());
        assert_eq!(sequences.contains(&HwCodec::H264), caps.h264_any());
        // A driver can have H.264 alone, which decodes no stills.
        assert_eq!(
            backend().is_some(),
            !(listed.is_empty() && sequences.is_empty())
        );
    }
}
