// SPDX-License-Identifier: AGPL-3.0-only
//! Forward compatibility: what a 1.0 reader does with data from a newer writer.

use zydra_timeline_format::chunk::{FILE_HEADER_LEN, FileHeader, flags, kind};
use zydra_timeline_format::rewrite::delete_range;
use zydra_timeline_format::{
    Cell, DesktopState, Error, Grid, Layout, SegmentBuilder, SegmentMeta, SegmentWriter, StreamContent, StreamInfo,
    StreamKind, WriterConfig, open_segment, state_at,
};

const T0: u64 = 1_800_000_000_000_000;

fn grid(text: &str) -> Grid {
    let mut grid = Grid::blank(8, 1);
    for (cell, ch) in grid.cells.iter_mut().zip(text.chars()) {
        *cell = Cell { text: ch.into(), ..Cell::default() };
    }
    grid
}

fn cells(state: &DesktopState) -> Vec<Option<String>> {
    state
        .streams
        .values()
        .filter_map(|stream| match &stream.content {
            StreamContent::Cells(grid) => Some(grid.as_ref().map(Grid::text)),
            _ => None,
        })
        .collect()
}

/// A terminal stream with a future chunk at T0+2 and a key again at T0+4.
fn segment(future_flags: u8, future_kind: u16) -> Vec<u8> {
    let meta = SegmentMeta { branch: 1, seq: 0, generation: 0 };
    let mut writer = SegmentWriter::create(Vec::new(), meta, T0, Layout::default(), WriterConfig::default()).unwrap();
    let id = writer.start_stream(T0, StreamInfo { pane: None, kind: StreamKind::Cells }).unwrap();
    writer.cells(T0 + 1, id, &grid("one")).unwrap();
    let (bytes, _) = writer.seal(T0 + 1).unwrap();
    // Re-append the same chunks plus newer ones through the raw builder.
    let opened = open_segment(&bytes).unwrap();
    let mut raw = SegmentBuilder::create(Vec::new(), meta, T0).unwrap();
    for chunk in zydra_timeline_format::chunk::ChunkIter::new(&bytes[..opened.index.data_end as usize], FILE_HEADER_LEN, 0).skip(1) {
        raw.push_raw(&chunk, None).unwrap();
    }
    raw.push(future_kind, future_flags, id, T0 + 2, b"from format 1.7", false).unwrap();
    raw.push(kind::CELLS_DELTA, flags::MUST_UNDERSTAND, id, T0 + 3, &[], false).unwrap();
    let mut key = Vec::new();
    key.extend(zydra_timeline_format::cells::encode_key(&grid("two")));
    raw.push(kind::CELLS_KEY, flags::KEY | flags::MUST_UNDERSTAND, id, T0 + 4, &key, true).unwrap();
    raw.push(kind::LAYOUT_KEY, flags::KEY | flags::MUST_UNDERSTAND, 1, T0 + 5, &Layout::default().encode(), true).unwrap();
    raw.seal(T0 + 6).unwrap().0
}

#[test]
fn an_unknown_optional_chunk_is_skipped() {
    let bytes = segment(0, 0x7777);
    let index = open_segment(&bytes).unwrap().index;
    for time in [T0 + 2, T0 + 3] {
        let state = state_at(&index, &bytes, time).unwrap().unwrap();
        assert_eq!(cells(&state), [Some("one     ".to_string())]);
    }
}

#[test]
fn an_unknown_must_understand_chunk_blanks_its_stream_until_the_next_key() {
    for future_flags in [flags::MUST_UNDERSTAND, 0x80] {
        let bytes = segment(future_flags, if future_flags == 0x80 { kind::CELLS_DELTA } else { 0x7777 });
        let index = open_segment(&bytes).unwrap().index;
        let at = |time| state_at(&index, &bytes, time).unwrap().unwrap();
        assert_eq!(cells(&at(T0 + 1)), [Some("one     ".to_string())]);
        assert_eq!(cells(&at(T0 + 3)), [None], "flags {future_flags:#x}");
        assert_eq!(cells(&at(T0 + 5)), [Some("two     ".to_string())]);
        for time in T0..T0 + 6 {
            assert_eq!(at(time), DesktopState::replay_linear(&bytes, time).unwrap());
        }
        // A rewrite cannot vouch for data it does not understand.
        if future_flags == flags::MUST_UNDERSTAND {
            assert!(matches!(delete_range(&bytes, T0 + 1, T0 + 2), Err(Error::Unsupported(_))));
        }
    }
}

#[test]
fn a_newer_minor_version_opens_and_a_newer_major_does_not() {
    let mut bytes = segment(0, 0x7777);
    bytes[10] = 9;
    assert!(open_segment(&bytes).is_ok());
    bytes[8] = 2;
    assert!(matches!(FileHeader::parse(&bytes), Err(Error::UnsupportedVersion { major: 2, minor: 9 })));
}

/// A layout key and a window op as a 1.0 writer stored them, byte for byte:
/// they read with no chrome and no scene, so the desktop plays such a
/// recording as flat pictures. A 1.1 key with neither writes the same bytes.
#[test]
fn a_format_1_0_layout_reads_without_chrome_or_scene() {
    use zydra_timeline_format::model::{decode_layout_ops, encode_layout_ops};
    use zydra_timeline_format::{LayoutOp, PaneId, Rect, Screen, Window};
    let window: Vec<u8> = [&[16 + 4 + 2 + 2 + 1 + 1][..], &[7; 16], &[0, 2, 40, 20], &[1, b'a'], &[1, b't'], &[0, 0]].concat();
    let key: Vec<u8> = [&[4, 80, 24, 10, 20][..], &[1], &window, &[0], &[0], &[1]].concat();
    let layout = Layout::decode(&key).unwrap();
    let expected = Window {
        pane: PaneId([7; 16]),
        rect: Rect { left: 0, top: 1, width: 40, height: 20 },
        title: "a".into(),
        app: "t".into(),
        flags: 0,
        row: 0,
        chrome: None,
    };
    assert_eq!(layout.screen, Screen { cols: 80, rows: 24, cell_width: 10, cell_height: 20 });
    assert_eq!((layout.windows.as_slice(), layout.scene.as_ref(), layout.attached), (&[expected.clone()][..], None, true));
    assert!(!layout.recomposable());
    assert_eq!(layout.encode(), key);
    let op: Vec<u8> = [&[2, window.len() as u8][..], &window].concat();
    assert_eq!(decode_layout_ops(&op).unwrap(), [LayoutOp::Window(expected.clone())]);
    assert_eq!(encode_layout_ops(&[LayoutOp::Window(expected)]), op);
}

/// What 1.1 adds comes after every 1.0 field, inside the window's record
/// and after the layout key's last field, so a 1.0 reader (the web player
/// until it is rebuilt) reads the same window and skips the rest.
#[test]
fn a_format_1_1_layout_keeps_the_1_0_fields_first() {
    use zydra_timeline_format::{PaneId, Rect, Scene, Window, WindowChrome};
    let old = Window { pane: PaneId([3; 16]), rect: Rect { left: 1, top: 2, width: 30, height: 9 }, title: "shell".into(), app: "terminal".into(), ..Window::default() };
    let chrome = WindowChrome { tile: Rect { left: 0, top: 1, width: 32, height: 10 }, corners: 15, separator: false, accent: 2, float: None };
    let new = Window { chrome: Some(chrome), ..old.clone() };
    let layout = |window: Window, scene: Option<Scene>| Layout { windows: vec![window], scene, ..Layout::default() };
    let old_key = layout(old.clone(), None).encode();
    let new_key = layout(new, Some(Scene { label: "main".into(), placeholder: None, cosmoja: None })).encode();
    // Screen record, window count, then the window record: its length grew,
    // its first bytes are the 1.0 body.
    let at = 6;
    let (old_len, new_len) = (usize::from(old_key[at]), usize::from(new_key[at]));
    assert!(new_len > old_len);
    assert_eq!(new_key[at + 1..at + 1 + old_len], old_key[at + 1..at + 1 + old_len]);
    // After the window, the 1.0 key's tail (no overlays, no focus, detached)
    // and then the scene.
    let old_tail = &old_key[at + 1 + old_len..];
    let new_tail = &new_key[at + 1 + new_len..];
    assert_eq!(&new_tail[..old_tail.len()], old_tail);
    assert!(new_tail.len() > old_tail.len());
    let read = Layout::decode(&new_key).unwrap();
    assert!(read.recomposable());
    assert_eq!(read.windows[0].chrome, Some(chrome));
}
