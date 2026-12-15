// SPDX-License-Identifier: AGPL-3.0-only
//! File header, chunk framing and the sealed-segment trailer.

use alloc::borrow::Cow;
use alloc::vec::Vec;

use crate::wire::Crc32c;
use crate::Error;

/// First 8 bytes of every timeline file. The PNG-style high byte and CR LF
/// catch 7-bit and newline-translating transports.
pub const MAGIC: [u8; 8] = *b"\x89ZTL\r\n\x1a\n";
pub const FORMAT_MAJOR: u16 = 1;
/// 1.1: window chrome and the scene around the windows (layout).
/// 1.2: Cosmoja's floating places and chrome (trailing records).
pub const FORMAT_MINOR: u16 = 2;
pub const FILE_HEADER_LEN: usize = 16;
pub const CHUNK_HEADER_LEN: usize = 28;
/// Upper bound on one stored payload; larger lengths are treated as corruption.
pub const MAX_PAYLOAD: u32 = 64 << 20;
const SYNC: u32 = u32::from_le_bytes(*b"ZTLc");
pub const TRAILER_MAGIC: [u8; 8] = *b"ZTL-END\n";
pub const TRAILER_LEN: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FileKind {
    Segment = 1,
    Tree = 2,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileHeader {
    pub kind: FileKind,
    pub major: u16,
    pub minor: u16,
}

impl FileHeader {
    pub fn new(kind: FileKind) -> Self {
        Self { kind, major: FORMAT_MAJOR, minor: FORMAT_MINOR }
    }

    pub fn encode(&self) -> [u8; FILE_HEADER_LEN] {
        let mut out = [0u8; FILE_HEADER_LEN];
        out[..8].copy_from_slice(&MAGIC);
        out[8..10].copy_from_slice(&self.major.to_le_bytes());
        out[10..12].copy_from_slice(&self.minor.to_le_bytes());
        out[12] = self.kind as u8;
        out
    }

    /// Rejects foreign files and newer major versions. Newer minors are readable.
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() < FILE_HEADER_LEN {
            return Err(Error::Truncated);
        }
        if bytes[..8] != MAGIC {
            return Err(Error::Malformed("not a Zydra timeline file"));
        }
        let major = u16::from_le_bytes([bytes[8], bytes[9]]);
        let minor = u16::from_le_bytes([bytes[10], bytes[11]]);
        if major != FORMAT_MAJOR {
            return Err(Error::UnsupportedVersion { major, minor });
        }
        let kind = match bytes[12] {
            1 => FileKind::Segment,
            2 => FileKind::Tree,
            _ => return Err(Error::Malformed("unknown file kind")),
        };
        Ok(Self { kind, major, minor })
    }
}

/// Chunk kinds. Readers skip kinds they do not know unless the chunk carries
/// [`flags::MUST_UNDERSTAND`].
pub mod kind {
    pub const SEGMENT_START: u16 = 0x0001;
    pub const FOOTER: u16 = 0x0002;
    pub const MARKER: u16 = 0x0003;
    pub const STREAM_START: u16 = 0x0010;
    pub const STREAM_END: u16 = 0x0011;
    pub const LAYOUT_KEY: u16 = 0x0020;
    pub const LAYOUT_DELTA: u16 = 0x0021;
    pub const CELLS_KEY: u16 = 0x0030;
    pub const CELLS_DELTA: u16 = 0x0031;
    pub const VIDEO_FRAME: u16 = 0x0040;
    pub const BRANCH_CREATED: u16 = 0x0100;
    pub const SEGMENT_OPENED: u16 = 0x0101;
    pub const SEGMENT_SEALED: u16 = 0x0102;
    pub const SEGMENT_REMOVED: u16 = 0x0103;
    pub const RANGE_DELETED: u16 = 0x0104;
    pub const BRANCH_PRUNED: u16 = 0x0105;
    pub const BRANCH_LIVE: u16 = 0x0106;
}

pub mod flags {
    /// The chunk is a random-access point for its stream.
    pub const KEY: u8 = 1;
    /// The stored payload is raw DEFLATE (RFC 1951).
    pub const DEFLATE: u8 = 2;
    /// A reader that does not know this kind cannot decode the chunk's stream past it.
    pub const MUST_UNDERSTAND: u8 = 4;
    pub const KNOWN: u8 = KEY | DEFLATE | MUST_UNDERSTAND;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChunkHeader {
    pub kind: u16,
    pub flags: u8,
    pub stream: u32,
    /// Microseconds since the UNIX epoch, non-decreasing in file order.
    pub time: u64,
    /// Stored payload length.
    pub len: u32,
}

impl ChunkHeader {
    pub fn is_key(&self) -> bool {
        self.flags & flags::KEY != 0
    }
}

/// A chunk as stored, borrowed from the file bytes.
#[derive(Clone, Copy, Debug)]
pub struct RawChunk<'a> {
    /// Absolute file offset of the chunk header.
    pub offset: u64,
    pub header: ChunkHeader,
    pub stored: &'a [u8],
}

impl<'a> RawChunk<'a> {
    pub fn end(&self) -> u64 {
        self.offset + (CHUNK_HEADER_LEN as u64) + u64::from(self.header.len)
    }

    /// Absolute file range of the stored payload (what a video decoder is fed).
    pub fn payload_range(&self) -> core::ops::Range<u64> {
        let start = self.offset + CHUNK_HEADER_LEN as u64;
        start..start + u64::from(self.header.len)
    }

    /// The decoded payload. Fails for flag bits this version does not know.
    pub fn payload(&self) -> Result<Cow<'a, [u8]>, Error> {
        self.payload_within(MAX_PAYLOAD as usize)
    }

    /// As [`RawChunk::payload`], refusing a payload longer than `limit`;
    /// a DEFLATE payload is refused before it inflates past it.
    pub fn payload_within(&self, limit: usize) -> Result<Cow<'a, [u8]>, Error> {
        if self.header.flags & !flags::KNOWN != 0 {
            return Err(Error::Unsupported("unknown chunk flag bits"));
        }
        if self.header.flags & flags::DEFLATE == 0 {
            if self.stored.len() > limit {
                return Err(Error::Malformed("chunk payload past its limit"));
            }
            return Ok(Cow::Borrowed(self.stored));
        }
        miniz_oxide::inflate::decompress_to_vec_with_limit(self.stored, limit.min(MAX_PAYLOAD as usize))
            .map(Cow::Owned)
            .map_err(|_| Error::Malformed("bad DEFLATE payload, or one past its limit"))
    }

    /// The payload's first `len` bytes (all of it when shorter), inflating
    /// no more than that: a reader looks at a header before it decodes the rest.
    pub fn payload_prefix(&self, len: usize) -> Result<Cow<'a, [u8]>, Error> {
        if self.header.flags & !flags::KNOWN != 0 {
            return Err(Error::Unsupported("unknown chunk flag bits"));
        }
        if self.header.flags & flags::DEFLATE == 0 {
            return Ok(Cow::Borrowed(&self.stored[..len.min(self.stored.len())]));
        }
        match miniz_oxide::inflate::decompress_to_vec_with_limit(self.stored, len) {
            Ok(payload) => Ok(Cow::Owned(payload)),
            Err(error) if error.status == miniz_oxide::inflate::TINFLStatus::HasMoreOutput => Ok(Cow::Owned(error.output)),
            Err(_) => Err(Error::Malformed("bad DEFLATE payload")),
        }
    }

    /// The exact stored bytes of this chunk, header included.
    pub fn encode_raw(&self, out: &mut Vec<u8>) {
        encode_stored(out, self.header, self.stored);
    }
}

fn encode_stored(out: &mut Vec<u8>, header: ChunkHeader, stored: &[u8]) {
    let start = out.len();
    out.extend_from_slice(&SYNC.to_le_bytes());
    out.extend_from_slice(&header.len.to_le_bytes());
    out.extend_from_slice(&header.time.to_le_bytes());
    out.extend_from_slice(&header.stream.to_le_bytes());
    out.extend_from_slice(&header.kind.to_le_bytes());
    out.push(header.flags);
    out.push(0);
    let crc = Crc32c::new().update(&out[start..]).update(stored).finish();
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(stored);
}

/// Payloads at least this long are DEFLATE-compressed when that saves an eighth.
const COMPRESS_THRESHOLD: usize = 256;

/// Encodes one chunk. `compressible` payloads may be stored DEFLATE-compressed;
/// video frames are already compressed and must pass `false`.
pub fn encode_chunk(
    out: &mut Vec<u8>,
    kind: u16,
    chunk_flags: u8,
    stream: u32,
    time: u64,
    payload: &[u8],
    compressible: bool,
) -> ChunkHeader {
    let mut header = ChunkHeader { kind, flags: chunk_flags & !flags::DEFLATE, stream, time, len: 0 };
    if compressible && payload.len() >= COMPRESS_THRESHOLD {
        // Level 1: the guest encoder runs under a tight CPU budget.
        let packed = miniz_oxide::deflate::compress_to_vec(payload, 1);
        if packed.len() + payload.len() / 8 <= payload.len() {
            header.flags |= flags::DEFLATE;
            header.len = packed.len() as u32;
            encode_stored(out, header, &packed);
            return header;
        }
    }
    header.len = u32::try_from(payload.len()).expect("payload exceeds u32");
    assert!(header.len <= MAX_PAYLOAD, "payload exceeds MAX_PAYLOAD");
    encode_stored(out, header, payload);
    header
}

/// Parses a chunk header on its own: its CRC covers the payload too, so
/// nothing here is checked but the sync word and the length.
pub fn parse_header(bytes: &[u8; CHUNK_HEADER_LEN]) -> Result<ChunkHeader, Error> {
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    if word(0) != SYNC {
        return Err(Error::Malformed("chunk sync word missing"));
    }
    let len = word(4);
    if len > MAX_PAYLOAD {
        return Err(Error::Malformed("chunk length exceeds MAX_PAYLOAD"));
    }
    Ok(ChunkHeader {
        len,
        time: u64::from_le_bytes(bytes[8..16].try_into().unwrap()),
        stream: word(16),
        kind: u16::from_le_bytes([bytes[20], bytes[21]]),
        flags: bytes[22],
    })
}

/// Parses the chunk at `bytes[pos..]`, where `bytes[0]` is at file offset `base`.
/// `Ok(None)`: the bytes end inside the chunk (a torn append), or `pos` is
/// past them.
pub fn parse_chunk(bytes: &[u8], pos: usize, base: u64) -> Result<Option<RawChunk<'_>>, Error> {
    let Some(rest) = bytes.get(pos..) else {
        return Ok(None);
    };
    let Some(head) = rest.first_chunk::<CHUNK_HEADER_LEN>() else {
        return Ok(None);
    };
    let header = parse_header(head)?;
    let len = header.len;
    let word = |at: usize| u32::from_le_bytes(rest[at..at + 4].try_into().unwrap());
    let total = CHUNK_HEADER_LEN + len as usize;
    if rest.len() < total {
        return Ok(None);
    }
    // The chunk's end offset must fit in a u64, so `end()` cannot overflow.
    let offset = base.checked_add(pos as u64).filter(|offset| offset.checked_add(total as u64).is_some());
    let offset = offset.ok_or(Error::Malformed("chunk offset overflows"))?;
    let stored = &rest[CHUNK_HEADER_LEN..total];
    let crc = Crc32c::new().update(&rest[..24]).update(stored).finish();
    if crc != word(24) {
        return Err(Error::Malformed("chunk CRC mismatch"));
    }
    Ok(Some(RawChunk { offset, header, stored }))
}

/// Walks the chunks of a contiguous byte range. Stops at the first torn or
/// corrupt chunk; `valid_end` is then the offset where a writer must truncate.
pub struct ChunkIter<'a> {
    bytes: &'a [u8],
    base: u64,
    pos: usize,
    stopped: Option<Stop>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    /// Clean end of the byte range.
    End,
    /// The range ends inside a chunk.
    Torn,
    /// Bytes at `valid_end` are not a chunk (corruption, or a trailer).
    Corrupt,
}

impl<'a> ChunkIter<'a> {
    pub fn new(bytes: &'a [u8], start: usize, base: u64) -> Self {
        Self { bytes, base, pos: start, stopped: None }
    }

    pub fn valid_end(&self) -> u64 {
        self.base + self.pos as u64
    }

    pub fn stop(&self) -> Option<Stop> {
        self.stopped
    }
}

impl<'a> Iterator for ChunkIter<'a> {
    type Item = RawChunk<'a>;

    fn next(&mut self) -> Option<RawChunk<'a>> {
        if self.stopped.is_some() {
            return None;
        }
        if self.pos >= self.bytes.len() {
            self.stopped = Some(Stop::End);
            return None;
        }
        match parse_chunk(self.bytes, self.pos, self.base) {
            Ok(Some(chunk)) => {
                self.pos += CHUNK_HEADER_LEN + chunk.header.len as usize;
                Some(chunk)
            }
            Ok(None) => {
                self.stopped = Some(Stop::Torn);
                None
            }
            Err(_) => {
                self.stopped = Some(Stop::Corrupt);
                None
            }
        }
    }
}

pub fn encode_trailer(footer_offset: u64) -> [u8; TRAILER_LEN] {
    let mut out = [0u8; TRAILER_LEN];
    out[..8].copy_from_slice(&footer_offset.to_le_bytes());
    out[8..].copy_from_slice(&TRAILER_MAGIC);
    out
}

/// The footer chunk offset named by the last 16 bytes of a sealed segment
/// (fetchable with `Range: bytes=-16`).
pub fn parse_trailer(tail: &[u8]) -> Option<u64> {
    let tail = tail.get(tail.len().checked_sub(TRAILER_LEN)?..)?;
    (tail[8..] == TRAILER_MAGIC).then(|| u64::from_le_bytes(tail[..8].try_into().unwrap()))
}
