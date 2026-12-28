//! The part of FFmpeg's C interface this crate uses, opened at run time.
//!
//! Written from the public headers of FFmpeg 7.1, 8.0, and 9.0 (`libavcodec/avcodec.h`,
//! `libavcodec/packet.h`, `libavutil/frame.h`). Of each structure only the leading fields
//! are declared, up to the last one that is used. All of them are allocated and freed by
//! FFmpeg, so their full size is never needed.
//!
//! The declared prefixes are the same in the three versions. What lies further in moved,
//! because `AVCodecContext` and `AVFrame` lost fields in FFmpeg 8. [`Version`] holds the
//! place of each such field for each version.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::sync::OnceLock;

use crate::{Codec, LibavVersion};

/// `AV_INPUT_BUFFER_PADDING_SIZE`: the zero bytes FFmpeg wants after an input buffer.
pub const INPUT_PADDING: usize = 64;
/// `AV_NOPTS_VALUE`.
pub const NO_PTS: i64 = i64::MIN;
/// `AVCOL_RANGE_JPEG`: full range.
pub const RANGE_FULL: c_int = 2;

/// Raises the level of every message past `AV_LOG_TRACE`, which is 56 and the most a
/// process can ask for. The sum has to fit in a byte, because FFmpeg reads the rest of a
/// level as a colour.
pub const LOG_NOTHING: c_int = 128;

/// `AVERROR(EAGAIN)`.
pub const AGAIN: c_int = -11;
/// `AVERROR(EINVAL)`.
pub const INVALID: c_int = -22;
/// `AVERROR(ERANGE)`: libdav1d's answer to a picture past `max_pixels`.
pub const OUT_OF_RANGE: c_int = -34;
/// `AV_PIX_FMT_NONE`, which also ends a list of formats.
pub const NO_FORMAT: c_int = -1;
/// `AV_FRAME_FLAG_CORRUPT`.
pub const FRAME_CORRUPT: c_int = 1;
/// `AVERROR_EOF`.
pub const EOF: c_int = tag(b"EOF ");
/// `AVERROR_PATCHWELCOME`: the stream uses something FFmpeg does not implement.
pub const PATCH_WELCOME: c_int = tag(b"PAWE");
/// `AVERROR(ENOSYS)`.
pub const NO_SYS: c_int = -38;

/// `FFERRTAG`: an error code from four characters.
const fn tag(name: &[u8; 4]) -> c_int {
    -(u32::from_le_bytes(*name) as c_int)
}

/// The leading fields of `AVCodecContext`.
#[repr(C)]
pub struct AVCodecContext {
    pub av_class: *const c_void,
    pub log_level_offset: c_int,
    pub codec_type: c_int,
    pub codec: *const c_void,
    pub codec_id: c_int,
    pub codec_tag: c_uint,
    pub priv_data: *mut c_void,
    pub internal: *mut c_void,
    pub opaque: *mut c_void,
    pub bit_rate: i64,
    pub flags: c_int,
    pub flags2: c_int,
    pub extradata: *mut u8,
    pub extradata_size: c_int,
}

/// The consecutive fields of `AVCodecContext` from `width` to `color_range`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct StreamParams {
    pub width: c_int,
    pub height: c_int,
    pub coded_width: c_int,
    pub coded_height: c_int,
    pub sample_aspect_ratio: [c_int; 2],
    pub pix_fmt: c_int,
    pub sw_pix_fmt: c_int,
    pub color_primaries: c_int,
    pub color_trc: c_int,
    pub colorspace: c_int,
    pub color_range: c_int,
}

/// `AVCodecContext.get_format`: chooses one of the formats in a list, or none.
pub type GetFormat =
    unsafe extern "C" fn(context: *mut AVCodecContext, formats: *const c_int) -> c_int;

/// The leading fields of `AVFrame`, without those between `format` and `pts`, which
/// differ between versions but take the same space.
#[repr(C)]
pub struct AVFrame {
    pub data: [*mut u8; 8],
    pub linesize: [c_int; 8],
    pub extended_data: *mut *mut u8,
    pub width: c_int,
    pub height: c_int,
    pub nb_samples: c_int,
    pub format: c_int,
    _between: [c_int; 4],
    pub pts: i64,
}

/// The consecutive fields of `AVFrame` from `color_range` to `colorspace`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameColour {
    pub color_range: c_int,
    pub color_primaries: c_int,
    pub color_trc: c_int,
    pub colorspace: c_int,
}

/// The leading fields of `AVPacket`.
#[repr(C)]
pub struct AVPacket {
    pub buf: *mut c_void,
    pub pts: i64,
    pub dts: i64,
    pub data: *mut u8,
    pub size: c_int,
}

/// The byte offset of `AVCodecContext.get_format`, the same in every supported version.
pub const GET_FORMAT: usize = 192;

/// A supported major version of FFmpeg.
pub struct Version {
    pub avcodec: u32,
    pub avutil: u32,
    /// The byte offset of [`StreamParams`] in `AVCodecContext`.
    pub stream_params: usize,
    /// The byte offset of `AVFrame.flags`.
    pub frame_flags: usize,
    /// The byte offset of [`FrameColour`] in `AVFrame`.
    pub frame_colour: usize,
    /// The byte offset of `AVFrame.decode_error_flags`.
    pub frame_errors: usize,
}

/// Newest first, which is the order they are tried in.
pub const VERSIONS: [Version; 3] = [
    // FFmpeg 9
    Version {
        avcodec: 63,
        avutil: 61,
        stream_params: 112,
        frame_flags: 276,
        frame_colour: 280,
        frame_errors: 320,
    },
    // FFmpeg 8
    Version {
        avcodec: 62,
        avutil: 60,
        stream_params: 112,
        frame_flags: 276,
        frame_colour: 280,
        frame_errors: 320,
    },
    // FFmpeg 7, the last with `ticks_per_frame`, and with `interlaced_frame` and the like
    Version {
        avcodec: 61,
        avutil: 59,
        stream_params: 116,
        frame_flags: 292,
        frame_colour: 296,
        frame_errors: 344,
    },
];

/// The entry points of one loaded FFmpeg.
///
/// Held only as `&'static Api`, and the libraries in it are never closed, so the function
/// pointers stay valid for the life of the process.
pub struct Api {
    _avcodec: libloading::Library,
    _avutil: libloading::Library,
    pub layout: &'static Version,
    pub version: LibavVersion,

    pub avcodec_find_decoder_by_name: unsafe extern "C" fn(name: *const c_char) -> *const c_void,
    pub avcodec_alloc_context3: unsafe extern "C" fn(codec: *const c_void) -> *mut AVCodecContext,
    pub avcodec_free_context: unsafe extern "C" fn(context: *mut *mut AVCodecContext),
    pub avcodec_open2: unsafe extern "C" fn(
        context: *mut AVCodecContext,
        codec: *const c_void,
        options: *mut *mut c_void,
    ) -> c_int,
    pub avcodec_send_packet:
        unsafe extern "C" fn(context: *mut AVCodecContext, packet: *const AVPacket) -> c_int,
    pub avcodec_receive_frame:
        unsafe extern "C" fn(context: *mut AVCodecContext, frame: *mut AVFrame) -> c_int,
    pub avcodec_flush_buffers: unsafe extern "C" fn(context: *mut AVCodecContext),
    pub av_packet_alloc: unsafe extern "C" fn() -> *mut AVPacket,
    pub av_packet_free: unsafe extern "C" fn(packet: *mut *mut AVPacket),
    pub av_packet_unref: unsafe extern "C" fn(packet: *mut AVPacket),
    pub av_new_packet: unsafe extern "C" fn(packet: *mut AVPacket, size: c_int) -> c_int,

    pub av_frame_alloc: unsafe extern "C" fn() -> *mut AVFrame,
    pub av_frame_free: unsafe extern "C" fn(frame: *mut *mut AVFrame),
    pub av_frame_unref: unsafe extern "C" fn(frame: *mut AVFrame),
    pub av_mallocz: unsafe extern "C" fn(size: usize) -> *mut c_void,
    pub av_opt_set: unsafe extern "C" fn(
        object: *mut c_void,
        name: *const c_char,
        value: *const c_char,
        search_flags: c_int,
    ) -> c_int,
    pub av_opt_set_int: unsafe extern "C" fn(
        object: *mut c_void,
        name: *const c_char,
        value: i64,
        search_flags: c_int,
    ) -> c_int,
    pub av_get_pix_fmt_name: unsafe extern "C" fn(format: c_int) -> *const c_char,
    pub av_strerror: unsafe extern "C" fn(error: c_int, buffer: *mut c_char, size: usize) -> c_int,
}

/// Resolves one symbol to a function pointer of the type of the field it is assigned to.
macro_rules! sym {
    ($library:expr, $name:ident) => {{
        // SAFETY: the symbol is the C function of that name, whose signature in the public
        // headers of every version in `VERSIONS` is that of the `Api` field this value is
        // assigned to. The pointer is stored beside the library it comes from, which is
        // never closed, because an `Api` is only ever held in a static.
        let symbol = unsafe { $library.get(concat!(stringify!($name), "\0").as_bytes()) }
            .map_err(|error| error.to_string())?;
        *symbol
    }};
}

impl Api {
    /// Opens one major version, or says why it cannot be used.
    fn load(supported: &'static Version) -> Result<Self, String> {
        let open = |name: String| {
            // SAFETY: opening runs the library's constructors. The name carries the major
            // version, so this is a system FFmpeg library, whose constructors have no
            // requirements, and the handle is kept for the life of the process.
            unsafe { libloading::Library::new(&name) }.map_err(|error| error.to_string())
        };
        let avcodec = open(format!("libavcodec.so.{}", supported.avcodec))?;
        let avutil = open(format!("libavutil.so.{}", supported.avutil))?;

        let avcodec_version: unsafe extern "C" fn() -> c_uint = sym!(avcodec, avcodec_version);
        let avutil_version: unsafe extern "C" fn() -> c_uint = sym!(avutil, avutil_version);
        // SAFETY: both take no arguments and return a constant.
        let (codec, util) = unsafe { (avcodec_version(), avutil_version()) };
        // `AV_VERSION_INT`: major << 16 | minor << 8 | micro.
        if (codec >> 16, util >> 16) != (supported.avcodec, supported.avutil) {
            return Err(format!(
                "libavcodec.so.{} reports version {}, and libavutil.so.{} version {}",
                supported.avcodec,
                codec >> 16,
                supported.avutil,
                util >> 16
            ));
        }

        Ok(Self {
            layout: supported,
            version: LibavVersion {
                major: codec >> 16,
                minor: codec >> 8 & 0xff,
                micro: codec & 0xff,
            },
            avcodec_find_decoder_by_name: sym!(avcodec, avcodec_find_decoder_by_name),
            avcodec_alloc_context3: sym!(avcodec, avcodec_alloc_context3),
            avcodec_free_context: sym!(avcodec, avcodec_free_context),
            avcodec_open2: sym!(avcodec, avcodec_open2),
            avcodec_send_packet: sym!(avcodec, avcodec_send_packet),
            avcodec_receive_frame: sym!(avcodec, avcodec_receive_frame),
            avcodec_flush_buffers: sym!(avcodec, avcodec_flush_buffers),
            av_packet_alloc: sym!(avcodec, av_packet_alloc),
            av_packet_free: sym!(avcodec, av_packet_free),
            av_packet_unref: sym!(avcodec, av_packet_unref),
            av_new_packet: sym!(avcodec, av_new_packet),
            av_frame_alloc: sym!(avutil, av_frame_alloc),
            av_frame_free: sym!(avutil, av_frame_free),
            av_frame_unref: sym!(avutil, av_frame_unref),
            av_mallocz: sym!(avutil, av_mallocz),
            av_opt_set: sym!(avutil, av_opt_set),
            av_opt_set_int: sym!(avutil, av_opt_set_int),
            av_get_pix_fmt_name: sym!(avutil, av_get_pix_fmt_name),
            av_strerror: sym!(avutil, av_strerror),
            _avcodec: avcodec,
            _avutil: avutil,
        })
    }

    /// FFmpeg's own software decoder for `codec`, or null where this build has none.
    ///
    /// Looked up by name, because a lookup by codec can return a wrapper around a GPU. AV1
    /// is libdav1d's: FFmpeg's own decoder needs a GPU, and the one around libaom does not
    /// hold a picture to a size. For the same reason VP9 is never libvpx's.
    pub fn find_decoder(&self, codec: Codec) -> *const c_void {
        let name = match codec {
            Codec::Hevc => c"hevc",
            Codec::H264 => c"h264",
            Codec::Av1 => c"libdav1d",
            Codec::Vp9 => c"vp9",
            Codec::ProRes => c"prores",
        };
        // SAFETY: `name` is NUL-terminated. The result is null or points to a constant of
        // the library, which is never closed.
        unsafe { (self.avcodec_find_decoder_by_name)(name.as_ptr()) }
    }

    /// The name of a pixel format, or `None` for a number that is not one.
    pub fn pixel_format_name(&self, format: c_int) -> Option<&'static str> {
        // SAFETY: any number is allowed. The result is null or a NUL-terminated constant of
        // the library, which is never closed.
        let name = unsafe {
            let name = (self.av_get_pix_fmt_name)(format);
            (!name.is_null()).then(|| CStr::from_ptr(name))
        }?;
        name.to_str().ok()
    }

    /// FFmpeg's description of an error code.
    pub fn error_text(&self, error: c_int) -> String {
        let mut buffer = [0 as c_char; 128];
        // SAFETY: the pointer and length describe `buffer`, which stays zero-terminated
        // because FFmpeg writes at most `size` bytes with a terminator among them.
        let text = unsafe {
            (self.av_strerror)(error, buffer.as_mut_ptr(), buffer.len());
            CStr::from_ptr(buffer.as_ptr())
        };
        text.to_string_lossy().into_owned()
    }
}

/// The newest loaded FFmpeg that decodes `codec`, or why there is none. Each version is
/// opened at most once per process, and only when no newer one has the codec.
pub fn api_for(codec: Codec) -> Result<&'static Api, String> {
    static LOADED: [OnceLock<Result<Api, String>>; VERSIONS.len()] =
        [const { OnceLock::new() }; VERSIONS.len()];
    let mut without_codec = Vec::new();
    let mut failures = Vec::new();
    for (version, slot) in VERSIONS.iter().zip(&LOADED) {
        match slot.get_or_init(|| Api::load(version)) {
            Ok(api) if !api.find_decoder(codec).is_null() => return Ok(api),
            Ok(api) => without_codec.push(api.version.to_string()),
            Err(error) => failures.push(error.as_str()),
        }
    }
    Err(if without_codec.is_empty() {
        format!(
            "no FFmpeg 7, 8, or 9 could be loaded ({})",
            failures.join("; ")
        )
    } else {
        format!(
            "the installed FFmpeg was built without a {codec} decoder ({})",
            without_codec.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;

    /// The offsets a C compiler gives for the headers of FFmpeg 7.1, 8.0, and 9.0, which
    /// agree on every field here.
    #[test]
    fn layouts_match_the_headers() {
        assert_eq!(offset_of!(AVCodecContext, log_level_offset), 8);
        assert_eq!(offset_of!(AVCodecContext, codec_tag), 28);
        assert_eq!(offset_of!(AVCodecContext, opaque), 48);
        assert_eq!(offset_of!(AVCodecContext, extradata), 72);
        assert_eq!(offset_of!(AVCodecContext, extradata_size), 80);

        assert_eq!(offset_of!(AVFrame, data), 0);
        assert_eq!(offset_of!(AVFrame, linesize), 64);
        assert_eq!(offset_of!(AVFrame, width), 104);
        assert_eq!(offset_of!(AVFrame, height), 108);
        assert_eq!(offset_of!(AVFrame, format), 116);
        assert_eq!(offset_of!(AVFrame, pts), 136);

        assert_eq!(offset_of!(AVPacket, pts), 8);
        assert_eq!(offset_of!(AVPacket, data), 24);
        assert_eq!(offset_of!(AVPacket, size), 32);
    }

    /// The same for the part of `AVCodecContext` that moved in FFmpeg 8.
    #[test]
    fn stream_params_match_the_headers() {
        for version in &VERSIONS {
            let width = if version.avcodec == 61 { 116 } else { 112 };
            let offset = |field| version.stream_params + field;
            assert_eq!(offset(offset_of!(StreamParams, width)), width);
            assert_eq!(offset(offset_of!(StreamParams, coded_width)), width + 8);
            assert_eq!(offset(offset_of!(StreamParams, coded_height)), width + 12);
            assert_eq!(offset(offset_of!(StreamParams, pix_fmt)), width + 24);
            assert_eq!(
                offset(offset_of!(StreamParams, color_primaries)),
                width + 32
            );
            assert_eq!(offset(offset_of!(StreamParams, color_trc)), width + 36);
            assert_eq!(offset(offset_of!(StreamParams, colorspace)), width + 40);
            assert_eq!(offset(offset_of!(StreamParams, color_range)), width + 44);
            // `get_format` is a pointer some fields after that one.
            assert!(offset(size_of::<StreamParams>()) <= GET_FORMAT);
            assert_eq!(GET_FORMAT % align_of::<GetFormat>(), 0);
        }
        assert_eq!(GET_FORMAT, 192);
    }

    /// And for the part of `AVFrame` that did.
    #[test]
    fn frame_errors_match_the_headers() {
        let places = VERSIONS
            .each_ref()
            .map(|v| (v.avcodec, v.frame_flags, v.frame_errors));
        assert_eq!(places, [(63, 276, 320), (62, 276, 320), (61, 292, 344)]);
    }

    /// The colour of a frame moved with them.
    #[test]
    fn frame_colour_matches_the_headers() {
        for version in &VERSIONS {
            let range = if version.avcodec == 61 { 296 } else { 280 };
            let offset = |field| version.frame_colour + field;
            assert_eq!(offset(offset_of!(FrameColour, color_range)), range);
            assert_eq!(offset(offset_of!(FrameColour, color_primaries)), range + 4);
            assert_eq!(offset(offset_of!(FrameColour, color_trc)), range + 8);
            assert_eq!(offset(offset_of!(FrameColour, colorspace)), range + 12);
        }
    }

    /// Where an FFmpeg is installed, its own accessors find the fields where this crate
    /// does.
    #[test]
    fn a_loaded_version_agrees_on_the_fields_that_move() {
        for version in &VERSIONS {
            let Ok(api) = Api::load(version) else {
                continue;
            };
            let codec = api.find_decoder(Codec::H264);
            // SAFETY: the context is used only when it was allocated, its options are set by
            // name, and the fields read are plain integers and a function pointer at the
            // places this test is about. It is freed once.
            unsafe {
                let mut context = (api.avcodec_alloc_context3)(codec);
                assert!(!context.is_null());
                let object = context.cast();
                let stated = [
                    (c"color_primaries", 9),
                    (c"color_trc", 16),
                    (c"colorspace", 10),
                    (c"color_range", 2),
                ];
                for (name, value) in stated {
                    let set = (api.av_opt_set_int)(object, name.as_ptr(), value, 0);
                    assert!(set >= 0, "{name:?}");
                }
                let params = context
                    .byte_add(version.stream_params)
                    .cast::<StreamParams>()
                    .read();
                assert_eq!(params.color_primaries, 9);
                assert_eq!(params.color_trc, 16);
                assert_eq!(params.colorspace, 10);
                assert_eq!(params.color_range, 2);
                assert_eq!(params.pix_fmt, NO_FORMAT);
                let get_format = context
                    .byte_add(GET_FORMAT)
                    .cast::<Option<GetFormat>>()
                    .read();
                assert!(get_format.is_some());
                (api.avcodec_free_context)(&mut context);

                // A blank frame states nothing about its colour, which is 2 for all but the
                // range, and the fields around those four are 0. So no other place reads so.
                let mut frame = (api.av_frame_alloc)();
                assert!(!frame.is_null());
                let colour = frame.byte_add(version.frame_colour);
                assert_eq!(colour.cast::<[c_int; 5]>().read(), [0, 2, 2, 2, 0]);
                (api.av_frame_free)(&mut frame);
            }
        }
    }

    #[test]
    fn error_codes_match_the_headers() {
        assert_eq!(EOF, -541_478_725);
        assert_eq!(PATCH_WELCOME, -1_163_346_256);
    }

    #[test]
    fn a_library_that_is_not_there_says_so() {
        static MISSING: Version = Version {
            avcodec: 9999,
            avutil: 9999,
            stream_params: 0,
            frame_flags: 0,
            frame_colour: 0,
            frame_errors: 0,
        };
        let error = Api::load(&MISSING).err().expect("no such version");
        assert!(error.contains("libavcodec.so.9999"), "{error}");
    }
}
