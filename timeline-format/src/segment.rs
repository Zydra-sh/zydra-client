// SPDX-License-Identifier: AGPL-3.0-only
//! Appending segments: the raw [`SegmentBuilder`] and the typed [`SegmentWriter`]
//! a recorder uses.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

use crate::cells;
use crate::chunk::{FileHeader, FileKind, RawChunk, encode_chunk, encode_trailer, flags, kind, parse_chunk};
use crate::index::{IndexBuilder, SegmentIndex, SegmentMeta};
use crate::model::{Grid, Layout, LayoutOp, MAX_GRID_CELLS, Marker, PaneId, StreamInfo, StreamKind, encode_layout_ops};
use crate::Error;

/// Where encoded bytes go: a file on the host, a vsock message buffer, a `Vec`.
pub trait Sink {
    fn append(&mut self, bytes: &[u8]) -> Result<(), Error>;
}

impl Sink for Vec<u8> {
    fn append(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.extend_from_slice(bytes);
        Ok(())
    }
}

/// What the tree log records about a sealed segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SealInfo {
    pub start_time: u64,
    pub end_time: u64,
    pub size: u64,
    pub footer_offset: u64,
    pub footer_len: u64,
}

/// Raw chunk appends with index maintenance. Times are clamped to be
/// non-decreasing, so a wall clock step backwards cannot break seeking.
pub struct SegmentBuilder<S: Sink> {
    sink: S,
    offset: u64,
    last_time: u64,
    builder: IndexBuilder,
    scratch: Vec<u8>,
}

impl<S: Sink> SegmentBuilder<S> {
    /// Writes the file header and the SegmentStart chunk.
    pub fn create(mut sink: S, meta: SegmentMeta, time: u64) -> Result<Self, Error> {
        let header = FileHeader::new(FileKind::Segment).encode();
        sink.append(&header)?;
        let mut builder = Self {
            sink,
            offset: header.len() as u64,
            last_time: time,
            builder: IndexBuilder::default(),
            scratch: Vec::new(),
        };
        builder.push(kind::SEGMENT_START, 0, 0, time, &meta.encode(), false)?;
        Ok(builder)
    }

    /// Continues a recovered segment whose valid data ends at `offset`.
    pub fn resume(sink: S, offset: u64, builder: IndexBuilder) -> Self {
        let last_time = builder.index().end_time;
        Self { sink, offset, last_time, builder, scratch: Vec::new() }
    }

    pub fn index(&self) -> &SegmentIndex {
        self.builder.index()
    }

    pub fn size(&self) -> u64 {
        self.offset
    }

    /// The index's heap as [`crate::index::MAX_INDEX_BYTES`] counts it.
    pub fn index_bytes(&self) -> usize {
        self.builder.heap_bytes()
    }

    pub fn last_time(&self) -> u64 {
        self.last_time
    }

    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    /// Appends one chunk; returns its offset.
    pub fn push(
        &mut self,
        chunk_kind: u16,
        chunk_flags: u8,
        stream: u32,
        time: u64,
        payload: &[u8],
        compressible: bool,
    ) -> Result<u64, Error> {
        let time = time.max(self.last_time);
        self.scratch.clear();
        encode_chunk(&mut self.scratch, chunk_kind, chunk_flags, stream, time, payload, compressible);
        self.append_scratch()
    }

    /// Copies a chunk verbatim (same bytes, same CRC), or relabelled to `stream`.
    pub fn push_raw(&mut self, chunk: &RawChunk<'_>, stream: Option<u32>) -> Result<u64, Error> {
        let mut header = chunk.header;
        header.time = header.time.max(self.last_time);
        if let Some(stream) = stream {
            header.stream = stream;
        }
        self.scratch.clear();
        RawChunk { header, ..*chunk }.encode_raw(&mut self.scratch);
        self.append_scratch()
    }

    fn append_scratch(&mut self) -> Result<u64, Error> {
        let offset = self.offset;
        let chunk = parse_chunk(&self.scratch, 0, offset)?.expect("encoded chunk is complete");
        self.builder.push(&chunk)?;
        self.sink.append(&self.scratch)?;
        self.offset += self.scratch.len() as u64;
        self.last_time = chunk.header.time;
        Ok(offset)
    }

    /// Writes the footer and trailer. `end_time` extends the covered span past
    /// the last chunk (a static screen until the pause key, say).
    pub fn seal(mut self, end_time: u64) -> Result<(S, SealInfo), Error> {
        self.builder.extend_end(end_time);
        let index = self.builder.finish();
        let footer_offset = self.offset;
        self.scratch.clear();
        encode_chunk(&mut self.scratch, kind::FOOTER, 0, 0, index.end_time, &index.encode(), true);
        let footer_len = self.scratch.len() as u64;
        self.scratch.extend_from_slice(&encode_trailer(footer_offset));
        self.sink.append(&self.scratch)?;
        self.offset += self.scratch.len() as u64;
        Ok((
            self.sink,
            SealInfo {
                start_time: index.start_time,
                end_time: index.end_time,
                size: self.offset,
                footer_offset,
                footer_len,
            },
        ))
    }
}

/// Writer tuning. Defaults follow the timeline spec.
#[derive(Clone, Copy, Debug)]
pub struct WriterConfig {
    /// A layout key (sync point) is written at most this often, and only after changes.
    pub sync_interval_us: u64,
    /// Cell streams write a key, and video streams are asked for one, after this long.
    pub key_interval_us: u64,
}

impl Default for WriterConfig {
    fn default() -> Self {
        Self { sync_interval_us: 5_000_000, key_interval_us: 10_000_000 }
    }
}

enum WriterStream {
    Cells { pane: Option<PaneId>, prev: Option<Grid>, last_key: u64, delta_bytes: usize, key_bytes: usize },
    Video { pane: Option<PaneId>, last_key: Option<u64> },
    Other { pane: Option<PaneId> },
}

impl WriterStream {
    fn pane(&self) -> Option<PaneId> {
        match self {
            WriterStream::Cells { pane, .. } | WriterStream::Video { pane, .. } | WriterStream::Other { pane } => *pane,
        }
    }
}

/// Typed recording API over one segment. Every segment is self-contained: it
/// starts with a layout key, and each stream starts with a key.
pub struct SegmentWriter<S: Sink> {
    raw: SegmentBuilder<S>,
    config: WriterConfig,
    layout: Layout,
    layout_stream: u32,
    last_sync: u64,
    dirty: bool,
    next_stream: u32,
    streams: BTreeMap<u32, WriterStream>,
}

pub const LAYOUT_STREAM: u32 = 1;

impl<S: Sink> SegmentWriter<S> {
    pub fn create(sink: S, meta: SegmentMeta, time: u64, layout: Layout, config: WriterConfig) -> Result<Self, Error> {
        let mut raw = SegmentBuilder::create(sink, meta, time)?;
        let info = StreamInfo { pane: None, kind: StreamKind::Layout };
        raw.push(kind::STREAM_START, flags::MUST_UNDERSTAND, LAYOUT_STREAM, time, &info.encode(), false)?;
        raw.push(kind::LAYOUT_KEY, flags::KEY | flags::MUST_UNDERSTAND, LAYOUT_STREAM, time, &layout.encode(), true)?;
        Ok(Self {
            raw,
            config,
            layout,
            layout_stream: LAYOUT_STREAM,
            last_sync: time,
            dirty: false,
            next_stream: LAYOUT_STREAM + 1,
            streams: BTreeMap::new(),
        })
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn index(&self) -> &SegmentIndex {
        self.raw.index()
    }

    pub fn index_bytes(&self) -> usize {
        self.raw.index_bytes()
    }

    pub fn size(&self) -> u64 {
        self.raw.size()
    }

    pub fn sink_mut(&mut self) -> &mut S {
        self.raw.sink_mut()
    }

    /// Changes how often a sync point is written from here on.
    pub fn set_sync_interval(&mut self, sync_interval_us: u64) {
        self.config.sync_interval_us = sync_interval_us;
    }

    /// Writes a sync point first when one is due.
    fn before_write(&mut self, time: u64) -> Result<(), Error> {
        if self.dirty && time >= self.last_sync.saturating_add(self.config.sync_interval_us) {
            self.raw.push(
                kind::LAYOUT_KEY,
                flags::KEY | flags::MUST_UNDERSTAND,
                self.layout_stream,
                time,
                &self.layout.encode(),
                true,
            )?;
            self.last_sync = time;
            self.dirty = false;
        }
        self.dirty = true;
        Ok(())
    }

    pub fn layout_ops(&mut self, time: u64, ops: &[LayoutOp]) -> Result<(), Error> {
        if ops.is_empty() {
            return Ok(());
        }
        self.before_write(time)?;
        ops.iter().for_each(|op| self.layout.apply(op));
        self.raw.push(kind::LAYOUT_DELTA, flags::MUST_UNDERSTAND, self.layout_stream, time, &encode_layout_ops(ops), true)?;
        Ok(())
    }

    /// Starts a stream. A pane has at most one live stream: starting another
    /// for the same pane ends the previous one.
    pub fn start_stream(&mut self, time: u64, info: StreamInfo) -> Result<u32, Error> {
        if info.kind == StreamKind::Layout {
            return Err(Error::State("the writer owns the layout stream"));
        }
        if let Some(pane) = info.pane {
            let previous: Vec<u32> =
                self.streams.iter().filter(|(_, stream)| stream.pane() == Some(pane)).map(|(id, _)| *id).collect();
            for id in previous {
                self.end_stream(time, id)?;
            }
        }
        self.before_write(time)?;
        let id = self.next_stream;
        self.next_stream += 1;
        self.raw.push(kind::STREAM_START, flags::MUST_UNDERSTAND, id, time, &info.encode(), false)?;
        let stream = match info.kind {
            StreamKind::Cells => {
                WriterStream::Cells { pane: info.pane, prev: None, last_key: 0, delta_bytes: 0, key_bytes: 0 }
            }
            StreamKind::Video(_) => WriterStream::Video { pane: info.pane, last_key: None },
            _ => WriterStream::Other { pane: info.pane },
        };
        self.streams.insert(id, stream);
        Ok(id)
    }

    pub fn end_stream(&mut self, time: u64, id: u32) -> Result<(), Error> {
        if self.streams.remove(&id).is_none() {
            return Err(Error::State("ending a stream that is not live"));
        }
        self.before_write(time)?;
        self.raw.push(kind::STREAM_END, 0, id, time, &[], false)?;
        Ok(())
    }

    /// Records a terminal screen. Unchanged grids write nothing; a key is
    /// written first, on resize, after the key interval, or when accumulated
    /// diffs outgrow a key.
    pub fn cells(&mut self, time: u64, id: u32, grid: &Grid) -> Result<(), Error> {
        let size = usize::from(grid.cols) * usize::from(grid.rows);
        if grid.cells.len() != size || size > MAX_GRID_CELLS {
            return Err(Error::State("grid cells do not match its size or exceed MAX_GRID_CELLS"));
        }
        let key_interval = self.config.key_interval_us;
        let Some(WriterStream::Cells { prev, last_key, delta_bytes, key_bytes, .. }) = self.streams.get_mut(&id) else {
            return Err(Error::State("not a live cell stream"));
        };
        let delta = match prev {
            Some(prev) if (prev.cols, prev.rows) == (grid.cols, grid.rows) => {
                let delta = cells::encode_delta(prev, grid);
                if delta.is_empty() {
                    return Ok(());
                }
                Some(delta).filter(|delta| time < *last_key + key_interval && *delta_bytes + delta.len() <= *key_bytes)
            }
            _ => None,
        };
        let (chunk_kind, chunk_flags, payload) = match delta {
            Some(delta) => {
                *delta_bytes += delta.len();
                (kind::CELLS_DELTA, flags::MUST_UNDERSTAND, delta)
            }
            None => {
                let key = cells::encode_key(grid);
                *last_key = time;
                *key_bytes = key.len();
                *delta_bytes = 0;
                (kind::CELLS_KEY, flags::KEY | flags::MUST_UNDERSTAND, key)
            }
        };
        match prev {
            Some(prev) => prev.clone_from(grid),
            None => *prev = Some(grid.clone()),
        }
        self.before_write(time)?;
        self.raw.push(chunk_kind, chunk_flags, id, time, &payload, true)?;
        Ok(())
    }

    /// True when the next frame of video stream `id` should be a key frame.
    pub fn wants_video_key(&self, id: u32, time: u64) -> bool {
        match self.streams.get(&id) {
            Some(WriterStream::Video { last_key, .. }) => {
                last_key.is_none_or(|key| time >= key.saturating_add(self.config.key_interval_us))
            }
            _ => false,
        }
    }

    /// Records one encoded frame (one WebCodecs `EncodedVideoChunk`). Only
    /// changed frames are recorded; a stream's first frame must be a key.
    pub fn video_frame(&mut self, time: u64, id: u32, key: bool, data: &[u8]) -> Result<(), Error> {
        let Some(WriterStream::Video { last_key, .. }) = self.streams.get_mut(&id) else {
            return Err(Error::State("not a live video stream"));
        };
        if last_key.is_none() && !key {
            return Err(Error::State("a video stream must start with a key frame"));
        }
        if key {
            *last_key = Some(time);
        }
        self.before_write(time)?;
        let chunk_flags = if key { flags::KEY } else { 0 } | flags::MUST_UNDERSTAND;
        self.raw.push(kind::VIDEO_FRAME, chunk_flags, id, time, data, false)?;
        Ok(())
    }

    pub fn marker(&mut self, marker: &Marker) -> Result<(), Error> {
        self.before_write(marker.time)?;
        self.raw.push(kind::MARKER, 0, 0, marker.time, &marker.encode_body(), true)?;
        Ok(())
    }

    pub fn seal(self, end_time: u64) -> Result<(S, SealInfo), Error> {
        self.raw.seal(end_time)
    }
}
