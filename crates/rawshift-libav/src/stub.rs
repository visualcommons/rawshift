//! The entry points on a target where FFmpeg is not loaded.

use std::convert::Infallible;

use crate::{Codec, DecodeLimits, Frame, LibavError, LibavVersion};

fn unavailable(codec: Codec) -> LibavError {
    LibavError::Unavailable {
        codec,
        reason: "FFmpeg is loaded on 64-bit linux-gnu only (see docs/SUPPORT.md)".to_string(),
    }
}

/// The FFmpeg that would decode `codec`.
///
/// # Errors
///
/// Always [`LibavError::Unavailable`] on this target.
pub fn probe(codec: Codec) -> Result<LibavVersion, LibavError> {
    Err(unavailable(codec))
}

/// A decoder for one coded stream. It cannot be created on this target.
#[derive(Debug)]
pub struct Decoder(Infallible);

impl Decoder {
    /// Opens a decoder.
    ///
    /// # Errors
    ///
    /// Always [`LibavError::Unavailable`] on this target.
    pub fn open(codec: Codec, _: &[u8], _: DecodeLimits) -> Result<Self, LibavError> {
        Err(unavailable(codec))
    }

    /// Submits one coded picture.
    ///
    /// # Errors
    ///
    /// Never called on this target.
    pub fn send_packet(&mut self, _: &[u8], _: Option<i64>) -> Result<(), LibavError> {
        match self.0 {}
    }

    /// Whether packets may name pictures that this decoder never had.
    ///
    /// # Errors
    ///
    /// Never called on this target.
    pub fn allow_unknown_pictures(&mut self, _: bool) -> Result<(), LibavError> {
        match self.0 {}
    }

    /// Whether an H.264 stream shows its pictures in the order they are stored in.
    ///
    /// # Errors
    ///
    /// Never called on this target.
    pub fn output_in_decoding_order(&mut self, _: bool) -> Result<(), LibavError> {
        match self.0 {}
    }

    /// Signals the end of the stream.
    ///
    /// # Errors
    ///
    /// Never called on this target.
    pub fn flush(&mut self) -> Result<(), LibavError> {
        match self.0 {}
    }

    /// Takes the next picture in output order.
    ///
    /// # Errors
    ///
    /// Never called on this target.
    pub fn receive_frame(&mut self) -> Result<Option<Frame>, LibavError> {
        match self.0 {}
    }

    /// Takes the next picture in output order, as bytes.
    ///
    /// # Errors
    ///
    /// Never called on this target.
    pub fn receive_bytes(&mut self) -> Result<Option<Frame<u8>>, LibavError> {
        match self.0 {}
    }

    /// Drops all pending pictures and references.
    pub fn reset(&mut self) {
        match self.0 {}
    }
}
