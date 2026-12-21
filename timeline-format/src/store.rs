// SPDX-License-Identifier: AGPL-3.0-only
//! The on-disk timeline (std only): one directory with `tree.ztl` and one
//! subdirectory of segment files per branch.
//!
//! Crash safety: segment files and the tree log are append-only; every append
//! is a whole chunk with a CRC. [`Store::open`] truncates torn tails, seals
//! segments a crash left open, and deletes files the tree log does not
//! reference (unfinished rewrites, superseded generations).

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::chunk::{CHUNK_HEADER_LEN, FILE_HEADER_LEN, FileHeader, FileKind, kind, parse_chunk, parse_header};
use crate::index::{MAX_INDEX_BYTES, SegmentMeta, open_segment, parse_footer_chunk};
use crate::model::{GapReason, Layout, Marker, MarkerKind};
use crate::rewrite::Rewrite;
use crate::segment::{SealInfo, SegmentBuilder, SegmentWriter, Sink, WriterConfig};
use crate::tree::{BranchId, Fork, SegmentRef, SegmentState, TREE_FILE, Tree, TreeLog, TreeRecord, segment_path};
use crate::Error;

/// An append-only file.
pub struct FileSink {
    file: File,
}

impl FileSink {
    fn create(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(Self { file: OpenOptions::new().create_new(true).append(true).open(path)? })
    }

    /// Opens for appending after truncating to `len`.
    fn reopen(path: &Path, len: u64) -> Result<Self, Error> {
        let file = OpenOptions::new().write(true).open(path)?;
        file.set_len(len)?;
        drop(file);
        Ok(Self { file: OpenOptions::new().append(true).open(path)? })
    }

    pub fn sync(&mut self) -> Result<(), Error> {
        self.file.sync_data()?;
        Ok(())
    }
}

impl Sink for FileSink {
    fn append(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.file.write_all(bytes)?;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StoreConfig {
    pub writer: WriterConfig,
    /// The live segment is sealed and a new one started past either limit.
    pub max_segment_bytes: u64,
    pub max_segment_us: u64,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self { writer: WriterConfig::default(), max_segment_bytes: 32 << 20, max_segment_us: 10 * 60 * 1_000_000 }
    }
}

struct Live {
    branch: BranchId,
    seq: u32,
    start_time: u64,
    writer: LiveWriter,
}

enum LiveWriter {
    /// Recorded in this process through the typed API.
    Typed(SegmentWriter<FileSink>),
    /// Chunks another process encoded, copied in by a [`crate::relay::Relay`]
    /// (the host storing what the guest records).
    Relayed(SegmentBuilder<FileSink>),
}

impl LiveWriter {
    fn size(&self) -> u64 {
        match self {
            LiveWriter::Typed(writer) => writer.size(),
            LiveWriter::Relayed(builder) => builder.size(),
        }
    }

    fn index_bytes(&self) -> usize {
        match self {
            LiveWriter::Typed(writer) => writer.index_bytes(),
            LiveWriter::Relayed(builder) => builder.index_bytes(),
        }
    }

    fn sync(&mut self) -> Result<(), Error> {
        match self {
            LiveWriter::Typed(writer) => writer.sink_mut().sync(),
            LiveWriter::Relayed(builder) => builder.sink_mut().sync(),
        }
    }

    fn has_sync_point(&self) -> bool {
        match self {
            LiveWriter::Typed(writer) => !writer.index().syncs.is_empty(),
            LiveWriter::Relayed(builder) => !builder.index().syncs.is_empty(),
        }
    }

    fn seal(self, time: u64) -> Result<(FileSink, SealInfo), Error> {
        match self {
            LiveWriter::Typed(writer) => writer.seal(time),
            LiveWriter::Relayed(builder) => builder.seal(time),
        }
    }
}

pub struct Store {
    root: PathBuf,
    config: StoreConfig,
    log: TreeLog<FileSink>,
    tree: Tree,
    live: Option<Live>,
    /// Why the next segment of a branch starts after a gap.
    pending_gap: BTreeMap<BranchId, (u64, GapReason)>,
}

impl Store {
    /// Opens or creates a timeline directory and recovers it after a crash.
    pub fn open(root: impl Into<PathBuf>, config: StoreConfig) -> Result<Self, Error> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        let tree_path = root.join(TREE_FILE);
        let existing = match fs::read(&tree_path) {
            Ok(bytes) if !bytes.is_empty() => Some(bytes),
            Ok(_) => None,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let (log, tree) = match existing {
            Some(bytes) => {
                let (tree, valid_end) = Tree::from_log(&bytes)?;
                (TreeLog::resume(FileSink::reopen(&tree_path, valid_end)?, 0), tree)
            }
            None => {
                let _ = fs::remove_file(&tree_path);
                let mut log = TreeLog::create(FileSink::create(&tree_path)?)?;
                log.sink_mut().sync()?;
                (log, Tree::default())
            }
        };
        let mut store = Self { root, config, log, tree, live: None, pending_gap: BTreeMap::new() };
        store.recover()?;
        Ok(store)
    }

    fn path(&self, branch: BranchId, seq: u32, generation: u32) -> PathBuf {
        self.root.join(segment_path(branch, seq, generation))
    }

    fn record(&mut self, time: u64, record: TreeRecord) -> Result<(), Error> {
        self.log.append(time, &record)?;
        self.log.sink_mut().sync()?;
        self.tree.apply(time, &record);
        Ok(())
    }

    fn recover(&mut self) -> Result<(), Error> {
        let open: Vec<(BranchId, u32, u32, u64)> = self
            .tree
            .branches
            .values()
            .flat_map(|branch| {
                branch.segments.values().filter_map(move |segment| match segment.state {
                    SegmentState::Open { start_time } => Some((branch.id, segment.seq, segment.generation, start_time)),
                    SegmentState::Sealed(_) => None,
                })
            })
            .collect();
        for (branch, seq, generation, start_time) in open {
            let path = self.path(branch, seq, generation);
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    self.record(start_time, TreeRecord::SegmentRemoved { branch, seq })?;
                    self.pending_gap.insert(branch, (start_time, GapReason::Interrupted));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            // A segment torn before its first layout key has nothing to show.
            let opened = match open_segment(&bytes) {
                Ok(opened) if !opened.index.syncs.is_empty() => opened,
                _ => {
                    fs::remove_file(&path)?;
                    self.record(start_time, TreeRecord::SegmentRemoved { branch, seq })?;
                    self.pending_gap.insert(branch, (start_time, GapReason::Interrupted));
                    continue;
                }
            };
            let seal = if opened.sealed {
                let footer_offset = opened.index.data_end;
                SealInfo {
                    start_time: opened.index.start_time,
                    end_time: opened.index.end_time,
                    size: bytes.len() as u64,
                    footer_offset,
                    footer_len: bytes.len() as u64 - crate::chunk::TRAILER_LEN as u64 - footer_offset,
                }
            } else {
                let end_time = opened.index.end_time;
                let sink = FileSink::reopen(&path, opened.valid_end)?;
                let builder = SegmentBuilder::resume(sink, opened.valid_end, opened.builder.expect("unsealed"));
                let (mut sink, seal) = builder.seal(end_time)?;
                sink.sync()?;
                self.pending_gap.insert(branch, (end_time, GapReason::Interrupted));
                seal
            };
            self.record(seal.end_time, TreeRecord::SegmentSealed { branch, seq, generation, seal })?;
        }
        self.remove_orphans()
    }

    /// Deletes segment files the tree log does not name.
    fn remove_orphans(&self) -> Result<(), Error> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(branch) = name.to_str().and_then(|name| name.strip_prefix('b')).and_then(|id| id.parse().ok()) else {
                continue;
            };
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let keep: Vec<PathBuf> = self
                .tree
                .branches
                .get(&branch)
                .map(|branch| {
                    branch.segments.values().map(|segment| self.path(branch.id, segment.seq, segment.generation)).collect()
                })
                .unwrap_or_default();
            for file in fs::read_dir(entry.path())? {
                let path = file?.path();
                if !keep.contains(&path) {
                    fs::remove_file(&path)?;
                }
            }
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// Creates a branch. Without a parent it is a root (a new recording).
    pub fn create_branch(&mut self, time: u64, parent: Option<Fork>, name: &str) -> Result<BranchId, Error> {
        if self.live.is_some() {
            return Err(Error::State("seal the live segment before switching branches"));
        }
        let id = self.tree.next_branch_id().ok_or(Error::State("branch ids exhausted"))?;
        self.record(time, TreeRecord::BranchCreated { id, parent, name: name.into() })?;
        Ok(id)
    }

    /// Records onto `branch` from now on (a branch switch, also back to an
    /// existing branch): the tree log says so with BranchLive, which
    /// [`Tree::live_branch`] reads.
    pub fn make_live(&mut self, branch: BranchId, time: u64) -> Result<(), Error> {
        if self.live.is_some() {
            return Err(Error::State("seal the live segment before switching branches"));
        }
        match self.tree.branches.get(&branch) {
            None => return Err(Error::State("unknown branch")),
            Some(node) if node.pruned => return Err(Error::State("branch was pruned")),
            Some(_) => {}
        }
        self.record(time, TreeRecord::BranchLive { branch })
    }

    /// Starts recording a new segment on `branch`. A gap recorded by
    /// [`Store::seal_for_gap`] or by crash recovery becomes its first marker.
    pub fn begin_segment(&mut self, branch: BranchId, time: u64, layout: Layout) -> Result<&mut SegmentWriter<FileSink>, Error> {
        let (seq, path) = self.next_segment(branch)?;
        let meta = SegmentMeta { branch, seq, generation: 0 };
        let mut writer = SegmentWriter::create(FileSink::create(&path)?, meta, time, layout, self.config.writer)?;
        if let Some((start, reason)) = self.pending_gap.remove(&branch) {
            writer.marker(&Marker { time, pane: None, kind: MarkerKind::Gap { start, reason } })?;
        }
        writer.sink_mut().sync()?;
        self.record(time, TreeRecord::SegmentOpened { branch, seq, generation: 0 })?;
        match &mut self.live.insert(Live { branch, seq, start_time: time, writer: LiveWriter::Typed(writer) }).writer {
            LiveWriter::Typed(writer) => Ok(writer),
            LiveWriter::Relayed(_) => unreachable!("inserted a typed writer"),
        }
    }

    /// Starts a segment on `branch` whose chunks another writer encoded; feed
    /// them through a [`crate::relay::Relay`] into [`Store::relayed`]. That
    /// writer records its own Gap markers, so a pending gap is dropped.
    /// Returns the segment number.
    pub fn begin_relayed(&mut self, branch: BranchId, time: u64) -> Result<u32, Error> {
        let (seq, path) = self.next_segment(branch)?;
        let meta = SegmentMeta { branch, seq, generation: 0 };
        let mut builder = SegmentBuilder::create(FileSink::create(&path)?, meta, time)?;
        builder.sink_mut().sync()?;
        self.pending_gap.remove(&branch);
        self.record(time, TreeRecord::SegmentOpened { branch, seq, generation: 0 })?;
        self.live = Some(Live { branch, seq, start_time: time, writer: LiveWriter::Relayed(builder) });
        Ok(seq)
    }

    /// The next segment number of `branch` and its file. Numbers are never
    /// reused, so a player's cache can key on them.
    fn next_segment(&self, branch: BranchId) -> Result<(u32, PathBuf), Error> {
        if self.live.is_some() {
            return Err(Error::State("a segment is already live"));
        }
        let node = self.tree.branches.get(&branch).ok_or(Error::State("unknown branch"))?;
        if node.pruned {
            return Err(Error::State("branch was pruned"));
        }
        let seq = node.next_seq;
        Ok((seq, self.path(branch, seq, 0)))
    }

    pub fn live(&mut self) -> Option<&mut SegmentWriter<FileSink>> {
        match &mut self.live.as_mut()?.writer {
            LiveWriter::Typed(writer) => Some(writer),
            LiveWriter::Relayed(_) => None,
        }
    }

    /// The live segment, when it is relayed.
    pub fn relayed(&mut self) -> Option<&mut SegmentBuilder<FileSink>> {
        match &mut self.live.as_mut()?.writer {
            LiveWriter::Relayed(builder) => Some(builder),
            LiveWriter::Typed(_) => None,
        }
    }

    /// Adds a marker of the host's own to the live relayed segment, between
    /// two of the relayed writer's chunks (a [`crate::relay::Relay`] writes
    /// whole chunks only). Its time is clamped to the segment's last one.
    /// False when no relayed segment is live.
    pub fn relayed_marker(&mut self, marker: &Marker) -> Result<bool, Error> {
        let Some(builder) = self.relayed() else { return Ok(false) };
        builder.push(crate::chunk::kind::MARKER, 0, 0, marker.time, &marker.encode_body(), true)?;
        Ok(true)
    }

    pub fn live_branch(&self) -> Option<BranchId> {
        self.live.as_ref().map(|live| live.branch)
    }

    /// The live segment's branch and number.
    pub fn live_segment(&self) -> Option<(BranchId, u32)> {
        self.live.as_ref().map(|live| (live.branch, live.seq))
    }

    /// Bytes in the live segment so far.
    pub fn live_size(&self) -> u64 {
        self.live.as_ref().map_or(0, |live| live.writer.size())
    }

    /// True when the live segment should be sealed and a new one begun: past
    /// either limit, or with half of [`MAX_INDEX_BYTES`] indexed, so the index
    /// never refuses what an ordinary recorder writes.
    pub fn rotation_due(&self, time: u64) -> bool {
        self.live.as_ref().is_some_and(|live| {
            live.writer.size() >= self.config.max_segment_bytes
                || time.saturating_sub(live.start_time) >= self.config.max_segment_us
                || live.writer.index_bytes() >= MAX_INDEX_BYTES / 2
        })
    }

    /// Makes the live segment's appended chunks durable.
    pub fn sync(&mut self) -> Result<(), Error> {
        match self.live.as_mut() {
            Some(live) => live.writer.sync(),
            None => Ok(()),
        }
    }

    /// Seals the live segment (rotation, or before switching branches). A
    /// relayed segment that never got a layout key has nothing to show and
    /// is removed instead; that returns `None` too.
    pub fn seal(&mut self, time: u64) -> Result<Option<SealInfo>, Error> {
        let Some(live) = self.live.take() else { return Ok(None) };
        if !live.writer.has_sync_point() {
            drop(live.writer);
            self.record(time, TreeRecord::SegmentRemoved { branch: live.branch, seq: live.seq })?;
            match fs::remove_file(self.path(live.branch, live.seq, 0)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
                _ => return Ok(None),
            }
        }
        let (mut sink, seal) = live.writer.seal(time)?;
        sink.sync()?;
        self.record(seal.end_time, TreeRecord::SegmentSealed { branch: live.branch, seq: live.seq, generation: 0, seal })?;
        Ok(Some(seal))
    }

    /// Seals the live segment for a pause, a park or a branch switch; the
    /// branch's next segment opens with a Gap marker naming `reason`.
    pub fn seal_for_gap(&mut self, time: u64, reason: GapReason) -> Result<Option<SealInfo>, Error> {
        let branch = self.live_branch();
        let seal = self.seal(time)?;
        if let (Some(branch), Some(seal)) = (branch, seal) {
            self.pending_gap.insert(branch, (seal.end_time, reason));
        }
        Ok(seal)
    }

    /// Deletes `[start, end)` from `branch`. A live segment that overlaps is
    /// sealed first; the answer says so, and the recorder then begins a new
    /// segment (with fresh keys) to keep recording. A segment wholly inside
    /// the range is removed unread; one that only spans it, with no chunk
    /// timed inside, stays as it is (the tree records the range either way).
    /// The rest are rewritten from file to file a chunk at a time. One this
    /// reader cannot replay within its limits (a crafted desktop past
    /// [`crate::replay::MAX_DESKTOP_CELLS`], or a damaged file) is removed
    /// whole, so the range never stays; the answer counts those.
    pub fn delete_range(&mut self, branch: BranchId, start: u64, end: u64, now: u64) -> Result<Deletion, Error> {
        let sealed_live =
            self.live.as_ref().is_some_and(|live| live.branch == branch && live.start_time < end);
        if sealed_live {
            self.seal(now)?;
        }
        let node = self.tree.branches.get(&branch).ok_or(Error::State("unknown branch"))?;
        let targets: Vec<SegmentRef> = node.segments_overlapping(start, end).copied().collect();
        let mut moved = 0;
        let mut removed_whole = 0;
        for SegmentRef { seq, generation, state } in targets {
            let old = self.path(branch, seq, generation);
            let SegmentState::Sealed(seal) = state else {
                return Err(Error::State("seal a segment before rewriting it"));
            };
            if start <= seal.start_time && seal.end_time < end {
                self.record(now, TreeRecord::SegmentRemoved { branch, seq })?;
                fs::remove_file(&old)?;
                continue;
            }
            // A footer this reader refuses is the rewrite's to judge below.
            match chunks_inside(&old, &seal, start, end, &mut moved) {
                Ok(false) => continue,
                Ok(true) | Err(Error::Malformed(_) | Error::Truncated) => {}
                Err(error) => return Err(error),
            }
            let generation = generation.checked_add(1).ok_or(Error::Malformed("segment generation overflows"))?;
            let new = self.path(branch, seq, generation);
            let _ = fs::remove_file(&new);
            match rewrite_file(&old, &seal, start, end, FileSink::create(&new)?, &mut moved) {
                Ok(Some((mut sink, seal))) => {
                    sink.sync()?;
                    moved += seal.size;
                    self.record(now, TreeRecord::SegmentSealed { branch, seq, generation, seal })?;
                }
                Ok(None) => {
                    fs::remove_file(&new)?;
                    self.record(now, TreeRecord::SegmentRemoved { branch, seq })?;
                }
                Err(Error::Malformed(_) | Error::Truncated) => {
                    fs::remove_file(&new)?;
                    self.record(now, TreeRecord::SegmentRemoved { branch, seq })?;
                    removed_whole += 1;
                }
                Err(error) => {
                    let _ = fs::remove_file(&new);
                    return Err(error);
                }
            }
            fs::remove_file(&old)?;
        }
        self.record(now, TreeRecord::RangeDeleted { branch, start, end })?;
        Ok(Deletion { sealed_live, bytes: moved, removed_whole })
    }

    /// Retention: removes sealed segments of `branch` that end before `time`
    /// (demo accounts keep the last hour).
    pub fn prune_before(&mut self, branch: BranchId, time: u64, now: u64) -> Result<(), Error> {
        let node = self.tree.branches.get(&branch).ok_or(Error::State("unknown branch"))?;
        let old: Vec<(u32, u32)> = node
            .segments
            .values()
            .filter(|segment| segment.sealed().is_some_and(|seal| seal.end_time < time))
            .map(|segment| (segment.seq, segment.generation))
            .collect();
        for (seq, _) in old {
            self.remove_segment(branch, seq, now)?;
        }
        Ok(())
    }

    /// Retention: removes one sealed segment (the guest recorder's size cap
    /// removes the oldest unpinned ones first).
    pub fn remove_segment(&mut self, branch: BranchId, seq: u32, now: u64) -> Result<(), Error> {
        let segment = self
            .tree
            .branches
            .get(&branch)
            .and_then(|node| node.segments.get(&seq))
            .ok_or(Error::State("unknown segment"))?;
        if segment.sealed().is_none() {
            return Err(Error::State("cannot remove an open segment"));
        }
        let path = self.path(branch, seq, segment.generation);
        self.record(now, TreeRecord::SegmentRemoved { branch, seq })?;
        match fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Removes a whole branch (branch cap): its segments go, the tree keeps a tombstone.
    pub fn prune_branch(&mut self, branch: BranchId, now: u64) -> Result<(), Error> {
        if self.live_branch() == Some(branch) {
            return Err(Error::State("cannot prune the live branch"));
        }
        self.record(now, TreeRecord::BranchPruned { branch })?;
        match fs::remove_dir_all(self.root.join(format!("b{branch}"))) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// The current bytes of a segment file.
    pub fn read_segment(&self, branch: BranchId, seq: u32) -> Result<Vec<u8>, Error> {
        let segment = self
            .tree
            .branches
            .get(&branch)
            .and_then(|node| node.segments.get(&seq))
            .ok_or(Error::State("unknown segment"))?;
        Ok(fs::read(self.path(branch, seq, segment.generation))?)
    }
}

/// What [`Store::delete_range`] did.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Deletion {
    /// A live segment overlapped and was sealed first.
    pub sealed_live: bool,
    /// Segment bytes read and written: the deletion's cost to the disk.
    pub bytes: u64,
    /// Segments removed whole because the rewrite could not replay them.
    pub removed_whole: u32,
}

/// True when a chunk of the sealed segment at `path` is timed inside
/// `[start, end)`. Chunk times never go back, so past the footer only the
/// chunk headers between the two sync points around the range are read.
/// Adds the bytes read to `read`.
fn chunks_inside(path: &Path, seal: &SealInfo, start: u64, end: u64, read: &mut u64) -> Result<bool, Error> {
    let mut file = Counted { file: File::open(path)?, read };
    file.seek(SeekFrom::Start(seal.footer_offset))?;
    let mut footer = vec![0; usize::try_from(seal.footer_len).map_err(|_| Error::Truncated)?];
    file.read_exact(&mut footer)?;
    let index = parse_footer_chunk(&footer, 0, seal.footer_offset)?;
    let inside = |time: u64| (start..end).contains(&time);
    if index.syncs.iter().any(|sync| inside(sync.time)) || index.markers.iter().any(|entry| inside(entry.marker.time)) {
        return Ok(true);
    }
    // No sync point inside: the one after `start` is past `end`.
    let after = index.syncs.partition_point(|sync| sync.time < start);
    let from = after.checked_sub(1).map_or(FILE_HEADER_LEN as u64, |before| index.syncs[before].offset);
    let to = index.syncs.get(after).map_or(index.data_end, |sync| sync.offset);
    if from >= to || to > seal.footer_offset {
        // Not what the keeper's own seal writes: let the rewrite judge it.
        return Ok(true);
    }
    file.seek(SeekFrom::Start(from))?;
    let mut file = BufReader::with_capacity((to - from).min(64 << 10) as usize, file);
    let mut offset = from;
    let mut head = [0; CHUNK_HEADER_LEN];
    while offset < to {
        file.read_exact(&mut head)?;
        let Ok(header) = parse_header(&head) else { return Ok(true) };
        if header.kind != kind::SEGMENT_START {
            if header.time >= end {
                return Ok(false);
            }
            if header.time >= start {
                return Ok(true);
            }
        }
        file.seek_relative(i64::from(header.len))?;
        offset += CHUNK_HEADER_LEN as u64 + u64::from(header.len);
    }
    // Every chunk of the stretch is before `start`, if the walk ended on it.
    Ok(offset != to)
}

/// Rewrites the sealed segment at `path` without `[start, end)` into `sink`
/// (see [`Rewrite`]), reading one chunk at a time: the file is never read
/// whole. Like [`crate::rewrite::delete_range`] over the file's bytes, it stops at
/// a chunk that is not whole and valid. Adds the bytes read to `read`.
fn rewrite_file<S: Sink>(
    path: &Path,
    seal: &SealInfo,
    start: u64,
    end: u64,
    sink: S,
    read: &mut u64,
) -> Result<Option<(S, SealInfo)>, Error> {
    let mut file = Counted { file: File::open(path)?, read };
    let mut head = [0; FILE_HEADER_LEN];
    file.read_exact(&mut head)?;
    if FileHeader::parse(&head)?.kind != FileKind::Segment {
        return Err(Error::Malformed("not a segment file"));
    }
    file.seek(SeekFrom::Start(seal.footer_offset))?;
    let mut footer = vec![0; usize::try_from(seal.footer_len).map_err(|_| Error::Truncated)?];
    file.read_exact(&mut footer)?;
    let index = parse_footer_chunk(&footer, 0, seal.footer_offset)?;
    drop(footer);
    if index.data_end != seal.footer_offset {
        return Err(Error::Malformed("footer does not follow its data"));
    }
    let mut rewrite = Rewrite::new(&index, start, end, sink)?;
    drop(index);
    file.seek(SeekFrom::Start(FILE_HEADER_LEN as u64))?;
    let mut file = BufReader::with_capacity(64 << 10, file);
    let mut offset = FILE_HEADER_LEN as u64;
    let mut chunk = vec![0; CHUNK_HEADER_LEN];
    while offset < seal.footer_offset {
        let head: &mut [u8; CHUNK_HEADER_LEN] = (&mut chunk[..CHUNK_HEADER_LEN]).try_into().expect("sized");
        file.read_exact(head)?;
        let Ok(header) = parse_header(head) else { break };
        let total = CHUNK_HEADER_LEN + header.len as usize;
        if header.kind == kind::FOOTER || offset + total as u64 > seal.footer_offset {
            break;
        }
        chunk.resize(total, 0);
        file.read_exact(&mut chunk[CHUNK_HEADER_LEN..])?;
        let Ok(Some(raw)) = parse_chunk(&chunk, 0, offset) else { break };
        rewrite.push(&raw)?;
        chunk.truncate(CHUNK_HEADER_LEN);
        offset += total as u64;
    }
    rewrite.finish()
}

/// A file that counts the bytes read from it.
struct Counted<'a> {
    file: File,
    read: &'a mut u64,
}

impl Read for Counted<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let read = self.file.read(buf)?;
        *self.read += read as u64;
        Ok(read)
    }
}

impl Seek for Counted<'_> {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.file.seek(position)
    }
}
