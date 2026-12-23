// SPDX-License-Identifier: AGPL-3.0-only
//! Exporting a recorded path as a timeline of its own (the site's demo).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use zydra_timeline_format::chunk::{ChunkIter, FILE_HEADER_LEN, kind};
use zydra_timeline_format::export::{ExportRequest, export};
use zydra_timeline_format::replay::StreamContent;
use zydra_timeline_format::store::{Store, StoreConfig};
use zydra_timeline_format::tree::{SegmentState, TREE_FILE, segment_path};
use zydra_timeline_format::{
    Cell, DesktopState, Fork, GapReason, Grid, Layout, MarkerKind, PaneId, PixelRect, Rect, Screen, StreamInfo,
    StreamKind, Tree, VideoConfig, Window, WriterConfig, open_segment, state_at,
};

const SECOND: u64 = 1_000_000;
const T0: u64 = 1_800_000_000 * SECOND;
const TERMINAL: PaneId = PaneId([1; 16]);
const BROWSER: PaneId = PaneId([2; 16]);

fn config() -> StoreConfig {
    StoreConfig {
        writer: WriterConfig { sync_interval_us: 2 * SECOND, key_interval_us: 4 * SECOND },
        max_segment_bytes: 1 << 30,
        max_segment_us: 60 * SECOND,
    }
}

fn scratch() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("zydra-export-")
        .tempdir_in("/dev/shm")
        .or_else(|_| tempfile::tempdir())
        .unwrap()
}

fn layout() -> Layout {
    let window = |pane, left| Window { pane, rect: Rect { left, top: 0, width: 40, height: 20 }, ..Window::default() };
    Layout {
        screen: Screen { cols: 80, rows: 20, cell_width: 10, cell_height: 20 },
        windows: vec![window(TERMINAL, 0), window(BROWSER, 40)],
        ..Layout::default()
    }
}

/// Records one segment on `branch` from `start` for `seconds`: a terminal
/// printing a line a second and a browser whose (fake) video changes every
/// second. The recorder keys video only at the stream's start and then at
/// most every 4 s, like the guest's recorder does every 10 s.
fn record_segment(store: &mut Store, branch: u64, start: u64, seconds: u64, label: &str) {
    let writer = store.begin_segment(branch, start, layout()).unwrap();
    let cells = writer.start_stream(start, StreamInfo { pane: Some(TERMINAL), kind: StreamKind::Cells }).unwrap();
    let config = VideoConfig {
        codec: "vp09.00.40.08".into(),
        coded_width: 400,
        coded_height: 400,
        region: PixelRect { x: 0, y: 0, width: 400, height: 400 },
        description: Vec::new(),
    };
    let video = writer.start_stream(start, StreamInfo { pane: Some(BROWSER), kind: StreamKind::Video(config) }).unwrap();
    let mut grid = Grid::blank(20, 4);
    for second in 0..seconds {
        let time = start + second * SECOND;
        grid.cells.drain(..20);
        grid.cells.extend(format!("{label} {second:<10}").chars().take(20).map(|ch| Cell { text: ch.into(), ..Cell::default() }));
        while grid.cells.len() < 80 {
            grid.cells.push(Cell::default());
        }
        writer.cells(time, cells, &grid).unwrap();
        writer
            .marker(&zydra_timeline_format::Marker {
                time,
                pane: Some(TERMINAL),
                kind: MarkerKind::CommandStart { command: format!("{label} {second}") },
            })
            .unwrap();
        let key = writer.wants_video_key(video, time);
        writer.video_frame(time + SECOND / 2, video, key, format!("{label} frame {second}").as_bytes()).unwrap();
    }
    store.seal(start + seconds * SECOND).unwrap();
}

/// A branch "main" recorded for 40 s from T0.
fn recorded(dir: &Path) -> Store {
    let mut store = Store::open(dir, config()).unwrap();
    let main = store.create_branch(T0, None, "main").unwrap();
    record_segment(&mut store, main, T0, 40, "main");
    store
}

/// Every segment file of `branch` in `dir`, in order, with its bytes.
fn segments(dir: &Path, branch: u64) -> Vec<(u64, u64, Vec<u8>)> {
    let (tree, _) = Tree::from_log(&fs::read(dir.join(TREE_FILE)).unwrap()).unwrap();
    tree.branches[&branch]
        .segments
        .values()
        .map(|segment| {
            let SegmentState::Sealed(seal) = segment.state else { panic!("segment {} is open", segment.seq) };
            (seal.start_time, seal.end_time, fs::read(dir.join(segment_path(branch, segment.seq, segment.generation))).unwrap())
        })
        .collect()
}

/// What a player shows at `time`: layout, terminal grids and the stored
/// video frames it decodes, by pane.
fn shown(state: &DesktopState, bytes: &[u8]) -> (Layout, BTreeMap<PaneId, Vec<Vec<u8>>>, BTreeMap<PaneId, Grid>) {
    let mut video = BTreeMap::new();
    let mut grids = BTreeMap::new();
    for stream in state.streams.values() {
        let Some(pane) = stream.info.pane else { continue };
        match &stream.content {
            StreamContent::Video(frames) => {
                let frames: Vec<Vec<u8>> = frames
                    .iter()
                    .map(|frame| bytes[frame.payload.start as usize..frame.payload.end as usize].to_vec())
                    .collect();
                video.insert(pane, frames);
            }
            StreamContent::Cells(Some(grid)) => {
                grids.insert(pane, grid.clone());
            }
            _ => {}
        }
    }
    (state.layout.clone(), video, grids)
}

fn source_at(dir: &Path, branch: u64, time: u64) -> (Layout, BTreeMap<PaneId, Vec<Vec<u8>>>, BTreeMap<PaneId, Grid>) {
    let (_, _, bytes) = segments(dir, branch).into_iter().find(|(start, end, _)| (*start..=*end).contains(&time)).unwrap();
    shown(&DesktopState::replay_linear(&bytes, time).unwrap(), &bytes)
}

/// Seeks the exported segment holding `time` the way a player does.
fn exported_at(dir: &Path, branch: u64, time: u64) -> (Layout, BTreeMap<PaneId, Vec<Vec<u8>>>, BTreeMap<PaneId, Grid>) {
    let (_, _, bytes) = segments(dir, branch).into_iter().find(|(start, end, _)| (*start..=*end).contains(&time)).unwrap();
    let index = open_segment(&bytes).unwrap().index;
    shown(&state_at(&index, &bytes, time).unwrap().expect("a sync point at or before the time"), &bytes)
}

fn chunk_times(bytes: &[u8]) -> Vec<(u16, u64)> {
    ChunkIter::new(bytes, FILE_HEADER_LEN, 0)
        .filter(|chunk| chunk.header.kind != kind::SEGMENT_START && chunk.header.kind != kind::FOOTER)
        .map(|chunk| (chunk.header.kind, chunk.header.time))
        .collect()
}

#[test]
fn an_export_starting_between_video_keys_shows_the_picture_from_its_first_instant() {
    let source = scratch();
    recorded(source.path());
    let target = scratch();
    // 6.7 s: the browser's last key was at 5.5 s, a delta ago.
    let (from, to) = (T0 + 6_700_000, T0 + 20 * SECOND);
    let exported = export(source.path(), target.path(), &ExportRequest { branch: 1, from, to, cuts: Vec::new(), names: Vec::new() }).unwrap();
    assert_eq!((exported.branch, exported.segments), (1, 1));

    let parts = segments(target.path(), 1);
    assert_eq!((parts[0].0, parts[0].1), (from, to), "the segment spans the range");
    assert!(chunk_times(&parts[0].2).iter().all(|&(_, time)| (from..to).contains(&time)));
    for time in [from, T0 + 9 * SECOND, T0 + 19_600_000] {
        let shown = exported_at(target.path(), 1, time);
        assert_eq!(shown, source_at(source.path(), 1, time), "the desktop at {}", time - T0);
        assert!(!shown.1[&BROWSER].is_empty(), "the browser has a picture at {}", time - T0);
    }
    // No marker from before the range came along.
    let markers = open_segment(&parts[0].2).unwrap().index.markers;
    assert!(markers.iter().all(|entry| entry.marker.time >= from));
    assert_eq!(exported.bytes, walk(target.path()));
}

#[test]
fn a_cut_plays_as_a_deleted_gap_with_the_picture_right_after_it() {
    let source = scratch();
    recorded(source.path());
    let target = scratch();
    let (cut_start, cut_end) = (T0 + 10 * SECOND, T0 + 25_300_000);
    let request = ExportRequest { branch: 1, from: T0 + 2 * SECOND, to: T0 + 30 * SECOND, cuts: vec![(cut_start, cut_end)], names: Vec::new() };
    let exported = export(source.path(), target.path(), &request).unwrap();
    assert_eq!(exported.segments, 2);

    let parts = segments(target.path(), 1);
    assert_eq!((parts[0].0, parts[0].1), (T0 + 2 * SECOND, cut_start));
    assert_eq!((parts[1].0, parts[1].1), (cut_end, T0 + 30 * SECOND));
    for (_, _, bytes) in &parts {
        assert!(chunk_times(bytes).iter().all(|&(_, time)| !(cut_start..cut_end).contains(&time)), "nothing from the cut");
    }
    let first = &open_segment(&parts[1].2).unwrap().index.markers[0].marker;
    assert_eq!(first.time, cut_end);
    assert_eq!(first.kind, MarkerKind::Gap { start: cut_start, reason: GapReason::Deleted });
    assert_eq!(exported_at(target.path(), 1, cut_end), source_at(source.path(), 1, cut_end));
}

#[test]
fn the_path_crosses_into_its_branch_and_what_the_owner_deleted_stays_out() {
    let source = scratch();
    let mut store = recorded(source.path());
    store.delete_range(1, T0 + 3 * SECOND, T0 + 5 * SECOND, T0 + 41 * SECOND).unwrap();
    // A branch restored from main at 12 s, asked for at 16 s, recorded from 50 s.
    let fork = Fork { parent: 1, at: T0 + 12 * SECOND, requested: T0 + 16 * SECOND, snapshot: "s12".into() };
    let retry = store.create_branch(T0 + 45 * SECOND, Some(fork.clone()), "main retry 1").unwrap();
    record_segment(&mut store, retry, T0 + 50 * SECOND, 10, "retry");
    drop(store);
    let target = scratch();
    let request = ExportRequest { branch: retry, from: T0 + SECOND, to: T0 + 58 * SECOND, cuts: Vec::new(), names: vec!["main".into()] };
    let exported = export(source.path(), target.path(), &request).unwrap();

    assert_eq!(exported.branches, BTreeMap::from([(1, 1), (retry, 2)]));
    assert_eq!(exported.branch, 2);
    let (tree, _) = Tree::from_log(&fs::read(target.path().join(TREE_FILE)).unwrap()).unwrap();
    assert_eq!(tree.branches[&2].parent, Some(Fork { parent: 1, ..fork }));
    assert_eq!(tree.branches[&1].name, "main");
    assert_eq!(tree.branches[&2].name, "main retry 1", "a name not given stays");
    // Main stops where the branch was restored from, without the deleted range.
    let main = segments(target.path(), 1);
    assert_eq!(main.iter().map(|(start, end, _)| (start - T0, end - T0)).collect::<Vec<_>>(), [
        (SECOND, 3 * SECOND),
        (5 * SECOND, 12 * SECOND)
    ]);
    for (_, _, bytes) in &main {
        assert!(chunk_times(bytes).iter().all(|&(_, time)| !(T0 + 3 * SECOND..T0 + 5 * SECOND).contains(&time)));
    }
    assert_eq!(exported_at(target.path(), 1, T0 + 5 * SECOND), source_at(source.path(), 1, T0 + 5 * SECOND));
    let retry_parts = segments(target.path(), 2);
    assert_eq!((retry_parts[0].0, retry_parts[0].1), (T0 + 50 * SECOND, T0 + 58 * SECOND));
}

#[test]
fn an_export_leaves_its_source_alone_and_never_overwrites_a_timeline() {
    let source = scratch();
    recorded(source.path());
    let before = fs::read(source.path().join(TREE_FILE)).unwrap();
    let target = scratch();
    let request = ExportRequest { branch: 1, from: T0, to: T0 + 5 * SECOND, cuts: Vec::new(), names: Vec::new() };
    export(source.path(), target.path(), &request).unwrap();
    assert!(export(source.path(), target.path(), &request).is_err(), "a second export into the same directory");
    assert_eq!(fs::read(source.path().join(TREE_FILE)).unwrap(), before);
    assert!(export(source.path(), scratch().path(), &ExportRequest { branch: 7, ..request }).is_err(), "no such branch");
}

fn walk(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() { walk(&entry.path()) } else { entry.metadata().unwrap().len() }
        })
        .sum()
}
