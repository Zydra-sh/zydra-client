// SPDX-License-Identifier: AGPL-3.0-only
//! Records a synthetic 30-minute session into a timeline directory, branches
//! it, deletes a range, then reads it back the way the web player would:
//! tree log, footers, marker search, and seeks through range plans.
//!
//! cargo run --example synthetic_session -- [DIR]
//!
//! Video payloads are random bytes sized like the measured VP9 realtime
//! frames of a scrolling 1280x800 browser page (spec, "Codec for pixel
//! windows"); the crate does not encode video.

use std::time::Instant;

use zydra_timeline_format::chunk::kind;
use zydra_timeline_format::index::read_footer;
use zydra_timeline_format::search::{MarkerQuery, kinds, search};
use zydra_timeline_format::store::{Store, StoreConfig};
use zydra_timeline_format::{
    Cell, Color, FetchedRanges, Fork, GapReason, GitAction, Grid, Layout, LayoutOp, Marker, MarkerKind, PaneId,
    PixelRect, Rect, Screen, StreamContent, StreamInfo, StreamKind, VideoConfig, Window, open_segment, seek,
};

const SECOND: u64 = 1_000_000;
const T0: u64 = 1_791_400_000 * SECOND;
const VP9_KEY_BYTES: usize = 183_000;
const VP9_DELTA_BYTES: usize = 4_300;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }
}

fn terminal_line(grid: &mut Grid, text: &str, color: Color) {
    let cols = usize::from(grid.cols);
    grid.cells.drain(..cols);
    grid.cells.extend(text.chars().chain(std::iter::repeat(' ')).take(cols).map(|ch| Cell {
        text: ch.to_string(),
        fg: color,
        ..Cell::default()
    }));
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = match std::env::args().nth(1) {
        Some(dir) => std::path::PathBuf::from(dir),
        None => tempfile::tempdir()?.keep(),
    };
    let started = Instant::now();
    let mut store = Store::open(&dir, StoreConfig::default())?;
    let root = store.create_branch(T0, None, "main")?;
    let terminal = PaneId([0x11; 16]);
    let browser = PaneId([0x22; 16]);
    let screen = Screen { cols: 200, rows: 56, cell_width: 10, cell_height: 20 };
    let layout = Layout {
        screen,
        windows: vec![
            Window { pane: terminal, rect: Rect { left: 0, top: 1, width: 72, height: 54 }, title: "zsh".into(), app: "terminal".into(), ..Window::default() },
            Window { pane: browser, rect: Rect { left: 73, top: 1, width: 127, height: 40 }, title: "docs".into(), app: "browser".into(), ..Window::default() },
        ],
        focus: Some(terminal),
        attached: true,
        ..Layout::default()
    };
    let video_info = StreamInfo {
        pane: Some(browser),
        kind: StreamKind::Video(VideoConfig {
            codec: "vp09.00.40.08".into(),
            coded_width: 1270,
            coded_height: 800,
            region: PixelRect { x: 0, y: 0, width: 1270, height: 800 },
            description: Vec::new(),
        }),
    };

    let mut rng = Rng(0x5eed);
    let mut grid = Grid::blank(72, 54);
    let mut chunks_written = 0u64;
    let mut time = T0;
    let end = T0 + 30 * 60 * SECOND;
    let mut streams = None;
    let mut build = 0u32;
    while time < end {
        if store.live().is_none() {
            let writer = store.begin_segment(root, time, layout.clone())?;
            let cells = writer.start_stream(time, StreamInfo { pane: Some(terminal), kind: StreamKind::Cells })?;
            let video = writer.start_stream(time, video_info.clone())?;
            streams = Some((cells, video));
        }
        let (cells, video) = streams.unwrap();
        let writer = store.live().unwrap();
        let second = (time - T0) / SECOND;
        // A build every 90 s: a command, 20 s of scrolling output, a result.
        match second % 90 {
            0 => {
                build += 1;
                writer.marker(&Marker { time, pane: Some(terminal), kind: MarkerKind::CommandStart { command: "cargo test --offline".into() } })?;
            }
            1..=20 => {
                for line in 0..10 {
                    terminal_line(&mut grid, &format!("   Compiling crate-{build}-{second}-{line} v0.1.0"), Color::Default);
                    writer.cells(time + line * 100_000, cells, &grid)?;
                    chunks_written += 1;
                }
            }
            21 => {
                let failed = build % 3 == 0;
                let exit_code = if failed { 101 } else { 0 };
                let color = if failed { Color::Indexed(1) } else { Color::Indexed(2) };
                terminal_line(&mut grid, if failed { "test result: FAILED" } else { "test result: ok" }, color);
                writer.cells(time, cells, &grid)?;
                writer.marker(&Marker { time, pane: Some(terminal), kind: MarkerKind::CommandEnd { command: "cargo test --offline".into(), exit_code } })?;
                if !failed {
                    writer.marker(&Marker {
                        time,
                        pane: Some(terminal),
                        kind: MarkerKind::Git { repo: "~/src/app".into(), action: GitAction::Commit, reference: "main".into(), commit: format!("{build:07x}"), summary: format!("build {build} green") },
                    })?;
                }
            }
            45 => writer.layout_ops(time, &[LayoutOp::Focus(Some(browser)), LayoutOp::Title(browser, format!("docs page {build}"))])?,
            _ => {}
        }
        // Browser: scrolls at 10 fps for 5 s each minute, otherwise idle (no frames).
        if (30..35).contains(&(second % 60)) {
            for frame in 0..10 {
                let at = time + frame * 100_000;
                let key = writer.wants_video_key(video, at);
                let data = rng.bytes(if key { VP9_KEY_BYTES } else { VP9_DELTA_BYTES });
                writer.video_frame(at, video, key, &data)?;
                chunks_written += 1;
            }
        }
        if second % 300 == 150 {
            writer.marker(&Marker { time, pane: None, kind: MarkerKind::SnapshotTick { snapshot: format!("snap-{second}") } })?;
        }
        if second == 600 {
            writer.marker(&Marker { time, pane: None, kind: MarkerKind::Pin { label: "before refactor".into() } })?;
        }
        if second == 900 {
            // The pause key: one minute is not recorded.
            store.seal_for_gap(time, GapReason::Paused)?;
            time += 60 * SECOND;
            continue;
        }
        time += SECOND;
        if store.rotation_due(time) {
            store.seal(time)?;
        }
        store.sync()?;
    }
    store.seal_for_gap(time, GapReason::Away)?;
    let fork_at = T0 + 600 * SECOND;
    let retry = store.create_branch(time, Some(Fork { parent: root, at: fork_at, requested: fork_at + 40 * SECOND, snapshot: "snap-600".into() }), "retry")?;
    let writer = store.begin_segment(retry, time, layout.clone())?;
    writer.marker(&Marker { time: time + SECOND, pane: None, kind: MarkerKind::Notification { app: "zydra".into(), summary: "Restored 10:00".into(), body: "40 s earlier than requested".into() } })?;
    store.seal(time + 2 * SECOND)?;
    let deleted = (T0 + 100 * SECOND, T0 + 130 * SECOND);
    store.delete_range(root, deleted.0, deleted.1, time + 3 * SECOND)?;
    let record_elapsed = started.elapsed();

    // Read back like the web player: tree log, then footers by range.
    let tree_bytes = std::fs::read(dir.join("tree.ztl"))?;
    let (tree, _) = zydra_timeline_format::Tree::from_log(&tree_bytes)?;
    let mut total = tree_bytes.len() as u64;
    let mut markers = Vec::new();
    let mut footers = Vec::new();
    for branch in tree.branches.values() {
        for segment in branch.segments.values() {
            let seal = segment.sealed().expect("all sealed");
            total += seal.size;
            let bytes = store.read_segment(branch.id, segment.seq)?;
            let footer = &bytes[seal.footer_offset as usize..(seal.footer_offset + seal.footer_len) as usize];
            let index = zydra_timeline_format::index::parse_footer_chunk(footer, 0, seal.footer_offset)?;
            assert_eq!(index, read_footer(&bytes, seal.footer_offset)?);
            markers.extend(index.markers.iter().map(|entry| (branch.id, entry.marker.clone())));
            footers.push((branch.id, segment.seq, index, bytes));
        }
        markers.extend(tree.fork_markers(branch.id).into_iter().map(|marker| (branch.id, marker)));
    }
    let failed = search(markers.iter().map(|(branch, marker)| (*branch, marker)), &MarkerQuery { failed_only: true, ..MarkerQuery::default() });
    let commits = search(markers.iter().map(|(branch, marker)| (*branch, marker)), &MarkerQuery { text: "green".into(), kinds: kinds::GIT, ..MarkerQuery::default() });
    let deleted_hits = markers.iter().filter(|(branch, marker)| *branch == root && (deleted.0..deleted.1).contains(&marker.time)).count();

    // Seek: 20 random instants, fetching only the planned ranges.
    let seek_started = Instant::now();
    let mut fetched_bytes = 0u64;
    let mut seeks = 0;
    for step in 0..20u64 {
        let at = T0 + 37 * SECOND + step * 89 * SECOND;
        let Some((_, _, index, bytes)) = footers.iter().filter(|(branch, ..)| *branch == root).find(|(_, _, index, _)| index.start_time <= at && at <= index.end_time) else { continue };
        let Some(plan) = index.seek_plan(at) else { continue };
        let mut source = FetchedRanges::default();
        for range in &plan.ranges {
            fetched_bytes += range.end - range.start;
            source.insert(range.start, bytes[range.start as usize..range.end as usize].to_vec());
        }
        let state = seek(index, &plan, &source)?;
        let full = zydra_timeline_format::DesktopState::replay_linear(bytes, at)?;
        assert_eq!(state, full, "seek at {at} disagrees with a linear replay");
        seeks += 1;
        if step == 7 {
            let text = state.streams.values().find_map(|stream| match &stream.content {
                StreamContent::Cells(Some(grid)) => Some(grid.text()),
                _ => None,
            });
            let last_line = text.as_deref().and_then(|text| text.lines().filter(|line| !line.trim().is_empty()).last()).unwrap_or("");
            println!("terminal at +{}s ends with: {}", (at - T0) / SECOND, last_line.trim_end());
        }
    }
    let sealed_segments = footers.len();
    let recovered = open_segment(&footers[0].3)?;
    assert!(recovered.sealed);
    let cells_bytes: u64 = footers.iter().map(|(.., bytes)| count_kind(bytes, &[kind::CELLS_KEY, kind::CELLS_DELTA])).sum();
    let video_bytes: u64 = footers.iter().map(|(.., bytes)| count_kind(bytes, &[kind::VIDEO_FRAME])).sum();

    println!("directory: {}", dir.display());
    println!("branches: {}, sealed segments: {sealed_segments}, path to retry: {:?}", tree.branches.len(), tree.path(retry).iter().map(|span| (span.branch, (span.start - T0) / SECOND, (span.end - T0) / SECOND)).collect::<Vec<_>>());
    println!("total bytes: {total} (cells {cells_bytes}, video {video_bytes}), chunks written by the loop: {chunks_written}");
    println!("markers: {} total, {} failed commands, {} green commits, {} inside the deleted range", markers.len(), failed.len(), commits.len(), deleted_hits);
    println!("{seeks} seeks matched linear replay; fetched {} KiB in total ({} KiB per seek)", fetched_bytes / 1024, fetched_bytes / 1024 / seeks.max(1));
    println!("record {record_elapsed:?}, seek+verify {:?}", seek_started.elapsed());
    assert_eq!(deleted_hits, 0);
    Ok(())
}

fn count_kind(bytes: &[u8], kinds: &[u16]) -> u64 {
    zydra_timeline_format::chunk::ChunkIter::new(bytes, zydra_timeline_format::chunk::FILE_HEADER_LEN, 0)
        .filter(|chunk| kinds.contains(&chunk.header.kind))
        .map(|chunk| chunk.end() - chunk.offset)
        .sum()
}
