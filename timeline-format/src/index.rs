// SPDX-License-Identifier: AGPL-3.0-only
//! The segment index: stream table, sync points and the marker table.
//!
//! Writers build it while appending and store it in the footer when sealing.
//! Readers of an unsealed segment rebuild the identical index by scanning,
//! because both run [`IndexBuilder`] over the same chunks.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::ops::Range;

use crate::chunk::{
    ChunkIter, FILE_HEADER_LEN, FileHeader, FileKind, RawChunk, flags, kind, parse_chunk, parse_trailer,
};
use crate::model::{GitAction, Marker, MarkerKind, StreamInfo, StreamKind};
use crate::wire::{Cursor, put_bytes, put_record, put_u64};
use crate::Error;

/// Identity of a segment file, stored in its SegmentStart chunk.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SegmentMeta {
    pub branch: u64,
    pub seq: u32,
    /// Rewrite generation: 0 when recorded, +1 for each range deletion.
    pub generation: u32,
}

impl SegmentMeta {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_u64(&mut out, self.branch);
        put_u64(&mut out, self.seq.into());
        put_u64(&mut out, self.generation.into());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut cursor = Cursor::new(bytes);
        Ok(Self { branch: cursor.u64()?, seq: cursor.u32()?, generation: cursor.u32()? })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StreamEntry {
    pub id: u32,
    pub info: StreamInfo,
    pub start_time: u64,
    pub end_time: Option<u64>,
}

/// A stream that is live at a sync point, and where to read it from: its last
/// key chunk, up to the end of its last chunk before the sync point. `key` is
/// `None` for a stream with no key yet, and for the layout stream, whose key
/// is the sync point itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyncStream {
    pub id: u32,
    pub key: Option<u64>,
    pub tail_end: u64,
}

impl SyncStream {
    /// File range to read for this stream; empty when there is nothing to read.
    pub fn range(&self) -> Range<u64> {
        match self.key {
            Some(key) => key..self.tail_end,
            None => 0..0,
        }
    }
}

/// A layout key chunk: decoding from here, plus each listed stream's range,
/// rebuilds the full desktop.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncPoint {
    pub time: u64,
    pub offset: u64,
    pub streams: Vec<SyncStream>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MarkerEntry {
    pub offset: u64,
    pub marker: Marker,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SegmentIndex {
    pub meta: SegmentMeta,
    pub start_time: u64,
    pub end_time: u64,
    /// End of the last data chunk (the footer offset in a sealed segment).
    pub data_end: u64,
    pub streams: Vec<StreamEntry>,
    pub syncs: Vec<SyncPoint>,
    pub markers: Vec<MarkerEntry>,
}

/// Limits on one segment index. A recorded segment (at most 10 minutes or
/// 32 MiB by default) stays far below them. Past them the index is malformed:
/// a scan stops there and a footer is refused, instead of a crafted file
/// exhausting the reader's memory.
pub const MAX_STREAMS: usize = 1 << 16;
/// Streams live at the same time.
pub const MAX_LIVE_STREAMS: usize = 1 << 12;
pub const MAX_SYNCS: usize = 1 << 20;
/// Stream entries summed over all sync points.
pub const MAX_SYNC_STREAMS: usize = 1 << 20;
pub const MAX_MARKERS: usize = 1 << 21;
/// The heap one segment index may take, counted by [`SegmentIndex::heap_bytes`]:
/// every entry at its in-memory size plus the text and bytes it owns. The
/// keeper indexes each account's live segment from guest chunks, and a
/// DEFLATE marker inflates about a thousandfold, so the counts above alone
/// would let one segment hold gigabytes. A writer seals before half of it
/// ([`IndexBuilder::heap_bytes`]); an ordinary 10-minute segment takes a
/// few hundred KiB.
pub const MAX_INDEX_BYTES: usize = 8 << 20;

fn marker_bytes(marker: &Marker) -> usize {
    let owned = match &marker.kind {
        MarkerKind::CommandStart { command } | MarkerKind::CommandEnd { command, .. } => command.len(),
        MarkerKind::Notification { app, summary, body } => app.len() + summary.len() + body.len(),
        MarkerKind::Git { repo, action, reference, commit, summary } => {
            let action = if let GitAction::Other(name) = action { name.len() } else { 0 };
            repo.len() + action + reference.len() + commit.len() + summary.len()
        }
        MarkerKind::Pin { label } => label.len(),
        MarkerKind::SnapshotTick { snapshot } => snapshot.len(),
        MarkerKind::Fork { .. } | MarkerKind::Gap { .. } => 0,
        MarkerKind::Unknown { body, .. } => body.len(),
    };
    size_of::<MarkerEntry>() + owned
}

/// A stream entry, with the builder's map from its id to the entry.
fn stream_bytes(info: &StreamInfo) -> usize {
    let owned = match &info.kind {
        StreamKind::Video(config) => config.codec.len() + config.description.len(),
        StreamKind::Unknown { body, .. } => body.len(),
        StreamKind::Layout | StreamKind::Cells => 0,
    };
    size_of::<StreamEntry>() + 2 * size_of::<(u32, usize)>() + owned
}

fn sync_bytes(streams: usize) -> usize {
    size_of::<SyncPoint>() + streams * size_of::<SyncStream>()
}

#[derive(Clone, Copy, Debug, Default)]
struct LiveStream {
    key: Option<u64>,
    tail_end: u64,
}

/// Incremental index construction, fed every chunk in file order.
#[derive(Clone, Debug, Default)]
pub struct IndexBuilder {
    index: SegmentIndex,
    live: BTreeMap<u32, LiveStream>,
    /// Each stream id's last entry in `index.streams`.
    entries: BTreeMap<u32, usize>,
    sync_streams: usize,
    /// [`SegmentIndex::heap_bytes`] of `index`.
    heap: usize,
    started: bool,
}

impl IndexBuilder {
    /// Indexes one chunk, or refuses it and changes nothing.
    pub fn push(&mut self, chunk: &RawChunk<'_>) -> Result<(), Error> {
        let header = chunk.header;
        if !self.started {
            if header.kind != kind::SEGMENT_START {
                return Err(Error::Malformed("segment does not begin with SegmentStart"));
            }
            self.index.meta = SegmentMeta::decode(&chunk.payload()?)?;
            self.index.start_time = header.time;
            self.started = true;
        }
        if header.kind == kind::FOOTER {
            return Err(Error::Malformed("footer chunk inside the data area"));
        }
        if header.time < self.index.end_time {
            return Err(Error::Malformed("chunk time goes backwards"));
        }
        if header.kind == kind::LAYOUT_KEY
            && (self.index.syncs.len() >= MAX_SYNCS || self.sync_streams + self.live.len() > MAX_SYNC_STREAMS)
        {
            return Err(Error::Malformed("more sync points than MAX_SYNCS or MAX_SYNC_STREAMS"));
        }
        if header.kind == kind::LAYOUT_KEY && self.heap + sync_bytes(self.live.len()) > MAX_INDEX_BYTES {
            return Err(Error::Malformed("segment index past MAX_INDEX_BYTES"));
        }
        // What a payload may inflate to: more could never fit the index.
        let room = MAX_INDEX_BYTES - self.heap;
        // A payload with unknown flag bits is opaque: its stream is indexed
        // as an unknown kind and a marker is not indexed at all.
        let opaque = header.flags & !flags::KNOWN != 0;
        match header.kind {
            kind::STREAM_START => {
                let info = if opaque { StreamInfo::opaque() } else { StreamInfo::decode(&chunk.payload_within(room)?)? };
                if self.live.contains_key(&header.stream) {
                    return Err(Error::Malformed("stream started twice"));
                }
                if self.live.len() >= MAX_LIVE_STREAMS || self.index.streams.len() >= MAX_STREAMS {
                    return Err(Error::Malformed("more streams than MAX_LIVE_STREAMS or MAX_STREAMS"));
                }
                let cost = stream_bytes(&info);
                if cost > room {
                    return Err(Error::Malformed("segment index past MAX_INDEX_BYTES"));
                }
                self.heap += cost;
                self.live.insert(header.stream, LiveStream::default());
                self.entries.insert(header.stream, self.index.streams.len());
                self.index.streams.push(StreamEntry {
                    id: header.stream,
                    info,
                    start_time: header.time,
                    end_time: None,
                });
            }
            kind::STREAM_END => {
                self.live.remove(&header.stream);
                if let Some(&entry) = self.entries.get(&header.stream) {
                    self.index.streams[entry].end_time = Some(header.time);
                }
            }
            kind::MARKER if !opaque => {
                if self.index.markers.len() >= MAX_MARKERS {
                    return Err(Error::Malformed("more markers than MAX_MARKERS"));
                }
                let marker = Marker::decode_body(header.time, &chunk.payload_within(room)?)?;
                let cost = marker_bytes(&marker);
                if cost > room {
                    return Err(Error::Malformed("segment index past MAX_INDEX_BYTES"));
                }
                self.heap += cost;
                self.index.markers.push(MarkerEntry { offset: chunk.offset, marker });
            }
            _ => {}
        }
        // Only now is the chunk accepted: a chunk refused above must not
        // move the end of a recovered index past the last valid chunk.
        self.index.end_time = header.time;
        self.index.data_end = chunk.end();
        if header.kind == kind::LAYOUT_KEY {
            let streams: Vec<SyncStream> = self
                .live
                .iter()
                .map(|(id, live)| SyncStream {
                    id: *id,
                    key: live.key.filter(|_| *id != header.stream),
                    tail_end: live.tail_end,
                })
                .collect();
            self.sync_streams += streams.len();
            self.heap += sync_bytes(streams.len());
            self.index.syncs.push(SyncPoint { time: header.time, offset: chunk.offset, streams });
        }
        if header.kind != kind::STREAM_START && header.kind != kind::STREAM_END {
            if let Some(live) = self.live.get_mut(&header.stream) {
                if header.is_key() {
                    live.key = Some(chunk.offset);
                }
                live.tail_end = chunk.end();
            }
        }
        Ok(())
    }

    pub fn index(&self) -> &SegmentIndex {
        &self.index
    }

    /// [`SegmentIndex::heap_bytes`] of the index so far, without walking it.
    pub fn heap_bytes(&self) -> usize {
        self.heap
    }

    pub fn finish(self) -> SegmentIndex {
        self.index
    }

    pub(crate) fn extend_end(&mut self, time: u64) {
        self.index.end_time = self.index.end_time.max(time);
    }
}

impl SegmentIndex {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_bytes(&mut out, &self.meta.encode());
        put_u64(&mut out, self.start_time);
        put_u64(&mut out, self.end_time);
        put_u64(&mut out, self.data_end);
        put_u64(&mut out, self.streams.len() as u64);
        for entry in &self.streams {
            put_record(&mut out, |out| {
                put_u64(out, entry.id.into());
                put_bytes(out, &entry.info.encode());
                put_u64(out, entry.start_time);
                put_u64(out, entry.end_time.map_or(0, |time| time.saturating_add(1)));
            });
        }
        put_u64(&mut out, self.syncs.len() as u64);
        for sync in &self.syncs {
            put_record(&mut out, |out| {
                put_u64(out, sync.time);
                put_u64(out, sync.offset);
                put_u64(out, sync.streams.len() as u64);
                for stream in &sync.streams {
                    put_u64(out, stream.id.into());
                    put_u64(out, stream.key.map_or(0, |key| key + 1));
                    put_u64(out, stream.tail_end);
                }
            });
        }
        put_u64(&mut out, self.markers.len() as u64);
        for entry in &self.markers {
            put_record(&mut out, |out| {
                put_u64(out, entry.offset);
                put_u64(out, entry.marker.time);
                put_bytes(out, &entry.marker.encode_body());
            });
        }
        out
    }

    /// Decodes a footer index. Counts past the limits above, an index past
    /// [`MAX_INDEX_BYTES`] and offsets that do not fit the data area are
    /// refused, so a player never plans a fetch outside the file.
    pub fn decode(bytes: &[u8]) -> Result<Self, Error> {
        let mut cursor = Cursor::new(bytes);
        let meta = SegmentMeta::decode(cursor.bytes()?)?;
        let start_time = cursor.u64()?;
        let end_time = cursor.u64()?;
        let data_end = cursor.u64()?;
        let mut heap = 0;
        let listed = count(&mut cursor, MAX_STREAMS)?;
        let mut streams = entries(listed, heap)?;
        for _ in 0..listed {
            let mut body = cursor.record()?;
            let id = body.u32()?;
            let info = StreamInfo::decode(body.bytes()?)?;
            let start_time = body.u64()?;
            let end_time = body.u64()?.checked_sub(1);
            spend(&mut heap, stream_bytes(&info))?;
            streams.push(StreamEntry { id, info, start_time, end_time });
        }
        let listed = count(&mut cursor, MAX_SYNCS)?;
        let mut syncs = entries(listed, heap)?;
        let mut sync_streams = 0;
        for _ in 0..listed {
            let mut body = cursor.record()?;
            let time = body.u64()?;
            let offset = body.u64()?;
            let listed = count(&mut body, MAX_LIVE_STREAMS)?;
            sync_streams += listed;
            if sync_streams > MAX_SYNC_STREAMS {
                return Err(Error::Malformed("more sync streams than MAX_SYNC_STREAMS"));
            }
            spend(&mut heap, sync_bytes(listed))?;
            let mut list = Vec::with_capacity(listed);
            for _ in 0..listed {
                list.push(SyncStream { id: body.u32()?, key: body.u64()?.checked_sub(1), tail_end: body.u64()? });
            }
            syncs.push(SyncPoint { time, offset, streams: list });
        }
        let listed = count(&mut cursor, MAX_MARKERS)?;
        let mut markers = entries(listed, heap)?;
        for _ in 0..listed {
            let mut body = cursor.record()?;
            let offset = body.u64()?;
            let time = body.u64()?;
            let marker = Marker::decode_body(time, body.bytes()?)?;
            spend(&mut heap, marker_bytes(&marker))?;
            markers.push(MarkerEntry { offset, marker });
        }
        let index = Self { meta, start_time, end_time, data_end, streams, syncs, markers };
        index.check()?;
        Ok(index)
    }

    /// What every index built by [`IndexBuilder`] satisfies: sync points in
    /// file order inside the data area, each stream range ending before its
    /// sync point, markers inside the data area.
    fn check(&self) -> Result<(), Error> {
        let malformed = Err(Error::Malformed("footer index does not fit its data area"));
        if self.data_end < FILE_HEADER_LEN as u64 || self.start_time > self.end_time {
            return malformed;
        }
        let mut previous: Option<&SyncPoint> = None;
        for sync in &self.syncs {
            let ordered = previous.is_none_or(|previous| previous.time <= sync.time && previous.offset < sync.offset);
            let inside = sync.offset >= FILE_HEADER_LEN as u64 && sync.offset < self.data_end;
            let ranges = sync
                .streams
                .iter()
                .all(|stream| stream.tail_end <= sync.offset && stream.key.is_none_or(|key| key < stream.tail_end));
            if !(ordered && inside && ranges) {
                return malformed;
            }
            previous = Some(sync);
        }
        if self.markers.iter().any(|entry| entry.offset >= self.data_end) {
            return malformed;
        }
        Ok(())
    }

    /// The stream table entry for a stream id that is live at `offset`.
    pub fn stream(&self, id: u32) -> Option<&StreamEntry> {
        self.streams.iter().find(|entry| entry.id == id)
    }

    /// The heap the index takes as [`MAX_INDEX_BYTES`] counts it.
    pub fn heap_bytes(&self) -> usize {
        self.streams.iter().map(|entry| stream_bytes(&entry.info)).sum::<usize>()
            + self.syncs.iter().map(|sync| sync_bytes(sync.streams.len())).sum::<usize>()
            + self.markers.iter().map(|entry| marker_bytes(&entry.marker)).sum::<usize>()
    }

    /// Byte ranges to fetch to show the desktop at `time`.
    pub fn seek_plan(&self, time: u64) -> Option<SeekPlan> {
        let position = self.syncs.partition_point(|sync| sync.time <= time);
        let sync = &self.syncs[position.checked_sub(1)?];
        let main_end = self.syncs.get(position).map_or(self.data_end, |next| next.offset);
        let mut ranges: Vec<Range<u64>> = sync.streams.iter().map(SyncStream::range).collect();
        ranges.push(sync.offset..main_end);
        Some(SeekPlan { time, sync: sync.clone(), ranges: merge_ranges(ranges) })
    }
}

/// An empty list for `count` entries of `T`, refused when they alone would
/// take the index past [`MAX_INDEX_BYTES`].
fn entries<T>(count: usize, heap: usize) -> Result<Vec<T>, Error> {
    if count.saturating_mul(size_of::<T>()) > MAX_INDEX_BYTES - heap {
        return Err(Error::Malformed("footer index past MAX_INDEX_BYTES"));
    }
    Ok(Vec::with_capacity(count))
}

fn spend(heap: &mut usize, cost: usize) -> Result<(), Error> {
    if cost > MAX_INDEX_BYTES - *heap {
        return Err(Error::Malformed("footer index past MAX_INDEX_BYTES"));
    }
    *heap += cost;
    Ok(())
}

/// A list length, refused past `limit`.
fn count(cursor: &mut Cursor<'_>, limit: usize) -> Result<usize, Error> {
    let count = cursor.u64()?;
    if count > limit as u64 {
        return Err(Error::Malformed("footer list longer than its limit"));
    }
    Ok(count as usize)
}

/// Sorted, coalesced ranges.
pub fn merge_ranges(mut ranges: Vec<Range<u64>>) -> Vec<Range<u64>> {
    ranges.retain(|range| range.start < range.end);
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<u64>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// What to fetch and how to filter it to rebuild the desktop at `time`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SeekPlan {
    pub time: u64,
    pub sync: SyncPoint,
    /// Chunk-aligned, sorted, disjoint file ranges.
    pub ranges: Vec<Range<u64>>,
}

/// The result of opening a segment's bytes.
#[derive(Clone, Debug)]
pub struct OpenedSegment {
    pub index: SegmentIndex,
    /// True when the footer and trailer are present.
    pub sealed: bool,
    /// Where an unsealed segment's valid data ends. Bytes past it are a torn
    /// append and are truncated by the writer during recovery.
    pub valid_end: u64,
    /// Index state to continue appending (unsealed segments only).
    pub builder: Option<IndexBuilder>,
}

/// Reads the footer of a sealed segment, or scans an unsealed one.
pub fn open_segment(bytes: &[u8]) -> Result<OpenedSegment, Error> {
    let header = FileHeader::parse(bytes)?;
    if header.kind != FileKind::Segment {
        return Err(Error::Malformed("not a segment file"));
    }
    if let Some(footer_offset) = parse_trailer(bytes) {
        // The footer must sit right after the data it indexes.
        if let Some(index) = read_footer(bytes, footer_offset).ok().filter(|index| index.data_end == footer_offset) {
            return Ok(OpenedSegment { index, sealed: true, valid_end: bytes.len() as u64, builder: None });
        }
    }
    let mut builder = IndexBuilder::default();
    let mut chunks = ChunkIter::new(bytes, FILE_HEADER_LEN, 0);
    let mut valid_end = FILE_HEADER_LEN as u64;
    for chunk in chunks.by_ref() {
        if chunk.header.kind == kind::FOOTER || builder.push(&chunk).is_err() {
            // A footer without a valid trailer is a torn seal; drop it.
            break;
        }
        valid_end = chunk.end();
    }
    if !builder.started {
        return Err(Error::Malformed("segment has no SegmentStart chunk"));
    }
    Ok(OpenedSegment { index: builder.index.clone(), sealed: false, valid_end, builder: Some(builder) })
}

/// Parses the footer chunk at `offset` (from the trailer or the tree log).
pub fn read_footer(bytes: &[u8], offset: u64) -> Result<SegmentIndex, Error> {
    let start = usize::try_from(offset).map_err(|_| Error::Truncated)?;
    if start > bytes.len() {
        return Err(Error::Truncated);
    }
    parse_footer_chunk(bytes, start, offset - start as u64)
}

/// Parses a footer chunk fetched on its own: `bytes[pos..]` sits at file offset `base + pos`.
pub fn parse_footer_chunk(bytes: &[u8], pos: usize, base: u64) -> Result<SegmentIndex, Error> {
    let chunk = parse_chunk(bytes, pos, base)?.ok_or(Error::Truncated)?;
    if chunk.header.kind != kind::FOOTER {
        return Err(Error::Malformed("trailer does not point at a footer"));
    }
    if chunk.header.flags & !flags::KNOWN != 0 {
        return Err(Error::Unsupported("unknown footer flags"));
    }
    // The encoded index is smaller than its heap but for a few varint bytes
    // an entry; twice the budget never refuses one a builder accepted.
    SegmentIndex::decode(&chunk.payload_within(2 * MAX_INDEX_BYTES)?)
}
