// SPDX-License-Identifier: AGPL-3.0-only
//! The on-disk store: crash recovery, range deletion across segments, retention.

use std::fs;
use std::path::Path;

use proptest::prelude::*;
use zydra_timeline_format::search::{MarkerQuery, search};
use zydra_timeline_format::store::{Store, StoreConfig};
use zydra_timeline_format::tree::{SegmentState, TREE_FILE, segment_path};
use zydra_timeline_format::{
    Cell, GapReason, Grid, Layout, Marker, MarkerKind, PaneId, StreamInfo, StreamKind, WriterConfig, open_segment,
    state_at,
};

const SECOND: u64 = 1_000_000;
const T0: u64 = 1_800_000_000 * SECOND;

fn config() -> StoreConfig {
    StoreConfig {
        writer: WriterConfig { sync_interval_us: 2 * SECOND, key_interval_us: 4 * SECOND },
        max_segment_bytes: 1 << 30,
        max_segment_us: 10 * SECOND,
    }
}

/// Every store operation fsyncs; /dev/shm keeps that cheap where it exists.
fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("zydra-timeline-")
        .tempdir_in("/dev/shm")
        .or_else(|_| tempfile::tempdir())
        .unwrap()
}

/// Records `seconds` of a terminal printing one line per second, with a
/// marker every second, rotating segments every 10 s. Leaves the last
/// segment live (unsealed) unless `seal` is set.
fn record(dir: &Path, seconds: u64, seal: bool) -> Store {
    let mut store = Store::open(dir, config()).unwrap();
    let branch = store.create_branch(T0, None, "main").unwrap();
    let pane = PaneId([9; 16]);
    let mut grid = Grid::blank(20, 4);
    let mut stream = None;
    for second in 0..seconds {
        let time = T0 + second * SECOND;
        if store.rotation_due(time) {
            store.seal(time).unwrap();
        }
        if store.live().is_none() {
            let writer = store.begin_segment(branch, time, Layout::default()).unwrap();
            stream = Some(writer.start_stream(time, StreamInfo { pane: Some(pane), kind: StreamKind::Cells }).unwrap());
        }
        let writer = store.live().unwrap();
        grid.cells.drain(..20);
        grid.cells.extend(format!("line {second:<15}").chars().map(|ch| Cell { text: ch.into(), ..Cell::default() }));
        writer.cells(time, stream.unwrap(), &grid).unwrap();
        writer
            .marker(&Marker { time, pane: Some(pane), kind: MarkerKind::CommandEnd { command: format!("step {second}"), exit_code: (second % 5 == 0) as i32 } })
            .unwrap();
        store.sync().unwrap();
    }
    if seal {
        store.seal(T0 + seconds * SECOND).unwrap();
    }
    store
}

fn all_markers(store: &Store, branch: u64) -> Vec<Marker> {
    let node = &store.tree().branches[&branch];
    node.segments
        .values()
        .flat_map(|segment| open_segment(&store.read_segment(branch, segment.seq).unwrap()).unwrap().index.markers)
        .map(|entry| entry.marker)
        .collect()
}

fn live_file(dir: &Path, store: &Store) -> std::path::PathBuf {
    let node = &store.tree().branches[&1];
    let (seq, segment) = node.segments.iter().next_back().unwrap();
    assert!(matches!(segment.state, SegmentState::Open { .. }));
    dir.join(segment_path(1, *seq, segment.generation))
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, ..ProptestConfig::default() })]

    #[test]
    fn reopening_after_a_crash_seals_the_torn_segment_and_marks_the_gap(cut in 0.0f64..1.0, tree_garbage in 0usize..40) {
        let dir = scratch();
        let store = record(dir.path(), 25, false);
        let live = live_file(dir.path(), &store);
        drop(store); // power loss: no seal
        let len = fs::metadata(&live).unwrap().len();
        let keep = 16 + ((len - 16) as f64 * cut) as u64;
        fs::OpenOptions::new().write(true).open(&live).unwrap().set_len(keep).unwrap();
        // A torn tree-log append, and a leftover file from an unfinished rewrite.
        let mut tree = fs::read(dir.path().join(TREE_FILE)).unwrap();
        tree.extend(std::iter::repeat_n(0xa5, tree_garbage));
        fs::write(dir.path().join(TREE_FILE), &tree).unwrap();
        fs::write(dir.path().join(segment_path(1, 0, 7)), b"orphan").unwrap();

        let mut store = Store::open(dir.path(), config()).unwrap();
        prop_assert!(!dir.path().join(segment_path(1, 0, 7)).exists());
        let node = &store.tree().branches[&1];
        prop_assert!(node.segments.values().all(|segment| segment.sealed().is_some()));
        for segment in node.segments.values() {
            let bytes = store.read_segment(1, segment.seq).unwrap();
            let opened = open_segment(&bytes).unwrap();
            prop_assert!(opened.sealed);
            prop_assert_eq!(segment.sealed().unwrap().size, bytes.len() as u64);
            // Every surviving instant still seeks.
            for second in 0..25 {
                let time = T0 + second * SECOND;
                if (opened.index.start_time..=opened.index.end_time).contains(&time) {
                    prop_assert!(state_at(&opened.index, &bytes, time).unwrap().is_some());
                }
            }
        }
        // Survived markers are an exact prefix of what was written.
        let markers = all_markers(&store, 1);
        for (index, marker) in markers.iter().enumerate() {
            prop_assert_eq!(marker.time, T0 + index as u64 * SECOND);
        }
        // Recording resumes with an Interrupted gap marker.
        let resume = T0 + 100 * SECOND;
        store.begin_segment(1, resume, Layout::default()).unwrap();
        store.seal(resume + SECOND).unwrap();
        let last = all_markers(&store, 1).pop().unwrap();
        prop_assert!(matches!(last.kind, MarkerKind::Gap { reason: GapReason::Interrupted, .. }), "{:?}", last);
        prop_assert_eq!(last.time, resume);
    }
}

#[test]
fn deleting_a_range_across_segments_rewrites_only_the_overlap() {
    let dir = scratch();
    let mut store = record(dir.path(), 35, false);
    let before: Vec<u32> = store.tree().branches[&1].segments.keys().copied().collect();
    assert_eq!(before, [0, 1, 2, 3]);
    // [5 s, 22 s): rewrites segment 0 and 2, removes segment 1, leaves 3 (live).
    let (start, end) = (T0 + 5 * SECOND, T0 + 22 * SECOND);
    let deletion = store.delete_range(1, start, end, T0 + 40 * SECOND).unwrap();
    assert!(!deletion.sealed_live);
    let node = store.tree().branches[&1].clone();
    let generations: Vec<(u32, u32)> = node.segments.values().map(|segment| (segment.seq, segment.generation)).collect();
    assert_eq!(generations, [(0, 1), (2, 1), (3, 0)]);
    assert_eq!(node.deleted, [(start, end)]);
    assert!(!dir.path().join(segment_path(1, 0, 0)).exists());
    assert!(!dir.path().join(segment_path(1, 1, 0)).exists());
    assert!(!dir.path().join(segment_path(1, 2, 0)).exists());

    let markers = all_markers(&store, 1);
    assert!(markers.iter().all(|marker| !(start..end).contains(&marker.time)));
    let gaps = search(markers.iter().map(|marker| (1, marker)), &MarkerQuery { kinds: zydra_timeline_format::search::kinds::GAP, ..MarkerQuery::default() });
    assert_eq!(gaps.len(), 1, "one gap marker where segment 2 resumes");
    assert!(matches!(gaps[0].marker.kind, MarkerKind::Gap { start: gap_start, reason: GapReason::Deleted } if gap_start == start));

    // At 22 s the terminal shows its screen as recorded then. Lines printed
    // inside the range that are still on screen stay: they are part of the
    // recording after the range. Lines that scrolled away inside it are gone.
    let bytes = store.read_segment(1, 2).unwrap();
    let index = open_segment(&bytes).unwrap().index;
    let state = state_at(&index, &bytes, end).unwrap().unwrap();
    let text = state
        .streams
        .values()
        .find_map(|stream| match &stream.content {
            zydra_timeline_format::StreamContent::Cells(Some(grid)) => Some(grid.text()),
            _ => None,
        })
        .unwrap();
    assert_eq!(text, "line 19             \nline 20             \nline 21             \nline 22             ");
    let early = state_at(&index, &bytes, end - 1);
    assert!(early.unwrap().is_none(), "segment 2 now starts at the end of the range");

    // Deleting into the live segment seals it first.
    assert!(store.delete_range(1, T0 + 31 * SECOND, T0 + 50 * SECOND, T0 + 50 * SECOND).unwrap().sealed_live);
    assert!(store.live().is_none());

    // Reopening sees the same tree and no stray files.
    let tree = store.tree().clone();
    drop(store);
    let store = Store::open(dir.path(), config()).unwrap();
    assert_eq!(store.tree(), &tree);
}

#[test]
fn a_range_with_no_chunk_inside_leaves_the_segment_as_it_is() {
    let dir = scratch();
    let mut store = record(dir.path(), 35, true);
    let file = dir.path().join(segment_path(1, 0, 0));
    let before = fs::read(&file).unwrap();
    // Chunks fall on whole seconds and sync points every 2 s: [2.5 s, 2.6 s)
    // holds neither, though segment 0's span covers it.
    let (start, end) = (T0 + 2_500_000, T0 + 2_600_000);
    let deletion = store.delete_range(1, start, end, T0 + 40 * SECOND).unwrap();
    let node = &store.tree().branches[&1];
    assert_eq!(node.segments[&0].generation, 0, "not rewritten");
    assert_eq!(fs::read(&file).unwrap(), before);
    assert_eq!(node.deleted, [(start, end)], "the tree still records the range");
    assert!(deletion.bytes < before.len() as u64, "read {} of {} bytes", deletion.bytes, before.len());

    // A chunk inside: rewritten, and the cost counts the read and the write.
    let deletion = store.delete_range(1, T0 + 2_500_000, T0 + 3_500_000, T0 + 41 * SECOND).unwrap();
    let rewritten = store.read_segment(1, 0).unwrap();
    assert_eq!(store.tree().branches[&1].segments[&0].generation, 1);
    assert!(deletion.bytes >= (before.len() + rewritten.len()) as u64);
}

#[test]
fn retention_drops_whole_old_segments() {
    let dir = scratch();
    let mut store = record(dir.path(), 35, true);
    store.prune_before(1, T0 + 21 * SECOND, T0 + 40 * SECOND).unwrap();
    let left: Vec<u32> = store.tree().branches[&1].segments.keys().copied().collect();
    assert_eq!(left, [2, 3]);
    assert!(!dir.path().join(segment_path(1, 0, 0)).exists());
    store.prune_branch(1, T0 + 41 * SECOND).unwrap();
    assert!(store.tree().branches[&1].pruned);
    assert!(!dir.path().join("b1").exists());
}

#[test]
fn switching_back_to_a_branch_is_logged_and_survives_a_reopen_and_a_prune() {
    let dir = scratch();
    let mut store = record(dir.path(), 5, true);
    let fork = zydra_timeline_format::Fork { parent: 1, at: T0 + SECOND, requested: T0 + 2 * SECOND, snapshot: "s".into() };
    let retry = store.create_branch(T0 + 6 * SECOND, Some(fork), "retry").unwrap();
    assert_eq!(store.tree().live_branch(), Some(retry), "a log without BranchLive records onto its newest branch");
    store.make_live(1, T0 + 7 * SECOND).unwrap();
    assert_eq!(store.tree().live_branch(), Some(1));
    // A live segment must be sealed first; an unknown branch is refused.
    store.begin_segment(1, T0 + 8 * SECOND, Layout::default()).unwrap();
    assert!(store.make_live(retry, T0 + 9 * SECOND).is_err());
    store.seal(T0 + 9 * SECOND).unwrap();
    assert!(store.make_live(99, T0 + 9 * SECOND).is_err());
    drop(store);
    let mut store = Store::open(dir.path(), config()).unwrap();
    assert_eq!(store.tree().live_branch(), Some(1));
    // A pruned live branch hands recording to the newest one left.
    store.make_live(retry, T0 + 10 * SECOND).unwrap();
    store.prune_branch(retry, T0 + 12 * SECOND).unwrap();
    assert_eq!(store.tree().live_branch(), Some(1));
    assert!(store.make_live(retry, T0 + 13 * SECOND).is_err());
}
