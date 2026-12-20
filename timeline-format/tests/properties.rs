// SPDX-License-Identifier: AGPL-3.0-only
//! Property tests: round-trip, crash truncation recovery, seek correctness,
//! range deletion.

use std::collections::BTreeMap;

use proptest::prelude::*;
use zydra_timeline_format::chunk::{ChunkIter, FILE_HEADER_LEN, encode_chunk, kind};
use zydra_timeline_format::rewrite::{Rewritten, delete_range};
use zydra_timeline_format::{
    ByteSource, Cell, Color, DesktopState, FetchedRanges, GapReason, GitAction, Grid, Layout, LayoutOp, Marker,
    MarkerKind, Overlay, PaneId, PixelRect, Rect, SegmentBuilder, SegmentMeta, SegmentWriter, StreamContent,
    Scene, StreamInfo, StreamKind, VideoConfig, Window, WindowChrome, WriterConfig, open_segment, seek,
};

const T0: u64 = 1_800_000_000_000_000;

#[derive(Clone, Debug)]
enum Step {
    Advance(u64),
    Window { pane: u8, left: i8, top: i8, width: u8, height: u8, title: u8 },
    RemoveWindow(u8),
    Focus(Option<u8>),
    Title(u8, u8),
    Overlay { id: u8, show: bool },
    Attached(bool),
    StartCells(u8),
    EndStream(u8),
    Cells { pane: u8, edits: Vec<(u8, u8, u8, u8)>, scroll: i8, cursor: Option<(u8, u8)> },
    Resize { pane: u8, cols: u8, rows: u8 },
    StartVideo(u8),
    VideoFrame { pane: u8, key: bool, len: u8 },
    Marker { kind: u8, text: u8, exit: i8 },
}

fn step() -> impl Strategy<Value = Step> {
    let pane = 0u8..4;
    prop_oneof![
        4 => (1u64..3_000_000).prop_map(Step::Advance),
        2 => (pane.clone(), -3i8..20, -3i8..20, 1u8..30, 1u8..20, any::<u8>())
            .prop_map(|(pane, left, top, width, height, title)| Step::Window { pane, left, top, width, height, title }),
        1 => pane.clone().prop_map(Step::RemoveWindow),
        1 => proptest::option::of(pane.clone()).prop_map(Step::Focus),
        1 => (pane.clone(), any::<u8>()).prop_map(|(pane, title)| Step::Title(pane, title)),
        1 => (0u8..3, any::<bool>()).prop_map(|(id, show)| Step::Overlay { id, show }),
        1 => any::<bool>().prop_map(Step::Attached),
        2 => pane.clone().prop_map(Step::StartCells),
        1 => pane.clone().prop_map(Step::EndStream),
        6 => (pane.clone(), proptest::collection::vec((any::<u8>(), any::<u8>(), any::<u8>(), any::<u8>()), 0..12), -2i8..4, proptest::option::of((any::<u8>(), any::<u8>())))
            .prop_map(|(pane, edits, scroll, cursor)| Step::Cells { pane, edits, scroll, cursor }),
        1 => (pane.clone(), 1u8..12, 1u8..8).prop_map(|(pane, cols, rows)| Step::Resize { pane, cols, rows }),
        2 => pane.clone().prop_map(Step::StartVideo),
        5 => (pane, any::<bool>(), any::<u8>()).prop_map(|(pane, key, len)| Step::VideoFrame { pane, key, len }),
        2 => (0u8..9, any::<u8>(), -2i8..3).prop_map(|(kind, text, exit)| Step::Marker { kind, text, exit }),
    ]
}

fn pane_id(pane: u8) -> PaneId {
    PaneId([pane + 1; 16])
}

const GLYPHS: [&str; 8] = [" ", "a", "Z", "~", "é", "界", "", "🙂"];

/// The recorded desktop with streams keyed by pane, so stream ids may differ.
#[derive(Clone, Debug, PartialEq)]
struct View {
    layout: Layout,
    cells: BTreeMap<PaneId, Option<Grid>>,
    video: BTreeMap<PaneId, Vec<(u64, bool, Vec<u8>)>>,
}

fn view(state: &DesktopState, bytes: &dyn ByteSource) -> View {
    let mut cells = BTreeMap::new();
    let mut video = BTreeMap::new();
    for stream in state.streams.values() {
        let Some(pane) = stream.info.pane else { continue };
        match &stream.content {
            StreamContent::Cells(grid) => {
                cells.insert(pane, grid.clone());
            }
            StreamContent::Video(frames) => {
                let frames = frames
                    .iter()
                    .map(|frame| (frame.time, frame.key, bytes.get(frame.payload.clone()).unwrap().to_vec()))
                    .collect();
                video.insert(pane, frames);
            }
            _ => {}
        }
    }
    View { layout: state.layout.clone(), cells, video }
}

enum Live {
    Cells { id: u32, grid: Option<Grid> },
    Video { id: u32, frames: Vec<(u64, bool, Vec<u8>)> },
}

struct Session {
    bytes: Vec<u8>,
    /// Expected view after the last step at each time.
    views: BTreeMap<u64, View>,
    markers: Vec<Marker>,
}

fn record(steps: &[Step]) -> Session {
    let config = WriterConfig { sync_interval_us: 2_000_000, key_interval_us: 4_000_000 };
    let meta = SegmentMeta { branch: 1, seq: 0, generation: 0 };
    let mut time = T0;
    let mut writer = SegmentWriter::create(Vec::new(), meta, time, Layout::default(), config).unwrap();
    let mut layout = Layout::default();
    let mut live: BTreeMap<u8, Live> = BTreeMap::new();
    let mut views = BTreeMap::new();
    let mut markers = Vec::new();
    let mut counter = 0u8;
    let snapshot = |layout: &Layout, live: &BTreeMap<u8, Live>| View {
        layout: layout.clone(),
        cells: live
            .iter()
            .filter_map(|(pane, stream)| match stream {
                Live::Cells { grid, .. } => Some((pane_id(*pane), grid.clone())),
                _ => None,
            })
            .collect(),
        video: live
            .iter()
            .filter_map(|(pane, stream)| match stream {
                Live::Video { frames, .. } => Some((pane_id(*pane), frames.clone())),
                _ => None,
            })
            .collect(),
    };
    views.insert(time, snapshot(&layout, &live));
    for step in steps {
        let mut ops = Vec::new();
        match step.clone() {
            Step::Advance(delta) => time += delta,
            Step::Window { pane, left, top, width, height, title } => ops.push(LayoutOp::Window(Window {
                pane: pane_id(pane),
                rect: Rect { left: left.into(), top: top.into(), width: width.into(), height: height.into() },
                title: format!("window {title}"),
                app: if pane % 2 == 0 { "terminal".into() } else { "browser".into() },
                flags: u32::from(title % 4),
                row: u32::from(pane),
                // Recordings from format 1.1 on frame their windows.
                chrome: (title % 3 != 0).then(|| WindowChrome {
                    tile: Rect { left: i32::from(left) - 1, top: i32::from(top) - 1, width: u16::from(width) + 2, height: u16::from(height) + 1 },
                    corners: title % 16,
                    separator: title % 2 == 0,
                    accent: title % 8,
                    // From format 1.2 on, a window placed under Cosmoja.
                    float: (title % 5 == 0).then(|| zydra_timeline_format::WindowFloat {
                        x: i16::from(left) * 3,
                        y: i16::from(top) * 3,
                        w: u16::from(width) * 7,
                        h: u16::from(height) * 7,
                        state: title % 3,
                        z: u32::from(title),
                    }),
                }),
            })),
            Step::RemoveWindow(pane) => ops.push(LayoutOp::RemoveWindow(pane_id(pane))),
            Step::Focus(pane) => ops.push(LayoutOp::Focus(pane.map(pane_id))),
            Step::Title(pane, title) => ops.push(LayoutOp::Title(pane_id(pane), format!("tïtle {title}"))),
            Step::Overlay { id, show: true } => ops.push(LayoutOp::Overlay(Overlay {
                id: id.into(),
                kind: "menu".into(),
                rect: Rect { left: 1, top: 1, width: 10, height: 5 },
                label: format!("overlay {id}"),
            })),
            Step::Overlay { id, show: false } => ops.push(LayoutOp::RemoveOverlay(id.into())),
            Step::Attached(attached) => {
                ops.push(LayoutOp::Attached(attached));
                let placeholder = attached.then_some(Rect { left: 2, top: 1, width: 30, height: 10 });
                let cosmoja = attached.then(|| zydra_timeline_format::SceneCosmoja { wallpaper: "jacaranda".into(), glass: 2 });
                ops.push(LayoutOp::Scene(Scene { label: format!("row {attached}"), placeholder, cosmoja }));
            }
            Step::StartCells(pane) => {
                let id = writer
                    .start_stream(time, StreamInfo { pane: Some(pane_id(pane)), kind: StreamKind::Cells })
                    .unwrap();
                live.insert(pane, Live::Cells { id, grid: None });
            }
            Step::StartVideo(pane) => {
                let config = VideoConfig {
                    codec: "vp09.00.10.08".into(), // level 1: 64x48 frames
                    coded_width: 64,
                    coded_height: 48,
                    region: PixelRect { x: 0, y: 0, width: 64, height: 48 },
                    description: Vec::new(),
                };
                let info = StreamInfo { pane: Some(pane_id(pane)), kind: StreamKind::Video(config) };
                let id = writer.start_stream(time, info).unwrap();
                live.insert(pane, Live::Video { id, frames: Vec::new() });
            }
            Step::EndStream(pane) => {
                if let Some(Live::Cells { id, .. } | Live::Video { id, .. }) = live.remove(&pane) {
                    writer.end_stream(time, id).unwrap();
                }
            }
            Step::Resize { pane, cols, rows } => {
                if let Some(Live::Cells { id, grid }) = live.get_mut(&pane) {
                    let next = Grid::blank(cols.into(), rows.into());
                    writer.cells(time, *id, &next).unwrap();
                    *grid = Some(next);
                }
            }
            Step::Cells { pane, edits, scroll, cursor } => {
                if let Some(Live::Cells { id, grid }) = live.get_mut(&pane) {
                    let mut next = grid.clone().unwrap_or_else(|| Grid::blank(8, 5));
                    let cols = usize::from(next.cols);
                    if scroll > 0 {
                        let shift = (scroll as usize).min(usize::from(next.rows)) * cols;
                        next.cells.drain(..shift);
                        next.cells.resize(cols * usize::from(next.rows), Cell::default());
                    }
                    for (row, col, glyph, style) in edits {
                        let at = usize::from(row % next.rows as u8) * cols + usize::from(col) % cols;
                        next.cells[at] = Cell {
                            text: GLYPHS[usize::from(glyph) % GLYPHS.len()].into(),
                            fg: match style % 3 {
                                0 => Color::Default,
                                1 => Color::Indexed(style),
                                _ => Color::Rgb([style, 2, 3]),
                            },
                            bg: if style > 200 { Color::Indexed(4) } else { Color::Default },
                            attrs: u16::from(style % 8),
                        };
                    }
                    next.cursor = cursor.map(|(row, col)| (u16::from(row) % next.rows, u16::from(col) % next.cols));
                    writer.cells(time, *id, &next).unwrap();
                    *grid = Some(next);
                }
            }
            Step::VideoFrame { pane, key, len } => {
                if let Some(Live::Video { id, frames }) = live.get_mut(&pane) {
                    let key = key || frames.is_empty() || writer.wants_video_key(*id, time);
                    counter = counter.wrapping_add(1);
                    let data: Vec<u8> = (0..len).map(|byte| byte ^ counter).collect();
                    writer.video_frame(time, *id, key, &data).unwrap();
                    if key {
                        frames.clear();
                    }
                    frames.push((time, key, data));
                }
            }
            Step::Marker { kind, text, exit } => {
                let text = format!("m{text}");
                let kind = match kind {
                    0 => MarkerKind::CommandStart { command: text },
                    1 => MarkerKind::CommandEnd { command: text, exit_code: exit.into() },
                    2 => MarkerKind::Notification { app: "app".into(), summary: text, body: "body".into() },
                    3 => MarkerKind::Git { repo: "r".into(), action: GitAction::Push, reference: "main".into(), commit: "abc".into(), summary: text },
                    4 => MarkerKind::Pin { label: text },
                    5 => MarkerKind::SnapshotTick { snapshot: text },
                    6 => MarkerKind::Gap { start: time.saturating_sub(5), reason: GapReason::Paused },
                    7 => MarkerKind::Git { repo: "r".into(), action: GitAction::Other("rebase".into()), reference: "x".into(), commit: "def".into(), summary: text },
                    _ => MarkerKind::Git { repo: "r".into(), action: GitAction::Unknown(5 + u64::from(exit.unsigned_abs())), reference: "y".into(), commit: "0ff".into(), summary: text },
                };
                let marker = Marker { time, pane: Some(pane_id(exit.unsigned_abs() % 4)), kind };
                writer.marker(&marker).unwrap();
                markers.push(marker);
            }
        }
        if !ops.is_empty() {
            writer.layout_ops(time, &ops).unwrap();
            ops.iter().for_each(|op| layout.apply(op));
        }
        views.insert(time, snapshot(&layout, &live));
    }
    let (bytes, _) = writer.seal(time + 1).unwrap();
    Session { bytes, views, markers }
}

fn linear(bytes: &[u8], time: u64) -> View {
    view(&DesktopState::replay_linear(bytes, time).unwrap(), &bytes.to_vec())
}

fn seek_view(bytes: &[u8], time: u64) -> View {
    let index = open_segment(bytes).unwrap().index;
    let plan = index.seek_plan(time).expect("every time after the segment start has a sync point");
    let mut fetched = FetchedRanges::default();
    for range in &plan.ranges {
        fetched.insert(range.start, bytes[range.start as usize..range.end as usize].to_vec());
    }
    let state = seek(&index, &plan, &fetched).unwrap();
    view(&state, &bytes.to_vec())
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    proptest::collection::vec(step(), 1..120)
}

proptest! {
    #[test]
    fn round_trip_restores_every_recorded_state(steps in steps()) {
        let session = record(&steps);
        let opened = open_segment(&session.bytes).unwrap();
        prop_assert!(opened.sealed);
        for (time, expected) in &session.views {
            prop_assert_eq!(&linear(&session.bytes, *time), expected, "at {}", time);
        }
        let markers: Vec<Marker> = opened.index.markers.iter().map(|entry| entry.marker.clone()).collect();
        prop_assert_eq!(markers, session.markers);
        // The footer is exactly what a scan of the unsealed data builds.
        let unsealed = open_segment(&session.bytes[..opened.index.data_end as usize]).unwrap();
        prop_assert!(!unsealed.sealed);
        let mut scanned = unsealed.index;
        scanned.end_time = opened.index.end_time;
        prop_assert_eq!(scanned, opened.index);
    }

    #[test]
    fn seeking_through_range_plans_matches_linear_replay(steps in steps(), probes in proptest::collection::vec(any::<u16>(), 1..12)) {
        let session = record(&steps);
        let index = open_segment(&session.bytes).unwrap().index;
        let span = index.end_time - index.start_time;
        for probe in probes {
            let time = index.start_time + span * u64::from(probe) / u64::from(u16::MAX);
            prop_assert_eq!(seek_view(&session.bytes, time), linear(&session.bytes, time), "at {}", time);
        }
        for time in session.views.keys() {
            prop_assert_eq!(seek_view(&session.bytes, *time), linear(&session.bytes, *time));
        }
    }

    #[test]
    fn a_torn_or_corrupt_tail_recovers_to_a_chunk_prefix(steps in steps(), cut in any::<u32>(), flip in proptest::option::of(any::<u8>()), rejected in any::<bool>()) {
        let session = record(&steps);
        let data_end = open_segment(&session.bytes).unwrap().index.data_end as usize;
        let boundaries: Vec<u64> = ChunkIter::new(&session.bytes[..data_end], FILE_HEADER_LEN, 0).map(|chunk| chunk.end()).collect();
        let first_chunk_end = boundaries[0] as usize;
        let cut = first_chunk_end + cut as usize % (data_end - first_chunk_end + 1);
        let mut damaged = session.bytes[..cut].to_vec();
        if let Some(flip) = flip {
            if cut > first_chunk_end {
                let at = first_chunk_end + usize::from(flip) * (cut - first_chunk_end) / 256;
                damaged[at] ^= 0x40;
            }
        }
        if rejected {
            // A chunk with a valid CRC that the index refuses (a marker with
            // no body), spliced in at the last chunk boundary before the cut.
            let at = *boundaries.iter().rev().find(|end| **end as usize <= cut).unwrap() as usize;
            let mut chunk = Vec::new();
            encode_chunk(&mut chunk, kind::MARKER, 0, 0, u64::MAX / 2, &[], false);
            damaged.splice(at..at, chunk);
        }
        let opened = open_segment(&damaged).unwrap();
        prop_assert!(!opened.sealed);
        prop_assert!(opened.valid_end as usize <= cut);
        prop_assert!(boundaries.contains(&opened.valid_end));
        // The index ends where the valid data does, not at a refused chunk.
        prop_assert_eq!(opened.index.data_end, opened.valid_end);
        prop_assert!(opened.index.end_time < u64::MAX / 2);
        // Seal what survived, as Store::open does, and compare with the original.
        let valid = damaged[..opened.valid_end as usize].to_vec();
        let end_time = opened.index.end_time;
        let (resealed, _) = SegmentBuilder::resume(valid, opened.valid_end, opened.builder.unwrap()).seal(end_time).unwrap();
        let reopened = open_segment(&resealed).unwrap();
        prop_assert!(reopened.sealed);
        let lost = ChunkIter::new(&session.bytes[..data_end], FILE_HEADER_LEN, 0)
            .find(|chunk| chunk.offset >= opened.valid_end)
            .map(|chunk| chunk.header.time);
        for time in session.views.keys().filter(|time| lost.is_none_or(|lost| **time < lost)) {
            prop_assert_eq!(linear(&resealed, *time), linear(&session.bytes, *time));
            prop_assert_eq!(seek_view(&resealed, *time), linear(&session.bytes, *time));
        }
    }

    #[test]
    fn deleting_a_range_removes_it_and_keeps_everything_else(steps in steps(), a in any::<u16>(), b in any::<u16>()) {
        let session = record(&steps);
        let index = open_segment(&session.bytes).unwrap().index;
        let span = index.end_time - index.start_time + 1;
        // In u64: a == b == u16::MAX must not overflow.
        let (a, b) = (u64::from(a.min(b)), u64::from(a.max(b)).max(u64::from(a.min(b)) + 1));
        let start = index.start_time + span * a / u64::from(u16::MAX);
        let end = (index.start_time + span * b / u64::from(u16::MAX)).max(start + 1);
        let rewritten = match delete_range(&session.bytes, start, end).unwrap() {
            Rewritten::Empty => {
                prop_assert!(ChunkIter::new(&session.bytes[..index.data_end as usize], FILE_HEADER_LEN, 0)
                    .skip(1)
                    .all(|chunk| (start..end).contains(&chunk.header.time)));
                return Ok(());
            }
            Rewritten::Segment { bytes, .. } => bytes,
        };
        let out = open_segment(&rewritten).unwrap();
        prop_assert!(out.sealed);
        prop_assert_eq!(out.index.meta.generation, 1);
        for chunk in ChunkIter::new(&rewritten[..out.index.data_end as usize], FILE_HEADER_LEN, 0).skip(1) {
            prop_assert!(!(start..end).contains(&chunk.header.time), "chunk at {} survived", chunk.header.time);
        }
        let kept: Vec<&Marker> = session.markers.iter().filter(|marker| !(start..end).contains(&marker.time)).collect();
        let markers: Vec<&Marker> = out.index.markers.iter().map(|entry| &entry.marker)
            .filter(|marker| !matches!(marker.kind, MarkerKind::Gap { reason: GapReason::Deleted, .. })).collect();
        prop_assert_eq!(markers, kept);
        if start <= index.end_time && index.end_time < end {
            // The range ran past the segment's end and took its tail: the
            // segment now ends at `start` and stays as it was just before it.
            prop_assert_eq!(out.index.end_time, start);
            prop_assert_eq!(linear(&rewritten, end), linear(&session.bytes, start - 1));
        }
        for time in session.views.keys().copied().chain([end, index.end_time]) {
            if time < out.index.start_time {
                // The range swallowed the segment's start: nothing is recorded here.
                prop_assert!((start..end).contains(&time));
                continue;
            }
            let before = linear(&session.bytes, time);
            let after = linear(&rewritten, time);
            prop_assert_eq!(&seek_view(&rewritten, time), &after);
            if time < start {
                prop_assert_eq!(&after, &before);
            } else if time >= end && time <= index.end_time {
                // Only while the old segment still covers `time`: past its
                // end it recorded nothing to keep.
                prop_assert_eq!(&after.layout, &before.layout);
                prop_assert_eq!(&after.cells, &before.cells);
                // Video resumes at its next key frame after the range.
                for (pane, frames) in &after.video {
                    prop_assert!(frames.is_empty() || Some(frames) == before.video.get(pane));
                }
                for (pane, frames) in &before.video {
                    if frames.first().is_some_and(|(time, _, _)| *time >= end) {
                        prop_assert_eq!(after.video.get(pane), Some(frames));
                    }
                }
            }
        }
    }
}
