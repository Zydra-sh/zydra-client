// SPDX-License-Identifier: AGPL-3.0-only
//! The branch tree: an append-only log of branch and segment records.
//!
//! The log is the source of truth for which segment files exist, which
//! generation of each is current, and where each sealed footer sits, so a web
//! player needs one fetch of `tree.ztl` plus one range request per footer.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::chunk::{ChunkIter, FILE_HEADER_LEN, FileHeader, FileKind, encode_chunk, kind};
use crate::model::{Marker, MarkerKind};
use crate::segment::{SealInfo, Sink};
use crate::wire::{Cursor, put_str, put_u64};
use crate::Error;

pub type BranchId = u64;

/// Where a branch leaves its parent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fork {
    pub parent: BranchId,
    /// Parent time of the snapshot the branch was restored from.
    pub at: u64,
    /// Parent time the user had scrubbed to; `at` is at or before it
    /// ("restores 14:05:30, 40 s earlier").
    pub requested: u64,
    /// Snapshot store id of the restored snapshot.
    pub snapshot: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TreeRecord {
    BranchCreated { id: BranchId, parent: Option<Fork>, name: String },
    SegmentOpened { branch: BranchId, seq: u32, generation: u32 },
    SegmentSealed { branch: BranchId, seq: u32, generation: u32, seal: SealInfo },
    SegmentRemoved { branch: BranchId, seq: u32 },
    RangeDeleted { branch: BranchId, start: u64, end: u64 },
    BranchPruned { branch: BranchId },
    /// The host recorded onto `branch` from here on (a branch switch).
    BranchLive { branch: BranchId },
    Unknown { kind: u16 },
}

impl TreeRecord {
    fn kind(&self) -> u16 {
        match self {
            TreeRecord::BranchCreated { .. } => kind::BRANCH_CREATED,
            TreeRecord::SegmentOpened { .. } => kind::SEGMENT_OPENED,
            TreeRecord::SegmentSealed { .. } => kind::SEGMENT_SEALED,
            TreeRecord::SegmentRemoved { .. } => kind::SEGMENT_REMOVED,
            TreeRecord::RangeDeleted { .. } => kind::RANGE_DELETED,
            TreeRecord::BranchPruned { .. } => kind::BRANCH_PRUNED,
            TreeRecord::BranchLive { .. } => kind::BRANCH_LIVE,
            TreeRecord::Unknown { kind } => *kind,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            TreeRecord::BranchCreated { id, parent, name } => {
                put_u64(&mut out, *id);
                put_str(&mut out, name);
                match parent {
                    None => out.push(0),
                    Some(fork) => {
                        out.push(1);
                        put_u64(&mut out, fork.parent);
                        put_u64(&mut out, fork.at);
                        put_u64(&mut out, fork.requested);
                        put_str(&mut out, &fork.snapshot);
                    }
                }
            }
            TreeRecord::SegmentOpened { branch, seq, generation } => {
                put_u64(&mut out, *branch);
                put_u64(&mut out, (*seq).into());
                put_u64(&mut out, (*generation).into());
            }
            TreeRecord::SegmentSealed { branch, seq, generation, seal } => {
                put_u64(&mut out, *branch);
                put_u64(&mut out, (*seq).into());
                put_u64(&mut out, (*generation).into());
                put_u64(&mut out, seal.start_time);
                put_u64(&mut out, seal.end_time);
                put_u64(&mut out, seal.size);
                put_u64(&mut out, seal.footer_offset);
                put_u64(&mut out, seal.footer_len);
            }
            TreeRecord::SegmentRemoved { branch, seq } => {
                put_u64(&mut out, *branch);
                put_u64(&mut out, (*seq).into());
            }
            TreeRecord::RangeDeleted { branch, start, end } => {
                put_u64(&mut out, *branch);
                put_u64(&mut out, *start);
                put_u64(&mut out, *end);
            }
            TreeRecord::BranchPruned { branch } | TreeRecord::BranchLive { branch } => put_u64(&mut out, *branch),
            TreeRecord::Unknown { .. } => {}
        }
        out
    }

    fn decode(chunk_kind: u16, bytes: &[u8]) -> Result<Self, Error> {
        let mut cursor = Cursor::new(bytes);
        Ok(match chunk_kind {
            kind::BRANCH_CREATED => {
                let id = cursor.u64()?;
                let name = cursor.string()?;
                let parent = match cursor.u8()? {
                    0 => None,
                    _ => Some(Fork {
                        parent: cursor.u64()?,
                        at: cursor.u64()?,
                        requested: cursor.u64()?,
                        snapshot: cursor.string()?,
                    }),
                };
                TreeRecord::BranchCreated { id, parent, name }
            }
            kind::SEGMENT_OPENED => TreeRecord::SegmentOpened {
                branch: cursor.u64()?,
                seq: cursor.u32()?,
                generation: cursor.u32()?,
            },
            kind::SEGMENT_SEALED => TreeRecord::SegmentSealed {
                branch: cursor.u64()?,
                seq: cursor.u32()?,
                generation: cursor.u32()?,
                seal: SealInfo {
                    start_time: cursor.u64()?,
                    end_time: cursor.u64()?,
                    size: cursor.u64()?,
                    footer_offset: cursor.u64()?,
                    footer_len: cursor.u64()?,
                },
            },
            kind::SEGMENT_REMOVED => TreeRecord::SegmentRemoved { branch: cursor.u64()?, seq: cursor.u32()? },
            kind::RANGE_DELETED => {
                TreeRecord::RangeDeleted { branch: cursor.u64()?, start: cursor.u64()?, end: cursor.u64()? }
            }
            kind::BRANCH_PRUNED => TreeRecord::BranchPruned { branch: cursor.u64()? },
            kind::BRANCH_LIVE => TreeRecord::BranchLive { branch: cursor.u64()? },
            other => TreeRecord::Unknown { kind: other },
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SegmentState {
    /// Being recorded (or left unsealed by a crash).
    Open { start_time: u64 },
    Sealed(SealInfo),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SegmentRef {
    pub seq: u32,
    pub generation: u32,
    pub state: SegmentState,
}

impl SegmentRef {
    pub fn start_time(&self) -> u64 {
        match self.state {
            SegmentState::Open { start_time } => start_time,
            SegmentState::Sealed(seal) => seal.start_time,
        }
    }

    pub fn sealed(&self) -> Option<SealInfo> {
        match self.state {
            SegmentState::Sealed(seal) => Some(seal),
            SegmentState::Open { .. } => None,
        }
    }
}

/// File name of a segment, relative to the timeline directory.
pub fn segment_path(branch: BranchId, seq: u32, generation: u32) -> String {
    format!("b{branch}/s{seq:08}-g{generation}.zts")
}

/// The tree log's file name inside the timeline directory.
pub const TREE_FILE: &str = "tree.ztl";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Branch {
    pub id: BranchId,
    pub parent: Option<Fork>,
    pub name: String,
    pub created: u64,
    pub segments: BTreeMap<u32, SegmentRef>,
    pub deleted: Vec<(u64, u64)>,
    pub pruned: bool,
    /// One past the largest segment number the log ever named on this
    /// branch, removed segments included, so a number is never reused.
    pub next_seq: u32,
}

impl Branch {
    /// First and last recorded instant, if any segment exists.
    pub fn time_range(&self) -> Option<(u64, u64)> {
        let first = self.segments.values().next()?;
        let last = self.segments.values().next_back()?;
        let end = match last.state {
            SegmentState::Sealed(seal) => seal.end_time,
            SegmentState::Open { start_time } => start_time,
        };
        Some((first.start_time(), end))
    }

    /// Segments whose span intersects `[start, end)`; open segments always count
    /// when they start before `end`.
    pub fn segments_overlapping(&self, start: u64, end: u64) -> impl Iterator<Item = &SegmentRef> {
        self.segments.values().filter(move |segment| match segment.state {
            SegmentState::Sealed(seal) => seal.start_time < end && seal.end_time >= start,
            SegmentState::Open { start_time } => start_time < end,
        })
    }

    /// The segment that covers `time`, if any.
    pub fn segment_at(&self, time: u64) -> Option<&SegmentRef> {
        self.segments.values().rev().find(|segment| segment.start_time() <= time)
    }
}

/// One stretch of a playback path: `[start, end)` on one branch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Span {
    pub branch: BranchId,
    pub start: u64,
    pub end: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Tree {
    pub branches: BTreeMap<BranchId, Branch>,
    /// The branch the last BranchLive record named, if any. Logs without one
    /// record onto their newest branch.
    pub live: Option<BranchId>,
    /// The branch that was live just before the live branch last changed.
    pub left: Option<BranchId>,
}

impl Tree {
    pub fn apply(&mut self, time: u64, record: &TreeRecord) {
        let before = match record {
            TreeRecord::BranchCreated { .. } | TreeRecord::BranchLive { .. } | TreeRecord::BranchPruned { .. } => {
                Some(self.live_branch())
            }
            _ => None,
        };
        self.apply_record(time, record);
        if let Some(before) = before
            && before != self.live_branch()
        {
            self.left = before;
        }
    }

    fn apply_record(&mut self, time: u64, record: &TreeRecord) {
        match record {
            TreeRecord::BranchCreated { id, parent, name } => {
                self.branches.entry(*id).or_insert_with(|| Branch {
                    id: *id,
                    parent: parent.clone(),
                    name: name.clone(),
                    created: time,
                    segments: BTreeMap::new(),
                    deleted: Vec::new(),
                    pruned: false,
                    next_seq: 0,
                });
            }
            TreeRecord::SegmentOpened { branch, seq, generation } => {
                if let Some(branch) = self.branches.get_mut(branch) {
                    branch.next_seq = branch.next_seq.max(seq.saturating_add(1));
                    branch.segments.insert(
                        *seq,
                        SegmentRef { seq: *seq, generation: *generation, state: SegmentState::Open { start_time: time } },
                    );
                }
            }
            TreeRecord::SegmentSealed { branch, seq, generation, seal } => {
                if let Some(branch) = self.branches.get_mut(branch) {
                    branch.next_seq = branch.next_seq.max(seq.saturating_add(1));
                    branch.segments.insert(
                        *seq,
                        SegmentRef { seq: *seq, generation: *generation, state: SegmentState::Sealed(*seal) },
                    );
                }
            }
            TreeRecord::SegmentRemoved { branch, seq } => {
                if let Some(branch) = self.branches.get_mut(branch) {
                    branch.segments.remove(seq);
                }
            }
            TreeRecord::RangeDeleted { branch, start, end } => {
                if let Some(branch) = self.branches.get_mut(branch) {
                    branch.deleted.push((*start, *end));
                }
            }
            TreeRecord::BranchPruned { branch } => {
                if let Some(branch) = self.branches.get_mut(branch) {
                    branch.pruned = true;
                    branch.segments.clear();
                }
            }
            TreeRecord::BranchLive { branch } => {
                if self.branches.contains_key(branch) {
                    self.live = Some(*branch);
                }
            }
            TreeRecord::Unknown { .. } => {}
        }
    }

    /// Replays a tree log. Returns the tree and where valid data ends; a torn
    /// final record is ignored (and truncated by the store on open).
    pub fn from_log(bytes: &[u8]) -> Result<(Self, u64), Error> {
        let header = FileHeader::parse(bytes)?;
        if header.kind != FileKind::Tree {
            return Err(Error::Malformed("not a tree log"));
        }
        let mut tree = Self::default();
        let mut chunks = ChunkIter::new(bytes, FILE_HEADER_LEN, 0);
        let mut valid_end = FILE_HEADER_LEN as u64;
        for chunk in chunks.by_ref() {
            let Ok(record) = chunk.payload().and_then(|payload| TreeRecord::decode(chunk.header.kind, &payload)) else {
                break;
            };
            tree.apply(chunk.header.time, &record);
            valid_end = chunk.end();
        }
        Ok((tree, valid_end))
    }

    /// `None` once the largest id is `u64::MAX`.
    pub fn next_branch_id(&self) -> Option<BranchId> {
        self.branches.keys().next_back().map_or(Some(1), |id| id.checked_add(1))
    }

    /// The branch recording goes to: the last one a BranchLive record named,
    /// else the newest; never a pruned one (then the newest unpruned).
    pub fn live_branch(&self) -> Option<BranchId> {
        self.live
            .filter(|branch| self.branches.get(branch).is_some_and(|node| !node.pruned))
            .or_else(|| self.branches.values().filter(|branch| !branch.pruned).map(|branch| branch.id).max())
    }

    pub fn children(&self, parent: BranchId) -> impl Iterator<Item = &Branch> {
        self.branches.values().filter(move |branch| branch.parent.as_ref().is_some_and(|fork| fork.parent == parent))
    }

    /// Fork marks to draw on `branch`'s bar, one per child.
    pub fn fork_markers(&self, branch: BranchId) -> Vec<Marker> {
        self.children(branch)
            .map(|child| Marker {
                time: child.parent.as_ref().map_or(0, |fork| fork.at),
                pane: None,
                kind: MarkerKind::Fork { child: child.id },
            })
            .collect()
    }

    /// The playback path that ends on `branch`: each ancestor up to the fork
    /// point, then the branch itself. The player shows a transition at each
    /// span boundary.
    pub fn path(&self, branch: BranchId) -> Vec<Span> {
        let mut spans = Vec::new();
        let mut current = self.branches.get(&branch);
        let mut until: Option<u64> = None;
        let mut guard = self.branches.len();
        while let Some(node) = current {
            if guard == 0 {
                break;
            }
            guard -= 1;
            if let Some((start, end)) = node.time_range() {
                let end = until.map_or(end, |fork_at| fork_at.min(end));
                if start < end || until.is_none() {
                    spans.push(Span { branch: node.id, start, end });
                }
            }
            until = node.parent.as_ref().map(|fork| fork.at);
            current = node.parent.as_ref().and_then(|fork| self.branches.get(&fork.parent));
        }
        spans.reverse();
        spans
    }
}

/// Appends tree records to a sink (the store's `tree.ztl`).
pub struct TreeLog<S: Sink> {
    sink: S,
    last_time: u64,
    scratch: Vec<u8>,
}

impl<S: Sink> TreeLog<S> {
    /// Starts a new log with its file header.
    pub fn create(mut sink: S) -> Result<Self, Error> {
        sink.append(&FileHeader::new(FileKind::Tree).encode())?;
        Ok(Self { sink, last_time: 0, scratch: Vec::new() })
    }

    /// Continues an existing log whose valid data has been kept.
    pub fn resume(sink: S, last_time: u64) -> Self {
        Self { sink, last_time, scratch: Vec::new() }
    }

    pub fn append(&mut self, time: u64, record: &TreeRecord) -> Result<(), Error> {
        let time = time.max(self.last_time);
        self.scratch.clear();
        encode_chunk(&mut self.scratch, record.kind(), 0, 0, time, &record.encode(), false);
        self.sink.append(&self.scratch)?;
        self.last_time = time;
        Ok(())
    }

    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sealed(start: u64, end: u64) -> SealInfo {
        SealInfo { start_time: start, end_time: end, size: 0, footer_offset: 0, footer_len: 0 }
    }

    #[test]
    fn a_path_crosses_each_fork_point() {
        let mut log = TreeLog::create(Vec::new()).unwrap();
        let fork = |parent, at| Some(Fork { parent, at, requested: at + 5, snapshot: String::from("s") });
        let records = [
            (0, TreeRecord::BranchCreated { id: 1, parent: None, name: "main".into() }),
            (0, TreeRecord::SegmentSealed { branch: 1, seq: 0, generation: 0, seal: sealed(0, 100) }),
            (100, TreeRecord::BranchCreated { id: 2, parent: fork(1, 40), name: "retry".into() }),
            (100, TreeRecord::SegmentSealed { branch: 2, seq: 0, generation: 0, seal: sealed(100, 200) }),
            (200, TreeRecord::BranchCreated { id: 3, parent: fork(2, 150), name: "again".into() }),
            (200, TreeRecord::SegmentOpened { branch: 3, seq: 0, generation: 0 }),
        ];
        for (time, record) in &records {
            log.append(*time, record).unwrap();
        }
        let bytes = log.sink_mut().clone();
        let (tree, valid_end) = Tree::from_log(&bytes).unwrap();
        assert_eq!(valid_end, bytes.len() as u64);
        assert_eq!(
            tree.path(3),
            [
                Span { branch: 1, start: 0, end: 40 },
                Span { branch: 2, start: 100, end: 150 },
                Span { branch: 3, start: 200, end: 200 },
            ]
        );
        assert_eq!(tree.fork_markers(1)[0].time, 40);
        // A torn last record is dropped, not fatal.
        let (torn, end) = Tree::from_log(&bytes[..bytes.len() - 3]).unwrap();
        assert!(end < bytes.len() as u64);
        assert!(torn.branches[&3].segments.is_empty());
    }

    #[test]
    fn the_branch_left_is_the_one_live_before_the_last_switch() {
        let mut tree = Tree::default();
        let fork = Some(Fork { parent: 1, at: 40, requested: 45, snapshot: String::from("s") });
        tree.apply(0, &TreeRecord::BranchCreated { id: 1, parent: None, name: "main".into() });
        assert_eq!(tree.left, None, "the first branch leaves nothing");
        tree.apply(100, &TreeRecord::BranchCreated { id: 2, parent: fork.clone(), name: "a".into() });
        assert_eq!((tree.live_branch(), tree.left), (Some(2), Some(1)), "a legacy log records onto the newest");
        tree.apply(101, &TreeRecord::BranchLive { branch: 2 });
        assert_eq!(tree.left, Some(1), "naming the live branch again changes nothing");
        tree.apply(200, &TreeRecord::BranchCreated { id: 3, parent: fork, name: "b".into() });
        tree.apply(201, &TreeRecord::BranchLive { branch: 3 });
        assert_eq!((tree.live_branch(), tree.left), (Some(3), Some(2)));
        tree.apply(300, &TreeRecord::BranchLive { branch: 1 });
        assert_eq!((tree.live_branch(), tree.left), (Some(1), Some(3)));
        tree.apply(301, &TreeRecord::BranchPruned { branch: 3 });
        assert_eq!(tree.left, Some(3), "pruning another branch keeps the live one");
    }
}
