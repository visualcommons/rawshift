//! The safe decoder over [`sys`](crate::sys).

use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use crate::layout::{Layout, check_size, coded_limits};
use crate::sys::{self, AVCodecContext, AVFrame, AVPacket, Api, StreamParams};
use crate::{Cicp, Codec, DecodeLimits, Frame, LibavError, LibavVersion};

/// The FFmpeg that would decode `codec`, or why none does.
///
/// Opens the libraries on the first call and is cheap after that.
///
/// # Errors
///
/// [`LibavError::Unavailable`] when no supported FFmpeg is installed, or none that is
/// has the codec.
pub fn probe(codec: Codec) -> Result<LibavVersion, LibavError> {
    find_api(codec).map(|api| api.version)
}

fn find_api(codec: Codec) -> Result<&'static Api, LibavError> {
    sys::api_for(codec).map_err(|reason| LibavError::Unavailable { codec, reason })
}

/// A software decoder for one coded stream.
///
/// Packets go in and frames come out, and neither side is in step with the other: a
/// stream that reorders pictures holds them back. After each
/// [`send_packet`](Self::send_packet), take frames until there is none. After the last
/// one, [`flush`](Self::flush) and take the rest.
///
/// Decoding is strict: a stream FFmpeg finds an error in fails, where the `ffmpeg`
/// command line would conceal it. FFmpeg does not notice when a whole slice is missing,
/// though, and its samples are then zero, or those of an earlier picture of the stream.
/// Nor does it always notice when a slice is cut short: unless the slice has entry points
/// for its rows of blocks, the samples after the cut are arbitrary.
///
/// It uses the calling thread only. It keeps FFmpeg from
/// printing, except for one message about a picture of an impossible size, which FFmpeg
/// does not tie to a decoder.
pub struct Decoder {
    api: &'static Api,
    codec: Codec,
    limits: DecodeLimits,
    /// Never null, and used by this value alone, as `packet` and `frame` are.
    context: *mut AVCodecContext,
    packet: *mut AVPacket,
    frame: *mut AVFrame,
}

// SAFETY: the pointers are owned by this value alone, and FFmpeg ties none of the objects
// to a thread. Moving the value moves all use of them with it.
unsafe impl Send for Decoder {}

impl Decoder {
    /// Opens a decoder for a stream.
    ///
    /// `extradata` is the configuration the container stores apart from the pictures. For
    /// HEVC that is the parameter sets, either as an `hvcC` record, in which case packets
    /// are length-prefixed NAL units, or with start codes, in which case packets have them
    /// too.
    ///
    /// It has to state the picture size, which is held to `limits` before FFmpeg allocates
    /// memory for a picture. A later packet can still bring parameter sets with another
    /// size. FFmpeg holds that one to the number of pixels in `limits` as well, but only
    /// after cropping, so take parameter sets out of the packets of an untrusted file. When
    /// adding start codes to its NAL units, refuse one that already contains one, because
    /// FFmpeg would find another unit in it.
    ///
    /// # Errors
    ///
    /// [`LibavError::Unavailable`] as for [`probe`], or for a stream in a format this crate
    /// does not return. [`LibavError::LimitExceeded`] when `extradata` states a size past
    /// `limits`, and [`LibavError::Decode`] when it is malformed or states none.
    pub fn open(codec: Codec, extradata: &[u8], limits: DecodeLimits) -> Result<Self, LibavError> {
        let api = find_api(codec)?;
        let av_codec = api.find_decoder(codec);
        // Built first, so that every early return below frees what was allocated.
        // SAFETY: `av_codec` is a decoder of this library, and the other two take nothing.
        let this = unsafe {
            Self {
                api,
                codec,
                limits,
                context: (api.avcodec_alloc_context3)(av_codec),
                packet: (api.av_packet_alloc)(),
                frame: (api.av_frame_alloc)(),
            }
        };
        if this.context.is_null() || this.packet.is_null() || this.frame.is_null() {
            return Err(this.failed("out of memory"));
        }

        // Applied through FFmpeg's option names, which do not move between versions.
        // `threads` is 1, because a caller decodes several pictures at once if it wants to.
        // `unaligned` makes cropping at the left edge exact.
        this.set_option(c"threads", 1)?;
        let max_pixels = coded_limits(limits).max_pixels().min(i32::MAX as u64);
        this.set_option(c"max_pixels", max_pixels as i64)?;
        this.set_flags(c"flags", c"+unaligned")?;
        this.set_flags(c"err_detect", c"+explode")?;

        let extradata_copy = if extradata.is_empty() {
            ptr::null_mut()
        } else {
            this.padded_copy(extradata)?
        };
        // SAFETY: `context` is live, and not open yet, so its public fields may be written.
        // It takes ownership of `extradata`, which was allocated by `av_mallocz` with
        // padding after `extradata_size` bytes, and frees it in `avcodec_free_context`.
        // The log level offset keeps this context silent without changing the log level of
        // the process.
        let opened = unsafe {
            (*this.context).extradata = extradata_copy;
            (*this.context).extradata_size = extradata.len() as c_int;
            (*this.context).log_level_offset = sys::LOG_NOTHING;
            (api.avcodec_open2)(this.context, av_codec, ptr::null_mut())
        };
        this.check(opened, "the stream configuration was refused")?;
        this.check_configured_size()?;
        Ok(this)
    }

    /// Submits one coded picture. `pts` comes back on the frame it becomes.
    ///
    /// # Errors
    ///
    /// [`LibavError::Decode`] when the packet is malformed or past the limits, or when
    /// finished frames were not taken first, and [`LibavError::Unavailable`] when it uses
    /// something FFmpeg does not implement.
    pub fn send_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<(), LibavError> {
        if data.is_empty() {
            // FFmpeg would read an empty packet as the end of the stream.
            return Err(self.failed("the packet is empty"));
        }
        let size = self.checked_len(data.len())?;
        // SAFETY: `packet` is live and blank. `av_new_packet` gives it a buffer of `size`
        // bytes and padding, which `data` is copied into only when that succeeded.
        // FFmpeg takes its own reference to the buffer, and ours is dropped either way.
        let sent = unsafe {
            let allocated = (self.api.av_new_packet)(self.packet, size);
            if allocated < 0 {
                allocated
            } else {
                ptr::copy_nonoverlapping(data.as_ptr(), (*self.packet).data, data.len());
                (*self.packet).pts = pts.unwrap_or(sys::NO_PTS);
                let sent = (self.api.avcodec_send_packet)(self.context, self.packet);
                (self.api.av_packet_unref)(self.packet);
                sent
            }
        };
        self.check(sent, "the packet was refused")
    }

    /// Signals the end of the stream, which releases every frame still held back.
    ///
    /// # Errors
    ///
    /// [`LibavError::Decode`] when finished frames were not taken first.
    pub fn flush(&mut self) -> Result<(), LibavError> {
        // SAFETY: `context` is open, and a null packet is how the end is signalled.
        let sent = unsafe { (self.api.avcodec_send_packet)(self.context, ptr::null()) };
        if sent == sys::EOF {
            return Ok(()); // already flushed
        }
        self.check(sent, "the end of the stream was refused")
    }

    /// Takes the next picture in output order, or `None` when none is ready.
    ///
    /// # Errors
    ///
    /// [`LibavError::Decode`] when a picture is malformed, [`LibavError::LimitExceeded`]
    /// when it is past the limits, and [`LibavError::Unavailable`] when it uses something
    /// FFmpeg does not implement or is in a format this crate does not return.
    pub fn receive_frame(&mut self) -> Result<Option<Frame>, LibavError> {
        // SAFETY: `context` is open and `frame` is live. FFmpeg clears `frame` first.
        let received = unsafe { (self.api.avcodec_receive_frame)(self.context, self.frame) };
        if received == sys::AGAIN || received == sys::EOF {
            return Ok(None);
        }
        self.check(received, "the picture was refused")?;
        let frame = self.copy_frame();
        // SAFETY: `frame` is live, and nothing keeps a pointer into its planes.
        unsafe { (self.api.av_frame_unref)(self.frame) };
        frame.map(Some)
    }

    /// Drops every pending frame and reference picture, as before a seek. The next packet
    /// has to start a new sequence.
    pub fn reset(&mut self) {
        // SAFETY: `context` is open.
        unsafe { (self.api.avcodec_flush_buffers)(self.context) }
    }

    /// Copies the received picture out of FFmpeg's buffers.
    fn copy_frame(&self) -> Result<Frame, LibavError> {
        // SAFETY: `frame` holds a picture `avcodec_receive_frame` just filled in, and this
        // borrow ends before anything writes to it again.
        let frame = unsafe { &*self.frame };
        let (Ok(width @ 1..), Ok(height @ 1..)) =
            (u32::try_from(frame.width), u32::try_from(frame.height))
        else {
            return Err(self.failed("the decoded picture has no size"));
        };
        let layout = self.layout(frame.format)?;
        check_size(self.limits, width, height, Some(layout)).map_err(|r| self.too_large(r))?;

        let sample_bytes = if layout.bit_depth > 8 { 2 } else { 1 };
        let mut planes: [Vec<u16>; 3] = Default::default();
        for (index, (columns, rows)) in layout.plane_sizes(width, height).into_iter().enumerate() {
            if rows == 0 {
                continue;
            }
            let row_bytes = columns * sample_bytes;
            let data = frame.data[index];
            let stride = usize::try_from(frame.linesize[index])
                .ok()
                .filter(|&stride| stride >= row_bytes && !data.is_null())
                .ok_or_else(|| self.failed("the decoded picture has an invalid plane"))?;
            let plane = &mut planes[index];
            plane
                .try_reserve_exact(columns * rows)
                .map_err(|_| self.failed("out of memory"))?;
            for row in 0..rows {
                // SAFETY: FFmpeg describes a plane of a planar format by a pointer to its
                // first row and the distance between rows. `layout` is that format's, so
                // the plane has at least `rows` rows of `row_bytes` bytes, unchanged while
                // `self` is borrowed. All are initialised, even where the decoder wrote
                // nothing: FFmpeg fills the buffers of its picture pool when it makes them.
                let row = unsafe { std::slice::from_raw_parts(data.add(row * stride), row_bytes) };
                if sample_bytes == 1 {
                    plane.extend(row.iter().map(|&sample| u16::from(sample)));
                } else {
                    let samples = row.as_chunks::<2>().0;
                    plane.extend(samples.iter().map(|&sample| u16::from_le_bytes(sample)));
                }
            }
        }

        let params = self.stream_params();
        // FFmpeg numbers these as ITU-T H.273 does.
        let code_point = |value| u16::try_from(value).unwrap_or(2);
        Ok(Frame {
            width,
            height,
            bit_depth: layout.bit_depth,
            chroma: layout.chroma,
            colour: Cicp {
                color_primaries: code_point(params.color_primaries),
                transfer_characteristics: code_point(params.color_trc),
                matrix_coefficients: code_point(params.colorspace),
                full_range: layout.full_range || params.color_range == sys::RANGE_FULL,
            },
            pts: (frame.pts != sys::NO_PTS).then_some(frame.pts),
            planes,
        })
    }

    /// Holds the size the configuration states to the limits. FFmpeg has read the
    /// parameter sets by now and has allocated nothing for a picture.
    fn check_configured_size(&self) -> Result<(), LibavError> {
        let params = self.stream_params();
        let (Ok(coded_width @ 1..), Ok(coded_height @ 1..)) = (
            u32::try_from(params.coded_width),
            u32::try_from(params.coded_height),
        ) else {
            return Err(self.failed("the stream configuration states no picture size"));
        };
        let layout = self.layout(params.pix_fmt)?;
        let output = |cropped, coded| u32::try_from(cropped).unwrap_or(coded);
        check_size(
            self.limits,
            output(params.width, coded_width),
            output(params.height, coded_height),
            Some(layout),
        )
        .and_then(|()| check_size(coded_limits(self.limits), coded_width, coded_height, None))
        .map_err(|reason| self.too_large(reason))
    }

    fn stream_params(&self) -> StreamParams {
        // SAFETY: `context` is live, and `stream_params` is where the headers of the loaded
        // version, which was checked, place these fields. All of them are plain integers.
        unsafe {
            self.context
                .byte_add(self.api.stream_params)
                .cast::<StreamParams>()
                .read()
        }
    }

    fn layout(&self, format: c_int) -> Result<Layout, LibavError> {
        let name = self.api.pixel_format_name(format).unwrap_or("unknown");
        Layout::from_name(name).ok_or_else(|| LibavError::Unavailable {
            codec: self.codec,
            reason: format!("pictures in the {name} format are not supported"),
        })
    }

    fn set_option(&self, name: &CStr, value: i64) -> Result<(), LibavError> {
        let object = self.context.cast::<c_void>();
        // SAFETY: a codec context starts with its `AVClass`, which is what makes it an
        // object with options, and `name` is NUL-terminated.
        let set = unsafe { (self.api.av_opt_set_int)(object, name.as_ptr(), value, 0) };
        self.check(set, "an option was refused")
    }

    fn set_flags(&self, name: &CStr, value: &CStr) -> Result<(), LibavError> {
        let object = self.context.cast::<c_void>();
        // SAFETY: as in `set_option`, and `value` is NUL-terminated too.
        let set = unsafe { (self.api.av_opt_set)(object, name.as_ptr(), value.as_ptr(), 0) };
        self.check(set, "an option was refused")
    }

    /// `data` in memory FFmpeg can free, with the padding it wants.
    fn padded_copy(&self, data: &[u8]) -> Result<*mut u8, LibavError> {
        self.checked_len(data.len())?;
        // SAFETY: the allocation holds `data` and the padding, and is used only when it
        // succeeded.
        unsafe {
            let copy = (self.api.av_mallocz)(data.len() + sys::INPUT_PADDING).cast::<u8>();
            if copy.is_null() {
                return Err(self.failed("out of memory"));
            }
            ptr::copy_nonoverlapping(data.as_ptr(), copy, data.len());
            Ok(copy)
        }
    }

    /// `len` as the C `int` FFmpeg takes, with room for padding.
    fn checked_len(&self, len: usize) -> Result<c_int, LibavError> {
        len.checked_add(sys::INPUT_PADDING)
            .filter(|&padded| c_int::try_from(padded).is_ok())
            .map(|_| len as c_int)
            .ok_or_else(|| self.failed("the input is over 2 GB"))
    }

    fn check(&self, code: c_int, context: &str) -> Result<(), LibavError> {
        if code >= 0 {
            return Ok(());
        }
        let message = format!("{context}: {}", self.api.error_text(code));
        Err(match code {
            sys::PATCH_WELCOME | sys::NO_SYS => LibavError::Unavailable {
                codec: self.codec,
                reason: message,
            },
            _ => self.failed(message),
        })
    }

    fn failed(&self, message: impl Into<String>) -> LibavError {
        LibavError::Decode {
            codec: self.codec,
            message: message.into(),
        }
    }

    fn too_large(&self, reason: String) -> LibavError {
        LibavError::LimitExceeded {
            codec: self.codec,
            reason,
        }
    }
}

impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoder")
            .field("codec", &self.codec)
            .field("version", &self.api.version)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: each object was allocated by the matching function and is freed once.
        // All three accept a pointer to null, which is what a failed allocation left.
        unsafe {
            (self.api.avcodec_free_context)(&mut self.context);
            (self.api.av_packet_free)(&mut self.packet);
            (self.api.av_frame_free)(&mut self.frame);
        }
    }
}
