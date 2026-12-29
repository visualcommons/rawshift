//! The safe decoder over [`sys`](crate::sys).

use std::ffi::{CStr, c_int, c_void};
use std::ptr;

use crate::layout::{Layout, check_size, coded_limits, pixel_cap};
use crate::prores;
use crate::sys::{
    self, AVCodecContext, AVFrame, AVPacket, Api, FrameColour, GetFormat, StreamParams,
};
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
/// command line would conceal it. In H.264 it may report a missing slice only when the
/// picture is output, after pictures that refer to it, and it does not always notice when a
/// slice is cut short or its data was changed. In HEVC it does not notice a missing slice at all, and its samples
/// are then zero, or those of an earlier picture of the stream. Nor does it always notice
/// when a slice is cut short: unless the slice has entry points for its rows of blocks, the
/// samples after the cut are arbitrary.
///
/// After an error the pictures that refer to the damaged one can still come out, and look
/// intact. A caller that cannot accept that calls [`reset`](Self::reset) and goes on from
/// the next keyframe.
///
/// It uses the calling thread only. It keeps FFmpeg from
/// printing, except for one message about a picture of an impossible size, which FFmpeg
/// does not tie to a decoder.
pub struct Decoder {
    api: &'static Api,
    codec: Codec,
    limits: DecodeLimits,
    extradata: Vec<u8>,
    /// Whether FFmpeg fails on every error now.
    strict: bool,
    /// Whether FFmpeg may output an H.264 picture before it knows that none goes before it.
    in_decoding_order: bool,
    /// Why the stream was refused, until the next reset.
    refused: Option<LibavError>,
    /// Never null. Shared with `context`, which passes it to [`choose_format`].
    guard: *mut Guard,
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
    /// `extradata` is the configuration the container stores apart from the pictures:
    ///
    /// - HEVC and H.264: the parameter sets, either as an `hvcC` or `avcC` record, in which
    ///   case packets are length-prefixed NAL units, or with start codes, in which case
    ///   packets have them too.
    /// - AV1: an `av1C` record.
    /// - VP9: nothing.
    /// - ProRes: the four-character code of the container, such as `apch`, as Matroska
    ///   stores it too. The samples come out at 12 bits for `ap4h` and `ap4x`, and at 10
    ///   bits for any other code and without one, as from the `ffmpeg` command line.
    ///
    /// It may be empty where the packets bring the same.
    ///
    /// The size of a picture is held to `limits` before FFmpeg allocates memory for one,
    /// whether `extradata` states it or a packet does, at the start or later. The bytes of
    /// a picture count as two for each sample, at every depth, those of alpha included. Two
    /// things are not covered:
    ///
    /// - FFmpeg keeps several pictures at a time, up to 16 for HEVC and H.264, and tables
    ///   beside them. For HEVC it allocates the tables of a new size, about a quarter of a
    ///   byte for each pixel, before that size is checked.
    /// - The sides of an AV1 picture that `extradata` does not state are checked after it is
    ///   decoded. The number of its pixels is held to what `limits` admit before that.
    ///
    /// # Errors
    ///
    /// [`LibavError::Unavailable`] as for [`probe`], or for a stream in a format this crate
    /// does not return. [`LibavError::LimitExceeded`] when `extradata` states a size past
    /// `limits`, and [`LibavError::Decode`] when it is malformed.
    pub fn open(codec: Codec, extradata: &[u8], limits: DecodeLimits) -> Result<Self, LibavError> {
        let api = find_api(codec)?;
        let av_codec = api.find_decoder(codec);
        let guard = Box::into_raw(Box::new(Guard {
            api,
            codec,
            limits,
            refusal: None,
        }));
        // Built first, so that every early return below frees what was allocated.
        // SAFETY: `av_codec` is a decoder of this library, and the other two take nothing.
        let mut this = unsafe {
            Self {
                api,
                codec,
                limits,
                extradata: extradata.to_vec(),
                strict: true,
                in_decoding_order: false,
                refused: None,
                guard,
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
        if codec == Codec::Av1 {
            // libdav1d allocates without asking `choose_format`, but keeps to this.
            this.set_option(c"max_pixels", pixel_cap(limits))?;
        }
        if codec == Codec::H264 {
            this.set_compliance(false)?;
        }
        this.set_flags(c"flags", c"+unaligned")?;
        this.set_flags(c"err_detect", c"+explode")?;

        // FFmpeg takes this from a field of its own.
        let mut codec_tag = 0;
        if codec == Codec::ProRes && !extradata.is_empty() {
            let code = extradata.try_into();
            let code = code.map_err(|_| this.failed("the container code is not four bytes"))?;
            codec_tag = u32::from_le_bytes(code);
        }
        let extradata_copy = if extradata.is_empty() || codec == Codec::ProRes {
            ptr::null_mut()
        } else {
            this.padded_copy(extradata)?
        };
        // SAFETY: `context` is live, and not open yet, so its public fields may be written.
        // It takes ownership of `extradata`, which was allocated by `av_mallocz` with
        // padding after `extradata_size` bytes, and frees it in `avcodec_free_context`.
        // The log level offset keeps this context silent without changing the log level of
        // the process. `opaque` is the caller's to use, and `get_format` is a field of the
        // type written, at the place the headers of the loaded version give it. The guard it
        // reads through `opaque` lives until after the context is freed.
        let opened = unsafe {
            (*this.context).opaque = guard.cast();
            this.context
                .byte_add(sys::GET_FORMAT)
                .cast::<GetFormat>()
                .write(choose_format);
            (*this.context).codec_tag = codec_tag;
            if !extradata_copy.is_null() {
                (*this.context).extradata = extradata_copy;
                (*this.context).extradata_size = extradata.len() as c_int;
            }
            (*this.context).log_level_offset = sys::LOG_NOTHING;
            (api.avcodec_open2)(this.context, av_codec, ptr::null_mut())
        };
        if codec == Codec::Av1 && opened == sys::INVALID {
            // The only use the libdav1d wrapper has for this code when it opens.
            return Err(this.too_large("the picture is too large".to_string()));
        }
        this.check(opened, "the stream configuration was refused")?;
        // SAFETY: `context` is live.
        let params = unsafe { stream_params(api, this.context) };
        if params.coded_width != 0 || params.coded_height != 0 {
            check_stream(api, codec, limits, &params, params.pix_fmt)?;
        }
        Ok(this)
    }

    /// Submits one coded picture. `pts` comes back on the frame it becomes.
    ///
    /// # Errors
    ///
    /// [`LibavError::Decode`] when the packet is malformed, or when
    /// finished frames were not taken first, and [`LibavError::Unavailable`] when it uses
    /// something FFmpeg does not implement. [`LibavError::LimitExceeded`] when it states a
    /// size past the limits. After that, and after a format this crate does not return, every
    /// packet fails in the same way until a [`reset`](Self::reset).
    pub fn send_packet(&mut self, data: &[u8], pts: Option<i64>) -> Result<(), LibavError> {
        if let Some(refused) = &self.refused {
            return Err(refused.clone());
        }
        if data.is_empty() {
            // FFmpeg would read an empty packet as the end of the stream.
            return Err(self.failed("the packet is empty"));
        }
        if self.codec == Codec::ProRes
            && let Some(header) = prores::Header::read(data)
        {
            let size = check_size(
                self.limits,
                header.width,
                header.height,
                Some(header.layout),
            );
            if let Err(reason) = size {
                let refused = self.too_large(reason);
                self.refused = Some(refused.clone());
                return Err(refused);
            }
            if header.lacks_field {
                return Err(self.failed("the second field of the frame is missing"));
            }
            if header.lacks_alpha(data) {
                return Err(self.failed("a slice of the frame lacks its alpha"));
            }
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

    /// Whether the packets from here on may tell this decoder to forget pictures that it never
    /// had. It stays so until this is called again, or [`reset`](Self::reset).
    ///
    /// A healthy H.264 stream does so after a recovery point, where decoding started there or
    /// another stream was joined on there. FFmpeg refuses such a packet, and with it the frame
    /// that was due. It has no setting for this one check. So with `true`, FFmpeg fails on
    /// nothing that it can conceal, and only marks the picture. Then
    /// [`receive_frame`](Self::receive_frame) reports the damage that FFmpeg finds in a slice, but
    /// not a reference picture that is missing, and not always a slice whose header is damaged. After such a
    /// header, in any kind of picture, the frame can be missing or wrong without an error, and
    /// so can later ones.
    ///
    /// This decoder does not check the headers. Allow it only for single packets in which the
    /// caller has read the header of every slice, and found one that needs it.
    ///
    /// # Errors
    ///
    /// [`LibavError::Decode`] when FFmpeg does not take the setting.
    pub fn allow_unknown_pictures(&mut self, allow: bool) -> Result<(), LibavError> {
        if self.strict == allow {
            let value = if allow { c"0" } else { c"explode" };
            self.set_flags(c"err_detect", value)?;
            self.strict = !allow;
        }
        Ok(())
    }

    /// Whether an H.264 stream shows its pictures in the order they are stored in, where it does
    /// not state how far it reorders them. A new decoder assumes that it does not. Other codecs
    /// are not affected.
    ///
    /// With `false`, FFmpeg then holds back as many pictures as the level of the stream lets it
    /// reorder, up to 15. With `true`, it outputs a picture at once. If the stream reorders
    /// pictures all the same, FFmpeg drops each one that comes too late, without an error, and
    /// holds back more from there on. It never goes back to holding back fewer.
    ///
    /// Call it before the packet that it is to apply to. It stays so until it is called again,
    /// also over a [`reset`](Self::reset).
    ///
    /// # Errors
    ///
    /// [`LibavError::Decode`] when FFmpeg does not take the setting.
    pub fn output_in_decoding_order(&mut self, keeps: bool) -> Result<(), LibavError> {
        if self.codec == Codec::H264 && self.in_decoding_order != keeps {
            self.set_compliance(keeps)?;
            self.in_decoding_order = keeps;
        }
        Ok(())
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
    /// [`LibavError::Decode`] when a picture is malformed, [`LibavError::Damaged`] when
    /// FFmpeg only reports so once it outputs the picture, [`LibavError::LimitExceeded`] when
    /// it is past the limits, and [`LibavError::Unavailable`] when it uses something FFmpeg
    /// does not implement or is in a format this crate does not return.
    pub fn receive_frame(&mut self) -> Result<Option<Frame>, LibavError> {
        self.receive(1, |plane, row, bit_depth| {
            if bit_depth == 8 {
                plane.extend(row.iter().map(|&sample| u16::from(sample)));
            } else {
                let samples = row.as_chunks::<2>().0;
                plane.extend(samples.iter().map(|&sample| u16::from_le_bytes(sample)));
            }
        })
    }

    /// Like [`receive_frame`](Self::receive_frame), with the samples as bytes: one for each
    /// at 8 bits, and two, the low one first, above that. FFmpeg stores them so, and this
    /// copies them without converting.
    ///
    /// # Errors
    ///
    /// As [`receive_frame`](Self::receive_frame).
    pub fn receive_bytes(&mut self) -> Result<Option<Frame<u8>>, LibavError> {
        self.receive(2, |plane, row, _| plane.extend_from_slice(row))
    }

    /// `append` adds one row of a plane, given as FFmpeg stores it, in at most `wide` items
    /// for each sample.
    fn receive<S>(
        &mut self,
        wide: usize,
        append: impl Fn(&mut Vec<S>, &[u8], u8),
    ) -> Result<Option<Frame<S>>, LibavError> {
        // SAFETY: `context` is open and `frame` is live. FFmpeg clears `frame` first.
        let received = unsafe { (self.api.avcodec_receive_frame)(self.context, self.frame) };
        if received == sys::AGAIN || received == sys::EOF {
            return Ok(None);
        }
        self.check(received, "the picture was refused")?;
        let frame = self.copy_frame(wide, append);
        // SAFETY: `frame` is live, and nothing keeps a pointer into its planes.
        unsafe { (self.api.av_frame_unref)(self.frame) };
        frame.map(Some)
    }

    /// Drops every pending frame and reference picture, as before a seek. The next packet
    /// has to start a new sequence.
    pub fn reset(&mut self) {
        // FFmpeg has taken over the refused size, and can use it later without asking again.
        // Where a new decoder cannot be opened, this one goes on refusing.
        if self.refused.is_some() {
            let new = Self::open(self.codec, &self.extradata, self.limits);
            if let Ok(mut new) = new
                && new.output_in_decoding_order(self.in_decoding_order).is_ok()
            {
                *self = new;
            }
            return;
        }
        // SAFETY: `context` is open.
        unsafe { (self.api.avcodec_flush_buffers)(self.context) }
        // FFmpeg took this value when the decoder was opened.
        let _ = self.allow_unknown_pictures(false);
    }

    /// Copies the received picture out of FFmpeg's buffers.
    fn copy_frame<S>(
        &self,
        wide: usize,
        append: impl Fn(&mut Vec<S>, &[u8], u8),
    ) -> Result<Frame<S>, LibavError> {
        // SAFETY: `frame` holds a picture `avcodec_receive_frame` just filled in, and this
        // borrow ends before anything writes to it again.
        let frame = unsafe { &*self.frame };
        // SAFETY: as above, and both are plain integers at the places that the headers of the
        // loaded version, which was checked, give them.
        let (flags, errors, colour) = unsafe {
            let field = |offset| self.frame.byte_add(offset).cast::<c_int>().read();
            let layout = self.api.layout;
            let colour = self.frame.byte_add(layout.frame_colour);
            (
                field(layout.frame_flags),
                field(layout.frame_errors),
                colour.cast::<FrameColour>().read(),
            )
        };
        if flags & sys::FRAME_CORRUPT != 0 || errors != 0 {
            return Err(LibavError::Damaged {
                codec: self.codec,
                pts: (frame.pts != sys::NO_PTS).then_some(frame.pts),
            });
        }
        let (Ok(width @ 1..), Ok(height @ 1..)) =
            (u32::try_from(frame.width), u32::try_from(frame.height))
        else {
            return Err(self.failed("the decoded picture has no size"));
        };
        let layout = layout_of(self.api, self.codec, frame.format)?;
        check_size(self.limits, width, height, Some(layout)).map_err(|r| self.too_large(r))?;

        let sample_bytes = if layout.bit_depth > 8 { 2 } else { 1 };
        let items = if layout.bit_depth > 8 { wide } else { 1 };
        let mut planes = [const { Vec::new() }; 4];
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
                .try_reserve_exact(columns * rows * items)
                .map_err(|_| self.failed("out of memory"))?;
            for row in 0..rows {
                // SAFETY: FFmpeg describes a plane of a planar format by a pointer to its
                // first row and the distance between rows. `layout` is that format's, so
                // the plane has at least `rows` rows of `row_bytes` bytes, unchanged while
                // `self` is borrowed. All are initialised. For its own decoders FFmpeg fills
                // the buffers of its picture pool when it makes them, so that holds even
                // where one wrote nothing. libdav1d outputs a picture only once it has
                // written every sample of it.
                let row = unsafe { std::slice::from_raw_parts(data.add(row * stride), row_bytes) };
                append(plane, row, layout.bit_depth);
            }
        }

        let [luma, cb, cr, alpha] = planes;
        // Of the frame, because the context already describes the last packet. FFmpeg numbers
        // these as ITU-T H.273 does.
        let code_point = |value| u16::try_from(value).unwrap_or(2);
        Ok(Frame {
            width,
            height,
            bit_depth: layout.bit_depth,
            chroma: layout.chroma,
            colour: Cicp {
                color_primaries: code_point(colour.color_primaries),
                transfer_characteristics: code_point(colour.color_trc),
                matrix_coefficients: code_point(colour.colorspace),
                full_range: layout.full_range || colour.color_range == sys::RANGE_FULL,
            },
            pts: (frame.pts != sys::NO_PTS).then_some(frame.pts),
            planes: [luma, cb, cr],
            alpha: layout.alpha.then_some(alpha),
        })
    }

    /// FFmpeg derives the delay from the level only at `strict` compliance, which is 1. Its H.264
    /// decoder uses the setting for nothing else.
    fn set_compliance(&mut self, in_decoding_order: bool) -> Result<(), LibavError> {
        self.set_option(c"strict", i64::from(!in_decoding_order))
    }

    fn set_option(&mut self, name: &CStr, value: i64) -> Result<(), LibavError> {
        let object = self.context.cast::<c_void>();
        // SAFETY: a codec context starts with its `AVClass`, which is what makes it an
        // object with options, and `name` is NUL-terminated.
        let set = unsafe { (self.api.av_opt_set_int)(object, name.as_ptr(), value, 0) };
        self.check(set, "an option was refused")
    }

    fn set_flags(&mut self, name: &CStr, value: &CStr) -> Result<(), LibavError> {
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

    fn check(&mut self, code: c_int, context: &str) -> Result<(), LibavError> {
        // SAFETY: the guard is live, and only `choose_format` also uses it, inside a call to
        // FFmpeg, none of which is running.
        let refusal = unsafe { (*self.guard).refusal.take() };
        if let Some(refusal) = refusal {
            self.refused = Some(refusal.clone());
            return Err(refusal);
        }
        if code >= 0 {
            return Ok(());
        }
        let message = format!("{context}: {}", self.api.error_text(code));
        Err(match code {
            sys::PATCH_WELCOME | sys::NO_SYS => LibavError::Unavailable {
                codec: self.codec,
                reason: message,
            },
            sys::OUT_OF_RANGE if self.codec == Codec::Av1 => {
                self.too_large("the picture is too large".to_string())
            }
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
        // All three accept a pointer to null, which is what a failed allocation left. The
        // guard came out of a box, and nothing refers to it once the context is gone.
        unsafe {
            (self.api.avcodec_free_context)(&mut self.context);
            (self.api.av_packet_free)(&mut self.packet);
            (self.api.av_frame_free)(&mut self.frame);
            drop(Box::from_raw(self.guard));
        }
    }
}

/// What [`choose_format`] needs to know, and what it found.
struct Guard {
    api: &'static Api,
    codec: Codec,
    limits: DecodeLimits,
    /// Why it last refused a stream.
    refusal: Option<LibavError>,
}

/// FFmpeg's decoders, libdav1d apart, call this whenever a stream states a new size or
/// format, before they allocate a picture. It takes the software format and refuses what
/// the limits do not admit.
unsafe extern "C" fn choose_format(context: *mut AVCodecContext, formats: *const c_int) -> c_int {
    // SAFETY: `open` put a guard there that outlives the context. FFmpeg calls this on the
    // thread that called it, inside a function of `Decoder`, which has no reference to the
    // guard at that time.
    let guard = unsafe { &mut *(*context).opaque.cast::<Guard>() };
    let mut format = sys::NO_FORMAT;
    let mut next = formats;
    // SAFETY: FFmpeg ends the list with `NO_FORMAT`, and this stops there. The software
    // format is the last before it.
    unsafe {
        while *next != sys::NO_FORMAT {
            format = *next;
            next = next.add(1);
        }
    }
    // SAFETY: `context` is live.
    let params = unsafe { stream_params(guard.api, context) };
    match check_stream(guard.api, guard.codec, guard.limits, &params, format) {
        Ok(()) => format,
        Err(refusal) => {
            guard.refusal = Some(refusal);
            sys::NO_FORMAT
        }
    }
}

/// Holds the size a stream states, coded and cropped, to the limits.
fn check_stream(
    api: &Api,
    codec: Codec,
    limits: DecodeLimits,
    params: &StreamParams,
    format: c_int,
) -> Result<(), LibavError> {
    let (Ok(coded_width @ 1..), Ok(coded_height @ 1..)) = (
        u32::try_from(params.coded_width),
        u32::try_from(params.coded_height),
    ) else {
        return Err(LibavError::Decode {
            codec,
            message: "the stream states an invalid picture size".to_string(),
        });
    };
    let layout = layout_of(api, codec, format)?;
    let output = |cropped, coded| u32::try_from(cropped).unwrap_or(coded);
    check_size(
        limits,
        output(params.width, coded_width),
        output(params.height, coded_height),
        Some(layout),
    )
    .and_then(|()| check_size(coded_limits(limits), coded_width, coded_height, None))
    .map_err(|reason| LibavError::LimitExceeded { codec, reason })
}

/// # Safety
///
/// `context` is live.
unsafe fn stream_params(api: &Api, context: *const AVCodecContext) -> StreamParams {
    // SAFETY: `stream_params` is where the headers of the loaded version, which was checked,
    // place these fields. All of them are plain integers.
    unsafe {
        context
            .byte_add(api.layout.stream_params)
            .cast::<StreamParams>()
            .read()
    }
}

fn layout_of(api: &Api, codec: Codec, format: c_int) -> Result<Layout, LibavError> {
    let name = api.pixel_format_name(format).unwrap_or("unknown");
    Layout::from_name(name)
        // Alpha of the other codecs is not tested.
        .filter(|layout| !layout.alpha || codec == Codec::ProRes)
        .ok_or_else(|| LibavError::Unavailable {
            codec,
            reason: format!("pictures in the {name} format are not supported"),
        })
}
