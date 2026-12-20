// SPDX-License-Identifier: AGPL-3.0-only
//! Framing: `varint len | u8 family | u8 version | body`. `len` counts the
//! family byte, the version byte and the body. The varint is unsigned
//! LEB128, the same as postcard's.

use alloc::vec::Vec;
use core::fmt;

/// The largest frame `len`, so a frame is at most this plus 4 header bytes.
/// Senders split bigger payloads.
pub const MAX_FRAME: usize = 4 << 20;

/// A varint of `len` up to [`MAX_FRAME`] takes at most this many bytes.
const MAX_VARINT: usize = 4;

/// A buffered frame bigger than this has its buffer released once the
/// caller is done with it, so one large frame does not pin its size for
/// the rest of the connection.
const KEEP_BUFFER: usize = 64 << 10;

/// One frame, borrowed from the reader's buffer or the input.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    pub family: u8,
    pub version: u8,
    pub body: &'a [u8],
}

impl Frame<'_> {
    /// The frame's bytes on the wire before compression, its length varint
    /// included. Flow control counts this.
    pub fn size(&self) -> usize {
        let len = self.body.len() + 2;
        varint_len(len) + len
    }
}

fn varint_len(value: usize) -> usize {
    let bits = usize::BITS - (value | 1).leading_zeros();
    bits.div_ceil(7) as usize
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameError {
    /// The frame announces more than the reader's maximum.
    TooLarge { len: usize, max: usize },
    /// A length varint that does not end, or a length below 2.
    Malformed,
}

impl FrameError {
    /// The `Close` code to send before ending the connection.
    pub fn close_code(&self) -> u16 {
        match self {
            Self::TooLarge { .. } => crate::control::close::FRAME_TOO_LARGE,
            Self::Malformed => crate::control::close::PROTOCOL_ERROR,
        }
    }
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { len, max } => write!(f, "frame of {len} bytes exceeds {max}"),
            Self::Malformed => f.write_str("malformed frame length"),
        }
    }
}

impl core::error::Error for FrameError {}

/// Appends `value` as an unsigned LEB128 varint.
pub fn put_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Appends one frame. Fails when `body` makes the frame longer than
/// [`MAX_FRAME`]; nothing is written then.
pub fn encode_frame(family: u8, version: u8, body: &[u8], out: &mut Vec<u8>) -> Result<(), FrameError> {
    let len = frame_len(body.len())?;
    out.reserve(MAX_VARINT + len);
    put_varint(out, len as u32);
    out.extend_from_slice(&[family, version]);
    out.extend_from_slice(body);
    Ok(())
}

/// The `len` of a frame with a body of `body` bytes.
pub(crate) fn frame_len(body: usize) -> Result<usize, FrameError> {
    let len = body.saturating_add(2);
    if len > MAX_FRAME { Err(FrameError::TooLarge { len, max: MAX_FRAME }) } else { Ok(len) }
}

/// Splits a byte stream into frames, whatever the chunks it arrives in.
///
/// It buffers at most one frame, and only the part of it that arrived in an
/// earlier chunk; a frame that arrives whole is returned without a copy. A
/// length over the maximum fails as soon as its varint shows it, before any
/// of the frame is buffered. After an error the reader keeps failing: the
/// stream cannot be trusted past it.
///
/// ```
/// # use zydra_proto::frame::{FrameReader, encode_frame};
/// let mut stream = Vec::new();
/// encode_frame(9, 1, b"hi", &mut stream).unwrap();
/// let mut reader = FrameReader::new();
/// let mut input = &stream[..];
/// while let Some(frame) = reader.read(&mut input).unwrap() {
///     assert_eq!(frame.body, b"hi");
/// }
/// ```
#[derive(Debug)]
pub struct FrameReader {
    max: usize,
    /// The length varint read so far.
    len: u64,
    len_shift: u32,
    /// Once the varint is complete: the frame's `len`.
    expected: Option<usize>,
    buf: Vec<u8>,
    /// The last frame returned came from `buf`, which the next read clears.
    returned_buffered: bool,
    failed: Option<FrameError>,
}

impl Default for FrameReader {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameReader {
    /// A reader for frames up to [`MAX_FRAME`].
    pub fn new() -> Self {
        Self::with_max(MAX_FRAME)
    }

    /// A reader that refuses frames whose `len` exceeds `max` (capped at
    /// [`MAX_FRAME`]). A server reading an untrusted client uses
    /// [`crate::validate::MAX_CLIENT_FRAME`].
    pub fn with_max(max: usize) -> Self {
        Self {
            max: max.min(MAX_FRAME),
            len: 0,
            len_shift: 0,
            expected: None,
            buf: Vec::new(),
            returned_buffered: false,
            failed: None,
        }
    }

    /// Bytes of an unfinished frame held from earlier input.
    pub fn buffered(&self) -> usize {
        if self.returned_buffered { 0 } else { self.buf.len() }
    }

    /// Takes bytes from the front of `input` until one frame is complete
    /// and returns it, or returns `None` once `input` is used up. Call it
    /// again with the rest of the input until it returns `None`. After a
    /// buffered frame over 64 KiB, the next call releases the buffer.
    pub fn read<'s, 'a: 's>(&'s mut self, input: &mut &'a [u8]) -> Result<Option<Frame<'s>>, FrameError> {
        if let Some(error) = self.failed {
            return Err(error);
        }
        if self.returned_buffered {
            if self.buf.capacity() > KEEP_BUFFER {
                self.buf = Vec::new();
            } else {
                self.buf.clear();
            }
            self.returned_buffered = false;
        }
        let len = match self.expected {
            Some(len) => len,
            None => match self.read_len(input) {
                Ok(Some(len)) => len,
                Ok(None) => return Ok(None),
                Err(error) => {
                    self.failed = Some(error);
                    return Err(error);
                }
            },
        };
        let data: &'a [u8] = *input;
        let frame_bytes: &'s [u8] = if self.buf.is_empty() && data.len() >= len {
            let (frame, rest) = data.split_at(len);
            *input = rest;
            frame
        } else {
            if self.buf.capacity() < len {
                self.buf.reserve_exact(len - self.buf.len());
            }
            let take = (len - self.buf.len()).min(data.len());
            let (part, rest) = data.split_at(take);
            self.buf.extend_from_slice(part);
            *input = rest;
            if self.buf.len() < len {
                return Ok(None);
            }
            self.returned_buffered = true;
            &self.buf
        };
        self.expected = None;
        Ok(Some(Frame { family: frame_bytes[0], version: frame_bytes[1], body: &frame_bytes[2..] }))
    }

    /// Reads the length varint, possibly across calls.
    fn read_len(&mut self, input: &mut &[u8]) -> Result<Option<usize>, FrameError> {
        let mut data: &[u8] = *input;
        while let Some((&byte, rest)) = data.split_first() {
            data = rest;
            *input = rest;
            if self.len_shift >= 7 * MAX_VARINT as u32 + 7 {
                return Err(FrameError::Malformed);
            }
            self.len |= u64::from(byte & 0x7f) << self.len_shift;
            self.len_shift += 7;
            if self.len > self.max as u64 {
                return Err(FrameError::TooLarge { len: usize::try_from(self.len).unwrap_or(usize::MAX), max: self.max });
            }
            if byte & 0x80 == 0 {
                let len = self.len as usize;
                self.len = 0;
                self.len_shift = 0;
                if len < 2 {
                    return Err(FrameError::Malformed);
                }
                self.expected = Some(len);
                return Ok(Some(len));
            }
        }
        Ok(None)
    }
}
