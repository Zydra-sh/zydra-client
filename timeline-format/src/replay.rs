// SPDX-License-Identifier: AGPL-3.0-only
//! Rebuilding the desktop at an instant.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Range;

use crate::cells;
use crate::chunk::{ChunkIter, FileHeader, RawChunk, flags, kind};
use crate::index::{MAX_LIVE_STREAMS, SeekPlan, SegmentIndex};
use crate::model::{Grid, Layout, StreamInfo, StreamKind, decode_layout_ops};
use crate::Error;

/// The most cells all terminal grids of one desktop state may hold together
/// (27 full-screen terminals on a 500 x 150 cell desktop, a 4K Kitty
/// window). Each grid is also bounded by [`crate::model::MAX_GRID_CELLS`]
/// and each cell's text by [`crate::model::MAX_CELL_TEXT`], so a desktop
/// holds at most about 150 MB of cells; the keeper replays one to delete a
/// range.
pub const MAX_DESKTOP_CELLS: usize = 1 << 21;

/// A recorded video frame, by position in the segment file. The player
/// passes these payload bytes to a WebCodecs `VideoDecoder` in order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameRef {
    pub time: u64,
    pub key: bool,
    pub payload: Range<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StreamContent {
    Layout,
    /// `None` until the first key arrives (or after an undecodable chunk).
    Cells(Option<Grid>),
    /// The frames since the last key frame; empty means nothing to show.
    Video(Vec<FrameRef>),
    /// A stream kind this reader does not know.
    Unknown,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamState {
    pub info: StreamInfo,
    pub content: StreamContent,
}

/// The desktop as recorded at one instant.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DesktopState {
    pub layout: Layout,
    pub streams: BTreeMap<u32, StreamState>,
}

impl DesktopState {
    fn start(&mut self, id: u32, info: StreamInfo) -> Result<(), Error> {
        if self.streams.len() >= MAX_LIVE_STREAMS && !self.streams.contains_key(&id) {
            return Err(Error::Malformed("more live streams than MAX_LIVE_STREAMS"));
        }
        let content = match info.kind {
            StreamKind::Layout => StreamContent::Layout,
            StreamKind::Cells => StreamContent::Cells(None),
            StreamKind::Video(_) => StreamContent::Video(Vec::new()),
            StreamKind::Unknown { .. } => StreamContent::Unknown,
        };
        self.streams.insert(id, StreamState { info, content });
        Ok(())
    }

    /// Cells held by every grid except stream `id`'s.
    fn cells_besides(&self, id: u32) -> usize {
        self.streams
            .iter()
            .filter(|(other, _)| **other != id)
            .map(|(_, stream)| match &stream.content {
                StreamContent::Cells(Some(grid)) => grid.cells.len(),
                _ => 0,
            })
            .sum()
    }

    /// Applies one chunk in file order. A chunk this reader cannot interpret
    /// (unknown flag bits, or an unknown must-understand kind) leaves its
    /// stream empty until the stream's next key.
    pub fn apply(&mut self, chunk: &RawChunk<'_>) -> Result<(), Error> {
        let header = chunk.header;
        let unknown_flags = header.flags & !flags::KNOWN != 0;
        // Unknown flag bits may change what the payload means: never decode it.
        if unknown_flags && header.kind == kind::STREAM_START {
            return self.start(header.stream, StreamInfo::opaque());
        }
        let chunk_kind = if unknown_flags { u16::MAX } else { header.kind };
        match chunk_kind {
            kind::STREAM_START => self.start(header.stream, StreamInfo::decode(&chunk.payload()?)?)?,
            kind::STREAM_END => {
                self.streams.remove(&header.stream);
            }
            kind::LAYOUT_KEY => self.layout = Layout::decode(&chunk.payload()?)?,
            kind::LAYOUT_DELTA => {
                for op in decode_layout_ops(&chunk.payload()?)? {
                    self.layout.apply(&op);
                }
            }
            kind::CELLS_KEY => {
                // Counted from the key's header before the rest is inflated
                // or a cell decoded, and the grid it replaces is dropped
                // first: never more cells than the limit at once.
                let count = cells::key_cells(&chunk.payload_prefix(cells::KEY_HEADER_MAX)?)?;
                if count + self.cells_besides(header.stream) > MAX_DESKTOP_CELLS {
                    return Err(Error::Malformed("terminal grids exceed MAX_DESKTOP_CELLS"));
                }
                if let Some(StreamContent::Cells(slot)) = self.content(header.stream) {
                    *slot = None;
                }
                let grid = cells::decode_key(&chunk.payload()?)?;
                if let Some(StreamContent::Cells(slot)) = self.content(header.stream) {
                    *slot = Some(grid);
                }
            }
            kind::CELLS_DELTA => {
                let payload = chunk.payload()?;
                if let Some(StreamContent::Cells(slot)) = self.content(header.stream) {
                    if let Some(grid) = slot {
                        if cells::apply_delta(grid, &payload).is_err() {
                            *slot = None;
                        }
                    }
                }
            }
            kind::VIDEO_FRAME => {
                if let Some(StreamContent::Video(frames)) = self.content(header.stream) {
                    let key = header.is_key();
                    if key {
                        frames.clear();
                    }
                    if key || !frames.is_empty() {
                        frames.push(FrameRef { time: header.time, key, payload: chunk.payload_range() });
                    }
                }
            }
            kind::SEGMENT_START | kind::FOOTER | kind::MARKER => {}
            _ if unknown_flags || header.flags & flags::MUST_UNDERSTAND != 0 => {
                // The stream cannot be decoded past this chunk until its next key.
                match self.content(header.stream) {
                    Some(StreamContent::Cells(slot)) => *slot = None,
                    Some(StreamContent::Video(frames)) => frames.clear(),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn content(&mut self, id: u32) -> Option<&mut StreamContent> {
        self.streams.get_mut(&id).map(|stream| &mut stream.content)
    }

    /// Plays every chunk of a whole segment up to and including `time`.
    pub fn replay_linear(bytes: &[u8], time: u64) -> Result<Self, Error> {
        FileHeader::parse(bytes)?;
        let mut state = Self::default();
        for chunk in ChunkIter::new(bytes, crate::chunk::FILE_HEADER_LEN, 0) {
            if chunk.header.kind == kind::FOOTER || chunk.header.time > time {
                break;
            }
            state.apply(&chunk)?;
        }
        Ok(state)
    }
}

/// Random access to segment bytes: a whole file in memory, or the ranges a
/// player fetched with HTTP range requests.
pub trait ByteSource {
    /// The bytes of `range`, if available.
    fn get(&self, range: Range<u64>) -> Option<&[u8]>;
}

impl ByteSource for [u8] {
    fn get(&self, range: Range<u64>) -> Option<&[u8]> {
        let start = usize::try_from(range.start).ok()?;
        let end = usize::try_from(range.end).ok()?;
        self.get(start..end)
    }
}

impl ByteSource for Vec<u8> {
    fn get(&self, range: Range<u64>) -> Option<&[u8]> {
        ByteSource::get(self.as_slice(), range)
    }
}

/// Fetched byte ranges of one segment file.
#[derive(Clone, Debug, Default)]
pub struct FetchedRanges {
    parts: Vec<(u64, Vec<u8>)>,
}

impl FetchedRanges {
    pub fn insert(&mut self, start: u64, bytes: Vec<u8>) {
        let at = self.parts.partition_point(|(existing, _)| *existing < start);
        self.parts.insert(at, (start, bytes));
    }
}

impl ByteSource for FetchedRanges {
    fn get(&self, range: Range<u64>) -> Option<&[u8]> {
        let at = self.parts.partition_point(|(start, _)| *start <= range.start).checked_sub(1)?;
        let (start, bytes) = &self.parts[at];
        let from = usize::try_from(range.start - start).ok()?;
        let to = usize::try_from(range.end.checked_sub(*start)?).ok()?;
        bytes.as_slice().get(from..to)
    }
}

/// Rebuilds the desktop at `plan.time` from the plan's ranges only.
///
/// Chunks before the sync point count only for the stream whose range they
/// were fetched for; from the sync point on, every chunk up to `plan.time` counts.
pub fn seek<B: ByteSource + ?Sized>(index: &SegmentIndex, plan: &SeekPlan, bytes: &B) -> Result<DesktopState, Error> {
    let mut state = DesktopState::default();
    for stream in &plan.sync.streams {
        let entry = index.stream(stream.id).ok_or(Error::Malformed("sync point names an unknown stream"))?;
        state.start(stream.id, entry.info.clone())?;
    }
    for range in &plan.ranges {
        let slice = bytes.get(range.clone()).ok_or(Error::Truncated)?;
        let mut chunks = ChunkIter::new(slice, 0, range.start);
        for chunk in chunks.by_ref() {
            if chunk.offset < plan.sync.offset {
                let wanted = plan.sync.streams.iter().any(|stream| {
                    stream.id == chunk.header.stream && stream.range().contains(&chunk.offset)
                });
                if wanted {
                    state.apply(&chunk)?;
                }
            } else if chunk.header.time > plan.time {
                return Ok(state);
            } else {
                state.apply(&chunk)?;
            }
        }
        if chunks.valid_end() != range.end {
            return Err(Error::Malformed("fetched range is not chunk aligned"));
        }
    }
    Ok(state)
}

/// Convenience for a whole segment in memory: plan and seek in one call.
pub fn state_at(index: &SegmentIndex, bytes: &[u8], time: u64) -> Result<Option<DesktopState>, Error> {
    match index.seek_plan(time) {
        Some(plan) => seek(index, &plan, bytes).map(Some),
        None => Ok(None),
    }
}
