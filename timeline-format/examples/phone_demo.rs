// SPDX-License-Identifier: AGPL-3.0-only
//! Records the synthetic phone recording the web smoke tests play in step
//! with the landing demo (frontend/tests/landing-demo/phone; the site's
//! /demo/phone is a real recording of `/view`): one full-screen window (app
//! "phone", no title) of terminal cells, 390x840 px, a phone's whole screen
//! with its top and bottom rows left for the status bar and home indicator,
//! one branch of 150 s. Every half second it shows the seconds since its
//! start, so a screenshot tells where on the path the phone is.
//!
//! cargo run --example phone_demo -- ../../frontend/tests/landing-demo/phone/timeline

use zydra_timeline_format::store::{Store, StoreConfig};
use zydra_timeline_format::{Cell, Color, Grid, Layout, PaneId, Rect, Screen, StreamInfo, StreamKind, Window};

const SECOND: u64 = 1_000_000;
/// 2026-10-08T09:14:00Z, as the landing demo.
const T0: u64 = 1_791_450_840 * SECOND;
const COLS: u16 = 39;
const ROWS: u16 = 42;
/// Rows under the status bar and over the home indicator.
const TOP: u16 = 3;
const BOTTOM: u16 = 2;
const LENGTH: u64 = 150;

fn pane() -> PaneId {
    PaneId::parse("5b0c7a3e-2f4d-4e6a-8b9c-0d1e2f3a4b5c").unwrap()
}

fn put(grid: &mut Grid, row: u16, text: &str, fg: Color, bold: bool) {
    for (col, ch) in text.chars().take(usize::from(COLS)).enumerate() {
        grid.cells[usize::from(row) * usize::from(COLS) + col] =
            Cell { text: ch.to_string(), fg, attrs: u16::from(bold), ..Cell::default() };
    }
}

fn grid(at: u64) -> Grid {
    let mut grid = Grid::blank(COLS, ROWS);
    put(&mut grid, TOP, " zydra  phone view", Color::Indexed(4), true);
    let tenths = at / (SECOND / 10);
    put(&mut grid, TOP + 2, &format!(" t = {}.{} s", tenths / 10, tenths % 10), Color::Indexed(3), true);
    // A line of agent output every two seconds, scrolling.
    let lines = (at / (2 * SECOND)) as usize;
    let room = usize::from(ROWS - TOP - 4 - BOTTOM);
    for (row, line) in (lines.saturating_sub(room)..lines).enumerate() {
        put(&mut grid, TOP + 4 + row as u16, &format!(" agent: step {line}"), Color::Default, false);
    }
    grid
}

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("usage: phone_demo OUT_DIR"));
    assert!(!dir.join("tree.ztl").exists(), "{} already holds a timeline", dir.display());
    let mut store = Store::open(&dir, StoreConfig::default()).unwrap();
    let branch = store.create_branch(T0, None, "main").unwrap();
    let layout = Layout {
        screen: Screen { cols: COLS, rows: ROWS, cell_width: 10, cell_height: 20 },
        windows: vec![Window {
            pane: pane(),
            rect: Rect { left: 0, top: 0, width: COLS, height: ROWS },
            title: String::new(),
            app: "phone".into(),
            ..Window::default()
        }],
        focus: Some(pane()),
        attached: true,
        ..Layout::default()
    };
    let writer = store.begin_segment(branch, T0, layout).unwrap();
    let cells = writer.start_stream(T0, StreamInfo { pane: Some(pane()), kind: StreamKind::Cells }).unwrap();
    for step in 0..LENGTH * 2 {
        let at = step * SECOND / 2;
        writer.cells(T0 + at, cells, &grid(at)).unwrap();
    }
    store.seal(T0 + LENGTH * SECOND).unwrap();
}
