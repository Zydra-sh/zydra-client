// SPDX-License-Identifier: AGPL-3.0-only
//! Range deletion: rewriting one sealed segment without `[start, end)`.
//!
//! Chunks before the range are copied byte for byte. Chunks inside it are
//! dropped. At `end` the rewrite synthesises what later chunks depend on:
//! a Gap marker, the layout key and every cell key, rebuilt from the state at
//! `end`. Video cannot be re-encoded here, so each video stream live at `end`
//! is ended and restarts under a new stream id at its next key frame.
//!
//! [`Rewrite`] takes the chunks one at a time and writes to any [`Sink`], so
//! the store streams a segment from its file to the new one; what it holds
//! is the desktop at the read position, within [`crate::replay`]'s limits.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::vec::Vec;

use crate::cells;
use crate::chunk::{ChunkIter, FILE_HEADER_LEN, RawChunk, flags, kind};
use crate::index::{SegmentIndex, SegmentMeta, open_segment};
use crate::model::{GapReason, Marker, MarkerKind, StreamInfo, StreamKind};
use crate::replay::{DesktopState, StreamContent};
use crate::segment::{SealInfo, SegmentBuilder, Sink};
use crate::Error;

#[derive(Debug)]
pub enum Rewritten {
    /// Nothing outside the range was left; the segment is removed.
    Empty,
    Segment { bytes: Vec<u8>, seal: SealInfo },
}

struct Restart {
    new_id: u32,
    info: StreamInfo,
    started: bool,
}

/// Rewrites a sealed segment without the chunks timed in `[start, end)`.
pub fn delete_range(bytes: &[u8], start: u64, end: u64) -> Result<Rewritten, Error> {
    let opened = open_segment(bytes)?;
    if !opened.sealed {
        return Err(Error::State("seal a segment before rewriting it"));
    }
    let mut rewrite = Rewrite::new(&opened.index, start, end, Vec::new())?;
    for chunk in ChunkIter::new(bytes, FILE_HEADER_LEN, 0) {
        if chunk.header.kind == kind::FOOTER {
            break;
        }
        rewrite.push(&chunk)?;
    }
    Ok(match rewrite.finish()? {
        None => Rewritten::Empty,
        Some((bytes, seal)) => Rewritten::Segment { bytes, seal },
    })
}

/// One range deletion, fed a sealed segment's chunks in file order up to
/// its footer.
pub struct Rewrite<S: Sink> {
    start: u64,
    end: u64,
    /// The segment's end before the rewrite.
    end_time: u64,
    out: SegmentBuilder<S>,
    kept_any: bool,
    state: DesktopState,
    in_output: BTreeMap<u32, StreamInfo>,
    restarts: BTreeMap<u32, Restart>,
    next_id: Option<u32>,
    synthesized: bool,
}

impl<S: Sink> Rewrite<S> {
    /// Starts the rewrite of the segment `index` (its footer) into `sink`.
    pub fn new(index: &SegmentIndex, start: u64, end: u64, sink: S) -> Result<Self, Error> {
        if start >= end {
            return Err(Error::State("empty deletion range"));
        }
        let generation = index.meta.generation.checked_add(1).ok_or(Error::Malformed("segment generation overflows"))?;
        let meta = SegmentMeta { generation, ..index.meta };
        let first_time = if index.start_time < start { index.start_time } else { end };
        Ok(Self {
            start,
            end,
            end_time: index.end_time,
            out: SegmentBuilder::create(sink, meta, first_time)?,
            kept_any: false,
            state: DesktopState::default(),
            in_output: BTreeMap::new(),
            restarts: BTreeMap::new(),
            next_id: index.streams.iter().map(|entry| entry.id).max().unwrap_or(0).checked_add(1),
            synthesized: false,
        })
    }

    /// The next chunk. Video frames are copied or dropped but not replayed:
    /// the synthesised keys need each stream's kind, never its frames.
    pub fn push(&mut self, chunk: &RawChunk<'_>) -> Result<(), Error> {
        let header = chunk.header;
        if header.kind == kind::SEGMENT_START {
            return Ok(());
        }
        if !known(header.kind) && header.flags & flags::MUST_UNDERSTAND != 0 {
            return Err(Error::Unsupported("cannot rewrite a chunk kind this version does not understand"));
        }
        if header.time < self.end && header.kind != kind::VIDEO_FRAME {
            self.state.apply(chunk)?;
        }
        if header.time < self.start {
            track(&mut self.in_output, chunk)?;
            self.out.push_raw(chunk, None)?;
            self.kept_any = true;
            return Ok(());
        }
        if header.time < self.end {
            return Ok(());
        }
        if !self.synthesized {
            self.synthesize()?;
        }
        match self.restarts.get_mut(&header.stream) {
            Some(restart) if header.stream != 0 => {
                if !restart.started {
                    if !header.is_key() {
                        return Ok(());
                    }
                    let info = restart.info.encode();
                    self.out.push(kind::STREAM_START, flags::MUST_UNDERSTAND, restart.new_id, header.time, &info, false)?;
                    restart.started = true;
                }
                self.out.push_raw(chunk, Some(restart.new_id))?;
            }
            _ => {
                self.out.push_raw(chunk, None)?;
            }
        }
        Ok(())
    }

    /// Seals the rewritten segment; `None` when nothing outside the range
    /// was left and the segment goes.
    pub fn finish(mut self) -> Result<Option<(S, SealInfo)>, Error> {
        // The segment still covers time after the range even if no chunk does.
        if !self.synthesized && self.end_time >= self.end {
            self.synthesize()?;
        }
        if !self.kept_any {
            return Ok(None);
        }
        let (start, end) = (self.start, self.end);
        let end_time = if self.end_time < start || self.end_time >= end { self.end_time } else { start };
        self.out.seal(end_time).map(Some)
    }

    fn synthesize(&mut self) -> Result<(), Error> {
        self.synthesized = true;
        self.kept_any = true;
        synthesize(
            &mut self.out,
            &self.state,
            &mut self.in_output,
            &mut self.restarts,
            &mut self.next_id,
            self.start,
            self.end,
        )
    }
}

fn known(chunk_kind: u16) -> bool {
    matches!(
        chunk_kind,
        kind::SEGMENT_START
            | kind::MARKER
            | kind::STREAM_START
            | kind::STREAM_END
            | kind::LAYOUT_KEY
            | kind::LAYOUT_DELTA
            | kind::CELLS_KEY
            | kind::CELLS_DELTA
            | kind::VIDEO_FRAME
    )
}

fn track(in_output: &mut BTreeMap<u32, StreamInfo>, chunk: &RawChunk<'_>) -> Result<(), Error> {
    match chunk.header.kind {
        kind::STREAM_START => {
            in_output.insert(chunk.header.stream, StreamInfo::decode(&chunk.payload()?)?);
        }
        kind::STREAM_END => {
            in_output.remove(&chunk.header.stream);
        }
        _ => {}
    }
    Ok(())
}

fn synthesize<S: Sink>(
    out: &mut SegmentBuilder<S>,
    state: &DesktopState,
    in_output: &mut BTreeMap<u32, StreamInfo>,
    restarts: &mut BTreeMap<u32, Restart>,
    next_id: &mut Option<u32>,
    start: u64,
    end: u64,
) -> Result<(), Error> {
    let gap = Marker { time: end, pane: None, kind: MarkerKind::Gap { start, reason: GapReason::Deleted } };
    out.push(kind::MARKER, 0, 0, end, &gap.encode_body(), true)?;

    let live: BTreeSet<u32> = state.streams.keys().copied().collect();
    for id in in_output.keys().copied().collect::<Vec<_>>() {
        let restartable = state.streams.get(&id).is_some_and(|stream| !matches!(stream.info.kind, StreamKind::Layout | StreamKind::Cells));
        if !live.contains(&id) || restartable {
            out.push(kind::STREAM_END, 0, id, end, &[], false)?;
            in_output.remove(&id);
        }
    }
    let mut layout_stream = None;
    for (id, stream) in &state.streams {
        match (&stream.info.kind, &stream.content) {
            (StreamKind::Layout, _) => {
                layout_stream = Some(*id);
                if !in_output.contains_key(id) {
                    out.push(kind::STREAM_START, flags::MUST_UNDERSTAND, *id, end, &stream.info.encode(), false)?;
                }
            }
            (StreamKind::Cells, content) => {
                if !in_output.contains_key(id) {
                    out.push(kind::STREAM_START, flags::MUST_UNDERSTAND, *id, end, &stream.info.encode(), false)?;
                }
                if let StreamContent::Cells(Some(grid)) = content {
                    out.push(kind::CELLS_KEY, flags::KEY | flags::MUST_UNDERSTAND, *id, end, &cells::encode_key(grid), true)?;
                }
            }
            _ => {
                let new_id = next_id.ok_or(Error::Malformed("stream ids overflow"))?;
                restarts.insert(*id, Restart { new_id, info: stream.info.clone(), started: false });
                *next_id = new_id.checked_add(1);
            }
        }
    }
    if let Some(id) = layout_stream {
        out.push(kind::LAYOUT_KEY, flags::KEY | flags::MUST_UNDERSTAND, id, end, &state.layout.encode(), true)?;
    }
    Ok(())
}
