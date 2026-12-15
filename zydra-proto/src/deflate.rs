// SPDX-License-Identifier: AGPL-3.0-only
//! One raw deflate stream per connection, server to client, when both sides
//! accept `Capability::DEFLATE`. Everything the server sends after the
//! `Welcome` frame goes through one [`Compressor`] with a sync flush after
//! each frame, so the client can decode every frame as soon as it arrives.
//! The WebSocket uses the same stream: the `Welcome` goes in a message of its
//! own and each later message is one sync-flushed chunk.

use alloc::vec::Vec;
use core::fmt;

use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

/// Deflate level 6, the zlib default. With the stream's history kept across
/// frames, a typical pane delta compresses to about 18 bytes at this level.
const LEVEL: u32 = 6;
/// Output produced per decompression step.
const STEP: usize = 16 << 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DeflateError {
    /// Bytes that are not a valid deflate stream.
    Corrupt,
    /// The stream ended with a final block; a connection's stream never ends.
    Ended,
}

impl fmt::Display for DeflateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Corrupt => f.write_str("corrupt deflate stream"),
            Self::Ended => f.write_str("deflate stream ended"),
        }
    }
}

impl core::error::Error for DeflateError {}

pub struct Compressor {
    inner: Compress,
}

impl Default for Compressor {
    fn default() -> Self {
        Self::new()
    }
}

impl Compressor {
    pub fn new() -> Self {
        Self { inner: Compress::new(Compression::new(LEVEL), false) }
    }

    /// Compresses `input` (one or more whole frames) onto `out` and flushes,
    /// so the peer can decompress all of it now. The output ends with the
    /// sync flush marker `00 00 ff ff`.
    pub fn compress(&mut self, input: &[u8], out: &mut Vec<u8>) {
        let mut consumed = 0;
        loop {
            if out.capacity() - out.len() < 64 {
                out.reserve(input.len() - consumed + 64);
            }
            let before = self.inner.total_in();
            self.inner
                .compress_vec(&input[consumed..], out, FlushCompress::Sync)
                .expect("deflate compression of a byte slice does not fail");
            consumed += (self.inner.total_in() - before) as usize;
            // The flush is complete once all input is in and the compressor
            // left room in the output.
            if consumed == input.len() && out.len() < out.capacity() {
                return;
            }
        }
    }
}

pub struct Decompressor {
    inner: Decompress,
    scratch: Vec<u8>,
}

impl Default for Decompressor {
    fn default() -> Self {
        Self::new()
    }
}

impl Decompressor {
    pub fn new() -> Self {
        Self { inner: Decompress::new(false), scratch: alloc::vec![0; STEP] }
    }

    /// Decompresses from the front of `input` onto `out`, stopping once it
    /// added `max_out` bytes or has nothing more to give. Returns whether it
    /// stopped at `max_out`: then more output may be pending inside the
    /// decompressor even when `input` is used up. Call it again (with the
    /// rest of the input, possibly empty) after handling `out`, until it
    /// returns `false`. A small compressed input can expand a thousandfold,
    /// and this keeps memory bounded. `max_out` must be above 0.
    pub fn decompress(&mut self, input: &mut &[u8], out: &mut Vec<u8>, max_out: usize) -> Result<bool, DeflateError> {
        assert!(max_out > 0, "decompress needs room for output");
        let mut produced = 0;
        while produced < max_out {
            let room = STEP.min(max_out - produced);
            let (before_in, before_out) = (self.inner.total_in(), self.inner.total_out());
            let status = self
                .inner
                .decompress(input, &mut self.scratch[..room], FlushDecompress::Sync)
                .map_err(|_| DeflateError::Corrupt)?;
            let used = (self.inner.total_in() - before_in) as usize;
            let written = (self.inner.total_out() - before_out) as usize;
            *input = &input[used..];
            out.extend_from_slice(&self.scratch[..written]);
            produced += written;
            if status == Status::StreamEnd {
                return Err(DeflateError::Ended);
            }
            if used == 0 && written == 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
