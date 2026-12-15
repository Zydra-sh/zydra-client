// SPDX-License-Identifier: AGPL-3.0-only
//! Exporting part of a recording as a timeline of its own (the site's
//! public demo): the playback path to one branch, trimmed to a time range,
//! with cut-out stretches, written to a new directory a player opens as is.
//!
//! A recording keys its video only at a stream's start, a segment's start
//! and then at most every 10 s of change, so a piece that begins anywhere
//! else carries each video stream's frames since its last key, retimed to
//! the piece's start: the picture is there from the first instant.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::Error;
use crate::cells;
use crate::chunk::{ChunkIter, FILE_HEADER_LEN, RawChunk, flags, kind};
use crate::index::open_segment;
use crate::model::{GapReason, Marker, MarkerKind, StreamKind};
use crate::replay::{DesktopState, StreamContent};
use crate::segment::{SegmentBuilder, Sink};
use crate::store::{Store, StoreConfig};
use crate::tree::{BranchId, Fork, SegmentState, TREE_FILE, Tree, segment_path};

/// What to export from a timeline directory.
#[derive(Clone, Debug)]
pub struct ExportRequest {
    /// The branch whose playback path is exported.
    pub branch: BranchId,
    /// Recording time range `[from, to)`, µs since the epoch.
    pub from: u64,
    pub to: u64,
    /// Stretches left out, `[start, end)`. Playback passes each as a gap
    /// whose marker says the range was deleted.
    pub cuts: Vec<(u64, u64)>,
    /// Names for the exported branches in path order; the rest keep the source's.
    pub names: Vec<String>,
}

/// The exported timeline.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exported {
    /// Source branch id to the exported one, along the path.
    pub branches: BTreeMap<BranchId, BranchId>,
    /// The exported path's last branch.
    pub branch: BranchId,
    pub segments: usize,
    /// Bytes of every file written, the tree log included.
    pub bytes: u64,
}

/// Copies the chunks of one segment timed in `[start, end)` into `out`, which
/// must begin at `start`. What the desktop showed at `start` comes first: the
/// layout and every terminal grid as keys, and each video stream's frames
/// since its last key, all at `start`. With `gap_from`, a Gap marker at
/// `start` says `[gap_from, start)` was deleted. Returns false when nothing
/// was written (the segment shows nothing at `start` and records nothing
/// after it).
pub fn copy_range<S: Sink>(
    bytes: &[u8],
    start: u64,
    end: u64,
    gap_from: Option<u64>,
    out: &mut SegmentBuilder<S>,
) -> Result<bool, Error> {
    if start >= end {
        return Err(Error::State("empty export range"));
    }
    open_segment(bytes)?;
    let mut state = DesktopState::default();
    // Each live video stream's frames since its last key, as stored.
    let mut gops: BTreeMap<u32, Vec<RawChunk<'_>>> = BTreeMap::new();
    // Video streams live at `start` without a key: their chunks wait for one.
    let mut waiting: BTreeSet<u32> = BTreeSet::new();
    let mut entered = false;
    let mut wrote = false;
    for chunk in ChunkIter::new(bytes, FILE_HEADER_LEN, 0) {
        let header = chunk.header;
        if header.kind == kind::FOOTER || header.time >= end {
            break;
        }
        if header.kind == kind::SEGMENT_START {
            continue;
        }
        if header.time < start {
            state.apply(&chunk)?;
            track_gop(&mut gops, &chunk);
            continue;
        }
        if !entered {
            entered = true;
            wrote |= enter(&state, &gops, &mut waiting, start, gap_from, out)?;
        }
        if waiting.contains(&header.stream) && header.kind == kind::VIDEO_FRAME {
            if !header.is_key() {
                continue;
            }
            waiting.remove(&header.stream);
        }
        if header.kind == kind::STREAM_END {
            waiting.remove(&header.stream);
        }
        out.push_raw(&chunk, None)?;
        wrote = true;
    }
    if !entered {
        wrote |= enter(&state, &gops, &mut waiting, start, gap_from, out)?;
    }
    Ok(wrote)
}

fn track_gop<'a>(gops: &mut BTreeMap<u32, Vec<RawChunk<'a>>>, chunk: &RawChunk<'a>) {
    let header = chunk.header;
    match header.kind {
        kind::STREAM_END => {
            gops.remove(&header.stream);
        }
        kind::VIDEO_FRAME if header.flags & !flags::KNOWN != 0 => {
            gops.remove(&header.stream);
        }
        kind::VIDEO_FRAME => {
            let frames = gops.entry(header.stream).or_default();
            if header.is_key() {
                frames.clear();
            }
            if header.is_key() || !frames.is_empty() {
                frames.push(*chunk);
            }
        }
        _ => {}
    }
}

/// Writes the desktop as it is at `start`; true when anything was written.
fn enter<S: Sink>(
    state: &DesktopState,
    gops: &BTreeMap<u32, Vec<RawChunk<'_>>>,
    waiting: &mut BTreeSet<u32>,
    start: u64,
    gap_from: Option<u64>,
    out: &mut SegmentBuilder<S>,
) -> Result<bool, Error> {
    let mut wrote = false;
    if let Some(gap_start) = gap_from {
        let gap = Marker { time: start, pane: None, kind: MarkerKind::Gap { start: gap_start, reason: GapReason::Deleted } };
        out.push(kind::MARKER, 0, 0, start, &gap.encode_body(), true)?;
        wrote = true;
    }
    let mut layout_stream = None;
    for (id, stream) in &state.streams {
        out.push(kind::STREAM_START, flags::MUST_UNDERSTAND, *id, start, &stream.info.encode(), false)?;
        wrote = true;
        match (&stream.info.kind, &stream.content) {
            (StreamKind::Layout, _) => layout_stream = Some(*id),
            (StreamKind::Cells, StreamContent::Cells(Some(grid))) => {
                out.push(kind::CELLS_KEY, flags::KEY | flags::MUST_UNDERSTAND, *id, start, &cells::encode_key(grid), true)?;
            }
            (StreamKind::Video(_), _) => match gops.get(id).filter(|frames| !frames.is_empty()) {
                Some(frames) => {
                    for frame in frames {
                        let mut header = frame.header;
                        header.time = start;
                        out.push_raw(&RawChunk { header, ..*frame }, None)?;
                    }
                }
                None => {
                    waiting.insert(*id);
                }
            },
            _ => {}
        }
    }
    if let Some(id) = layout_stream {
        out.push(kind::LAYOUT_KEY, flags::KEY | flags::MUST_UNDERSTAND, id, start, &state.layout.encode(), true)?;
    }
    Ok(wrote)
}

/// Exports `request` from the timeline directory `source` into `target`,
/// which must not hold a timeline yet. `source` is only read. Ranges the
/// source's owner deleted stay deleted.
pub fn export(source: &Path, target: &Path, request: &ExportRequest) -> Result<Exported, Error> {
    if request.from >= request.to {
        return Err(Error::State("empty export range"));
    }
    if target.join(TREE_FILE).exists() {
        return Err(Error::State("the export target already holds a timeline"));
    }
    let (tree, _) = Tree::from_log(&fs::read(source.join(TREE_FILE))?)?;
    if !tree.branches.contains_key(&request.branch) {
        return Err(Error::State("the source has no such branch"));
    }
    let kept = subtract(request.from, request.to, &request.cuts);
    let cut_ends: BTreeMap<u64, u64> = request.cuts.iter().map(|&(start, end)| (end, start)).collect();
    let spans = tree.path(request.branch);
    let mut store = Store::open(target, StoreConfig::default())?;
    let mut exported = Exported::default();
    for (index, span) in spans.iter().enumerate() {
        let node = &tree.branches[&span.branch];
        // The last span runs to the end of the recording (`Tree::path` stops
        // a live branch at its open segment's start).
        let span_end = if index + 1 == spans.len() { u64::MAX } else { span.end };
        for segment in node.segments.values() {
            let path = source.join(segment_path(span.branch, segment.seq, segment.generation));
            // Only the segments the range touches are read (and need to be there).
            let (bytes, start, end) = match segment.state {
                SegmentState::Sealed(seal) => {
                    if seal.end_time < request.from.max(span.start) || seal.start_time >= request.to.min(span_end) {
                        continue;
                    }
                    (fs::read(&path)?, seal.start_time, seal.end_time)
                }
                // A segment still being recorded: what was written so far.
                SegmentState::Open { start_time } => {
                    if start_time >= request.to.min(span_end) {
                        continue;
                    }
                    let bytes = fs::read(&path)?;
                    let end = open_segment(&bytes)?.index.end_time.max(start_time);
                    (bytes, start_time, end)
                }
            };
            let low = start.max(span.start);
            // `end` is inclusive.
            let high = end.saturating_add(1).min(span_end);
            let mut mine = Vec::new();
            for &(range_start, range_end) in &kept {
                mine.extend(subtract(range_start.max(low), range_end.min(high), &node.deleted));
            }
            if mine.is_empty() {
                continue;
            }
            let fork = node.parent.as_ref().and_then(|fork| {
                Some(Fork { parent: *exported.branches.get(&fork.parent)?, ..fork.clone() })
            });
            let branch = match exported.branches.get(&span.branch) {
                Some(&branch) => branch,
                None => {
                    let name = request.names.get(exported.branches.len()).unwrap_or(&node.name);
                    let branch = store.create_branch(node.created, fork, name)?;
                    exported.branches.insert(span.branch, branch);
                    branch
                }
            };
            for (piece_start, piece_end) in mine {
                store.begin_relayed(branch, piece_start)?;
                let builder = store.relayed().expect("a relayed segment was begun");
                let gap_from = cut_ends.get(&piece_start).copied();
                copy_range(&bytes, piece_start, piece_end, gap_from, builder)?;
                let seal_time = if piece_end > end { end } else { piece_end };
                if store.seal(seal_time)?.is_some() {
                    exported.segments += 1;
                }
                exported.branch = branch;
            }
        }
    }
    if exported.branches.is_empty() {
        return Err(Error::State("nothing on the path falls in the export range"));
    }
    drop(store);
    exported.bytes = size_of(target)?;
    Ok(exported)
}

/// `[start, end)` without `holes`, as sorted disjoint ranges.
fn subtract(start: u64, end: u64, holes: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut holes = holes.to_vec();
    holes.sort_unstable();
    let mut out = Vec::new();
    let mut at = start;
    for (hole_start, hole_end) in holes {
        if hole_end <= at || hole_start >= end {
            continue;
        }
        if hole_start > at {
            out.push((at, hole_start));
        }
        at = at.max(hole_end);
    }
    if at < end {
        out.push((at, end));
    }
    out
}

fn size_of(dir: &Path) -> Result<u64, Error> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        total += if entry.file_type()?.is_dir() { size_of(&entry.path())? } else { entry.metadata()?.len() };
    }
    Ok(total)
}
